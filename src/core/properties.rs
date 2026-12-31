//! Read-only Properties side panel (Step 2): shows name/selection count, stars, flag, colour
//! label, tags (above camera data, with group counts and click-to-narrow), and EXIF/file details
//! in both Library and Folder Overview. Never reads files on the UI thread and never recomputes
//! summaries while drawing.

use crate::core::app::AppCore;
use crate::core::config::{PanelId, PanelSide};
use crate::core::dates::file_date;
use crate::core::decode::{read_capture_info, read_image_dimensions, ExifDetails};
use crate::core::fit::{fit, text_width};
use crate::core::metadata::{
    supports_embedded_metadata, ImageRatingMeta, PICK_ACCEPTED, PICK_REJECTED,
};
use crate::core::overview::RatingEdit;
use crate::core::paint::{Ink, Panel, Shape, TextStyle};
use crate::core::panels::{UiFocus, PANEL_TITLE_H};
use crate::core::popup::{PopupOutcome, TaskMessage};
use crate::core::shot::Shot;
use crate::core::tag_picker::{build_tag_rows, RowState, TagRow};
use crate::core::tags::{parse_tag_input, ColorLabel};
use crate::core::ui::{DipRect, SearchBarState, TextKey, TooltipState};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

const PAD_X: f32 = 12.0;
const SECTION_GAP: f32 = 10.0;
const TAG_ROW_H: f32 = 24.0;
const DETAIL_ROW_H: f32 = 20.0;
const INPUT_H: f32 = 28.0;
const SUGGESTION_ROW_H: f32 = 24.0;
const MAX_SUGGESTIONS: usize = 6;
const OVERVIEW_SETTLE_MS: u64 = 120;
const OVERVIEW_CHUNK: usize = 16;

// ============================================================================
// Header & summary data (shared between Library worker and Folder Overview)
// ============================================================================

/// Cached header metadata for one file in Folder Overview.
#[derive(Debug, Clone, Default)]
pub struct FileHeaderInfo {
    pub taken: String,
    pub shot: Shot,
    pub dims: Option<(u32, u32)>,
    pub size: Option<u64>,
}

/// Summary of a text/path field across 0, 1, or many selected images.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum FieldSum {
    #[default]
    None,
    Single(String),
    Many(usize),
}

/// Summary of pixel dimensions across selected images.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DimsSum {
    Single(u32, u32),
    Many(usize),
}

/// Aggregated camera & file details for a selection, built off the UI thread.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileDetailsSummary {
    pub count: usize,
    pub date_min: Option<String>,
    pub date_max: Option<String>,
    pub camera: FieldSum,
    pub lens: FieldSum,
    pub iso: Option<(u32, u32)>,
    pub aperture: Option<(u32, u32)>,
    pub shutter: Option<(u32, u32)>,
    pub focal_length: Option<(u32, u32)>,
    pub dims: Option<DimsSum>,
    pub total_bytes: u64,
    pub sized_count: usize,
    pub folder_name: FieldSum,
    pub single_folder_path: Option<PathBuf>,
    /// Pre-formatted EXIF strings from `ImageMeta` in single-image viewer (zero disk I/O).
    pub viewer_exif: Option<ExifDetails>,
}

/// Reply from `CatalogWorker::summarize` for a Library selection.
#[derive(Debug, Clone)]
pub struct DetailsReply {
    pub id: u64,
    pub summary: FileDetailsSummary,
}

/// Streaming accumulator that builds `FileDetailsSummary` in a single pass with small memory.
#[derive(Default)]
pub struct DetailsAccumulator {
    count: usize,
    date_min: Option<String>,
    date_max: Option<String>,
    cameras: HashSet<String>,
    lenses: HashSet<String>,
    iso: Option<(u32, u32)>,
    aperture: Option<(u32, u32)>,
    shutter: Option<(u32, u32)>,
    focal_length: Option<(u32, u32)>,
    dims: HashSet<(u32, u32)>,
    total_bytes: u64,
    sized_count: usize,
    folders: HashSet<PathBuf>,
}

impl DetailsAccumulator {
    pub fn push(
        &mut self,
        path: &Path,
        taken: &str,
        shot: &Shot,
        dims: Option<(u32, u32)>,
        size: Option<u64>,
    ) {
        self.count += 1;
        if !taken.is_empty() {
            match &mut self.date_min {
                Some(min) if taken < min.as_str() => *min = taken.to_string(),
                None => self.date_min = Some(taken.to_string()),
                _ => {}
            }
            match &mut self.date_max {
                Some(max) if taken > max.as_str() => *max = taken.to_string(),
                None => self.date_max = Some(taken.to_string()),
                _ => {}
            }
        }
        if !shot.camera.is_empty() {
            self.cameras.insert(shot.camera.clone());
        }
        if !shot.lens.is_empty() {
            self.lenses.insert(shot.lens.clone());
        }
        push_range(&mut self.iso, shot.iso);
        push_range(&mut self.aperture, shot.aperture);
        push_range(&mut self.shutter, shot.shutter);
        push_range(&mut self.focal_length, shot.focal_length);
        if let Some((w, h)) = dims
            && w > 0
            && h > 0
        {
            self.dims.insert((w, h));
        }
        if let Some(bytes) = size {
            self.total_bytes = self.total_bytes.saturating_add(bytes);
            self.sized_count += 1;
        }
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            self.folders.insert(parent.to_path_buf());
        }
    }

    pub fn finish(self) -> FileDetailsSummary {
        let to_field = |set: HashSet<String>| match set.len() {
            0 => FieldSum::None,
            1 => FieldSum::Single(set.into_iter().next().unwrap_or_default()),
            n => FieldSum::Many(n),
        };
        let dims = match self.dims.len() {
            0 => None,
            1 => {
                let (w, h) = self.dims.into_iter().next().unwrap();
                Some(DimsSum::Single(w, h))
            }
            n => Some(DimsSum::Many(n)),
        };
        let (folder_name, single_folder_path) = match self.folders.len() {
            0 => (FieldSum::None, None),
            1 => {
                let p = self.folders.into_iter().next().unwrap();
                let name = p
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| p.to_string_lossy().into_owned());
                (FieldSum::Single(name), Some(p))
            }
            n => (FieldSum::Many(n), None),
        };
        FileDetailsSummary {
            count: self.count,
            date_min: self.date_min,
            date_max: self.date_max,
            camera: to_field(self.cameras),
            lens: to_field(self.lenses),
            iso: self.iso,
            aperture: self.aperture,
            shutter: self.shutter,
            focal_length: self.focal_length,
            dims,
            total_bytes: self.total_bytes,
            sized_count: self.sized_count,
            folder_name,
            single_folder_path,
            viewer_exif: None,
        }
    }
}

fn push_range(slot: &mut Option<(u32, u32)>, value: u32) {
    if value == 0 {
        return;
    }
    *slot = Some(match *slot {
        Some((lo, hi)) => (lo.min(value), hi.max(value)),
        None => (value, value),
    });
}

/// Reads header metadata for a single file on a background thread (Folder Overview).
pub fn read_file_header(path: &Path) -> FileHeaderInfo {
    let (size, modified_date) = match std::fs::metadata(path) {
        Ok(m) => {
            let secs = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as u128)
                .unwrap_or(0);
            (Some(m.len()), if secs > 0 { file_date(secs) } else { String::new() })
        }
        Err(_) => (None, String::new()),
    };
    let (taken, shot) = read_capture_info(path, None);
    let dims = read_image_dimensions(path, None);
    FileHeaderInfo {
        taken: taken.filter(|d| !d.is_empty()).unwrap_or(modified_date),
        shot,
        dims,
        size,
    }
}

// ============================================================================
// Rating & tag summary (from in-memory rating_cache)
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagEntry {
    pub full: String,
    /// Parent levels with trailing `/` (empty for top-level tags).
    pub parents: String,
    pub leaf: String,
    pub count: usize,
    pub total: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum StarsSum {
    #[default]
    None,
    Single(u8),
    Range {
        min: u8,
        max: u8,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RatingSummary {
    pub target_count: usize,
    /// `true`: explicitly selected images; `false`: cursor image preview when nothing is selected.
    pub is_selection: bool,
    pub single_name: Option<String>,
    pub stars: StarsSum,
    pub accepted: usize,
    pub rejected: usize,
    pub colors: Vec<(ColorLabel, usize)>,
    pub tags: Vec<TagEntry>,
    /// `Some((read, total))` while ratings for the selection are still being read from disk.
    pub reading: Option<(usize, usize)>,
    /// Selected images whose format can't store embedded tags while XMP sidecars are disabled.
    pub untaggable_count: usize,
}

fn summarize_ratings(
    targets: &[PathBuf],
    is_selection: bool,
    ratings: &HashMap<PathBuf, ImageRatingMeta>,
    unreadable: &HashSet<PathBuf>,
    ratings_pending: bool,
    sidecars_enabled: bool,
) -> RatingSummary {
    let target_count = targets.len();
    if target_count == 0 {
        return RatingSummary::default();
    }
    let untaggable_count = if sidecars_enabled || !is_selection {
        0
    } else {
        targets.iter().filter(|p| !supports_embedded_metadata(p)).count()
    };
    let single_name = (target_count == 1).then(|| {
        targets[0]
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| targets[0].to_string_lossy().into_owned())
    });

    let mut read_count = 0usize;
    let mut min_star: Option<u8> = None;
    let mut max_star: Option<u8> = None;
    let mut any_unrated = false;
    let mut accepted = 0usize;
    let mut rejected = 0usize;
    let mut color_counts: HashMap<ColorLabel, usize> = HashMap::new();
    let mut tag_counts: HashMap<String, (String, usize)> = HashMap::new();

    for path in targets {
        let Some(meta) = ratings.get(path) else {
            if unreadable.contains(path) {
                read_count += 1;
            }
            continue;
        };
        read_count += 1;
        if meta.rating > 0 {
            min_star = Some(min_star.map_or(meta.rating, |m| m.min(meta.rating)));
            max_star = Some(max_star.map_or(meta.rating, |m| m.max(meta.rating)));
        } else {
            any_unrated = true;
        }
        if meta.pick_label == PICK_ACCEPTED {
            accepted += 1;
        } else if meta.pick_label == PICK_REJECTED {
            rejected += 1;
        }
        if !meta.color.is_none() {
            *color_counts.entry(meta.color.clone()).or_default() += 1;
        }
        for tag in meta.tags.iter() {
            let key = tag.to_lowercase();
            tag_counts.entry(key).or_insert_with(|| (tag.clone(), 0)).1 += 1;
        }
    }

    let reading = (ratings_pending && read_count < target_count).then_some((read_count, target_count));

    let stars = match (min_star, max_star) {
        (None, _) => StarsSum::None,
        (Some(lo), Some(hi)) if lo == hi && !any_unrated => StarsSum::Single(lo),
        (Some(lo), Some(hi)) => StarsSum::Range {
            min: if any_unrated { 0 } else { lo },
            max: hi,
        },
        _ => StarsSum::None,
    };

    let mut colors: Vec<(ColorLabel, usize)> = color_counts.into_iter().collect();
    colors.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.name().cmp(b.0.name())));

    let mut tags: Vec<TagEntry> = tag_counts
        .into_values()
        .map(|(full, count)| {
            let (parents, leaf) = split_tag(&full);
            TagEntry { full, parents, leaf, count, total: target_count }
        })
        .collect();
    tags.sort_by(|a, b| {
        b.count
            .cmp(&a.count)
            .then_with(|| a.full.to_lowercase().cmp(&b.full.to_lowercase()))
    });

    RatingSummary {
        target_count,
        is_selection,
        single_name,
        stars,
        accepted,
        rejected,
        colors,
        tags,
        reading,
        untaggable_count,
    }
}

fn split_tag(tag: &str) -> (String, String) {
    match tag.rsplit_once('/') {
        Some((parent, leaf)) => (format!("{parent}/"), leaf.to_string()),
        None => (String::new(), tag.to_string()),
    }
}

// ============================================================================
// Properties panel state & caching
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PropertiesHit {
    Star(u8),
    Flag(u8),
    Color(ColorLabel),
    TagCount { tag: String, count: usize, total: usize },
    RemoveTag(String),
    AddPartialTag { full: String, truncated: bool },
    TagRow { full: String, truncated: bool },
    TagInput,
    Suggestion(usize),
    EnableSidecars,
    FolderRow { path: PathBuf, truncated: bool },
}

#[derive(Debug, Default)]
pub struct PropertiesState {
    targets: Vec<PathBuf>,
    pub ratings: RatingSummary,
    pub details: FileDetailsSummary,
    pub loading_details: bool,
    scroll: f32,
    content_h: f32,
    hovered: Option<PropertiesHit>,
    /// Inline tag input below the tags list (active only when images are selected).
    pub tag_input: SearchBarState,
    pub tag_input_focused: bool,
    suggestions: Vec<TagRow>,
    suggestion_idx: usize,
    /// Cache key `(selection_gen, rating_gen, is_library, items_len, sidecars)` to avoid redundant rebuilds.
    cache_key: Option<(u64, u64, bool, usize, bool)>,
    /// Cache key for single-image viewer Properties.
    viewer_cache_key: Option<(Option<PathBuf>, u64, bool, bool)>,
    /// True once stepping has stopped in the single-image viewer (or the user toggled Properties on).
    pub(crate) viewer_settled: bool,
    /// Latest Library `CatalogWorker::summarize` query ID (older replies are discarded).
    library_query_id: u64,
    /// In-memory header cache for Folder Overview, cleared when the folder changes/closes.
    overview_folder: Option<PathBuf>,
    overview_cache: HashMap<PathBuf, FileHeaderInfo>,
    overview_job_id: u64,
    overview_cancel: Option<Arc<AtomicBool>>,
}

impl PropertiesState {
    pub fn clear_overview_cache(&mut self) {
        self.cancel_overview_worker();
        self.overview_cache.clear();
        self.overview_folder = None;
        self.cache_key = None;
        self.loading_details = false;
        self.blur_tag_input();
    }

    pub(crate) fn viewer_settled(&self) -> bool {
        self.viewer_settled
    }

    pub fn invalidate(&mut self) {
        self.cache_key = None;
        self.viewer_cache_key = None;
    }

    pub fn blur_tag_input(&mut self) {
        self.tag_input_focused = false;
        self.tag_input.focused = false;
        self.tag_input.select_all = false;
        self.suggestions.clear();
        self.suggestion_idx = 0;
    }

    fn cancel_overview_worker(&mut self) {
        if let Some(flag) = self.overview_cancel.take() {
            flag.store(true, Ordering::Relaxed);
        }
    }

    fn clamp_scroll(&mut self, body_h: f32) {
        let max_scroll = (self.content_h - body_h).max(0.0);
        self.scroll = self.scroll.clamp(0.0, max_scroll);
    }
}

impl Drop for PropertiesState {
    fn drop(&mut self) {
        self.cancel_overview_worker();
    }
}

// ============================================================================
// Formatting helpers
// ============================================================================

fn format_date_range(min: Option<&str>, max: Option<&str>) -> Option<String> {
    let min = min?;
    let max = max.unwrap_or(min);
    fn short_dt(s: &str) -> &str {
        s.get(..16).unwrap_or(s)
    }
    fn short_day(s: &str) -> &str {
        s.get(..10).unwrap_or(s)
    }
    if min == max {
        Some(short_dt(min).to_string())
    } else if short_day(min) == short_day(max) {
        Some(short_day(min).to_string())
    } else {
        Some(format!("{} – {}", short_day(min), short_day(max)))
    }
}

fn format_aperture_tenths(v: u32) -> String {
    if v % 10 == 0 {
        format!("f/{}", v / 10)
    } else {
        format!("f/{}.{}", v / 10, v % 10)
    }
}

fn format_shutter_us(us: u32) -> String {
    if us == 0 {
        return String::new();
    }
    if us >= 1_000_000 {
        let secs = f64::from(us) / 1_000_000.0;
        if (secs - secs.round()).abs() < 0.05 {
            format!("{} s", secs.round() as u32)
        } else {
            format!("{secs:.1} s")
        }
    } else if us >= 400_000 {
        format!("{:.1} s", f64::from(us) / 1_000_000.0)
    } else {
        let denom = (1_000_000.0 / f64::from(us)).round().max(1.0) as u32;
        format!("1/{denom} s")
    }
}

fn format_shutter_range(lo: u32, hi: u32) -> String {
    if lo == hi {
        format_shutter_us(lo)
    } else {
        let a = format_shutter_us(lo);
        let b = format_shutter_us(hi);
        let a_no_s = a.strip_suffix(" s").unwrap_or(&a);
        format!("{a_no_s}–{b}")
    }
}

fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

fn detail_rows(d: &FileDetailsSummary, target_count: usize) -> Vec<(&'static str, String, Option<PathBuf>)> {
    let mut rows = Vec::with_capacity(10);
    if let Some(date) = format_date_range(d.date_min.as_deref(), d.date_max.as_deref()) {
        rows.push(("Date", date, None));
    }
    if let Some(ve) = &d.viewer_exif {
        if let Some(c) = &ve.camera {
            rows.push(("Camera", c.clone(), None));
        }
        if let Some(l) = &ve.lens {
            rows.push(("Lens", l.clone(), None));
        }
        if let Some(iso) = &ve.iso {
            rows.push(("ISO", iso.clone(), None));
        }
        if let Some(ap) = &ve.aperture {
            rows.push(("Aperture", ap.clone(), None));
        }
        if let Some(sh) = &ve.shutter {
            rows.push(("Shutter", sh.clone(), None));
        }
        if let Some(fl) = &ve.focal_length {
            rows.push(("Focal", fl.clone(), None));
        }
    } else {
        match &d.camera {
            FieldSum::Single(c) => rows.push(("Camera", c.clone(), None)),
            FieldSum::Many(n) => rows.push(("Camera", format!("{n} cameras"), None)),
            FieldSum::None => {}
        }
        match &d.lens {
            FieldSum::Single(l) => rows.push(("Lens", l.clone(), None)),
            FieldSum::Many(n) => rows.push(("Lens", format!("{n} lenses"), None)),
            FieldSum::None => {}
        }
        if let Some((lo, hi)) = d.iso {
            let s = if lo == hi { format!("{lo}") } else { format!("{lo}–{hi}") };
            rows.push(("ISO", s, None));
        }
        if let Some((lo, hi)) = d.aperture {
            let s = if lo == hi {
                format_aperture_tenths(lo)
            } else {
                format!("{}–{}", format_aperture_tenths(lo), format_aperture_tenths(hi))
            };
            rows.push(("Aperture", s, None));
        }
        if let Some((lo, hi)) = d.shutter {
            rows.push(("Shutter", format_shutter_range(lo, hi), None));
        }
        if let Some((lo, hi)) = d.focal_length {
            let s = if lo == hi { format!("{lo} mm") } else { format!("{lo}–{hi} mm") };
            rows.push(("Focal", s, None));
        }
    }
    match &d.dims {
        Some(DimsSum::Single(w, h)) => rows.push(("Dimensions", format!("{w} × {h}"), None)),
        Some(DimsSum::Many(n)) => rows.push(("Dimensions", format!("{n} sizes"), None)),
        None => {}
    }
    if d.sized_count > 0 {
        let text = if target_count > 1 {
            format!("{} total", format_bytes(d.total_bytes))
        } else {
            format_bytes(d.total_bytes)
        };
        rows.push(("Size", text, None));
    }
    match &d.folder_name {
        FieldSum::Single(name) => rows.push(("Folder", name.clone(), d.single_folder_path.clone())),
        FieldSum::Many(n) => rows.push(("Folder", format!("{n} folders"), None)),
        FieldSum::None => {}
    }
    rows
}

// ============================================================================
// AppCore integration
// ============================================================================

struct PropsLayout {
    rect: DipRect,
    side: PanelSide,
    close_rect: DipRect,
    body: DipRect,
    content_w: f32,
}

impl PropsLayout {
    fn new(rect: DipRect, close_rect: DipRect, side: PanelSide) -> Self {
        let body_top = rect.top + PANEL_TITLE_H;
        let body = DipRect::new(rect.left, body_top, rect.width(), (rect.bottom - body_top).max(0.0));
        let content_w = (rect.width() - PAD_X * 2.0 - 6.0).max(40.0);
        Self { rect, side, close_rect, body, content_w }
    }
}

/// Interactive hitboxes collected while building the Properties panel layout.
struct BuiltContent {
    shapes: Vec<Shape>,
    hits: Vec<(DipRect, PropertiesHit)>,
    total_h: f32,
}

impl AppCore {
    /// Marks that the user just stepped to another image in the single-image viewer, deferring
    /// Properties updates until stepping stops so ~2 ms stepping stays untouched.
    pub fn mark_viewer_stepping(&mut self) {
        if self.overview.is_none() {
            self.properties.viewer_settled = false;
        }
    }

    /// Called once stepping settles in the single-image viewer (`TIMER_PREFETCH_PROMOTE`).
    /// Returns `true` if Properties is visible and was refreshed.
    pub fn settle_viewer_properties(&mut self) -> bool {
        self.properties.viewer_settled = true;
        if self.overview.is_none() && self.is_panel_visible(PanelId::Properties) {
            self.sync_properties();
            true
        } else {
            false
        }
    }

    /// Recalculates Properties summary only when selection, cursor, or ratings have changed.
    /// Never called inside `render()` / `panels()`.
    pub fn sync_properties(&mut self) {
        if !self.is_panel_visible(PanelId::Properties) {
            return;
        }
        let Some(ov) = self.overview.as_ref() else {
            self.sync_viewer_properties_inner();
            return;
        };
        let is_library = self.library.is_some();
        let sidecars = self.config.enable_xmp_sidecars;
        let key = (
            ov.ui.change_gen(),
            self.rating_gen,
            is_library,
            self.folder_index.items.len(),
            sidecars,
        );
        if self.properties.cache_key == Some(key) {
            return;
        }
        self.properties.cache_key = Some(key);

        let (targets, is_selection) = if ov.ui.selected_count() > 0 {
            (ov.ui.selected_paths(&self.folder_index.items), true)
        } else if let Some(path) = ov.ui.cursor().and_then(|i| self.folder_index.items.get(i)) {
            (vec![path.clone()], false)
        } else {
            (Vec::new(), false)
        };

        let selection_changed = targets != self.properties.targets;
        let ratings_pending = ov.ratings_left > 0
            || self.library.as_ref().map_or(true, |l| l.is_scanning());
        self.properties.ratings = summarize_ratings(
            &targets,
            is_selection,
            &self.rating_cache,
            &self.unreadable_ratings,
            ratings_pending,
            sidecars,
        );
        if !is_selection || targets.is_empty() {
            self.properties.blur_tag_input();
        } else if self.properties.tag_input_focused {
            self.properties.targets = targets.clone();
            self.refresh_properties_suggestions();
        }

        if !selection_changed && (!self.properties.loading_details || targets.is_empty()) {
            return;
        }
        self.properties.targets = targets.clone();
        if selection_changed {
            self.properties.scroll = 0.0;
            self.properties.hovered = None;
            if self.properties.tag_input_focused {
                self.refresh_properties_suggestions();
            }
        }

        if targets.is_empty() {
            self.properties.cancel_overview_worker();
            self.properties.details = FileDetailsSummary::default();
            self.properties.loading_details = false;
            return;
        }

        if let Some(lib) = self.library.as_ref() {
            self.properties.cancel_overview_worker();
            let id = crate::core::library::next_id();
            self.properties.library_query_id = id;
            self.properties.loading_details = true;
            lib.worker.summarize(id, targets);
        } else {
            // Folder Overview: use in-memory cache and read missing headers in background after a
            // short settle pause so rapid arrow-key stepping opens zero files.
            if self.properties.overview_folder != self.folder_index.folder {
                self.properties.clear_overview_cache();
                self.properties.overview_folder = self.folder_index.folder.clone();
            }
            self.properties.cancel_overview_worker();
            self.recompute_overview_details();
            let missing: Vec<PathBuf> = targets
                .into_iter()
                .filter(|p| !self.properties.overview_cache.contains_key(p))
                .collect();
            if missing.is_empty() {
                self.properties.loading_details = false;
                return;
            }
            let Some(tasks) = self.tasks.clone() else {
                self.properties.loading_details = false;
                return;
            };
            let id = crate::core::library::next_id();
            let cancel = Arc::new(AtomicBool::new(false));
            self.properties.overview_job_id = id;
            self.properties.overview_cancel = Some(Arc::clone(&cancel));
            self.properties.loading_details = true;
            let _ = std::thread::Builder::new()
                .name("imgview-props".into())
                .spawn(move || {
                    // Wait briefly until selection settles.
                    let mut waited = 0u64;
                    while waited < OVERVIEW_SETTLE_MS {
                        if cancel.load(Ordering::Relaxed) {
                            return;
                        }
                        std::thread::sleep(Duration::from_millis(15));
                        waited += 15;
                    }
                    let mut batch = Vec::with_capacity(OVERVIEW_CHUNK);
                    for path in missing {
                        if cancel.load(Ordering::Relaxed) {
                            return;
                        }
                        let info = read_file_header(&path);
                        batch.push((path, info));
                        if batch.len() >= OVERVIEW_CHUNK {
                            let entries = std::mem::take(&mut batch);
                            tasks(TaskMessage::OverviewHeaders { id, entries, done: false });
                        }
                    }
                    if !cancel.load(Ordering::Relaxed) {
                        tasks(TaskMessage::OverviewHeaders { id, entries: batch, done: true });
                    }
                });
        }
    }

    fn recompute_overview_details(&mut self) {
        let mut acc = DetailsAccumulator::default();
        for path in &self.properties.targets {
            if let Some(info) = self.properties.overview_cache.get(path) {
                acc.push(path, &info.taken, &info.shot, info.dims, info.size);
            }
        }
        self.properties.details = acc.finish();
    }

    /// Fills Properties for the viewed image purely from already-loaded in-memory state
    /// (`current_meta` + `rating_cache`), performing zero disk I/O. Only runs once stepping stops.
    fn sync_viewer_properties_inner(&mut self) {
        if !self.properties.viewer_settled() {
            return;
        }
        let sidecars = self.config.enable_xmp_sidecars;
        let has_meta = self.current_meta.is_some();
        let key = (self.current_path.clone(), self.rating_gen, has_meta, sidecars);
        if self.properties.viewer_cache_key == Some(key.clone()) {
            return;
        }
        self.properties.viewer_cache_key = Some(key);
        self.properties.cancel_overview_worker();

        let targets: Vec<PathBuf> = self.current_path.iter().cloned().collect();
        let target_changed = targets != self.properties.targets;
        self.properties.ratings = summarize_ratings(
            &targets,
            !targets.is_empty(),
            &self.rating_cache,
            &self.unreadable_ratings,
            false,
            sidecars,
        );
        self.properties.targets = targets.clone();
        if target_changed {
            self.properties.scroll = 0.0;
            self.properties.hovered = None;
            if targets.is_empty() {
                self.properties.blur_tag_input();
            } else if self.properties.tag_input_focused {
                self.refresh_properties_suggestions();
            }
        } else if self.properties.tag_input_focused {
            self.refresh_properties_suggestions();
        }

        let Some(path) = targets.first() else {
            self.properties.details = FileDetailsSummary::default();
            self.properties.loading_details = false;
            return;
        };
        let mut details = FileDetailsSummary {
            count: 1,
            folder_name: path
                .parent()
                .and_then(|p| p.file_name())
                .map(|n| FieldSum::Single(n.to_string_lossy().into_owned()))
                .unwrap_or(FieldSum::None),
            single_folder_path: path.parent().map(Path::to_path_buf),
            ..Default::default()
        };
        if let Some(meta) = self.current_meta.as_ref() {
            let (w, h) = meta.base_orientation.effective_dimensions(meta.natural_width, meta.natural_height);
            if w > 0 && h > 0 {
                details.dims = Some(DimsSum::Single(w, h));
            }
            if meta.file_size_bytes > 0 {
                details.total_bytes = meta.file_size_bytes;
                details.sized_count = 1;
            }
            if let Some(date) = meta.date_label.as_ref() {
                details.date_min = Some(date.clone());
                details.date_max = Some(date.clone());
            }
            details.viewer_exif = Some(meta.exif_details.clone());
        }
        self.properties.details = details;
        self.properties.loading_details = false;
    }

    /// Applies an answer from `CatalogWorker::summarize`, discarding stale responses.
    pub(crate) fn apply_library_details(&mut self, reply: DetailsReply) -> bool {
        if reply.id != self.properties.library_query_id {
            return false;
        }
        self.properties.details = reply.summary;
        self.properties.loading_details = false;
        true
    }

    /// Applies a chunk of Folder Overview header reads from the background thread.
    pub(crate) fn apply_overview_headers(
        &mut self,
        id: u64,
        entries: Vec<(PathBuf, FileHeaderInfo)>,
        done: bool,
    ) -> bool {
        if self.overview.is_none() || self.library.is_some() {
            return false;
        }
        for (path, info) in entries {
            self.properties.overview_cache.insert(path, info);
        }
        if id != self.properties.overview_job_id {
            return false;
        }
        self.recompute_overview_details();
        if done {
            self.properties.loading_details = false;
            self.properties.overview_cancel = None;
        }
        true
    }

    fn properties_layout(&self, client_w_dip: f32, client_h_dip: f32) -> Option<PropsLayout> {
        let p = self.panel_layout(client_w_dip, client_h_dip).get(PanelId::Properties)?.clone();
        Some(PropsLayout::new(p.rect, p.close_rect, p.side))
    }

    pub fn is_over_properties(&self, client_w_dip: f32, client_h_dip: f32, x: f32, y: f32) -> bool {
        self.properties_layout(client_w_dip, client_h_dip)
            .is_some_and(|l| l.rect.contains(x, y))
    }

    pub fn properties_scroll(&mut self, client_w_dip: f32, client_h_dip: f32, delta_rows: f32) -> bool {
        let Some(layout) = self.properties_layout(client_w_dip, client_h_dip) else {
            return false;
        };
        let built = self.build_properties_content(&layout);
        self.properties.content_h = built.total_h;
        let before = self.properties.scroll;
        self.properties.scroll += delta_rows * 28.0;
        self.properties.clamp_scroll(layout.body.height());
        (self.properties.scroll - before).abs() > 0.1
    }

    pub fn properties_hover(&mut self, client_w_dip: f32, client_h_dip: f32, x: f32, y: f32) -> bool {
        let next = self
            .properties_layout(client_w_dip, client_h_dip)
            .filter(|l| l.body.contains(x, y))
            .and_then(|l| {
                let built = self.build_properties_content(&l);
                built.hits.into_iter().find(|(r, _)| r.contains(x, y)).map(|(_, h)| h)
            });
        std::mem::replace(&mut self.properties.hovered, next.clone()) != next
    }

    /// Whether the inline tag input in Properties currently owns keyboard text input.
    pub fn has_properties_text_focus(&self) -> bool {
        self.properties.tag_input_focused
            && self.is_panel_visible(PanelId::Properties)
            && self.properties.ratings.is_selection
            && self.properties.ratings.target_count > 0
            && !self.is_popup_open()
            && !self.settings.open
            && self.compare.is_none()
    }

    fn can_edit_in_properties(&self) -> bool {
        self.properties.ratings.is_selection && self.properties.ratings.target_count > 0
    }

    fn refresh_properties_suggestions(&mut self) {
        if !self.properties.tag_input_focused || !self.can_edit_in_properties() {
            self.properties.suggestions.clear();
            self.properties.suggestion_idx = 0;
            return;
        }
        let query = self.properties.tag_input.query.clone();
        let typed_empty = query.trim().is_empty();
        let mut rows = build_tag_rows(
            &self.folder_index.all_items,
            &self.properties.targets,
            &self.rating_cache,
            &self.config.recent_tags,
            &query,
        );
        // Prefer tags not yet on every selected image; when typing, show exact/new matches too.
        rows.retain(|r| r.is_new || r.state != RowState::On || !typed_empty);
        rows.truncate(MAX_SUGGESTIONS);
        self.properties.suggestions = rows;
        if self.properties.suggestions.is_empty() {
            self.properties.suggestion_idx = 0;
        } else {
            self.properties.suggestion_idx =
                self.properties.suggestion_idx.min(self.properties.suggestions.len() - 1);
        }
    }

    fn commit_properties_tag_suggestion(&mut self, index: Option<usize>) -> PopupOutcome {
        if !self.can_edit_in_properties() {
            self.properties.blur_tag_input();
            return PopupOutcome::Redraw;
        }
        let tags = if let Some(row) = index.and_then(|i| self.properties.suggestions.get(i)) {
            parse_tag_input(&row.tag)
        } else {
            parse_tag_input(&self.properties.tag_input.query)
        };
        if tags.is_empty() {
            return PopupOutcome::Redraw;
        }
        self.properties.tag_input.query.clear();
        self.properties.tag_input.cursor = 0;
        self.properties.tag_input.select_all = false;
        self.properties.suggestion_idx = 0;
        self.refresh_properties_suggestions();
        PopupOutcome::Edit(RatingEdit::AddTags(tags))
    }

    /// Handles keys while the Properties inline tag input has focus.
    pub fn properties_text_key(&mut self, key: &TextKey) -> PopupOutcome {
        if !self.has_properties_text_focus() {
            self.properties.blur_tag_input();
            return PopupOutcome::Redraw;
        }
        match key {
            TextKey::Escape => {
                self.properties.blur_tag_input();
                self.panels.focus = UiFocus::Grid;
                PopupOutcome::Redraw
            }
            TextKey::Up => {
                if !self.properties.suggestions.is_empty() {
                    self.properties.suggestion_idx =
                        self.properties.suggestion_idx.saturating_sub(1);
                }
                PopupOutcome::Redraw
            }
            TextKey::Down => {
                if !self.properties.suggestions.is_empty() {
                    let last = self.properties.suggestions.len() - 1;
                    self.properties.suggestion_idx = (self.properties.suggestion_idx + 1).min(last);
                }
                PopupOutcome::Redraw
            }
            TextKey::Enter => {
                let idx = (!self.properties.suggestions.is_empty())
                    .then_some(self.properties.suggestion_idx);
                self.commit_properties_tag_suggestion(idx)
            }
            _ => {
                if self.properties.tag_input.edit(key) {
                    self.properties.suggestion_idx = 0;
                    self.refresh_properties_suggestions();
                }
                PopupOutcome::Redraw
            }
        }
    }

    /// Handles clicking inside the Properties panel body. Returns `Some(outcome)` if inside panel.
    pub fn properties_click(
        &mut self,
        client_w_dip: f32,
        client_h_dip: f32,
        x: f32,
        y: f32,
        exclude: bool,
    ) -> Option<PopupOutcome> {
        let layout = self.properties_layout(client_w_dip, client_h_dip)?;
        if !layout.rect.contains(x, y) {
            self.properties.blur_tag_input();
            return None;
        }
        self.panels.focus = UiFocus::Panel(PanelId::Properties);
        if !layout.body.contains(x, y) {
            self.properties.blur_tag_input();
            return Some(PopupOutcome::Redraw);
        }
        let built = self.build_properties_content(&layout);
        let hit = built.hits.into_iter().find(|(r, _)| r.contains(x, y)).map(|(_, h)| h);
        let can_edit = self.can_edit_in_properties();

        match hit {
            Some(PropertiesHit::TagInput) if can_edit => {
                self.search_bar.focused = false;
                self.properties.tag_input_focused = true;
                self.properties.tag_input.focused = true;
                self.properties.tag_input.cursor = self.properties.tag_input.query.chars().count();
                self.properties.tag_input.select_all = false;
                self.refresh_properties_suggestions();
                Some(PopupOutcome::Redraw)
            }
            Some(PropertiesHit::Suggestion(idx)) if can_edit => {
                Some(self.commit_properties_tag_suggestion(Some(idx)))
            }
            Some(PropertiesHit::Star(n)) if can_edit => {
                self.properties.blur_tag_input();
                Some(PopupOutcome::Edit(RatingEdit::Stars(n)))
            }
            Some(PropertiesHit::Flag(flag)) if can_edit => {
                self.properties.blur_tag_input();
                Some(PopupOutcome::Edit(RatingEdit::Flag(flag)))
            }
            Some(PropertiesHit::Color(label)) if can_edit => {
                self.properties.blur_tag_input();
                Some(PopupOutcome::Edit(RatingEdit::Color(label)))
            }
            Some(PropertiesHit::RemoveTag(tag)) if can_edit => {
                self.properties.blur_tag_input();
                Some(PopupOutcome::Edit(RatingEdit::RemoveTag(tag)))
            }
            Some(PropertiesHit::AddPartialTag { full, .. }) if can_edit => {
                self.properties.blur_tag_input();
                Some(PopupOutcome::Edit(RatingEdit::AddTags(vec![full])))
            }
            Some(PropertiesHit::TagCount { tag, .. }) => {
                self.properties.blur_tag_input();
                self.narrow_selection_by_tag(&tag, exclude);
                Some(PopupOutcome::Redraw)
            }
            Some(PropertiesHit::EnableSidecars) => {
                self.config.enable_xmp_sidecars = true;
                self.save_config();
                self.properties.invalidate();
                self.sync_properties();
                Some(PopupOutcome::Toast("XMP sidecar files enabled".to_string()))
            }
            _ => {
                self.properties.blur_tag_input();
                Some(PopupOutcome::Redraw)
            }
        }
    }

    /// Narrows the current grid selection to images with `tag` (or without `tag` when `exclude`).
    pub fn narrow_selection_by_tag(&mut self, tag: &str, exclude: bool) -> bool {
        let Some(ov) = self.overview.as_mut() else {
            return false;
        };
        if !self.properties.ratings.is_selection || self.properties.targets.len() <= 1 {
            return false;
        }
        let wanted: HashSet<PathBuf> = self
            .properties
            .targets
            .iter()
            .filter(|p| {
                let has = self
                    .rating_cache
                    .get(*p)
                    .is_some_and(|m| m.tags.contains(tag));
                if exclude { !has } else { has }
            })
            .cloned()
            .collect();
        if wanted.is_empty() {
            return false;
        }
        let first_idx = self
            .folder_index
            .items
            .iter()
            .position(|p| wanted.contains(p));
        ov.ui.select(wanted);
        if let Some(idx) = first_idx {
            ov.ui.focus(&self.folder_index.items, idx);
        }
        self.sync_properties();
        true
    }

    /// Keyboard navigation while the Properties panel has focus.
    pub fn properties_key(&mut self, key: &TextKey, client_w_dip: f32, client_h_dip: f32) -> bool {
        let Some(layout) = self.properties_layout(client_w_dip, client_h_dip) else {
            self.panels.focus = UiFocus::Grid;
            return false;
        };
        match key {
            TextKey::Escape => {
                self.panels.focus = UiFocus::Grid;
                true
            }
            TextKey::Down => self.properties_scroll(client_w_dip, client_h_dip, 1.5),
            TextKey::Up => self.properties_scroll(client_w_dip, client_h_dip, -1.5),
            TextKey::Home => {
                let before = self.properties.scroll;
                self.properties.scroll = 0.0;
                before > 0.1
            }
            TextKey::End => {
                let built = self.build_properties_content(&layout);
                self.properties.content_h = built.total_h;
                let before = self.properties.scroll;
                self.properties.scroll = (built.total_h - layout.body.height()).max(0.0);
                (self.properties.scroll - before).abs() > 0.1
            }
            _ => false,
        }
    }

    /// Tooltip when hovering a hierarchical/truncated tag, partial tag count, or truncated folder.
    pub fn properties_tip(&self, client_w_dip: f32, client_h_dip: f32, x: f32, y: f32) -> Option<TooltipState> {
        let layout = self.properties_layout(client_w_dip, client_h_dip)?;
        if !layout.body.contains(x, y) {
            return None;
        }
        let built = self.build_properties_content(&layout);
        let (rect, hit) = built.hits.into_iter().find(|(r, _)| r.contains(x, y))?;
        let text = match hit {
            PropertiesHit::TagCount { tag, count, total } => {
                let without = total.saturating_sub(count);
                format!("Click: select {count} with {tag}  •  Alt+click: {without} without")
            }
            PropertiesHit::RemoveTag(tag) => format!("Remove tag {tag}"),
            PropertiesHit::AddPartialTag { full, .. } => {
                format!("Click to add {full} to all {} selected", self.properties.ratings.target_count)
            }
            PropertiesHit::TagRow { full, truncated } if full.contains('/') || truncated => full,
            PropertiesHit::FolderRow { path, .. } => path.to_string_lossy().into_owned(),
            _ => return None,
        };
        Some(TooltipState {
            text,
            anchor_x_dip: (rect.left + rect.right) * 0.5,
            anchor_y_dip: rect.bottom,
            below: true,
        })
    }

    /// Builds the Properties panel shapes for rendering (uses cached summaries only).
    pub(crate) fn properties_panel(&self, client_w_dip: f32, client_h_dip: f32) -> Option<Panel> {
        let layout = self.properties_layout(client_w_dip, client_h_dip)?;
        let r = layout.rect;
        let mut p = Panel { card: r, shapes: Vec::with_capacity(96) };
        p.boxed(r, 0.0, Some(Ink::Card), None);

        // Focus indicator along the top edge.
        if self.panels.focus == UiFocus::Panel(PanelId::Properties) {
            p.boxed(DipRect::new(r.left, r.top, r.width(), 2.0), 0.0, Some(Ink::AccentBorder), None);
        }

        // Header.
        let title_rect = DipRect::new(
            r.left + PAD_X,
            r.top,
            (layout.close_rect.left - r.left - PAD_X - 4.0).max(20.0),
            PANEL_TITLE_H,
        );
        p.text(title_rect, "Properties", TextStyle::Title, Ink::Text);
        if self.panels.close_hovered == Some(PanelId::Properties) {
            p.boxed(layout.close_rect, 4.0, Some(Ink::Hover), None);
        }
        p.text(layout.close_rect, "✕", TextStyle::SmallCenter, Ink::Muted);
        p.boxed(
            DipRect::new(r.left, r.top + PANEL_TITLE_H - 1.0, r.width(), 1.0),
            0.0,
            Some(Ink::Border),
            None,
        );

        // Body content.
        let built = self.build_properties_content(&layout);
        p.shapes.extend(built.shapes);

        // Scrollbar thumb when content overflows vertically.
        let body_h = layout.body.height();
        if built.total_h > body_h && body_h > 20.0 {
            let scroll = self.properties.scroll.clamp(0.0, (built.total_h - body_h).max(0.0));
            let ratio = body_h / built.total_h;
            let thumb_h = (body_h * ratio).max(24.0);
            let max_scroll = (built.total_h - body_h).max(1.0);
            let thumb_y = layout.body.top + (scroll / max_scroll) * (body_h - thumb_h);
            p.boxed(DipRect::new(r.right - 5.0, thumb_y, 3.0, thumb_h), 1.5, Some(Ink::Dim), None);
        }

        // Inner vertical divider border.
        let border_x = match layout.side {
            PanelSide::Left => r.right - 1.0,
            PanelSide::Right => r.left,
        };
        p.boxed(DipRect::new(border_x, r.top, 1.0, r.height()), 0.0, Some(Ink::Border), None);
        Some(p)
    }

    fn build_properties_content(&self, layout: &PropsLayout) -> BuiltContent {
        let mut shapes = Vec::with_capacity(64);
        let mut hits = Vec::with_capacity(24);
        let x = layout.rect.left + PAD_X;
        let w = layout.content_w;
        let body_top = layout.body.top;
        let body_bottom = layout.body.bottom;
        let scroll = self.properties.scroll;
        let mut y = 8.0_f32;

        let visible = |top: f32, h: f32| {
            let sy = body_top + top - scroll;
            sy + h > body_top && sy < body_bottom
        };
        let to_rect = |rx: f32, top: f32, rw: f32, rh: f32| DipRect::new(rx, body_top + top - scroll, rw, rh);

        let ratings = &self.properties.ratings;
        let can_edit = ratings.is_selection && ratings.target_count > 0;
        if ratings.target_count == 0 {
            if visible(y, 24.0) {
                shapes.push(Shape::Text {
                    rect: to_rect(x, y, w, 24.0),
                    text: "No image selected".to_string(),
                    style: TextStyle::Body,
                    ink: Ink::Muted,
                });
            }
            y += 28.0;
            // Show disabled tag input so the user knows to select images first.
            if visible(y, INPUT_H) {
                let ir = to_rect(x, y, w, INPUT_H);
                shapes.push(Shape::Box {
                    rect: ir,
                    radius: 6.0,
                    fill: Some(Ink::Pill),
                    stroke: Some((Ink::Border, 0.8)),
                });
                shapes.push(Shape::Input {
                    rect: DipRect::new(ir.left + 8.0, ir.top, (ir.width() - 16.0).max(20.0), ir.height()),
                    text: String::new(),
                    placeholder: "Select images to change their tags".to_string(),
                    cursor: 0,
                    select_all: false,
                    focused: false,
                });
            }
            return BuiltContent { shapes, hits, total_h: y + INPUT_H + 16.0 };
        }

        // 1. Name / selection count.
        let heading = match &ratings.single_name {
            Some(name) => fit(name, TextStyle::Body, w, self.config.long_names),
            None => format!("{} images selected", ratings.target_count),
        };
        if visible(y, 22.0) {
            shapes.push(Shape::Text {
                rect: to_rect(x, y, w, 22.0),
                text: heading,
                style: TextStyle::Body,
                ink: Ink::Text,
            });
        }
        y += 22.0;
        if !ratings.is_selection {
            if visible(y, 16.0) {
                shapes.push(Shape::Text {
                    rect: to_rect(x, y, w, 16.0),
                    text: "Cursor preview".to_string(),
                    style: TextStyle::Small,
                    ink: Ink::Dim,
                });
            }
            y += 18.0;
        }

        // 2. Stars (clickable when images are selected).
        let hovered_star = match self.properties.hovered {
            Some(PropertiesHit::Star(n)) if can_edit => Some(n),
            _ => None,
        };
        if can_edit {
            let star_w = 18.0;
            if visible(y, 22.0) {
                let single = match ratings.stars {
                    StarsSum::Single(n) => Some(n),
                    _ => None,
                };
                for n in 1..=5u8 {
                    let sr = to_rect(x + f32::from(n - 1) * star_w, y, star_w, 22.0);
                    let filled = hovered_star.map_or_else(
                        || single.is_some_and(|s| n <= s),
                        |h| n <= h,
                    );
                    let ink = if filled { Ink::Gold } else { Ink::Dim };
                    shapes.push(Shape::Text {
                        rect: sr,
                        text: if filled { "★".to_string() } else { "☆".to_string() },
                        style: TextStyle::BodyCenter,
                        ink,
                    });
                    hits.push((sr, PropertiesHit::Star(n)));
                }
                if let StarsSum::Range { min, max } = ratings.stars {
                    let rx = x + 5.0 * star_w + 6.0;
                    let rw = (x + w - rx).max(0.0);
                    if rw > 24.0 {
                        shapes.push(Shape::Text {
                            rect: to_rect(rx, y, rw, 22.0),
                            text: format!("{min}–{max}"),
                            style: TextStyle::Small,
                            ink: Ink::Muted,
                        });
                    }
                }
            }
            y += 24.0;
        } else {
            let (stars_text, stars_ink) = match ratings.stars {
                StarsSum::None => ("☆☆☆☆☆".to_string(), Ink::Dim),
                StarsSum::Single(n) => {
                    let filled = usize::from(n.min(5));
                    (format!("{}{}", "★".repeat(filled), "☆".repeat(5 - filled)), Ink::Gold)
                }
                StarsSum::Range { min, max } => (format!("{min}–{max} ★"), Ink::Gold),
            };
            if visible(y, 20.0) {
                shapes.push(Shape::Text {
                    rect: to_rect(x, y, w, 20.0),
                    text: stars_text,
                    style: TextStyle::Body,
                    ink: stars_ink,
                });
            }
            y += 22.0;
        }

        // 3. Flag buttons (clickable when images are selected; summary only otherwise).
        if can_edit {
            if visible(y, 22.0) {
                let all_acc = ratings.accepted == ratings.target_count;
                let all_rej = ratings.rejected == ratings.target_count;
                let acc_label = if ratings.target_count > 1 && ratings.accepted > 0 && !all_acc {
                    format!("Accept ({})", ratings.accepted)
                } else {
                    "Accept".to_string()
                };
                let rej_label = if ratings.target_count > 1 && ratings.rejected > 0 && !all_rej {
                    format!("Reject ({})", ratings.rejected)
                } else {
                    "Reject".to_string()
                };
                let mut bx = x;
                for (flag, label, active, ink) in [
                    (PICK_ACCEPTED, acc_label, all_acc, Ink::Green),
                    (PICK_REJECTED, rej_label, all_rej, Ink::Red),
                ] {
                    let bw = (text_width(&label, TextStyle::SmallCenter) + 14.0).min((w - 6.0) * 0.5);
                    let br = to_rect(bx, y, bw, 22.0);
                    let hit = PropertiesHit::Flag(flag);
                    let hovered = self.properties.hovered.as_ref() == Some(&hit);
                    let fill = if active || hovered { Ink::Hover } else { Ink::Pill };
                    let stroke = if active {
                        Some((ink, 1.1))
                    } else if hovered {
                        Some((Ink::AccentBorder, 1.0))
                    } else {
                        None
                    };
                    shapes.push(Shape::Box { rect: br, radius: 4.0, fill: Some(fill), stroke });
                    shapes.push(Shape::Text {
                        rect: br,
                        text: label,
                        style: TextStyle::SmallCenter,
                        ink: if active { ink } else if hovered { Ink::Text } else { Ink::Muted },
                    });
                    hits.push((br, hit));
                    bx += bw + 6.0;
                }
            }
            y += 26.0;
        } else {
            let mut flag_parts: Vec<(String, Ink)> = Vec::new();
            if ratings.accepted > 0 {
                flag_parts.push(("Accepted".to_string(), Ink::Green));
            } else if ratings.rejected > 0 {
                flag_parts.push(("Rejected".to_string(), Ink::Red));
            }
            if !flag_parts.is_empty() {
                if visible(y, 18.0) {
                    let (text, ink) = &flag_parts[0];
                    shapes.push(Shape::Text {
                        rect: to_rect(x, y, w, 18.0),
                        text: text.clone(),
                        style: TextStyle::Small,
                        ink: *ink,
                    });
                }
                y += 20.0;
            }
        }

        // 4. Colour labels (5 clickable swatches when images are selected).
        if can_edit {
            if visible(y, 22.0) {
                let mut cx = x;
                for label in &ColorLabel::ASSIGNABLE {
                    let sr = to_rect(cx, y, 22.0, 22.0);
                    let hit = PropertiesHit::Color(label.clone());
                    let hovered = self.properties.hovered.as_ref() == Some(&hit);
                    let all_on = ratings
                        .colors
                        .iter()
                        .any(|(c, n)| c == label && *n == ratings.target_count);
                    let some_on = ratings.colors.iter().any(|(c, _)| c == label);
                    let (mx, my) = ((sr.left + sr.right) * 0.5, (sr.top + sr.bottom) * 0.5);
                    if all_on || hovered {
                        let ring_ink = if all_on { Ink::Text } else { Ink::Muted };
                        shapes.push(Shape::Box {
                            rect: DipRect::new(mx - 8.5, my - 8.5, 17.0, 17.0),
                            radius: 8.5,
                            fill: None,
                            stroke: Some((ring_ink, 1.2)),
                        });
                    } else if some_on {
                        shapes.push(Shape::Box {
                            rect: DipRect::new(mx - 8.5, my - 8.5, 17.0, 17.0),
                            radius: 8.5,
                            fill: None,
                            stroke: Some((Ink::Dim, 1.0)),
                        });
                    }
                    shapes.push(Shape::Box {
                        rect: DipRect::new(mx - 5.5, my - 5.5, 11.0, 11.0),
                        radius: 5.5,
                        fill: label.rgb().map(Ink::Rgb),
                        stroke: None,
                    });
                    hits.push((sr, hit));
                    cx += 24.0;
                }
            }
            y += 24.0;
        } else if !ratings.colors.is_empty() {
            if visible(y, 18.0) {
                let (label, _) = &ratings.colors[0];
                let dot_r = 4.0;
                let cy = body_top + y - scroll + 9.0;
                shapes.push(Shape::Box {
                    rect: DipRect::new(x, cy - dot_r, dot_r * 2.0, dot_r * 2.0),
                    radius: dot_r,
                    fill: label.rgb().map(Ink::Rgb),
                    stroke: None,
                });
                shapes.push(Shape::Text {
                    rect: to_rect(x + 12.0, y, (w - 12.0).max(0.0), 18.0),
                    text: label.name().to_string(),
                    style: TextStyle::Small,
                    ink: Ink::Text,
                });
            }
            y += 20.0;
        }

        // Divider before Tags.
        y += 4.0;
        if visible(y, 1.0) {
            shapes.push(Shape::Box {
                rect: to_rect(x, y, w, 1.0),
                radius: 0.0,
                fill: Some(Ink::Border),
                stroke: None,
            });
        }
        y += SECTION_GAP;

        // 5. Tags (above camera data).
        if visible(y, 16.0) {
            shapes.push(Shape::Text {
                rect: to_rect(x, y, w, 16.0),
                text: "TAGS".to_string(),
                style: TextStyle::Small,
                ink: Ink::Dim,
            });
        }
        y += 20.0;

        if let Some((done, total)) = ratings.reading {
            if visible(y, 20.0) {
                shapes.push(Shape::Text {
                    rect: to_rect(x, y, w, 20.0),
                    text: format!("Reading {done} of {total}…"),
                    style: TextStyle::Small,
                    ink: Ink::Muted,
                });
            }
            y += 22.0;
        } else if ratings.tags.is_empty() {
            if visible(y, 20.0) {
                shapes.push(Shape::Text {
                    rect: to_rect(x, y, w, 20.0),
                    text: "No tags".to_string(),
                    style: TextStyle::Small,
                    ink: Ink::Dim,
                });
            }
            y += 22.0;
        } else {
            for entry in &ratings.tags {
                let partial = entry.count < entry.total;
                let row_h = TAG_ROW_H;
                if visible(y, row_h) {
                    let remove_w = if can_edit { 20.0 } else { 0.0 };
                    let count_text = partial.then(|| format!("{}/{}", entry.count, entry.total));
                    let pill_w = count_text
                        .as_deref()
                        .map_or(0.0, |t| (text_width(t, TextStyle::SmallCenter) + 12.0).max(34.0));
                    let right_controls = remove_w
                        + pill_w
                        + if remove_w > 0.0 && pill_w > 0.0 { 4.0 } else { 0.0 }
                        + if remove_w > 0.0 || pill_w > 0.0 { 4.0 } else { 0.0 };
                    let text_w = (w - right_controls).max(30.0);

                    let row_rect = to_rect(x, y, text_w, row_h);
                    let row_hovered = partial
                        && can_edit
                        && matches!(
                            &self.properties.hovered,
                            Some(PropertiesHit::AddPartialTag { full, .. }) if full == &entry.full
                        );
                    if row_hovered {
                        shapes.push(Shape::Box {
                            rect: row_rect,
                            radius: 4.0,
                            fill: Some(Ink::Hover),
                            stroke: None,
                        });
                    }

                    let leaf_ink = if row_hovered || !partial { Ink::Text } else { Ink::Muted };
                    let leaf_fit = fit(&entry.leaf, TextStyle::Small, text_w, self.config.long_names);
                    let leaf_truncated = leaf_fit != entry.leaf;
                    let leaf_w = text_width(&leaf_fit, TextStyle::Small);

                    shapes.push(Shape::Text {
                        rect: DipRect::new(row_rect.left, row_rect.top, (leaf_w + 4.0).min(text_w), row_h),
                        text: leaf_fit,
                        style: TextStyle::Small,
                        ink: leaf_ink,
                    });

                    let mut truncated = leaf_truncated;
                    if !entry.parents.is_empty() {
                        let parent_x = x + leaf_w + 6.0;
                        let parent_avail = (x + text_w - parent_x).max(0.0);
                        if parent_avail > 18.0 {
                            let parent_label = entry.parents.trim_end_matches('/');
                            let parent_fit =
                                fit(parent_label, TextStyle::Small, parent_avail, self.config.long_names);
                            truncated |= parent_fit != parent_label;
                            shapes.push(Shape::Text {
                                rect: to_rect(parent_x, y, parent_avail, row_h),
                                text: parent_fit,
                                style: TextStyle::Small,
                                ink: Ink::Dim,
                            });
                        } else {
                            truncated = true;
                        }
                    }

                    let row_hit = if partial && can_edit {
                        PropertiesHit::AddPartialTag { full: entry.full.clone(), truncated }
                    } else {
                        PropertiesHit::TagRow { full: entry.full.clone(), truncated }
                    };
                    hits.push((row_rect, row_hit));

                    let mut right_x = x + w;
                    if can_edit {
                        right_x -= remove_w;
                        let rem_rect = to_rect(right_x, y + 3.0, 18.0, row_h - 6.0);
                        let rem_hit = PropertiesHit::RemoveTag(entry.full.clone());
                        let rem_hov = self.properties.hovered.as_ref() == Some(&rem_hit);
                        if rem_hov {
                            shapes.push(Shape::Box {
                                rect: rem_rect,
                                radius: 4.0,
                                fill: Some(Ink::Hover),
                                stroke: None,
                            });
                        }
                        shapes.push(Shape::Text {
                            rect: rem_rect,
                            text: "✕".to_string(),
                            style: TextStyle::SmallCenter,
                            ink: if rem_hov { Ink::Red } else { Ink::Dim },
                        });
                        hits.push((rem_rect, rem_hit));
                        if pill_w > 0.0 {
                            right_x -= 4.0;
                        }
                    }

                    if let Some(count_str) = count_text {
                        right_x -= pill_w;
                        let pill_rect = to_rect(right_x, y + 2.0, pill_w, row_h - 4.0);
                        let hit = PropertiesHit::TagCount {
                            tag: entry.full.clone(),
                            count: entry.count,
                            total: entry.total,
                        };
                        let hovered = self.properties.hovered.as_ref() == Some(&hit);
                        let fill = if hovered { Ink::Hover } else { Ink::Pill };
                        let stroke = if hovered { Some((Ink::AccentBorder, 1.0)) } else { None };
                        shapes.push(Shape::Box { rect: pill_rect, radius: 4.0, fill: Some(fill), stroke });
                        shapes.push(Shape::Text {
                            rect: pill_rect,
                            text: count_str,
                            style: TextStyle::SmallCenter,
                            ink: if hovered { Ink::Text } else { Ink::Muted },
                        });
                        hits.push((pill_rect, hit));
                    }
                }
                y += row_h;
            }
        }

        // Sidecar warning for RAW / HEIC / AVIF when sidecars are disabled.
        if can_edit && !self.config.enable_xmp_sidecars && ratings.untaggable_count > 0 {
            y += 6.0;
            let warn_text = if ratings.target_count == 1 {
                "Can't be tagged without sidecar files".to_string()
            } else {
                format!(
                    "{} of {} can't be tagged without sidecar files",
                    ratings.untaggable_count, ratings.target_count
                )
            };
            let box_h = 54.0;
            if visible(y, box_h) {
                let wr = to_rect(x, y, w, box_h);
                shapes.push(Shape::Box {
                    rect: wr,
                    radius: 6.0,
                    fill: Some(Ink::Pill),
                    stroke: Some((Ink::Border, 0.8)),
                });
                shapes.push(Shape::Text {
                    rect: DipRect::new(wr.left + 8.0, wr.top + 4.0, (w - 16.0).max(20.0), 18.0),
                    text: fit(&warn_text, TextStyle::Small, (w - 16.0).max(20.0), self.config.long_names),
                    style: TextStyle::Small,
                    ink: Ink::Muted,
                });
                let btn_label = "Enable sidecar files";
                let btn_w = (text_width(btn_label, TextStyle::SmallCenter) + 16.0).min(w - 16.0);
                let btn = DipRect::new(wr.left + 8.0, wr.top + 25.0, btn_w, 22.0);
                let hovered = self.properties.hovered == Some(PropertiesHit::EnableSidecars);
                shapes.push(Shape::Box {
                    rect: btn,
                    radius: 4.0,
                    fill: Some(if hovered { Ink::Hover } else { Ink::Accent }),
                    stroke: Some((Ink::AccentBorder, 1.0)),
                });
                shapes.push(Shape::Text {
                    rect: btn,
                    text: btn_label.to_string(),
                    style: TextStyle::SmallCenter,
                    ink: Ink::Text,
                });
                hits.push((btn, PropertiesHit::EnableSidecars));
            }
            y += box_h + 4.0;
        }

        // Inline tag text field below the tags list.
        y += 6.0;
        let focused = self.has_properties_text_focus();
        let placeholder = if !can_edit {
            "Select images to change their tags".to_string()
        } else if ratings.target_count == 1 {
            "Add a tag to 1 image".to_string()
        } else {
            format!("Add a tag to {} images", ratings.target_count)
        };
        if visible(y, INPUT_H) {
            let ir = to_rect(x, y, w, INPUT_H);
            let border = if focused {
                (Ink::AccentBorder, 1.2)
            } else if can_edit && self.properties.hovered == Some(PropertiesHit::TagInput) {
                (Ink::Muted, 1.0)
            } else {
                (Ink::Border, 0.8)
            };
            shapes.push(Shape::Box {
                rect: ir,
                radius: 6.0,
                fill: Some(Ink::Pill),
                stroke: Some(border),
            });
            shapes.push(Shape::Input {
                rect: DipRect::new(ir.left + 8.0, ir.top, (ir.width() - 16.0).max(20.0), ir.height()),
                text: if can_edit { self.properties.tag_input.query.clone() } else { String::new() },
                placeholder,
                cursor: self.properties.tag_input.cursor,
                select_all: self.properties.tag_input.select_all,
                focused,
            });
            if can_edit {
                hits.push((ir, PropertiesHit::TagInput));
            }
        }
        y += INPUT_H + 4.0;

        // Suggestions below the input while focused.
        if focused && !self.properties.suggestions.is_empty() {
            for (idx, row) in self.properties.suggestions.iter().enumerate() {
                if visible(y, SUGGESTION_ROW_H) {
                    let sr = to_rect(x, y, w, SUGGESTION_ROW_H);
                    let hit = PropertiesHit::Suggestion(idx);
                    let highlighted = idx == self.properties.suggestion_idx
                        || self.properties.hovered.as_ref() == Some(&hit);
                    if highlighted {
                        shapes.push(Shape::Box {
                            rect: sr,
                            radius: 4.0,
                            fill: Some(Ink::Hover),
                            stroke: None,
                        });
                    }
                    let label = if row.is_new {
                        format!("Add “{}”", row.tag)
                    } else {
                        row.tag.replace('/', " › ")
                    };
                    let count_w = if row.count > 0 { 32.0 } else { 0.0 };
                    let text_w = (w - 14.0 - count_w).max(20.0);
                    shapes.push(Shape::Text {
                        rect: DipRect::new(sr.left + 8.0, sr.top, text_w, SUGGESTION_ROW_H),
                        text: fit(&label, TextStyle::Small, text_w, self.config.long_names),
                        style: TextStyle::Small,
                        ink: if highlighted || row.is_new { Ink::Text } else { Ink::Muted },
                    });
                    if row.count > 0 {
                        shapes.push(Shape::Text {
                            rect: DipRect::new(sr.right - count_w - 4.0, sr.top, count_w, SUGGESTION_ROW_H),
                            text: row.count.to_string(),
                            style: TextStyle::SmallCenter,
                            ink: Ink::Dim,
                        });
                    }
                    hits.push((sr, hit));
                }
                y += SUGGESTION_ROW_H;
            }
            y += 2.0;
        }

        // Divider before Details.
        y += 6.0;
        if visible(y, 1.0) {
            shapes.push(Shape::Box {
                rect: to_rect(x, y, w, 1.0),
                radius: 0.0,
                fill: Some(Ink::Border),
                stroke: None,
            });
        }
        y += SECTION_GAP;

        // 5. Camera & file details.
        if visible(y, 16.0) {
            shapes.push(Shape::Text {
                rect: to_rect(x, y, w, 16.0),
                text: "DETAILS".to_string(),
                style: TextStyle::Small,
                ink: Ink::Dim,
            });
        }
        y += 20.0;

        let rows = detail_rows(&self.properties.details, ratings.target_count);
        if rows.is_empty() && self.properties.loading_details {
            if visible(y, DETAIL_ROW_H) {
                shapes.push(Shape::Text {
                    rect: to_rect(x, y, w, DETAIL_ROW_H),
                    text: "Reading details…".to_string(),
                    style: TextStyle::Small,
                    ink: Ink::Muted,
                });
            }
            y += DETAIL_ROW_H;
        } else {
            let label_w = 74.0_f32.min(w * 0.42);
            let value_x = x + label_w + 6.0;
            let value_w = (w - label_w - 6.0).max(40.0);
            for (label, value, folder_path) in rows {
                if visible(y, DETAIL_ROW_H) {
                    shapes.push(Shape::Text {
                        rect: to_rect(x, y, label_w, DETAIL_ROW_H),
                        text: label.to_string(),
                        style: TextStyle::Small,
                        ink: Ink::Muted,
                    });
                    let fitted = fit(&value, TextStyle::Small, value_w, self.config.long_names);
                    let truncated = fitted != value;
                    let val_rect = to_rect(value_x, y, value_w, DETAIL_ROW_H);
                    shapes.push(Shape::Text {
                        rect: val_rect,
                        text: fitted,
                        style: TextStyle::Small,
                        ink: Ink::Text,
                    });
                    if let Some(path) = folder_path {
                        hits.push((
                            to_rect(x, y, w, DETAIL_ROW_H),
                            PropertiesHit::FolderRow { path, truncated },
                        ));
                    }
                }
                y += DETAIL_ROW_H;
            }
        }

        BuiltContent { shapes, hits, total_h: y + 12.0 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::config::AppConfig;
    use crate::core::metadata::RecentSelfWrite;
    use crate::core::overview::OverviewState;
    use crate::core::tags::TagSet;
    use crate::core::thumbnails::ThumbnailScheduler;

    fn meta(stars: u8, pick: u8, color: ColorLabel, tags: &[&str]) -> ImageRatingMeta {
        ImageRatingMeta {
            rating: stars,
            pick_label: pick,
            color,
            tags: TagSet::new(tags.iter().map(|s| (*s).to_string())),
        }
    }

    #[test]
    fn group_summary_orders_tags_and_ranges_details() {
        let paths: Vec<PathBuf> = ["a.jpg", "b.jpg", "c.jpg"].iter().map(PathBuf::from).collect();
        let mut ratings = HashMap::new();
        ratings.insert(paths[0].clone(), meta(4, PICK_ACCEPTED, ColorLabel::Red, &["Places/Europe/Berlin", "Family"]));
        ratings.insert(paths[1].clone(), meta(5, PICK_ACCEPTED, ColorLabel::Red, &["Places/Europe/Berlin"]));
        ratings.insert(paths[2].clone(), meta(2, PICK_REJECTED, ColorLabel::Blue, &["Travel"]));

        let sum = summarize_ratings(&paths, true, &ratings, &HashSet::new(), false, true);
        assert_eq!(sum.target_count, 3);
        assert_eq!(sum.stars, StarsSum::Range { min: 2, max: 5 });
        assert_eq!((sum.accepted, sum.rejected), (2, 1));
        assert_eq!(sum.colors, vec![(ColorLabel::Red, 2), (ColorLabel::Blue, 1)]);
        // Most frequent first, then alphabetical.
        assert_eq!(sum.tags[0].leaf, "Berlin");
        assert_eq!(sum.tags[0].parents, "Places/Europe/");
        assert_eq!((sum.tags[0].count, sum.tags[0].total), (2, 3));
        assert_eq!(sum.tags[1].full, "Family");
        assert_eq!(sum.tags[2].full, "Travel");

        // Details range summarization.
        let mut acc = DetailsAccumulator::default();
        acc.push(
            Path::new("/trip/a.jpg"),
            "2026/05/01 10:00:00",
            &Shot { camera: "Nikon Z6".into(), lens: "50mm".into(), iso: 100, aperture: 18, shutter: 500, focal_length: 50 },
            Some((6000, 4000)),
            Some(4_000_000),
        );
        acc.push(
            Path::new("/trip/b.jpg"),
            "2026/05/04 18:30:00",
            &Shot { camera: "Sony A7".into(), lens: "50mm".into(), iso: 3200, aperture: 80, shutter: 16_667, focal_length: 24 },
            Some((6000, 4000)),
            Some(6_000_000),
        );
        let d = acc.finish();
        assert_eq!(d.camera, FieldSum::Many(2));
        assert_eq!(d.lens, FieldSum::Single("50mm".into()));
        assert_eq!(d.iso, Some((100, 3200)));
        assert_eq!(d.aperture, Some((18, 80)));
        assert_eq!(d.focal_length, Some((24, 50)));
        assert_eq!(d.dims, Some(DimsSum::Single(6000, 4000)));
        assert_eq!(d.total_bytes, 10_000_000);
        assert_eq!(d.folder_name, FieldSum::Single("trip".into()));
        let rows = detail_rows(&d, 2);
        let row_map: HashMap<&str, String> = rows.into_iter().map(|(k, v, _)| (k, v)).collect();
        assert_eq!(row_map["Date"], "2026/05/01 – 2026/05/04");
        assert_eq!(row_map["Camera"], "2 cameras");
        assert_eq!(row_map["ISO"], "100–3200");
        assert_eq!(row_map["Aperture"], "f/1.8–f/8");
        assert_eq!(row_map["Dimensions"], "6000 × 4000");
    }

    #[test]
    fn reading_progress_shown_until_all_selected_ratings_arrive() {
        let paths: Vec<PathBuf> = ["a.jpg", "b.jpg", "c.jpg"].iter().map(PathBuf::from).collect();
        let mut ratings = HashMap::new();
        ratings.insert(paths[0].clone(), meta(3, 0, ColorLabel::None, &["Sun"]));
        let sum = summarize_ratings(&paths, true, &ratings, &HashSet::new(), true, true);
        assert_eq!(sum.reading, Some((1, 3)));
        let done = summarize_ratings(&paths, true, &ratings, &HashSet::new(), false, true);
        assert_eq!(done.reading, None);
    }

    #[test]
    fn click_partial_tag_count_narrows_selection_with_or_without() {
        let mut core = AppCore::new(AppConfig::default(), RecentSelfWrite::default(), None, false);
        let files: Vec<PathBuf> = ["a.jpg", "b.jpg", "c.jpg"].iter().map(PathBuf::from).collect();
        core.folder_index.set_items(PathBuf::from("dir"), files.clone(), None);
        core.rating_cache.insert(files[0].clone(), meta(0, 0, ColorLabel::None, &["Berlin"]));
        core.rating_cache.insert(files[1].clone(), meta(0, 0, ColorLabel::None, &["Berlin"]));
        core.rating_cache.insert(files[2].clone(), meta(0, 0, ColorLabel::None, &["Paris"]));
        core.overview = Some(Box::new(crate::core::app::OverviewCore {
            ui: OverviewState::default(),
            thumbs: ThumbnailScheduler::new(128, || {}),
            thumb_dim: 128,
            undo: Vec::new(),
            ratings_left: 0,
            rebuild_due: false,
        }));
        core.overview.as_mut().unwrap().ui.select(files.iter().cloned().collect());
        core.sync_properties();
        assert_eq!(core.properties.ratings.target_count, 3);

        // Select only with Berlin.
        assert!(core.narrow_selection_by_tag("Berlin", false));
        let sel = core.overview.as_ref().unwrap().ui.selected_paths(&core.folder_index.items);
        assert_eq!(sel, vec![files[0].clone(), files[1].clone()]);

        // Reset to all 3, select only without Berlin.
        core.overview.as_mut().unwrap().ui.select(files.iter().cloned().collect());
        core.sync_properties();
        assert!(core.narrow_selection_by_tag("Berlin", true));
        let sel = core.overview.as_ref().unwrap().ui.selected_paths(&core.folder_index.items);
        assert_eq!(sel, vec![files[2].clone()]);
    }

    #[test]
    fn cursor_fallback_when_nothing_selected_and_stale_details_discarded() {
        let mut core = AppCore::new(AppConfig::default(), RecentSelfWrite::default(), None, false);
        let files: Vec<PathBuf> = ["a.jpg", "b.jpg"].iter().map(PathBuf::from).collect();
        core.folder_index.set_items(PathBuf::from("dir"), files.clone(), None);
        core.rating_cache.insert(files[1].clone(), meta(5, 0, ColorLabel::None, &["Solo"]));
        core.overview = Some(Box::new(crate::core::app::OverviewCore {
            ui: OverviewState::default(),
            thumbs: ThumbnailScheduler::new(128, || {}),
            thumb_dim: 128,
            undo: Vec::new(),
            ratings_left: 0,
            rebuild_due: false,
        }));
        // Focus b.jpg, then clear selection so only cursor remains.
        core.overview.as_mut().unwrap().ui.select_only(&files, 1);
        core.overview.as_mut().unwrap().ui.clear_selection();
        core.sync_properties();
        assert!(!core.properties.ratings.is_selection);
        assert_eq!(core.properties.ratings.single_name.as_deref(), Some("b.jpg"));
        assert_eq!(core.properties.ratings.tags[0].full, "Solo");

        // Stale Library details reply with wrong id is ignored.
        core.properties.library_query_id = 42;
        assert!(!core.apply_library_details(DetailsReply {
            id: 41,
            summary: FileDetailsSummary { count: 99, ..Default::default() },
        }));
        assert_eq!(core.properties.details.count, 0);
        assert!(core.apply_library_details(DetailsReply {
            id: 42,
            summary: FileDetailsSummary { count: 1, ..Default::default() },
        }));
        assert_eq!(core.properties.details.count, 1);
    }

    #[test]
    fn step3_editing_respects_selection_sidecars_and_suggestions() {
        let mut core = AppCore::new(AppConfig::default(), RecentSelfWrite::default(), None, false);
        let files: Vec<PathBuf> = ["a.jpg", "b.cr3", "c.jpg"].iter().map(PathBuf::from).collect();
        core.folder_index.set_items(PathBuf::from("dir"), files.clone(), None);
        core.rating_cache.insert(files[0].clone(), meta(0, 0, ColorLabel::None, &["Places/Berlin"]));
        core.rating_cache.insert(files[1].clone(), meta(0, 0, ColorLabel::None, &[]));
        core.rating_cache.insert(files[2].clone(), meta(0, 0, ColorLabel::None, &["Family"]));
        core.overview = Some(Box::new(crate::core::app::OverviewCore {
            ui: OverviewState::default(),
            thumbs: ThumbnailScheduler::new(128, || {}),
            thumb_dim: 128,
            undo: Vec::new(),
            ratings_left: 0,
            rebuild_due: false,
        }));

        // 1. Cursor preview only (no selection): field disabled and clicks do not emit edits.
        core.overview.as_mut().unwrap().ui.select_only(&files, 0);
        core.overview.as_mut().unwrap().ui.clear_selection();
        core.sync_properties();
        let panel = format!("{:?}", core.properties_panel(1200.0, 800.0).unwrap());
        assert!(panel.contains("Select images to change their tags"));
        assert!(!core.has_properties_text_focus());

        // 2. Select a.jpg and b.cr3 (sidecars off -> 1 of 2 untaggable warning).
        core.overview
            .as_mut()
            .unwrap()
            .ui
            .select([files[0].clone(), files[1].clone()].into_iter().collect());
        core.sync_properties();
        assert_eq!(core.properties.ratings.untaggable_count, 1);
        let layout = core.properties_layout(1200.0, 800.0).unwrap();
        let built = core.build_properties_content(&layout);
        let find_hit = |pred: &dyn Fn(&PropertiesHit) -> bool| {
            built.hits.iter().find(|(_, h)| pred(h)).map(|(r, _)| *r).unwrap()
        };

        // Enable sidecars button turns them on and clears the warning.
        let btn = find_hit(&|h| matches!(h, PropertiesHit::EnableSidecars));
        let out = core.properties_click(1200.0, 800.0, btn.left + 4.0, btn.top + 4.0, false);
        assert!(matches!(out, Some(PopupOutcome::Toast(_))));
        assert!(core.config.enable_xmp_sidecars);
        assert_eq!(core.properties.ratings.untaggable_count, 0);

        // Clicking a star, flag, color, partial tag, and remove tag emits the right RatingEdits.
        let built = core.build_properties_content(&layout);
        let center_of = |pred: &dyn Fn(&PropertiesHit) -> bool| {
            let r = built.hits.iter().find(|(_, h)| pred(h)).unwrap().0;
            ((r.left + r.right) * 0.5, (r.top + r.bottom) * 0.5)
        };
        let (x, y) = center_of(&|h| matches!(h, PropertiesHit::Star(4)));
        assert_eq!(
            core.properties_click(1200.0, 800.0, x, y, false),
            Some(PopupOutcome::Edit(RatingEdit::Stars(4)))
        );
        let (x, y) = center_of(&|h| matches!(h, PropertiesHit::Flag(PICK_ACCEPTED)));
        assert_eq!(
            core.properties_click(1200.0, 800.0, x, y, false),
            Some(PopupOutcome::Edit(RatingEdit::Flag(PICK_ACCEPTED)))
        );
        let (x, y) = center_of(&|h| matches!(h, PropertiesHit::Color(ColorLabel::Green)));
        assert_eq!(
            core.properties_click(1200.0, 800.0, x, y, false),
            Some(PopupOutcome::Edit(RatingEdit::Color(ColorLabel::Green)))
        );
        let (x, y) = center_of(&|h| matches!(h, PropertiesHit::AddPartialTag { full, .. } if full == "Places/Berlin"));
        assert_eq!(
            core.properties_click(1200.0, 800.0, x, y, false),
            Some(PopupOutcome::Edit(RatingEdit::AddTags(vec!["Places/Berlin".into()])))
        );
        let (x, y) = center_of(&|h| matches!(h, PropertiesHit::RemoveTag(t) if t == "Places/Berlin"));
        assert_eq!(
            core.properties_click(1200.0, 800.0, x, y, false),
            Some(PopupOutcome::Edit(RatingEdit::RemoveTag("Places/Berlin".into())))
        );

        // Focus tag input, type "fam", press Enter -> adds existing suggestion "Family".
        let (x, y) = center_of(&|h| matches!(h, PropertiesHit::TagInput));
        core.properties_click(1200.0, 800.0, x, y, false);
        assert!(core.has_properties_text_focus());
        for ch in "fam".chars() {
            core.properties_text_key(&TextKey::Insert(ch.to_string()));
        }
        assert_eq!(core.properties.suggestions[0].tag, "Family");
        assert_eq!(
            core.properties_text_key(&TextKey::Enter),
            PopupOutcome::Edit(RatingEdit::AddTags(vec!["Family".into()]))
        );

        // Esc unfocuses text field and returns focus to Grid.
        core.properties_text_key(&TextKey::Escape);
        assert!(!core.has_properties_text_focus());
        assert_eq!(core.panels.focus, UiFocus::Grid);

        // Adding a tag while Untagged filter is active drops the image from selection, while
        // Ctrl+Z (undo_overview_rating) still reaches it.
        let dir = std::env::temp_dir().join(format!("imgview_props_untagged_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let img = dir.join("solo.jpg");
        image::RgbImage::new(4, 4).save(&img).unwrap();
        let recent = RecentSelfWrite::default();
        let worker = crate::core::metadata::MetadataWorker::new(recent.clone(), |_| {});
        let mut c2 = AppCore::new(AppConfig::default(), recent, None, false);
        c2.folder_index.set_items(dir.clone(), vec![img.clone()], None);
        c2.rating_cache.insert(img.clone(), ImageRatingMeta::default());
        c2.folder_index.filter.tags.push(String::new()); // Untagged
        c2.overview = Some(Box::new(crate::core::app::OverviewCore {
            ui: OverviewState::default(),
            thumbs: ThumbnailScheduler::new(128, || {}),
            thumb_dim: 128,
            undo: Vec::new(),
            ratings_left: 0,
            rebuild_due: false,
        }));
        c2.grid_opening();
        c2.overview.as_mut().unwrap().ui.select_only(&[img.clone()], 0);
        let outcome = c2.rate_overview_selection(&worker, RatingEdit::AddTags(vec!["Trip".into()]), false);
        assert!(matches!(outcome, crate::core::app::OverviewRatingOutcome::Applied { rebuild_filter: true, .. }));
        c2.resort_shown();
        c2.sync_overview_items(1200.0, 800.0);
        assert!(c2.folder_index.items.is_empty());
        assert_eq!(c2.overview.as_ref().unwrap().ui.selected_count(), 0);
        // Ctrl+Z still reaches and undoes the image that dropped out of the filter.
        let undone = c2.undo_overview_rating(&worker, false);
        assert!(matches!(undone, crate::core::app::OverviewUndoOutcome::Undone { rebuild_filter: true, .. }));
        c2.resort_shown();
        assert_eq!(c2.folder_index.items, vec![img]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn viewer_properties_is_off_by_default_and_fills_only_when_stepping_stops() {
        let mut core = AppCore::new(AppConfig::default(), RecentSelfWrite::default(), None, false);
        let p1 = PathBuf::from("/trip/a.jpg");
        let p2 = PathBuf::from("/trip/b.jpg");
        core.current_path = Some(p1.clone());
        core.rating_cache.insert(
            p1.clone(),
            ImageRatingMeta { rating: 4, tags: crate::core::tags::TagSet::new(["Owl".into()]), ..Default::default() },
        );
        core.rating_cache.insert(
            p2.clone(),
            ImageRatingMeta { rating: 2, tags: crate::core::tags::TagSet::new(["Alps".into()]), ..Default::default() },
        );
        core.current_meta = Some(crate::core::decode::ImageMeta {
            texture_width: 4000,
            texture_height: 3000,
            natural_width: 4000,
            natural_height: 3000,
            base_orientation: crate::core::canvas::ViewTransform::IDENTITY,
            has_alpha: false,
            is_raw: false,
            is_raw_demosaiced: false,
            is_progressive_preview: false,
            is_animated: false,
            file_size_bytes: 2_500_000,
            format_name: "JPEG",
            color_space: "sRGB".into(),
            date_label: Some("2026/05/01 12:30:00".into()),
            exif_details: ExifDetails {
                camera: Some("Fujifilm X100V".into()),
                iso: Some("ISO 200".into()),
                ..Default::default()
            },
        });

        // Off by default in single-image viewer.
        assert!(!core.config.viewer_properties_panel);
        assert!(!core.is_panel_visible(PanelId::Properties));
        assert!(core.properties_panel(1200.0, 800.0).is_none());

        // Toggling Properties on in viewer fills it immediately from in-memory metadata.
        core.toggle_panel(PanelId::Properties);
        assert!(core.config.viewer_properties_panel);
        assert!(core.is_panel_visible(PanelId::Properties));
        assert_eq!(core.properties.ratings.single_name.as_deref(), Some("a.jpg"));
        assert_eq!(core.properties.details.dims, Some(DimsSum::Single(4000, 3000)));
        assert_eq!(
            core.properties.details.viewer_exif.as_ref().and_then(|e| e.camera.as_deref()),
            Some("Fujifilm X100V")
        );

        // Rapid stepping does NOT recompute Properties until stepping settles.
        core.mark_viewer_stepping();
        core.current_path = Some(p2.clone());
        core.sync_properties();
        assert_eq!(core.properties.ratings.single_name.as_deref(), Some("a.jpg"));

        // Once stepping stops, Properties updates to the landed photo.
        assert!(core.settle_viewer_properties());
        assert_eq!(core.properties.ratings.single_name.as_deref(), Some("b.jpg"));
        assert_eq!(core.properties.ratings.stars, StarsSum::Single(2));

        // Closing Properties in viewer leaves grid Properties enabled.
        core.toggle_panel(PanelId::Properties);
        assert!(!core.config.viewer_properties_panel);
        assert!(core.config.panels.iter().any(|s| s.id == PanelId::Properties && s.shown));
    }
}

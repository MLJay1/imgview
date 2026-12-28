//! Platform-independent viewer state and business logic shared by the Windows (Win32/Direct2D)
//! and Linux (winit/wgpu) backends. Keeping ratings, metadata events, folder filtering, overview
//! batch edits, settings mutations, keybind capture, and file-op bookkeeping in one place ensures
//! both platforms behave identically and fixes never drift between ports.

use crate::core::cache::{CacheKey, DecodedRamCache, DEFAULT_RAM_CACHE_BYTES};
use crate::core::canvas::{CanvasCamera, ViewTransform, ViewportRect};
use crate::core::config::{Action, AppConfig, KeyChord};
use crate::core::decode::{is_raw_extension, DecodedAnimation, DecodeMode, ImageMeta};
use crate::core::folder::FolderIndex;
use crate::core::histogram::HistogramData;
use crate::core::metadata::{
    cached_or_read_rating, record_self_write, supports_embedded_metadata, ImageRatingMeta,
    MetadataEvent, MetadataWorker, RecentSelfWrite, WriteOutcome, PICK_ACCEPTED, PICK_NONE,
    PICK_REJECTED,
};
use crate::core::overview::{
    status_text, FileOp, OverviewBar, OverviewFrame, OverviewGrid, OverviewState, RatingEdit,
    MAX_BLOCKING_RATING_READS, OVERVIEW_BAR_HEIGHT_DIP, OVERVIEW_CARD_WIDTHS,
};
use crate::core::thumbnails::ThumbnailScheduler;
use crate::core::ui::{
    compute_overview_toolbar_layout, compute_sort_menu_layout, compute_toolbar_layout,
    format_titlebar, ContextMenuFlags, FilterMenuState, GalleryDragState, GalleryState,
    HamburgerMenuFlags, OverviewMenuFlags, SearchBarState, SettingsHit, SettingsState,
    SortMenuLayout, SortMenuState, TitlebarDragState, ToastState, ToolbarIcon, ToolbarLayout,
    TooltipState, GALLERY_HEIGHT_DIP, TOOLBAR_HEIGHT_DIP,
};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub const SETTLE_HQ_DELAY_MS: u64 = 60;
pub const PREFETCH_PROMOTE_DELAY_MS: u64 = 50;
pub const RAPID_SCRUB_WINDOW_MS: u64 = 180;
pub const TOAST_DURATION_MS: u64 = 2450;
pub const TOOLTIP_DELAY_MS: u64 = 450;
pub const TITLEBAR_THROTTLE_MS: u64 = 50;
/// How often the overview catches up with ratings still being read from disk.
pub const OVERVIEW_REBUILD_DELAY_MS: u64 = 200;
pub const MAX_CACHED_HISTOGRAMS: usize = 16;
pub const PREFETCH_AHEAD: usize = 6;
pub const MAX_UNDO_PER_IMAGE: usize = 64;
pub const UNREADABLE_RATING: &str = "Nothing changed: the current rating could not be read";

/// Exists only while the folder overview is open so normal viewing pays zero memory/CPU cost.
pub struct OverviewCore {
    pub ui: OverviewState,
    /// Its own workers and queue, so the gallery strip's thumbnails are left alone.
    pub thumbs: ThumbnailScheduler,
    pub thumb_dim: u32,
    /// Images changed by each rating edit made here, for Ctrl+Z.
    pub undo: Vec<Vec<PathBuf>>,
    /// Ratings the active filter still waits for.
    pub ratings_left: usize,
    pub rebuild_due: bool,
}

/// Platform-specific side effects requested by a shared settings click.
#[derive(Debug, Default)]
pub struct SettingsOutcome {
    pub sync_single_instance: bool,
    pub refit: bool,
    pub sync_gallery: bool,
    pub relayout_overview: bool,
    pub reschedule_prefetch: bool,
    pub update_slideshow_timer: bool,
    pub update_title: bool,
    pub capture_mouse: bool,
    pub toast: Option<&'static str>,
    pub platform_hit: Option<SettingsHit>,
}

/// Outcome of `AppCore::apply_single_rating_edit`.
#[derive(Debug)]
pub enum SingleRatingOutcome {
    NoChange,
    Toast(&'static str),
    Warning(&'static str),
    Applied {
        next: ImageRatingMeta,
        rebuild_filter: bool,
        auto_advance: bool,
    },
}

/// Outcome of `AppCore::undo_single_rating`.
#[derive(Debug)]
pub enum UndoSingleOutcome {
    NoChange,
    Undone {
        prev: ImageRatingMeta,
        rebuild_filter: bool,
    },
}

/// Outcome of `AppCore::rate_overview_selection`.
#[derive(Debug)]
pub enum OverviewRatingOutcome {
    NoChange,
    Toast(String),
    Warning(&'static str),
    Applied {
        message: String,
        rebuild_filter: bool,
    },
}

/// Outcome of `AppCore::undo_overview_rating`.
#[derive(Debug)]
pub enum OverviewUndoOutcome {
    NoChange,
    Undone {
        message: String,
        rebuild_filter: bool,
    },
}

/// Side effects of handling a `MetadataEvent`.
#[derive(Debug, Default)]
pub struct MetaEventEffects {
    pub schedule_overview_rebuild: bool,
    pub schedule_strip_rebuild: bool,
    pub rebuild_filter_now: bool,
    pub redraw: bool,
    pub update_title: bool,
    pub toast: Option<String>,
    pub warning: Option<String>,
    pub start_pending_file_op: Option<FileOp>,
}

/// Side effects of processing externally changed files reported by `FolderWatcher`.
#[derive(Debug, Default)]
pub struct ChangedFilesEffects {
    pub evict_paths: Vec<PathBuf>,
    pub reload_current: Option<PathBuf>,
    pub need_folder_rescan: bool,
    pub redraw: bool,
}

/// Shared viewer state composed into both the Windows and Linux window structs.
pub struct AppCore {
    pub ram_cache: DecodedRamCache,
    pub folder_index: FolderIndex,
    pub recent_self_write: RecentSelfWrite,
    pub config: AppConfig,
    pub camera: CanvasCamera,
    pub current_path: Option<PathBuf>,
    pub current_meta: Option<ImageMeta>,
    /// Cached star rating & digiKam pick label per image path.
    pub rating_cache: HashMap<PathBuf, ImageRatingMeta>,
    /// Files whose metadata read failed (e.g. locked/inaccessible). Excluded from `rating_cache`
    /// so edits still refuse them and filters never misclassify them as unrated, while letting
    /// folder-wide rating scans finish instead of waiting on them forever.
    pub unreadable_ratings: HashSet<PathBuf>,
    /// Per-image `Ctrl+Z` undo history.
    pub undo_stacks: HashMap<PathBuf, Vec<ImageRatingMeta>>,
    /// Per-image view-only rotations & flips remembered within this folder session.
    pub user_transforms: HashMap<PathBuf, ViewTransform>,
    /// Per-image RAW direct demosaic toggles remembered within this folder session.
    pub raw_demosaic_toggled: HashSet<PathBuf>,
    /// True while an async `D` RAW demosaic is actively running for the current image.
    pub demosaicing_current: bool,
    /// Last folder navigation direction (`+1` forward, `-1` backward) for directional prefetching.
    pub last_nav_dir: i8,
    /// Timestamp of the last `open_path` switch (used to detect rapid arrow-key scrubbing).
    pub last_open_time: Instant,
    /// True while dispatching an auto-repeating key press.
    pub key_auto_repeat: bool,
    pub decode_generation: u64,
    pub loading_initial: bool,
    pub status_hint: Option<String>,
    pub hovered_toolbar: Option<ToolbarIcon>,
    pub gallery_state: GalleryState,
    pub gallery_drag: Option<GalleryDragState>,
    pub last_synced_gallery_index: Option<usize>,
    pub filter_menu: FilterMenuState,
    pub sort_menu: SortMenuState,
    pub search_bar: SearchBarState,
    pub settings: SettingsState,
    pub info_hud_visible: bool,
    pub cached_histogram: Option<(PathBuf, HistogramData)>,
    /// Recently computed histograms, so returning to an image needs no GPU readback.
    pub recent_histograms: VecDeque<(CacheKey, HistogramData)>,
    pub fullscreen: bool,
    pub fullscreen_gallery_override: bool,
    pub always_on_top: bool,
    pub slideshow_active: bool,
    pub slideshow_paused: bool,
    pub active_anim: Option<DecodedAnimation>,
    pub anim_frame_idx: usize,
    pub anim_paused: bool,
    pub folder_scan_gen: u64,
    pub folder_scan_in_flight: bool,
    pub folder_scan_pending: bool,
    pub toast: Option<ToastState>,
    pub pending_tooltip: Option<TooltipState>,
    pub active_tooltip: Option<TooltipState>,
    pub dragging: bool,
    pub interactive_motion: bool,
    pub last_titlebar_update: Instant,
    pub titlebar_dirty: bool,
    pub overview: Option<Box<OverviewCore>>,
    /// Waits until changed ratings are saved before starting a batch file operation.
    pub pending_file_op: Option<Box<FileOp>>,
    pub last_transfer_dir: Option<PathBuf>,
}

impl AppCore {
    pub fn new(
        config: AppConfig,
        recent_self_write: RecentSelfWrite,
        initial_path: Option<PathBuf>,
        loading_initial: bool,
    ) -> Self {
        Self {
            ram_cache: DecodedRamCache::new(DEFAULT_RAM_CACHE_BYTES),
            folder_index: FolderIndex::default(),
            recent_self_write,
            config,
            camera: CanvasCamera::default(),
            current_path: initial_path,
            current_meta: None,
            rating_cache: HashMap::new(),
            unreadable_ratings: HashSet::new(),
            undo_stacks: HashMap::new(),
            user_transforms: HashMap::new(),
            raw_demosaic_toggled: HashSet::new(),
            demosaicing_current: false,
            last_nav_dir: 1,
            last_open_time: Instant::now() - Duration::from_secs(10),
            key_auto_repeat: false,
            decode_generation: 1,
            loading_initial,
            status_hint: None,
            hovered_toolbar: None,
            gallery_state: GalleryState::default(),
            gallery_drag: None,
            last_synced_gallery_index: None,
            filter_menu: FilterMenuState::default(),
            sort_menu: SortMenuState::default(),
            search_bar: SearchBarState::default(),
            settings: SettingsState::default(),
            info_hud_visible: false,
            cached_histogram: None,
            recent_histograms: VecDeque::new(),
            fullscreen: false,
            fullscreen_gallery_override: false,
            always_on_top: false,
            slideshow_active: false,
            slideshow_paused: false,
            active_anim: None,
            anim_frame_idx: 0,
            anim_paused: false,
            folder_scan_gen: 0,
            folder_scan_in_flight: false,
            folder_scan_pending: false,
            toast: None,
            pending_tooltip: None,
            active_tooltip: None,
            dragging: false,
            interactive_motion: false,
            last_titlebar_update: Instant::now(),
            titlebar_dirty: false,
            overview: None,
            pending_file_op: None,
            last_transfer_dir: None,
        }
    }

    pub fn is_toolbar_shown(&self) -> bool {
        self.config.toolbar_visible && !self.fullscreen
    }

    pub fn is_gallery_shown(&self) -> bool {
        self.overview.is_none() && self.has_gallery_strip()
    }

    /// Whether normal viewing shows the strip, even if the overview covers it right now.
    pub fn has_gallery_strip(&self) -> bool {
        let visible = if self.fullscreen {
            self.fullscreen_gallery_override || self.search_bar.open
        } else {
            self.config.gallery_visible || self.search_bar.open
        };
        visible
            && (!self.folder_index.items.is_empty()
                || (!self.folder_index.all_items.is_empty()
                    && (self.folder_index.has_active_filter_or_search() || self.search_bar.open)))
    }

    /// Height of whatever sits below the floating search bar.
    pub fn bottom_bar_h_dip(&self) -> f32 {
        if self.overview.is_some() {
            OVERVIEW_BAR_HEIGHT_DIP
        } else if self.is_gallery_shown() {
            GALLERY_HEIGHT_DIP
        } else {
            0.0
        }
    }

    pub fn current_is_raw(&self) -> bool {
        self.current_path.as_deref().is_some_and(is_raw_extension)
    }

    pub fn current_raw_demosaiced(&self) -> bool {
        self.current_path
            .as_ref()
            .is_some_and(|p| self.raw_demosaic_toggled.contains(p))
    }

    pub fn current_rating_meta(&self) -> ImageRatingMeta {
        self.current_path
            .as_ref()
            .and_then(|p| self.rating_cache.get(p).copied())
            .unwrap_or_default()
    }

    pub fn can_undo_current_meta(&self) -> bool {
        self.current_path
            .as_ref()
            .and_then(|p| self.undo_stacks.get(p))
            .is_some_and(|s| !s.is_empty())
    }

    pub fn decode_mode_for(&self, path: &Path) -> DecodeMode {
        if is_raw_extension(path) && self.raw_demosaic_toggled.contains(path) {
            DecodeMode::RawDemosaic
        } else {
            DecodeMode::FastPreview
        }
    }

    pub fn current_cache_key(&self) -> Option<CacheKey> {
        let p = self.current_path.as_ref()?;
        Some(CacheKey::new(p.clone(), self.decode_mode_for(p)))
    }

    pub fn user_transform(&self) -> ViewTransform {
        self.current_path
            .as_ref()
            .and_then(|p| self.user_transforms.get(p).copied())
            .unwrap_or(ViewTransform::IDENTITY)
    }

    pub fn combined_transform(&self) -> ViewTransform {
        let base = self
            .current_meta
            .as_ref()
            .map_or(ViewTransform::IDENTITY, |m| m.base_orientation);
        base.then(self.user_transform())
    }

    pub fn effective_texture_size(&self) -> Option<(u32, u32)> {
        let meta = self.current_meta.as_ref()?;
        Some(
            self.combined_transform()
                .effective_dimensions(meta.texture_width, meta.texture_height),
        )
    }

    /// 1-based `(current_frame, total_frames)` for the active animation, if any.
    pub fn anim_frame_info(&self) -> Option<(usize, usize)> {
        self.active_anim
            .as_ref()
            .map(|a| (self.anim_frame_idx + 1, a.frames.len()))
    }

    pub fn format_current_title(&self) -> String {
        if self.overview.is_some() {
            let folder = self.folder_index.folder.as_deref().unwrap_or(Path::new(""));
            let name = folder.file_name().map_or(folder.as_os_str(), |n| n);
            return format!("{}  —  Folder Overview", name.to_string_lossy());
        }
        let mut title = format_titlebar(
            &self.config,
            self.current_path.as_deref(),
            self.folder_index.display_position(),
            self.current_meta.as_ref(),
            self.current_rating_meta(),
            self.combined_transform(),
            self.camera.zoom,
        );
        if self.demosaicing_current {
            title.push_str("  —  Demosaicing RAW…");
        }
        title
    }

    pub fn toolbar_layout(&self, client_w_dip: f32) -> ToolbarLayout {
        if self.overview.is_some() {
            return compute_overview_toolbar_layout(
                client_w_dip,
                self.filter_menu.open || self.folder_index.filter.is_active(),
                self.sort_menu.open,
                &self.config.hidden_toolbar_items,
            );
        }
        let zoom_100 = !self.camera.fit_mode && (self.camera.zoom - 1.0).abs() < 0.005;
        let can_prev = self.folder_index.can_step(-1, self.config.gallery_overflow);
        let can_next = self.folder_index.can_step(1, self.config.gallery_overflow);
        compute_toolbar_layout(
            client_w_dip,
            can_prev,
            can_next,
            self.camera.fit_mode,
            zoom_100,
            self.config.checkerboard_transparency,
            self.current_is_raw(),
            self.current_raw_demosaiced(),
            self.config.gallery_visible,
            self.filter_menu.open || self.folder_index.filter.is_active(),
            self.sort_menu.open,
            &self.config.hidden_toolbar_items,
        )
    }

    pub fn sort_menu_layout(&self, client_w_dip: f32, client_h_dip: f32) -> SortMenuLayout {
        compute_sort_menu_layout(
            &self.toolbar_layout(client_w_dip),
            client_w_dip,
            client_h_dip,
            self.is_toolbar_shown(),
        )
    }

    pub fn context_menu_flags(&self) -> ContextMenuFlags {
        let rating_meta = self.current_rating_meta();
        let has_path = self.current_path.is_some();
        ContextMenuFlags {
            has_image: self.current_meta.is_some() || has_path,
            has_path,
            can_prev: has_path && self.folder_index.can_step(-1, self.config.gallery_overflow),
            can_next: has_path && self.folder_index.can_step(1, self.config.gallery_overflow),
            is_raw: self.current_is_raw(),
            raw_demosaiced: self.current_raw_demosaiced(),
            fit_mode: self.camera.fit_mode,
            fullscreen: self.fullscreen,
            always_on_top: self.always_on_top,
            info_hud_visible: self.info_hud_visible,
            slideshow_active: self.slideshow_active,
            gallery_visible: self.is_gallery_shown(),
            toolbar_visible: self.config.toolbar_visible,
            checkerboard: self.config.checkerboard_transparency,
            rating: rating_meta.rating,
            pick_label: rating_meta.pick_label,
            can_undo_meta: self.can_undo_current_meta(),
        }
    }

    pub fn hamburger_menu_flags(&self) -> HamburgerMenuFlags {
        HamburgerMenuFlags {
            gallery_visible: self.is_gallery_shown(),
            toolbar_visible: self.config.toolbar_visible,
            fullscreen: self.fullscreen,
            always_on_top: self.always_on_top,
            info_hud_visible: self.info_hud_visible,
            slideshow_active: self.slideshow_active,
            overview_open: self.overview.is_some(),
        }
    }

    pub fn overview_menu_flags(&self) -> Option<OverviewMenuFlags> {
        let ov = self.overview.as_ref()?;
        let mut picks = self
            .folder_index
            .items
            .iter()
            .filter(|p| ov.ui.is_selected(p))
            .map(|p| self.rating_cache.get(p).map_or(PICK_NONE, |m| m.pick_label));
        let first = picks.next();
        Some(OverviewMenuFlags {
            selected: ov.ui.selected_count(),
            pick_label: first.filter(|f| picks.all(|p| p == *f)),
            can_undo: !ov.undo.is_empty(),
        })
    }

    pub fn overview_grid(&self, client_w_dip: f32, client_h_dip: f32) -> OverviewGrid {
        let toolbar_h = if self.is_toolbar_shown() {
            TOOLBAR_HEIGHT_DIP
        } else {
            0.0
        };
        OverviewGrid::new(
            client_w_dip,
            client_h_dip,
            toolbar_h,
            self.config.overview_card_size,
            self.folder_index.items.len(),
            self.search_bar.open,
        )
    }

    pub fn overview_bar(&self, client_w_dip: f32, client_h_dip: f32, selected: usize) -> OverviewBar {
        OverviewBar::new(
            client_w_dip,
            client_h_dip,
            selected,
            self.folder_index.items.len(),
            self.config.overview_card_size,
        )
    }

    pub fn overview_frame(&self, client_w_dip: f32, client_h_dip: f32) -> Option<OverviewFrame<'_>> {
        let ov = self.overview.as_ref()?;
        Some(OverviewFrame {
            state: &ov.ui,
            grid: self.overview_grid(client_w_dip, client_h_dip),
            bar: self.overview_bar(client_w_dip, client_h_dip, ov.ui.selected_count()),
            status: status_text(
                ov.ui.selected_count(),
                self.folder_index.items.len(),
                self.folder_index.all_items.len(),
                ov.ratings_left,
            ),
        })
    }

    pub fn active_toast_text(&self) -> Option<&str> {
        self.toast
            .as_ref()
            .filter(|t| t.is_active())
            .map(|t| t.message.as_str())
    }

    pub fn save_config(&self) {
        if let Some(path) = AppConfig::default_config_path() {
            let _ = self.config.save_to_path(&path);
        }
    }

    /// Saves updated window bounds without clobbering settings edited in another instance.
    pub fn save_config_with_geometry(
        &mut self,
        x: Option<i32>,
        y: Option<i32>,
        w: u32,
        h: u32,
        maximized: bool,
    ) {
        if x.is_some() && y.is_some() {
            self.config.window_x = x;
            self.config.window_y = y;
        }
        self.config.window_width = w;
        self.config.window_height = h;
        self.config.window_maximized = maximized;
        if let Some(path) = AppConfig::default_config_path() {
            let mut latest = AppConfig::try_load(&path).unwrap_or_else(|| self.config.clone());
            if x.is_some() && y.is_some() {
                latest.window_x = x;
                latest.window_y = y;
            }
            latest.window_width = w;
            latest.window_height = h;
            latest.window_maximized = maximized;
            let _ = latest.save_to_path(&path);
        }
    }

    pub fn remember_histogram(&mut self, key: CacheKey, hist: HistogramData) {
        self.recent_histograms.retain(|(k, _)| k != &key);
        self.recent_histograms.push_front((key, hist));
        self.recent_histograms.truncate(MAX_CACHED_HISTOGRAMS);
    }

    pub fn lookup_histogram(&self, key: Option<&CacheKey>) -> Option<HistogramData> {
        let key = key?;
        self.recent_histograms
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, h)| h.clone())
    }

    pub fn refit_if_needed(&mut self, viewport_px: ViewportRect) {
        if self.camera.fit_mode
            && let Some((ew, eh)) = self.effective_texture_size()
        {
            self.camera.fit_to_viewport(ew, eh, viewport_px);
        }
    }

    pub fn apply_camera_after_switch(
        &mut self,
        prev_effective_w: Option<u32>,
        viewport_px: ViewportRect,
    ) {
        let Some((ew, eh)) = self.effective_texture_size() else {
            return;
        };
        if let Some(old_w) = prev_effective_w
            && !self.camera.fit_mode
            && old_w > 0
            && ew > 0
        {
            let ratio = f64::from(old_w) / f64::from(ew);
            self.camera.zoom =
                (self.camera.zoom * ratio).clamp(CanvasCamera::MIN_ZOOM, CanvasCamera::MAX_ZOOM);
            self.camera.center_x /= ratio;
            self.camera.center_y /= ratio;
        } else {
            self.camera.fit_to_viewport(ew, eh, viewport_px);
        }
    }

    /// Clears per-folder caches on folder switch so memory never grows unboundedly and returning
    /// to an earlier folder never applies stale ratings over external edits.
    pub fn clear_per_folder_state(&mut self, meta_worker: &MetadataWorker) {
        self.rating_cache
            .retain(|p, _| meta_worker.has_pending_write_for(p));
        self.unreadable_ratings.clear();
        self.undo_stacks.clear();
        self.user_transforms.clear();
        self.raw_demosaic_toggled.clear();
        self.recent_histograms.clear();
        self.ram_cache.clear_folder_history();
        self.folder_index.filter.clear();
        self.folder_index.search_query.clear();
        self.search_bar.close_and_clear();
        self.filter_menu.open = false;
        self.filter_menu.hovered_hit = None;
        self.sort_menu.close();
        self.gallery_state.scroll_x_dip = 0.0;
        self.gallery_state.hovered_index = None;
        self.last_synced_gallery_index = None;
    }

    /// Images whose stars and flag have not been read yet (excluding files that failed to read).
    pub fn unread_ratings(&self) -> usize {
        self.folder_index
            .all_items
            .iter()
            .filter(|p| {
                !self.rating_cache.contains_key(*p) && !self.unreadable_ratings.contains(*p)
            })
            .count()
    }

    pub fn prefetch_missing_folder_metadata(&self, meta_worker: &MetadataWorker) {
        // Avoid re-scanning & locking the queue every 200 ms while a batch is already queued,
        // while topping up automatically for huge (>4096-image) folders as earlier reads finish.
        if meta_worker.pending_read_count() >= 2048 {
            return;
        }
        let missing: Vec<PathBuf> = self
            .folder_index
            .all_items
            .iter()
            .filter(|p| {
                !self.rating_cache.contains_key(*p) && !self.unreadable_ratings.contains(*p)
            })
            .take(4096)
            .cloned()
            .collect();
        if !missing.is_empty() {
            meta_worker.request_read_batch(missing);
        }
    }

    pub fn request_metadata_if_needed(&self, meta_worker: &MetadataWorker, path: &Path) {
        if !self.rating_cache.contains_key(path) {
            meta_worker.request_read(path.to_path_buf());
        }
    }

    pub fn save_rating(&mut self, meta_worker: &MetadataWorker, path: &Path, meta: ImageRatingMeta) {
        self.rating_cache.insert(path.to_path_buf(), meta);
        if let Some(fname) = path.file_name().map(|n| n.to_string_lossy().into_owned()) {
            record_self_write(&self.recent_self_write, &fname);
        }
        meta_worker.enqueue_write(
            path.to_path_buf(),
            meta,
            self.config.enable_xmp_sidecars,
            self.config.preserve_mtime_on_rate,
        );
    }

    pub fn apply_single_rating_edit(
        &mut self,
        meta_worker: &MetadataWorker,
        mutate: impl FnOnce(ImageRatingMeta) -> ImageRatingMeta,
        file_op_busy: bool,
    ) -> SingleRatingOutcome {
        let Some(path) = self.current_path.clone() else {
            return SingleRatingOutcome::NoChange;
        };
        if file_op_busy || self.pending_file_op.is_some() {
            return SingleRatingOutcome::NoChange;
        }
        if !supports_embedded_metadata(&path) && !self.config.enable_xmp_sidecars {
            return SingleRatingOutcome::Toast(
                "Cannot embed metadata in this format — enable XMP sidecars in Settings",
            );
        }
        let Some(prev) = cached_or_read_rating(&mut self.rating_cache, &path) else {
            return SingleRatingOutcome::Warning(UNREADABLE_RATING);
        };
        self.unreadable_ratings.remove(&path);
        let next = mutate(prev);
        if next == prev {
            return SingleRatingOutcome::NoChange;
        }
        let stack = self.undo_stacks.entry(path.clone()).or_default();
        if stack.len() >= MAX_UNDO_PER_IMAGE {
            stack.remove(0);
        }
        stack.push(prev);
        self.save_rating(meta_worker, &path, next);
        SingleRatingOutcome::Applied {
            next,
            rebuild_filter: self.folder_index.filter.needs_metadata(),
            auto_advance: self.config.auto_advance_on_rate,
        }
    }

    pub fn undo_single_rating(
        &mut self,
        meta_worker: &MetadataWorker,
        file_op_busy: bool,
    ) -> UndoSingleOutcome {
        let Some(path) = self.current_path.clone() else {
            return UndoSingleOutcome::NoChange;
        };
        if file_op_busy || self.pending_file_op.is_some() {
            return UndoSingleOutcome::NoChange;
        }
        let Some(prev) = self.undo_stacks.get_mut(&path).and_then(Vec::pop) else {
            return UndoSingleOutcome::NoChange;
        };
        self.save_rating(meta_worker, &path, prev);
        UndoSingleOutcome::Undone {
            prev,
            rebuild_filter: self.folder_index.filter.needs_metadata(),
        }
    }

    pub fn format_rating_toast(prefix: &str, meta: ImageRatingMeta) -> String {
        let stars = match meta.rating {
            0 => "Unrated".to_string(),
            n => "★".repeat(usize::from(n)),
        };
        let flag = match meta.pick_label {
            PICK_ACCEPTED => " · Accepted",
            PICK_REJECTED => " · Rejected",
            _ => "",
        };
        format!("{prefix}{stars}{flag}")
    }

    /// Returns the overview selection once metadata filtering (if active) has finished reading.
    pub fn overview_targets_ready(&self) -> Result<Vec<PathBuf>, &'static str> {
        if self.folder_index.filter.needs_metadata() && self.unread_ratings() > 0 {
            return Err("Still reading ratings, try again in a moment");
        }
        let Some(ov) = self.overview.as_ref() else {
            return Err("No images selected");
        };
        let paths = ov.ui.selected_paths(&self.folder_index.items);
        if paths.is_empty() {
            return Err("No images selected");
        }
        Ok(paths)
    }

    /// The single selected image, or else the one under the keyboard cursor.
    pub fn overview_focused_path(&self) -> Option<PathBuf> {
        let ov = self.overview.as_ref()?;
        if ov.ui.selected_count() == 1 {
            return ov.ui.selected_paths(&self.folder_index.items).pop();
        }
        self.folder_index.items.get(ov.ui.cursor()?).cloned()
    }

    pub fn change_overview_card_size(&mut self, delta: i8) -> bool {
        let last = OVERVIEW_CARD_WIDTHS.len() as u8 - 1;
        let step = self.config.overview_card_size.min(last);
        let next = step.saturating_add_signed(delta).min(last);
        if next != step {
            self.config.overview_card_size = next;
            self.save_config();
            true
        } else {
            false
        }
    }

    pub fn rate_overview_selection(
        &mut self,
        meta_worker: &MetadataWorker,
        edit: RatingEdit,
        file_op_busy: bool,
    ) -> OverviewRatingOutcome {
        if file_op_busy || self.pending_file_op.is_some() {
            return OverviewRatingOutcome::NoChange;
        }
        let mut paths = match self.overview_targets_ready() {
            Ok(p) => p,
            Err(msg) => return OverviewRatingOutcome::Toast(msg.to_string()),
        };
        let selected = paths.len();
        if !self.config.enable_xmp_sidecars {
            paths.retain(|p| supports_embedded_metadata(p));
        }
        if paths.is_empty() {
            return OverviewRatingOutcome::Toast(
                "Cannot embed metadata in this format — enable XMP sidecars in Settings".to_string(),
            );
        }
        let unread = paths
            .iter()
            .filter(|p| !self.rating_cache.contains_key(*p))
            .count();
        if unread > MAX_BLOCKING_RATING_READS {
            self.prefetch_missing_folder_metadata(meta_worker);
            return OverviewRatingOutcome::Toast(
                "Still reading ratings, try again in a moment".to_string(),
            );
        }
        let before: Option<Vec<ImageRatingMeta>> = paths
            .iter()
            .map(|p| cached_or_read_rating(&mut self.rating_cache, p))
            .collect();
        let Some(before) = before else {
            return OverviewRatingOutcome::Warning(UNREADABLE_RATING);
        };
        for p in &paths {
            self.unreadable_ratings.remove(p);
        }
        let edit = edit.resolve(&before);
        let mut changed = Vec::new();
        for (path, &prev) in paths.iter().zip(&before) {
            let next = edit.apply(prev);
            if next == prev {
                continue;
            }
            let stack = self.undo_stacks.entry(path.clone()).or_default();
            if stack.len() >= MAX_UNDO_PER_IMAGE {
                stack.remove(0);
            }
            stack.push(prev);
            self.save_rating(meta_worker, path, next);
            changed.push(path.clone());
        }
        if !changed.is_empty()
            && let Some(ov) = self.overview.as_mut()
        {
            if ov.undo.len() >= MAX_UNDO_PER_IMAGE {
                ov.undo.remove(0);
            }
            ov.undo.push(changed);
        }
        let mut message = edit.describe(paths.len());
        if paths.len() < selected {
            message.push_str(&format!(
                ", {} skipped (enable XMP sidecars in Settings)",
                selected - paths.len()
            ));
        }
        OverviewRatingOutcome::Applied {
            message,
            rebuild_filter: self.folder_index.filter.needs_metadata(),
        }
    }

    pub fn undo_overview_rating(
        &mut self,
        meta_worker: &MetadataWorker,
        file_op_busy: bool,
    ) -> OverviewUndoOutcome {
        if file_op_busy || self.pending_file_op.is_some() {
            return OverviewUndoOutcome::NoChange;
        }
        let Some(paths) = self.overview.as_mut().and_then(|ov| ov.undo.pop()) else {
            return OverviewUndoOutcome::NoChange;
        };
        let mut count = 0;
        for path in &paths {
            if let Some(prev) = self.undo_stacks.get_mut(path).and_then(Vec::pop) {
                self.save_rating(meta_worker, path, prev);
                count += 1;
            }
        }
        OverviewUndoOutcome::Undone {
            message: format!("Undone for {count} image{}", if count == 1 { "" } else { "s" }),
            rebuild_filter: self.folder_index.filter.needs_metadata(),
        }
    }

    /// Unified handler for all `MetadataEvent` variants (`Read`, `ReadFailed`, `Written`).
    pub fn handle_metadata_event(
        &mut self,
        meta_worker: &MetadataWorker,
        event: MetadataEvent,
    ) -> MetaEventEffects {
        let mut fx = MetaEventEffects::default();
        match event {
            MetadataEvent::Read { path, meta } => {
                self.unreadable_ratings.remove(&path);
                let inserted = !self.rating_cache.contains_key(&path);
                self.rating_cache.entry(path.clone()).or_insert(meta);
                if let Some(ov) = self.overview.as_mut()
                    && inserted
                {
                    if !std::mem::replace(&mut ov.rebuild_due, true) {
                        fx.schedule_overview_rebuild = true;
                    }
                } else if self.folder_index.filter.needs_metadata() && inserted {
                    fx.schedule_strip_rebuild = true;
                }
                if inserted
                    && (meta.rating > 0 || meta.pick_label != 0)
                    && (self.is_gallery_shown() || self.info_hud_visible)
                {
                    fx.redraw = true;
                }
                if self.current_path.as_ref() == Some(&path) {
                    fx.update_title = true;
                    if self.info_hud_visible {
                        fx.redraw = true;
                    }
                }
            }
            MetadataEvent::ReadFailed { path } => {
                if self.unreadable_ratings.insert(path) {
                    if let Some(ov) = self.overview.as_mut() {
                        if !std::mem::replace(&mut ov.rebuild_due, true) {
                            fx.schedule_overview_rebuild = true;
                        }
                    } else if self.folder_index.filter.needs_metadata() {
                        fx.schedule_strip_rebuild = true;
                    }
                }
            }
            MetadataEvent::Written { path, outcome } => {
                let saved = matches!(
                    outcome,
                    Ok(WriteOutcome::WrittenEmbedded | WriteOutcome::WrittenSidecar(_))
                );
                if !saved && !meta_worker.has_pending_write_for(&path) {
                    self.rating_cache.remove(&path);
                    self.undo_stacks.remove(&path);
                    meta_worker.request_read(path.clone());
                    if self.folder_index.filter.needs_metadata() {
                        fx.rebuild_filter_now = true;
                    }
                    fx.redraw = true;
                    fx.update_title = self.current_path.as_ref() == Some(&path);
                }
                match &outcome {
                    Ok(WriteOutcome::SkippedSidecarsDisabled) => {
                        fx.toast = Some(
                            "Cannot embed metadata in this format — enable XMP sidecars in Settings"
                                .to_string(),
                        );
                    }
                    Err(err) => {
                        if self
                            .pending_file_op
                            .as_ref()
                            .is_some_and(|op| op.paths.contains(&path))
                        {
                            self.pending_file_op = None;
                            fx.warning = Some(format!(
                                "File operation cancelled — rating not saved: {err}"
                            ));
                        } else {
                            fx.warning = Some(format!("Rating not saved: {err}"));
                        }
                    }
                    Ok(WriteOutcome::WrittenEmbedded | WriteOutcome::WrittenSidecar(_)) => {}
                }
                if self.pending_file_op.is_some()
                    && !meta_worker.has_pending_writes()
                    && let Some(op) = self.pending_file_op.take()
                {
                    fx.start_pending_file_op = Some(*op);
                }
            }
        }
        fx
    }

    /// Processes externally modified files reported by `FolderWatcher`. External `.xmp` sidecar
    /// changes refresh cached ratings without evicting decoded pixels or triggering a folder scan.
    pub fn process_changed_files(
        &mut self,
        meta_worker: &MetadataWorker,
        changed: &[PathBuf],
    ) -> ChangedFilesEffects {
        let mut fx = ChangedFilesEffects::default();
        if changed.is_empty() {
            fx.need_folder_rescan = true;
            return fx;
        }
        let mut current_changed = false;
        let mut meta_to_reread: Vec<PathBuf> = Vec::new();
        let want_bg_meta = self.overview.is_some() || self.folder_index.filter.needs_metadata();

        for path in changed {
            let is_xmp = path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("xmp"));
            if is_xmp {
                let Some(xmp_stem) = path.file_stem().map(|s| s.to_string_lossy().to_lowercase())
                else {
                    continue;
                };
                for item in &self.folder_index.all_items {
                    let matches_name = item
                        .file_name()
                        .is_some_and(|n| n.to_string_lossy().to_lowercase() == xmp_stem);
                    let matches_stem = item
                        .file_stem()
                        .is_some_and(|s| s.to_string_lossy().to_lowercase() == xmp_stem);
                    if (matches_name || matches_stem) && !meta_worker.has_pending_write_for(item) {
                        self.rating_cache.remove(item);
                        self.unreadable_ratings.remove(item);
                        self.undo_stacks.remove(item);
                        if want_bg_meta || self.current_path.as_ref() == Some(item) {
                            meta_to_reread.push(item.clone());
                        }
                    }
                }
                continue;
            }

            fx.need_folder_rescan = true;
            self.ram_cache.remove_path(path);
            fx.evict_paths.push(path.clone());
            self.recent_histograms.retain(|(k, _)| &k.path != path);
            if !meta_worker.has_pending_write_for(path) {
                self.rating_cache.remove(path);
                self.unreadable_ratings.remove(path);
                self.undo_stacks.remove(path);
                if want_bg_meta {
                    meta_to_reread.push(path.clone());
                }
            }
            if self.current_path.as_ref() == Some(path) {
                current_changed = true;
            }
        }

        if !meta_to_reread.is_empty() {
            meta_worker.request_read_batch(meta_to_reread);
            fx.redraw = true;
        }
        if current_changed
            && let Some(current) = self.current_path.clone()
            && current.is_file()
        {
            self.cached_histogram = None;
            fx.reload_current = Some(current);
        }
        fx
    }

    /// Removes moved/deleted paths from all in-memory caches and returns the next path to show
    /// if the currently viewed image was among them.
    pub fn apply_file_op_removals(&mut self, removed: &HashSet<PathBuf>) -> (bool, Option<PathBuf>) {
        for path in removed {
            self.ram_cache.remove_path(path);
            self.rating_cache.remove(path);
            self.unreadable_ratings.remove(path);
            self.undo_stacks.remove(path);
            self.user_transforms.remove(path);
            self.raw_demosaic_toggled.remove(path);
        }
        if let Some(ov) = self.overview.as_mut() {
            for entry in &mut ov.undo {
                entry.retain(|p| !removed.contains(p));
            }
            ov.undo.retain(|entry| !entry.is_empty());
        }
        self.recent_histograms
            .retain(|(k, _)| !removed.contains(&k.path));
        let next = self.folder_index.remove_paths(removed);
        let current_removed = self
            .current_path
            .as_ref()
            .is_some_and(|p| removed.contains(p));
        (current_removed, next)
    }

    /// Binds `new_chord` to `target_action`, swapping with or clearing any conflicting action so
    /// two actions can never share the same chord. Returns the toast confirmation message.
    pub fn apply_keybind_capture(&mut self, target_action: Action, new_chord: KeyChord) -> String {
        let old_chord = self.config.keybinds.get(&target_action).cloned();
        let conflicting = self
            .config
            .keybinds
            .iter()
            .find(|(a, c)| **a != target_action && **c == new_chord)
            .map(|(&a, _)| a);
        let msg = match (conflicting, old_chord) {
            (Some(other_action), Some(prev_chord)) => {
                self.config.keybinds.insert(other_action, prev_chord);
                self.config.keybinds.insert(target_action, new_chord.clone());
                format!(
                    "Bound {} (swapped with {})",
                    new_chord.display(),
                    other_action.label()
                )
            }
            (Some(other_action), None) => {
                self.config.keybinds.remove(&other_action);
                self.config.keybinds.insert(target_action, new_chord.clone());
                format!(
                    "Bound {} (cleared {})",
                    new_chord.display(),
                    other_action.label()
                )
            }
            (None, _) => {
                self.config.keybinds.insert(target_action, new_chord.clone());
                format!("{} bound to {}", target_action.label(), new_chord.display())
            }
        };
        self.settings.capturing_action = None;
        self.save_config();
        msg
    }

    /// Applies any platform-independent `SettingsHit` and reports which side effects the host
    /// window needs to run. Platform-specific hits (dialogs, default-app registration) are
    /// returned in `SettingsOutcome::platform_hit`.
    pub fn apply_settings_hit(&mut self, hit: SettingsHit, y_dip: f32) -> SettingsOutcome {
        let mut out = SettingsOutcome::default();
        if !matches!(hit, SettingsHit::CaptureKeybind(_)) {
            self.settings.capturing_action = None;
        }
        match hit {
            SettingsHit::BackdropClose | SettingsHit::CloseButton => {
                self.settings.open = false;
                self.settings.capturing_action = None;
                self.settings.titlebar_drag = None;
            }
            SettingsHit::Tab(tab) => {
                self.settings.tab = tab;
                self.settings.scroll_y_dip = 0.0;
            }
            SettingsHit::ToggleSingleInstance => {
                self.config.single_instance = !self.config.single_instance;
                self.save_config();
                out.sync_single_instance = true;
            }
            SettingsHit::ToggleGallery => {
                self.config.gallery_visible = !self.config.gallery_visible;
                self.save_config();
                out.refit = true;
                out.sync_gallery = true;
                out.update_title = true;
            }
            SettingsHit::ToggleGalleryOverflow => {
                self.config.gallery_overflow = !self.config.gallery_overflow;
                self.save_config();
                out.reschedule_prefetch = true;
            }
            SettingsHit::ToggleToolbar => {
                self.config.toolbar_visible = !self.config.toolbar_visible;
                self.save_config();
                out.refit = true;
                out.relayout_overview = true;
                out.update_title = true;
            }
            SettingsHit::ToggleCheckerboard => {
                self.config.checkerboard_transparency = !self.config.checkerboard_transparency;
                self.save_config();
            }
            SettingsHit::ToggleAcceptedBorder => {
                self.config.gallery_accepted_border = !self.config.gallery_accepted_border;
                self.save_config();
            }
            SettingsHit::ToggleRejectedDim => {
                self.config.gallery_rejected_dim = !self.config.gallery_rejected_dim;
                self.save_config();
            }
            SettingsHit::ToggleFlagDots => {
                self.config.gallery_flag_dots = !self.config.gallery_flag_dots;
                self.save_config();
            }
            SettingsHit::ToggleStarBadges => {
                self.config.gallery_star_badges = !self.config.gallery_star_badges;
                self.save_config();
            }
            SettingsHit::ToggleGalleryFilenames => {
                self.config.gallery_filenames = !self.config.gallery_filenames;
                self.save_config();
            }
            SettingsHit::ToggleGalleryThumbnailFill => {
                self.config.gallery_thumbnail_fill = !self.config.gallery_thumbnail_fill;
                self.save_config();
            }
            SettingsHit::ToggleShowToasts => {
                self.config.show_toasts = !self.config.show_toasts;
                if !self.config.show_toasts {
                    self.toast = None;
                }
                self.save_config();
            }
            SettingsHit::SetCanvasBackground(bg) => {
                self.config.canvas_background = bg;
                self.save_config();
            }
            SettingsHit::SetAccentColor(acc) => {
                self.config.accent_color = acc;
                self.save_config();
            }
            SettingsHit::ToggleToolbarItem(item) => {
                self.config.toggle_toolbar_item(item);
                self.save_config();
            }
            SettingsHit::ResetToolbarItems => {
                if !self.config.hidden_toolbar_items.is_empty() {
                    self.config.hidden_toolbar_items.clear();
                    self.save_config();
                    out.toast = Some("Restored all toolbar buttons");
                }
            }
            SettingsHit::ToggleSidecars => {
                self.config.enable_xmp_sidecars = !self.config.enable_xmp_sidecars;
                self.save_config();
            }
            SettingsHit::TogglePreserveMtime => {
                self.config.preserve_mtime_on_rate = !self.config.preserve_mtime_on_rate;
                self.save_config();
            }
            SettingsHit::ToggleAutoAdvance => {
                self.config.auto_advance_on_rate = !self.config.auto_advance_on_rate;
                self.save_config();
            }
            SettingsHit::SetDoubleClick(action) => {
                self.config.double_click_action = action;
                self.save_config();
            }
            SettingsHit::SetWheelBehavior(mode) => {
                self.config.wheel_behavior = mode;
                self.save_config();
            }
            SettingsHit::ToggleTrackpadPan => {
                self.config.trackpad_pan = !self.config.trackpad_pan;
                self.save_config();
            }
            SettingsHit::SetTrackpadZoomModifier(modifier) => {
                self.config.trackpad_zoom_modifier = modifier;
                self.save_config();
            }
            SettingsHit::SetSlideshowInterval(ms) => {
                self.config.slideshow_interval_ms = ms;
                self.save_config();
                out.update_slideshow_timer = true;
            }
            SettingsHit::SetFileManager(pref) => {
                self.config.file_manager = pref;
                self.save_config();
            }
            SettingsHit::TitlebarRow { field, index } => {
                self.settings.titlebar_drag = Some(TitlebarDragState {
                    field,
                    from_index: index,
                    start_y_dip: y_dip,
                    current_y_dip: y_dip,
                    insert_index: index,
                    active: false,
                });
                out.capture_mouse = true;
            }
            SettingsHit::SetSeparator(sep) => {
                self.config.titlebar_separator = sep.to_string();
                self.save_config();
                out.update_title = true;
            }
            SettingsHit::CaptureKeybind(action) => {
                self.settings.capturing_action = if self.settings.capturing_action == Some(action) {
                    None
                } else {
                    Some(action)
                };
            }
            SettingsHit::ResetKeybinds => {
                self.config.reset_keybinds();
                self.save_config();
                out.toast = Some("Keybinds reset to defaults");
            }
            SettingsHit::ResetAllSettings => {
                self.config = AppConfig::default();
                self.save_config();
                out.sync_single_instance = true;
                out.update_slideshow_timer = true;
                out.refit = true;
                out.sync_gallery = true;
                out.relayout_overview = true;
                out.update_title = true;
                out.toast = Some("All settings reset to defaults");
            }
            platform @ (SettingsHit::PickRustyFilesPath
            | SettingsHit::RegisterDefaultApp
            | SettingsHit::UnregisterDefaultApp
            | SettingsHit::ExportConfig
            | SettingsHit::ImportConfig) => {
                out.platform_hit = Some(platform);
            }
        }
        out
    }

    pub fn same_transfer_folder(paths: &[PathBuf], dest: &Path) -> bool {
        paths.first().is_some_and(|p| {
            p.parent().is_some_and(|dir| {
                dir == dest
                    || matches!((dir.canonicalize(), dest.canonicalize()), (Ok(a), Ok(b)) if a == b)
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keybind_capture_clears_conflicting_binding_when_target_was_unbound() {
        let mut core = AppCore::new(AppConfig::default(), RecentSelfWrite::default(), None, false);
        core.config.keybinds.remove(&Action::ZoomFit);
        let msg = core.apply_keybind_capture(Action::ZoomFit, KeyChord::new("Z"));
        assert!(msg.contains("cleared"));
        assert_eq!(core.config.keybinds.get(&Action::ZoomFit), Some(&KeyChord::new("Z")));
        assert_eq!(core.config.keybinds.get(&Action::Zoom100), None);
    }

    #[test]
    fn keybind_capture_swaps_when_target_had_existing_chord() {
        let mut core = AppCore::new(AppConfig::default(), RecentSelfWrite::default(), None, false);
        let msg = core.apply_keybind_capture(Action::ZoomFit, KeyChord::new("Z"));
        assert!(msg.contains("swapped"));
        assert_eq!(core.config.keybinds.get(&Action::ZoomFit), Some(&KeyChord::new("Z")));
        assert_eq!(core.config.keybinds.get(&Action::Zoom100), Some(&KeyChord::new("F")));
    }

    #[test]
    fn anim_frame_info_is_one_based() {
        let mut core = AppCore::new(AppConfig::default(), RecentSelfWrite::default(), None, false);
        core.active_anim = Some(DecodedAnimation {
            path: PathBuf::from("a.gif"),
            width: 1,
            height: 1,
            frames: vec![
                crate::core::decode::AnimFrame {
                    bgra: vec![0; 4],
                    delay_ms: 50,
                    has_alpha: false,
                };
                4
            ],
        });
        assert_eq!(core.anim_frame_info(), Some((1, 4)));
        core.anim_frame_idx = 3;
        assert_eq!(core.anim_frame_info(), Some((4, 4)));
    }
}

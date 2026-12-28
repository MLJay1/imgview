//! Folder overview: the gallery strip as a full-window grid with multi-selection and batch file
//! operations. Everything here is plain state and geometry shared by both platforms; nothing is
//! created until the overview is opened.

use crate::core::config::Action;
use crate::core::decode::{is_raw_extension, is_supported_extension};
use crate::core::folder::GalleryFilter;
use crate::core::metadata::{ImageRatingMeta, PICK_ACCEPTED, PICK_NONE, PICK_REJECTED};
use crate::core::ui::{DipRect, GalleryItemLayout};
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};

pub const OVERVIEW_BAR_HEIGHT_DIP: f32 = 44.0;
/// Smallest card width per size step; cards then stretch to fill the row.
pub const OVERVIEW_CARD_WIDTHS: [f32; 5] = [112.0, 152.0, 200.0, 264.0, 344.0];
/// Reading this many ratings from disk at once is unnoticeable; more would freeze the window.
pub const MAX_BLOCKING_RATING_READS: usize = 64;

const PAD: f32 = 12.0;
const GAP: f32 = 8.0;
const SCROLLBAR_W: f32 = 12.0;
const LABEL_H: f32 = 18.0;
/// Room below the last row so the floating search bar never covers it for good.
const SEARCH_CLEARANCE: f32 = 46.0;

/// Position of every card for one window size. Cheap to rebuild, so it is never stored.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OverviewGrid {
    pub area: DipRect,
    pub count: usize,
    pub cols: usize,
    pub card_w: f32,
    pub card_h: f32,
    bottom_pad: f32,
}

impl OverviewGrid {
    pub fn new(
        client_w_dip: f32,
        client_h_dip: f32,
        toolbar_h_dip: f32,
        size_step: u8,
        count: usize,
        search_open: bool,
    ) -> Self {
        let height = (client_h_dip - toolbar_h_dip - OVERVIEW_BAR_HEIGHT_DIP).max(1.0);
        let area = DipRect::new(0.0, toolbar_h_dip, client_w_dip.max(1.0), height);
        let min_w = OVERVIEW_CARD_WIDTHS[usize::from(size_step).min(OVERVIEW_CARD_WIDTHS.len() - 1)];
        let usable = (client_w_dip - PAD * 2.0 - SCROLLBAR_W).max(40.0);
        let cols = (((usable + GAP) / (min_w + GAP)).floor() as usize).max(1);
        let card_w = ((usable - (cols - 1) as f32 * GAP) / cols as f32).floor();
        let card_h = (5.0 + (card_w - 12.0) * 0.76 + LABEL_H + 5.0).round();
        Self {
            area,
            count,
            cols,
            card_w,
            card_h,
            bottom_pad: if search_open { SEARCH_CLEARANCE } else { 0.0 },
        }
    }

    pub fn row_stride(&self) -> f32 {
        self.card_h + GAP
    }

    fn content_h(&self) -> f32 {
        let rows = self.count.div_ceil(self.cols);
        PAD * 2.0 + rows as f32 * self.row_stride() - GAP + self.bottom_pad
    }

    pub fn max_scroll(&self) -> f32 {
        (self.content_h() - self.area.height()).max(0.0)
    }

    pub fn rows_per_page(&self) -> usize {
        ((self.area.height() / self.row_stride()).floor() as usize).max(1)
    }

    pub fn card(&self, index: usize, scroll_y: f32) -> GalleryItemLayout {
        let x = PAD + (index % self.cols) as f32 * (self.card_w + GAP);
        let y = self.area.top + PAD + (index / self.cols) as f32 * self.row_stride() - scroll_y;
        let thumb_h = self.card_h - LABEL_H - 10.0;
        GalleryItemLayout {
            index,
            card_rect: DipRect::new(x, y, self.card_w, self.card_h),
            thumb_rect: DipRect::new(x + 6.0, y + 5.0, self.card_w - 12.0, thumb_h),
            label_rect: DipRect::new(x + 4.0, y + 5.0 + thumb_h + 2.0, self.card_w - 8.0, LABEL_H),
        }
    }

    /// Indices of all cards at least partly on screen.
    pub fn visible_range(&self, scroll_y: f32) -> Range<usize> {
        let stride = self.row_stride();
        let first_row = ((scroll_y - PAD) / stride).floor().max(0.0) as usize;
        let end_row = ((scroll_y + self.area.height() - PAD) / stride).ceil().max(0.0) as usize;
        let end = (end_row * self.cols).min(self.count);
        (first_row * self.cols).min(end)..end
    }

    pub fn index_at(&self, x: f32, y: f32, scroll_y: f32) -> Option<usize> {
        if !self.area.contains(x, y) {
            return None;
        }
        self.visible_range(scroll_y)
            .find(|&i| self.card(i, scroll_y).card_rect.contains(x, y))
    }

    /// The scroll position closest to `scroll_y` that shows the whole card.
    pub fn scroll_to_reveal(&self, index: usize, scroll_y: f32) -> f32 {
        let top = (index / self.cols) as f32 * self.row_stride();
        let bottom = top + PAD * 2.0 + self.card_h + self.bottom_pad - self.area.height();
        scroll_y.max(bottom).min(top).clamp(0.0, self.max_scroll())
    }

    /// `(track, thumb)` of the vertical scrollbar, or `None` if everything fits.
    pub fn scrollbar_rects(&self, scroll_y: f32) -> Option<(DipRect, DipRect)> {
        let max = self.max_scroll();
        if max <= 0.5 || self.area.height() < 40.0 {
            return None;
        }
        let track = DipRect::new(
            self.area.right - 9.0,
            self.area.top + 4.0,
            5.0,
            self.area.height() - 8.0,
        );
        let ratio = self.area.height() / self.content_h();
        let thumb_h = (track.height() * ratio).clamp(28.0_f32.min(track.height()), track.height());
        let frac = (scroll_y / max).clamp(0.0, 1.0);
        let top = track.top + (track.height() - thumb_h) * frac;
        Some((track, DipRect::new(track.left, top, track.width(), thumb_h)))
    }

    pub fn scroll_from_thumb_top(&self, thumb_top: f32) -> f32 {
        let Some((track, thumb)) = self.scrollbar_rects(0.0) else {
            return 0.0;
        };
        let usable = (track.height() - thumb.height()).max(1.0);
        ((thumb_top - track.top) / usable).clamp(0.0, 1.0) * self.max_scroll()
    }

    /// Pixel size to decode thumbnails at. Rounded up in steps so that resizing the window does
    /// not reload everything.
    pub fn thumb_dim(&self, dpi: f32) -> u32 {
        let wanted = ((self.card_w - 12.0) * dpi.max(96.0) / 96.0).ceil() as u32;
        [128, 192, 256, 384, 512]
            .into_iter()
            .find(|&d| d >= wanted)
            .unwrap_or(512)
    }

    /// Cards to load thumbnails for: what is on screen from the top, then two screens ahead and
    /// one back.
    pub fn load_order(&self, scroll_y: f32) -> Vec<usize> {
        let visible = self.visible_range(scroll_y);
        let page = visible.len().max(self.cols);
        let ahead = visible.end..(visible.end + page * 2).min(self.count);
        let behind = visible.start.saturating_sub(page)..visible.start;
        visible.chain(ahead).chain(behind.rev()).collect()
    }
}

/// The round selection mark in a card's top-left corner.
pub fn check_rect(card: DipRect) -> DipRect {
    DipRect::new(card.left + 9.0, card.top + 8.0, 20.0, 20.0)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverviewButton {
    SelectAll,
    MoveTo,
    CopyTo,
    Recycle,
    SmallerCards,
    LargerCards,
}

#[derive(Debug, Clone, Copy)]
pub struct OverviewBarButton {
    pub button: OverviewButton,
    pub label: &'static str,
    pub rect: DipRect,
    pub enabled: bool,
}

/// Action bar along the bottom edge.
#[derive(Debug, Clone)]
pub struct OverviewBar {
    pub bar_rect: DipRect,
    pub status_rect: DipRect,
    pub buttons: Vec<OverviewBarButton>,
}

impl OverviewBar {
    pub fn new(
        client_w_dip: f32,
        client_h_dip: f32,
        selected: usize,
        count: usize,
        size_step: u8,
    ) -> Self {
        const BTN_H: f32 = 28.0;
        const BTN_GAP: f32 = 6.0;
        const MIN_STATUS_W: f32 = 104.0;
        let top = (client_h_dip - OVERVIEW_BAR_HEIGHT_DIP).max(0.0);
        let any = selected > 0;
        let all = any && selected == count;
        let last_step = OVERVIEW_CARD_WIDTHS.len() as u8 - 1;
        let mut specs = vec![
            (
                OverviewButton::SelectAll,
                if all { "Select none" } else { "Select all" },
                86.0,
                count > 0,
            ),
            (OverviewButton::MoveTo, "Move to…", 80.0, any),
            (OverviewButton::CopyTo, "Copy to…", 80.0, any),
            (OverviewButton::Recycle, "Delete", 66.0, any),
            (OverviewButton::SmallerCards, "−", 28.0, size_step > 0),
            (OverviewButton::LargerCards, "+", 28.0, size_step < last_step),
        ];
        let width = |s: &[(OverviewButton, &str, f32, bool)]| -> f32 {
            s.iter().map(|b| b.2 + BTN_GAP).sum()
        };
        // Narrow window: drop what is also on a key or in the menu.
        for dropped in [
            &[OverviewButton::CopyTo][..],
            &[OverviewButton::SmallerCards, OverviewButton::LargerCards],
            &[OverviewButton::SelectAll],
        ] {
            if width(&specs) + PAD * 2.0 + MIN_STATUS_W <= client_w_dip {
                break;
            }
            specs.retain(|s| !dropped.contains(&s.0));
        }
        let mut x = (client_w_dip - PAD - width(&specs) + BTN_GAP).max(0.0);
        let status_rect =
            DipRect::new(PAD, top, (x - PAD - 8.0).max(0.0), OVERVIEW_BAR_HEIGHT_DIP);
        let y = top + (OVERVIEW_BAR_HEIGHT_DIP - BTN_H) * 0.5;
        let buttons = specs
            .into_iter()
            .map(|(button, label, w, enabled)| {
                let rect = DipRect::new(x, y, w, BTN_H);
                x += w + BTN_GAP;
                OverviewBarButton { button, label, rect, enabled }
            })
            .collect();
        Self {
            bar_rect: DipRect::new(0.0, top, client_w_dip, OVERVIEW_BAR_HEIGHT_DIP),
            status_rect,
            buttons,
        }
    }
}

/// Left-hand text of the action bar.
pub fn status_text(selected: usize, shown: usize, total: usize, ratings_left: usize) -> String {
    let mut text = if selected > 0 {
        format!("{selected} of {shown} selected")
    } else if shown == total {
        format!("{total} image{}", if total == 1 { "" } else { "s" })
    } else {
        format!("{shown} of {total} images")
    };
    if ratings_left > 0 {
        text.push_str(&format!("  ·  reading ratings, {ratings_left} left"));
    }
    text
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverviewHit {
    Card { index: usize, on_check: bool },
    Button(OverviewButton),
    Scrollbar,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorMove {
    Left,
    Right,
    Up,
    Down,
    PageUp,
    PageDown,
    First,
    Last,
}

/// Everything a renderer needs to draw the open overview.
pub struct OverviewFrame<'a> {
    pub state: &'a OverviewState,
    pub grid: OverviewGrid,
    pub bar: OverviewBar,
    pub status: String,
}

/// Selection, keyboard cursor and scroll position of the open overview.
#[derive(Debug, Default)]
pub struct OverviewState {
    pub scroll_y_dip: f32,
    pub hovered: Option<OverviewHit>,
    /// Pointer offset inside the scrollbar thumb while it is being dragged.
    pub scrollbar_grab: Option<f32>,
    /// Always a subset of the images the filter shows, so nothing hidden is ever acted on.
    selected: HashSet<PathBuf>,
    cursor: Option<(usize, PathBuf)>,
    anchor: Option<PathBuf>,
    /// Filter and search under which "select all" was used while ratings were still loading:
    /// images that turn up later under the same filter belong to the selection too.
    select_all_for: Option<(GalleryFilter, String)>,
    /// Columns and row height of the last layout, to keep the same images in view when they change.
    laid_out: Option<(usize, f32)>,
}

impl OverviewState {
    /// Opens with the cursor on the image being viewed and nothing selected.
    pub fn open_at(items: &[PathBuf], current: Option<usize>, grid: &OverviewGrid) -> Self {
        let mut state = Self::default();
        if let Some(i) = current.filter(|&i| i < items.len()) {
            state.set_cursor(items, i);
            let row = (i / grid.cols) as f32 * grid.row_stride();
            let centered = row - (grid.area.height() - grid.row_stride()) * 0.5;
            state.scroll_y_dip = centered.clamp(0.0, grid.max_scroll());
        }
        state.laid_out = Some((grid.cols, grid.row_stride()));
        state
    }

    pub fn is_selected(&self, path: &Path) -> bool {
        self.selected.contains(path)
    }

    pub fn selected_count(&self) -> usize {
        self.selected.len()
    }

    pub fn cursor(&self) -> Option<usize> {
        self.cursor.as_ref().map(|(i, _)| *i)
    }

    /// The selection in display order.
    pub fn selected_paths(&self, items: &[PathBuf]) -> Vec<PathBuf> {
        items.iter().filter(|p| self.selected.contains(*p)).cloned().collect()
    }

    fn set_cursor(&mut self, items: &[PathBuf], index: usize) {
        self.cursor = items.get(index).map(|p| (index, p.clone()));
    }

    pub fn clear_selection(&mut self) {
        self.selected.clear();
        self.select_all_for = None;
    }

    /// `ratings_pending`: the filter needs ratings that are still being read from disk.
    pub fn select_all(
        &mut self,
        items: &[PathBuf],
        filter: GalleryFilter,
        search: &str,
        ratings_pending: bool,
    ) {
        self.selected = items.iter().cloned().collect();
        self.select_all_for = ratings_pending.then(|| (filter, search.to_string()));
    }

    pub fn select_only(&mut self, items: &[PathBuf], index: usize) {
        self.clear_selection();
        if let Some(p) = items.get(index) {
            self.selected.insert(p.clone());
            self.anchor = Some(p.clone());
            self.set_cursor(items, index);
        }
    }

    pub fn toggle(&mut self, items: &[PathBuf], index: usize) {
        self.select_all_for = None;
        if let Some(p) = items.get(index) {
            if !self.selected.remove(p) {
                self.selected.insert(p.clone());
            }
            self.anchor = Some(p.clone());
            self.set_cursor(items, index);
        }
    }

    /// Selects everything from the last clicked card to `index`; `add` keeps the rest selected.
    fn select_range_to(&mut self, items: &[PathBuf], index: usize, add: bool) {
        self.select_all_for = None;
        let anchor = self
            .anchor
            .as_ref()
            .and_then(|a| items.iter().position(|p| p == a))
            .or(self.cursor())
            .unwrap_or(index)
            .min(items.len().saturating_sub(1));
        if !add {
            self.selected.clear();
        }
        self.anchor = items.get(anchor).cloned();
        if let Some(range) = items.get(anchor.min(index)..=anchor.max(index)) {
            self.selected.extend(range.iter().cloned());
        }
        self.set_cursor(items, index);
    }

    pub fn click(&mut self, items: &[PathBuf], index: usize, ctrl: bool, shift: bool) {
        if shift {
            self.select_range_to(items, index, ctrl);
        } else if ctrl {
            self.toggle(items, index);
        } else {
            self.select_only(items, index);
        }
    }

    /// Arrow keys: plain moves the selection, Shift extends it, Ctrl only moves the cursor.
    pub fn move_cursor(
        &mut self,
        items: &[PathBuf],
        grid: &OverviewGrid,
        step: CursorMove,
        ctrl: bool,
        shift: bool,
    ) {
        let Some(last) = items.len().checked_sub(1) else {
            return;
        };
        let cols = grid.cols;
        let page = cols * grid.rows_per_page();
        let target = match self.cursor().map(|c| c.min(last)) {
            None => match step {
                CursorMove::Last => last,
                _ => 0,
            },
            Some(cur) => match step {
                CursorMove::Left => cur.saturating_sub(1),
                CursorMove::Right => (cur + 1).min(last),
                CursorMove::Up => cur.checked_sub(cols).unwrap_or(cur),
                CursorMove::Down if cur / cols == last / cols => cur,
                CursorMove::Down => (cur + cols).min(last),
                CursorMove::PageUp => cur.checked_sub(page).unwrap_or(cur % cols),
                CursorMove::PageDown => (cur + page).min(last),
                CursorMove::First => 0,
                CursorMove::Last => last,
            },
        };
        if shift {
            self.select_range_to(items, target, ctrl);
        } else if ctrl {
            self.set_cursor(items, target);
        } else {
            self.select_only(items, target);
        }
        self.scroll_y_dip = grid.scroll_to_reveal(target, self.scroll_y_dip);
    }

    pub fn scroll_by(&mut self, delta_dip: f32, grid: &OverviewGrid) {
        self.scroll_y_dip = (self.scroll_y_dip + delta_dip).clamp(0.0, grid.max_scroll());
    }

    /// Call after the shown images changed: drops whatever is no longer shown from the selection.
    pub fn sync_items(
        &mut self,
        items: &[PathBuf],
        filter: GalleryFilter,
        search: &str,
        ratings_pending: bool,
    ) {
        let same_filter = self
            .select_all_for
            .as_ref()
            .is_some_and(|(f, s)| *f == filter && s == search);
        if same_filter {
            self.selected = items.iter().cloned().collect();
        } else if !self.selected.is_empty() {
            let shown: HashSet<&PathBuf> = items.iter().collect();
            self.selected.retain(|p| shown.contains(p));
        }
        if !same_filter || !ratings_pending {
            self.select_all_for = None;
        }
        if let Some((old, path)) = self.cursor.take() {
            let index = match items.get(old) {
                Some(p) if *p == path => old,
                _ => items
                    .iter()
                    .position(|p| *p == path)
                    .unwrap_or(old.min(items.len().saturating_sub(1))),
            };
            self.set_cursor(items, index);
        }
        // Hover indices refer to the old list.
        self.hovered = None;
    }

    /// Call after the window or card size changed: keeps the first visible row in view.
    pub fn relayout(&mut self, grid: &OverviewGrid) {
        let now = (grid.cols, grid.row_stride());
        if let Some((cols, stride)) = self.laid_out.replace(now)
            && (cols, stride) != now
        {
            let row = (self.scroll_y_dip / stride).floor();
            let first = row as usize * cols;
            let part = self.scroll_y_dip / stride - row;
            self.scroll_y_dip = ((first / grid.cols) as f32 + part) * grid.row_stride();
        }
        self.scroll_y_dip = self.scroll_y_dip.clamp(0.0, grid.max_scroll());
    }

    pub fn hit_test(&self, grid: &OverviewGrid, bar: &OverviewBar, x: f32, y: f32) -> Option<OverviewHit> {
        if bar.bar_rect.contains(x, y) {
            return bar
                .buttons
                .iter()
                .find(|b| b.enabled && b.rect.contains(x, y))
                .map(|b| OverviewHit::Button(b.button));
        }
        if x >= grid.area.right - SCROLLBAR_W
            && grid.area.contains(x, y)
            && grid.scrollbar_rects(self.scroll_y_dip).is_some()
        {
            return Some(OverviewHit::Scrollbar);
        }
        let index = grid.index_at(x, y, self.scroll_y_dip)?;
        let card = grid.card(index, self.scroll_y_dip).card_rect;
        Some(OverviewHit::Card { index, on_check: check_rect(card).contains(x, y) })
    }

    /// Starts dragging the scrollbar; a click beside the thumb jumps there first.
    pub fn grab_scrollbar(&mut self, grid: &OverviewGrid, y: f32) {
        if let Some((_, thumb)) = grid.scrollbar_rects(self.scroll_y_dip) {
            let inside = y >= thumb.top && y <= thumb.bottom;
            self.scrollbar_grab = Some(if inside { y - thumb.top } else { thumb.height() * 0.5 });
            self.drag_scrollbar(grid, y);
        }
    }

    pub fn drag_scrollbar(&mut self, grid: &OverviewGrid, y: f32) {
        if let Some(grab) = self.scrollbar_grab {
            self.scroll_y_dip = grid.scroll_from_thumb_top(y - grab);
        }
    }
}

/// A star or flag key applied to a whole selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RatingEdit {
    Stars(u8),
    Flag(u8),
}

impl RatingEdit {
    pub fn from_action(action: Action) -> Option<Self> {
        Some(match action {
            Action::ClearRating => Self::Stars(0),
            Action::Rate1 => Self::Stars(1),
            Action::Rate2 => Self::Stars(2),
            Action::Rate3 => Self::Stars(3),
            Action::Rate4 => Self::Stars(4),
            Action::Rate5 => Self::Stars(5),
            Action::ToggleAccept => Self::Flag(PICK_ACCEPTED),
            Action::ToggleReject => Self::Flag(PICK_REJECTED),
            _ => return None,
        })
    }

    /// Like the single-image keys, repeating an edit takes it back, but only once every selected
    /// image has it: a mixed selection is first made uniform.
    pub fn resolve(self, current: &[ImageRatingMeta]) -> Self {
        let uniform = !current.is_empty() && current.iter().all(|&m| self.apply(m) == m);
        match self {
            Self::Stars(_) if uniform => Self::Stars(0),
            Self::Flag(_) if uniform => Self::Flag(PICK_NONE),
            other => other,
        }
    }

    pub fn apply(self, mut meta: ImageRatingMeta) -> ImageRatingMeta {
        match self {
            Self::Stars(n) => meta.rating = n,
            Self::Flag(f) => meta.pick_label = f,
        }
        meta
    }

    pub fn describe(self, count: usize) -> String {
        let images = plural(count);
        match self {
            Self::Stars(0) => format!("Cleared the rating of {images}"),
            Self::Stars(n) => format!("Rated {images} {}", "★".repeat(usize::from(n))),
            Self::Flag(PICK_ACCEPTED) => format!("Accepted {images}"),
            Self::Flag(PICK_REJECTED) => format!("Rejected {images}"),
            Self::Flag(_) => format!("Unflagged {images}"),
        }
    }
}

fn plural(count: usize) -> String {
    format!("{count} image{}", if count == 1 { "" } else { "s" })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileOpKind {
    Move(PathBuf),
    Copy(PathBuf),
    Recycle,
}

/// A batch file operation on images the user selected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileOp {
    pub kind: FileOpKind,
    pub paths: Vec<PathBuf>,
}

impl FileOp {
    /// Result message. `done` counts images, not sidecars.
    pub fn describe(&self, done: usize) -> String {
        let total = self.paths.len();
        let what = if let ([one], 1) = (&self.paths[..], done) {
            one.file_name().unwrap_or_default().to_string_lossy().into_owned()
        } else if done == total {
            plural(total)
        } else {
            format!("{done} of {}", plural(total))
        };
        let folder = |p: &Path| {
            p.file_name()
                .map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned())
        };
        match &self.kind {
            FileOpKind::Move(d) => format!("Moved {what} to {}", folder(d)),
            FileOpKind::Copy(d) => format!("Copied {what} to {}", folder(d)),
            #[cfg(windows)]
            FileOpKind::Recycle => format!("Moved {what} to Recycle Bin"),
            #[cfg(not(windows))]
            FileOpKind::Recycle => format!("Moved {what} to Trash"),
        }
    }

    /// Images that are gone from their folder after the operation ran.
    pub fn removed_paths(&self) -> HashSet<PathBuf> {
        // An unreachable drive is an error, not a missing file.
        self.paths
            .iter()
            .filter(|p| matches!(p.try_exists(), Ok(false)))
            .cloned()
            .collect()
    }

    /// The `.xmp` sidecars that belong to these images. Lists each folder once, so it stays fast
    /// for thousands of files.
    ///
    /// `NAME.xmp` may be shared by a RAW + JPEG pair. It is only recycled along with the last of
    /// them. When moving, it follows the RAW, whose develop settings it usually holds.
    pub fn sidecars(&self) -> Vec<PathBuf> {
        let mut by_folder: HashMap<&Path, Vec<&PathBuf>> = HashMap::new();
        for p in &self.paths {
            by_folder.entry(p.parent().unwrap_or(Path::new(""))).or_default().push(p);
        }
        let mut out = Vec::new();
        for (folder, paths) in by_folder {
            let Ok(entries) = std::fs::read_dir(folder) else {
                continue;
            };
            let batch: HashSet<String> =
                paths.iter().filter_map(|p| p.file_name()).map(fold_name).collect();
            let mut sidecars: HashMap<String, PathBuf> = HashMap::new();
            // Images staying behind, by stem; the flag tells whether one of them is a RAW.
            let mut staying: HashMap<String, bool> = HashMap::new();
            for entry in entries.flatten() {
                let name = PathBuf::from(entry.file_name());
                let folded = fold_name(name.as_os_str());
                if name.extension().is_some_and(|e| e.eq_ignore_ascii_case("xmp")) {
                    sidecars.insert(folded, folder.join(&name));
                } else if is_supported_extension(&name)
                    && !batch.contains(&folded)
                    && let Some(stem) = name.file_stem()
                {
                    *staying.entry(fold_name(stem)).or_default() |= is_raw_extension(&name);
                }
            }
            for p in paths {
                let (Some(name), Some(stem)) = (p.file_name(), p.file_stem()) else {
                    continue;
                };
                if let Some(own) = sidecars.remove(&format!("{}.xmp", fold_name(name))) {
                    out.push(own);
                }
                let sibling = staying.get(&fold_name(stem)).copied();
                let goes_along = match (&self.kind, sibling) {
                    (FileOpKind::Copy(_), _) | (_, None) => true,
                    (FileOpKind::Move(_), Some(raw_stays)) => is_raw_extension(p) && !raw_stays,
                    (FileOpKind::Recycle, Some(_)) => false,
                };
                if goes_along
                    && let Some(shared) = sidecars.remove(&format!("{}.xmp", fold_name(stem)))
                {
                    out.push(shared);
                }
            }
        }
        out.sort();
        out
    }
}

/// `IMG.CR3.xmp` belongs to `IMG` just like `IMG.CR3` and `IMG.xmp`.
fn base_len(name: &Path) -> usize {
    let is_xmp = name.extension().is_some_and(|e| e.eq_ignore_ascii_case("xmp"));
    let stem = Path::new(name.file_stem().unwrap_or_default());
    if is_xmp && is_supported_extension(stem) {
        stem.file_stem().unwrap_or_default().len()
    } else {
        stem.as_os_str().len()
    }
}

/// File names compare like this on the current system.
fn fold_name(name: &std::ffi::OsStr) -> String {
    let name = name.to_string_lossy();
    if cfg!(windows) { name.to_lowercase() } else { name.into_owned() }
}

/// Puts the files of one picture (RAW, JPEG, sidecars) together.
fn transfer_groups(files: &[PathBuf]) -> Vec<Vec<&PathBuf>> {
    let mut groups: std::collections::BTreeMap<(&Path, String), Vec<&PathBuf>> = Default::default();
    for f in files {
        let Some(name) = f.file_name() else {
            continue;
        };
        let mut base = fold_name(name);
        base.truncate(base_len(Path::new(&base)));
        groups.entry((f.parent().unwrap_or(Path::new("")), base)).or_default().push(f);
    }
    groups.into_values().collect()
}

/// `IMG.CR3` becomes `IMG (n).CR3`; 0 keeps the name.
fn numbered_name(file: &Path, n: u32) -> std::ffi::OsString {
    let name = file.file_name().unwrap_or_default();
    if n == 0 {
        return name.to_os_string();
    }
    // The base ends at an ASCII dot or the end of the name, so this split is valid.
    let len = base_len(Path::new(name));
    let name = name.to_string_lossy();
    format!("{} ({n}){}", &name[..len], &name[len..]).into()
}

/// Decides under which name every file goes into `dest` so that nothing there is overwritten. If
/// a name is taken, the whole picture (RAW, JPEG, sidecars) gets the same number.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn plan_transfer(
    files: &[PathBuf],
    dest: &Path,
) -> std::io::Result<Vec<Vec<(PathBuf, PathBuf)>>> {
    let mut taken = HashSet::new();
    for entry in std::fs::read_dir(dest)? {
        taken.insert(fold_name(&entry?.file_name()));
    }
    let mut plan = Vec::new();
    for group in transfer_groups(files) {
        for n in 0.. {
            let names: Vec<_> = group.iter().map(|f| numbered_name(f, n)).collect();
            if names.iter().any(|name| taken.contains(&fold_name(name))) {
                continue;
            }
            taken.extend(names.iter().map(|name| fold_name(name)));
            plan.push(
                group.iter().zip(&names).map(|(f, name)| ((*f).clone(), dest.join(name))).collect(),
            );
            break;
        }
    }
    Ok(plan)
}

/// Moves or copies `files` into `dest` where no system file dialog does it for us. Never
/// overwrites: on a name clash the file, together with its RAW/JPEG sibling and sidecar, gets a
/// number appended. Returns one message per file that failed.
#[cfg(any(not(windows), test))]
pub fn transfer_files(files: &[PathBuf], dest: &Path, copy: bool) -> Vec<String> {
    use std::fs::OpenOptions;
    use std::io::ErrorKind;

    let mut errors = Vec::new();
    'groups: for members in &transfer_groups(files) {
        // Claim every name of the group by creating it empty: that fails if it already exists,
        // so nothing can be overwritten even if another program writes there at the same time.
        let mut claimed: Vec<PathBuf> = Vec::new();
        for n in 0u32.. {
            let mut clash = false;
            for file in members {
                let name = file.file_name().unwrap_or_default();
                let target = dest.join(numbered_name(file, n));
                match OpenOptions::new().write(true).create_new(true).open(&target) {
                    Ok(_) => claimed.push(target),
                    Err(e) if e.kind() == ErrorKind::AlreadyExists && n < 10_000 => {
                        clash = true;
                        break;
                    }
                    Err(e) => {
                        errors.push(format!("{}: {e}", name.to_string_lossy()));
                        for c in &claimed {
                            let _ = std::fs::remove_file(c);
                        }
                        continue 'groups;
                    }
                }
            }
            if !clash {
                break;
            }
            for c in claimed.drain(..) {
                let _ = std::fs::remove_file(c);
            }
        }
        for (file, target) in members.iter().zip(&claimed) {
            if let Err(e) = transfer_one(file, target, copy) {
                let _ = std::fs::remove_file(target);
                let name = file.file_name().unwrap_or_default().to_string_lossy();
                errors.push(format!("{name}: {e}"));
            }
        }
    }
    errors
}

#[cfg(any(not(windows), test))]
fn transfer_one(src: &Path, target: &Path, copy: bool) -> std::io::Result<()> {
    use std::fs::{self, FileTimes, OpenOptions};
    if !copy && fs::rename(src, target).is_ok() {
        return Ok(());
    }
    // Another drive: copy completely, and only then remove the original.
    let meta = fs::metadata(src)?;
    // Opened first, because a read-only original makes the copy read-only as well.
    let out = OpenOptions::new().write(true).open(target)?;
    fs::copy(src, target)?;
    if let Ok(modified) = meta.modified() {
        let _ = out.set_times(FileTimes::new().set_modified(modified));
    }
    if copy {
        return Ok(());
    }
    out.sync_all()?;
    if out.metadata()?.len() != meta.len() {
        return Err(std::io::Error::other("copy is incomplete"));
    }
    fs::remove_file(src)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn names(n: usize) -> Vec<PathBuf> {
        (0..n).map(|i| PathBuf::from(format!("img{i:04}.jpg"))).collect()
    }

    fn grid(count: usize) -> OverviewGrid {
        OverviewGrid::new(1280.0, 800.0, 40.0, 1, count, false)
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir()
            .join(format!("imgview_overview_{name}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn bar_keeps_moving_and_recycling_in_narrow_windows() {
        for w in [320.0, 420.0, 640.0, 900.0, 1600.0] {
            let bar = OverviewBar::new(w, 600.0, 3, 10, 1);
            let has = |b| bar.buttons.iter().any(|x| x.button == b);
            assert!(has(OverviewButton::MoveTo) && has(OverviewButton::Recycle), "{w}");
            assert_eq!(has(OverviewButton::SmallerCards), has(OverviewButton::LargerCards), "{w}");
            for pair in bar.buttons.windows(2) {
                assert!(pair[0].rect.right <= pair[1].rect.left, "{w}");
            }
        }
    }

    #[test]
    fn grid_only_lays_out_visible_cards_and_hit_tests_them() {
        for step in 0..OVERVIEW_CARD_WIDTHS.len() as u8 {
            for (w, h) in [(320.0, 240.0), (1280.0, 800.0), (3840.0, 2100.0)] {
                let g = OverviewGrid::new(w, h, 40.0, step, 10_000, false);
                for scroll in [0.0, 1234.5, g.max_scroll()] {
                    let vis = g.visible_range(scroll);
                    let rows = vis.len().div_ceil(g.cols);
                    assert!(rows as f32 <= g.area.height() / g.row_stride() + 2.0);
                    for i in vis.clone() {
                        let c = g.card(i, scroll).card_rect;
                        assert!(c.left >= 0.0 && c.right <= w - SCROLLBAR_W);
                        assert!(c.bottom > g.area.top - GAP && c.top < g.area.bottom);
                        let (cx, cy) = ((c.left + c.right) / 2.0, (c.top + c.bottom) / 2.0);
                        if g.area.contains(cx, cy) {
                            assert_eq!(g.index_at(cx, cy, scroll), Some(i));
                        }
                    }
                }
                // The last card is fully visible at the very bottom.
                let last = g.card(9_999, g.max_scroll()).card_rect;
                assert!(last.bottom <= g.area.bottom && last.top >= g.area.top - g.card_h);
            }
        }
        assert_eq!(grid(0).visible_range(0.0), 0..0);
        assert_eq!(grid(3).max_scroll(), 0.0);
    }

    #[test]
    fn scrollbar_round_trips_and_reveal_shows_the_whole_card() {
        let g = grid(5_000);
        for scroll in [0.0, 777.0, g.max_scroll()] {
            let (track, thumb) = g.scrollbar_rects(scroll).unwrap();
            assert!(thumb.top >= track.top - 0.01 && thumb.bottom <= track.bottom + 0.01);
            assert!((g.scroll_from_thumb_top(thumb.top) - scroll).abs() < 2.0);
        }
        for i in [0, 7, 2_500, 4_999] {
            for from in [0.0, 9_000.0, g.max_scroll()] {
                let s = g.scroll_to_reveal(i, from);
                let c = g.card(i, s).card_rect;
                assert!(c.top >= g.area.top && c.bottom <= g.area.bottom, "card {i} from {from}");
            }
        }
        assert!(g.scrollbar_rects(0.0).is_some() && grid(3).scrollbar_rects(0.0).is_none());
    }

    #[test]
    fn load_order_starts_with_the_visible_cards() {
        let g = grid(5_000);
        let vis = g.visible_range(4_000.0);
        let order = g.load_order(4_000.0);
        assert_eq!(order[..vis.len()], vis.clone().collect::<Vec<_>>()[..]);
        assert_eq!(order[vis.len()], vis.end);
        assert_eq!(order.iter().collect::<HashSet<_>>().len(), order.len());
        assert!(order.iter().all(|&i| i < 5_000));
    }

    #[test]
    fn bar_buttons_stay_apart_and_need_a_selection() {
        for w in [320.0, 420.0, 640.0, 1280.0] {
            let bar = OverviewBar::new(w, 600.0, 2, 10, 1);
            assert!(bar.status_rect.right <= bar.buttons[0].rect.left);
            assert!(bar.buttons.last().unwrap().rect.right <= w);
            for pair in bar.buttons.windows(2) {
                assert!(pair[0].rect.right < pair[1].rect.left);
            }
            assert!(bar.buttons.iter().any(|b| b.button == OverviewButton::MoveTo && b.enabled));
            assert!(bar.status_rect.width() >= 80.0, "{w}: {}", bar.status_rect.width());
        }
        let idle = OverviewBar::new(1280.0, 600.0, 0, 10, 0);
        for b in idle.buttons {
            let on = matches!(b.button, OverviewButton::SelectAll | OverviewButton::LargerCards);
            assert_eq!(b.enabled, on, "{:?}", b.button);
        }
    }

    #[test]
    fn mouse_and_keyboard_selection() {
        let items = names(100);
        let g = grid(100);
        let mut s = OverviewState::open_at(&items, Some(12), &g);
        assert_eq!((s.cursor(), s.selected_count()), (Some(12), 0));

        s.click(&items, 3, false, false);
        s.click(&items, 6, false, true);
        assert_eq!(s.selected_paths(&items), items[3..=6]);
        s.click(&items, 1, false, true);
        assert_eq!(s.selected_paths(&items), items[1..=3], "range keeps its anchor");
        s.click(&items, 9, true, false);
        assert_eq!(s.selected_count(), 4);
        s.click(&items, 11, true, true);
        assert_eq!(s.selected_count(), 6, "Ctrl+Shift adds the range");
        s.click(&items, 9, true, false);
        assert!(!s.is_selected(&items[9]));

        s.select_only(&items, 0);
        s.move_cursor(&items, &g, CursorMove::Down, false, false);
        assert_eq!(s.selected_paths(&items), [items[g.cols].clone()]);
        s.move_cursor(&items, &g, CursorMove::Right, false, true);
        assert_eq!(s.selected_count(), 2);
        s.move_cursor(&items, &g, CursorMove::Last, true, false);
        assert_eq!((s.cursor(), s.selected_count()), (Some(99), 2), "Ctrl only moves the cursor");
        s.move_cursor(&items, &g, CursorMove::Down, false, false);
        assert_eq!(s.cursor(), Some(99));
        s.move_cursor(&items, &g, CursorMove::First, false, true);
        assert_eq!(s.scroll_y_dip, 0.0);
        s.move_cursor(&[], &g, CursorMove::Down, false, false);
    }

    #[test]
    fn hidden_images_leave_the_selection() {
        let items = names(20);
        let filter = GalleryFilter::default();
        let mut s = OverviewState::default();
        s.select_all(&items, filter, "", false);
        assert_eq!(s.selected_count(), 20);
        s.sync_items(&items[5..8], filter, "x", false);
        assert_eq!(s.selected_paths(&items), items[5..8]);
        // Showing everything again must not bring them back.
        s.sync_items(&items, filter, "", false);
        assert_eq!(s.selected_count(), 3);
    }

    #[test]
    fn select_all_covers_images_whose_rating_arrives_later() {
        let items = names(20);
        let rejected = GalleryFilter { rejected: true, ..Default::default() };
        let mut s = OverviewState::default();
        s.select_all(&items[..4], rejected, "", true);
        s.sync_items(&items[..9], rejected, "", true);
        assert_eq!(s.selected_count(), 9);
        s.sync_items(&items[..12], rejected, "", false);
        assert_eq!(s.selected_count(), 12);
        // Loading is over: files that appear now were never part of "all".
        s.sync_items(&items, rejected, "", false);
        assert_eq!(s.selected_count(), 12);

        // Nor may changing the filter while loading select more.
        s.select_all(&items[..4], rejected, "", true);
        s.sync_items(&items, GalleryFilter::default(), "", false);
        assert_eq!(s.selected_count(), 4);
    }

    #[test]
    fn cursor_follows_its_image_and_scroll_survives_a_resize() {
        let items = names(500);
        let g = grid(500);
        let mut s = OverviewState::open_at(&items, Some(250), &g);
        s.sync_items(&items[100..], GalleryFilter::default(), "", false);
        assert_eq!(s.cursor(), Some(150));
        s.sync_items(&items[..50], GalleryFilter::default(), "", false);
        assert_eq!(s.cursor(), Some(49));

        let mut s = OverviewState::open_at(&items, Some(250), &g);
        let first = g.visible_range(s.scroll_y_dip).start;
        let narrow = OverviewGrid::new(700.0, 800.0, 40.0, 1, 500, false);
        s.relayout(&narrow);
        assert!(narrow.visible_range(s.scroll_y_dip).contains(&first));
    }

    #[test]
    fn batch_rating_toggles_only_when_uniform() {
        let m = |rating, pick_label| ImageRatingMeta { rating, pick_label };
        let reject = RatingEdit::from_action(Action::ToggleReject).unwrap();
        assert_eq!(reject.resolve(&[m(0, PICK_REJECTED), m(2, PICK_NONE)]), reject);
        let off = reject.resolve(&[m(0, PICK_REJECTED), m(2, PICK_REJECTED)]);
        assert_eq!(off.apply(m(2, PICK_REJECTED)), m(2, PICK_NONE));
        let three = RatingEdit::Stars(3);
        assert_eq!(three.resolve(&[m(3, 0), m(1, 0)]), three);
        assert_eq!(three.resolve(&[m(3, 0)]), RatingEdit::Stars(0));
        assert_eq!(RatingEdit::from_action(Action::ZoomFit), None);
    }

    #[test]
    fn sidecars_follow_their_images() {
        let dir = temp_dir("sidecars");
        for f in ["a.jpg", "a.xmp", "p.cr3", "p.jpg", "p.xmp", "q.cr3", "q.cr3.xmp", "z.xmp"] {
            fs::write(dir.join(f), b"x").unwrap();
        }
        let run = |kind: &FileOpKind, files: &[&str]| -> Vec<String> {
            FileOp { kind: kind.clone(), paths: files.iter().map(|f| dir.join(f)).collect() }
                .sidecars()
                .iter()
                .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
                .collect()
        };
        let mv = FileOpKind::Move(PathBuf::from("elsewhere"));
        let cp = FileOpKind::Copy(PathBuf::from("elsewhere"));
        for kind in [&mv, &cp, &FileOpKind::Recycle] {
            assert_eq!(run(kind, &["a.jpg", "q.cr3"]), ["a.xmp", "q.cr3.xmp"]);
            assert_eq!(run(kind, &["p.cr3", "p.jpg"]), ["p.xmp"], "whole pair, listed once");
        }
        assert!(run(&mv, &["p.jpg"]).is_empty(), "the RAW keeps its develop settings");
        assert_eq!(run(&mv, &["p.cr3"]), ["p.xmp"]);
        assert!(run(&FileOpKind::Recycle, &["p.cr3"]).is_empty());
        assert_eq!(run(&cp, &["p.jpg"]), ["p.xmp"]);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn transfer_never_overwrites_and_keeps_groups_together() {
        let root = temp_dir("transfer");
        let (src, dst) = (root.join("src"), root.join("dst"));
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&dst).unwrap();
        for f in ["é.cr3", "é.jpg", "é.xmp", "é.cr3.xmp", "new.png"] {
            fs::write(src.join(f), format!("new {f}")).unwrap();
        }
        fs::write(dst.join("é.jpg"), b"old").unwrap();
        let files: Vec<PathBuf> =
            fs::read_dir(&src).unwrap().map(|e| e.unwrap().path()).collect();
        let list = |d: &Path| {
            let mut v: Vec<String> = fs::read_dir(d)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            v.sort();
            v
        };

        assert!(transfer_files(&files, &dst, true).is_empty());
        assert_eq!(list(&src).len(), 5, "copying leaves the originals");
        assert_eq!(fs::read(dst.join("é.jpg")).unwrap(), b"old");
        assert_eq!(
            list(&dst),
            ["new.png", "é (1).cr3", "é (1).cr3.xmp", "é (1).jpg", "é (1).xmp", "é.jpg"]
        );

        assert!(transfer_files(&files, &dst, false).is_empty());
        assert!(list(&src).is_empty());
        assert_eq!(list(&dst).len(), 11);
        assert_eq!(fs::read(dst.join("é (2).jpg")).unwrap(), "new é.jpg".as_bytes());
        assert_eq!(fs::read(dst.join("é (1).jpg")).unwrap(), "new é.jpg".as_bytes());

        // A failed file is reported and leaves nothing behind.
        let gone = src.join("missing.jpg");
        assert_eq!(transfer_files(&[gone], &dst, false).len(), 1);
        assert!(!dst.join("missing.jpg").exists());
        fs::remove_dir_all(&root).unwrap();
    }
}

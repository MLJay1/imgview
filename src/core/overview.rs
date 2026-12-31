//! Folder overview: the gallery strip as a full-window grid with multi-selection and batch file
//! operations. Everything here is plain state and geometry shared by both platforms; nothing is
//! created until the overview is opened.

use crate::core::folder_ops::FolderTask;
use crate::core::config::Action;
use crate::core::dates::Section;
use crate::core::decode::is_raw_extension;
use crate::core::video::{is_media, is_video};
use crate::core::folder::GalleryFilter;
use crate::core::metadata::{ImageRatingMeta, PICK_ACCEPTED, PICK_NONE, PICK_REJECTED};
use crate::core::tags::ColorLabel;
use crate::core::export::ExportJob;
use crate::core::import::ImportJob;
use crate::core::rename::RenameJob;
use crate::core::ui::{DipRect, GalleryItemLayout};
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub const OVERVIEW_BAR_HEIGHT_DIP: f32 = 44.0;
/// Smallest card width per size step; cards then stretch to fill the row.
pub const OVERVIEW_CARD_WIDTHS: [f32; 5] = [112.0, 152.0, 200.0, 264.0, 344.0];
/// Reading this many ratings from disk at once is unnoticeable; more would freeze the window.
pub const MAX_BLOCKING_RATING_READS: usize = 64;

pub const PAD: f32 = 12.0;
const GAP: f32 = 8.0;
const SCROLLBAR_W: f32 = 12.0;
const LABEL_H: f32 = 18.0;
/// Height of a date heading, and the additional space above all but the first.
const HEADING_H: f32 = 32.0;
const SECTION_GAP: f32 = 6.0;
/// Room below the last row so the floating search bar never covers it for good.
const SEARCH_CLEARANCE: f32 = 46.0;

/// Cards below one heading; without headings there is just one group.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Group {
    section: Option<Section>,
    start: usize,
    end: usize,
    /// Top of the heading and of the first card, from the start of the content.
    top: f32,
    cards_top: f32,
}

/// Position of every card for one window size. Cheap to rebuild whenever it is needed.
#[derive(Debug, Clone, PartialEq)]
pub struct OverviewGrid {
    pub area: DipRect,
    pub count: usize,
    pub cols: usize,
    pub card_w: f32,
    pub card_h: f32,
    bottom_pad: f32,
    /// At least one.
    groups: Vec<Group>,
}

impl OverviewGrid {
    pub fn new(
        left_dip: f32,
        right_dip: f32,
        client_h_dip: f32,
        toolbar_h_dip: f32,
        size_step: u8,
        count: usize,
        search_open: bool,
    ) -> Self {
        let height = (client_h_dip - toolbar_h_dip - OVERVIEW_BAR_HEIGHT_DIP).max(1.0);
        let width = right_dip - left_dip;
        let area = DipRect::new(left_dip, toolbar_h_dip, width.max(1.0), height);
        let min_w = OVERVIEW_CARD_WIDTHS[usize::from(size_step).min(OVERVIEW_CARD_WIDTHS.len() - 1)];
        let usable = (width - PAD * 2.0 - SCROLLBAR_W).max(40.0);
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
            groups: vec![Group { section: None, start: 0, end: count, top: PAD, cards_top: PAD }],
        }
    }

    /// Puts a heading above each of these; the first one has to start at 0.
    pub fn with_sections(mut self, sections: &[Section]) -> Self {
        if sections.is_empty() || self.count == 0 {
            return self;
        }
        self.groups.clear();
        let mut top = PAD;
        for (i, section) in sections.iter().enumerate().filter(|(_, s)| s.start < self.count) {
            let end = sections.get(i + 1).map_or(self.count, |next| next.start.min(self.count));
            let (start, cards_top) = (section.start, top + HEADING_H);
            self.groups.push(Group { section: Some(*section), start, end, top, cards_top });
            let rows = (end - start).div_ceil(self.cols);
            top = cards_top + rows as f32 * self.row_stride() + SECTION_GAP;
        }
        self
    }

    fn group_index(&self, index: usize) -> usize {
        self.groups.partition_point(|g| g.start <= index).saturating_sub(1)
    }

    /// Top of the card, from the start of the content.
    fn card_top(&self, index: usize) -> f32 {
        let group = &self.groups[self.group_index(index)];
        group.cards_top + ((index - group.start) / self.cols) as f32 * self.row_stride()
    }

    /// The headings that are on screen.
    pub fn headings(&self, scroll_y: f32) -> Vec<(DipRect, Section)> {
        let w = self.area.width() - PAD * 2.0 - SCROLLBAR_W;
        self.groups
            .iter()
            .filter(|g| g.cards_top > scroll_y && g.top < scroll_y + self.area.height())
            .filter_map(|g| {
                let y = self.area.top + g.top - scroll_y;
                Some((DipRect::new(self.area.left + PAD + 2.0, y, w, HEADING_H - 4.0), g.section?))
            })
            .collect()
    }

    /// The card below this one, or the same if it is in the last row.
    fn below(&self, index: usize) -> usize {
        let at = self.group_index(index);
        let group = &self.groups[at];
        let place = index - group.start;
        if place / self.cols < (group.end - 1 - group.start) / self.cols {
            return (index + self.cols).min(group.end - 1);
        }
        self.groups.get(at + 1).map_or(index, |g| (g.start + place % self.cols).min(g.end - 1))
    }

    fn above(&self, index: usize) -> usize {
        let at = self.group_index(index);
        let place = index - self.groups[at].start;
        if place >= self.cols {
            return index - self.cols;
        }
        let Some(group) = at.checked_sub(1).map(|i| &self.groups[i]) else { return index };
        let last_row = (group.end - 1 - group.start) / self.cols * self.cols;
        (group.start + last_row + place).min(group.end - 1)
    }

    pub fn row_stride(&self) -> f32 {
        self.card_h + GAP
    }

    fn content_h(&self) -> f32 {
        let last = &self.groups[self.groups.len() - 1];
        let rows = (last.end - last.start).div_ceil(self.cols);
        last.cards_top + PAD + rows as f32 * self.row_stride() - GAP + self.bottom_pad
    }

    pub fn max_scroll(&self) -> f32 {
        (self.content_h() - self.area.height()).max(0.0)
    }

    pub fn rows_per_page(&self) -> usize {
        ((self.area.height() / self.row_stride()).floor() as usize).max(1)
    }

    pub fn card(&self, index: usize, scroll_y: f32) -> GalleryItemLayout {
        let column = (index - self.groups[self.group_index(index)].start) % self.cols;
        let x = self.area.left + PAD + column as f32 * (self.card_w + GAP);
        let y = self.area.top + self.card_top(index) - scroll_y;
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
        self.indices_in_content_y(scroll_y, scroll_y + self.area.height())
    }

    /// Indices of all cards whose vertical span overlaps `[top_y, bottom_y]` in content coordinates
    /// (`y - area.top + scroll_y`).
    pub fn indices_in_content_y(&self, top_y: f32, bottom_y: f32) -> Range<usize> {
        let (stride, top_y, bottom_y) = (self.row_stride(), top_y.min(bottom_y), top_y.max(bottom_y));
        // The last group whose cards begin above `y`, and how far it is from there to `y`.
        let group_at = |y: f32| {
            let at = self.groups.partition_point(|g| g.cards_top <= y).saturating_sub(1);
            (&self.groups[at], (y - self.groups[at].cards_top).max(0.0))
        };
        let (group, below) = group_at(bottom_y);
        let end = (group.start + (below / stride).ceil() as usize * self.cols).min(group.end);
        let (group, above) = group_at(top_y.max(0.0));
        let start = (group.start + (above / stride).floor() as usize * self.cols).min(group.end);
        start.min(end)..end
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
        let card_top = self.card_top(index);
        let group = &self.groups[self.group_index(index)];
        // Together with the heading right above it.
        let top = if card_top <= group.cards_top { group.top } else { card_top } - PAD;
        let bottom = card_top + PAD + self.card_h + self.bottom_pad - self.area.height();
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

/// Left-hand text of the action bar. `stacked` images are hidden behind the selected ones. `total`
/// comes with the number of videos in it.
pub fn status_text(
    (selected, stacked): (usize, usize),
    shown: usize,
    (total, videos): (usize, usize),
    ratings_left: usize,
) -> String {
    let count_videos = || format!("{videos} video{}", if videos == 1 { "" } else { "s" });
    let mut text = if stacked > 0 {
        format!("{selected} of {shown} selected ({})", plural(selected + stacked))
    } else if selected > 0 {
        format!("{selected} of {shown} selected")
    } else if shown == total {
        match (total - videos, videos) {
            (images, 0) => plural(images),
            (0, _) => count_videos(),
            (images, _) => format!("{}, {}", plural(images), count_videos()),
        }
    } else if videos == 0 {
        format!("{shown} of {total} images")
    } else if videos == total {
        format!("{shown} of {total} videos")
    } else {
        format!("{shown} of {total} images and videos")
    };
    if ratings_left > 0 {
        text.push_str(&format!("  ·  reading ratings, {ratings_left} left"));
    }
    text
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverviewHit {
    Card { index: usize, on_check: bool },
    /// Mark of a burst; opens or closes its stack.
    Stack(usize),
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
    /// Shown if there are no images.
    pub empty_text: std::borrow::Cow<'static, str>,
    /// File names below the images.
    pub show_names: bool,
    /// Dim rejected cards even if `gallery_rejected_dim` is off (used during grace period or Show Rejected).
    pub dim_all_rejected: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarqueeMode {
    Replace,
    Add,
    Toggle,
}

/// Active rubber-band (marquee) selection drag in a grid.
#[derive(Debug, Clone)]
pub struct MarqueeSelection {
    /// Anchor in grid content coordinates: `(x_dip, y_dip - area.top + scroll_y_dip)`.
    pub anchor_x: f32,
    pub anchor_content_y: f32,
    /// Current pointer position in window DIPs.
    pub current_x: f32,
    pub current_y: f32,
    pub mode: MarqueeMode,
    /// Becomes `true` once the pointer moves past the drag threshold.
    pub active: bool,
    /// Selection snapshot taken on mouse-down, so shrinking or cancelling restores it cleanly.
    pub baseline: HashSet<PathBuf>,
}

impl MarqueeSelection {
    const THRESHOLD: f32 = 4.0;
    const EDGE_ZONE: f32 = 24.0;

    /// Clamped screen-space rectangle of the selection box while active.
    pub fn screen_rect(&self, grid: &OverviewGrid, scroll_y_dip: f32) -> Option<DipRect> {
        if !self.active {
            return None;
        }
        let y1 = grid.area.top + self.anchor_content_y - scroll_y_dip;
        let y2 = self.current_y;
        let left = self.anchor_x.min(self.current_x).clamp(grid.area.left, grid.area.right);
        let right = self.anchor_x.max(self.current_x).clamp(grid.area.left, grid.area.right);
        let top = y1.min(y2).clamp(grid.area.top, grid.area.bottom);
        let bottom = y1.max(y2).clamp(grid.area.top, grid.area.bottom);
        Some(DipRect::new(left, top, (right - left).max(1.0), (bottom - top).max(1.0)))
    }

    /// Auto-scroll step in DIPs per tick when pointer is near/outside the top or bottom edge.
    pub fn edge_scroll_delta(&self, grid: &OverviewGrid) -> f32 {
        if !self.active {
            return 0.0;
        }
        if self.current_y < grid.area.top + Self::EDGE_ZONE {
            let depth = (grid.area.top + Self::EDGE_ZONE - self.current_y).clamp(4.0, 80.0);
            -depth * 0.45
        } else if self.current_y > grid.area.bottom - Self::EDGE_ZONE {
            let depth = (self.current_y - (grid.area.bottom - Self::EDGE_ZONE)).clamp(4.0, 80.0);
            depth * 0.45
        } else {
            0.0
        }
    }
}

fn rects_intersect(a: DipRect, b: DipRect) -> bool {
    a.left < b.right && a.right > b.left && a.top < b.bottom && a.bottom > b.top
}

/// Selection, keyboard cursor and scroll position of the open overview.
#[derive(Debug, Default)]
pub struct OverviewState {
    pub scroll_y_dip: f32,
    pub hovered: Option<OverviewHit>,
    /// Pointer offset inside the scrollbar thumb while it is being dragged.
    pub scrollbar_grab: Option<f32>,
    /// Active rubber-band selection drag from empty grid space.
    pub marquee: Option<MarqueeSelection>,
    /// Always a subset of the images the filter shows, so nothing hidden is ever acted on.
    selected: HashSet<PathBuf>,
    cursor: Option<(usize, PathBuf)>,
    anchor: Option<PathBuf>,
    /// Filter and search under which "select all" was used while ratings were still loading:
    /// images that turn up later under the same filter belong to the selection too.
    select_all_for: Option<(GalleryFilter, String)>,
    /// The last layout, to keep the same images in view when the size of the cards changes.
    laid_out: Option<OverviewGrid>,
    /// Opened while the images were still being looked for.
    awaits_items: bool,
    /// Monotonic counter bumped whenever selection or cursor changes.
    change_gen: u64,
}

impl OverviewState {
    /// Opens with the cursor on the image being viewed and nothing selected.
    pub fn open_at(items: &[PathBuf], current: Option<usize>, grid: &OverviewGrid) -> Self {
        let mut state = Self::default();
        if let Some(i) = current.filter(|&i| i < items.len()) {
            state.set_cursor(items, i);
            let centered = grid.card_top(i) - PAD - (grid.area.height() - grid.row_stride()) * 0.5;
            state.scroll_y_dip = centered.clamp(0.0, grid.max_scroll());
        }
        state.laid_out = Some(grid.clone());
        state.awaits_items = items.is_empty();
        state
    }

    /// Goes to the viewed image if there was nothing to show yet when the overview opened.
    pub fn go_to_awaited(&mut self, items: &[PathBuf], current: Option<usize>, grid: &OverviewGrid) {
        if self.awaits_items && !items.is_empty() {
            self.awaits_items = false;
            if self.cursor.is_none() && self.scroll_y_dip <= 0.0 {
                let opened = Self::open_at(items, current, grid);
                (self.cursor, self.scroll_y_dip) = (opened.cursor, opened.scroll_y_dip);
                self.bump_gen();
            }
        }
    }

    pub fn change_gen(&self) -> u64 {
        self.change_gen
    }

    fn bump_gen(&mut self) {
        self.change_gen = self.change_gen.wrapping_add(1);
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
        self.bump_gen();
    }

    pub fn select(&mut self, paths: HashSet<PathBuf>) {
        self.selected = paths;
        self.select_all_for = None;
        self.bump_gen();
    }

    /// Files got other names.
    pub fn rename(&mut self, renamed: impl Fn(&PathBuf) -> PathBuf) {
        self.selected = self.selected.iter().map(&renamed).collect();
        self.anchor = self.anchor.as_ref().map(&renamed);
        self.cursor = self.cursor.as_ref().map(|(i, p)| (*i, renamed(p)));
        self.bump_gen();
    }

    pub fn clear_selection(&mut self) {
        self.selected.clear();
        self.select_all_for = None;
        self.bump_gen();
    }

    /// `ratings_pending`: the filter needs ratings that are still being read from disk.
    pub fn select_all(
        &mut self,
        items: &[PathBuf],
        filter: &GalleryFilter,
        search: &str,
        ratings_pending: bool,
    ) {
        self.selected = items.iter().cloned().collect();
        self.select_all_for = ratings_pending.then(|| (filter.clone(), search.to_string()));
        self.bump_gen();
    }

    pub fn select_only(&mut self, items: &[PathBuf], index: usize) {
        self.clear_selection();
        if let Some(p) = items.get(index) {
            self.selected.insert(p.clone());
            self.anchor = Some(p.clone());
            self.set_cursor(items, index);
        }
    }

    /// Makes this the current image without losing a selection of several.
    pub fn focus(&mut self, items: &[PathBuf], index: usize) {
        if self.selected.len() > 1 {
            self.set_cursor(items, index);
        } else {
            self.select_only(items, index);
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
        let page = |cur: usize, step: &dyn Fn(usize) -> usize| {
            (0..grid.rows_per_page()).fold(cur, |at, _| step(at).min(last))
        };
        let target = match self.cursor().map(|c| c.min(last)) {
            None => match step {
                CursorMove::Last => last,
                _ => 0,
            },
            Some(cur) => match step {
                CursorMove::Left => cur.saturating_sub(1),
                CursorMove::Right => (cur + 1).min(last),
                CursorMove::Up => grid.above(cur),
                CursorMove::Down => grid.below(cur).min(last),
                CursorMove::PageUp => page(cur, &|i| grid.above(i)),
                CursorMove::PageDown if grid.below(cur) == cur => last,
                CursorMove::PageDown => page(cur, &|i| grid.below(i)),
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
        filter: &GalleryFilter,
        search: &str,
        ratings_pending: bool,
    ) {
        let same_filter = self
            .select_all_for
            .as_ref()
            .is_some_and(|(f, s)| f == filter && s == search);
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
        self.bump_gen();
    }

    /// Call after the window or card size changed: keeps the first visible row in view.
    pub fn relayout(&mut self, grid: &OverviewGrid) {
        if let Some(old) = self.laid_out.replace(grid.clone())
            && (old.cols, old.row_stride()) != (grid.cols, grid.row_stride())
            && grid.count > 0
        {
            let first = old.visible_range(self.scroll_y_dip).start.min(grid.count - 1);
            let hidden = self.scroll_y_dip - (old.card_top(first) - PAD);
            let part = (hidden / old.row_stride()).clamp(0.0, 1.0);
            self.scroll_y_dip = grid.card_top(first) - PAD + part * grid.row_stride();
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

    /// Starts a rubber-band selection drag from empty space inside `grid.area`.
    pub fn begin_marquee(
        &mut self,
        grid: &OverviewGrid,
        x_dip: f32,
        y_dip: f32,
        ctrl: bool,
        shift: bool,
    ) -> bool {
        if !grid.area.contains(x_dip, y_dip) {
            return false;
        }
        let mode = if ctrl {
            MarqueeMode::Toggle
        } else if shift {
            MarqueeMode::Add
        } else {
            MarqueeMode::Replace
        };
        if mode == MarqueeMode::Replace {
            self.clear_selection();
        }
        self.marquee = Some(MarqueeSelection {
            anchor_x: x_dip,
            anchor_content_y: y_dip - grid.area.top + self.scroll_y_dip,
            current_x: x_dip,
            current_y: y_dip,
            mode,
            active: false,
            baseline: self.selected.clone(),
        });
        true
    }

    /// Updates an active rubber-band selection drag. Returns `(redraw, needs_auto_scroll)`.
    pub fn update_marquee(
        &mut self,
        items: &[PathBuf],
        grid: &OverviewGrid,
        x_dip: f32,
        y_dip: f32,
    ) -> (bool, bool) {
        let Some(m) = self.marquee.as_mut() else {
            return (false, false);
        };
        m.current_x = x_dip;
        m.current_y = y_dip;
        if !m.active {
            let anchor_y = grid.area.top + m.anchor_content_y - self.scroll_y_dip;
            if (x_dip - m.anchor_x).hypot(y_dip - anchor_y) < MarqueeSelection::THRESHOLD {
                return (false, false);
            }
            m.active = true;
        }
        let needs_scroll = m.edge_scroll_delta(grid).abs() > 0.0;
        self.apply_marquee_selection(items, grid);
        (true, needs_scroll)
    }

    /// Advances marquee auto-scroll while the pointer is held near the top or bottom edge.
    pub fn tick_marquee(&mut self, items: &[PathBuf], grid: &OverviewGrid) -> bool {
        let delta = self.marquee.as_ref().map_or(0.0, |m| m.edge_scroll_delta(grid));
        if delta == 0.0 {
            return false;
        }
        let before = self.scroll_y_dip;
        self.scroll_y_dip = (self.scroll_y_dip + delta).clamp(0.0, grid.max_scroll());
        if (self.scroll_y_dip - before).abs() <= f32::EPSILON {
            return false;
        }
        self.apply_marquee_selection(items, grid);
        true
    }

    fn apply_marquee_selection(&mut self, items: &[PathBuf], grid: &OverviewGrid) {
        let Some(m) = self.marquee.as_ref().filter(|m| m.active) else {
            return;
        };
        let cur_content_y = (m.current_y - grid.area.top + self.scroll_y_dip).max(0.0);
        let y_min = m.anchor_content_y.min(cur_content_y);
        let y_max = m.anchor_content_y.max(cur_content_y);
        let x_min = m.anchor_x.min(m.current_x);
        let x_max = m.anchor_x.max(m.current_x);
        let content_box = DipRect::new(x_min, y_min, (x_max - x_min).max(1.0), (y_max - y_min).max(1.0));
        let mut hit = HashSet::new();
        let mut last_hit = None;
        for i in grid.indices_in_content_y(y_min, y_max) {
            let card = grid.card(i, 0.0).card_rect;
            let card_content = DipRect::new(
                card.left,
                card.top - grid.area.top,
                card.width(),
                card.height(),
            );
            if rects_intersect(card_content, content_box)
                && let Some(path) = items.get(i)
            {
                hit.insert(path.clone());
                last_hit = Some(i);
            }
        }
        self.select_all_for = None;
        self.selected = match m.mode {
            MarqueeMode::Replace => hit,
            MarqueeMode::Add => {
                let mut next = m.baseline.clone();
                next.extend(hit);
                next
            }
            MarqueeMode::Toggle => {
                let mut next = m.baseline.clone();
                for path in hit {
                    if !next.remove(&path) {
                        next.insert(path);
                    }
                }
                next
            }
        };
        if let Some(idx) = last_hit {
            self.set_cursor(items, idx);
        } else {
            self.bump_gen();
        }
    }

    /// Finishes an active rubber-band drag, keeping the resulting selection.
    pub fn finish_marquee(&mut self) -> bool {
        self.marquee.take().is_some()
    }

    /// Cancels an active rubber-band drag (`Esc`), restoring the selection from before the drag.
    pub fn cancel_marquee(&mut self) -> bool {
        let Some(m) = self.marquee.take() else {
            return false;
        };
        if m.active {
            self.selected = m.baseline;
            self.select_all_for = None;
            self.bump_gen();
        }
        true
    }
}

/// An edit of the metadata of one image or a whole selection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RatingEdit {
    Stars(u8),
    Flag(u8),
    Color(ColorLabel),
    AddTags(Vec<String>),
    RemoveTag(String),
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
            Action::LabelRed => Self::Color(ColorLabel::Red),
            Action::LabelYellow => Self::Color(ColorLabel::Yellow),
            Action::LabelGreen => Self::Color(ColorLabel::Green),
            Action::LabelBlue => Self::Color(ColorLabel::Blue),
            Action::LabelPurple => Self::Color(ColorLabel::Purple),
            _ => return None,
        })
    }

    /// Like the single-image keys, repeating an edit takes it back, but only once every selected
    /// image has it: a mixed selection is first made uniform.
    pub fn resolve(self, current: &[ImageRatingMeta]) -> Self {
        let uniform = !current.is_empty() && current.iter().all(|m| self.apply(m) == *m);
        match self {
            Self::Stars(_) if uniform => Self::Stars(0),
            Self::Flag(_) if uniform => Self::Flag(PICK_NONE),
            Self::Color(_) if uniform => Self::Color(ColorLabel::None),
            other => other,
        }
    }

    pub fn apply(&self, meta: &ImageRatingMeta) -> ImageRatingMeta {
        let mut meta = meta.clone();
        match self {
            Self::Stars(n) => meta.rating = *n,
            Self::Flag(f) => meta.pick_label = *f,
            Self::Color(label) => meta.color = label.clone(),
            Self::AddTags(tags) => meta.tags = meta.tags.edited(tags, &[]),
            Self::RemoveTag(tag) => meta.tags = meta.tags.edited(&[], std::slice::from_ref(tag)),
        }
        meta
    }

    pub fn describe(&self, count: usize) -> String {
        let images = plural(count);
        match self {
            Self::Stars(0) => format!("Cleared the rating of {images}"),
            Self::Stars(n) => format!("Rated {images} {}", "★".repeat(usize::from(*n))),
            Self::Flag(PICK_ACCEPTED) => format!("Accepted {images}"),
            Self::Flag(PICK_REJECTED) => format!("Rejected {images}"),
            Self::Flag(_) => format!("Unflagged {images}"),
            Self::Color(ColorLabel::None) => format!("Cleared the label of {images}"),
            Self::Color(label) => format!("Labelled {images} {}", label.name()),
            Self::AddTags(tags) => format!("Tagged {images}: {}", tags.join(", ")),
            Self::RemoveTag(tag) => format!("Removed tag {tag} from {images}"),
        }
    }
}

pub(crate) fn plural(count: usize) -> String {
    format!("{count} image{}", if count == 1 { "" } else { "s" })
}

/// Where files were and where they are now.
pub type Moves = Vec<(PathBuf, PathBuf)>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileOpKind {
    Move(PathBuf),
    Copy(PathBuf),
    Recycle,
    /// `paths` get other names in the same folder.
    Rename(Arc<RenameJob>),
    /// Copies in another format or size are saved.
    Export(Arc<ExportJob>),
    /// Photos of a memory card are copied into the library.
    Import(Arc<ImportJob>),
    /// Something with a whole folder; `paths` is empty.
    Folder(FolderTask),
}

/// A batch file operation on images the user selected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileOp {
    pub kind: FileOpKind,
    pub paths: Vec<PathBuf>,
    /// How many RAW+JPEG pairs `paths` contains that are shown as one image.
    pub pairs: usize,
}

impl FileOp {
    /// The work itself, unless it is left to the system.
    pub fn job(&self) -> Option<Box<dyn Fn() -> Result<(), String> + Sync + '_>> {
        match &self.kind {
            FileOpKind::Rename(job) => Some(Box::new(|| job.run())),
            FileOpKind::Export(job) => Some(Box::new(|| job.run())),
            FileOpKind::Import(job) => Some(Box::new(|| job.run())),
            FileOpKind::Folder(task) if !task.is_for_system() => Some(Box::new(|| task.run())),
            FileOpKind::Move(_) | FileOpKind::Copy(_) | FileOpKind::Recycle | FileOpKind::Folder(_) => None,
        }
    }

    pub fn image_count(&self) -> usize {
        self.paths.len() - self.pairs
    }

    /// "3 images", or "3 images (6 files)" if some are pairs.
    pub fn describe_files(&self) -> String {
        let images = plural(self.image_count());
        if self.pairs == 0 { images } else { format!("{images} ({} files)", self.paths.len()) }
    }

    /// Title of the dialog that asks for the destination.
    pub fn picker_title(&self) -> String {
        let verb = match self.kind {
            FileOpKind::Copy(_) => "Copy",
            FileOpKind::Export(_) => "Export",
            _ => "Move",
        };
        format!("{verb} {} to…", self.describe_files())
    }

    /// Result message. `done` counts images, not sidecars.
    pub fn describe(&self, done: usize) -> String {
        let total = self.paths.len();
        let what = if let ([one], 1) = (&self.paths[..], done) {
            one.file_name().unwrap_or_default().to_string_lossy().into_owned()
        } else if done == total {
            self.describe_files()
        } else if self.pairs > 0 {
            format!("{done} of {total} files")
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
            FileOpKind::Rename(_) => format!("Renamed {what}"),
            FileOpKind::Export(_) => format!("Exported {what}"),
            FileOpKind::Import(_) => format!("Imported {what}"),
            // `finish_folder_task` has a message of its own.
            FileOpKind::Folder(_) => String::new(),
            #[cfg(windows)]
            FileOpKind::Recycle => format!("Moved {what} to Recycle Bin"),
            #[cfg(not(windows))]
            FileOpKind::Recycle => format!("Moved {what} to Trash"),
        }
    }

    /// Images that are gone from their folder after the operation ran.
    pub fn removed_paths(&self) -> HashSet<PathBuf> {
        // Behind an unplugged drive nothing exists, but nothing has been moved either.
        let mut folders: HashMap<&Path, bool> = HashMap::new();
        self.paths
            .iter()
            .filter(|p| matches!(p.try_exists(), Ok(false)))
            .filter(|p| {
                let folder = p.parent().unwrap_or(Path::new(""));
                *folders.entry(folder).or_insert_with(|| folder.is_dir())
            })
            .cloned()
            .collect()
    }

    /// The `.xmp` sidecars that belong to these images. Lists each folder once, so it stays fast
    /// for thousands of files.
    ///
    /// `NAME.xmp` may be shared by a RAW + JPEG pair. It is only recycled along with the last of
    /// them. When moving, it follows the RAW, whose develop settings it usually holds, and rather
    /// a photo than its video.
    pub fn sidecars(&self) -> Vec<PathBuf> {
        if self.job().is_some() {
            return Vec::new(); // It takes care of them itself.
        }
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
            // What stays behind, by stem, and who of them has the best claim to `NAME.xmp`.
            let mut staying: HashMap<String, u8> = HashMap::new();
            let claim = |p: &Path| if is_raw_extension(p) { 3 } else if is_video(p) { 1 } else { 2 };
            for entry in entries.flatten() {
                let name = PathBuf::from(entry.file_name());
                let folded = fold_name(name.as_os_str());
                if name.extension().is_some_and(|e| e.eq_ignore_ascii_case("xmp")) {
                    sidecars.insert(folded, folder.join(&name));
                } else if is_media(&name)
                    && !batch.contains(&folded)
                    && let Some(stem) = name.file_stem()
                {
                    let best = staying.entry(fold_name(stem)).or_default();
                    *best = claim(&name).max(*best);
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
                    (FileOpKind::Move(_) | FileOpKind::Rename(_), Some(best)) => claim(p) > best,
                    (
                        FileOpKind::Recycle
                        | FileOpKind::Export(_)
                        | FileOpKind::Import(_)
                        | FileOpKind::Folder(_),
                        Some(_),
                    ) => false,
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
pub(crate) fn base_len(name: &Path) -> usize {
    let is_xmp = name.extension().is_some_and(|e| e.eq_ignore_ascii_case("xmp"));
    let stem = Path::new(name.file_stem().unwrap_or_default());
    if is_xmp && is_media(stem) {
        stem.file_stem().unwrap_or_default().len()
    } else {
        stem.as_os_str().len()
    }
}

/// File names compare like this on the current system.
pub(crate) fn fold_name(name: &std::ffi::OsStr) -> String {
    let name = name.to_string_lossy();
    if cfg!(windows) { name.to_lowercase() } else { name.into_owned() }
}

/// The same for all files of one picture: RAW, JPEG, sidecars.
pub(crate) fn picture_key(file: &Path) -> (&Path, String) {
    let mut base = fold_name(file.file_name().unwrap_or_default());
    base.truncate(base_len(Path::new(&base)));
    (file.parent().unwrap_or(Path::new("")), base)
}

/// Puts the files of one picture (RAW, JPEG, sidecars) together.
fn transfer_groups(files: &[PathBuf]) -> Vec<Vec<&PathBuf>> {
    let mut groups: std::collections::BTreeMap<(&Path, String), Vec<&PathBuf>> = Default::default();
    for f in files.iter().filter(|f| f.file_name().is_some()) {
        groups.entry(picture_key(f)).or_default().push(f);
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
/// number appended. Returns one message per file that failed, and adds the others to `moved`.
#[cfg(any(not(windows), test))]
pub fn transfer_files(files: &[PathBuf], dest: &Path, copy: bool, moved: &mut Moves) -> Vec<String> {
    let mut errors = Vec::new();
    'groups: for members in &transfer_groups(files) {
        let mut claimed: Vec<PathBuf> = Vec::new();
        for n in 0u32.. {
            claimed = members.iter().map(|file| dest.join(numbered_name(file, n))).collect();
            match claim_names(&claimed) {
                Ok(()) => break,
                Err((_, e)) if e.kind() == std::io::ErrorKind::AlreadyExists && n < 10_000 => {}
                Err((i, e)) => {
                    let name = members[i].file_name().unwrap_or_default();
                    errors.push(format!("{}: {e}", name.to_string_lossy()));
                    continue 'groups;
                }
            }
        }
        let pairs = || members.iter().map(|f| f.as_path()).zip(claimed.iter().map(PathBuf::as_path));
        errors.extend(transfer_picture(&pairs().collect::<Vec<_>>(), copy).err());
        if !copy {
            let is_moved = |(from, to): &(&Path, &Path)| !from.exists() && to.exists();
            moved.extend(pairs().filter(is_moved).map(|(from, to)| (from.to_path_buf(), to.to_path_buf())));
        }
    }
    errors
}

/// Claims all names by creating them empty, or none: that fails if one already exists, so nothing
/// can be overwritten even if another program writes there at the same time. The error says which.
pub(crate) fn claim_names(names: &[PathBuf]) -> Result<(), (usize, std::io::Error)> {
    for (i, name) in names.iter().enumerate() {
        if let Err(e) = std::fs::OpenOptions::new().write(true).create_new(true).open(name) {
            for claimed in &names[..i] {
                let _ = std::fs::remove_file(claimed);
            }
            return Err((i, e));
        }
    }
    Ok(())
}

/// Moves or copies all files of a picture onto their (empty) targets, or none of them.
pub(crate) fn transfer_picture(files: &[(&Path, &Path)], copy: bool) -> Result<(), String> {
    use std::fs;
    let failed = |file: &Path, e: std::io::Error| {
        format!("{}: {e}", file.file_name().unwrap_or_default().to_string_lossy())
    };
    // Those with an original that has to be deleted at the end.
    let mut copied = Vec::new();
    for (i, &(src, target)) in files.iter().enumerate() {
        if !copy && fs::rename(src, target).is_ok() {
            continue;
        }
        if let Err(e) = copy_onto(src, target, !copy) {
            for &(src, target) in &files[..i] {
                let is_moved = !copy && !copied.contains(&(src, target));
                if is_moved {
                    let _ = crate::core::rename::rename_no_replace(target, src);
                } else {
                    let _ = fs::remove_file(target);
                }
            }
            for (_, target) in &files[i..] {
                let _ = fs::remove_file(target);
            }
            return Err(failed(src, e));
        }
        copied.push((src, target));
    }
    if copy {
        return Ok(());
    }
    // Another drive: the originals go once everything has arrived.
    copied.iter().try_for_each(|(src, _)| {
        fs::remove_file(src).map_err(|e| failed(src, e) + ". It was copied, but the original is still there")
    })
}

pub(crate) fn copy_onto(src: &Path, target: &Path, verify: bool) -> std::io::Result<()> {
    use std::fs::{self, FileTimes, OpenOptions};
    let meta = fs::metadata(src)?;
    // Opened first, because a read-only original makes the copy read-only as well.
    let out = OpenOptions::new().write(true).open(target)?;
    fs::copy(src, target)?;
    // The other drive may not support them; that must not stop the transfer.
    #[cfg(target_os = "linux")]
    let _ = crate::core::xattr::copy_user_xattrs(src, target);
    if let Ok(modified) = meta.modified() {
        let _ = out.set_times(FileTimes::new().set_modified(modified));
    }
    if verify {
        out.sync_all()?;
        drop(out);
        if !crate::core::import::is_identical_on_disk(src, target)? {
            return Err(std::io::Error::other("the copy differs from the original"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn names(n: usize) -> Vec<PathBuf> {
        (0..n).map(|i| PathBuf::from(format!("img{i:04}.jpg"))).collect()
    }

    fn grid(count: usize) -> OverviewGrid {
        OverviewGrid::new(0.0, 1280.0, 800.0, 40.0, 1, count, false)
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
                let g = OverviewGrid::new(0.0, w, h, 40.0, step, 10_000, false);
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
    fn date_headings_only_move_the_cards_down() {
        let g = grid(5_000);
        let cols = g.cols;
        let starts = [0, 1, cols + 3, 2 * cols + 3, 4_000];
        let sections = starts.map(|start| Section { start, date: 20260500 + start as u32 % 28 });
        let g = g.with_sections(&sections);
        let mut last_bottom = 0.0;
        for i in 0..5_000 {
            let card = g.card(i, 0.0).card_rect;
            if starts.contains(&i) {
                assert!(card.top >= last_bottom + HEADING_H && card.left < g.card_w, "{i}");
            }
            last_bottom = card.bottom;
        }
        for scroll in [0.0, 20.0, 300.0, 777.0, 60_000.0, g.max_scroll()] {
            let seen = g.visible_range(scroll);
            let on_screen = |i: usize| {
                let card = g.card(i, scroll).card_rect;
                card.bottom > g.area.top && card.top < g.area.bottom
            };
            for i in (0..5_000).filter(|&i| on_screen(i)) {
                assert!(seen.contains(&i), "{i} at {scroll}");
            }
            assert!(seen.len() <= (g.rows_per_page() + 3) * cols);
        }
        assert_eq!(g.headings(0.0).iter().map(|h| h.1.start).collect::<Vec<_>>(), starts[..3]);
        assert!(g.headings(3_000.0).is_empty());

        // Up and down keep to the column as far as there are cards.
        let moves = [(0, 1), (1, 1 + cols), (1 + cols, cols + 3), (cols + 4, 2 * cols + 4)];
        for (from, to) in moves {
            assert_eq!(g.below(from), to, "{from}");
        }
        assert_eq!((g.above(2 * cols + 4), g.above(1), g.above(0)), (cols + 4, 0, 0));
        assert_eq!(g.below(4_999), 4_999);
        // Going to the first row of a date shows its heading as well.
        let scroll = g.scroll_to_reveal(4_001, g.max_scroll());
        assert_eq!(g.headings(scroll)[0].1.start, 4_000);
        let last = g.card(4_999, g.max_scroll()).card_rect;
        assert!(last.bottom <= g.area.bottom);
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
        s.select_all(&items, &filter, "", false);
        assert_eq!(s.selected_count(), 20);
        s.sync_items(&items[5..8], &filter, "x", false);
        assert_eq!(s.selected_paths(&items), items[5..8]);
        // Showing everything again must not bring them back.
        s.sync_items(&items, &filter, "", false);
        assert_eq!(s.selected_count(), 3);
    }

    #[test]
    fn select_all_covers_images_whose_rating_arrives_later() {
        let items = names(20);
        let rejected = GalleryFilter { rejected: true, ..Default::default() };
        let mut s = OverviewState::default();
        s.select_all(&items[..4], &rejected, "", true);
        s.sync_items(&items[..9], &rejected, "", true);
        assert_eq!(s.selected_count(), 9);
        s.sync_items(&items[..12], &rejected, "", false);
        assert_eq!(s.selected_count(), 12);
        // Loading is over: files that appear now were never part of "all".
        s.sync_items(&items, &rejected, "", false);
        assert_eq!(s.selected_count(), 12);

        // Nor may changing the filter while loading select more.
        s.select_all(&items[..4], &rejected, "", true);
        s.sync_items(&items, &GalleryFilter::default(), "", false);
        assert_eq!(s.selected_count(), 4);
    }

    #[test]
    fn cursor_follows_its_image_and_scroll_survives_a_resize() {
        let items = names(500);
        let g = grid(500);
        let mut s = OverviewState::open_at(&items, Some(250), &g);
        s.sync_items(&items[100..], &GalleryFilter::default(), "", false);
        assert_eq!(s.cursor(), Some(150));
        s.sync_items(&items[..50], &GalleryFilter::default(), "", false);
        assert_eq!(s.cursor(), Some(49));

        let mut s = OverviewState::open_at(&items, Some(250), &g);
        let first = g.visible_range(s.scroll_y_dip).start;
        let narrow = OverviewGrid::new(0.0, 700.0, 800.0, 40.0, 1, 500, false);
        s.relayout(&narrow);
        assert!(narrow.visible_range(s.scroll_y_dip).contains(&first));
    }

    #[test]
    fn opening_before_the_folder_is_read_still_ends_at_the_viewed_image() {
        let (items, g) = (names(500), grid(500));
        let mut s = OverviewState::open_at(&[], None, &grid(0));
        s.go_to_awaited(&[], None, &g);
        assert_eq!(s.cursor(), None);
        s.go_to_awaited(&items, Some(250), &g);
        assert_eq!(s.cursor(), Some(250));
        assert!(g.visible_range(s.scroll_y_dip).contains(&250));
        s.go_to_awaited(&items, Some(3), &g);
        assert_eq!(s.cursor(), Some(250), "only once");

        let mut s = OverviewState::open_at(&[], None, &grid(0));
        s.set_cursor(&items, 7);
        s.go_to_awaited(&items, Some(250), &g);
        assert_eq!(s.cursor(), Some(7), "someone already moved");
    }

    #[test]
    fn marquee_selection_handles_replace_add_toggle_scroll_and_cancel() {
        let items: Vec<PathBuf> = (0..12).map(|i| PathBuf::from(format!("{i}.jpg"))).collect();
        let grid = OverviewGrid::new(0.0, 800.0, 600.0, 0.0, 2, items.len(), false);
        let mut s = OverviewState::default();
        let c0 = grid.card(0, 0.0).card_rect;
        let c1 = grid.card(1, 0.0).card_rect;

        // Replace mode: drag from empty gap above card 0 across cards 0 and 1.
        assert!(s.begin_marquee(&grid, 2.0, 2.0, false, false));
        let (redraw, _) = s.update_marquee(&items, &grid, c1.left + 10.0, c1.top + 10.0);
        assert!(redraw);
        assert!(s.is_selected(&items[0]) && s.is_selected(&items[1]));
        assert_eq!(s.selected_count(), 2);
        assert!(s.marquee.as_ref().unwrap().screen_rect(&grid, 0.0).is_some());
        assert!(s.finish_marquee());

        // Shift+drag (Add): keeps existing selection and adds card 2.
        let c2 = grid.card(2, 0.0).card_rect;
        assert!(s.begin_marquee(&grid, c2.left - 4.0, c2.top - 4.0, false, true));
        s.update_marquee(&items, &grid, c2.left + 10.0, c2.top + 10.0);
        assert!(s.is_selected(&items[0]) && s.is_selected(&items[1]) && s.is_selected(&items[2]));
        assert_eq!(s.selected_count(), 3);
        assert!(s.finish_marquee());

        // Ctrl+drag (Toggle): flips card 0 off and card 3 on.
        let c3 = grid.card(3, 0.0).card_rect;
        assert!(s.begin_marquee(&grid, c0.left - 2.0, c0.top - 2.0, true, false));
        s.update_marquee(&items, &grid, c3.left + 10.0, c3.top + 10.0);
        assert!(!s.is_selected(&items[0]));
        assert!(s.is_selected(&items[3]));
        // Esc cancels and restores prior 3-item selection.
        assert!(s.cancel_marquee());
        assert!(s.is_selected(&items[0]) && !s.is_selected(&items[3]));
        assert_eq!(s.selected_count(), 3);
    }

    #[test]
    fn batch_rating_toggles_only_when_uniform() {
        let m = |rating, pick_label| ImageRatingMeta { rating, pick_label, ..Default::default() };
        let reject = RatingEdit::from_action(Action::ToggleReject).unwrap();
        assert_eq!(reject.clone().resolve(&[m(0, PICK_REJECTED), m(2, PICK_NONE)]), reject);
        let off = reject.clone().resolve(&[m(0, PICK_REJECTED), m(2, PICK_REJECTED)]);
        assert_eq!(off.apply(&m(2, PICK_REJECTED)), m(2, PICK_NONE));
        let three = RatingEdit::Stars(3);
        assert_eq!(three.clone().resolve(&[m(3, 0), m(1, 0)]), three);
        assert_eq!(three.clone().resolve(&[m(3, 0)]), RatingEdit::Stars(0));
        assert_eq!(RatingEdit::from_action(Action::ZoomFit), None);
    }

    #[test]
    fn images_on_an_unplugged_drive_do_not_count_as_moved() {
        let dir = temp_dir("unplugged");
        fs::write(dir.join("stays.jpg"), b"x").unwrap();
        let paths = vec![dir.join("stays.jpg"), dir.join("gone.jpg"), dir.join("drive").join("a.jpg")];
        let op = FileOp { kind: FileOpKind::Recycle, paths, pairs: 0 };
        assert_eq!(op.removed_paths(), HashSet::from([dir.join("gone.jpg")]));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn sidecars_follow_their_images() {
        let dir = temp_dir("sidecars");
        for f in ["a.jpg", "a.xmp", "p.cr3", "p.jpg", "p.xmp", "q.cr3", "q.cr3.xmp", "z.xmp"] {
            fs::write(dir.join(f), b"x").unwrap();
        }
        let run = |kind: &FileOpKind, files: &[&str]| -> Vec<String> {
            FileOp { kind: kind.clone(), paths: files.iter().map(|f| dir.join(f)).collect(), pairs: 0 }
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

        fs::write(dir.join("a.mov"), b"x").unwrap();
        assert_eq!(run(&mv, &["a.jpg"]), ["a.xmp"], "rather the photo's than the video's");
        assert!(run(&mv, &["a.mov"]).is_empty());
        assert!(run(&FileOpKind::Recycle, &["a.jpg"]).is_empty(), "the video may need it");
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

        let mut moved = Moves::new();
        assert!(transfer_files(&files, &dst, true, &mut moved).is_empty());
        assert_eq!(list(&src).len(), 5, "copying leaves the originals");
        assert_eq!(fs::read(dst.join("é.jpg")).unwrap(), b"old");
        assert_eq!(
            list(&dst),
            ["new.png", "é (1).cr3", "é (1).cr3.xmp", "é (1).jpg", "é (1).xmp", "é.jpg"]
        );

        assert!(moved.is_empty());
        assert!(transfer_files(&files, &dst, false, &mut moved).is_empty());
        assert_eq!(moved.len(), files.len());
        assert!(moved.contains(&(src.join("é.jpg"), dst.join("é (2).jpg"))));
        assert!(list(&src).is_empty());
        assert_eq!(list(&dst).len(), 11);
        assert_eq!(fs::read(dst.join("é (2).jpg")).unwrap(), "new é.jpg".as_bytes());
        assert_eq!(fs::read(dst.join("é (1).jpg")).unwrap(), "new é.jpg".as_bytes());

        // A failed file is reported and leaves nothing behind.
        let gone = src.join("missing.jpg");
        assert_eq!(transfer_files(&[gone], &dst, false, &mut moved).len(), 1);
        assert_eq!(moved.len(), files.len());
        assert!(!dst.join("missing.jpg").exists());

        // Neither is a picture torn apart if only one of its files fails.
        let pair = [src.join("p.cr3"), src.join("p.jpg")];
        fs::write(&pair[0], b"raw").unwrap();
        for copy in [false, true] {
            assert_eq!(transfer_files(&pair, &dst, copy, &mut moved).len(), 1);
            assert_eq!(moved.len(), files.len());
            assert_eq!((list(&src), list(&dst).len()), (vec!["p.cr3".to_string()], 11));
        }

        // To another drive.
        fs::write(&pair[1], b"jpeg").unwrap();
        let to = dst.join("copy.jpg");
        fs::write(&to, b"").unwrap();
        copy_onto(&pair[1], &to, true).unwrap();
        assert_eq!(fs::read(&to).unwrap(), b"jpeg");
        fs::remove_dir_all(&root).unwrap();
    }
}

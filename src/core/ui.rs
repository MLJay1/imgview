use crate::core::canvas::ViewTransform;
use crate::core::config::{Action, AppConfig, SortKey, SortOrder, TitlebarField, ToolbarItem};
use crate::core::decode::ImageMeta;
use crate::core::folder::FilterOption;
use crate::core::metadata::ImageRatingMeta;
use crate::core::tags::tag_leaf;
use crate::core::pairs::display_name;
use crate::core::overview::OverviewButton;
use std::path::Path;
use std::time::{Duration, Instant};

pub const TOOLBAR_HEIGHT_DIP: f32 = 40.0;
pub const GALLERY_HEIGHT_DIP: f32 = 96.0;
pub const SEARCH_BAR_HEIGHT_DIP: f32 = 34.0;
pub const GALLERY_ITEM_W_DIP: f32 = 76.0;
pub const GALLERY_ITEM_H_DIP: f32 = 82.0;
pub const GALLERY_GAP_DIP: f32 = 8.0;
pub const GALLERY_PAD_X_DIP: f32 = 12.0;

pub enum GalleryDragState {
    Scrollbar {
        grab_offset_dip: f32,
    },
    Strip {
        start_x_dip: f32,
        start_scroll_x: f32,
        clicked_idx: Option<usize>,
        moved: bool,
    },
}

pub fn fit_rect_inside(bounds: DipRect, w: u32, h: u32) -> DipRect {
    if w == 0 || h == 0 {
        return bounds;
    }
    let scale = (bounds.width() / w as f32).min(bounds.height() / h as f32);
    let dw = w as f32 * scale;
    let dh = h as f32 * scale;
    DipRect::new(
        bounds.left + (bounds.width() - dw) * 0.5,
        bounds.top + (bounds.height() - dh) * 0.5,
        dw,
        dh,
    )
}

/// Computes the center-cropped texture source rectangle `(left, top, right, bottom)` in
/// texture pixels so drawing into `bounds` fills the box without distortion or letterbox bars.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn fill_src_rect_for_bounds(bounds: DipRect, w: u32, h: u32) -> (f32, f32, f32, f32) {
    let tw = w as f32;
    let th = h as f32;
    let bw = bounds.width();
    let bh = bounds.height();
    if w == 0 || h == 0 || bw <= 0.0 || bh <= 0.0 {
        return (0.0, 0.0, tw, th);
    }
    let tex_aspect = tw / th;
    let box_aspect = bw / bh;
    if tex_aspect > box_aspect {
        let crop_w = (th * box_aspect).min(tw);
        let sx = (tw - crop_w) * 0.5;
        (sx, 0.0, sx + crop_w, th)
    } else {
        let crop_h = (tw / box_aspect).min(th);
        let sy = (th - crop_h) * 0.5;
        (0.0, sy, tw, sy + crop_h)
    }
}

/// Computes an aspect-preserving destination rect centered over `bounds` that completely
/// covers `bounds` (used with scissor/fragment clipping to render center-cropped fill thumbnails).
#[cfg_attr(windows, allow(dead_code))]
pub fn fill_rect_cover(bounds: DipRect, w: u32, h: u32) -> DipRect {
    if w == 0 || h == 0 {
        return bounds;
    }
    let scale = (bounds.width() / w as f32).max(bounds.height() / h as f32);
    let dw = w as f32 * scale;
    let dh = h as f32 * scale;
    DipRect::new(
        bounds.left + (bounds.width() - dw) * 0.5,
        bounds.top + (bounds.height() - dh) * 0.5,
        dw,
        dh,
    )
}

pub fn truncate_middle(s: &str, max_chars: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= max_chars || max_chars < 5 {
        return s.to_string();
    }
    let keep_left = (max_chars - 1) / 2;
    let keep_right = max_chars - 1 - keep_left;
    let left: String = chars[..keep_left].iter().collect();
    let right: String = chars[chars.len() - keep_right..].iter().collect();
    format!("{left}…{right}")
}

pub fn format_titlebar(
    config: &AppConfig,
    path: Option<&Path>,
    partner: Option<&Path>,
    folder_pos: Option<(usize, usize)>,
    meta: Option<&ImageMeta>,
    rating_meta: &ImageRatingMeta,
    transform: ViewTransform,
    zoom: f64,
) -> String {
    let mut parts = Vec::new();
    for field in &config.titlebar_fields {
        let val: Option<String> = match field {
            TitlebarField::Filename => path.map(|p| display_name(p, partner)),
            TitlebarField::Index => folder_pos.map(|(i, n)| format!("{i}/{n} file(s)")),
            TitlebarField::Zoom => meta.map(|m| {
                let scale = if m.natural_width > 0
                    && m.texture_width > 0
                    && m.texture_width != m.natural_width
                {
                    f64::from(m.texture_width) / f64::from(m.natural_width)
                } else {
                    1.0
                };
                format!("{:.2}%", zoom * scale * 100.0)
            }),
            TitlebarField::Dimensions => meta.map(|m| {
                let (w, h) = transform.effective_dimensions(m.natural_width, m.natural_height);
                format!("{}×{}", format_thousands(w), format_thousands(h))
            }),
            TitlebarField::FileSize => meta.map(|m| format_file_size(m.file_size_bytes)),
            TitlebarField::ColorSpace => meta.map(|m| m.color_space.clone()),
            TitlebarField::Date => meta.and_then(|m| m.date_label.clone()),
            TitlebarField::Rating => rating_meta.format_stars(),
            TitlebarField::Flag => rating_meta.format_flag().map(str::to_string),
            TitlebarField::AppName => Some("imgview".to_string()),
        };
        if let Some(v) = val
            && !v.is_empty()
        {
            parts.push(v);
        }
    }
    if parts.is_empty() {
        "imgview".to_string()
    } else {
        parts.join(&config.titlebar_separator)
    }
}

pub fn format_thousands(n: u32) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (idx, ch) in s.chars().rev().enumerate() {
        if idx > 0 && idx % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out.chars().rev().collect()
}

pub fn format_file_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.2} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DipRect {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

impl DipRect {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self {
            left: x,
            top: y,
            right: x + w,
            bottom: y + h,
        }
    }

    pub fn contains(self, x: f32, y: f32) -> bool {
        x >= self.left && x <= self.right && y >= self.top && y <= self.bottom
    }

    #[cfg_attr(windows, allow(dead_code))]
    pub fn intersection(self, other: Self) -> Self {
        Self {
            left: self.left.max(other.left),
            top: self.top.max(other.top),
            right: self.right.min(other.right),
            bottom: self.bottom.min(other.bottom),
        }
    }

    pub fn width(self) -> f32 {
        (self.right - self.left).max(0.0)
    }

    pub fn height(self) -> f32 {
        (self.bottom - self.top).max(0.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolbarIcon {
    Prev,
    Next,
    RotateCcw,
    RotateCw,
    FlipH,
    FlipV,
    Fit,
    Zoom100,
    Checkerboard,
    RawDemosaic,
    Gallery,
    Browse,
    Filter,
    Sort,
    Overview,
    Library,
    Reveal,
    OpenFile,
    Menu,
}

impl ToolbarIcon {
    pub fn as_item(self) -> Option<ToolbarItem> {
        match self {
            Self::Prev => Some(ToolbarItem::Prev),
            Self::Next => Some(ToolbarItem::Next),
            Self::RotateCcw => Some(ToolbarItem::RotateCcw),
            Self::RotateCw => Some(ToolbarItem::RotateCw),
            Self::FlipH => Some(ToolbarItem::FlipH),
            Self::FlipV => Some(ToolbarItem::FlipV),
            Self::Fit => Some(ToolbarItem::Fit),
            Self::Zoom100 => Some(ToolbarItem::Zoom100),
            Self::Checkerboard => Some(ToolbarItem::Checkerboard),
            Self::RawDemosaic => Some(ToolbarItem::RawDemosaic),
            Self::Gallery => Some(ToolbarItem::Gallery),
            Self::Browse => Some(ToolbarItem::Browse),
            Self::Filter => Some(ToolbarItem::Filter),
            Self::Sort => Some(ToolbarItem::Sort),
            Self::Overview => Some(ToolbarItem::Overview),
            Self::Library => Some(ToolbarItem::Library),
            Self::Reveal => Some(ToolbarItem::Reveal),
            Self::OpenFile => Some(ToolbarItem::OpenFile),
            Self::Menu => None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ToolbarButton {
    pub icon: ToolbarIcon,
    pub rect: DipRect,
    pub active: bool,
    pub enabled: bool,
}

#[derive(Debug, Clone)]
pub struct ToolbarLayout {
    pub buttons: Vec<ToolbarButton>,
    pub separators_x: Vec<f32>,
}

/// One toolbar button: icon, active, enabled.
type ToolbarSpec = (ToolbarIcon, bool, bool);

/// Computes the centered dark Fluent toolbar layout.
#[allow(clippy::too_many_arguments)]
pub fn compute_toolbar_layout(
    client_w_dip: f32,
    can_prev: bool,
    can_next: bool,
    fit_active: bool,
    zoom_100_active: bool,
    checker_active: bool,
    is_raw: bool,
    raw_demosaic_active: bool,
    gallery_active: bool,
    filter_active: bool,
    sort_active: bool,
    hidden: &[ToolbarItem],
) -> ToolbarLayout {
    layout_toolbar_groups(
        client_w_dip,
        &[
            &[
                (ToolbarIcon::Prev, false, can_prev),
                (ToolbarIcon::Next, false, can_next),
            ],
            &[
                (ToolbarIcon::RotateCcw, false, true),
                (ToolbarIcon::RotateCw, false, true),
                (ToolbarIcon::FlipH, false, true),
                (ToolbarIcon::FlipV, false, true),
            ],
            &[
                (ToolbarIcon::Fit, fit_active, true),
                (ToolbarIcon::Zoom100, zoom_100_active, true),
                (ToolbarIcon::Checkerboard, checker_active, true),
            ],
            &[
                (ToolbarIcon::RawDemosaic, raw_demosaic_active, is_raw),
                (ToolbarIcon::Gallery, gallery_active, true),
                (ToolbarIcon::Browse, false, true),
                (ToolbarIcon::Filter, filter_active, true),
                (ToolbarIcon::Sort, sort_active, true),
                (ToolbarIcon::Overview, false, true),
                (ToolbarIcon::Library, false, true),
                (ToolbarIcon::Reveal, false, true),
            ],
        ],
        hidden,
    )
}

/// Toolbar while a grid is open: only what applies to it.
pub fn compute_overview_toolbar_layout(
    client_w_dip: f32,
    library_open: bool,
    filter_active: bool,
    sort_active: bool,
    hidden: &[ToolbarItem],
) -> ToolbarLayout {
    layout_toolbar_groups(
        client_w_dip,
        &[
            &[
                (ToolbarIcon::Overview, !library_open, true),
                (ToolbarIcon::Library, library_open, true),
            ],
            &[
                (ToolbarIcon::Browse, false, true),
                (ToolbarIcon::Filter, filter_active, true),
                (ToolbarIcon::Sort, sort_active, true),
            ],
        ],
        hidden,
    )
}

fn layout_toolbar_groups(
    client_w_dip: f32,
    all_groups: &[&[ToolbarSpec]],
    hidden: &[ToolbarItem],
) -> ToolbarLayout {
    const BTN_W: f32 = 32.0;
    const BTN_H: f32 = 28.0;
    const GAP: f32 = 4.0;
    const SEP_GAP: f32 = 12.0;
    let y = (TOOLBAR_HEIGHT_DIP - BTN_H) * 0.5;

    let mut groups: Vec<Vec<ToolbarSpec>> = all_groups
        .iter()
        .map(|g| {
            g.iter()
                .copied()
                .filter(|(icon, _, _)| icon.as_item().is_none_or(|it| !hidden.contains(&it)))
                .collect::<Vec<_>>()
        })
        .filter(|g| !g.is_empty())
        .collect();

    let width_of = |groups: &[Vec<ToolbarSpec>]| {
        if groups.is_empty() {
            return 0.0;
        }
        let buttons: usize = groups.iter().map(Vec::len).sum();
        (buttons as f32) * BTN_W
            + ((buttons.saturating_sub(groups.len())) as f32) * GAP
            + ((groups.len().saturating_sub(1)) as f32) * SEP_GAP
    };
    let show_open = !hidden.contains(&ToolbarItem::OpenFile);
    let right_reserved = if show_open {
        BTN_W * 2.0 + GAP + 20.0
    } else {
        BTN_W + 20.0
    };
    // In narrow windows, drop rotate/flip and then zoom (both also in the menu and on keys)
    // rather than let the buttons cover Open and Menu on the right.
    while groups.len() > 2 && width_of(&groups) + 10.0 > client_w_dip - right_reserved {
        groups.remove(1);
    }
    // Still too narrow: next what is in the menu and on keys as well.
    let dropped =
        [ToolbarIcon::Reveal, ToolbarIcon::RawDemosaic, ToolbarIcon::Gallery, ToolbarIcon::Browse];
    for icon in dropped {
        if width_of(&groups) + 10.0 > client_w_dip - right_reserved
            && let Some(last) = groups.last_mut()
        {
            last.retain(|(i, ..)| *i != icon);
        }
    }
    let total_buttons: usize = groups.iter().map(Vec::len).sum();
    let total_w = width_of(&groups);
    let mut x = ((client_w_dip - total_w) * 0.5)
        .min(client_w_dip - right_reserved - total_w)
        .max(10.0);

    let mut buttons = Vec::with_capacity(total_buttons + 2);
    let mut separators_x = Vec::with_capacity(groups.len());

    for (gi, group) in groups.iter().enumerate() {
        if gi > 0 {
            separators_x.push(x + SEP_GAP * 0.5);
            x += SEP_GAP;
        }
        for (bi, &(icon, active, enabled)) in group.iter().enumerate() {
            if bi > 0 {
                x += GAP;
            }
            buttons.push(ToolbarButton {
                icon,
                rect: DipRect::new(x, y, BTN_W, BTN_H),
                active,
                enabled,
            });
            x += BTN_W;
        }
    }

    // Right-aligned Open File (optional) + Hamburger Menu (always visible)
    let menu_x = (client_w_dip - 10.0 - BTN_W).max(0.0);
    if show_open {
        let open_x = (menu_x - GAP - BTN_W).max(0.0);
        buttons.push(ToolbarButton {
            icon: ToolbarIcon::OpenFile,
            rect: DipRect::new(open_x, y, BTN_W, BTN_H),
            active: false,
            enabled: true,
        });
    }
    buttons.push(ToolbarButton {
        icon: ToolbarIcon::Menu,
        rect: DipRect::new(menu_x, y, BTN_W, BTN_H),
        active: false,
        enabled: true,
    });

    ToolbarLayout {
        buttons,
        separators_x,
    }
}

/// Virtualized horizontal gallery strip state & hit-testing.
#[derive(Debug, Clone, Default)]
pub struct GalleryState {
    pub scroll_x_dip: f32,
    pub hovered_index: Option<usize>,
    pub scrollbar_hovered: bool,
    pub scrollbar_dragging: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct GalleryItemLayout {
    pub index: usize,
    pub card_rect: DipRect,
    pub thumb_rect: DipRect,
    pub label_rect: DipRect,
}

impl GalleryState {
    pub fn stride() -> f32 {
        GALLERY_ITEM_W_DIP + GALLERY_GAP_DIP
    }

    pub fn content_width(item_count: usize) -> f32 {
        if item_count == 0 {
            0.0
        } else {
            (item_count as f32) * GALLERY_ITEM_W_DIP
                + ((item_count - 1) as f32) * GALLERY_GAP_DIP
                + GALLERY_PAD_X_DIP * 2.0
        }
    }

    pub fn max_scroll(item_count: usize, client_w_dip: f32) -> f32 {
        (Self::content_width(item_count) - client_w_dip).max(0.0)
    }

    pub fn clamp_scroll(&mut self, item_count: usize, client_w_dip: f32) {
        let max_s = Self::max_scroll(item_count, client_w_dip);
        self.scroll_x_dip = self.scroll_x_dip.clamp(0.0, max_s);
    }

    pub fn scroll_by(&mut self, delta_dip: f32, item_count: usize, client_w_dip: f32) {
        self.scroll_x_dip += delta_dip;
        self.clamp_scroll(item_count, client_w_dip);
    }

    /// Centers the active folder item horizontally in the gallery strip (used on open/jump).
    pub fn center_on(&mut self, active_idx: usize, item_count: usize, client_w_dip: f32) {
        let max_s = Self::max_scroll(item_count, client_w_dip);
        if max_s <= 0.0 {
            self.scroll_x_dip = 0.0;
            return;
        }
        let item_center =
            GALLERY_PAD_X_DIP + (active_idx as f32) * Self::stride() + GALLERY_ITEM_W_DIP * 0.5;
        self.scroll_x_dip = (item_center - client_w_dip * 0.5).clamp(0.0, max_s);
    }

    /// Ensures the active folder item is smoothly kept inside the visible gallery strip with lookahead.
    pub fn ensure_visible(&mut self, active_idx: usize, item_count: usize, client_w_dip: f32) {
        let max_s = Self::max_scroll(item_count, client_w_dip);
        if max_s <= 0.0 {
            self.scroll_x_dip = 0.0;
            return;
        }
        let item_left = GALLERY_PAD_X_DIP + (active_idx as f32) * Self::stride();
        let item_right = item_left + GALLERY_ITEM_W_DIP;
        let pad = (Self::stride() * 2.2).min(client_w_dip * 0.3);
        if item_left - pad < self.scroll_x_dip {
            self.scroll_x_dip = (item_left - pad).max(0.0);
        } else if item_right + pad > self.scroll_x_dip + client_w_dip {
            self.scroll_x_dip = (item_right + pad - client_w_dip).min(max_s);
        }
    }

    /// Computes ONLY the currently visible gallery cards (virtualized for 10,000+ file folders!).
    pub fn visible_items(
        &self,
        item_count: usize,
        client_w_dip: f32,
        client_h_dip: f32,
    ) -> Vec<GalleryItemLayout> {
        if item_count == 0 {
            return Vec::new();
        }
        let strip_top = (client_h_dip - GALLERY_HEIGHT_DIP).max(0.0);
        let card_top = strip_top + (GALLERY_HEIGHT_DIP - GALLERY_ITEM_H_DIP) * 0.5;
        let content_w = Self::content_width(item_count);
        let clamped_scroll = self
            .scroll_x_dip
            .clamp(0.0, Self::max_scroll(item_count, client_w_dip));
        let start_x = if content_w < client_w_dip {
            (client_w_dip - content_w) * 0.5 + GALLERY_PAD_X_DIP
        } else {
            GALLERY_PAD_X_DIP - clamped_scroll
        };

        let stride = Self::stride();
        let first_visible = if start_x < 0.0 {
            ((-start_x) / stride).floor().max(0.0) as usize
        } else {
            0
        };
        let last_visible = (((client_w_dip - start_x) / stride).ceil().max(0.0) as usize + 1)
            .min(item_count);

        let mut out = Vec::with_capacity(last_visible.saturating_sub(first_visible));
        for i in first_visible..last_visible {
            let x = start_x + (i as f32) * stride;
            let card = DipRect::new(x, card_top, GALLERY_ITEM_W_DIP, GALLERY_ITEM_H_DIP);
            let thumb = DipRect::new(x + 6.0, card_top + 5.0, GALLERY_ITEM_W_DIP - 12.0, 56.0);
            let label = DipRect::new(x + 4.0, card_top + 63.0, GALLERY_ITEM_W_DIP - 8.0, 16.0);
            out.push(GalleryItemLayout {
                index: i,
                card_rect: card,
                thumb_rect: thumb,
                label_rect: label,
            });
        }
        out
    }

    pub fn hit_test(
        &self,
        x_dip: f32,
        y_dip: f32,
        item_count: usize,
        client_w_dip: f32,
        client_h_dip: f32,
    ) -> Option<usize> {
        let strip_top = (client_h_dip - GALLERY_HEIGHT_DIP).max(0.0);
        if y_dip < strip_top {
            return None;
        }
        self.visible_items(item_count, client_w_dip, client_h_dip)
            .into_iter()
            .find(|it| it.card_rect.contains(x_dip, y_dip))
            .map(|it| it.index)
    }

    /// Computes `(track_rect, thumb_rect)` for the gallery scrollbar when content overflows.
    pub fn scrollbar_rects(
        &self,
        item_count: usize,
        client_w_dip: f32,
        client_h_dip: f32,
    ) -> Option<(DipRect, DipRect)> {
        let content_w = Self::content_width(item_count);
        let max_s = (content_w - client_w_dip).max(0.0);
        if max_s <= 0.5 || client_w_dip <= 40.0 {
            return None;
        }
        let pad_x = 12.0;
        let track_w = (client_w_dip - pad_x * 2.0).max(20.0);
        let track_h = 4.5;
        let track_y = (client_h_dip - 6.5).max(0.0);
        let track = DipRect::new(pad_x, track_y, track_w, track_h);

        let ratio = (client_w_dip / content_w).clamp(0.0, 1.0);
        let thumb_w = (track_w * ratio).clamp(36.0, track_w);
        let usable = (track_w - thumb_w).max(0.0);
        let frac = (self.scroll_x_dip / max_s).clamp(0.0, 1.0);
        let thumb = DipRect::new(pad_x + usable * frac, track_y, thumb_w, track_h);
        Some((track, thumb))
    }

    /// Track and thumb if a click at this height goes to the scrollbar. The area is taller than
    /// the thin bar, which would be hard to hit.
    pub fn scrollbar_at(
        &self,
        y_dip: f32,
        item_count: usize,
        client_w_dip: f32,
        client_h_dip: f32,
    ) -> Option<(DipRect, DipRect)> {
        self.scrollbar_rects(item_count, client_w_dip, client_h_dip)
            .filter(|_| y_dip >= client_h_dip - 12.0)
    }

    /// Sets `scroll_x_dip` from a scrollbar thumb left edge in DIPs.
    pub fn scroll_from_thumb_x(
        &mut self,
        thumb_left_dip: f32,
        track: DipRect,
        thumb_w: f32,
        item_count: usize,
        client_w_dip: f32,
    ) {
        let max_s = Self::max_scroll(item_count, client_w_dip);
        let usable = (track.width() - thumb_w).max(1.0);
        let frac = ((thumb_left_dip - track.left) / usable).clamp(0.0, 1.0);
        self.scroll_x_dip = frac * max_s;
    }
}

/// Computes focus-outward, forward-biased thumbnail request indices so jumping to e.g.
/// image `210 / 300` loads `210, 211, 209, 212, 208, ...` first, followed by lookahead
/// radiating outward around the visible strip instead of starting from index `0`.
pub fn prioritize_thumbnail_indices(
    item_count: usize,
    first_visible: usize,
    last_visible_exclusive: usize,
    active_idx: Option<usize>,
) -> Vec<usize> {
    if item_count == 0 || first_visible >= item_count {
        return Vec::new();
    }
    let first = first_visible.min(item_count - 1);
    let last_excl = last_visible_exclusive.max(first + 1).min(item_count);
    let last_vis = last_excl - 1;

    let anchor = match active_idx {
        Some(a) if a < item_count && a >= first.saturating_sub(4) && a <= last_vis + 4 => a,
        _ => (first + last_vis) / 2,
    };

    let mut out = Vec::with_capacity((last_excl - first) + 192);
    if anchor >= first && anchor < last_excl {
        out.push(anchor);
    }
    let max_vis_dist = anchor.saturating_sub(first).max(last_vis.saturating_sub(anchor));
    for d in 1..=max_vis_dist {
        if let Some(fwd) = anchor.checked_add(d)
            && fwd >= first
            && fwd < last_excl
        {
            out.push(fwd);
        }
        if let Some(bwd) = anchor.checked_sub(d)
            && bwd >= first
            && bwd < last_excl
        {
            out.push(bwd);
        }
    }

    for d in 1..=96usize {
        if let Some(fwd) = last_vis.checked_add(d)
            && fwd < item_count
        {
            out.push(fwd);
        }
        if let Some(bwd) = first.checked_sub(d) {
            out.push(bwd);
        }
    }

    out
}

/// Computes directional thumbnail pre-warm indices (32 ahead + 8 behind in travel direction)
/// so superscrubbing hits 0 ms GPU previews even when the gallery strip is collapsed.
pub fn directional_scrub_thumb_indices(
    item_count: usize,
    cur: usize,
    last_nav_dir: i8,
    overflow: bool,
) -> Vec<usize> {
    if item_count <= 1 || cur >= item_count {
        return Vec::new();
    }
    let dir = if last_nav_dir < 0 { -1isize } else { 1isize };
    let count = item_count as isize;
    let mut out = Vec::with_capacity(40);
    let mut push_offset = |delta: isize| {
        let target = if overflow {
            Some((cur as isize + delta).rem_euclid(count) as usize)
        } else {
            let t = cur as isize + delta;
            (t >= 0 && t < count).then_some(t as usize)
        };
        if let Some(idx) = target
            && idx != cur
            && !out.contains(&idx)
        {
            out.push(idx);
        }
    };
    for step in 1..=32isize {
        push_offset(step * dir);
        if step <= 8 {
            push_offset(-step * dir);
        }
    }
    out
}

/// Joins populated camera exposure fields (`focal • aperture • shutter • ISO • EV`).
/// Colour label and tags as one line of the info HUD.
pub fn format_label_and_tags(meta: &ImageRatingMeta) -> Option<String> {
    let label = (!meta.color.is_none()).then(|| format!("{} label", meta.color.name()));
    let tags = meta.tags.iter().map(|t| format!("#{}", tag_leaf(t)));
    let parts: Vec<String> = label.into_iter().chain(tags).collect();
    (!parts.is_empty()).then(|| truncate_middle(&parts.join("  "), 44))
}

pub fn format_exposure_summary(
    details: &crate::core::decode::ExifDetails,
    sep: &str,
) -> Option<String> {
    let mut parts: Vec<&str> = Vec::with_capacity(5);
    for opt in [
        &details.focal_length,
        &details.aperture,
        &details.shutter,
        &details.iso,
        &details.exposure_bias,
    ] {
        if let Some(s) = opt {
            parts.push(s.as_str());
        }
    }
    (!parts.is_empty()).then(|| parts.join(sep))
}

/// Delayed hover tooltip anchored to a toolbar button or gallery card.
#[derive(Debug, Clone, PartialEq)]
pub struct TooltipState {
    pub text: String,
    pub anchor_x_dip: f32,
    pub anchor_y_dip: f32,
    pub below: bool,
}

fn fmt_shortcut(config: &AppConfig, label: &str, action: Option<Action>) -> String {
    match action.and_then(|a| config.keybinds.get(&a)) {
        Some(chord) => format!("{label} ({})", chord.display()),
        None => label.to_string(),
    }
}

pub fn toolbar_tooltip(icon: ToolbarIcon, config: &AppConfig) -> String {
    match icon {
        ToolbarIcon::Prev => fmt_shortcut(config, "Previous Image", Some(Action::PrevImage)),
        ToolbarIcon::Next => fmt_shortcut(config, "Next Image", Some(Action::NextImage)),
        ToolbarIcon::RotateCcw => fmt_shortcut(config, "Rotate Left", Some(Action::RotateCcw)),
        ToolbarIcon::RotateCw => fmt_shortcut(config, "Rotate Right", Some(Action::RotateCw)),
        ToolbarIcon::FlipH => fmt_shortcut(config, "Flip Horizontal", Some(Action::FlipHorizontal)),
        ToolbarIcon::FlipV => fmt_shortcut(config, "Flip Vertical", Some(Action::FlipVertical)),
        ToolbarIcon::Fit => fmt_shortcut(config, "Fit to Window", Some(Action::ZoomFit)),
        ToolbarIcon::Zoom100 => fmt_shortcut(config, "Actual Size 100%", Some(Action::Zoom100)),
        ToolbarIcon::Checkerboard => {
            fmt_shortcut(config, "Transparency Checkerboard", Some(Action::ToggleCheckerboard))
        }
        ToolbarIcon::RawDemosaic => {
            fmt_shortcut(config, "Direct RAW Demosaic", Some(Action::ToggleRawDemosaic))
        }
        ToolbarIcon::Gallery => fmt_shortcut(config, "Gallery Strip", Some(Action::ToggleGallery)),
        ToolbarIcon::Browse => {
            fmt_shortcut(config, "Browse Tags, Dates and Cameras", Some(Action::ToggleBrowse))
        }
        ToolbarIcon::Filter => fmt_shortcut(config, "Filter Gallery", Some(Action::ToggleFilterMenu)),
        ToolbarIcon::Sort => fmt_shortcut(config, "Sort Gallery", Some(Action::ToggleSortMenu)),
        ToolbarIcon::Overview => {
            fmt_shortcut(config, "Folder Overview", Some(Action::ToggleOverview))
        }
        ToolbarIcon::Library => {
            fmt_shortcut(config, "Library: all your folders", Some(Action::ToggleLibrary))
        }
        ToolbarIcon::Reveal => {
            fmt_shortcut(config, "Reveal in File Manager", Some(Action::RevealInExplorer))
        }
        ToolbarIcon::OpenFile => fmt_shortcut(config, "Open File", Some(Action::OpenFile)),
        ToolbarIcon::Menu => "Menu & Settings".to_string(),
    }
}

/// Shown on the canvas while there is no image.
pub fn empty_canvas_hint(config: &AppConfig) -> String {
    let mut hint = "Drop an image here".to_string();
    if let Some(chord) = config.keybinds.get(&Action::OpenFile) {
        hint.push_str(&format!(" or press {} to open one", chord.display()));
    }
    if config.grid_views.has_library()
        && let Some(chord) = config.keybinds.get(&Action::ToggleLibrary)
    {
        hint.push_str(&format!("  ·  {} for the library", chord.display()));
    }
    hint
}

pub fn overview_tooltip(button: OverviewButton, config: &AppConfig) -> String {
    match button {
        OverviewButton::SelectAll => "Select all shown images (Ctrl+A)".to_string(),
        OverviewButton::MoveTo => {
            fmt_shortcut(config, "Move selected images to a folder", Some(Action::MoveToFolder))
        }
        OverviewButton::CopyTo => "Copy selected images to a folder".to_string(),
        #[cfg(windows)]
        OverviewButton::Recycle => {
            fmt_shortcut(config, "Move to Recycle Bin", Some(Action::DeleteToRecycleBin))
        }
        #[cfg(not(windows))]
        OverviewButton::Recycle => {
            fmt_shortcut(config, "Move to Trash", Some(Action::DeleteToRecycleBin))
        }
        OverviewButton::SmallerCards => {
            fmt_shortcut(config, "Smaller thumbnails", Some(Action::ZoomOut))
        }
        OverviewButton::LargerCards => {
            fmt_shortcut(config, "Larger thumbnails", Some(Action::ZoomIn))
        }
    }
}

/// Classifies Win32 `WM_MOUSEWHEEL` / `WM_MOUSEHWHEEL` events as coming from a laptop
/// trackpad vs. a physical mouse wheel by correlating Raw Input events (`RIM_TYPEHID`
/// Precision Touchpad reports and `RIM_TYPEMOUSE` wheel packets), kinetic inertia
/// coasting, and sub-`WHEEL_DELTA` increments.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Debug, Clone, Default)]
pub struct TrackpadScrollDetector {
    last_physical_mouse_wheel: Option<Instant>,
    last_touchpad_hid: Option<Instant>,
    last_touchpad_wheel: Option<Instant>,
    active_touchpad_scroll: bool,
}

#[cfg_attr(not(windows), allow(dead_code))]
impl TrackpadScrollDetector {
    const MOUSE_WINDOW: Duration = Duration::from_millis(80);
    const TOUCHPAD_HID_WINDOW: Duration = Duration::from_millis(250);
    const TOUCHPAD_INERTIA_WINDOW: Duration = Duration::from_millis(450);

    pub fn on_physical_mouse_wheel(&mut self, now: Instant) {
        self.last_physical_mouse_wheel = Some(now);
        self.active_touchpad_scroll = false;
    }

    pub fn on_touchpad_hid(&mut self, now: Instant) {
        self.last_touchpad_hid = Some(now);
    }

    /// Returns `true` if the wheel message should be treated as a trackpad scroll.
    pub fn classify_wheel(&mut self, now: Instant, raw_z_delta: i16, is_horizontal: bool) -> bool {
        if let Some(mouse_ts) = self.last_physical_mouse_wheel
            && now.saturating_duration_since(mouse_ts) <= Self::MOUSE_WINDOW
        {
            let hid_is_newer = self.last_touchpad_hid.is_some_and(|hid_ts| hid_ts > mouse_ts);
            if !hid_is_newer {
                self.active_touchpad_scroll = false;
                return false;
            }
        }

        if let Some(hid_ts) = self.last_touchpad_hid
            && now.saturating_duration_since(hid_ts) <= Self::TOUCHPAD_HID_WINDOW
        {
            self.active_touchpad_scroll = true;
            self.last_touchpad_wheel = Some(now);
            return true;
        }

        if self.active_touchpad_scroll
            && let Some(tp_ts) = self.last_touchpad_wheel
            && now.saturating_duration_since(tp_ts) <= Self::TOUCHPAD_INERTIA_WINDOW
        {
            self.last_touchpad_wheel = Some(now);
            return true;
        }

        if (raw_z_delta != 0 && (raw_z_delta % 120) != 0) || is_horizontal {
            self.active_touchpad_scroll = true;
            self.last_touchpad_wheel = Some(now);
            return true;
        }

        self.active_touchpad_scroll = false;
        false
    }
}

/// A key press meant for a text field, translated by the window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextKey {
    /// Typed or pasted text.
    Insert(String),
    Backspace { word: bool },
    Delete,
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    SelectAll,
    Enter,
    Escape,
}

/// Floating search bar state above the gallery strip (`Ctrl+F`).
#[derive(Debug, Clone, Default)]
pub struct SearchBarState {
    pub open: bool,
    pub focused: bool,
    pub query: String,
    pub cursor: usize,
    pub select_all: bool,
    pub close_hovered: bool,
}

impl SearchBarState {
    pub fn open_and_focus(&mut self) {
        self.open = true;
        self.focused = true;
        self.cursor = self.query.chars().count();
        self.select_all = !self.query.is_empty();
    }

    pub fn close_and_clear(&mut self) {
        self.open = false;
        self.focused = false;
        self.query.clear();
        self.cursor = 0;
        self.select_all = false;
        self.close_hovered = false;
    }

    /// Applies an editing key; `true` if the text changed.
    pub fn edit(&mut self, key: &TextKey) -> bool {
        match key {
            TextKey::Insert(text) => {
                let before = self.query.clone();
                self.insert_str(text);
                return self.query != before;
            }
            TextKey::Backspace { word: true } => return self.backspace_word(),
            TextKey::Backspace { word: false } => return self.backspace(),
            TextKey::Delete => return self.delete_forward(),
            TextKey::Left => self.move_left(),
            TextKey::Right => self.move_right(),
            TextKey::Home => self.move_home(),
            TextKey::End => self.move_end(),
            TextKey::SelectAll => self.select_all = !self.query.is_empty(),
            TextKey::Up | TextKey::Down | TextKey::Enter | TextKey::Escape => {}
        }
        false
    }

    fn byte_index_at_char(&self, char_idx: usize) -> usize {
        self.query
            .char_indices()
            .nth(char_idx)
            .map_or(self.query.len(), |(b, _)| b)
    }

    #[cfg(test)]
    pub fn insert_char(&mut self, ch: char) {
        if self.select_all {
            self.query.clear();
            self.cursor = 0;
            self.select_all = false;
        }
        let len_chars = self.query.chars().count();
        self.cursor = self.cursor.min(len_chars);
        let byte_idx = self.byte_index_at_char(self.cursor);
        self.query.insert(byte_idx, ch);
        self.cursor += 1;
    }

    pub fn insert_str(&mut self, s: &str) {
        let clean: String = s.chars().filter(|&c| c >= ' ' && c != '\x7f').collect();
        if clean.is_empty() {
            return;
        }
        if self.select_all {
            self.query.clear();
            self.cursor = 0;
            self.select_all = false;
        }
        let len_chars = self.query.chars().count();
        self.cursor = self.cursor.min(len_chars);
        let byte_idx = self.byte_index_at_char(self.cursor);
        self.query.insert_str(byte_idx, &clean);
        self.cursor += clean.chars().count();
    }

    pub fn backspace(&mut self) -> bool {
        if self.select_all {
            let had = !self.query.is_empty();
            self.query.clear();
            self.cursor = 0;
            self.select_all = false;
            return had;
        }
        if self.cursor == 0 || self.query.is_empty() {
            return false;
        }
        let len_chars = self.query.chars().count();
        self.cursor = self.cursor.min(len_chars);
        let start = self.byte_index_at_char(self.cursor - 1);
        let end = self.byte_index_at_char(self.cursor);
        self.query.drain(start..end);
        self.cursor -= 1;
        true
    }

    pub fn backspace_word(&mut self) -> bool {
        if self.select_all {
            let had = !self.query.is_empty();
            self.query.clear();
            self.cursor = 0;
            self.select_all = false;
            return had;
        }
        if self.cursor == 0 || self.query.is_empty() {
            return false;
        }
        let chars: Vec<char> = self.query.chars().collect();
        let mut new_cur = self.cursor.min(chars.len());
        while new_cur > 0 && chars[new_cur - 1].is_whitespace() {
            new_cur -= 1;
        }
        while new_cur > 0 && !chars[new_cur - 1].is_whitespace() {
            new_cur -= 1;
        }
        let start = self.byte_index_at_char(new_cur);
        let end = self.byte_index_at_char(self.cursor.min(chars.len()));
        self.query.drain(start..end);
        self.cursor = new_cur;
        true
    }

    pub fn delete_forward(&mut self) -> bool {
        if self.select_all {
            let had = !self.query.is_empty();
            self.query.clear();
            self.cursor = 0;
            self.select_all = false;
            return had;
        }
        let len_chars = self.query.chars().count();
        if self.cursor >= len_chars {
            return false;
        }
        let start = self.byte_index_at_char(self.cursor);
        let end = self.byte_index_at_char(self.cursor + 1);
        self.query.drain(start..end);
        true
    }

    pub fn move_left(&mut self) {
        if self.select_all {
            self.cursor = 0;
            self.select_all = false;
        } else {
            self.cursor = self.cursor.saturating_sub(1);
        }
    }

    pub fn move_right(&mut self) {
        let len_chars = self.query.chars().count();
        if self.select_all {
            self.cursor = len_chars;
            self.select_all = false;
        } else {
            self.cursor = (self.cursor + 1).min(len_chars);
        }
    }

    pub fn move_home(&mut self) {
        self.cursor = 0;
        self.select_all = false;
    }

    pub fn move_end(&mut self) {
        self.cursor = self.query.chars().count();
        self.select_all = false;
    }
}

#[derive(Debug, Clone, Copy)]
pub struct SearchBarLayout {
    pub bar_rect: DipRect,
    pub icon_rect: DipRect,
    pub input_rect: DipRect,
    pub count_rect: DipRect,
    pub close_rect: DipRect,
}

/// Centers the floating search bar inside the horizontal range `left_dip..right_dip`.
/// `bottom_bar_h_dip`: height of the gallery strip or overview action bar below it, or 0.
pub fn compute_search_bar_layout_in(
    left_dip: f32,
    right_dip: f32,
    client_h_dip: f32,
    bottom_bar_h_dip: f32,
) -> SearchBarLayout {
    let span = (right_dip - left_dip).max(0.0);
    let w = (span - 24.0).clamp(220.0_f32.min(span.max(1.0)), 480.0);
    let h = SEARCH_BAR_HEIGHT_DIP;
    let x = left_dip + ((span - w) * 0.5).max(0.0);
    let bottom = if bottom_bar_h_dip > 0.0 {
        (client_h_dip - bottom_bar_h_dip - 6.0).max(TOOLBAR_HEIGHT_DIP + h + 6.0)
    } else {
        (client_h_dip - 12.0).max(TOOLBAR_HEIGHT_DIP + h + 6.0)
    };
    let y = (bottom - h).max(TOOLBAR_HEIGHT_DIP + 6.0);
    let bar_rect = DipRect::new(x, y, w, h);
    let icon_rect = DipRect::new(x + 8.0, y, 22.0, h);
    let close_rect = DipRect::new(bar_rect.right - 28.0, y + 4.0, 24.0, h - 8.0);
    let count_rect = DipRect::new(close_rect.left - 66.0, y + 5.0, 62.0, h - 10.0);
    let input_rect = DipRect::new(
        icon_rect.right + 2.0,
        y + 3.0,
        (count_rect.left - icon_rect.right - 8.0).max(40.0),
        h - 6.0,
    );
    SearchBarLayout {
        bar_rect,
        icon_rect,
        input_rect,
        count_rect,
        close_rect,
    }
}

/// Multi-select filter dropdown state anchored below the Filter toolbar button.
#[derive(Debug, Clone, Default)]
pub struct FilterMenuState {
    pub open: bool,
    pub hovered_hit: Option<FilterMenuHit>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilterMenuHit {
    Toggle(FilterOption),
    /// The button at the end of a row.
    Exclude(FilterOption),
    ClearAll,
}

#[derive(Debug, Clone, Copy)]
pub struct FilterMenuHitbox {
    pub rect: DipRect,
    pub hit: FilterMenuHit,
    pub is_pill: bool,
}

#[derive(Debug, Clone)]
pub struct FilterMenuLayout {
    pub card_rect: DipRect,
    pub header_rect: DipRect,
    pub clear_rect: DipRect,
    pub status_header_y: f32,
    pub rating_header_y: f32,
    pub label_header_y: f32,
    pub format_header_y: f32,
    pub footer_rect: DipRect,
    pub hits: Vec<FilterMenuHitbox>,
}

/// Left and top edge of a dropdown card: centered below its toolbar button, or at the top of the
/// window while the toolbar is hidden.
pub fn dropdown_origin(
    toolbar: &ToolbarLayout,
    icon: ToolbarIcon,
    card_w: f32,
    client_w_dip: f32,
    show_toolbar: bool,
) -> (f32, f32) {
    let anchor_cx = toolbar
        .buttons
        .iter()
        .find(|b| b.icon == icon)
        .map_or(client_w_dip * 0.5, |b| (b.rect.left + b.rect.right) * 0.5);
    let x = (anchor_cx - card_w * 0.5).clamp(8.0, (client_w_dip - card_w - 8.0).max(8.0));
    let top = if show_toolbar {
        TOOLBAR_HEIGHT_DIP + 4.0
    } else {
        10.0
    };
    (x, top)
}

pub fn compute_filter_menu_layout(
    toolbar: &ToolbarLayout,
    client_w_dip: f32,
    client_h_dip: f32,
    show_toolbar: bool,
) -> FilterMenuLayout {
    const CARD_W: f32 = 266.0;
    const PAD_X: f32 = 12.0;
    const ROW_H: f32 = 24.0;
    const PILL_H: f32 = 24.0;
    const PILL_GAP: f32 = 5.0;

    let inner_w = CARD_W - PAD_X * 2.0;

    let (x, top) =
        dropdown_origin(toolbar, ToolbarIcon::Filter, CARD_W, client_w_dip, show_toolbar);

    let mut hits = Vec::with_capacity(24);
    let mut y = top + 8.0;

    let header_rect = DipRect::new(x + PAD_X, y, inner_w - 64.0, 22.0);
    let clear_rect = DipRect::new(x + CARD_W - PAD_X - 58.0, y, 58.0, 22.0);
    hits.push(FilterMenuHitbox {
        rect: clear_rect,
        hit: FilterMenuHit::ClearAll,
        is_pill: true,
    });
    y += 28.0;

    // Section 1: Flag / Status
    let status_header_y = y;
    y += 16.0;
    for opt in [
        FilterOption::Accepted,
        FilterOption::Rejected,
        FilterOption::Unassigned,
    ] {
        hits.push(FilterMenuHitbox {
            rect: DipRect::new(x + PAD_X - 4.0, y, inner_w + 8.0, ROW_H),
            hit: FilterMenuHit::Toggle(opt),
            is_pill: false,
        });
        y += ROW_H;
    }
    y += 8.0;

    // Section 2: Star Rating (compact 3x2 pill grid)
    let rating_header_y = y;
    y += 17.0;
    let pill_w = (inner_w - PILL_GAP * 2.0) / 3.0;
    let rating_opts = [
        FilterOption::Unrated,
        FilterOption::Star1,
        FilterOption::Star2,
        FilterOption::Star3,
        FilterOption::Star4,
        FilterOption::Star5,
    ];
    for (idx, opt) in rating_opts.into_iter().enumerate() {
        let col = (idx % 3) as f32;
        let row = (idx / 3) as f32;
        let rx = x + PAD_X + col * (pill_w + PILL_GAP);
        let ry = y + row * (PILL_H + PILL_GAP);
        hits.push(FilterMenuHitbox {
            rect: DipRect::new(rx, ry, pill_w, PILL_H),
            hit: FilterMenuHit::Toggle(opt),
            is_pill: true,
        });
    }
    y += 2.0 * PILL_H + PILL_GAP + 10.0;

    // Section 3: Colour labels
    let label_header_y = y;
    y += 17.0;
    let swatch_w = (inner_w - PILL_GAP * 5.0) / 6.0;
    for n in 0..6u8 {
        let rx = x + PAD_X + f32::from(n) * (swatch_w + PILL_GAP);
        hits.push(FilterMenuHitbox {
            rect: DipRect::new(rx, y, swatch_w, PILL_H),
            hit: FilterMenuHit::Toggle(FilterOption::Label(n)),
            is_pill: true,
        });
    }
    y += PILL_H + 10.0;

    // Section 4: File Type / Format
    let format_header_y = y;
    y += 16.0;
    for opt in [
        FilterOption::RawFiles,
        FilterOption::JpegFiles,
        FilterOption::PngFiles,
        FilterOption::ModernFiles,
        FilterOption::OtherFiles,
        FilterOption::Videos,
    ] {
        hits.push(FilterMenuHitbox {
            rect: DipRect::new(x + PAD_X - 4.0, y, inner_w + 8.0, ROW_H),
            hit: FilterMenuHit::Toggle(opt),
            is_pill: false,
        });
        y += ROW_H;
    }
    y += 6.0;

    let footer_rect = DipRect::new(x + PAD_X, y, inner_w, 18.0);
    y += 24.0;

    let card_h = (y - top).min((client_h_dip - top - 8.0).max(120.0));
    let card_rect = DipRect::new(x, top, CARD_W, card_h);

    FilterMenuLayout {
        card_rect,
        header_rect,
        clear_rect,
        status_header_y,
        rating_header_y,
        label_header_y,
        format_header_y,
        footer_rect,
        hits,
    }
}

pub fn hit_test_filter_menu(layout: &FilterMenuLayout, x_dip: f32, y_dip: f32) -> Option<FilterMenuHit> {
    if !layout.card_rect.contains(x_dip, y_dip) {
        return None;
    }
    layout
        .hits
        .iter()
        .find(|hb| hb.rect.contains(x_dip, y_dip))
        .map(|hb| match hb.hit {
            FilterMenuHit::Toggle(option) if !hb.is_pill && not_button(hb.rect).contains(x_dip, y_dip) => {
                FilterMenuHit::Exclude(option)
            }
            hit => hit,
        })
}

/// Excludes the entry of a list that the mouse points at.
pub fn not_button(row: DipRect) -> DipRect {
    DipRect::new(row.right - 34.0, row.top + 3.0, 32.0, row.height() - 6.0)
}

/// Sort dropdown state, anchored below the Sort toolbar button.
#[derive(Debug, Clone, Default)]
pub struct SortMenuState {
    pub open: bool,
    pub hovered_hit: Option<SortMenuHit>,
}

impl SortMenuState {
    pub fn close(&mut self) {
        *self = Self::default();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortMenuHit {
    Key(SortKey),
    Descending(bool),
}

impl SortMenuHit {
    pub fn label(self, order: SortOrder) -> &'static str {
        match self {
            Self::Key(key) => key.label(),
            Self::Descending(descending) => order.key.direction_label(descending),
        }
    }

    pub fn is_selected(self, order: SortOrder) -> bool {
        match self {
            Self::Key(key) => key == order.key,
            Self::Descending(descending) => descending == order.descending,
        }
    }

    pub fn apply(self, config: &mut AppConfig) {
        match self {
            Self::Key(key) => config.sort_key = key,
            Self::Descending(descending) => config.sort_descending = descending,
        }
    }
}

#[derive(Debug, Clone)]
pub struct SortMenuLayout {
    pub card_rect: DipRect,
    pub header_rect: DipRect,
    pub key_header_y: f32,
    pub direction_header_y: f32,
    pub footer_rect: DipRect,
    pub hits: Vec<(DipRect, SortMenuHit)>,
}

pub fn compute_sort_menu_layout(
    toolbar: &ToolbarLayout,
    client_w_dip: f32,
    client_h_dip: f32,
    show_toolbar: bool,
) -> SortMenuLayout {
    const CARD_W: f32 = 210.0;
    const PAD_X: f32 = 12.0;
    const ROW_H: f32 = 24.0;

    let inner_w = CARD_W - PAD_X * 2.0;
    let (x, top) = dropdown_origin(toolbar, ToolbarIcon::Sort, CARD_W, client_w_dip, show_toolbar);
    let row = |y: f32| DipRect::new(x + PAD_X - 4.0, y, inner_w + 8.0, ROW_H);

    let mut hits = Vec::with_capacity(5);
    let mut y = top + 8.0;
    let header_rect = DipRect::new(x + PAD_X, y, inner_w, 22.0);
    y += 28.0;

    let key_header_y = y;
    y += 16.0;
    for key in SortKey::ALL {
        hits.push((row(y), SortMenuHit::Key(key)));
        y += ROW_H;
    }
    y += 8.0;

    let direction_header_y = y;
    y += 16.0;
    for descending in [false, true] {
        hits.push((row(y), SortMenuHit::Descending(descending)));
        y += ROW_H;
    }
    y += 6.0;

    let footer_rect = DipRect::new(x + PAD_X, y, inner_w, 18.0);
    y += 24.0;

    let card_h = (y - top).min((client_h_dip - top - 8.0).max(120.0));
    SortMenuLayout {
        card_rect: DipRect::new(x, top, CARD_W, card_h),
        header_rect,
        key_header_y,
        direction_header_y,
        footer_rect,
        hits,
    }
}

pub fn sort_menu_footer(config: &AppConfig) -> String {
    config
        .keybinds
        .get(&Action::ReverseSort)
        .map(|c| format!("{} reverses the order", c.display()))
        .unwrap_or_default()
}

pub fn hit_test_sort_menu(layout: &SortMenuLayout, x_dip: f32, y_dip: f32) -> Option<SortMenuHit> {
    if !layout.card_rect.contains(x_dip, y_dip) {
        return None;
    }
    layout
        .hits
        .iter()
        .find(|(rect, _)| rect.contains(x_dip, y_dip))
        .map(|&(_, hit)| hit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sort_menu_picks_key_and_direction() {
        let toolbar = compute_toolbar_layout(
            1280.0, true, true, true, false, true, true, false, true, false, true, &[],
        );
        let button = toolbar.buttons.iter().find(|b| b.icon == ToolbarIcon::Sort).unwrap();
        let menu = compute_sort_menu_layout(&toolbar, 1280.0, 800.0, true);
        assert!(menu.card_rect.top >= button.rect.bottom);
        assert!(menu.card_rect.contains(button.rect.left, menu.card_rect.top));
        assert!(menu.footer_rect.bottom <= menu.card_rect.bottom);

        let mut config = AppConfig::default();
        for wanted in [SortMenuHit::Key(SortKey::Size), SortMenuHit::Descending(true)] {
            let (rect, _) = menu.hits.iter().find(|(_, h)| *h == wanted).unwrap();
            let hit = hit_test_sort_menu(&menu, rect.left + 5.0, rect.top + 5.0).unwrap();
            assert!(!hit.is_selected(config.sort_order()));
            hit.apply(&mut config);
            assert!(hit.is_selected(config.sort_order()));
        }
        assert_eq!(config.sort_order().label(), "Size (largest first)");
        assert_eq!(
            SortMenuHit::Descending(true).label(config.sort_order()),
            "Largest first"
        );
        assert_eq!(hit_test_sort_menu(&menu, menu.card_rect.left - 1.0, 100.0), None);
    }

    #[test]
    fn toolbar_buttons_do_not_overlap_in_the_smallest_window() {
        let toolbar = compute_toolbar_layout(
            320.0, true, true, true, false, true, true, false, true, false, false, &[],
        );
        for pair in toolbar.buttons.windows(2) {
            assert!(pair[0].rect.right <= pair[1].rect.left + 0.01);
        }
        for icon in [ToolbarIcon::Sort, ToolbarIcon::Overview, ToolbarIcon::Library] {
            assert!(toolbar.buttons.iter().any(|b| b.icon == icon), "{icon:?} missing");
        }
    }

    #[test]
    fn overview_toolbar_keeps_its_controls_in_the_smallest_window() {
        let layout = compute_overview_toolbar_layout(320.0, false, true, false, &[]);
        for icon in [
            ToolbarIcon::Overview,
            ToolbarIcon::Library,
            ToolbarIcon::Browse,
            ToolbarIcon::Filter,
            ToolbarIcon::Sort,
            ToolbarIcon::Menu,
        ] {
            assert!(layout.buttons.iter().any(|b| b.icon == icon), "{icon:?} missing");
        }
        for (i, a) in layout.buttons.iter().enumerate() {
            assert!(a.rect.left >= 0.0 && a.rect.right <= 320.0);
            for b in &layout.buttons[i + 1..] {
                assert!(a.rect.right <= b.rect.left || b.rect.right <= a.rect.left);
            }
        }
    }

    #[test]
    fn hiding_toolbar_items_drops_buttons_and_empty_separators_while_keeping_menu() {
        // Hide the entire rotate/flip group and OpenFile.
        let hidden = [
            ToolbarItem::RotateCcw,
            ToolbarItem::RotateCw,
            ToolbarItem::FlipH,
            ToolbarItem::FlipV,
            ToolbarItem::OpenFile,
        ];
        let layout = compute_toolbar_layout(
            1280.0, true, true, true, false, true, true, false, true, false, false, &hidden,
        );
        assert_eq!(layout.buttons.len(), 19 - 5);
        assert_eq!(layout.separators_x.len(), 2);
        assert!(!layout.buttons.iter().any(|b| b.icon == ToolbarIcon::OpenFile));
        assert!(layout.buttons.iter().any(|b| b.icon == ToolbarIcon::Menu));
        for pair in layout.buttons.windows(2) {
            assert!(pair[0].rect.right <= pair[1].rect.left + 0.01);
        }

        // Hiding every customizable button still keeps the Menu button reachable.
        let all_hidden = compute_toolbar_layout(
            1280.0, true, true, true, false, true, true, false, true, false, false, &ToolbarItem::ALL,
        );
        assert_eq!(all_hidden.buttons.len(), 1);
        assert_eq!(all_hidden.buttons[0].icon, ToolbarIcon::Menu);
        assert!(all_hidden.separators_x.is_empty());
    }

    #[test]
    fn toolbar_layout_keeps_buttons_in_bounds_and_non_overlapping() {
        let layout = compute_toolbar_layout(
            1280.0, true, true, true, false, true, true, false, true, false, false, &[],
        );
        assert_eq!(layout.buttons.len(), 19);
        for pair in layout.buttons.windows(2) {
            assert!(
                pair[0].rect.right <= pair[1].rect.left + 0.01,
                "toolbar buttons overlapped: {:?} vs {:?}",
                pair[0].icon,
                pair[1].icon
            );
        }
        assert!(layout.buttons.last().unwrap().rect.right <= 1280.0);

        // Filter dropdown hitboxes must never overlap and must stay inside card bounds.
        let fm = compute_filter_menu_layout(&layout, 1280.0, 800.0, true);
        assert!(fm.card_rect.right <= 1280.0 && fm.card_rect.bottom <= 800.0);
        for (i, a) in fm.hits.iter().enumerate() {
            for b in &fm.hits[i + 1..] {
                let ox = a.rect.left < b.rect.right && a.rect.right > b.rect.left;
                let oy = a.rect.top < b.rect.bottom && a.rect.bottom > b.rect.top;
                assert!(!(ox && oy), "filter hitboxes overlap: {:?} vs {:?}", a.hit, b.hit);
            }
        }
    }

    #[test]
    fn gallery_visible_items_clamps_stale_scroll_after_filtering() {
        let mut g = GalleryState::default();
        // Scroll far right on a 200-item folder
        g.scroll_x_dip = 5000.0;
        // Now filter narrows the folder to 3 items — visible_items MUST NOT return empty!
        let vis = g.visible_items(3, 1280.0, 800.0);
        assert_eq!(vis.len(), 3);
        assert_eq!(vis[0].index, 0);
        assert_eq!(vis[2].index, 2);
    }

    #[test]
    fn search_bar_state_editing_works() {
        let mut s = SearchBarState::default();
        s.open_and_focus();
        s.insert_str("DSC5 .arw");
        assert_eq!(s.query, "DSC5 .arw");
        s.backspace_word();
        assert_eq!(s.query, "DSC5 ");
        s.insert_char('"');
        s.move_left();
        s.insert_char('x');
        assert_eq!(s.query, "DSC5 x\"");
        s.open_and_focus();
        assert!(s.select_all);
        s.insert_char('a');
        assert_eq!(s.query, "a");
    }

    #[test]
    fn gallery_virtualization_only_emits_visible_slice_on_large_folder() {
        let mut g = GalleryState::default();
        g.ensure_visible(5000, 10_000, 1280.0);
        let visible = g.visible_items(10_000, 1280.0, 800.0);
        assert!(visible.len() <= 20, "expected virtualized slice, got {}", visible.len());
        assert!(visible.iter().any(|v| v.index == 5000));
    }

    #[test]
    fn center_on_and_focus_outward_priority_work_at_210_of_300() {
        let mut g = GalleryState::default();
        g.center_on(210, 300, 1280.0);
        let visible = g.visible_items(300, 1280.0, 800.0);
        let first = visible.first().unwrap().index;
        let last_excl = visible.last().unwrap().index + 1;
        assert!(first < 206 && last_excl > 214, "got visible {first}..{last_excl}");

        let order = prioritize_thumbnail_indices(300, first, last_excl, Some(210));
        assert_eq!(order[0], 210);
        assert_eq!(order[1], 211);
        assert_eq!(order[2], 209);
        assert_eq!(order[3], 212);
        assert_eq!(order[4], 208);
        assert!(!order.contains(&0), "index 0 must not be queued when viewing 210/300");
        assert!(order.contains(&190) && order.contains(&240));

        let (track, thumb) = g
            .scrollbar_rects(300, 1280.0, 800.0)
            .expect("300 items should show scrollbar");
        assert!(thumb.left >= track.left && thumb.right <= track.right + 0.01);
        assert!(thumb.width() >= 36.0);
    }

    #[test]
    fn thumbnails_fill_their_box_without_distortion() {
        let box_r = DipRect::new(10.0, 20.0, 80.0, 60.0); // 4:3
        let (sl, st, sr, sb) = fill_src_rect_for_bounds(box_r, 120, 60); // 2:1 wide
        assert!((sl - 20.0).abs() < 0.01 && (sr - 100.0).abs() < 0.01);
        assert!((st - 0.0).abs() < 0.01 && (sb - 60.0).abs() < 0.01);

        let (pl, pt, pr, pb) = fill_src_rect_for_bounds(box_r, 60, 120); // 1:2 portrait
        assert!((pl - 0.0).abs() < 0.01 && (pr - 60.0).abs() < 0.01);
        assert!((pt - 37.5).abs() < 0.01 && (pb - 82.5).abs() < 0.01);

        let cov = fill_rect_cover(box_r, 60, 120);
        assert!((cov.width() - 80.0).abs() < 0.01 && (cov.height() - 160.0).abs() < 0.01);
    }

    #[test]
    fn trackpad_scroll_detector_classifies_all_scenarios() {
        let t0 = Instant::now();

        // 1. Standard notched mouse (+/-120)
        let mut det = TrackpadScrollDetector::default();
        assert!(!det.classify_wheel(t0, 120, false));
        assert!(!det.classify_wheel(t0 + Duration::from_millis(10), -120, false));

        // 2. High-res physical mouse (sub-120 delta with physical mouse Raw Input)
        let mut det = TrackpadScrollDetector::default();
        det.on_physical_mouse_wheel(t0);
        assert!(!det.classify_wheel(t0 + Duration::from_millis(5), 30, false));

        // 3. Precision Touchpad active scroll (HID report before wheel event)
        let mut det = TrackpadScrollDetector::default();
        det.on_touchpad_hid(t0);
        assert!(det.classify_wheel(t0 + Duration::from_millis(10), 120, false));

        // 4. Precision Touchpad inertia coasting 300ms after HID stops
        assert!(det.classify_wheel(t0 + Duration::from_millis(300), 120, false));

        // 5. Immediate switch from touchpad to physical mouse
        let t_mouse = t0 + Duration::from_millis(320);
        det.on_physical_mouse_wheel(t_mouse);
        assert!(!det.classify_wheel(t_mouse + Duration::from_millis(5), 120, false));

        // 6. Legacy non-PTP smooth touchpad (sub-120 without physical mouse event)
        let mut det = TrackpadScrollDetector::default();
        assert!(det.classify_wheel(t0, 24, false));
        assert!(det.classify_wheel(t0 + Duration::from_millis(100), 120, false));
    }
}

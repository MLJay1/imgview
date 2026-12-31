//! The settings dialog: categories on the left, the settings of the chosen one on the right.
//! `Page` places every control once, which gives both what is drawn and what can be clicked.

use crate::core::app::AppCore;
use crate::core::config::{
    toggle_in, AccentColor, Action, AppConfig, BackgroundView, CanvasBackground, DoubleClickAction, EscapeKey, ExcludeClick,
    DateHeadings, FileManagerPreference, GridViews, RemoveButton, ShowVideos, StartView, TitlebarField, ToolbarItem, TrackpadZoomModifier,
    WheelBehavior,
};
use crate::core::fit::LongNames;
use crate::core::menu::{MenuItem, HIDDEN_BY_DEFAULT, MENU_GROUPS};
use crate::core::paint::{Ink, Panel, Shape, TextStyle};
use crate::core::theme::{ColorPart, CustomColor, InterfaceTheme};
use crate::core::ui::DipRect;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsTab {
    General,
    Appearance,
    Viewer,
    Grids,
    Toolbar,
    ContextMenu,
    Titlebar,
    Files,
    Shortcuts,
    Backup,
}

impl SettingsTab {
    pub const ALL: [Self; 10] = [
        Self::General,
        Self::Appearance,
        Self::Viewer,
        Self::Grids,
        Self::Toolbar,
        Self::ContextMenu,
        Self::Titlebar,
        Self::Files,
        Self::Shortcuts,
        Self::Backup,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Appearance => "Appearance",
            Self::Viewer => "Image view",
            Self::Grids => "Thumbnails",
            Self::Toolbar => "Toolbar",
            Self::ContextMenu => "Context menu",
            Self::Titlebar => "Title bar",
            Self::Files => "Ratings & files",
            Self::Shortcuts => "Shortcuts",
            Self::Backup => "Backup & reset",
        }
    }
}

/// Settings that are either on or off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Switch {
    SingleInstance,
    StartViewForImages,
    ClickDeselects,
    AskRotations,
    Toasts,
    Checkerboard,
    Loop,
    AutoAdvance,
    TrackpadPan,
    GalleryStrip,
    GalleryNames,
    OverviewNames,
    LibraryNames,
    FillThumbnails,
    AcceptedBorder,
    DimRejected,
    HideRejectedViewing,
    HideRejectedOverview,
    HideRejectedLibrary,
    FlagDots,
    StarBadges,
    Toolbar,
    Sidecars,
    KeepFileDate,
}

impl Switch {
    fn is_on(self, c: &AppConfig) -> bool {
        match self {
            Self::SingleInstance => c.single_instance,
            Self::StartViewForImages => c.start_view_for_images,
            Self::ClickDeselects => c.library_click_deselects,
            Self::AskRotations => c.ask_to_save_rotations,
            Self::Toasts => c.show_toasts,
            Self::Checkerboard => c.checkerboard_transparency,
            Self::Loop => c.gallery_overflow,
            Self::AutoAdvance => c.auto_advance_on_rate,
            Self::TrackpadPan => c.trackpad_pan,
            Self::GalleryStrip => c.gallery_visible,
            Self::GalleryNames => c.gallery_filenames,
            Self::OverviewNames => c.grid_filenames(false),
            Self::LibraryNames => c.grid_filenames(true),
            Self::FillThumbnails => c.gallery_thumbnail_fill,
            Self::AcceptedBorder => c.gallery_accepted_border,
            Self::DimRejected => c.gallery_rejected_dim,
            Self::HideRejectedViewing => c.hide_rejected_viewing,
            Self::HideRejectedOverview => c.hide_rejected_overview,
            Self::HideRejectedLibrary => c.hide_rejected_library,
            Self::FlagDots => c.gallery_flag_dots,
            Self::StarBadges => c.gallery_star_badges,
            Self::Toolbar => c.toolbar_visible,
            Self::Sidecars => c.enable_xmp_sidecars,
            Self::KeepFileDate => c.preserve_mtime_on_rate,
        }
    }

    fn set(self, c: &mut AppConfig, on: bool) {
        match self {
            Self::SingleInstance => c.single_instance = on,
            Self::StartViewForImages => c.start_view_for_images = on,
            Self::ClickDeselects => c.library_click_deselects = on,
            Self::AskRotations => c.ask_to_save_rotations = on,
            Self::Toasts => c.show_toasts = on,
            Self::Checkerboard => c.checkerboard_transparency = on,
            Self::Loop => c.gallery_overflow = on,
            Self::AutoAdvance => c.auto_advance_on_rate = on,
            Self::TrackpadPan => c.trackpad_pan = on,
            Self::GalleryStrip => c.gallery_visible = on,
            Self::GalleryNames => {
                // Those that followed the strip so far stay as they are.
                c.overview_filenames = Some(c.grid_filenames(false));
                c.library_filenames = Some(c.grid_filenames(true));
                c.gallery_filenames = on;
            }
            Self::OverviewNames => c.overview_filenames = Some(on),
            Self::LibraryNames => c.library_filenames = Some(on),
            Self::FillThumbnails => c.gallery_thumbnail_fill = on,
            Self::AcceptedBorder => c.gallery_accepted_border = on,
            Self::DimRejected => c.gallery_rejected_dim = on,
            Self::HideRejectedViewing => c.hide_rejected_viewing = on,
            Self::HideRejectedOverview => c.hide_rejected_overview = on,
            Self::HideRejectedLibrary => c.hide_rejected_library = on,
            Self::FlagDots => c.gallery_flag_dots = on,
            Self::StarBadges => c.gallery_star_badges = on,
            Self::Toolbar => c.toolbar_visible = on,
            Self::Sidecars => c.enable_xmp_sidecars = on,
            Self::KeepFileDate => c.preserve_mtime_on_rate = on,
        }
    }
}

/// Which custom colour a slider changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorTarget {
    Background(BackgroundView),
    Accent,
}

impl ColorTarget {
    fn color(self, config: &mut AppConfig) -> &mut CustomColor {
        match self {
            Self::Background(view) => config.custom_background_mut(view),
            Self::Accent => &mut config.custom_accent,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum SettingsHit {
    Backdrop,
    Close,
    Tab(SettingsTab),
    Switch(Switch),
    SetGridViews(GridViews),
    SetStartView(StartView),
    SetDateHeadings(DateHeadings),
    SetVideos(ShowVideos),
    SetRemoveButton(RemoveButton),
    SetLongNames(LongNames),
    SetEscapeKey(EscapeKey),
    SetExcludeClick(ExcludeClick),
    SetTheme(InterfaceTheme),
    SetBgView(BackgroundView),
    SetBgSameAsViewing(BackgroundView),
    SetBackground(CanvasBackground),
    SetAccent(AccentColor),
    ColorSlider { target: ColorTarget, part: ColorPart, track: DipRect },
    ToolbarItem(ToolbarItem),
    ShowAllToolbarItems,
    MenuItem(MenuItem),
    ShowAllMenuItems,
    DefaultMenuItems,
    SetDoubleClick(DoubleClickAction),
    SetWheel(WheelBehavior),
    SetTrackpadZoom(TrackpadZoomModifier),
    SetSlideshowInterval(u32),
    #[cfg_attr(not(windows), allow(dead_code))]
    SetFileManager(FileManagerPreference),
    #[cfg_attr(not(windows), allow(dead_code))]
    PickRustyFilesPath,
    RegisterDefaultApp,
    UnregisterDefaultApp,
    TitlebarRow { field: TitlebarField, index: usize },
    SetSeparator(&'static str),
    CaptureKeybind(Action),
    ResetKeybinds,
    ExportConfig,
    ImportConfig,
    ResetAll,
}

/// Something in the dialog that follows the mouse while the button is down.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SettingsDrag {
    TitlebarRow { field: TitlebarField, from: usize, start_y: f32, y: f32, insert: usize, moved: bool },
    Color { target: ColorTarget, part: ColorPart, track: DipRect },
}

#[derive(Debug, Clone)]
pub struct SettingsState {
    pub open: bool,
    pub tab: SettingsTab,
    pub bg_view: BackgroundView,
    pub scroll_y_dip: f32,
    pub capturing_action: Option<Action>,
    pub drag: Option<SettingsDrag>,
    hovered: Option<SettingsHit>,
    /// "Reset all settings" was clicked once.
    confirm_reset: bool,
}

impl Default for SettingsState {
    fn default() -> Self {
        Self {
            open: false,
            tab: SettingsTab::General,
            bg_view: BackgroundView::Viewing,
            scroll_y_dip: 0.0,
            capturing_action: None,
            drag: None,
            hovered: None,
            confirm_reset: false,
        }
    }
}

/// What the window has to do after a click in the settings.
#[derive(Debug, Default)]
pub struct SettingsOutcome {
    pub sync_single_instance: bool,
    pub refit: bool,
    pub sync_gallery: bool,
    pub relayout_overview: bool,
    pub rescan_folder: bool,
    pub rebuild_filter: bool,
    pub reschedule_prefetch: bool,
    pub update_slideshow_timer: bool,
    pub update_title: bool,
    pub capture_mouse: bool,
    pub toast: Option<&'static str>,
    /// Needs a dialog or the system: done by the window itself.
    pub platform_hit: Option<SettingsHit>,
}

const SEPARATORS: [(&str, &str); 4] =
    [("  |  ", "|"), ("  •  ", "•"), ("  -  ", "-"), ("  /  ", "/")];

const HEADER_H: f32 = 52.0;
const ROW_H: f32 = 36.0;
const ROW_GAP: f32 = 4.0;
const TAB_H: f32 = 32.0;
/// Distance between the draggable rows of the title bar.
const DRAG_PITCH: f32 = ROW_H + ROW_GAP;

/// Rough width of `text`, enough to size a button.
fn text_w(text: &str) -> f32 {
    text.chars().count() as f32 * 6.8
}

/// Places controls from top to bottom.
struct Page<'a> {
    panel: Panel,
    hits: Vec<(DipRect, SettingsHit)>,
    hovered: Option<&'a SettingsHit>,
    left: f32,
    width: f32,
    y: f32,
}

impl Page<'_> {
    fn row(&self, height: f32) -> DipRect {
        DipRect::new(self.left, self.y, self.width, height)
    }

    fn is_hovered(&self, hit: &SettingsHit) -> bool {
        self.hovered == Some(hit)
    }

    /// Row background; returns whether the mouse is on it.
    fn card(&mut self, rect: DipRect, hit: Option<&SettingsHit>) -> bool {
        let hovered = hit.is_some_and(|hit| self.is_hovered(hit));
        let fill = if hovered { Ink::Hover } else { Ink::Pill };
        self.panel.boxed(rect, 6.0, Some(fill), None);
        hovered
    }

    fn heading(&mut self, text: &str) {
        self.y += 10.0;
        let rect = self.row(20.0);
        self.panel.text(rect, text, TextStyle::Title, Ink::Text);
        self.y += 26.0;
    }

    fn note(&mut self, text: &str) {
        let per_line = (self.width / 5.9) as usize;
        let mut line = String::new();
        let mut words = text.split(' ').peekable();
        while let Some(word) = words.next() {
            line.push_str(word);
            let len = line.chars().count();
            if words.peek().is_some_and(|next| len + 1 + next.chars().count() <= per_line) {
                line.push(' ');
                continue;
            }
            let rect = DipRect::new(self.left + 2.0, self.y, self.width - 2.0, 16.0);
            self.panel.text(rect, std::mem::take(&mut line), TextStyle::Small, Ink::Muted);
            self.y += 18.0;
        }
        self.y += 4.0;
    }

    fn switch(&mut self, config: &AppConfig, switch: Switch, label: &str, hint: &str) {
        let height = if hint.is_empty() { ROW_H } else { ROW_H + 12.0 };
        let row = self.row(height);
        let hit = SettingsHit::Switch(switch);
        self.card(row, Some(&hit));
        let text = DipRect::new(row.left + 12.0, row.top, row.width() - 72.0, height);
        if hint.is_empty() {
            self.panel.text(text, label, TextStyle::Body, Ink::Text);
        } else {
            let (top, below) = (text.top + 5.0, text.top + 24.0);
            let label_rect = DipRect::new(text.left, top, text.width(), 20.0);
            self.panel.text(label_rect, label, TextStyle::Body, Ink::Text);
            let hint_rect = DipRect::new(text.left, below, text.width(), 16.0);
            self.panel.text(hint_rect, hint, TextStyle::Small, Ink::Muted);
        }
        let cy = (row.top + row.bottom) * 0.5;
        let track = DipRect::new(row.right - 48.0, cy - 9.0, 36.0, 18.0);
        if switch.is_on(config) {
            self.panel.boxed(track, 9.0, Some(Ink::AccentBorder), None);
            self.panel.dot(track.right - 9.0, cy, 5.5, Ink::Knob, true);
        } else {
            self.panel.boxed(track, 9.0, None, Some((Ink::Muted, 1.25)));
            self.panel.dot(track.left + 9.0, cy, 4.5, Ink::Muted, true);
        }
        self.hits.push((row, hit));
        self.y += height + ROW_GAP;
    }

    fn button_at(&mut self, rect: DipRect, label: &str, active: bool, hit: SettingsHit) {
        let (fill, stroke) = if active {
            (Some(Ink::Accent), Ink::AccentBorder)
        } else if self.is_hovered(&hit) {
            (Some(Ink::Hover), Ink::Border)
        } else {
            (Some(Ink::Card), Ink::Border)
        };
        self.panel.boxed(rect, 5.0, fill, Some((stroke, 1.0)));
        self.panel.text(rect, label, TextStyle::BodyCenter, Ink::Text);
        self.hits.push((rect, hit));
    }

    /// Label with buttons behind it, or below it where there is no room.
    fn choice(&mut self, label: &str, options: Vec<(&str, bool, SettingsHit)>) {
        const GAP: f32 = 6.0;
        let widths: Vec<f32> =
            options.iter().map(|(text, ..)| (text_w(text) + 22.0).max(44.0)).collect();
        let total = widths.iter().sum::<f32>() + GAP * (widths.len().max(1) - 1) as f32;
        let one_line = text_w(label) + total + 40.0 <= self.width;
        // Shrinks the buttons rather than let them leave the row.
        let scale = ((self.width - 24.0) / total).min(1.0);
        let height = if one_line { ROW_H } else { ROW_H + 30.0 };
        let row = self.row(height);
        self.card(row, None);
        let label_rect = DipRect::new(row.left + 12.0, row.top, row.width() - 24.0, ROW_H);
        self.panel.text(label_rect, label, TextStyle::Body, Ink::Text);
        let (mut x, y) = if one_line {
            (row.right - 6.0 - total, row.top + 5.0)
        } else {
            (row.left + 12.0, row.top + ROW_H - 2.0)
        };
        for ((text, active, hit), w) in options.into_iter().zip(widths) {
            let gap = GAP * scale;
            self.button_at(DipRect::new(x, y, w * scale, ROW_H - 10.0), text, active, hit);
            x += w * scale + gap;
        }
        self.y += height + ROW_GAP;
    }

    fn buttons(&mut self, buttons: Vec<(&str, bool, SettingsHit)>) {
        let mut x = self.left;
        for (label, active, hit) in buttons {
            let w = (text_w(label) + 28.0).min(self.width);
            if x > self.left && x + w > self.left + self.width {
                x = self.left;
                self.y += 36.0;
            }
            self.button_at(DipRect::new(x, self.y, w, 30.0), label, active, hit);
            x += w + 8.0;
        }
        self.y += 38.0;
    }

    /// Check boxes in two columns.
    fn checks(&mut self, items: Vec<(&str, bool, SettingsHit)>) {
        const GAP: f32 = 4.0;
        const H: f32 = 28.0;
        let columns = if self.width >= 380.0 { 2 } else { 1 };
        let w = (self.width - GAP * (columns - 1) as f32) / columns as f32;
        let rows = items.len().div_ceil(columns);
        for (i, (label, on, hit)) in items.into_iter().enumerate() {
            let rect = DipRect::new(
                self.left + (i % columns) as f32 * (w + GAP),
                self.y + (i / columns) as f32 * (H + GAP),
                w,
                H,
            );
            self.card(rect, Some(&hit));
            let mark = DipRect::new(rect.left + 10.0, rect.top + 7.0, 14.0, 14.0);
            self.panel.checkbox(mark, on);
            let text = DipRect::new(rect.left + 32.0, rect.top, rect.width() - 38.0, H);
            let ink = if on { Ink::Text } else { Ink::Muted };
            self.panel.text(text, label, TextStyle::Body, ink);
            self.hits.push((rect, hit));
        }
        self.y += rows as f32 * (H + GAP) + 2.0;
    }

    /// Colours to choose from.
    fn swatches(&mut self, items: Vec<(&str, [f32; 4], bool, SettingsHit)>) {
        const W: f32 = 78.0;
        const GAP: f32 = 8.0;
        const PITCH: f32 = 60.0;
        let columns = (((self.width + GAP) / (W + GAP)).floor() as usize).max(1);
        let rows = items.len().div_ceil(columns);
        for (i, (label, [r, g, b, _], active, hit)) in items.into_iter().enumerate() {
            let x = self.left + (i % columns) as f32 * (W + GAP);
            let y = self.y + (i / columns) as f32 * PITCH;
            let color = DipRect::new(x + 2.0, y + 2.0, W - 4.0, 32.0);
            let stroke = match (active, self.is_hovered(&hit)) {
                (true, _) => (Ink::AccentBorder, 2.5),
                (_, true) => (Ink::Muted, 1.5),
                _ => (Ink::Border, 1.0),
            };
            self.panel.boxed(color, 6.0, Some(Ink::Rgb([r, g, b])), Some(stroke));
            let ink = if active { Ink::Text } else { Ink::Muted };
            let name = DipRect::new(x, y + 37.0, W, 16.0);
            self.panel.text(name, label, TextStyle::SmallCenter, ink);
            self.hits.push((DipRect::new(x, y, W, 54.0), hit));
        }
        self.y += rows as f32 * PITCH + 2.0;
    }

    fn color_sliders(&mut self, target: ColorTarget, color: CustomColor) {
        const STEPS: usize = 36;
        for part in ColorPart::ALL {
            let row = self.row(26.0);
            let label = DipRect::new(row.left + 2.0, row.top, 84.0, row.height());
            self.panel.text(label, part.label(), TextStyle::Small, Ink::Muted);
            let track =
                DipRect::new(row.left + 92.0, row.top + 8.0, (row.width() - 104.0).max(40.0), 10.0);
            let step_w = track.width() / STEPS as f32;
            for i in 0..STEPS {
                let [r, g, b, _] =
                    color.with_part(part, i as f32 / (STEPS - 1) as f32).rgba();
                let x = track.left + i as f32 * step_w;
                // Overlaps a little, or the background shines through between two steps.
                let w = (step_w + 0.6).min(track.right - x);
                let step = DipRect::new(x, track.top, w, track.height());
                self.panel.boxed(step, 0.0, Some(Ink::Rgb([r, g, b])), None);
            }
            self.panel.boxed(track, 2.0, None, Some((Ink::Border, 1.0)));
            let x = track.left + track.width() * color.part(part);
            self.panel.dot(x, row.top + 13.0, 7.0, Ink::Knob, true);
            self.panel.dot(x, row.top + 13.0, 7.0, Ink::Rgb([0.25; 3]), false);
            let hit = SettingsHit::ColorSlider { target, part, track };
            let area = DipRect::new(track.left - 8.0, row.top, track.width() + 16.0, row.height());
            self.hits.push((area, hit));
            self.y += 28.0;
        }
        self.y += 4.0;
    }
}

/// The dialog, laid out for one window size.
pub struct SettingsView {
    card: DipRect,
    content: DipRect,
    fixed_hits: Vec<(DipRect, SettingsHit)>,
    hits: Vec<(DipRect, SettingsHit)>,
    max_scroll: f32,
    /// Top of the draggable rows of the title bar.
    list_top: f32,
    pub panels: Vec<Panel>,
}

impl SettingsView {
    pub fn new(w: f32, h: f32, state: &SettingsState, config: &AppConfig) -> Self {
        let card_w = (w - 32.0).clamp(280.0, 840.0);
        let card_h = (h - 32.0).clamp(200.0, 620.0);
        let card =
            DipRect::new(((w - card_w) * 0.5).max(0.0), ((h - card_h) * 0.5).max(0.0), card_w, card_h);
        let side_w = match card_w {
            w if w >= 600.0 => 176.0,
            w if w >= 400.0 => 124.0,
            _ => 98.0,
        };
        let hovered = state.hovered.as_ref();

        let window = DipRect::new(0.0, 0.0, w, h);
        let mut frame = Panel { card: window, shapes: Vec::with_capacity(40) };
        frame.boxed(window, 0.0, Some(Ink::Backdrop), None);
        frame.boxed(card, 10.0, Some(Ink::Card), Some((Ink::Border, 1.0)));
        let line = DipRect::new(card.left + side_w, card.top + 1.0, 1.0, card.height() - 2.0);
        frame.boxed(line, 0.0, Some(Ink::Border), None);
        let title = DipRect::new(card.left + 20.0, card.top + 8.0, side_w - 24.0, 36.0);
        frame.text(title, "Settings", TextStyle::Title, Ink::Text);

        let mut fixed_hits = Vec::with_capacity(SettingsTab::ALL.len() + 1);
        // Low windows get flatter entries rather than losing the last ones.
        let pitch = ((card.height() - HEADER_H - 8.0) / SettingsTab::ALL.len() as f32).min(TAB_H + 3.0);
        for (i, tab) in SettingsTab::ALL.into_iter().enumerate() {
            let y = card.top + HEADER_H + i as f32 * pitch;
            let rect = DipRect::new(card.left + 10.0, y, side_w - 20.0, pitch - 3.0);
            let hit = SettingsHit::Tab(tab);
            let active = state.tab == tab;
            if active {
                frame.boxed(rect, 6.0, Some(Ink::Accent), None);
            } else if hovered == Some(&hit) {
                frame.boxed(rect, 6.0, Some(Ink::Hover), None);
            }
            let text = DipRect::new(rect.left + 10.0, rect.top, rect.width() - 12.0, rect.height());
            let ink = if active { Ink::Text } else { Ink::Muted };
            frame.text(text, tab.label(), TextStyle::Body, ink);
            fixed_hits.push((rect, hit));
        }

        let content = DipRect::new(
            card.left + side_w + 1.0,
            card.top + HEADER_H,
            card_w - side_w - 2.0,
            card_h - HEADER_H - 10.0,
        );
        let heading = DipRect::new(content.left + 20.0, card.top + 8.0, content.width() - 70.0, 36.0);
        frame.text(heading, state.tab.label(), TextStyle::Title, Ink::Text);
        let close = DipRect::new(card.right - 40.0, card.top + 12.0, 28.0, 28.0);
        if hovered == Some(&SettingsHit::Close) {
            frame.boxed(close, 5.0, Some(Ink::Hover), None);
        }
        frame.text(close, "✕", TextStyle::BodyCenter, Ink::Text);
        fixed_hits.push((close, SettingsHit::Close));

        let top = content.top - state.scroll_y_dip;
        let mut page = Page {
            panel: Panel { card: content, shapes: Vec::with_capacity(160) },
            hits: Vec::with_capacity(64),
            hovered,
            left: content.left + 20.0,
            width: content.width() - 40.0,
            y: top,
        };
        let list_top = page.fill(state, config);
        let max_scroll = (page.y - top + 6.0 - content.height()).max(0.0);
        if max_scroll > 0.0 {
            let h = content.height();
            let thumb = (h * h / (h + max_scroll)).max(24.0);
            let y = content.top + (h - thumb) * (state.scroll_y_dip / max_scroll).clamp(0.0, 1.0);
            let bar = DipRect::new(content.right - 8.0, y, 4.0, thumb);
            page.panel.boxed(bar, 2.0, Some(Ink::Border), None);
        }
        // Long pages are mostly out of sight.
        page.panel.shapes.retain(|shape| {
            let (Shape::Box { rect, .. }
            | Shape::Check { rect, .. }
            | Shape::Text { rect, .. }
            | Shape::Input { rect, .. }) = shape;
            rect.bottom >= content.top && rect.top <= content.bottom
        });
        Self {
            card,
            content,
            fixed_hits,
            hits: page.hits,
            max_scroll,
            list_top,
            panels: vec![frame, page.panel],
        }
    }

    pub fn hit(&self, x: f32, y: f32) -> Option<SettingsHit> {
        if !self.card.contains(x, y) {
            return Some(SettingsHit::Backdrop);
        }
        let find = |hits: &[(DipRect, SettingsHit)]| {
            hits.iter().find(|(rect, _)| rect.contains(x, y)).map(|(_, hit)| hit.clone())
        };
        find(&self.fixed_hits)
            .or_else(|| self.content.contains(x, y).then(|| find(&self.hits)).flatten())
    }
}

impl Page<'_> {
    /// Places the settings of the chosen category. Returns the top of the draggable list, if the
    /// category has one.
    fn fill(&mut self, state: &SettingsState, config: &AppConfig) -> f32 {
        use SettingsHit as Hit;
        let c = config;
        match state.tab {
            SettingsTab::General => {
                self.heading("Folder overview and library");
                self.note(
                    "The overview shows the folder of the current image. The library shows all folders \
                     you add to it, by folder, tag, date or camera. A hidden view's shortcut opens the \
                     other one.",
                );
                let views = [
                    ("Both", GridViews::Both),
                    ("Only overview", GridViews::OverviewOnly),
                    ("Only library", GridViews::LibraryOnly),
                ];
                self.choice(
                    "Offer",
                    views.map(|(l, v)| (l, c.grid_views == v, Hit::SetGridViews(v))).to_vec(),
                );
                if c.grid_views.has_library() {
                    let when = [
                        ("Always", RemoveButton::Always),
                        ("When pointed at", RemoveButton::Hover),
                        ("Never", RemoveButton::Off),
                    ];
                    let shown = c.library_remove_button;
                    self.choice(
                        "Library: ✕ to remove folders",
                        when.map(|(l, v)| (l, shown == v, Hit::SetRemoveButton(v))).to_vec(),
                    );
                    self.note("This is also in the right-click menu of a folder. The files stay where they are.");
                    self.switch(
                        c,
                        Switch::ClickDeselects,
                        "Library: click the chosen folder to show all photos",
                        "Off: only \"All photos\" does that",
                    );
                }
                let shorten = [
                    ("Middle", LongNames::Middle),
                    ("Start", LongNames::Start),
                    ("End", LongNames::End),
                    ("Each folder", LongNames::EachFolder),
                ];
                self.choice(
                    "Shorten long folder names and paths",
                    shorten.map(|(l, v)| (l, c.long_names == v, Hit::SetLongNames(v))).to_vec(),
                );
                self.note(match c.long_names {
                    LongNames::Middle => {
                        "Photos / … / Day 1: leaves out folders in between. Point at it to see all of it."
                    }
                    LongNames::Start => {
                        "… / Italy / Day 1: leaves out the outer folders. Point at it to see all of it."
                    }
                    LongNames::End => {
                        "Photos / 2026 / Ita…: leaves out what is at the end. Point at it to see all of it."
                    }
                    LongNames::EachFolder => {
                        "Pho…s / 2026 / Hol…aly / Day 1: shortens the long names. Point at it to see all of it."
                    }
                });
                let escape = [
                    ("One step back", EscapeKey::StepBack),
                    ("To the image", EscapeKey::ToImage),
                    ("Nothing", EscapeKey::Off),
                ];
                self.choice(
                    "Esc",
                    escape.map(|(l, v)| (l, c.escape_key == v, Hit::SetEscapeKey(v))).to_vec(),
                );
                self.note(
                    "One step back: out of fullscreen, then from an image to the view you opened it in. \
                     Esc always closes menus and clears the selection first.",
                );
                let videos = [
                    ("Hide", ShowVideos::Off),
                    ("In the library", ShowVideos::Library),
                    ("Also in the overview", ShowVideos::Everywhere),
                ];
                self.choice("Videos", videos.map(|(l, v)| (l, c.videos == v, Hit::SetVideos(v))).to_vec());
                self.note(
                    "Videos open in your video player. They never appear while you step through images.",
                );
                self.heading("Start");
                let effective = c.start_view_for(false);
                let views = [
                    ("Image", StartView::Image, true),
                    ("Folder overview", StartView::Overview, c.grid_views.has_overview()),
                    ("Library", StartView::Library, c.grid_views.has_library()),
                ];
                self.choice(
                    "Start with",
                    views
                        .into_iter()
                        .filter(|(.., offered)| *offered)
                        .map(|(l, v, _)| (l, effective == v, Hit::SetStartView(v)))
                        .collect(),
                );
                if effective != StartView::Image {
                    self.switch(
                        c,
                        Switch::StartViewForImages,
                        "Also when opening an image",
                        "Off: an image you double-click is always shown right away",
                    );
                }
                self.switch(
                    c,
                    Switch::SingleInstance,
                    "Use one window",
                    "Images you open next replace the one in the open window",
                );
                self.heading("Messages");
                self.switch(c, Switch::Toasts, "Show short messages at the bottom", "");
                self.heading("Default app");
                let register =
                    if cfg!(windows) { "Register and Open Default Apps" } else { "Register" };
                self.buttons(vec![
                    (register, false, Hit::RegisterDefaultApp),
                    ("Unregister", false, Hit::UnregisterDefaultApp),
                ]);
            }
            SettingsTab::Appearance => {
                self.heading("Interface");
                self.choice(
                    "Theme",
                    InterfaceTheme::ALL
                        .map(|t| (t.label(), c.interface_theme == t, Hit::SetTheme(t)))
                        .to_vec(),
                );
                self.heading("Background");
                let bg_view = state.bg_view;
                self.choice(
                    "For",
                    BackgroundView::ALL
                        .map(|v| (v.label(), bg_view == v, Hit::SetBgView(v)))
                        .to_vec(),
                );
                let own = c.view_background_override(bg_view);
                if bg_view != BackgroundView::Viewing {
                    self.choice(
                        "Use",
                        vec![("Same as viewing", own.is_none(), Hit::SetBgSameAsViewing(bg_view))],
                    );
                }
                self.swatches(
                    CanvasBackground::ALL
                        .map(|b| {
                            let rgba = match b {
                                CanvasBackground::Custom => c.custom_background_for(bg_view).rgba(),
                                CanvasBackground::Accent => c.accent_background_rgba(),
                                preset => preset.rgba(),
                            };
                            (b.label(), rgba, own == Some(b), Hit::SetBackground(b))
                        })
                        .to_vec(),
                );
                if own == Some(CanvasBackground::Custom) {
                    self.color_sliders(
                        ColorTarget::Background(bg_view),
                        c.custom_background_for(bg_view),
                    );
                }
                self.switch(c, Switch::Checkerboard, "Checkerboard behind transparent images", "");
                self.heading("Accent color");
                self.swatches(
                    AccentColor::ALL
                        .map(|a| {
                            let rgba = match a {
                                AccentColor::Custom => c.custom_accent.rgba(),
                                preset => preset.border_rgba(),
                            };
                            (a.label(), rgba, c.accent_color == a, Hit::SetAccent(a))
                        })
                        .to_vec(),
                );
                if c.accent_color == AccentColor::Custom {
                    self.color_sliders(ColorTarget::Accent, c.custom_accent);
                }
            }
            SettingsTab::Viewer => {
                self.heading("Browsing");
                self.switch(c, Switch::Loop, "Continue with the first image after the last", "");
                self.switch(c, Switch::AutoAdvance, "Go to the next image after rating", "");
                self.choice(
                    "Slideshow",
                    [2u32, 3, 5, 10]
                        .iter()
                        .zip(["2 s", "3 s", "5 s", "10 s"])
                        .map(|(s, label)| {
                            let ms = s * 1000;
                            (label, c.slideshow_interval_ms == ms, Hit::SetSlideshowInterval(ms))
                        })
                        .collect(),
                );
                self.heading("Mouse");
                let wheel = [
                    ("Zoom", WheelBehavior::Zoom),
                    ("Previous / next image", WheelBehavior::Navigate),
                ];
                self.choice(
                    "Wheel",
                    wheel.map(|(l, v)| (l, c.wheel_behavior == v, Hit::SetWheel(v))).to_vec(),
                );
                let double = [
                    ("Fullscreen", DoubleClickAction::ToggleFullscreen),
                    ("Fit / 100%", DoubleClickAction::ToggleZoomFit100),
                    ("Nothing", DoubleClickAction::None),
                ];
                self.choice(
                    "Double-click",
                    double
                        .map(|(l, v)| (l, c.double_click_action == v, Hit::SetDoubleClick(v)))
                        .to_vec(),
                );
                self.note("Ctrl and the wheel always zoom.");
                self.heading("Trackpad");
                self.switch(c, Switch::TrackpadPan, "Move the image with two fingers", "");
                let modifiers = [
                    TrackpadZoomModifier::Ctrl,
                    TrackpadZoomModifier::Alt,
                    TrackpadZoomModifier::Shift,
                ];
                self.choice(
                    "Zoom while holding",
                    modifiers
                        .map(|m| (m.label(), c.trackpad_zoom_modifier == m, Hit::SetTrackpadZoom(m)))
                        .to_vec(),
                );
            }
            SettingsTab::Grids => {
                self.heading("Gallery strip");
                self.switch(c, Switch::GalleryStrip, "Show the strip below the image", "");
                self.heading("File names");
                self.switch(c, Switch::GalleryNames, "In the gallery strip", "");
                if c.grid_views.has_overview() {
                    self.switch(c, Switch::OverviewNames, "In the folder overview", "");
                }
                if c.grid_views.has_library() {
                    self.switch(c, Switch::LibraryNames, "In the library", "");
                }
                self.heading("Sorted by date");
                let headings = [
                    ("Every day", DateHeadings::Day),
                    ("Every month", DateHeadings::Month),
                    ("None", DateHeadings::Off),
                ];
                self.choice(
                    "Date headings",
                    headings
                        .map(|(l, v)| (l, c.date_headings == v, Hit::SetDateHeadings(v)))
                        .to_vec(),
                );
                self.heading("On the thumbnails");
                self.switch(c, Switch::StarBadges, "Stars", "");
                self.switch(c, Switch::FlagDots, "Dots for flags and color labels", "");
                self.switch(c, Switch::AcceptedBorder, "Green border around accepted images", "");
                self.switch(c, Switch::DimRejected, "Dim rejected images", "");
                self.switch(c, Switch::FillThumbnails, "Crop thumbnails to fill their box", "");
                self.heading("Hide rejected photos");
                self.switch(
                    c,
                    Switch::HideRejectedViewing,
                    "While viewing",
                    "Hides 3 s after leaving a photo; undo from the message",
                );
                if c.grid_views.has_overview() {
                    self.switch(
                        c,
                        Switch::HideRejectedOverview,
                        "In the folder overview",
                        "Hides 3 s after the last rating",
                    );
                }
                if c.grid_views.has_library() {
                    self.switch(
                        c,
                        Switch::HideRejectedLibrary,
                        "In the library",
                        "Hides 3 s after the last rating",
                    );
                }
            }
            SettingsTab::Toolbar => {
                self.y += 6.0;
                self.switch(c, Switch::Toolbar, "Show the toolbar", "");
                self.heading("Buttons");
                self.checks(
                    ToolbarItem::ALL
                        .into_iter()
                        .filter(|item| match item {
                            ToolbarItem::Overview => c.grid_views.has_overview(),
                            ToolbarItem::Library => c.grid_views.has_library(),
                            _ => true,
                        })
                        .map(|item| {
                            let on = !c.hidden_toolbar_items.contains(&item);
                            (item.label(), on, Hit::ToolbarItem(item))
                        })
                        .collect(),
                );
                self.y += 6.0;
                self.buttons(vec![("Show All", false, Hit::ShowAllToolbarItems)]);
            }
            SettingsTab::ContextMenu => {
                self.y += 6.0;
                self.note(
                    "What the right-click menu contains. Entries that can't be used at the moment are \
                     left out by themselves. Everything here can also be done with the main menu, the \
                     toolbar or a shortcut.",
                );
                self.buttons(vec![
                    ("Default Selection", false, Hit::DefaultMenuItems),
                    ("Show All", false, Hit::ShowAllMenuItems),
                ]);
                for (name, items) in MENU_GROUPS {
                    self.heading(name);
                    self.checks(
                        items
                            .iter()
                            .map(|&item| {
                                let on = !c.hidden_menu_items.contains(&item);
                                (item.label(), on, Hit::MenuItem(item))
                            })
                            .collect(),
                    );
                }
            }
            SettingsTab::Titlebar => {
                self.y += 6.0;
                self.choice(
                    "Separator",
                    SEPARATORS
                        .iter()
                        .map(|&(s, l)| (l, c.titlebar_separator == s, Hit::SetSeparator(s)))
                        .collect(),
                );
                self.heading("Content");
                self.note("Click to show or hide, drag to reorder.");
                return self.titlebar_rows(state, c);
            }
            SettingsTab::Files => {
                self.heading("Ratings, labels and tags");
                self.switch(
                    c,
                    Switch::Sidecars,
                    "Use .xmp sidecar files",
                    "For formats that can't store them, like RAW, AVIF and HEIC",
                );
                self.switch(
                    c,
                    Switch::KeepFileDate,
                    "Keep the file date when rating",
                    "Otherwise a rated image counts as modified today",
                );
                self.heading("Rotated images");
                self.switch(
                    c,
                    Switch::AskRotations,
                    "Ask to save rotations before closing",
                    "Otherwise rotations that haven't been saved are dropped",
                );
                #[cfg(windows)]
                {
                    self.heading("File manager");
                    let managers = [
                        ("Automatic", FileManagerPreference::Auto),
                        ("RustyFiles", FileManagerPreference::RustyFiles),
                        ("Windows Explorer", FileManagerPreference::WindowsExplorer),
                    ];
                    self.choice(
                        "Reveal files in",
                        managers
                            .map(|(l, v)| (l, c.file_manager == v, Hit::SetFileManager(v)))
                            .to_vec(),
                    );
                    let path = if c.rustyfiles_path.is_empty() {
                        "RustyFiles: not found".to_string()
                    } else {
                        format!("RustyFiles: {}", c.rustyfiles_path)
                    };
                    self.note(&path);
                    self.buttons(vec![("Choose rustyfiles.exe…", false, Hit::PickRustyFilesPath)]);
                }
            }
            SettingsTab::Shortcuts => {
                self.y += 6.0;
                self.note("Click a shortcut, then press the new keys. Esc cancels.");
                self.y += 4.0;
                self.buttons(vec![("Reset All Shortcuts", false, Hit::ResetKeybinds)]);
                let clicks = [ExcludeClick::Alt, ExcludeClick::Ctrl, ExcludeClick::Shift, ExcludeClick::Middle];
                self.choice(
                    "Exclude with",
                    clicks.map(|v| (v.label(), c.exclude_click == v, Hit::SetExcludeClick(v))).to_vec(),
                );
                self.note("Shows everything but what you click: in Browse, the filter menu, and the folders of the library.");
                for group in Action::GROUPS {
                    self.heading(group);
                    for (&action, chord) in c.keybinds.iter().filter(|(a, _)| a.group() == group) {
                        let row = self.row(32.0);
                        let badge_w = (row.width() * 0.5).min(150.0);
                        self.card(row, None);
                        let label = DipRect::new(row.left + 12.0, row.top, row.width() - badge_w - 22.0, 32.0);
                        self.panel.text(label, action.label(), TextStyle::Body, Ink::Text);
                        let badge = DipRect::new(row.right - badge_w - 4.0, row.top + 3.0, badge_w, 26.0);
                        let capturing = state.capturing_action == Some(action);
                        let text =
                            if capturing { "Press keys…".to_string() } else { chord.display() };
                        self.button_at(badge, &text, capturing, Hit::CaptureKeybind(action));
                        self.y += 32.0 + ROW_GAP;
                    }
                }
            }
            SettingsTab::Backup => {
                self.heading("Settings file");
                self.note("All settings including shortcuts and library folders, as a JSON file.");
                self.y += 4.0;
                self.buttons(vec![
                    ("Export…", false, Hit::ExportConfig),
                    ("Import…", false, Hit::ImportConfig),
                ]);
                self.heading("Reset");
                self.note("The folders of the library and your tags are kept.");
                self.y += 4.0;
                let label =
                    if state.confirm_reset { "Click Again to Reset" } else { "Reset All Settings" };
                self.buttons(vec![(label, state.confirm_reset, Hit::ResetAll)]);
            }
        }
        self.y
    }

    fn titlebar_rows(&mut self, state: &SettingsState, config: &AppConfig) -> f32 {
        let top = self.y;
        let shown = |field: TitlebarField| config.titlebar_fields.contains(&field);
        let dragged = match state.drag {
            Some(SettingsDrag::TitlebarRow { field, from, y, insert, moved: true, .. }) => {
                Some((field, from, y, insert))
            }
            _ => None,
        };
        for (index, &field) in config.titlebar_field_order.iter().enumerate() {
            let row = self.row(ROW_H);
            let hit = SettingsHit::TitlebarRow { field, index };
            if dragged.is_some_and(|(_, from, ..)| from == index) {
                self.panel.boxed(row, 6.0, None, Some((Ink::Border, 1.0)));
            } else {
                self.card(row, Some(&hit));
                self.titlebar_row(row, field, shown(field));
            }
            self.hits.push((row, hit));
            self.y += DRAG_PITCH;
        }
        if let Some((field, _, y, insert)) = dragged {
            let line_y = top + insert as f32 * DRAG_PITCH - ROW_GAP * 0.5 - 1.0;
            let line = DipRect::new(self.left, line_y, self.width, 2.0);
            self.panel.boxed(line, 1.0, Some(Ink::AccentBorder), None);
            let ghost = DipRect::new(self.left + 3.0, y - ROW_H * 0.5, self.width - 6.0, ROW_H);
            self.panel.boxed(ghost, 6.0, Some(Ink::Card), Some((Ink::AccentBorder, 1.2)));
            self.titlebar_row(ghost, field, shown(field));
        }
        top
    }

    fn titlebar_row(&mut self, row: DipRect, field: TitlebarField, shown: bool) {
        let cy = (row.top + row.bottom) * 0.5;
        for dx in [0.0, 4.5] {
            for dy in [-4.5, 0.0, 4.5] {
                self.panel.dot(row.left + 12.0 + dx, cy + dy, 1.2, Ink::Muted, true);
            }
        }
        self.panel.checkbox(DipRect::new(row.left + 30.0, cy - 7.0, 14.0, 14.0), shown);
        let text = DipRect::new(row.left + 54.0, row.top, row.width() - 60.0, row.height());
        let ink = if shown { Ink::Text } else { Ink::Muted };
        self.panel.text(text, field.label(), TextStyle::Body, ink);
    }
}

impl AppCore {
    pub fn settings_view(&self, w: f32, h: f32) -> SettingsView {
        SettingsView::new(w, h, &self.settings, &self.config)
    }

    /// Opens or closes the dialog. It remembers the category.
    pub fn toggle_settings(&mut self) {
        self.settings_cancel_drag();
        let open = !self.settings.open;
        let bg_view = if open { self.active_view() } else { self.settings.bg_view };
        self.settings = SettingsState {
            open,
            tab: self.settings.tab,
            bg_view,
            ..SettingsState::default()
        };
    }

    pub fn settings_scroll_by(&mut self, w: f32, h: f32, delta: f32) {
        let max = self.settings_view(w, h).max_scroll;
        self.settings.scroll_y_dip = (self.settings.scroll_y_dip + delta).clamp(0.0, max);
    }

    /// Mouse button pressed anywhere while the dialog is open.
    pub fn settings_press(&mut self, w: f32, h: f32, x: f32, y: f32) -> SettingsOutcome {
        match self.settings_view(w, h).hit(x, y) {
            Some(hit) => self.apply_settings_hit(hit, x, y),
            None => {
                self.settings.confirm_reset = false;
                SettingsOutcome::default()
            }
        }
    }

    /// Returns whether to redraw.
    pub fn settings_mouse_move(&mut self, w: f32, h: f32, x: f32, y: f32) -> bool {
        match self.settings.drag {
            Some(SettingsDrag::Color { target, part, track }) => {
                self.set_color_part(target, part, track, x);
                true
            }
            Some(SettingsDrag::TitlebarRow { field, from, start_y, insert, moved, .. }) => {
                let moved = moved || (y - start_y).abs() > 5.0;
                let mut insert = insert;
                if moved {
                    let content = self.settings_view(w, h).content;
                    if y < content.top + 24.0 {
                        self.settings_scroll_by(w, h, -10.0);
                    } else if y > content.bottom - 24.0 {
                        self.settings_scroll_by(w, h, 10.0);
                    }
                    let rows = (y - self.settings_view(w, h).list_top) / DRAG_PITCH;
                    insert = (rows.round().max(0.0) as usize).min(TitlebarField::all().len());
                }
                self.settings.drag =
                    Some(SettingsDrag::TitlebarRow { field, from, start_y, y, insert, moved });
                moved
            }
            None => {
                let hit = self.settings_view(w, h).hit(x, y);
                let changed = self.settings.hovered != hit;
                self.settings.hovered = hit;
                changed
            }
        }
    }

    /// Mouse button released. `None` if nothing was dragged, else whether the title changed.
    pub fn settings_release(&mut self) -> Option<bool> {
        let title_changed = match self.settings.drag.take()? {
            SettingsDrag::Color { .. } => false,
            SettingsDrag::TitlebarRow { from, insert, moved: true, .. } => {
                if !self.config.move_titlebar_field(from, insert) {
                    return Some(false);
                }
                true
            }
            SettingsDrag::TitlebarRow { field, .. } => {
                self.config.toggle_titlebar_field(field);
                true
            }
        };
        self.save_config();
        Some(title_changed)
    }

    /// The mouse was taken away. A row returns to its place, a colour stays as it is.
    pub fn settings_cancel_drag(&mut self) -> bool {
        let drag = self.settings.drag.take();
        if matches!(drag, Some(SettingsDrag::Color { .. })) {
            self.save_config();
        }
        drag.is_some()
    }

    fn set_color_part(&mut self, target: ColorTarget, part: ColorPart, track: DipRect, x: f32) {
        let value = (x - track.left) / track.width().max(1.0);
        let color = target.color(&mut self.config);
        *color = color.with_part(part, value);
    }

    fn apply_settings_hit(&mut self, hit: SettingsHit, x: f32, y: f32) -> SettingsOutcome {
        let mut out = SettingsOutcome::default();
        if !matches!(hit, SettingsHit::CaptureKeybind(_)) {
            self.settings.capturing_action = None;
        }
        let confirmed = std::mem::take(&mut self.settings.confirm_reset);
        let config = &mut self.config;
        match hit {
            SettingsHit::Backdrop | SettingsHit::Close => {
                self.toggle_settings();
                return out;
            }
            SettingsHit::Tab(tab) => {
                self.settings.tab = tab;
                self.settings.scroll_y_dip = 0.0;
                return out;
            }
            SettingsHit::Switch(switch) => {
                switch.set(config, !switch.is_on(config));
                match switch {
                    Switch::SingleInstance => out.sync_single_instance = true,
                    Switch::GalleryStrip => {
                        out.refit = true;
                        out.sync_gallery = true;
                        out.update_title = true;
                    }
                    Switch::Toolbar => {
                        out.refit = true;
                        out.relayout_overview = true;
                        out.update_title = true;
                    }
                    Switch::Loop => out.reschedule_prefetch = true,
                    Switch::HideRejectedViewing
                    | Switch::HideRejectedOverview
                    | Switch::HideRejectedLibrary => {
                        self.rejected_hide_setting_changed();
                        out.rebuild_filter = true;
                        out.relayout_overview = true;
                        out.update_title = true;
                    }
                    Switch::Toasts if !config.show_toasts => self.toast = None,
                    _ => {}
                }
            }
            SettingsHit::SetGridViews(views) => config.grid_views = views,
            SettingsHit::SetStartView(view) => config.start_view = view,
            SettingsHit::SetRemoveButton(when) => config.library_remove_button = when,
            SettingsHit::SetLongNames(how) => config.long_names = how,
            SettingsHit::SetEscapeKey(escape) => config.escape_key = escape,
            SettingsHit::SetExcludeClick(click) => config.exclude_click = click,
            SettingsHit::SetDateHeadings(headings) => {
                config.date_headings = headings;
                self.folder_index.follow_config(&self.config);
                self.resort_shown();
                out.relayout_overview = true;
            }
            SettingsHit::SetVideos(videos) => {
                config.videos = videos;
                self.sync_library_folders();
                out.rescan_folder = self.library.is_none();
            }
            SettingsHit::SetTheme(theme) => config.interface_theme = theme,
            SettingsHit::SetBgView(view) => {
                self.settings.bg_view = view;
                return out;
            }
            SettingsHit::SetBgSameAsViewing(view) => match view {
                BackgroundView::Viewing => {}
                BackgroundView::Overview => config.overview_background = None,
                BackgroundView::Library => config.library_background = None,
            },
            SettingsHit::SetBackground(background) => {
                let view = self.settings.bg_view;
                // The custom colour starts out as the one shown so far.
                if background == CanvasBackground::Custom
                    && config.view_background_override(view) != Some(CanvasBackground::Custom)
                {
                    let [r, g, b, _] = config.background_rgba(view);
                    *config.custom_background_mut(view) = CustomColor::from_rgb([r, g, b]);
                }
                match view {
                    BackgroundView::Viewing => config.canvas_background = background,
                    BackgroundView::Overview => config.overview_background = Some(background),
                    BackgroundView::Library => config.library_background = Some(background),
                }
            }
            SettingsHit::SetAccent(accent) => {
                if accent == AccentColor::Custom && config.accent_color != AccentColor::Custom {
                    let [r, g, b, _] = config.accent_color.border_rgba();
                    config.custom_accent = CustomColor::from_rgb([r, g, b]);
                }
                config.accent_color = accent;
            }
            SettingsHit::ColorSlider { target, part, track } => {
                self.set_color_part(target, part, track, x);
                self.settings.drag = Some(SettingsDrag::Color { target, part, track });
                out.capture_mouse = true;
                // Saved when the button is released.
                return out;
            }
            SettingsHit::ToolbarItem(item) => toggle_in(&mut config.hidden_toolbar_items, item),
            SettingsHit::ShowAllToolbarItems => config.hidden_toolbar_items.clear(),
            SettingsHit::MenuItem(item) => toggle_in(&mut config.hidden_menu_items, item),
            SettingsHit::ShowAllMenuItems => config.hidden_menu_items.clear(),
            SettingsHit::DefaultMenuItems => config.hidden_menu_items = HIDDEN_BY_DEFAULT.to_vec(),
            SettingsHit::SetDoubleClick(action) => config.double_click_action = action,
            SettingsHit::SetWheel(behavior) => config.wheel_behavior = behavior,
            SettingsHit::SetTrackpadZoom(modifier) => config.trackpad_zoom_modifier = modifier,
            SettingsHit::SetSlideshowInterval(ms) => {
                config.slideshow_interval_ms = ms;
                out.update_slideshow_timer = true;
            }
            SettingsHit::SetFileManager(manager) => config.file_manager = manager,
            SettingsHit::TitlebarRow { field, index } => {
                self.settings.drag = Some(SettingsDrag::TitlebarRow {
                    field,
                    from: index,
                    start_y: y,
                    y,
                    insert: index,
                    moved: false,
                });
                out.capture_mouse = true;
                return out;
            }
            SettingsHit::SetSeparator(separator) => {
                config.titlebar_separator = separator.to_string();
                out.update_title = true;
            }
            SettingsHit::CaptureKeybind(action) => {
                let capturing = self.settings.capturing_action == Some(action);
                self.settings.capturing_action = (!capturing).then_some(action);
                return out;
            }
            SettingsHit::ResetKeybinds => {
                config.reset_keybinds();
                out.toast = Some("Shortcuts reset");
            }
            SettingsHit::ResetAll if !confirmed => {
                self.settings.confirm_reset = true;
                return out;
            }
            SettingsHit::ResetAll => {
                let defaults = AppConfig {
                    library_folders: std::mem::take(&mut config.library_folders),
                    library_hidden_folders: std::mem::take(&mut config.library_hidden_folders),
                    recent_tags: std::mem::take(&mut config.recent_tags),
                    ..AppConfig::default()
                };
                out.rescan_folder = self.replace_config(defaults);
                out.sync_single_instance = true;
                out.refit = true;
                out.sync_gallery = true;
                out.relayout_overview = true;
                out.rebuild_filter = true;
                out.update_slideshow_timer = true;
                out.update_title = true;
                out.toast = Some("All settings reset");
            }
            platform @ (SettingsHit::PickRustyFilesPath
            | SettingsHit::RegisterDefaultApp
            | SettingsHit::UnregisterDefaultApp
            | SettingsHit::ExportConfig
            | SettingsHit::ImportConfig) => {
                out.platform_hit = Some(platform);
                return out;
            }
        }
        self.save_config();
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::metadata::RecentSelfWrite;

    fn core() -> AppCore {
        let mut core = AppCore::new(AppConfig::default(), RecentSelfWrite::default(), None, false);
        core.toggle_settings();
        core
    }

    fn overlaps(a: DipRect, b: DipRect) -> bool {
        let i = a.intersection(b);
        i.width() > 0.5 && i.height() > 0.5
    }

    fn click(core: &mut AppCore, w: f32, h: f32, wanted: &SettingsHit) -> SettingsOutcome {
        let view = core.settings_view(w, h);
        let (rect, _) = view
            .fixed_hits
            .iter()
            .chain(&view.hits)
            .find(|(_, hit)| hit == wanted)
            .unwrap_or_else(|| panic!("{wanted:?} not found"))
            .clone();
        // Scroll it into view first, like a user has to.
        if !view.fixed_hits.iter().any(|(_, hit)| hit == wanted) && !view.content.contains(rect.left + 2.0, rect.top + 2.0) {
            core.settings_scroll_by(w, h, rect.top - view.content.top - 10.0);
            return click(core, w, h, wanted);
        }
        core.settings_press(w, h, rect.left + 2.0, rect.top + 2.0)
    }

    #[test]
    fn controls_of_every_category_stay_apart_in_every_window_size() {
        for (w, h) in [(1280.0, 800.0), (700.0, 500.0), (400.0, 300.0), (320.0, 240.0)] {
            for tab in SettingsTab::ALL {
                let mut core = core();
                core.settings.tab = tab;
                core.config.canvas_background = CanvasBackground::Custom;
                core.config.accent_color = AccentColor::Custom;
                core.config.start_view = StartView::Library;
                if tab == SettingsTab::Appearance {
                    core.settings.bg_view = BackgroundView::Overview;
                    core.config.overview_background = Some(CanvasBackground::Custom);
                }
                let view = core.settings_view(w, h);
                for (i, (a, hit)) in view.hits.iter().enumerate() {
                    assert!(a.left >= view.content.left, "{hit:?} {w}");
                    assert!(a.right <= view.content.right + 1.0, "{hit:?} {w}");
                    for (b, other) in &view.hits[i + 1..] {
                        assert!(!overlaps(*a, *b), "{hit:?} and {other:?} at {w}×{h}");
                    }
                }
                for (i, (a, hit)) in view.fixed_hits.iter().enumerate() {
                    assert!(a.bottom <= view.card.bottom, "{hit:?} {h}");
                    for (b, other) in &view.fixed_hits[i + 1..] {
                        assert!(!overlaps(*a, *b), "{hit:?} and {other:?} at {w}×{h}");
                    }
                }
            }
        }
    }

    #[test]
    fn nothing_scrolled_out_of_sight_can_be_clicked() {
        let mut core = core();
        core.settings.tab = SettingsTab::Shortcuts;
        core.settings_scroll_by(900.0, 600.0, 300.0);
        let view = core.settings_view(900.0, 600.0);
        assert!(view.max_scroll > 300.0);
        for (rect, _) in view.hits.iter().filter(|(r, _)| r.bottom < view.content.top) {
            let hit = view.hit((rect.left + rect.right) * 0.5, (rect.top + rect.bottom) * 0.5);
            assert!(!matches!(hit, Some(SettingsHit::CaptureKeybind(_))));
        }
    }

    #[test]
    fn switches_change_what_they_say() {
        let all = [
            (SettingsTab::General, vec![Switch::SingleInstance, Switch::Toasts]),
            (SettingsTab::Appearance, vec![Switch::Checkerboard]),
            (SettingsTab::Viewer, vec![Switch::Loop, Switch::AutoAdvance, Switch::TrackpadPan]),
            (
                SettingsTab::Grids,
                vec![
                    Switch::GalleryStrip,
                    Switch::GalleryNames,
                    Switch::OverviewNames,
                    Switch::LibraryNames,
                    Switch::FillThumbnails,
                    Switch::AcceptedBorder,
                    Switch::DimRejected,
                    Switch::HideRejectedViewing,
                    Switch::HideRejectedOverview,
                    Switch::HideRejectedLibrary,
                    Switch::FlagDots,
                    Switch::StarBadges,
                ],
            ),
            (SettingsTab::Toolbar, vec![Switch::Toolbar]),
            (SettingsTab::Files, vec![Switch::Sidecars, Switch::KeepFileDate, Switch::AskRotations]),
        ];
        for (tab, switches) in all {
            for switch in switches {
                let mut core = core();
                click(&mut core, 900.0, 600.0, &SettingsHit::Tab(tab));
                let before = switch.is_on(&core.config);
                click(&mut core, 900.0, 600.0, &SettingsHit::Switch(switch));
                assert_ne!(switch.is_on(&core.config), before, "{switch:?}");
            }
        }
    }

    #[test]
    fn file_names_are_separate_for_each_view() {
        let mut core = core();
        core.config.gallery_filenames = false;
        assert!(!core.config.grid_filenames(false) && !core.config.grid_filenames(true));
        Switch::LibraryNames.set(&mut core.config, true);
        assert!(!core.config.grid_filenames(false) && core.config.grid_filenames(true));
        Switch::GalleryNames.set(&mut core.config, true);
        assert!(!core.config.grid_filenames(false), "changing the strip changed the overview");
    }

    #[test]
    fn color_slider_follows_the_mouse_until_released() {
        let mut core = core();
        core.settings.tab = SettingsTab::Appearance;
        core.config.canvas_background = CanvasBackground::Custom;
        core.config.custom_background = CustomColor::new(0, 50, 50);
        let view = core.settings_view(900.0, 700.0);
        let track = view
            .hits
            .iter()
            .find_map(|(_, hit)| match hit {
                SettingsHit::ColorSlider { part: ColorPart::Hue, track, .. } => Some(*track),
                _ => None,
            })
            .unwrap();
        let out = core.settings_press(900.0, 700.0, track.left + track.width() * 0.5, track.top + 2.0);
        assert!(out.capture_mouse);
        assert_eq!(core.config.custom_background.hue, 180);
        assert!(core.settings_mouse_move(900.0, 700.0, track.right + 500.0, 0.0));
        assert_eq!(core.config.custom_background.hue, 360);
        assert_eq!(core.settings_release(), Some(false));
        core.settings_mouse_move(900.0, 700.0, track.left, track.top);
        assert_eq!(core.config.custom_background.hue, 360);
    }

    #[test]
    fn per_view_background_overrides_and_reverts() {
        let mut core = core();
        core.settings.tab = SettingsTab::Appearance;
        core.config.canvas_background = CanvasBackground::Custom;
        core.config.custom_background = CustomColor::new(120, 40, 20);
        click(&mut core, 900.0, 700.0, &SettingsHit::SetBgView(BackgroundView::Overview));
        assert_eq!(core.config.overview_background, None);
        // Switching to Custom seeds from Viewing's resolved color.
        click(&mut core, 900.0, 700.0, &SettingsHit::SetBackground(CanvasBackground::Custom));
        assert_eq!(core.config.overview_background, Some(CanvasBackground::Custom));
        assert_eq!(core.config.overview_custom_background, CustomColor::new(120, 40, 20));
        // Revert to same as viewing.
        click(&mut core, 900.0, 700.0, &SettingsHit::SetBgSameAsViewing(BackgroundView::Overview));
        assert_eq!(core.config.overview_background, None);
        assert_eq!(
            core.config.resolved_background(BackgroundView::Overview),
            (CanvasBackground::Custom, CustomColor::new(120, 40, 20))
        );
        // Accent background tracks the accent colour.
        core.config.accent_color = AccentColor::Emerald;
        click(&mut core, 900.0, 700.0, &SettingsHit::SetBackground(CanvasBackground::Accent));
        assert_eq!(
            core.config.background_rgba(BackgroundView::Overview),
            CanvasBackground::accent_rgba(AccentColor::Emerald.border_rgba())
        );
    }

    #[test]
    fn title_bar_rows_toggle_and_reorder() {
        let mut core = core();
        core.settings.tab = SettingsTab::Titlebar;
        let order = core.config.titlebar_field_order.clone();
        let row = |i: usize| SettingsHit::TitlebarRow { field: order[i], index: i };
        click(&mut core, 900.0, 700.0, &row(1));
        assert_eq!(core.settings_release(), Some(true));
        assert!(!core.config.titlebar_fields.contains(&order[1]));

        click(&mut core, 900.0, 700.0, &row(0));
        let top = core.settings_view(900.0, 700.0).list_top;
        core.settings_mouse_move(900.0, 700.0, 500.0, top + DRAG_PITCH * 3.0);
        assert_eq!(core.settings_release(), Some(true));
        assert_eq!(core.config.titlebar_field_order[2], order[0]);
    }

    #[test]
    fn resetting_asks_first_and_keeps_the_library() {
        let mut core = core();
        core.settings.tab = SettingsTab::Backup;
        core.config.library_folders = vec!["/photos".into()];
        core.config.recent_tags = vec!["owl".into()];
        core.config.show_toasts = false;
        core.config.videos = ShowVideos::Everywhere;
        click(&mut core, 900.0, 600.0, &SettingsHit::ResetAll);
        assert!(!core.config.show_toasts, "reset without asking");
        let out = click(&mut core, 900.0, 600.0, &SettingsHit::ResetAll);
        assert!(core.config.show_toasts);
        assert!(out.rescan_folder, "the folder still lists the videos");
        assert_eq!(core.config.library_folders.len(), 1);
        assert_eq!(core.config.recent_tags, ["owl"]);

        core.config.show_toasts = false;
        click(&mut core, 900.0, 600.0, &SettingsHit::ResetAll);
        click(&mut core, 900.0, 600.0, &SettingsHit::Tab(SettingsTab::General));
        click(&mut core, 900.0, 600.0, &SettingsHit::Tab(SettingsTab::Backup));
        click(&mut core, 900.0, 600.0, &SettingsHit::ResetAll);
        assert!(!core.config.show_toasts, "the first click was remembered too long");
    }

    #[test]
    fn a_hidden_view_is_not_offered_for_starting() {
        let mut config = AppConfig { start_view: StartView::Library, ..AppConfig::default() };
        assert_eq!(config.start_view_for(false), StartView::Library);
        assert_eq!(config.start_view_for(true), StartView::Image);
        config.start_view_for_images = true;
        assert_eq!(config.start_view_for(true), StartView::Library);
        config.grid_views = GridViews::OverviewOnly;
        assert_eq!(config.start_view_for(false), StartView::Overview);
    }
}

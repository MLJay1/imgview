//! All colours of the interface, worked out from the interface theme, the canvas background and
//! the accent colour. Both renderers only use what is in `Theme`.

use crate::core::config::{AccentColor, AppConfig, BackgroundView, CanvasBackground};
use crate::core::paint::Ink;
use serde::{Deserialize, Serialize};

pub type Rgba = [f32; 4];

/// A colour picked by the user. Kept as hue, saturation and lightness, because the sliders would
/// otherwise jump when a colour has no saturation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomColor {
    /// 0 to 360.
    pub hue: u16,
    /// 0 to 100.
    pub saturation: u8,
    /// 0 to 100.
    pub lightness: u8,
}

/// One slider of a custom colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorPart {
    Hue,
    Saturation,
    Lightness,
}

impl ColorPart {
    pub const ALL: [Self; 3] = [Self::Hue, Self::Saturation, Self::Lightness];

    pub fn label(self) -> &'static str {
        match self {
            Self::Hue => "Hue",
            Self::Saturation => "Saturation",
            Self::Lightness => "Brightness",
        }
    }
}

impl CustomColor {
    pub const fn new(hue: u16, saturation: u8, lightness: u8) -> Self {
        Self { hue, saturation, lightness }
    }

    pub fn from_rgb([r, g, b]: [f32; 3]) -> Self {
        let (max, min) = (r.max(g).max(b), r.min(g).min(b));
        let (l, d) = ((max + min) * 0.5, max - min);
        let s = if d <= 0.0 { 0.0 } else { d / (1.0 - (2.0 * l - 1.0).abs()).max(0.001) };
        let sector = if d <= 0.0 {
            0.0
        } else if max == r {
            ((g - b) / d).rem_euclid(6.0)
        } else if max == g {
            (b - r) / d + 2.0
        } else {
            (r - g) / d + 4.0
        };
        let percent = |v: f32| (v * 100.0).round().clamp(0.0, 100.0) as u8;
        Self::new((sector * 60.0).round() as u16, percent(s), percent(l))
    }

    /// Position of a slider, 0 to 1.
    pub fn part(self, part: ColorPart) -> f32 {
        match part {
            ColorPart::Hue => f32::from(self.hue.min(360)) / 360.0,
            ColorPart::Saturation => f32::from(self.saturation.min(100)) / 100.0,
            ColorPart::Lightness => f32::from(self.lightness.min(100)) / 100.0,
        }
    }

    pub fn with_part(mut self, part: ColorPart, value: f32) -> Self {
        let value = value.clamp(0.0, 1.0);
        match part {
            ColorPart::Hue => self.hue = (value * 360.0).round() as u16,
            ColorPart::Saturation => self.saturation = (value * 100.0).round() as u8,
            ColorPart::Lightness => self.lightness = (value * 100.0).round() as u8,
        }
        self
    }

    pub fn rgba(self) -> Rgba {
        let (s, l) = (self.part(ColorPart::Saturation), self.part(ColorPart::Lightness));
        let a = s * l.min(1.0 - l);
        let channel = |n: f32| {
            let k = (n + f32::from(self.hue.min(360)) / 30.0) % 12.0;
            l - a * (k - 3.0).min(9.0 - k).clamp(-1.0, 1.0)
        };
        [channel(0.0), channel(8.0), channel(4.0), 1.0]
    }
}

/// Look of toolbars, panels and dialogs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum InterfaceTheme {
    #[default]
    Dark,
    Black,
    Gray,
    Light,
    /// Built around the canvas background.
    MatchBackground,
}

impl InterfaceTheme {
    pub const ALL: [Self; 5] =
        [Self::Dark, Self::Black, Self::Gray, Self::Light, Self::MatchBackground];

    pub fn label(self) -> &'static str {
        match self {
            Self::Dark => "Dark",
            Self::Black => "Black",
            Self::Gray => "Gray",
            Self::Light => "Light",
            Self::MatchBackground => "Background",
        }
    }
}

const WHITE: Rgba = [1.0, 1.0, 1.0, 1.0];
const BLACK: Rgba = [0.0, 0.0, 0.0, 1.0];
/// What small text needs at least (WCAG AA).
const READABLE: f32 = 4.5;
/// Enough for icons, dots and outlines.
const VISIBLE: f32 = 3.0;

fn mix(a: Rgba, b: Rgba, t: f32) -> Rgba {
    std::array::from_fn(|i| if i == 3 { a[3] } else { a[i] + (b[i] - a[i]) * t })
}

/// `top` drawn onto the opaque colour `below`.
fn over(top: Rgba, below: Rgba) -> Rgba {
    mix(below, top, top[3])
}

fn luminance(c: Rgba) -> f32 {
    let lin = |v: f32| if v <= 0.040_45 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) };
    0.2126 * lin(c[0]) + 0.7152 * lin(c[1]) + 0.0722 * lin(c[2])
}

pub fn contrast(a: Rgba, b: Rgba) -> f32 {
    let (a, b) = (luminance(a) + 0.05, luminance(b) + 0.05);
    a.max(b) / a.min(b)
}

/// `color`, moved towards black or white only as far as it takes to stand out from `background`.
fn legible(color: Rgba, background: Rgba, wanted: f32) -> Rgba {
    if contrast(color, background) >= wanted {
        return color;
    }
    let target =
        if contrast(WHITE, background) >= contrast(BLACK, background) { WHITE } else { BLACK };
    (1..=10)
        .map(|step| mix(color, target, step as f32 / 10.0))
        .find(|&c| contrast(c, background) >= wanted)
        .unwrap_or(mix(color, target, 1.0))
}

/// `color`, moved towards `ink` until it can be read on all of `backgrounds`.
fn readable_on(color: Rgba, ink: Rgba, backgrounds: &[Rgba]) -> Rgba {
    (0..=10)
        .map(|step| mix(color, ink, step as f32 / 10.0))
        .find(|&c| backgrounds.iter().all(|&b| contrast(c, b) >= READABLE))
        .unwrap_or(ink)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Theme {
    pub is_light: bool,
    /// Title bar of the window; the system's dark one if `None`.
    pub title_bar: Option<Rgba>,
    pub canvas: Rgba,
    /// Text directly on the canvas.
    pub canvas_muted: Rgba,
    /// Toolbar, gallery strip and the bar of the overview.
    pub bar: Rgba,
    pub border: Rgba,
    pub text: Rgba,
    pub muted: Rgba,
    pub icon: Rgba,
    pub dim: Rgba,
    pub hover: Rgba,
    pub accent_fill: Rgba,
    pub accent_border: Rgba,
    pub backdrop: Rgba,
    pub card: Rgba,
    pub pill: Rgba,
    pub toast: Rgba,
    pub green: Rgba,
    pub red: Rgba,
    pub gold: Rgba,
    /// Marks on top of a thumbnail; the same in every theme, as they never touch the interface.
    pub badge: Rgba,
    pub badge_edge: Rgba,
    pub badge_star: Rgba,
    /// Something light on the accent colour, like the knob of a switch.
    pub knob: Rgba,
    /// File name on a selected card.
    pub on_accent: Rgba,
    /// File name on a card the mouse is on.
    pub on_hover: Rgba,
}

impl Theme {
    pub fn new(config: &AppConfig, view: BackgroundView) -> Self {
        let canvas = config.background_rgba(view);
        let (fill, accent) = match config.accent_color {
            AccentColor::Custom => {
                let c = config.custom_accent.rgba();
                (AccentColor::fill_for(c), c)
            }
            preset => (preset.fill_rgba(), preset.border_rgba()),
        };
        let mut t = Self {
            is_light: false,
            title_bar: None,
            canvas,
            canvas_muted: BLACK,
            bar: [0.145, 0.148, 0.168, 1.0],
            border: [0.225, 0.230, 0.260, 1.0],
            text: [0.90, 0.92, 0.95, 1.0],
            muted: [0.62, 0.65, 0.70, 1.0],
            icon: [0.86, 0.88, 0.92, 1.0],
            dim: [0.42, 0.44, 0.49, 1.0],
            hover: [0.24, 0.25, 0.29, 1.0],
            accent_fill: fill,
            accent_border: accent,
            backdrop: [0.0, 0.0, 0.0, 0.52],
            card: [0.155, 0.158, 0.180, 1.0],
            pill: [0.20, 0.21, 0.24, 1.0],
            toast: [0.12, 0.13, 0.15, 0.94],
            green: [0.20, 0.78, 0.46, 0.95],
            red: [0.90, 0.30, 0.32, 0.95],
            gold: [0.98, 0.78, 0.22, 0.95],
            badge: [0.06, 0.06, 0.08, 0.80],
            badge_edge: [0.62, 0.65, 0.70, 1.0],
            badge_star: [0.98, 0.78, 0.22, 0.95],
            knob: [0.97, 0.98, 1.0, 1.0],
            on_accent: BLACK,
            on_hover: BLACK,
        };
        let base = match config.interface_theme {
            InterfaceTheme::Dark => None,
            InterfaceTheme::Black => Some([0.03, 0.03, 0.035, 1.0]),
            InterfaceTheme::Gray => Some([0.27, 0.27, 0.28, 1.0]),
            InterfaceTheme::Light => Some([0.945, 0.95, 0.96, 1.0]),
            InterfaceTheme::MatchBackground => Some(canvas),
        };
        if let Some(base) = base {
            t.build_around(base);
        }
        t.canvas_muted = legible(t.muted, canvas, READABLE);
        t.on_hover = legible(t.muted, t.hover, READABLE);
        // Selected cards lie on the strip or on the canvas; both have to work.
        let on_strip = legible(t.text, over(t.accent_fill, t.bar), READABLE);
        t.on_accent = legible(on_strip, over(t.accent_fill, canvas), READABLE);
        t
    }

    /// Replaces the surfaces with shades of `base`, and everything on them with what is readable.
    fn build_around(&mut self, base: Rgba) {
        self.is_light = contrast(BLACK, base) > contrast(WHITE, base);
        let (ink, paper) = if self.is_light { (BLACK, WHITE) } else { (WHITE, BLACK) };
        // Middle colours leave little contrast, so buttons must not come closer to the text.
        let raised = if contrast(ink, base) > 7.0 { ink } else { paper };
        self.bar = base;
        self.title_bar = Some(base);
        self.card = if self.is_light { mix(base, WHITE, 0.45) } else { mix(base, raised, 0.02) };
        self.pill = mix(base, raised, 0.055);
        self.hover = mix(base, raised, 0.11);
        self.border = mix(base, ink, 0.17);
        self.toast = mix(base, if self.is_light { WHITE } else { BLACK }, 0.25);
        self.toast[3] = 0.96;
        if self.is_light {
            self.text = [0.09, 0.10, 0.12, 1.0];
            self.icon = [0.16, 0.17, 0.20, 1.0];
            self.muted = [0.36, 0.38, 0.42, 1.0];
            // Dark text has to stay readable on it.
            self.accent_fill = mix(self.card, self.accent_border, 0.34);
            self.backdrop = [0.0, 0.0, 0.0, 0.36];
        }
        let below = [self.bar, self.card, self.pill, self.hover];
        self.text = readable_on(self.text, ink, &below);
        self.icon = readable_on(self.icon, ink, &below);
        self.muted = readable_on(self.muted, ink, &below);
        self.dim = mix(self.bar, self.text, 0.42);
        self.accent_border = legible(self.accent_border, self.bar, 1.6);
        self.green = legible(self.green, self.bar, VISIBLE);
        self.red = legible(self.red, self.bar, VISIBLE);
        self.gold = legible(self.gold, over(self.accent_fill, self.card), VISIBLE);
    }

    /// Colour of the file name on a thumbnail card.
    pub fn card_name(&self, selected: bool, hovered: bool, on_canvas: bool) -> Rgba {
        match (selected, hovered, on_canvas) {
            (true, ..) => self.on_accent,
            (_, true, _) => self.on_hover,
            (_, _, true) => self.canvas_muted,
            _ => self.muted,
        }
    }

    #[cfg_attr(windows, allow(dead_code))]
    pub fn ink(&self, ink: Ink) -> Rgba {
        match ink {
            Ink::Text => self.text,
            Ink::Muted => self.muted,
            Ink::Dim => self.dim,
            Ink::Card => self.card,
            Ink::Border => self.border,
            Ink::Pill => self.pill,
            Ink::Hover => self.hover,
            Ink::Accent => self.accent_fill,
            Ink::AccentBorder => self.accent_border,
            Ink::Backdrop => self.backdrop,
            Ink::Canvas => self.canvas_muted,
            Ink::Toast => self.toast,
            Ink::Knob => self.knob,
            Ink::Gold => self.gold,
            Ink::Green => self.green,
            Ink::Red => self.red,
            Ink::Rgb([r, g, b]) => [r, g, b, 1.0],
        }
    }
}

/// The themes of the three views, only worked out again when one of the settings behind them changes.
#[derive(Default)]
pub struct ThemeCache {
    slots: [Option<(ThemeSource, Theme)>; 3],
    last_source: Option<ThemeSource>,
}

type ThemeSource = (
    InterfaceTheme,
    CanvasBackground,
    Option<CustomColor>,
    AccentColor,
    Option<CustomColor>,
);

impl ThemeCache {
    /// The theme for `config` in `view`, and whether it differs from the last returned theme.
    pub fn update(&mut self, config: &AppConfig, view: BackgroundView) -> (Theme, bool) {
        let (bg, custom_bg) = config.resolved_background(view);
        let source = (
            config.interface_theme,
            bg,
            (bg == CanvasBackground::Custom).then_some(custom_bg),
            config.accent_color,
            (config.accent_color == AccentColor::Custom).then_some(config.custom_accent),
        );
        let slot = &mut self.slots[view.index()];
        let theme = match *slot {
            Some((known, theme)) if known == source => theme,
            _ => {
                let theme = Theme::new(config, view);
                *slot = Some((source, theme));
                theme
            }
        };
        let changed = self.last_source != Some(source);
        self.last_source = Some(source);
        (theme, changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_is_readable_in_every_combination() {
        let mut customs = vec![CustomColor::new(0, 0, 0), CustomColor::new(0, 0, 100)];
        for lightness in [0u8, 18, 35, 50, 65, 80, 100] {
            for hue in [0, 60, 120, 210, 300] {
                customs.push(CustomColor::new(hue, 90, lightness));
            }
        }
        let check_theme = |t: Theme, what: String| {
            let check = |name: &str, color: Rgba, on: Rgba, wanted: f32| {
                let c = contrast(color, on);
                assert!(c >= wanted, "{name}: {c:.2} on {what}");
            };
            check("name on canvas", t.card_name(false, false, true), t.canvas, 4.49);
            check("name in strip", t.card_name(false, false, false), t.bar, 4.49);
            check("name under mouse", t.card_name(false, true, true), t.hover, 4.49);
            // A middle colour under a see-through accent can miss the ideal a little.
            check("selected on canvas", t.on_accent, over(t.accent_fill, t.canvas), 3.9);
            check("selected in strip", t.on_accent, over(t.accent_fill, t.bar), 3.9);
            check("text on card", t.text, t.card, 4.49);
            check("text on pill", t.text, t.pill, 4.49);
            check("text on accent", t.text, over(t.accent_fill, t.card), 3.9);
            check("muted on card", t.muted, t.card, 3.9);
            check("text on toast", t.text, over(t.toast, t.canvas), 4.0);
        };
        let backgrounds = CanvasBackground::ALL
            .into_iter()
            .map(|b| (b, CustomColor::new(0, 0, 0)))
            .chain(customs.iter().copied().map(|c| (CanvasBackground::Custom, c)));
        for (canvas_background, custom_background) in backgrounds {
            for interface_theme in InterfaceTheme::ALL {
                for accent_color in AccentColor::ALL {
                    let config = AppConfig {
                        canvas_background,
                        custom_background,
                        interface_theme,
                        accent_color,
                        ..AppConfig::default()
                    };
                    let t = Theme::new(&config, BackgroundView::Viewing);
                    let what = format!(
                        "{canvas_background:?} {custom_background:?} {interface_theme:?} {accent_color:?}"
                    );
                    check_theme(t, what);
                }
            }
        }
        // Accent background with custom accents across hues and lightnesses.
        for custom_accent in customs {
            for interface_theme in InterfaceTheme::ALL {
                let config = AppConfig {
                    canvas_background: CanvasBackground::Accent,
                    accent_color: AccentColor::Custom,
                    custom_accent,
                    interface_theme,
                    ..AppConfig::default()
                };
                let t = Theme::new(&config, BackgroundView::Viewing);
                let what = format!("Accent {custom_accent:?} {interface_theme:?}");
                check_theme(t, what);
            }
        }
    }

    #[test]
    fn theme_is_kept_until_a_color_changes() {
        let mut cache = ThemeCache::default();
        let mut config = AppConfig::default();
        assert!(cache.update(&config, BackgroundView::Viewing).1);
        config.show_toasts = false;
        assert!(!cache.update(&config, BackgroundView::Viewing).1);
        // Same resolved background in another view reports unchanged.
        assert!(!cache.update(&config, BackgroundView::Overview).1);
        config.canvas_background = CanvasBackground::White;
        let (theme, changed) = cache.update(&config, BackgroundView::Viewing);
        assert!(changed && theme == Theme::new(&config, BackgroundView::Viewing));
        // Switching to a view with a different background reports changed and caches both slots.
        config.library_background = Some(CanvasBackground::Midnight);
        let (lib, changed) = cache.update(&config, BackgroundView::Library);
        assert!(changed && lib == Theme::new(&config, BackgroundView::Library));
        let (view, changed) = cache.update(&config, BackgroundView::Viewing);
        assert!(changed && view == theme);
        let (lib_again, changed) = cache.update(&config, BackgroundView::Library);
        assert!(changed && lib_again == lib);
        // Same background across views again after reverting override.
        config.library_background = None;
        let (view, changed) = cache.update(&config, BackgroundView::Viewing);
        assert!(changed && view == theme);
        let (lib_same, changed) = cache.update(&config, BackgroundView::Library);
        assert!(!changed && lib_same == theme);
    }

    #[test]
    fn default_look_is_unchanged() {
        let t = Theme::new(&AppConfig::default(), BackgroundView::Viewing);
        assert!(!t.is_light);
        assert_eq!(t.canvas, [0.118, 0.120, 0.135, 1.0]);
        assert_eq!(t.canvas_muted, t.muted);
        assert_eq!(t.on_accent, t.text);
    }

    #[test]
    fn custom_colors_match_known_values() {
        let near = |c: CustomColor, rgb: [f32; 3]| {
            let got = c.rgba();
            for i in 0..3 {
                assert!((got[i] - rgb[i]).abs() < 0.01, "{c:?}: {got:?}");
            }
        };
        near(CustomColor::new(0, 100, 50), [1.0, 0.0, 0.0]);
        near(CustomColor::new(120, 100, 50), [0.0, 1.0, 0.0]);
        near(CustomColor::new(240, 100, 50), [0.0, 0.0, 1.0]);
        near(CustomColor::new(360, 100, 50), [1.0, 0.0, 0.0]);
        near(CustomColor::new(200, 0, 70), [0.7, 0.7, 0.7]);
        for c in [CustomColor::new(210, 40, 30), CustomColor::new(330, 70, 60)] {
            let [r, g, b, _] = c.rgba();
            assert_eq!(CustomColor::from_rgb([r, g, b]), c);
        }
        let c = CustomColor::new(210, 40, 30);
        for part in ColorPart::ALL {
            assert_eq!(c.with_part(part, c.part(part)), c);
        }
    }
}

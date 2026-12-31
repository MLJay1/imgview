//! Popups described as plain shapes, so that both renderers draw the same thing from one
//! definition. A panel is only built while it is open.

use crate::core::config::{Action, AppConfig};
use crate::core::fit::{fit, text_width, LongNames};
use crate::core::folder::{FilterOption, GalleryFilter};
use crate::core::tags::ColorLabel;
use crate::core::ui::{
    not_button, sort_menu_footer, DipRect, FilterMenuHit, FilterMenuLayout, FilterMenuState, SortMenuLayout,
    SortMenuState,
};

/// Theme colours, resolved by the renderer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Ink {
    Text,
    Muted,
    Dim,
    Card,
    Border,
    Pill,
    Hover,
    Accent,
    AccentBorder,
    /// Darkens everything behind a dialog.
    Backdrop,
    Knob,
    Gold,
    Green,
    Red,
    Rgb([f32; 3]),
    /// Text directly on the background of the images.
    Canvas,
    /// Behind the message at the bottom.
    Toast,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextStyle {
    Title,
    Body,
    BodyCenter,
    Small,
    SmallCenter,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Shape {
    Box { rect: DipRect, radius: f32, fill: Option<Ink>, stroke: Option<(Ink, f32)> },
    /// Check mark filling a small square.
    Check { rect: DipRect, ink: Ink },
    Text { rect: DipRect, text: String, style: TextStyle, ink: Ink },
    /// Single-line text field content with its caret or selection.
    Input {
        rect: DipRect,
        text: String,
        placeholder: &'static str,
        cursor: usize,
        select_all: bool,
        focused: bool,
    },
}

/// A popup card; nothing is drawn outside `card`.
#[derive(Debug, Clone, PartialEq)]
pub struct Panel {
    pub card: DipRect,
    pub shapes: Vec<Shape>,
}

impl Panel {
    pub fn new(card: DipRect) -> Self {
        let mut panel = Self { card, shapes: Vec::with_capacity(48) };
        panel.boxed(card, 8.0, Some(Ink::Card), Some((Ink::Border, 1.0)));
        panel
    }

    pub fn boxed(
        &mut self,
        rect: DipRect,
        radius: f32,
        fill: Option<Ink>,
        stroke: Option<(Ink, f32)>,
    ) {
        self.shapes.push(Shape::Box { rect, radius, fill, stroke });
    }

    pub fn text(&mut self, rect: DipRect, text: impl Into<String>, style: TextStyle, ink: Ink) {
        self.shapes.push(Shape::Text { rect, text: text.into(), style, ink });
    }

    pub fn dot(&mut self, cx: f32, cy: f32, radius: f32, ink: Ink, filled: bool) {
        let rect = DipRect::new(cx - radius, cy - radius, radius * 2.0, radius * 2.0);
        if filled {
            self.boxed(rect, radius, Some(ink), None);
        } else {
            self.boxed(rect, radius, None, Some((ink, 1.1)));
        }
    }

    /// Section caption at height `y`.
    pub fn caption(&mut self, y: f32, text: &str) {
        let rect = DipRect::new(self.card.left + 12.0, y, self.card.width() - 24.0, 14.0);
        self.text(rect, text, TextStyle::Small, Ink::Muted);
    }

    /// Divider with a line of help text below it.
    pub fn footer(&mut self, rect: DipRect, text: impl Into<String>) {
        let line = DipRect::new(self.card.left + 10.0, rect.top - 4.4, self.card.width() - 20.0, 0.8);
        self.boxed(line, 0.0, Some(Ink::Border), None);
        self.text(rect, text, TextStyle::Small, Ink::Muted);
    }

    pub fn checkbox(&mut self, rect: DipRect, checked: bool) {
        let (fill, border) =
            if checked { (Ink::Accent, Ink::AccentBorder) } else { (Ink::Pill, Ink::Border) };
        self.boxed(rect, 3.0, Some(fill), Some((border, 1.0)));
        if checked {
            self.shapes.push(Shape::Check { rect, ink: Ink::Text });
        }
    }

    /// Instead of the check box of something that is excluded.
    pub fn crossed_box(&mut self, rect: DipRect) {
        self.boxed(rect, 3.0, Some(Ink::Pill), Some((Ink::Red, 1.0)));
        self.text(rect, "✕", TextStyle::SmallCenter, Ink::Red);
    }

    /// Through the middle of `rect`.
    pub fn strike(&mut self, rect: DipRect) {
        let y = (rect.top + rect.bottom) * 0.5;
        self.boxed(DipRect::new(rect.left, y, rect.width(), 1.0), 0.0, Some(Ink::Red), None);
    }

    /// See `not_button`.
    pub fn not_button(&mut self, row: DipRect, hovered: bool) {
        let rect = not_button(row);
        self.pill(rect, false, hovered);
        self.text(rect, "not", TextStyle::SmallCenter, if hovered { Ink::Red } else { Ink::Muted });
    }

    /// "Clear" at the top right of a dropdown.
    pub fn clear_button(&mut self, rect: DipRect, active: bool, hovered: bool) {
        if active {
            let fill = if hovered { Ink::Accent } else { Ink::Pill };
            self.boxed(rect, 4.0, Some(fill), Some((Ink::AccentBorder, 0.9)));
        } else if hovered {
            self.boxed(rect, 4.0, Some(Ink::Hover), None);
        }
        let ink = if active { Ink::Text } else { Ink::Dim };
        self.text(rect, "Clear", TextStyle::SmallCenter, ink);
    }

    /// Background of a button or an option.
    pub fn pill(&mut self, rect: DipRect, checked: bool, hovered: bool) {
        let (fill, stroke) = match (checked, hovered) {
            (true, _) => (Ink::Accent, (Ink::AccentBorder, 1.0)),
            (false, true) => (Ink::Hover, (Ink::Border, 0.75)),
            (false, false) => (Ink::Pill, (Ink::Border, 0.75)),
        };
        self.boxed(rect, 5.0, Some(fill), Some(stroke));
    }
}

fn active_ink(active: bool) -> Ink {
    if active { Ink::Text } else { Ink::Muted }
}

pub fn filter_menu_panel(
    layout: &FilterMenuLayout,
    filter: &GalleryFilter,
    state: &FilterMenuState,
    config: &AppConfig,
    (matched, total): (usize, usize),
) -> Panel {
    let mut p = Panel::new(layout.card_rect);
    let checked = filter.options().count() + filter.not.len();
    let title = match checked {
        0 => "Filter Gallery".to_string(),
        n => format!("Filter Gallery ({n})"),
    };
    p.text(layout.header_rect, title, TextStyle::Title, Ink::Text);
    let clear_hovered = state.hovered_hit == Some(FilterMenuHit::ClearAll);
    p.clear_button(layout.clear_rect, checked > 0, clear_hovered);

    p.caption(layout.status_header_y, "STATUS");
    p.caption(layout.rating_header_y, "RATING");
    p.caption(layout.label_header_y, "LABEL");
    p.caption(layout.format_header_y, "FILE TYPE");

    let mut pointed_at = None;
    for hb in &layout.hits {
        let r = hb.rect;
        let cy = (r.top + r.bottom) * 0.5;
        let opt = match hb.hit {
            FilterMenuHit::ClearAll => continue,
            FilterMenuHit::Toggle(opt) | FilterMenuHit::Exclude(opt) => opt,
        };
        let on_button = state.hovered_hit == Some(FilterMenuHit::Exclude(opt));
        let hovered = on_button || state.hovered_hit == Some(hb.hit);
        if hovered {
            pointed_at = Some(opt);
        }
        let excluded = filter.not.contains(&opt);
        let checked = filter.is_checked(opt);
        if let FilterOption::Label(n) = opt {
            p.pill(r, checked, hovered);
            let cx = (r.left + r.right) * 0.5;
            let rgb = usize::from(n)
                .checked_sub(1)
                .and_then(|i| ColorLabel::ASSIGNABLE.get(i))
                .and_then(ColorLabel::rgb);
            match rgb {
                Some(rgb) => p.dot(cx, cy, 5.0, Ink::Rgb(rgb), true),
                None => p.dot(cx, cy, 5.0, active_ink(checked), false),
            }
        } else if hb.is_pill {
            p.pill(r, checked, hovered);
            let ink = if checked && opt != FilterOption::Unrated {
                Ink::Gold
            } else {
                active_ink(checked)
            };
            p.text(r, opt.label(), TextStyle::SmallCenter, ink);
        } else {
            if hovered {
                p.boxed(r, 4.0, Some(Ink::Hover), None);
            }
            let check = DipRect::new(r.left + 6.0, cy - 7.0, 14.0, 14.0);
            if excluded { p.crossed_box(check) } else { p.checkbox(check, checked) }
            let mut left = r.left + 28.0;
            let dot = match opt {
                FilterOption::Accepted => Some((Ink::Green, true)),
                FilterOption::Rejected => Some((Ink::Red, true)),
                FilterOption::Unassigned => Some((Ink::Muted, false)),
                _ => None,
            };
            if let Some((ink, filled)) = dot {
                p.dot(left + 4.0, cy, 3.3, ink, filled);
                left += 13.0;
            }
            let right = if hovered { not_button(r).left } else { r.right };
            let w = (right - left - 4.0).max(20.0);
            let label = fit(opt.label(), TextStyle::Small, w, LongNames::End);
            if excluded {
                p.strike(DipRect::new(left, r.top, text_width(&label, TextStyle::Small), r.height()));
            }
            p.text(DipRect::new(left, r.top, w, r.height()), label, TextStyle::Small, active_ink(checked));
            if hovered {
                p.not_button(r, on_button);
            }
        }
        if excluded && hb.is_pill {
            p.boxed(r, 5.0, None, Some((Ink::Red, 1.0)));
            p.strike(DipRect::new(r.left + 5.0, r.top, r.width() - 10.0, r.height()));
        }
    }

    let clear_key = config
        .keybinds
        .get(&Action::ClearFilters)
        .map(|c| format!("  •  {} clear", c.display()))
        .unwrap_or_default();
    let hint = match pointed_at {
        Some(opt) if !filter.not.contains(&opt) => format!("{} excludes it", config.exclude_click.label()),
        _ => format!("Showing {matched}/{total}{clear_key}"),
    };
    p.footer(layout.footer_rect, hint);
    p
}

pub fn sort_menu_panel(layout: &SortMenuLayout, state: &SortMenuState, config: &AppConfig) -> Panel {
    let order = config.sort_order();
    let mut p = Panel::new(layout.card_rect);
    p.text(layout.header_rect, "Sort Gallery", TextStyle::Title, Ink::Text);
    p.caption(layout.key_header_y, "SORT BY");
    p.caption(layout.direction_header_y, "ORDER");
    for &(r, hit) in &layout.hits {
        let selected = hit.is_selected(order);
        if state.hovered_hit == Some(hit) {
            p.boxed(r, 4.0, Some(Ink::Hover), None);
        }
        let cy = (r.top + r.bottom) * 0.5;
        let (fill, border) =
            if selected { (Ink::Accent, Ink::AccentBorder) } else { (Ink::Pill, Ink::Border) };
        let radio = DipRect::new(r.left + 6.0, cy - 7.0, 14.0, 14.0);
        p.boxed(radio, 7.0, Some(fill), Some((border, 1.0)));
        if selected {
            p.dot(r.left + 13.0, cy, 3.0, Ink::Text, true);
        }
        let rect = DipRect::new(r.left + 28.0, r.top, r.width() - 32.0, r.height());
        p.text(rect, hit.label(order), TextStyle::Small, active_ink(selected));
    }
    p.footer(layout.footer_rect, sort_menu_footer(config));
    p
}

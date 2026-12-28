use crate::core::config::AppConfig;
use crate::core::decode::{RAW_EXTENSIONS, STANDARD_EXTENSIONS};
pub use crate::core::ui::{
    build_canvas_menu_entries, build_hamburger_menu_entries, build_overview_menu_entries,
    ContextMenuFlags, DipRect, HamburgerMenuFlags, MenuCommand, MenuEntry, OverviewMenuFlags,
};
use std::path::{Path, PathBuf};

pub const POPUP_ITEM_H_DIP: f32 = 26.0;
pub const POPUP_SEP_H_DIP: f32 = 9.0;
pub const POPUP_PAD_Y_DIP: f32 = 6.0;
pub const POPUP_MIN_W_DIP: f32 = 260.0;

#[derive(Debug, Clone)]
pub enum PopupMenuItem {
    Action {
        label: String,
        shortcut: String,
        command: MenuCommand,
        checked: bool,
        enabled: bool,
        rect: DipRect,
    },
    Separator {
        rect: DipRect,
    },
}

#[derive(Debug, Clone)]
pub struct PopupMenu {
    pub rect: DipRect,
    pub items: Vec<PopupMenuItem>,
    pub hovered_index: Option<usize>,
    pub divider_x_dip: Option<f32>,
    pub scroll_y_dip: f32,
    pub max_scroll_y_dip: f32,
}

impl PopupMenu {
    pub fn hit_test(&self, x_dip: f32, y_dip: f32) -> Option<usize> {
        if !self.rect.contains(x_dip, y_dip) {
            return None;
        }
        let y_content = y_dip + self.scroll_y_dip;
        self.items.iter().position(|item| match item {
            PopupMenuItem::Action { rect, enabled, .. } => {
                *enabled && rect.contains(x_dip, y_content)
            }
            PopupMenuItem::Separator { .. } => false,
        })
    }

    pub fn scroll_by(&mut self, delta_y_dip: f32) {
        if self.max_scroll_y_dip > 0.0 {
            self.scroll_y_dip = (self.scroll_y_dip + delta_y_dip).clamp(0.0, self.max_scroll_y_dip);
        }
    }

    pub fn command_at(&self, idx: usize) -> Option<MenuCommand> {
        match self.items.get(idx)? {
            PopupMenuItem::Action {
                command, enabled, ..
            } if *enabled => Some(*command),
            _ => None,
        }
    }
}

fn measure_entries(entries: &[MenuEntry]) -> (f32, f32) {
    let mut max_chars = 0usize;
    let mut height = POPUP_PAD_Y_DIP * 2.0;
    for e in entries {
        match e {
            MenuEntry::Item {
                label, shortcut, ..
            } => {
                max_chars = max_chars.max(label.chars().count() + shortcut.chars().count() + 6);
                height += POPUP_ITEM_H_DIP;
            }
            MenuEntry::Separator => height += POPUP_SEP_H_DIP,
        }
    }
    let width = ((max_chars as f32) * 7.2 + 44.0).clamp(POPUP_MIN_W_DIP, 380.0);
    (width, height)
}

fn entry_height(e: &MenuEntry) -> f32 {
    match e {
        MenuEntry::Item { .. } => POPUP_ITEM_H_DIP,
        MenuEntry::Separator => POPUP_SEP_H_DIP,
    }
}

/// Finds a split index for two columns. Prefers splitting on a separator when both columns fit
/// within `avail_h`, otherwise splits at the height midpoint so the taller column is minimized.
fn choose_two_col_split(entries: &[MenuEntry], total_h: f32, avail_h: f32) -> Option<(usize, bool)> {
    if entries.len() < 4 {
        return None;
    }
    let inner_h = total_h - POPUP_PAD_Y_DIP * 2.0;
    let mut best_sep: Option<(usize, f32)> = None;
    let mut best_any: Option<(usize, f32)> = None;
    let mut acc = 0.0f32;
    for (i, e) in entries.iter().enumerate() {
        let eh = entry_height(e);
        if matches!(e, MenuEntry::Separator) && i > 0 && i + 1 < entries.len() {
            let left_h = POPUP_PAD_Y_DIP * 2.0 + acc;
            let right_h = POPUP_PAD_Y_DIP * 2.0 + (inner_h - acc - eh).max(0.0);
            let max_col = left_h.max(right_h);
            if best_sep.is_none_or(|(_, b)| max_col < b) {
                best_sep = Some((i, max_col));
            }
        }
        acc += eh;
        if i + 1 < entries.len() {
            let left_h = POPUP_PAD_Y_DIP * 2.0 + acc;
            let right_h = POPUP_PAD_Y_DIP * 2.0 + (inner_h - acc).max(0.0);
            let max_col = left_h.max(right_h);
            if best_any.is_none_or(|(_, b)| max_col < b) {
                best_any = Some((i + 1, max_col));
            }
        }
    }
    if let Some((idx, h)) = best_sep
        && h <= avail_h
    {
        return Some((idx, true));
    }
    best_any.map(|(idx, _)| (idx, false))
}

fn layout_column(
    entries: Vec<MenuEntry>,
    col_x: f32,
    top_y: f32,
    col_w: f32,
    items: &mut Vec<PopupMenuItem>,
) -> f32 {
    let mut cur_y = top_y + POPUP_PAD_Y_DIP;
    for e in entries {
        match e {
            MenuEntry::Item {
                label,
                shortcut,
                command,
                checked,
                enabled,
            } => {
                let r = DipRect::new(col_x + 4.0, cur_y, (col_w - 8.0).max(20.0), POPUP_ITEM_H_DIP);
                items.push(PopupMenuItem::Action {
                    label,
                    shortcut,
                    command,
                    checked,
                    enabled,
                    rect: r,
                });
                cur_y += POPUP_ITEM_H_DIP;
            }
            MenuEntry::Separator => {
                items.push(PopupMenuItem::Separator {
                    rect: DipRect::new(
                        col_x + 8.0,
                        cur_y + POPUP_SEP_H_DIP * 0.5,
                        (col_w - 16.0).max(8.0),
                        1.0,
                    ),
                });
                cur_y += POPUP_SEP_H_DIP;
            }
        }
    }
    cur_y - top_y + POPUP_PAD_Y_DIP
}

fn layout_popup_menu(
    mut entries: Vec<MenuEntry>,
    anchor_x_dip: f32,
    anchor_y_dip: f32,
    client_w_dip: f32,
    client_h_dip: f32,
) -> PopupMenu {
    let avail_w = (client_w_dip - 12.0).max(140.0);
    let avail_h = (client_h_dip - 12.0).max(POPUP_ITEM_H_DIP + POPUP_PAD_Y_DIP * 2.0);
    let (single_w, single_h) = measure_entries(&entries);

    // Use two columns when the menu overflows vertically and both columns fit horizontally.
    if single_h > avail_h
        && let Some((split_idx, drop_sep)) = choose_two_col_split(&entries, single_h, avail_h)
    {
        let right_start = if drop_sep { split_idx + 1 } else { split_idx };
        let (left_w, left_h) = measure_entries(&entries[..split_idx]);
        let (right_w, right_h) = measure_entries(&entries[right_start..]);
        let two_col_w = left_w + right_w + 1.0;
        if two_col_w <= avail_w {
            let content_h = left_h.max(right_h);
            let menu_h = content_h.min(avail_h);
            let max_scroll = (content_h - menu_h).max(0.0);
            let x = anchor_x_dip
                .min((client_w_dip - two_col_w - 6.0).max(4.0))
                .max(4.0);
            let y = anchor_y_dip
                .min((client_h_dip - menu_h - 6.0).max(4.0))
                .max(4.0);
            let rect = DipRect::new(x, y, two_col_w, menu_h);

            let mut right_entries = entries.split_off(split_idx);
            if drop_sep && !right_entries.is_empty() {
                right_entries.remove(0);
            }
            let mut items = Vec::with_capacity(entries.len() + right_entries.len());
            layout_column(entries, x, y, left_w, &mut items);
            layout_column(right_entries, x + left_w + 1.0, y, right_w, &mut items);

            return PopupMenu {
                rect,
                items,
                hovered_index: None,
                divider_x_dip: Some(x + left_w),
                scroll_y_dip: 0.0,
                max_scroll_y_dip: max_scroll,
            };
        }
    }

    let width = single_w.min(avail_w);
    let menu_h = single_h.min(avail_h);
    let max_scroll = (single_h - menu_h).max(0.0);
    let x = anchor_x_dip
        .min((client_w_dip - width - 6.0).max(4.0))
        .max(4.0);
    let y = anchor_y_dip
        .min((client_h_dip - menu_h - 6.0).max(4.0))
        .max(4.0);
    let rect = DipRect::new(x, y, width, menu_h);

    let mut items = Vec::with_capacity(entries.len());
    layout_column(entries, x, y, width, &mut items);

    PopupMenu {
        rect,
        items,
        hovered_index: None,
        divider_x_dip: None,
        scroll_y_dip: 0.0,
        max_scroll_y_dip: max_scroll,
    }
}

pub fn build_canvas_context_menu(
    anchor_x_dip: f32,
    anchor_y_dip: f32,
    client_w_dip: f32,
    client_h_dip: f32,
    config: &AppConfig,
    flags: &ContextMenuFlags,
) -> PopupMenu {
    layout_popup_menu(
        build_canvas_menu_entries(config, flags),
        anchor_x_dip,
        anchor_y_dip,
        client_w_dip,
        client_h_dip,
    )
}

pub fn build_overview_context_menu(
    anchor_x_dip: f32,
    anchor_y_dip: f32,
    client_w_dip: f32,
    client_h_dip: f32,
    config: &AppConfig,
    flags: &OverviewMenuFlags,
) -> PopupMenu {
    layout_popup_menu(
        build_overview_menu_entries(config, flags),
        anchor_x_dip,
        anchor_y_dip,
        client_w_dip,
        client_h_dip,
    )
}

pub fn build_hamburger_menu(
    anchor_x_dip: f32,
    anchor_y_dip: f32,
    client_w_dip: f32,
    client_h_dip: f32,
    config: &AppConfig,
    flags: &HamburgerMenuFlags,
) -> PopupMenu {
    layout_popup_menu(
        build_hamburger_menu_entries(config, flags),
        anchor_x_dip,
        anchor_y_dip,
        client_w_dip,
        client_h_dip,
    )
}

pub fn open_image_dialog() -> Option<PathBuf> {
    let all_exts: Vec<&str> = STANDARD_EXTENSIONS
        .iter()
        .chain(RAW_EXTENSIONS.iter())
        .copied()
        .collect();
    rfd::FileDialog::new()
        .add_filter("All Supported Images & RAW", &all_exts)
        .add_filter("Camera RAW Files", RAW_EXTENSIONS)
        .add_filter("All Files", &["*"])
        .pick_file()
}

/// Lets the user choose a destination folder, starting at `start`.
pub fn pick_folder_dialog(title: &str, start: Option<&Path>) -> Option<PathBuf> {
    let mut dialog = rfd::FileDialog::new().set_title(title);
    if let Some(start) = start {
        dialog = dialog.set_directory(start);
    }
    dialog.pick_folder()
}

pub fn export_config_dialog() -> Option<PathBuf> {
    rfd::FileDialog::new()
        .add_filter("imgview Settings (*.json)", &["json"])
        .set_file_name("imgview-config.json")
        .save_file()
}

pub fn import_config_dialog() -> Option<PathBuf> {
    rfd::FileDialog::new()
        .add_filter("imgview Settings (*.json)", &["json"])
        .pick_file()
}

use crate::core::config::{Action, AppConfig};
use crate::core::decode::{RAW_EXTENSIONS, STANDARD_EXTENSIONS};
pub use crate::core::ui::{ContextMenuFlags, DipRect, MenuCommand, OverviewMenuFlags};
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

struct MenuBuilder {
    entries: Vec<RawEntry>,
}

enum RawEntry {
    Item {
        label: String,
        shortcut: String,
        command: MenuCommand,
        checked: bool,
        enabled: bool,
    },
    Sep,
}

fn measure_entries(entries: &[RawEntry]) -> (f32, f32) {
    let mut max_chars = 0usize;
    let mut height = POPUP_PAD_Y_DIP * 2.0;
    for e in entries {
        match e {
            RawEntry::Item {
                label, shortcut, ..
            } => {
                max_chars = max_chars.max(label.chars().count() + shortcut.chars().count() + 6);
                height += POPUP_ITEM_H_DIP;
            }
            RawEntry::Sep => height += POPUP_SEP_H_DIP,
        }
    }
    let width = ((max_chars as f32) * 7.2 + 44.0).clamp(POPUP_MIN_W_DIP, 380.0);
    (width, height)
}

fn entry_height(e: &RawEntry) -> f32 {
    match e {
        RawEntry::Item { .. } => POPUP_ITEM_H_DIP,
        RawEntry::Sep => POPUP_SEP_H_DIP,
    }
}

/// Finds a split index for two columns. Prefers splitting on a separator when both columns fit
/// within `avail_h`, otherwise splits at the height midpoint so the taller column is minimized.
fn choose_two_col_split(entries: &[RawEntry], total_h: f32, avail_h: f32) -> Option<(usize, bool)> {
    if entries.len() < 4 {
        return None;
    }
    let inner_h = total_h - POPUP_PAD_Y_DIP * 2.0;
    let mut best_sep: Option<(usize, f32)> = None;
    let mut best_any: Option<(usize, f32)> = None;
    let mut acc = 0.0f32;
    for (i, e) in entries.iter().enumerate() {
        let eh = entry_height(e);
        if matches!(e, RawEntry::Sep) && i > 0 && i + 1 < entries.len() {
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
    entries: Vec<RawEntry>,
    col_x: f32,
    top_y: f32,
    col_w: f32,
    items: &mut Vec<PopupMenuItem>,
) -> f32 {
    let mut cur_y = top_y + POPUP_PAD_Y_DIP;
    for e in entries {
        match e {
            RawEntry::Item {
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
            RawEntry::Sep => {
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

impl MenuBuilder {
    fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    fn add(
        &mut self,
        config: &AppConfig,
        label: &str,
        action: Option<Action>,
        command: MenuCommand,
        checked: bool,
        enabled: bool,
    ) {
        let shortcut = action
            .and_then(|a| config.keybinds.get(&a))
            .map(|c| c.display())
            .unwrap_or_default();
        self.entries.push(RawEntry::Item {
            label: label.to_string(),
            shortcut,
            command,
            checked,
            enabled,
        });
    }

    /// An entry whose key cannot be changed in the settings.
    fn add_fixed(&mut self, label: &str, shortcut: &str, command: MenuCommand, enabled: bool) {
        self.entries.push(RawEntry::Item {
            label: label.to_string(),
            shortcut: shortcut.to_string(),
            command,
            checked: false,
            enabled,
        });
    }

    fn sep(&mut self) {
        self.entries.push(RawEntry::Sep);
    }

    fn finish(mut self, anchor_x_dip: f32, anchor_y_dip: f32, client_w_dip: f32, client_h_dip: f32) -> PopupMenu {
        let avail_w = (client_w_dip - 12.0).max(140.0);
        let avail_h = (client_h_dip - 12.0).max(POPUP_ITEM_H_DIP + POPUP_PAD_Y_DIP * 2.0);
        let (single_w, single_h) = measure_entries(&self.entries);

        // Use two columns when the menu overflows vertically and both columns fit horizontally.
        if single_h > avail_h
            && let Some((split_idx, drop_sep)) = choose_two_col_split(&self.entries, single_h, avail_h)
        {
            let right_start = if drop_sep { split_idx + 1 } else { split_idx };
            let (left_w, left_h) = measure_entries(&self.entries[..split_idx]);
            let (right_w, right_h) = measure_entries(&self.entries[right_start..]);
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

                let mut right_entries = self.entries.split_off(split_idx);
                if drop_sep && !right_entries.is_empty() {
                    right_entries.remove(0);
                }
                let mut items = Vec::with_capacity(self.entries.len() + right_entries.len());
                layout_column(self.entries, x, y, left_w, &mut items);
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

        let mut items = Vec::with_capacity(self.entries.len());
        layout_column(self.entries, x, y, width, &mut items);

        PopupMenu {
            rect,
            items,
            hovered_index: None,
            divider_x_dip: None,
            scroll_y_dip: 0.0,
            max_scroll_y_dip: max_scroll,
        }
    }
}

pub fn build_canvas_context_menu(
    anchor_x_dip: f32,
    anchor_y_dip: f32,
    client_w_dip: f32,
    client_h_dip: f32,
    config: &AppConfig,
    flags: &ContextMenuFlags,
    has_path: bool,
) -> PopupMenu {
    let mut b = MenuBuilder::new();
    b.add(config, "Next Image", Some(Action::NextImage), MenuCommand::Action(Action::NextImage), false, flags.can_next);
    b.add(config, "Previous Image", Some(Action::PrevImage), MenuCommand::Action(Action::PrevImage), false, flags.can_prev);
    b.sep();
    b.add(config, "Fit to Window", Some(Action::ZoomFit), MenuCommand::Action(Action::ZoomFit), flags.fit_mode, flags.has_image);
    b.add(config, "Actual Size (100%)", Some(Action::Zoom100), MenuCommand::Action(Action::Zoom100), false, flags.has_image);
    b.add(config, "Fullscreen", Some(Action::ToggleFullscreen), MenuCommand::Action(Action::ToggleFullscreen), flags.fullscreen, true);
    b.add(config, "Always on Top", Some(Action::ToggleAlwaysOnTop), MenuCommand::Action(Action::ToggleAlwaysOnTop), flags.always_on_top, true);
    b.add(config, "EXIF & Histogram HUD", Some(Action::ToggleInfoHud), MenuCommand::Action(Action::ToggleInfoHud), flags.info_hud_visible, true);
    b.add(config, "Slideshow", Some(Action::ToggleSlideshow), MenuCommand::Action(Action::ToggleSlideshow), flags.slideshow_active, has_path);
    b.sep();
    b.add(config, "Rotate Left 90°", Some(Action::RotateCcw), MenuCommand::Action(Action::RotateCcw), false, flags.has_image);
    b.add(config, "Rotate Right 90°", Some(Action::RotateCw), MenuCommand::Action(Action::RotateCw), false, flags.has_image);
    b.add(config, "Flip Horizontal", Some(Action::FlipHorizontal), MenuCommand::Action(Action::FlipHorizontal), false, flags.has_image);
    b.add(config, "Flip Vertical", Some(Action::FlipVertical), MenuCommand::Action(Action::FlipVertical), false, flags.has_image);
    b.sep();
    b.add(config, "Direct RAW Demosaic", Some(Action::ToggleRawDemosaic), MenuCommand::Action(Action::ToggleRawDemosaic), flags.raw_demosaiced, flags.is_raw);
    b.add(config, "Show Gallery Strip", Some(Action::ToggleGallery), MenuCommand::Action(Action::ToggleGallery), flags.gallery_visible, true);
    b.add(config, "Folder Overview", Some(Action::ToggleOverview), MenuCommand::Action(Action::ToggleOverview), false, true);
    b.add(config, "Search Files…", Some(Action::ToggleSearch), MenuCommand::Action(Action::ToggleSearch), false, true);
    b.add(config, "Filter Gallery…", Some(Action::ToggleFilterMenu), MenuCommand::Action(Action::ToggleFilterMenu), false, true);
    b.add(config, "Clear Filters", Some(Action::ClearFilters), MenuCommand::Action(Action::ClearFilters), false, true);
    let sort_label = format!("Sort: {}…", config.sort_order().label());
    b.add(config, &sort_label, Some(Action::ToggleSortMenu), MenuCommand::Action(Action::ToggleSortMenu), false, true);
    b.add(config, "Show Top Toolbar", Some(Action::ToggleToolbar), MenuCommand::Action(Action::ToggleToolbar), flags.toolbar_visible, true);
    b.add(config, "Transparency Checkerboard", Some(Action::ToggleCheckerboard), MenuCommand::Action(Action::ToggleCheckerboard), flags.checkerboard, true);
    b.sep();
    b.add(config, "Accept (Pick)", Some(Action::ToggleAccept), MenuCommand::Action(Action::ToggleAccept), flags.pick_label == 3, has_path);
    b.add(config, "Reject", Some(Action::ToggleReject), MenuCommand::Action(Action::ToggleReject), flags.pick_label == 1, has_path);
    b.add(config, "Clear Star Rating", Some(Action::ClearRating), MenuCommand::Action(Action::ClearRating), false, has_path && flags.rating > 0);
    b.add(config, "Undo Rating / Flag", Some(Action::UndoMetadata), MenuCommand::Action(Action::UndoMetadata), false, has_path && flags.can_undo_meta);
    b.sep();
    b.add(config, "Copy Image", Some(Action::CopyImage), MenuCommand::Action(Action::CopyImage), false, flags.has_image);
    b.add(config, "Copy File Path", Some(Action::CopyPath), MenuCommand::CopyPath, false, has_path);
    b.add(config, "Open with…", None, MenuCommand::OpenWith, false, has_path);
    b.add(config, "Reveal in File Manager", Some(Action::RevealInExplorer), MenuCommand::Action(Action::RevealInExplorer), false, has_path);
    b.add(config, "Properties…", Some(Action::FileProperties), MenuCommand::Action(Action::FileProperties), false, has_path);
    b.add(config, "Move to Folder…", Some(Action::MoveToFolder), MenuCommand::Action(Action::MoveToFolder), false, has_path);
    b.add(config, "Move to Trash", Some(Action::DeleteToRecycleBin), MenuCommand::Action(Action::DeleteToRecycleBin), false, has_path);
    b.sep();
    b.add(config, "Settings…", Some(Action::OpenSettings), MenuCommand::Action(Action::OpenSettings), false, true);
    b.finish(anchor_x_dip, anchor_y_dip, client_w_dip, client_h_dip)
}

/// Right-click menu of the folder overview; everything in it applies to the whole selection.
pub fn build_overview_context_menu(
    anchor_x_dip: f32,
    anchor_y_dip: f32,
    client_w_dip: f32,
    client_h_dip: f32,
    config: &AppConfig,
    flags: &OverviewMenuFlags,
) -> PopupMenu {
    let any = flags.selected > 0;
    let one = flags.selected == 1;
    let pick = flags.pick_label;
    let mut b = MenuBuilder::new();
    b.add_fixed("Open", "Enter", MenuCommand::OverviewOpen, one);
    b.add_fixed("Select All", "Ctrl+A", MenuCommand::OverviewSelectAll, true);
    b.sep();
    b.add(config, "Move to Folder…", Some(Action::MoveToFolder), MenuCommand::Action(Action::MoveToFolder), false, any);
    b.add(config, "Copy to Folder…", None, MenuCommand::OverviewCopyTo, false, any);
    b.add(config, "Move to Trash", Some(Action::DeleteToRecycleBin), MenuCommand::Action(Action::DeleteToRecycleBin), false, any);
    b.sep();
    b.add(config, "Accept (Pick)", Some(Action::ToggleAccept), MenuCommand::Action(Action::ToggleAccept), pick == Some(3), any);
    b.add(config, "Reject", Some(Action::ToggleReject), MenuCommand::Action(Action::ToggleReject), pick == Some(1), any);
    b.add(config, "Clear Star Rating", Some(Action::ClearRating), MenuCommand::Action(Action::ClearRating), false, any);
    b.add(config, "Undo Rating / Flag", Some(Action::UndoMetadata), MenuCommand::Action(Action::UndoMetadata), false, flags.can_undo);
    b.sep();
    let copy_label = if flags.selected > 1 { "Copy File Paths" } else { "Copy File Path" };
    b.add(config, copy_label, Some(Action::CopyPath), MenuCommand::Action(Action::CopyPath), false, any);
    b.add(config, "Reveal in File Manager", Some(Action::RevealInExplorer), MenuCommand::Action(Action::RevealInExplorer), false, one);
    b.add(config, "Properties…", Some(Action::FileProperties), MenuCommand::Action(Action::FileProperties), false, one);
    b.finish(anchor_x_dip, anchor_y_dip, client_w_dip, client_h_dip)
}

#[allow(clippy::too_many_arguments)]
pub fn build_hamburger_menu(
    anchor_x_dip: f32,
    anchor_y_dip: f32,
    client_w_dip: f32,
    client_h_dip: f32,
    config: &AppConfig,
    gallery_visible: bool,
    toolbar_visible: bool,
    fullscreen: bool,
    always_on_top: bool,
    info_hud_visible: bool,
    slideshow_active: bool,
    overview_open: bool,
) -> PopupMenu {
    let mut b = MenuBuilder::new();
    b.add(config, "Open File…", Some(Action::OpenFile), MenuCommand::Action(Action::OpenFile), false, true);
    b.sep();
    b.add(config, "Folder Overview", Some(Action::ToggleOverview), MenuCommand::Action(Action::ToggleOverview), overview_open, true);
    if !overview_open {
        b.add(config, "Show Gallery Strip", Some(Action::ToggleGallery), MenuCommand::Action(Action::ToggleGallery), gallery_visible, true);
    }
    b.add(config, "Search Files…", Some(Action::ToggleSearch), MenuCommand::Action(Action::ToggleSearch), false, true);
    b.add(config, "Filter Gallery…", Some(Action::ToggleFilterMenu), MenuCommand::Action(Action::ToggleFilterMenu), false, true);
    b.add(config, "Clear Filters", Some(Action::ClearFilters), MenuCommand::Action(Action::ClearFilters), false, true);
    let sort_label = format!("Sort: {}…", config.sort_order().label());
    b.add(config, &sort_label, Some(Action::ToggleSortMenu), MenuCommand::Action(Action::ToggleSortMenu), false, true);
    b.add(config, "Show Top Toolbar", Some(Action::ToggleToolbar), MenuCommand::Action(Action::ToggleToolbar), toolbar_visible, true);
    if !overview_open {
        b.add(config, "EXIF & Histogram HUD", Some(Action::ToggleInfoHud), MenuCommand::Action(Action::ToggleInfoHud), info_hud_visible, true);
    }
    b.add(config, "Fullscreen", Some(Action::ToggleFullscreen), MenuCommand::Action(Action::ToggleFullscreen), fullscreen, true);
    b.add(config, "Always on Top", Some(Action::ToggleAlwaysOnTop), MenuCommand::Action(Action::ToggleAlwaysOnTop), always_on_top, true);
    if !overview_open {
        b.add(config, "Slideshow", Some(Action::ToggleSlideshow), MenuCommand::Action(Action::ToggleSlideshow), slideshow_active, true);
    }
    b.sep();
    b.add(config, "Settings & Keybinds…", Some(Action::OpenSettings), MenuCommand::Action(Action::OpenSettings), false, true);
    b.add(config, "Export Settings…", None, MenuCommand::ExportConfig, false, true);
    b.add(config, "Import Settings…", None, MenuCommand::ImportConfig, false, true);
    b.sep();
    b.add(config, "Close Window", Some(Action::CloseWindow), MenuCommand::Action(Action::CloseWindow), false, true);
    b.finish(anchor_x_dip, anchor_y_dip, client_w_dip, client_h_dip)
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

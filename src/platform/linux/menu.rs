use crate::core::config::{Action, AppConfig};
use crate::core::decode::{RAW_EXTENSIONS, STANDARD_EXTENSIONS};
pub use crate::core::ui::{ContextMenuFlags, DipRect, MenuCommand};
use std::path::PathBuf;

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
        y_dip: f32,
    },
}

#[derive(Debug, Clone)]
pub struct PopupMenu {
    pub rect: DipRect,
    pub items: Vec<PopupMenuItem>,
    pub hovered_index: Option<usize>,
}

impl PopupMenu {
    pub fn hit_test(&self, x_dip: f32, y_dip: f32) -> Option<usize> {
        if !self.rect.contains(x_dip, y_dip) {
            return None;
        }
        self.items.iter().position(|item| match item {
            PopupMenuItem::Action { rect, enabled, .. } => *enabled && rect.contains(x_dip, y_dip),
            PopupMenuItem::Separator { .. } => false,
        })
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

    fn sep(&mut self) {
        self.entries.push(RawEntry::Sep);
    }

    fn finish(self, anchor_x_dip: f32, anchor_y_dip: f32, client_w_dip: f32, client_h_dip: f32) -> PopupMenu {
        let mut max_chars = 0usize;
        let mut total_h = POPUP_PAD_Y_DIP * 2.0;
        for e in &self.entries {
            match e {
                RawEntry::Item {
                    label, shortcut, ..
                } => {
                    max_chars = max_chars.max(label.chars().count() + shortcut.chars().count() + 6);
                    total_h += POPUP_ITEM_H_DIP;
                }
                RawEntry::Sep => total_h += POPUP_SEP_H_DIP,
            }
        }
        let width = ((max_chars as f32) * 7.2 + 44.0).clamp(POPUP_MIN_W_DIP, 380.0);
        let x = anchor_x_dip
            .min((client_w_dip - width - 6.0).max(4.0))
            .max(4.0);
        let y = anchor_y_dip
            .min((client_h_dip - total_h - 6.0).max(4.0))
            .max(4.0);
        let rect = DipRect::new(x, y, width, total_h);

        let mut items = Vec::with_capacity(self.entries.len());
        let mut cur_y = y + POPUP_PAD_Y_DIP;
        for e in self.entries {
            match e {
                RawEntry::Item {
                    label,
                    shortcut,
                    command,
                    checked,
                    enabled,
                } => {
                    let r = DipRect::new(x + 4.0, cur_y, width - 8.0, POPUP_ITEM_H_DIP);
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
                        y_dip: cur_y + POPUP_SEP_H_DIP * 0.5,
                    });
                    cur_y += POPUP_SEP_H_DIP;
                }
            }
        }

        PopupMenu {
            rect,
            items,
            hovered_index: None,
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
    b.add(config, "Slideshow", Some(Action::ToggleSlideshow), MenuCommand::Action(Action::ToggleSlideshow), flags.slideshow_active, flags.has_image);
    b.sep();
    b.add(config, "Rotate Left 90°", Some(Action::RotateCcw), MenuCommand::Action(Action::RotateCcw), false, flags.has_image);
    b.add(config, "Rotate Right 90°", Some(Action::RotateCw), MenuCommand::Action(Action::RotateCw), false, flags.has_image);
    b.add(config, "Flip Horizontal", Some(Action::FlipHorizontal), MenuCommand::Action(Action::FlipHorizontal), false, flags.has_image);
    b.add(config, "Flip Vertical", Some(Action::FlipVertical), MenuCommand::Action(Action::FlipVertical), false, flags.has_image);
    b.sep();
    b.add(config, "Direct RAW Demosaic", Some(Action::ToggleRawDemosaic), MenuCommand::Action(Action::ToggleRawDemosaic), flags.raw_demosaiced, flags.is_raw);
    b.add(config, "Show Gallery Strip", Some(Action::ToggleGallery), MenuCommand::Action(Action::ToggleGallery), flags.gallery_visible, true);
    b.add(config, "Search Files…", Some(Action::ToggleSearch), MenuCommand::Action(Action::ToggleSearch), false, true);
    b.add(config, "Filter Gallery…", Some(Action::ToggleFilterMenu), MenuCommand::Action(Action::ToggleFilterMenu), false, true);
    b.add(config, "Clear Filters", Some(Action::ClearFilters), MenuCommand::Action(Action::ClearFilters), false, true);
    b.add(config, "Show Top Toolbar", Some(Action::ToggleToolbar), MenuCommand::Action(Action::ToggleToolbar), flags.toolbar_visible, true);
    b.add(config, "Transparency Checkerboard", Some(Action::ToggleCheckerboard), MenuCommand::Action(Action::ToggleCheckerboard), flags.checkerboard, true);
    b.sep();
    b.add(config, "Accept (Pick)", Some(Action::ToggleAccept), MenuCommand::Action(Action::ToggleAccept), flags.pick_label == 3, flags.has_image);
    b.add(config, "Reject", Some(Action::ToggleReject), MenuCommand::Action(Action::ToggleReject), flags.pick_label == 1, flags.has_image);
    b.add(config, "Clear Star Rating", Some(Action::ClearRating), MenuCommand::Action(Action::ClearRating), false, flags.has_image && flags.rating > 0);
    b.add(config, "Undo Rating / Flag", Some(Action::UndoMetadata), MenuCommand::Action(Action::UndoMetadata), false, flags.has_image && flags.can_undo_meta);
    b.sep();
    b.add(config, "Copy Image", Some(Action::CopyImage), MenuCommand::Action(Action::CopyImage), false, flags.has_image);
    b.add(config, "Copy File Path", Some(Action::CopyPath), MenuCommand::CopyPath, false, flags.has_image);
    b.add(config, "Open with…", None, MenuCommand::OpenWith, false, flags.has_image);
    b.add(config, "Reveal in File Manager", Some(Action::RevealInExplorer), MenuCommand::Action(Action::RevealInExplorer), false, flags.has_image);
    b.add(config, "Properties…", Some(Action::FileProperties), MenuCommand::Action(Action::FileProperties), false, flags.has_image);
    b.add(config, "Move to Trash", Some(Action::DeleteToRecycleBin), MenuCommand::Action(Action::DeleteToRecycleBin), false, flags.has_image);
    b.sep();
    b.add(config, "Settings…", Some(Action::OpenSettings), MenuCommand::Action(Action::OpenSettings), false, true);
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
) -> PopupMenu {
    let mut b = MenuBuilder::new();
    b.add(config, "Open File…", Some(Action::OpenFile), MenuCommand::Action(Action::OpenFile), false, true);
    b.sep();
    b.add(config, "Show Gallery Strip", Some(Action::ToggleGallery), MenuCommand::Action(Action::ToggleGallery), gallery_visible, true);
    b.add(config, "Search Files…", Some(Action::ToggleSearch), MenuCommand::Action(Action::ToggleSearch), false, true);
    b.add(config, "Filter Gallery…", Some(Action::ToggleFilterMenu), MenuCommand::Action(Action::ToggleFilterMenu), false, true);
    b.add(config, "Clear Filters", Some(Action::ClearFilters), MenuCommand::Action(Action::ClearFilters), false, true);
    b.add(config, "Show Top Toolbar", Some(Action::ToggleToolbar), MenuCommand::Action(Action::ToggleToolbar), toolbar_visible, true);
    b.add(config, "EXIF & Histogram HUD", Some(Action::ToggleInfoHud), MenuCommand::Action(Action::ToggleInfoHud), info_hud_visible, true);
    b.add(config, "Fullscreen", Some(Action::ToggleFullscreen), MenuCommand::Action(Action::ToggleFullscreen), fullscreen, true);
    b.add(config, "Always on Top", Some(Action::ToggleAlwaysOnTop), MenuCommand::Action(Action::ToggleAlwaysOnTop), always_on_top, true);
    b.add(config, "Slideshow", Some(Action::ToggleSlideshow), MenuCommand::Action(Action::ToggleSlideshow), slideshow_active, true);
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

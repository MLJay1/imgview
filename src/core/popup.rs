//! What the windows need to know about the popups (browse, tags, albums, rename, export, import): one place to
//! send keys, clicks and results of background work to, whichever of them is open.

use crate::core::app::AppCore;
use crate::core::decode::DecodedImage;
use crate::core::import::ImportMessage;
use crate::core::overview::{FileOp, RatingEdit};
use crate::core::properties::FileHeaderInfo;
use crate::core::rename::{Picture, RenameSource};
use crate::core::ui::TextKey;
use std::path::PathBuf;
use std::sync::Arc;

/// What the window has to do after a key or click.
#[derive(Debug, Default, PartialEq, Eq)]
pub enum PopupOutcome {
    #[default]
    Redraw,
    /// Apply this edit to the current image or the overview selection.
    Edit(RatingEdit),
    RebuildFilter,
    RebuildAndToast(String),
    FileOp(FileOp),
    /// Ask for a folder and run this with it.
    PickFolder(FileOp),
    /// Ask for a folder with this title, starting there, and pass it to
    /// `AppCore::folder_chosen`.
    AskFolder(&'static str, Option<PathBuf>),
    Toast(String),
    /// Show this folder in the file manager.
    Reveal(PathBuf),
    /// Put this path on the clipboard.
    CopyPath(PathBuf),
    /// Shown with a button for `AppCore::undo_from_toast`.
    UndoToast(String),
    /// Run `AppCore::change_tags` and show what it returns.
    ChangeTags,
    /// Revert the Rejected flag for auto-hidden photos from the Undo toast.
    UndoHiddenRejected(Vec<PathBuf>),
    /// Write the rotations into the files, then close the window.
    SaveTurnsAndClose,
    /// Close the window without asking again.
    Close,
}

/// Results of background work started by `AppCore`, sent back through the window's event queue.
#[derive(Debug)]
pub enum TaskMessage {
    RenameSource { id: u64, source: RenameSource },
    DuplicateProgress { id: u64, done: usize, total: usize },
    /// Groups of files with their sizes.
    Duplicates { id: u64, similar: bool, groups: Vec<Vec<(u64, PathBuf)>> },
    ExportProgress { done: usize, total: usize },
    ExportPreview { id: u64, picture: Picture },
    Import(ImportMessage),
    ComparedImage { path: PathBuf, result: Result<Arc<DecodedImage>, String> },
    OverviewHeaders { id: u64, entries: Vec<(PathBuf, FileHeaderInfo)>, done: bool },
}

pub type TaskSender = Arc<dyn Fn(TaskMessage) + Send + Sync>;

impl AppCore {
    pub fn is_popup_open(&self) -> bool {
        (self.browse.open && self.overview.is_none())
            || self.tag_picker.open
            || self.rename.is_some()
            || self.export.is_some()
            || self.import.is_some()
            || self.album_popup.is_some()
    }

    /// Whether anything is open that belongs to what is shown right now.
    pub fn is_menu_open(&self) -> bool {
        self.is_popup_open() || self.filter_menu.open || self.sort_menu.open
    }

    pub fn close_popups(&mut self) {
        self.browse.close();
        self.tag_picker.close();
        self.rename = None;
        self.export = None;
        self.import = None;
        self.album_popup = None;
    }

    pub fn popup_key(&mut self, key: &TextKey) -> PopupOutcome {
        if self.export.is_some() {
            self.export_key(key)
        } else if self.import.is_some() {
            self.import_key(key)
        } else if self.album_popup.is_some() {
            self.album_popup_key(key)
        } else if self.rename.is_some() {
            self.rename_key(key)
        } else if self.browse.open {
            self.browse_key(key)
        } else {
            self.tag_picker_key(key)
        }
    }

    pub fn popup_click(
        &mut self,
        client_w_dip: f32,
        client_h_dip: f32,
        x: f32,
        y: f32,
    ) -> PopupOutcome {
        if self.export.is_some() {
            self.export_click(client_w_dip, x, y)
        } else if self.import.is_some() {
            self.import_click(client_w_dip, client_h_dip, x, y)
        } else if self.album_popup.is_some() {
            self.album_popup_click(client_w_dip, x, y)
        } else if self.rename.is_some() {
            self.rename_click(client_w_dip, x, y)
        } else if self.browse.open {
            self.browse_click(client_w_dip, client_h_dip, x, y)
        } else {
            self.tag_picker_click(client_w_dip, x, y)
        }
    }

    /// Scrolls the open list by `rows`.
    pub fn popup_scroll(&mut self, client_w_dip: f32, client_h_dip: f32, rows: isize) {
        if let Some(rename) = self.rename.as_mut() {
            rename.scroll(rows);
        } else if let Some(popup) = self.album_popup.as_mut() {
            popup.scroll(rows);
        } else if self.browse.open {
            self.browse_scroll(client_w_dip, client_h_dip, rows);
        } else {
            self.tag_picker.scroll(rows);
        }
    }

    pub fn handle_task(&mut self, message: TaskMessage) -> PopupOutcome {
        match message {
            TaskMessage::RenameSource { id, source } => {
                self.rename_source_ready(id, source);
                PopupOutcome::Redraw
            }
            TaskMessage::DuplicateProgress { id, done, total } => {
                self.duplicate_progress(id, done, total)
            }
            TaskMessage::ExportProgress { done, total } => self.export_progress(done, total),
            TaskMessage::ExportPreview { id, picture } => {
                self.export_preview_ready(id, picture);
                PopupOutcome::Redraw
            }
            TaskMessage::Import(message) => self.import_message(message),
            TaskMessage::ComparedImage { path, result } => {
                self.compared_image_ready(&path, result);
                PopupOutcome::Redraw
            }
            TaskMessage::Duplicates { id, similar, groups } => {
                self.show_duplicates(id, similar, groups)
            }
            TaskMessage::OverviewHeaders { id, entries, done } => {
                self.apply_overview_headers(id, entries, done);
                PopupOutcome::Redraw
            }
        }
    }
}

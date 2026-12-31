//! The popup for albums and saved searches: puts images into albums, asks for names, and asks
//! back before something is lost. Also what the sidebar does with its albums and searches.

use crate::core::albums::{path_key, Entry, SearchFor};
use crate::core::app::AppCore;
use crate::core::catalog::Selection;
use crate::core::fit::{fit, text_width, LongNames};
use crate::core::folder_ops::{named_folder, FolderTask};
use crate::core::library::{LibraryCommand, SidebarOutcome};
use crate::core::overview::{plural, FileOp, FileOpKind};
use crate::core::paint::{Ink, Panel, Shape, TextStyle};
use crate::core::popup::PopupOutcome;
use crate::core::tag_edit::TagPlan;
use crate::core::tag_picker::{check_row, match_rank, RowState};
use crate::core::ui::{truncate_middle, DipRect, SearchBarState, TextKey, TOOLBAR_HEIGHT_DIP};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

const CARD_W: f32 = 340.0;
const ROW_H: f32 = 26.0;
const NOTE_H: f32 = 18.0;
const VISIBLE_ROWS: usize = 8;

#[derive(Debug)]
pub struct AlbumPopup {
    kind: Kind,
    input: SearchBarState,
    rows: Vec<PickRow>,
    highlighted: usize,
    first_visible: usize,
    error: Option<String>,
    /// Marked in the Browse panel, which opens again after "Cancel".
    tags: Option<Vec<String>>,
}

#[derive(Debug)]
enum Kind {
    /// Which albums these images are in.
    Pick(Vec<PathBuf>),
    NewAlbum,
    SaveSearch(SearchFor),
    Rename(Entry),
    /// A new folder in this one.
    NewFolder(PathBuf),
    RenameFolder(PathBuf),
    /// New name for one tag, or one name for several.
    TagName(Vec<String>),
    Ask { question: String, notes: Vec<String>, answers: Vec<(String, Answer)> },
}

#[derive(Debug, Clone)]
enum Answer {
    Cancel,
    Delete(Entry),
    TakeOut { album: String, images: Vec<PathBuf> },
    Recycle(FileOp),
    RunFolderTask(FolderTask),
    ChangeTags(TagPlan),
    SaveTurns,
    DropTurns,
}

#[derive(Debug, Clone)]
struct PickRow {
    album: String,
    state: RowState,
    count: usize,
    is_new: bool,
}

impl AlbumPopup {
    fn new(kind: Kind, text: &str) -> Self {
        let mut input = SearchBarState { query: text.to_string(), ..Default::default() };
        input.open_and_focus();
        Self { kind, input, rows: Vec::new(), highlighted: 0, first_visible: 0, error: None, tags: None }
    }

    fn row_count(&self) -> usize {
        match &self.kind {
            Kind::Pick(_) => self.rows.len(),
            Kind::Ask { answers, .. } => answers.len(),
            Kind::NewAlbum
            | Kind::SaveSearch(_)
            | Kind::Rename(_)
            | Kind::NewFolder(_)
            | Kind::RenameFolder(_)
            | Kind::TagName(_) => 0,
        }
    }

    fn notes(&self) -> &[String] {
        match &self.kind {
            Kind::Ask { notes, .. } => notes,
            _ => &[],
        }
    }

    fn has_input(&self) -> bool {
        !matches!(self.kind, Kind::Ask { .. })
    }

    fn highlight(&mut self, delta: isize) {
        let last = self.row_count().saturating_sub(1);
        self.highlighted = self.highlighted.saturating_add_signed(delta).min(last);
        self.first_visible = self
            .first_visible
            .min(self.highlighted)
            .max((self.highlighted + 1).saturating_sub(VISIBLE_ROWS));
    }

    pub(crate) fn scroll(&mut self, rows: isize) {
        let max = self.row_count().saturating_sub(VISIBLE_ROWS);
        self.first_visible = self.first_visible.saturating_add_signed(rows).min(max);
    }
}

/// A title that is shortened in the name of the folder only.
fn title_with_folder(before: &str, folder: &Path, after: &str) -> String {
    let name = folder.file_name().unwrap_or(folder.as_os_str()).to_string_lossy();
    let around = format!("{before}\u{201c}\u{201d}{after}");
    let room = CARD_W - 28.0 - text_width(&around, TextStyle::Title);
    let name = fit(&name, TextStyle::Title, room, LongNames::Middle);
    format!("{before}\u{201c}{name}\u{201d}{after}")
}

struct Layout {
    card: DipRect,
    title: DipRect,
    notes: Vec<DipRect>,
    input: Option<DipRect>,
    rows: Vec<DipRect>,
    footer: DipRect,
}

fn compute_layout(popup: &AlbumPopup, client_w_dip: f32, show_toolbar: bool) -> Layout {
    let w = CARD_W.min(client_w_dip - 16.0);
    let x = (client_w_dip - w) * 0.5;
    let top = if show_toolbar { TOOLBAR_HEIGHT_DIP + 10.0 } else { 14.0 };
    let title = DipRect::new(x + 14.0, top + 8.0, w - 28.0, 22.0);
    let notes: Vec<DipRect> = (0..popup.notes().len())
        .map(|i| DipRect::new(title.left, title.bottom + 4.0 + i as f32 * NOTE_H, title.width(), NOTE_H))
        .collect();
    let input =
        popup.has_input().then(|| DipRect::new(x + 12.0, title.bottom + 6.0, w - 24.0, 30.0));
    let rows_top = input.or(notes.last().copied()).map_or(title.bottom, |i| i.bottom) + 8.0;
    // Picking has a fixed size, so that the card doesn't jump while typing.
    let shown = match popup.kind {
        Kind::Pick(_) => VISIBLE_ROWS,
        _ => popup.row_count(),
    };
    let rows: Vec<DipRect> = (0..shown)
        .map(|i| DipRect::new(x + 8.0, rows_top + i as f32 * ROW_H, w - 16.0, ROW_H))
        .collect();
    let footer_top = rows_top + shown as f32 * ROW_H + if shown > 0 { 10.0 } else { 4.0 };
    let footer = DipRect::new(x + 14.0, footer_top, w - 28.0, 18.0);
    Layout { card: DipRect::new(x, top, w, footer.bottom + 6.0 - top), title, notes, input, rows, footer }
}

/// "3 images", without counting the second file of RAW+JPEG pairs.
fn taken_out(album: &str, count: usize) -> String {
    let verb = if count == 1 { "stays" } else { "stay" };
    format!("Removed {} from {album}. The files {verb} where they are.", plural(count))
        .replace("The files stays", "The file stays")
}

/// The answer to a wish for a file operation.
#[derive(Debug, PartialEq)]
pub enum FileOpStart {
    Run(FileOp),
    /// It starts by itself once the ratings are saved.
    Waits(&'static str),
    Refused(&'static str),
    /// A popup asks the user first.
    Asking,
}

impl AppCore {
    fn show_album_popup(&mut self, kind: Kind, text: &str) {
        self.close_menus();
        self.close_popups();
        self.album_popup = Some(Box::new(AlbumPopup::new(kind, text)));
        self.refresh_album_rows();
    }

    /// Opens or closes the list of albums for the current image or the selection. Returns why if
    /// that isn't possible.
    pub fn toggle_album_picker(&mut self) -> Option<&'static str> {
        if self.album_popup.take().is_some() {
            return None;
        }
        let images = match self.file_op_targets() {
            Ok(images) => images,
            Err(message) => return Some(message),
        };
        self.albums.reload();
        self.show_album_popup(Kind::Pick(images), "");
        None
    }

    /// Lists the albums that fit what has been typed.
    fn refresh_album_rows(&mut self) {
        let Some(popup) = self.album_popup.as_mut() else { return };
        let Kind::Pick(images) = &popup.kind else { return };
        let picked: HashSet<String> = images.iter().map(|p| path_key(p)).collect();
        let typed = popup.input.query.trim().to_lowercase();
        let mut rows: Vec<(usize, PickRow)> = Vec::new();
        for album in self.albums.albums() {
            let Some(rank) = match_rank(&album.name.to_lowercase(), &typed) else { continue };
            let inside = album.images.iter().filter(|p| picked.contains(&path_key(p))).count();
            let state = match inside {
                0 => RowState::Off,
                n if n == picked.len() => RowState::On,
                _ => RowState::Mixed,
            };
            let count = album.images.len();
            rows.push((rank, PickRow { album: album.name.clone(), state, count, is_new: false }));
        }
        rows.sort_by_key(|(rank, _)| *rank);
        popup.rows = rows.into_iter().map(|(_, row)| row).collect();
        if !typed.is_empty() && self.albums.album(&typed).is_none() {
            let album = popup.input.query.trim().to_string();
            popup.rows.push(PickRow { album, state: RowState::Off, count: 0, is_new: true });
        }
        popup.highlight(0);
        popup.scroll(0);
    }

    /// Call after the albums have changed.
    pub(crate) fn albums_changed(&mut self) {
        self.refresh_album_rows();
        let Some(library) = &mut self.library else { return };
        if let Some(name) = &library.selection.album {
            if self.albums.album(name).is_none() {
                library.selection.album = None;
            }
            library.query(&self.config, &self.albums);
        }
    }

    /// `Enter` or a click on a row.
    fn confirm_album_popup(&mut self) -> PopupOutcome {
        let Some(popup) = self.album_popup.as_mut() else { return PopupOutcome::Redraw };
        let name = popup.input.query.clone();
        if let Kind::TagName(tags) = &popup.kind {
            let tags = tags.clone();
            return self.tag_name_typed(&tags, &name).unwrap_or_else(|error| {
                if let Some(popup) = self.album_popup.as_mut() {
                    popup.error = Some(error);
                }
                PopupOutcome::Redraw
            });
        }
        if let Kind::NewFolder(folder) | Kind::RenameFolder(folder) = &popup.kind {
            let (folder, is_new) = (folder.clone(), matches!(popup.kind, Kind::NewFolder(_)));
            return self.folder_name_typed(folder, &name, is_new);
        }
        let result = match &popup.kind {
            Kind::Pick(images) => {
                let Some(row) = popup.rows.get(popup.highlighted) else {
                    return PopupOutcome::Redraw;
                };
                // Ready for the next album.
                popup.input.select_all = !popup.input.query.is_empty();
                let album = row.album.clone();
                if row.state == RowState::On {
                    self.albums.remove(&album, images).map(|n| Some(taken_out(&album, n)))
                } else {
                    let added = self.albums.add(&album, images);
                    added.map(|n| Some(format!("Added {} to {album}", plural(n))))
                }
            }
            Kind::NewAlbum => self.albums.create(&name).map(|_| None),
            Kind::SaveSearch(what) => self.albums.save_search(&name, what.clone()).map(|_| None),
            Kind::Rename(entry) => {
                let renamed = self.albums.rename(entry, &name);
                if let (Ok(new), Entry::Album(old)) = (&renamed, entry)
                    && let Some(library) = &mut self.library
                    && library.selection.album.as_ref() == Some(old)
                {
                    library.selection.album = Some(new.clone());
                }
                renamed.map(|_| None)
            }
            // Handled above.
            Kind::TagName(_) | Kind::NewFolder(_) | Kind::RenameFolder(_) => return PopupOutcome::Redraw,
            Kind::Ask { answers, .. } => {
                let Some((_, answer)) = answers.get(popup.highlighted).cloned() else {
                    return PopupOutcome::Redraw;
                };
                if matches!(answer, Answer::Cancel) {
                    self.cancel_album_popup();
                    return PopupOutcome::Redraw;
                }
                self.album_popup = None;
                return self.answered(answer);
            }
        };
        match result {
            Ok(message) => {
                match message {
                    None => self.album_popup = None,
                    Some(_) => popup.error = None,
                }
                self.albums_changed();
                message.map_or(PopupOutcome::Redraw, PopupOutcome::Toast)
            }
            Err(error) => {
                popup.error = Some(error);
                PopupOutcome::Redraw
            }
        }
    }

    fn answered(&mut self, answer: Answer) -> PopupOutcome {
        let result = match answer {
            Answer::Cancel => return PopupOutcome::Redraw,
            Answer::ChangeTags(plan) => {
                self.edit_tags(Vec::new());
                return self.tag_change_confirmed(plan);
            }
            Answer::SaveTurns => return PopupOutcome::SaveTurnsAndClose,
            Answer::DropTurns => {
                self.user_transforms.clear();
                return PopupOutcome::Close;
            }
            Answer::Recycle(op) => {
                self.delete_confirmed = true;
                return PopupOutcome::FileOp(op);
            }
            Answer::RunFolderTask(task) => {
                return PopupOutcome::FileOp(task.op());
            }
            Answer::TakeOut { album, images } => {
                self.albums.remove(&album, &images).map(|n| taken_out(&album, n))
            }
            Answer::Delete(entry) => self.albums.delete(&entry).map(|()| match entry {
                Entry::Album(name) => {
                    format!("Deleted the album {name}. Its photos stay where they are.")
                }
                Entry::Search(name) => format!("Deleted the saved search {name}"),
            }),
        };
        self.albums_changed();
        PopupOutcome::Toast(result.unwrap_or_else(|error| error))
    }

    /// Decides what happens with a file operation the user wants. `running`: another one is not
    /// done yet, `unsaved`: ratings are still being written into files.
    pub fn begin_file_op(&mut self, op: FileOp, running: bool, unsaved: bool) -> FileOpStart {
        if self.asks_before_delete(&op) {
            return FileOpStart::Asking;
        }
        self.resume_file_op(op, running, unsaved)
    }

    /// Like `begin_file_op`, for one that had to wait and has been confirmed already.
    pub fn resume_file_op(&mut self, op: FileOp, running: bool, unsaved: bool) -> FileOpStart {
        if running || self.pending_file_op.is_some() {
            return FileOpStart::Refused("Another file operation is still running");
        }
        // The job knows how the images are turned on the screen, which is about to change.
        if matches!(op.kind, FileOpKind::Export(_)) && !self.turns_being_saved.is_empty() {
            return FileOpStart::Refused("Rotations are being saved, try again in a moment");
        }
        if unsaved {
            self.pending_file_op = Some(Box::new(op));
            return FileOpStart::Waits("Saving ratings first…");
        }
        if let Err(message) = self.check_library_files(&op) {
            return FileOpStart::Refused(message);
        }
        self.file_op_started(&op);
        FileOpStart::Run(op)
    }

    /// Asks before several images are deleted. In an album "delete" may just mean "not in this
    /// album", and a closed stack is more than what can be seen. `true` if the user is asked now;
    /// the operation comes back if it was meant.
    pub(crate) fn asks_before_delete(&mut self, op: &FileOp) -> bool {
        let confirmed = std::mem::take(&mut self.delete_confirmed);
        let album = self.library.as_ref().and_then(|l| l.selection.album.clone());
        if op.kind != FileOpKind::Recycle || confirmed {
            return false;
        }
        let (only_shown, stacked) = self.without_stacked(op);
        if album.is_none() && stacked == 0 && op.image_count() <= 1 {
            return false;
        }
        let bin = if cfg!(windows) { "Recycle Bin" } else { "Trash" };
        let mut answers = Vec::new();
        if let Some(album) = album {
            let label = format!("Only remove from the album {}", truncate_middle(&album, 24));
            answers.push((label, Answer::TakeOut { album, images: op.paths.clone() }));
        }
        if stacked > 0 {
            let label = format!("Only the {} shown, not the {stacked} in closed stacks", only_shown.image_count());
            answers.push((label, Answer::Recycle(only_shown)));
        }
        let all = if stacked > 0 { format!("all {} ", op.image_count()) } else { String::new() };
        answers.push((format!("Move {all}to the {bin}"), Answer::Recycle(op.clone())));
        answers.push(("Cancel".to_string(), Answer::Cancel));
        let question = format!("Delete {}?", op.describe_files());
        self.ask(question, Vec::new(), answers);
        true
    }

    /// The name of a new folder in `folder`, or the new one of `folder` itself.
    fn folder_name_typed(&mut self, folder: PathBuf, name: &str, is_new: bool) -> PopupOutcome {
        let parent = if is_new { Some(folder.as_path()) } else { folder.parent() };
        let Some(parent) = parent else { return PopupOutcome::Redraw };
        match named_folder(parent, name, (!is_new).then_some(&folder)) {
            Err(error) => {
                if let Some(popup) = self.album_popup.as_mut() {
                    popup.error = Some(error);
                }
                PopupOutcome::Redraw
            }
            Ok(to) => {
                self.album_popup = None;
                if is_new {
                    PopupOutcome::FileOp(FolderTask::Create(to).op())
                } else if to == folder {
                    PopupOutcome::Redraw
                } else {
                    PopupOutcome::FileOp(FolderTask::Move { from: folder, to }.op())
                }
            }
        }
    }

    pub(crate) fn ask_for_new_folder(&mut self, parent: PathBuf) {
        self.show_album_popup(Kind::NewFolder(parent), "");
    }

    pub(crate) fn ask_for_folder_name(&mut self, folder: PathBuf) {
        let name = folder.file_name().unwrap_or_default().to_string_lossy().into_owned();
        self.show_album_popup(Kind::RenameFolder(folder), &name);
    }

    pub(crate) fn ask_to_delete_folder(&mut self, folder: PathBuf) {
        let bin = if cfg!(windows) { "Recycle Bin" } else { "Trash" };
        let question = title_with_folder("Delete ", &folder, "?");
        let hidden = self.hidden_rejected_in_folder(&folder);
        let mut notes = vec![
            "Everything in it goes along: subfolders, and also files".to_string(),
            "that imgview doesn't show.".to_string(),
        ];
        if hidden > 0 {
            notes.push(format!("Includes {}.", crate::core::rejected_hide::hidden_rejected_phrase(hidden)));
        }
        let answers = vec![
            (format!("Move it to the {bin}"), Answer::RunFolderTask(FolderTask::Recycle(folder))),
            ("Cancel".to_string(), Answer::Cancel),
        ];
        self.ask(question, notes, answers);
    }

    pub(crate) fn ask_to_transfer_folder(&mut self, task: FolderTask, hidden: usize) {
        let phrase = crate::core::rejected_hide::hidden_rejected_phrase(hidden);
        let (question, verb, action_label) = match &task {
            FolderTask::Move { from, .. } => (title_with_folder("Move ", from, "?"), "moved", "Move folder"),
            FolderTask::Copy { from, .. } => (title_with_folder("Copy ", from, "?"), "copied", "Copy folder"),
            _ => return,
        };
        let notes = vec![
            format!("This folder contains {phrase}"),
            format!("that will be {verb} along with it."),
        ];
        let answers = vec![
            (action_label.to_string(), Answer::RunFolderTask(task)),
            ("Cancel".to_string(), Answer::Cancel),
        ];
        self.ask(question, notes, answers);
    }

    fn ask(&mut self, question: String, notes: Vec<String>, answers: Vec<(String, Answer)>) {
        self.show_album_popup(Kind::Ask { question, notes, answers }, "");
    }

    /// Asks for the name of tags that are to be renamed or merged.
    pub(crate) fn ask_for_tag_name(&mut self, tags: Vec<String>) {
        let name = tags.first().cloned().unwrap_or_default();
        self.show_album_popup(Kind::TagName(tags.clone()), &name);
        if let Some(popup) = self.album_popup.as_mut() {
            popup.tags = Some(tags);
        }
    }

    /// Without `answer` there is nothing to agree to, or not yet.
    pub(crate) fn ask_about_tags(
        &mut self,
        question: String,
        notes: Vec<String>,
        answer: Option<(String, TagPlan)>,
        marked: Vec<String>,
    ) {
        let cancel = ("Cancel".to_string(), Answer::Cancel);
        let answer = answer.map(|(label, plan)| (label, Answer::ChangeTags(plan)));
        self.ask(question, notes, answer.into_iter().chain([cancel]).collect());
        if let Some(popup) = self.album_popup.as_mut() {
            popup.tags = Some(marked);
        }
    }

    pub(crate) fn is_asking_about_tags(&self) -> bool {
        let popup = self.album_popup.as_deref();
        popup.is_some_and(|p| p.tags.is_some() && matches!(p.kind, Kind::Ask { .. }))
    }

    fn cancel_album_popup(&mut self) {
        if let Some(tags) = self.album_popup.take().and_then(|popup| popup.tags) {
            self.edit_tags(tags);
        }
    }

    /// Call before the window closes. `true` if the user is asked now whether to save rotations; the
    /// answer closes the window.
    pub fn asks_before_closing(&mut self) -> bool {
        let count = self.unsaved_turns();
        if count == 0 || !self.config.ask_to_save_rotations {
            return false;
        }
        self.settings.open = false;
        let what = if count == 1 { "it is" } else { "they are" };
        let notes = vec![format!("On the screen {what} turned, in the {} not yet.", if count == 1 { "file" } else { "files" })];
        let answers = vec![
            ("Save and close".to_string(), Answer::SaveTurns),
            ("Close without saving".to_string(), Answer::DropTurns),
            ("Cancel".to_string(), Answer::Cancel),
        ];
        self.ask(format!("Save the rotation of {}?", plural(count)), notes, answers);
        true
    }

    /// Keeps the albums up to date after a file operation. `gone` are the files no longer where
    /// they were, `moved` says where to. Returns what to warn about.
    pub fn albums_after_file_op(
        &mut self,
        kind: &FileOpKind,
        gone: &HashSet<PathBuf>,
        moved: &[(PathBuf, PathBuf)],
    ) -> Option<String> {
        if !moved.is_empty() {
            self.remember_move(moved);
        } else if matches!(kind, FileOpKind::Copy(_)) || !gone.is_empty() {
            self.last_move = None;
        }
        if *kind == FileOpKind::Recycle {
            self.tag_edits.files_deleted(gone);
        }
        if *kind != FileOpKind::Recycle {
            return self.albums_follow(moved);
        }
        let result = if gone.is_empty() { Ok(()) } else { self.albums.forget(gone) };
        self.albums_changed();
        result.err()
    }

    /// Files have been moved or renamed. Returns what to warn about.
    pub(crate) fn albums_follow(&mut self, moved: &[(PathBuf, PathBuf)]) -> Option<String> {
        if moved.is_empty() {
            return None;
        }
        for (from, to) in moved {
            if let Some(turn) = self.user_transforms.remove(from) {
                self.user_transforms.insert(to.clone(), turn);
            }
        }
        let places: HashMap<&PathBuf, &PathBuf> = moved.iter().map(|(from, to)| (from, to)).collect();
        self.tag_edits.files_moved(|path| places.get(&path.to_path_buf()).map(|to| (*to).clone()));
        let result = self.albums.follow(moved);
        self.albums_changed();
        result.err()
    }

    // ------------------------------------------------------------------------
    // Sidebar
    // ------------------------------------------------------------------------

    /// What the library shows right now, to be saved.
    pub(crate) fn current_search(&self) -> SearchFor {
        let Selection { folder, album, without, tags, dates, cameras, lenses, ranges, all_tags, not } = self.chosen();
        SearchFor {
            folder,
            album,
            without,
            tags,
            dates,
            cameras,
            lenses,
            ranges,
            options: self.folder_index.filter.options().collect(),
            text: self.folder_index.search_query.trim().to_string(),
            all_tags,
            not,
            not_options: self.folder_index.filter.not.clone(),
        }
    }

    pub(crate) fn ask_for_new_album(&mut self) {
        self.show_album_popup(Kind::NewAlbum, "");
    }

    pub(crate) fn ask_to_save_search(&mut self) -> SidebarOutcome {
        let what = self.current_search();
        if what == SearchFor::default() {
            return SidebarOutcome::Toast(
                "Choose what to see first, for example a tag or 5 stars".into(),
            );
        }
        self.show_album_popup(Kind::SaveSearch(what), "");
        SidebarOutcome::Redraw
    }

    pub(crate) fn open_search(&mut self, name: &str) -> SidebarOutcome {
        let Some(what) = self.albums.search(name).map(|s| s.what.clone()) else {
            return SidebarOutcome::Redraw;
        };
        // Showing more than what was saved would be misleading.
        let folders = self.config.library();
        if what.folder.as_ref().is_some_and(|f| !folders.leads_to(f)) {
            return SidebarOutcome::Toast("The folder of this search isn't in the library".into());
        }
        if what.album.as_ref().is_some_and(|a| self.albums.album(a).is_none()) {
            return SidebarOutcome::Toast("The album of this search no longer exists".into());
        }
        self.clear_filters();
        self.forget_selected_images();
        for option in &what.options {
            if !self.folder_index.filter.is_checked(*option) {
                self.folder_index.filter.toggle(*option);
            }
        }
        for option in what.not_options {
            self.folder_index.filter.choose(option, true);
        }
        self.search_bar.open = !what.text.is_empty();
        self.search_bar.cursor = what.text.chars().count();
        self.search_bar.query.clone_from(&what.text);
        self.folder_index.search_query = what.text;
        if let Some(library) = &mut self.library {
            library.selection = Selection {
                folder: what.folder,
                album: what.album,
                without: what.without,
                tags: what.tags,
                dates: what.dates,
                cameras: what.cameras,
                lenses: what.lenses,
                ranges: what.ranges,
                all_tags: what.all_tags,
                not: what.not,
            };
            library.query(&self.config, &self.albums);
        }
        SidebarOutcome::RebuildFilter
    }

    /// Runs an entry of a context menu that has to do with the library or its albums.
    pub fn library_command(&mut self, command: LibraryCommand) -> PopupOutcome {
        match command {
            LibraryCommand::LeaveOutFolder
            | LibraryCommand::RemoveFolder
            | LibraryCommand::RestoreFolders
            | LibraryCommand::LocateFolder
            | LibraryCommand::RevealFolder
            | LibraryCommand::CopyFolderPath
            | LibraryCommand::NewFolder
            | LibraryCommand::RenameFolder
            | LibraryCommand::CopyFolder
            | LibraryCommand::MoveFolder
            | LibraryCommand::DeleteFolder => self.folder_command(command),
            LibraryCommand::Rename => {
                if let Some(entry) = self.take_menu_entry() {
                    let name = entry.name().to_string();
                    self.show_album_popup(Kind::Rename(entry), &name);
                }
                PopupOutcome::Redraw
            }
            LibraryCommand::Delete => {
                let Some(entry) = self.take_menu_entry() else { return PopupOutcome::Redraw };
                let (what, note) = match &entry {
                    Entry::Album(_) => ("album", "Delete the album, keep its photos"),
                    Entry::Search(_) => ("search", "Delete the saved search"),
                };
                let question = format!("Delete the {what} {}?", truncate_middle(entry.name(), 24));
                let answers = vec![
                    (note.to_string(), Answer::Delete(entry)),
                    ("Cancel".to_string(), Answer::Cancel),
                ];
                self.ask(question, Vec::new(), answers);
                PopupOutcome::Redraw
            }
            LibraryCommand::ForgetMissing => {
                let Some((album, images)) = self.missing_in_album() else {
                    return PopupOutcome::Redraw;
                };
                let images = images.to_vec();
                let question = format!("Forget {} that can't be found?", plural(images.len()));
                let answers = vec![
                    ("Cancel, the drive may not be connected".to_string(), Answer::Cancel),
                    ("Remove them from the album".to_string(), Answer::TakeOut { album, images }),
                ];
                self.ask(question, Vec::new(), answers);
                PopupOutcome::Redraw
            }
            LibraryCommand::TakeOut => {
                let album = self.library.as_ref().and_then(|l| l.selection.album.clone());
                let Some(album) = album else { return PopupOutcome::Redraw };
                match self.file_op_targets() {
                    Ok(images) => self.answered(Answer::TakeOut { album, images }),
                    Err(message) => PopupOutcome::Toast(message.into()),
                }
            }
        }
    }

    // ------------------------------------------------------------------------
    // Input and drawing
    // ------------------------------------------------------------------------

    pub(crate) fn album_popup_key(&mut self, key: &TextKey) -> PopupOutcome {
        let Some(popup) = self.album_popup.as_mut() else { return PopupOutcome::Redraw };
        match key {
            TextKey::Escape => self.cancel_album_popup(),
            TextKey::Up => popup.highlight(-1),
            TextKey::Down => popup.highlight(1),
            TextKey::Enter => return self.confirm_album_popup(),
            _ if !popup.has_input() => {}
            _ => {
                if popup.input.edit(key) {
                    popup.error = None;
                    (popup.highlighted, popup.first_visible) = (0, 0);
                    self.refresh_album_rows();
                }
            }
        }
        PopupOutcome::Redraw
    }

    fn album_row_at(&self, client_w_dip: f32, x: f32, y: f32) -> Option<usize> {
        let popup = self.album_popup.as_deref()?;
        let layout = compute_layout(popup, client_w_dip, self.is_toolbar_shown());
        let slot = layout.rows.iter().position(|row| row.contains(x, y))?;
        Some(popup.first_visible + slot).filter(|row| *row < popup.row_count())
    }

    pub(crate) fn album_popup_hover(&mut self, client_w_dip: f32, x: f32, y: f32) -> bool {
        match (self.album_row_at(client_w_dip, x, y), self.album_popup.as_mut()) {
            (Some(row), Some(popup)) => std::mem::replace(&mut popup.highlighted, row) != row,
            _ => false,
        }
    }

    pub(crate) fn album_popup_click(&mut self, client_w_dip: f32, x: f32, y: f32) -> PopupOutcome {
        if let Some(row) = self.album_row_at(client_w_dip, x, y) {
            if let Some(popup) = self.album_popup.as_mut() {
                popup.highlighted = row;
            }
            return self.confirm_album_popup();
        }
        if let Some(popup) = &self.album_popup
            && !compute_layout(popup, client_w_dip, self.is_toolbar_shown()).card.contains(x, y)
        {
            self.album_popup = None;
        }
        PopupOutcome::Redraw
    }

    pub(crate) fn album_popup_panel(&self, client_w_dip: f32) -> Option<Panel> {
        let popup = self.album_popup.as_deref()?;
        let layout = compute_layout(popup, client_w_dip, self.is_toolbar_shown());
        let mut p = Panel::new(layout.card);
        let (title, placeholder, hint) = match &popup.kind {
            Kind::Pick(images) => {
                let pairs = self.file_op(FileOpKind::Recycle, images.clone()).pairs;
                (
                    format!("Albums of {}", plural(images.len() - pairs)),
                    "Find or create an album",
                    "\u{2191}\u{2193} Enter toggle  •  Esc close",
                )
            }
            Kind::NewAlbum => ("New album".into(), "Name", "Enter create  •  Esc close"),
            Kind::SaveSearch(_) => ("Save this search".into(), "Name", "Enter save  •  Esc close"),
            Kind::Rename(entry) => (
                format!("Rename {}", truncate_middle(entry.name(), 30)),
                "Name",
                "Enter rename  •  Esc close",
            ),
            Kind::NewFolder(parent) => (
                title_with_folder("New folder in ", parent, ""),
                "Name",
                "Enter create  •  Esc close",
            ),
            Kind::RenameFolder(folder) => (
                title_with_folder("Rename ", folder, ""),
                "Name",
                "Enter rename  •  Esc close",
            ),
            Kind::TagName(tags) => (
                match tags.as_slice() {
                    [tag] => format!("Rename {}", truncate_middle(tag, 30)),
                    _ => format!("Merge {} tags into", tags.len()),
                },
                "Name, for example Places/Austria",
                "Enter next  •  Esc back",
            ),
            Kind::Ask { question, .. } => {
                (question.clone(), "", "\u{2191}\u{2193} Enter choose  •  Esc cancel")
            }
        };
        p.text(layout.title, title, TextStyle::Title, Ink::Text);
        for (rect, note) in layout.notes.iter().zip(popup.notes()) {
            p.text(*rect, note.clone(), TextStyle::Small, Ink::Muted);
        }
        if let Some(i) = layout.input {
            let border = if popup.error.is_some() { Ink::Red } else { Ink::AccentBorder };
            p.boxed(i, 6.0, Some(Ink::Pill), Some((border, 1.2)));
            p.shapes.push(Shape::Input {
                rect: DipRect::new(i.left + 9.0, i.top, i.width() - 18.0, i.height()),
                text: popup.input.query.clone(),
                placeholder: placeholder.to_string(),
                cursor: popup.input.cursor,
                select_all: popup.input.select_all,
                focused: true,
            });
        }
        for (slot, r) in layout.rows.iter().enumerate() {
            let index = popup.first_visible + slot;
            let on = index == popup.highlighted;
            match &popup.kind {
                Kind::Pick(_) => {
                    let Some(row) = popup.rows.get(index) else { break };
                    let label = if row.is_new {
                        format!("Create \u{201c}{}\u{201d}", truncate_middle(&row.album, 34))
                    } else {
                        truncate_middle(&row.album, 38)
                    };
                    let state = (!row.is_new).then_some(row.state);
                    check_row(&mut p, *r, on, state, label, row.count);
                }
                Kind::Ask { answers, .. } => {
                    let Some((label, _)) = answers.get(index) else { break };
                    if on {
                        p.boxed(*r, 5.0, Some(Ink::Hover), None);
                    }
                    let ink = if on { Ink::Text } else { Ink::Muted };
                    let rect = DipRect::new(r.left + 8.0, r.top, r.width() - 16.0, r.height());
                    p.text(rect, label.clone(), TextStyle::Small, ink);
                }
                Kind::NewAlbum
                | Kind::SaveSearch(_)
                | Kind::Rename(_)
                | Kind::NewFolder(_)
                | Kind::RenameFolder(_)
                | Kind::TagName(_) => {}
            }
        }
        if matches!(popup.kind, Kind::Pick(_)) && popup.rows.is_empty() {
            let text = "No albums yet, type a name to create one";
            p.text(layout.rows[0], text, TextStyle::SmallCenter, Ink::Muted);
        }
        match &popup.error {
            None => p.footer(layout.footer, hint),
            Some(error) => {
                p.footer(layout.footer, "");
                let error = fit(error, TextStyle::Small, layout.footer.width(), LongNames::Middle);
                p.text(layout.footer, error, TextStyle::Small, Ink::Red);
            }
        }
        Some(p)
    }

    /// The album that is shown and its images that aren't where they were.
    pub(crate) fn missing_in_album(&self) -> Option<(String, &[PathBuf])> {
        let library = self.library.as_ref()?;
        let album = library.selection.album.clone()?;
        let missing = library.missing();
        (!missing.is_empty()).then_some((album, missing))
    }

}

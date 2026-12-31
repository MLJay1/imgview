//! The library: images of many folders shown together in the folder overview, with a sidebar to
//! choose one of them, an album or a saved search. Exists only while it is open; closing it ends its thread and frees
//! everything. Tags, dates and cameras are chosen in `browse`.

use crate::core::albums::{Album, AlbumImages, AlbumStore, Entry, SavedSearch};
use crate::core::app::AppCore;
use crate::core::browse::without_label;
use crate::core::catalog::{
    cache_dir, is_as_shown, CatalogEvent, CatalogWorker, Facet, FacetNode, KnownPhoto, LibraryView,
    Selection,
};
use crate::core::config::{Action, AppConfig, PanelId, PanelSide, RemoveButton};
use crate::core::dates::date_text;
use crate::core::drag::DropTarget;
use crate::core::fit::{fit, fit_path, text_width};
use crate::core::folder_ops::FolderTask;
use crate::core::library_folders::{Added, FolderMoves, LibraryFolders};
use crate::core::menu::{MenuCommand, MenuEntry};
use crate::core::metadata::MetadataWorker;
use crate::core::paint::{Ink, Panel, Shape, TextStyle};
use crate::core::panels::UiFocus;
use crate::core::overview::{FileOp, FileOpKind};
use crate::core::popup::PopupOutcome;
use crate::core::thumb_cache::decode_cached_thumbnail;
use crate::core::thumbnails::{decode_overview_thumbnail, DecodedThumbnail};
use crate::core::ui::{truncate_middle, DipRect, TextKey, TooltipState};
use crate::core::video::is_video;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::Arc;
use std::time::{Duration, Instant};

const ROW_H: f32 = 24.0;
const INDENT: f32 = 12.0;
const TITLE_H: f32 = 36.0;
const STATUS_H: f32 = 26.0;
/// Looking for changes when the window is activated happens at most this often.
const RESCAN_GAP: Duration = Duration::from_secs(5);
/// The library thread may see what we wrote to a file up to this much later.
const OWN_WRITE_TIME: Duration = Duration::from_secs(2);
/// And has read it again after this time.
const OWN_WRITE_READ_TIME: Duration = Duration::from_secs(10);

/// Never reused, so answers to an older question can be told apart.
pub(crate) fn next_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Message of the library thread. `library` tells which one sent it: another may be open by now.
#[derive(Debug)]
pub struct LibraryMessage {
    library: u64,
    event: CatalogEvent,
}

pub struct LibraryCore {
    id: u64,
    pub(crate) worker: CatalogWorker,
    query_id: u64,
    pub selection: Selection,
    /// Folders, tags, dates and cameras, in this order.
    pub(crate) nodes: Vec<FacetNode>,
    /// Those of the whole library, whatever is chosen.
    pub(crate) all_tags: Vec<FacetNode>,
    /// Folders that show what is below them.
    pub(crate) expanded: HashSet<Facet>,
    /// Grid scroll position remembered per folder until the library is closed.
    folder_scrolls: HashMap<PathBuf, f32>,
    /// Scroll position to apply when the next library view arrives.
    pending_scroll: Option<f32>,
    /// A `worker.show` query is currently awaiting its matching `CatalogEvent::View`.
    query_in_flight: bool,
    /// `Ctrl+Tab` moved to another folder without sending a query yet (coalesced while held).
    query_deferred: bool,
    /// True while `Ctrl+Tab` / `Ctrl+Shift+Tab` is being held down (auto-repeating).
    folder_cycle_held: bool,
    scroll: f32,
    /// Height of the list when it was used last.
    list_h: f32,
    /// Keyboard-focused sidebar row index when the Folders panel has focus.
    pub focused_row: Option<usize>,
    hovered: Option<SidebarHit>,
    /// What the open context menu is about.
    menu_target: Option<MenuTarget>,
    /// Images read so far while the folders are being checked.
    progress: Option<usize>,
    unverified: HashSet<PathBuf>,
    /// What the files looked like when they were read.
    stamps: HashMap<u64, u64>,
    /// When we last wrote to a file. By path, as cameras use the same names again and again.
    own_writes: HashMap<PathBuf, Instant>,
    total: usize,
    /// See `LibraryView::unknown`.
    pub(crate) unknown: usize,
    /// Images of the album that weren't found.
    missing: Vec<PathBuf>,
    /// Rejected photos across the whole library (for whole-folder confirmation counts).
    pub(crate) rejected_paths: Vec<PathBuf>,
    loaded: bool,
    last_scan: Instant,
    /// What the user is choosing another folder for.
    asked_for: Option<(PathBuf, FolderQuestion)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum SidebarHit {
    AddFolder,
    Import,
    All,
    Node(Facet),
    Expander(Facet),
    /// Takes a folder out of the library.
    Remove(PathBuf),
    NewAlbum,
    SaveSearch,
    Saved(Entry),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum MenuTarget {
    Folder(PathBuf),
    Entry(Entry),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FolderQuestion {
    /// Where is this folder now?
    Locate,
    CopyTo,
    MoveTo,
}

/// Context menu entries that only have to do with the library.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LibraryCommand {
    /// These act on what `AppCore::sidebar_menu` was opened for.
    /// Shows everything but this folder, or this one again as well.
    LeaveOutFolder,
    RemoveFolder,
    /// Brings back the folders below it that were removed.
    RestoreFolders,
    /// Asks where a missing folder is now.
    LocateFolder,
    RevealFolder,
    CopyFolderPath,
    /// These change the folder itself.
    NewFolder,
    RenameFolder,
    CopyFolder,
    MoveFolder,
    DeleteFolder,
    /// Of an album or saved search.
    Rename,
    Delete,
    ForgetMissing,
    /// Takes the selected images out of the album.
    TakeOut,
}

enum Row<'a> {
    All,
    Node(&'a FacetNode),
    Hint(&'static str),
    /// Heading with a button to add something below it.
    Caption(&'static str, SidebarHit),
    Album(&'a Album),
    Search(&'a SavedSearch),
}

/// How to get to the view that a shortcut, button or menu entry stands for.
#[derive(Debug, PartialEq, Eq)]
pub enum ViewChange {
    /// Shows the images of the folder or of the open library as a grid.
    OpenGrid,
    /// Back to the image.
    CloseGrid,
    OpenLibrary(Selection),
    /// Back from the library to the image and its folder.
    LeaveLibrary,
    /// From the library to the overview of the folder this image is in.
    FolderOf(PathBuf),
    Refused(&'static str),
}

/// What the window has to do after a click in the sidebar.
#[derive(Debug, PartialEq, Eq)]
pub enum SidebarOutcome {
    /// The click was somewhere else.
    Outside,
    Redraw,
    RebuildFilter,
    /// Ask for a folder and pass it to `add_library_folder`.
    PickFolder,
    /// The same as `Action::ImportPhotos`.
    Import,
    Toast(String),
    /// As in `PopupOutcome`.
    UndoToast(String),
}

#[derive(Debug, Default)]
pub struct LibraryEffects {
    /// The images shown have changed.
    pub items_changed: bool,
    pub redraw: bool,
    /// Rewritten by another program: treat like a report of the folder watcher.
    pub changed_files: Vec<PathBuf>,
    pub toast: Option<String>,
}

/// Kinds of entries by their place in `LibraryView::nodes`.
pub(crate) fn section_of(facet: &Facet) -> usize {
    match facet {
        Facet::Folder(_) | Facet::Without(_) => 0,
        Facet::Tag(_) | Facet::Label(_) => 1,
        Facet::Date(_) => 2,
        Facet::Camera(_) | Facet::Lens(_) | Facet::Range(_) => 3,
        Facet::Album(_) => 4,
    }
}

/// Entries whose parents are all expanded.
pub(crate) fn visible_nodes<'a>(
    nodes: impl Iterator<Item = &'a FacetNode>,
    is_expanded: impl Fn(&Facet) -> bool,
) -> Vec<&'a FacetNode> {
    // Entries deeper than this belong to a collapsed one.
    let mut hidden_below = u8::MAX;
    nodes
        .filter(|node| {
            let visible = node.depth <= hidden_below;
            if visible {
                hidden_below = if is_expanded(&node.facet) { u8::MAX } else { node.depth };
            }
            visible
        })
        .collect()
}

impl LibraryCore {
    pub fn is_scanning(&self) -> bool {
        self.progress.is_some()
    }

    fn rows<'a>(&'a self, has_folders: bool, albums: &'a AlbumStore) -> Vec<Row<'a>> {
        let folders = self.nodes.iter().filter(|n| section_of(&n.facet) == 0);
        let mut rows = vec![Row::All];
        rows.extend(visible_nodes(folders, |f| self.expanded.contains(f)).into_iter().map(Row::Node));
        if !has_folders {
            rows.push(Row::Hint("Add the folders your photos"));
            rows.push(Row::Hint("are in to see them all here."));
        }
        rows.push(Row::Caption("ALBUMS", SidebarHit::NewAlbum));
        if albums.unreadable {
            rows.push(Row::Hint("albums.json can't be read"));
        }
        rows.extend(albums.albums().iter().map(Row::Album));
        rows.push(Row::Caption("SAVED SEARCHES", SidebarHit::SaveSearch));
        rows.extend(albums.searches().iter().map(Row::Search));
        rows
    }

    pub(crate) fn query(&mut self, config: &AppConfig, albums: &AlbumStore) {
        self.query_id = next_id();
        self.query_in_flight = true;
        self.query_deferred = false;
        let album = self.selection.album.as_ref().map(|name| {
            Arc::new(AlbumImages::new(albums.album(name).map_or(&[], |a| a.images.as_slice())))
        });
        let (order, bursts) = (config.sort_order(), config.stack_bursts);
        self.worker.show(self.query_id, self.selection.clone(), album, order, bursts);
    }

    pub(crate) fn find_tagged(&self, id: u64, tags: Vec<String>) {
        self.worker.find_tagged(id, tags);
    }

    pub(crate) fn known_photos(&self) -> Receiver<Vec<KnownPhoto>> {
        self.worker.known_photos()
    }

    pub(crate) fn forget_hover(&mut self) {
        self.hovered = None;
    }

    /// Images of the album that weren't found, once all folders have been looked at.
    pub(crate) fn missing(&self) -> &[PathBuf] {
        if self.progress.is_none() { &self.missing } else { &[] }
    }
}

struct Layout {
    card: DipRect,
    side: PanelSide,
    add: DipRect,
    close: DipRect,
    list: DipRect,
    status: DipRect,
    import: DipRect,
}

impl Layout {
    fn new(rect: DipRect, close: DipRect, side: PanelSide) -> Self {
        let w = rect.width();
        let add_w = if w < 220.0 { 52.0 } else { 86.0 };
        let add_right = close.left - 4.0;
        let list_h = (rect.height() - TITLE_H - STATUS_H).max(0.0);
        Self {
            card: rect,
            side,
            add: DipRect::new(add_right - add_w, rect.top + 6.0, add_w, 24.0),
            close,
            list: DipRect::new(rect.left, rect.top + TITLE_H, w, list_h),
            status: DipRect::new(
                rect.left + 10.0,
                rect.bottom - STATUS_H,
                (w - 80.0).max(20.0),
                STATUS_H,
            ),
            import: DipRect::new(rect.right - 66.0, rect.bottom - STATUS_H + 2.0, 58.0, 21.0),
        }
    }

    fn row(&self, index: usize, scroll: f32) -> DipRect {
        let y = self.list.top + index as f32 * ROW_H - scroll;
        DipRect::new(self.card.left + 6.0, y, (self.card.width() - 12.0).max(20.0), ROW_H)
    }

    fn max_scroll(&self, rows: usize) -> f32 {
        (rows as f32 * ROW_H + 8.0 - self.list.height()).max(0.0)
    }
}

/// Left edge of the text of a tree entry; the arrow is before it.
fn text_left(row: DipRect, depth: u8) -> f32 {
    row.left + 18.0 + f32::from(depth.min(8)) * INDENT
}

fn node_label(node: &FacetNode, selection: &Selection) -> String {
    let is_left_out = |f: &PathBuf| selection.without.contains(f);
    match &node.facet {
        _ if node.offline => format!("{} (not available)", node.label),
        Facet::Folder(f) if is_left_out(f) => format!("{} (excluded)", node.label),
        _ => node.label.clone(),
    }
}

pub(crate) fn quoted_name(folder: &Path) -> String {
    let name = folder.file_name().unwrap_or(folder.as_os_str()).to_string_lossy();
    format!("\u{201c}{}\u{201d}", truncate_middle(&name, 32))
}

fn remove_button(row: DipRect) -> DipRect {
    DipRect::new(row.right - 22.0, row.top + 2.0, 20.0, 20.0)
}

impl AppCore {
    /// What to do for `Action::ToggleOverview` or `Action::ToggleLibrary`. If only one of the
    /// views is offered, both open that one. `busy`: files are being moved or copied.
    pub fn view_change(&self, action: Action, busy: bool) -> ViewChange {
        const BUSY: &str = "Another file operation is still running";
        let views = self.config.grid_views;
        let wants_library = match action {
            Action::ToggleLibrary => views.has_library(),
            _ => !views.has_overview(),
        };
        let in_grid = self.overview.is_some();
        match (wants_library, self.library.is_some()) {
            (true, true) if in_grid => ViewChange::LeaveLibrary,
            (true, true) => ViewChange::OpenGrid,
            (true, false) if busy => ViewChange::Refused(BUSY),
            (true, false) => {
                let mut selection = Selection::default();
                if action == Action::ToggleOverview {
                    let folder = self.current_path.as_deref().and_then(Path::parent);
                    let folders = self.config.library();
                    selection.folder =
                        folder.filter(|folder| folders.contains(folder)).map(Path::to_path_buf);
                }
                ViewChange::OpenLibrary(selection)
            }
            (false, false) if in_grid => ViewChange::CloseGrid,
            (false, false) => ViewChange::OpenGrid,
            (false, true) if busy => ViewChange::Refused(BUSY),
            (false, true) => {
                let picked = self.overview_focused_path().filter(|_| in_grid);
                if picked.as_deref().is_some_and(is_video) {
                    return ViewChange::Refused("Select an image to see its folder, not a video");
                }
                match picked.or_else(|| self.current_path.clone()) {
                    Some(image) => ViewChange::FolderOf(image),
                    None => ViewChange::Refused("Select an image first to see its folder"),
                }
            }
        }
    }

    /// Afterwards no folder is loaded.
    pub fn leave_library(&mut self) {
        self.library = None;
        self.panels.drag = None;
        self.panels.focus = UiFocus::Grid;
        self.panels.tab_hidden = None;
        self.rejected_hide.reset_for_view_change();
        self.folder_index.clear(PathBuf::new());
        self.folder_index.folder = None;
    }

    /// Opens the library in place of the current folder. `send` delivers messages to the window,
    /// which passes them to `handle_library_message`.
    pub fn open_library(
        &mut self,
        meta_worker: &MetadataWorker,
        selection: Selection,
        send: impl Fn(LibraryMessage) + Send + 'static,
    ) {
        self.clear_per_folder_state(meta_worker);
        self.folder_index.clear(PathBuf::new());
        self.folder_index.folder = None;
        let id = next_id();
        let roots = self.config.library_folders.clone();
        let index = cache_dir().filter(|_| !cfg!(test)).map(|dir| dir.join("library-index.json"));
        let worker = CatalogWorker::start(index, self.config.library(), move |event| {
            send(LibraryMessage { library: id, event });
        });
        let mut library = LibraryCore {
            id,
            worker,
            query_id: 0,
            // The way to the chosen folder is open as well.
            expanded: selection
                .folder
                .iter()
                .flat_map(|f| f.ancestors().skip(1))
                .filter(|f| roots.iter().any(|root| f.starts_with(root)))
                .map(Path::to_path_buf)
                .chain(roots.iter().cloned())
                .map(Facet::Folder)
                .collect(),
            selection,
            nodes: Vec::new(),
            all_tags: Vec::new(),
            folder_scrolls: HashMap::new(),
            pending_scroll: None,
            query_in_flight: false,
            query_deferred: false,
            folder_cycle_held: false,
            scroll: 0.0,
            list_h: 0.0,
            focused_row: None,
            hovered: None,
            menu_target: None,
            progress: None,
            unverified: HashSet::new(),
            stamps: HashMap::new(),
            own_writes: HashMap::new(),
            total: 0,
            unknown: 0,
            missing: Vec::new(),
            rejected_paths: Vec::new(),
            loaded: false,
            last_scan: Instant::now(),
            asked_for: None,
        };
        self.albums.reload();
        library.query(&self.config, &self.albums);
        self.library = Some(Box::new(library));
    }

    /// Whether `path` is shown as part of the open library; if so, makes it the active image.
    /// Otherwise closes the library, and the caller loads the folder of `path`.
    pub fn activate_in_library(&mut self, path: &Path) -> bool {
        let Some(library) = &self.library else {
            return false;
        };
        let index = &self.folder_index;
        let is_active = index.current_index.and_then(|i| index.items.get(i)).is_some_and(|p| p == path);
        if is_active || index.all_items.iter().any(|p| p == path) {
            library.worker.pause_briefly();
            if !is_active {
                self.folder_index.set_active_path(path);
            }
            return true;
        }
        self.library = None;
        false
    }

    pub fn handle_library_message(
        &mut self,
        meta_worker: &MetadataWorker,
        message: LibraryMessage,
    ) -> LibraryEffects {
        let mut fx = LibraryEffects::default();
        // This also concerns the albums, so it counts even if the library has been closed since.
        if let CatalogEvent::Moved(moves) = &message.event {
            fx.toast = self.follow_moved_folders(moves);
            fx.redraw = true;
            return fx;
        }
        let Some(library) = self.library.as_mut().filter(|l| l.id == message.library) else {
            return fx;
        };
        match message.event {
            CatalogEvent::Progress(progress) => {
                library.progress = progress;
                fx.redraw = true;
            }
            CatalogEvent::Changed(mut paths) => {
                let own = &library.own_writes;
                paths.retain(|p| {
                    own.get(p).is_none_or(|at| at.elapsed() >= OWN_WRITE_TIME)
                        && !meta_worker.has_pending_write_for(p)
                });
                fx.changed_files = paths;
            }
            CatalogEvent::View(view) if view.query_id == library.query_id => {
                library.query_in_flight = false;
                let flush_next = library.query_deferred && !library.folder_cycle_held;
                if flush_next {
                    library.query(&self.config, &self.albums);
                    fx.redraw = true;
                } else {
                    self.apply_library_view(meta_worker, *view);
                    fx.items_changed = true;
                }
            }
            // The answer to an earlier choice.
            CatalogEvent::View(_) => {}
            CatalogEvent::Tagged(found) => {
                self.tagged_photos_found(*found);
                fx.redraw = true;
            }
            CatalogEvent::NotLocated { from, to } => {
                let (from, to) = (quoted_name(&from), quoted_name(&to));
                fx.toast = Some(format!("Nothing was changed: {to} doesn't have the photos of {from}"));
            }
            CatalogEvent::Details(reply) => {
                if self.apply_library_details(*reply) {
                    fx.redraw = true;
                }
            }
            CatalogEvent::Moved(_) => {}
        }
        fx
    }

    /// Albums, saved searches and settings keep pointing at folders that are somewhere else now.
    /// Returns what to tell the user, if any of them were concerned.
    fn follow_moved_folders(&mut self, moves: &[(PathBuf, PathBuf)]) -> Option<String> {
        let concerned = match self.follow_folders(&FolderMoves::new(moves)) {
            Ok(concerned) => concerned,
            Err(error) => return Some(error),
        };
        concerned.then(|| match moves {
            [(from, to)] if from.file_name() == to.file_name() => {
                let above = to.parent().unwrap_or(to);
                format!("{} is in {} now. The library and albums follow it.", quoted_name(from), quoted_name(above))
            }
            [(from, to)] => {
                format!("{} is {} now. The library and albums follow it.", quoted_name(from), quoted_name(to))
            }
            _ => format!("{} folders were moved or renamed. The library and albums follow them.", moves.len()),
        })
    }

    /// Whether the library, an album or a search was concerned, or what went wrong.
    pub(crate) fn follow_folders(&mut self, places: &FolderMoves) -> Result<bool, String> {
        self.tag_edits.folders_moved(places);
        let albums = self.albums.follow_folders(places);
        let mut folders = self.config.library();
        let library_changed = folders.follow(places);
        let import_changed = self.config.import_folder.as_mut().is_some_and(|f| places.follow(f));
        if library_changed {
            self.config.set_library(folders);
            self.folder_undo = None;
        }
        if library_changed || import_changed {
            self.save_config();
        }
        if let Some(library) = &mut self.library {
            let Selection { folder, without, .. } = &mut library.selection;
            let mut any = false;
            for folder in folder.iter_mut().chain(without) {
                any |= places.follow(folder);
            }
            if any {
                library.query(&self.config, &self.albums);
            }
            let expanded = std::mem::take(&mut library.expanded).into_iter().map(|facet| match facet {
                Facet::Folder(mut folder) => {
                    places.follow(&mut folder);
                    Facet::Folder(folder)
                }
                other => other,
            });
            library.expanded = expanded.collect();
            let scrolls = std::mem::take(&mut library.folder_scrolls).into_iter().map(|(mut path, y)| {
                places.follow(&mut path);
                (path, y)
            });
            library.folder_scrolls = scrolls.collect();
        }
        if library_changed {
            self.sync_library_folders();
        }
        self.albums_changed();
        albums.map(|concerned| concerned || library_changed)
    }

    /// The answer to `PopupOutcome::AskFolder`.
    #[must_use]
    pub fn folder_chosen(&mut self, chosen: PathBuf) -> PopupOutcome {
        if self.import.is_some() {
            self.import_folder_chosen(chosen);
            return PopupOutcome::Redraw;
        }
        let asked_for = self.library.as_mut().and_then(|l| l.asked_for.take());
        let Some((folder, question)) = asked_for else { return PopupOutcome::Redraw };
        match question {
            FolderQuestion::Locate => {
                if let Some(library) = &self.library {
                    library.worker.locate(folder, chosen);
                }
                PopupOutcome::Redraw
            }
            FolderQuestion::CopyTo => self.transfer_folder(folder, &chosen, true),
            FolderQuestion::MoveTo => self.transfer_folder(folder, &chosen, false),
        }
    }

    /// Runs a command for the folder that the context menu was opened for.
    pub(crate) fn folder_command(&mut self, command: LibraryCommand) -> PopupOutcome {
        let Some(folder) = self.take_menu_folder() else { return PopupOutcome::Redraw };
        let mut ask = |title, question| {
            let start = folder.parent().map(Into::into);
            if let Some(library) = &mut self.library {
                library.asked_for = Some((folder.clone(), question));
            }
            PopupOutcome::AskFolder(title, start)
        };
        match command {
            LibraryCommand::LeaveOutFolder => {
                self.leave_out_folder(folder);
                PopupOutcome::Redraw
            }
            LibraryCommand::LocateFolder => ask("Where is this folder now?", FolderQuestion::Locate),
            LibraryCommand::CopyFolder => ask("Copy the folder to…", FolderQuestion::CopyTo),
            LibraryCommand::MoveFolder => ask("Move the folder to…", FolderQuestion::MoveTo),
            LibraryCommand::RevealFolder => PopupOutcome::Reveal(folder),
            LibraryCommand::CopyFolderPath => PopupOutcome::CopyPath(folder),
            LibraryCommand::RemoveFolder => {
                PopupOutcome::UndoToast(self.remove_library_folder(&folder))
            }
            LibraryCommand::RestoreFolders => PopupOutcome::Toast(self.add_library_folder(folder)),
            LibraryCommand::NewFolder => {
                self.ask_for_new_folder(folder);
                PopupOutcome::Redraw
            }
            LibraryCommand::RenameFolder => {
                self.ask_for_folder_name(folder);
                PopupOutcome::Redraw
            }
            LibraryCommand::DeleteFolder => {
                self.ask_to_delete_folder(folder);
                PopupOutcome::Redraw
            }
            LibraryCommand::Rename
            | LibraryCommand::Delete
            | LibraryCommand::ForgetMissing
            | LibraryCommand::TakeOut => PopupOutcome::Redraw,
        }
    }

    fn apply_library_view(&mut self, meta_worker: &MetadataWorker, view: LibraryView) {
        let Some(library) = self.library.as_mut() else { return };
        library.nodes = view.nodes;
        library.all_tags = view.all_tags;
        library.total = view.total;
        library.unknown = view.unknown;
        library.missing = view.missing;
        library.rejected_paths = view.rejected_paths;
        library.unverified = view.unverified;
        library.stamps = view.stamps;
        library.loaded = true;
        let pending_scroll = library.pending_scroll.take();
        // What we know already is at least as recent. Changes by other programs are reported
        // separately and remove the entry first.
        let just_written =
            |path: &PathBuf| library.own_writes.get(path).is_some_and(|at| at.elapsed() < OWN_WRITE_READ_TIME);
        for (path, meta) in view.metas {
            // The library may not have read it again yet. It is read from the file when needed.
            if self.tag_edits.is_waiting(&path) || just_written(&path) {
                continue;
            }
            self.unreadable_ratings.remove(&path);
            self.rating_cache.entry(path).or_insert(meta);
        }
        for path in view.unreadable {
            if !self.rating_cache.contains_key(&path) && !meta_worker.has_pending_write_for(&path) {
                self.unreadable_ratings.insert(path);
            }
        }
        let index = &mut self.folder_index;
        index.days = view.days;
        index.stacks.bursts = view.bursts;
        if self.overview.is_none() && index.by_rating.is_some() && *index.all_items == view.items {
            // Only ratings have changed. The next image must not be another one because of that;
            // the grid is sorted again when it is opened.
            return;
        }
        index.all_items = view.items.into();
        let active = self.current_path.clone();
        self.sync_rejected_hide_to_index();
        self.folder_index.rebuild_filtered_items(&self.rating_cache, active.as_deref());
        if let (Some(scroll_y), Some(ov)) = (pending_scroll, self.overview.as_mut()) {
            ov.ui.scroll_y_dip = scroll_y;
        }
        self.bump_rating_gen();
        self.refresh_tag_lists();
        self.properties.invalidate();
        self.sync_properties();
    }

    /// Shows the library in the current sort order. `false` if it isn't open.
    pub fn resort_library(&mut self) -> bool {
        match &mut self.library {
            Some(library) => {
                library.query(&self.config, &self.albums);
                true
            }
            None => false,
        }
    }

    /// Looks for changes, for example when the window is activated.
    pub fn check_library_for_changes(&mut self) {
        if let Some(library) = &mut self.library
            && library.last_scan.elapsed() >= RESCAN_GAP
        {
            library.last_scan = Instant::now();
            library.worker.rescan();
            if self.albums.reload() {
                self.albums_changed();
            }
        }
    }

    /// Our own file operation has finished; `removed` are the images that are gone.
    pub fn library_files_moved(&mut self, removed: &HashSet<PathBuf>) {
        if let Some(library) = &mut self.library {
            library.worker.forget(removed.clone());
            library.worker.rescan();
        }
    }

    pub fn library_file_written(&mut self, path: &Path) {
        if let Some(library) = &mut self.library {
            library.own_writes.retain(|_, at| at.elapsed() < OWN_WRITE_READ_TIME);
            library.own_writes.insert(path.to_path_buf(), Instant::now());
            library.worker.refresh(path.to_path_buf());
        }
    }

    /// Whether some of `paths` were chosen because of metadata that may be out of date.
    pub fn is_library_choice_unsafe(&self, paths: &[PathBuf]) -> bool {
        self.library.as_ref().is_some_and(|library| {
            (self.folder_index.needs_metadata() || library.selection.needs_metadata())
                && !library.unverified.is_empty()
                && paths.iter().any(|p| library.unverified.contains(p))
        })
    }

    /// Call right before `op` runs. The library isn't told about changes the moment they happen, so
    /// a file could be another photo by now than the one that was looked at and chosen.
    pub fn check_library_files(&self, op: &FileOp) -> Result<(), &'static str> {
        let Some(library) = &self.library else { return Ok(()) };
        let in_folder: Vec<PathBuf>;
        let paths = match &op.kind {
            FileOpKind::Move(_) | FileOpKind::Recycle => &op.paths,
            FileOpKind::Folder(FolderTask::Recycle(folder)) => {
                let shown = self.folder_index.all_items.iter();
                in_folder = shown.filter(|p| p.starts_with(folder)).cloned().collect();
                &in_folder
            }
            _ => return Ok(()),
        };
        let own = &library.own_writes;
        let to_check = paths
            .iter()
            .filter(|p| own.get(*p).is_none_or(|at| at.elapsed() >= OWN_WRITE_READ_TIME));
        if is_as_shown(to_check, &library.stamps) {
            return Ok(());
        }
        library.worker.rescan();
        Err("Another program has changed some of these files. Nothing was done; please check them and try again")
    }

    /// Call after `config.library_folders` changed.
    pub fn sync_library_folders(&mut self) {
        let folders = self.config.library();
        if let Some(library) = &mut self.library {
            library.worker.set_folders(folders.clone());
            let before = library.selection.clone();
            library.selection.folder.take_if(|f| !folders.leads_to(f));
            library.selection.without.retain(|f| folders.leads_to(f));
            if library.selection != before {
                library.query(&self.config, &self.albums);
            }
        }
    }

    pub(crate) fn change_library(&mut self, folders: LibraryFolders) {
        self.config.set_library(folders);
        self.save_config();
        self.folder_undo = None;
        self.sync_library_folders();
    }

    /// Adds a folder, or brings it back if it had been removed. Returns what to tell the user.
    pub fn add_library_folder(&mut self, folder: PathBuf) -> String {
        let mut folders = self.config.library();
        let folder = folders.respell(folder);
        let added = folders.add(&folder);
        let name = quoted_name(&folder);
        if added == Added::Already {
            return if self.reveal_folder(&folder) {
                format!("{name} is in the library already")
            } else {
                format!("{name} is in the library already, but no photos were found in it")
            };
        }
        if let Some(library) = &mut self.library {
            // The way to it is open.
            let inside = folder.ancestors().take_while(|f| folders.leads_to(f));
            library.expanded.extend(inside.map(|f| Facet::Folder(f.to_path_buf())));
        }
        self.change_library(folders);
        let count = |n: usize| if n == 1 { "1 folder".to_string() } else { format!("{n} folders") };
        match added {
            Added::New { still_hidden: 0 } | Added::Already => format!("Added {name} to the library"),
            Added::New { still_hidden: n } => {
                format!("Added {name} to the library, without the {} you removed before", count(n))
            }
            Added::Restored(n) => format!("{} in {name} shown again", count(n)),
        }
    }

    /// Chooses a folder of the sidebar and scrolls to it. `false` if it isn't listed.
    fn reveal_folder(&mut self, folder: &Path) -> bool {
        let facet = Facet::Folder(folder.to_path_buf());
        let Some(library) = &mut self.library else { return true };
        if !library.nodes.iter().any(|n| n.facet == facet) {
            return false;
        }
        library.expanded.extend(folder.ancestors().skip(1).map(|f| Facet::Folder(f.to_path_buf())));
        let rows = library.rows(true, &self.albums);
        let index = rows.iter().position(|r| matches!(r, Row::Node(n) if n.facet == facet));
        let max = (rows.len() as f32 * ROW_H + 8.0 - library.list_h).max(0.0);
        let middle = index.unwrap_or(0) as f32 * ROW_H - library.list_h * 0.5;
        library.scroll = middle.clamp(0.0, max);
        if !library.selection.contains(&facet) {
            self.choose_in_library(&facet);
        }
        true
    }

    /// Context menu for the sidebar entry at this place; empty if there is none.
    pub fn sidebar_menu(&mut self, client_w_dip: f32, client_h_dip: f32, x: f32, y: f32) -> Vec<MenuEntry> {
        let folder = match self.sidebar_hit(client_w_dip, client_h_dip, x, y) {
            Some(
                SidebarHit::Node(Facet::Folder(f))
                | SidebarHit::Expander(Facet::Folder(f))
                | SidebarHit::Remove(f),
            ) => f,
            Some(SidebarHit::Saved(entry)) => return self.saved_menu(entry),
            _ => return Vec::new(),
        };
        let Some(library) = &mut self.library else { return Vec::new() };
        let label = format!("Remove {} from Library", quoted_name(&folder));
        let mut menu = Vec::new();
        let is_or_is_in = |n: &FacetNode| matches!(&n.facet, Facet::Folder(f) if folder.starts_with(f));
        if library.nodes.iter().any(|n| n.offline && is_or_is_in(n)) {
            if library.nodes.iter().any(|n| n.offline && n.facet == Facet::Folder(folder.clone())) {
                menu.push(Self::sidebar_menu_entry("Locate Folder…", LibraryCommand::LocateFolder));
            }
            menu.push(Self::sidebar_menu_entry("Copy Folder Path", LibraryCommand::CopyFolderPath));
        } else {
            use LibraryCommand as Do;
            let label = match library.selection.left_out(&folder) {
                Some(left_out) => format!("Include {} Again", quoted_name(left_out)),
                None => format!("Exclude {}", quoted_name(&folder)),
            };
            menu.push(Self::sidebar_menu_entry(label, Do::LeaveOutFolder));
            menu.push(MenuEntry::Separator);
            menu.push(Self::sidebar_menu_entry("Reveal in File Manager", Do::RevealFolder));
            menu.push(Self::sidebar_menu_entry("Copy Folder Path", Do::CopyFolderPath));
            menu.push(MenuEntry::Separator);
            menu.push(Self::sidebar_menu_entry("New Folder…", Do::NewFolder));
            // Not for a whole drive.
            if folder.file_name().is_some() {
                menu.push(Self::sidebar_menu_entry("Rename…", Do::RenameFolder));
                menu.push(Self::sidebar_menu_entry("Move to Folder…", Do::MoveFolder));
                menu.push(Self::sidebar_menu_entry("Copy to Folder…", Do::CopyFolder));
                menu.push(Self::sidebar_menu_entry("Delete…", Do::DeleteFolder));
            }
        }
        menu.push(MenuEntry::Separator);
        menu.push(Self::sidebar_menu_entry(label, LibraryCommand::RemoveFolder));
        match self.config.library().hidden_below(&folder) {
            0 => {}
            1 => menu.push(Self::sidebar_menu_entry(
                "Show the Removed Folder Again",
                LibraryCommand::RestoreFolders,
            )),
            n => menu.push(Self::sidebar_menu_entry(
                format!("Show {n} Removed Folders Again"),
                LibraryCommand::RestoreFolders,
            )),
        }
        library.menu_target = Some(MenuTarget::Folder(folder));
        menu
    }

    fn sidebar_menu_entry(label: impl Into<String>, command: LibraryCommand) -> MenuEntry {
        MenuEntry::Item {
            label: label.into(),
            shortcut: String::new(),
            command: MenuCommand::Library(command),
            checked: false,
            enabled: true,
        }
    }

    /// Context menu for an album or saved search.
    fn saved_menu(&mut self, entry: Entry) -> Vec<MenuEntry> {
        let mut menu = vec![Self::sidebar_menu_entry("Rename…", LibraryCommand::Rename)];
        if let (Entry::Album(name), Some((shown, missing))) = (&entry, self.missing_in_album())
            && *name == shown
        {
            let label = format!("Forget {} Not Found…", missing.len());
            menu.push(Self::sidebar_menu_entry(label, LibraryCommand::ForgetMissing));
        }
        menu.push(Self::sidebar_menu_entry("Delete…", LibraryCommand::Delete));
        if let Some(library) = &mut self.library {
            library.menu_target = Some(MenuTarget::Entry(entry));
        }
        menu
    }

    pub(crate) fn take_menu_entry(&mut self) -> Option<Entry> {
        match self.library.as_mut()?.menu_target.take()? {
            MenuTarget::Entry(entry) => Some(entry),
            MenuTarget::Folder(_) => None,
        }
    }

    pub(crate) fn take_menu_folder(&mut self) -> Option<PathBuf> {
        match self.library.as_mut()?.menu_target.take()? {
            MenuTarget::Folder(folder) => Some(folder),
            MenuTarget::Entry(_) => None,
        }
    }

    /// Takes a folder and everything below it out of the library.
    fn remove_library_folder(&mut self, folder: &Path) -> String {
        self.forget_selected_images();
        let before = self.config.library();
        let chosen = self.library.as_ref().map(|l| l.selection.clone()).unwrap_or_default();
        let mut folders = before.clone();
        folders.remove(folder);
        self.change_library(folders);
        self.folder_undo = Some((before, chosen));
        format!("Removed {} from the library. Its files stay where they are.", quoted_name(folder))
    }

    /// Brings back the folder that was removed last, as long as the message about it is shown.
    pub fn undo_folder_removal(&mut self) -> Option<PopupOutcome> {
        if !self.has_undo_toast() {
            return None;
        }
        let (folders, chosen) = self.folder_undo.take()?;
        self.forget_selected_images();
        self.change_library(folders);
        if let Some(library) = &mut self.library {
            let now = &mut library.selection;
            if now.folder.is_none() && now.album.is_none() {
                now.folder = chosen.folder;
            }
            for folder in chosen.without {
                if now.left_out(&folder).is_none() && !now.folder.as_ref().is_some_and(|f| f.starts_with(&folder)) {
                    now.without.push(folder);
                }
            }
            library.query(&self.config, &self.albums);
        }
        Some(PopupOutcome::Toast("The folder is back in the library".into()))
    }

    /// How the overview gets its thumbnails; the library keeps slow ones on disk.
    pub fn overview_thumb_decoder(&self) -> fn(&Path, u32) -> Option<DecodedThumbnail> {
        if self.library.is_some() { decode_cached_thumbnail } else { decode_overview_thumbnail }
    }

    /// Name of what the library shows, for the title bar.
    pub fn library_title(&self) -> Option<String> {
        let selection = &self.library.as_ref()?.selection;
        let mut parts = vec!["Library".to_string()];
        if let Some(folder) = &selection.folder {
            let name = folder.file_name().unwrap_or(folder.as_os_str());
            parts.push(name.to_string_lossy().into_owned());
        }
        parts.extend(selection.album.clone());
        parts.extend(selection.without.iter().map(|folder| without_label(folder)));
        parts.extend(selection.dates.iter().map(|date| date_text(date)));
        parts.extend(selection.cameras.iter().chain(&selection.lenses).cloned());
        parts.extend(selection.ranges.iter().map(|range| range.label()));
        parts.extend(selection.tags.iter().cloned());
        Some(parts.join("  —  "))
    }

    /// Shown in the middle while there are no images.
    pub fn overview_empty_text(&self) -> std::borrow::Cow<'static, str> {
        use std::borrow::Cow;
        if let Some(count) = self.all_rejected_count() {
            return Cow::Owned(crate::core::rejected_hide::all_rejected_text(count));
        }
        let filtered = self.is_list_narrowed();
        let album = self.library.as_ref().and_then(|l| Some((l, l.selection.album.as_ref()?)));
        Cow::Borrowed(match &self.library {
            Some(_) if let Some((library, name)) = album
                && library.loaded
                && !filtered =>
            {
                if self.albums.album(name).is_none_or(|a| a.images.is_empty()) {
                    "This album is still empty"
                } else if library.progress.is_some() {
                    "Looking for photos…"
                } else {
                    "None of its photos can be found"
                }
            }
            Some(_) if self.config.library_folders.is_empty() => "No folders in the library yet",
            Some(library) if !library.loaded => "Opening the library…",
            Some(library) if library.total == 0 && library.progress.is_some() => {
                "Looking for photos…"
            }
            _ if filtered => "No images match what is chosen",
            Some(_) => "No images",
            None => "No images in this folder",
        })
    }

    // ------------------------------------------------------------------------
    // Sidebar
    // ------------------------------------------------------------------------

    fn sidebar_layout(&self, client_w_dip: f32, client_h_dip: f32) -> Option<Layout> {
        let layout = self.panel_layout(client_w_dip, client_h_dip);
        let docked = layout.get(PanelId::Folders)?;
        Some(Layout::new(docked.rect, docked.close_rect, docked.side))
    }

    pub(crate) fn is_panel_title_button(
        &self,
        id: PanelId,
        client_w_dip: f32,
        client_h_dip: f32,
        x: f32,
        y: f32,
    ) -> bool {
        match id {
            PanelId::Folders => self
                .sidebar_layout(client_w_dip, client_h_dip)
                .is_some_and(|l| l.add.contains(x, y)),
            PanelId::Browse => self.is_browse_title_button(client_w_dip, client_h_dip, x, y),
            PanelId::Properties => false,
        }
    }

    fn sidebar_hit(&self, client_w_dip: f32, client_h_dip: f32, x: f32, y: f32) -> Option<SidebarHit> {
        let library = self.library.as_ref()?;
        let layout = self.sidebar_layout(client_w_dip, client_h_dip)?;
        if layout.add.contains(x, y) {
            return Some(SidebarHit::AddFolder);
        }
        if layout.import.contains(x, y) {
            return Some(SidebarHit::Import);
        }
        if !layout.list.contains(x, y) {
            return None;
        }
        let rows = library.rows(!self.config.library_folders.is_empty(), &self.albums);
        let index = ((y - layout.list.top + library.scroll) / ROW_H).floor() as usize;
        Some(match rows.get(index)? {
            Row::All => SidebarHit::All,
            Row::Hint(_) => return None,
            Row::Caption(_, hit) => {
                let button = remove_button(layout.row(index, library.scroll));
                return button.contains(x, y).then(|| hit.clone());
            }
            Row::Album(album) => SidebarHit::Saved(Entry::Album(album.name.clone())),
            Row::Search(search) => SidebarHit::Saved(Entry::Search(search.name.clone())),
            Row::Node(node) => {
                let rect = layout.row(index, library.scroll);
                if let Facet::Folder(path) = &node.facet
                    && self.config.library_remove_button != RemoveButton::Off
                    && remove_button(rect).contains(x, y)
                {
                    SidebarHit::Remove(path.clone())
                } else if node.has_children && x < text_left(rect, node.depth) {
                    SidebarHit::Expander(node.facet.clone())
                } else {
                    SidebarHit::Node(node.facet.clone())
                }
            }
        })
    }

    /// The row of the sidebar at this place, if images can be dropped on it.
    pub(crate) fn drop_target_at(&self, w: f32, h: f32, (x, y): (f32, f32)) -> Option<(usize, DropTarget)> {
        if !self.is_over_sidebar(w, h, x, y) {
            return None;
        }
        let library = self.library.as_ref()?;
        let target = match self.sidebar_hit(w, h, x, y)? {
            SidebarHit::Node(Facet::Folder(f)) | SidebarHit::Expander(Facet::Folder(f)) | SidebarHit::Remove(f) => {
                let is_or_is_in = |n: &FacetNode| matches!(&n.facet, Facet::Folder(o) if f.starts_with(o));
                let offline = library.nodes.iter().any(|n| n.offline && is_or_is_in(n));
                if offline { DropTarget::Offline(f) } else { DropTarget::Folder(f) }
            }
            SidebarHit::Saved(Entry::Album(name)) => DropTarget::Album(name),
            _ => return None,
        };
        let list = self.sidebar_layout(w, h)?.list;
        Some((((y - list.top + library.scroll) / ROW_H).floor() as usize, target))
    }

    /// Scrolls while something is dragged to the upper or lower end of the list; `true` to redraw.
    pub(crate) fn scroll_sidebar_at_edge(&mut self, w: f32, h: f32, (x, y): (f32, f32)) -> bool {
        const EDGE: f32 = 20.0;
        let Some(layout) = self.sidebar_layout(w, h) else { return false };
        if !layout.card.contains(x, y) {
            return false;
        }
        let list = layout.list;
        let lines = match y {
            y if y < list.top + EDGE => -0.5,
            y if y > list.bottom - EDGE => 0.5,
            _ => return false,
        };
        let scroll = |core: &Self| core.library.as_ref().map(|l| l.scroll);
        let before = scroll(self);
        self.sidebar_scroll(w, h, lines);
        scroll(self) != before
    }

    pub(crate) fn is_closed_folder(&self, folder: &Path) -> bool {
        let facet = Facet::Folder(folder.to_path_buf());
        self.library.as_ref().is_some_and(|l| {
            !l.expanded.contains(&facet) && l.nodes.iter().any(|n| n.has_children && n.facet == facet)
        })
    }

    pub(crate) fn open_folder_in_sidebar(&mut self, folder: PathBuf) {
        if let Some(library) = &mut self.library {
            library.expanded.insert(Facet::Folder(folder));
        }
    }

    pub fn is_over_sidebar(&self, client_w_dip: f32, client_h_dip: f32, x: f32, y: f32) -> bool {
        self.panel_rect(PanelId::Folders, client_w_dip, client_h_dip)
            .is_some_and(|r| r.contains(x, y))
    }

    /// Updates what the mouse points at in the sidebar and the bar above the images; `true` to
    /// redraw.
    pub fn sidebar_hover(&mut self, client_w_dip: f32, client_h_dip: f32, x: f32, y: f32) -> bool {
        let over_popup = self.is_over_popup(client_w_dip, client_h_dip, x, y);
        let bar_y = if over_popup { f32::MIN } else { y };
        let bar_changed = self.context_bar_hover(client_w_dip, client_h_dip, x, bar_y);
        let hit = if self.is_over_sidebar(client_w_dip, client_h_dip, x, y) {
            self.sidebar_hit(client_w_dip, client_h_dip, x, y)
        } else {
            None
        };
        let library = self.library.as_mut();
        library.is_some_and(|l| std::mem::replace(&mut l.hovered, hit.clone()) != hit) || bar_changed
    }

    pub fn sidebar_scroll(&mut self, client_w_dip: f32, client_h_dip: f32, lines: f32) {
        let Some(layout) = self.sidebar_layout(client_w_dip, client_h_dip) else { return };
        let has_folders = !self.config.library_folders.is_empty();
        if let Some(library) = &mut self.library {
            library.list_h = layout.list.height();
            let max = layout.max_scroll(library.rows(has_folders, &self.albums).len());
            library.scroll = (library.scroll + lines * ROW_H).clamp(0.0, max);
        }
    }

    /// What was selected may be out of sight now, and should not be deleted along later.
    pub(crate) fn forget_selected_images(&mut self) {
        self.folder_index.duplicates = None;
        self.duplicate_search = None;
        if let Some(ov) = &mut self.overview {
            ov.ui.clear_selection();
        }
    }

    /// Adds a choice or takes it back. `false` if the library isn't open.
    pub(crate) fn choose_in_library(&mut self, facet: &Facet) -> bool {
        self.change_selection(|selection| selection.toggle(facet))
    }

    /// `false` if the library isn't open.
    pub(crate) fn change_selection(&mut self, change: impl FnOnce(&mut Selection)) -> bool {
        if self.library.is_none() {
            return false;
        }
        let prev_scroll = self.overview.as_ref().map(|ov| ov.ui.scroll_y_dip);
        self.forget_selected_images();
        if let Some(library) = &mut self.library {
            let prev_folder = library.selection.folder.clone();
            let prev_album = library.selection.album.clone();
            change(&mut library.selection);
            let folder_changed = library.selection.folder != prev_folder
                || library.selection.album != prev_album;
            if folder_changed {
                if library.pending_scroll.is_none()
                    && let (Some(prev), None, Some(y)) = (prev_folder, prev_album, prev_scroll)
                {
                    library.folder_scrolls.insert(prev, y);
                }
                if library.selection.album.is_none() {
                    library.pending_scroll = Some(
                        library
                            .selection
                            .folder
                            .as_ref()
                            .and_then(|f| library.folder_scrolls.get(f).copied())
                            .unwrap_or(0.0),
                    );
                } else {
                    library.pending_scroll = Some(0.0);
                }
                self.rejected_hide.reset_for_view_change();
            }
            library.query(&self.config, &self.albums);
        }
        true
    }

    /// Steps to the next or previous eligible library folder (`Ctrl+Tab` / `Ctrl+Shift+Tab`).
    /// Preserves tags, dates, cameras, and filters; clears selection; remembers per-folder scroll.
    /// When `is_repeat` is true (key held down) or a query is already in flight, coalesces worker
    /// queries so only the final folder is asked for once the key is released or the in-flight
    /// query returns. Returns `true` if the chosen folder changed.
    pub fn cycle_library_folder(&mut self, forward: bool, is_repeat: bool) -> bool {
        if self.overview.is_none() {
            return false;
        }
        let Some(library) = self.library.as_ref() else {
            return false;
        };
        let folder_nodes: Vec<&FacetNode> = library
            .nodes
            .iter()
            .filter(|n| section_of(&n.facet) == 0)
            .collect();
        let offline_roots: Vec<&Path> = folder_nodes
            .iter()
            .filter_map(|n| match &n.facet {
                Facet::Folder(p) if n.offline => Some(p.as_path()),
                _ => None,
            })
            .collect();
        let candidates: Vec<&FacetNode> = if self.config.ctrl_tab_skip_collapsed {
            visible_nodes(folder_nodes.iter().copied(), |f| library.expanded.contains(f))
        } else {
            folder_nodes.clone()
        };
        let eligible: Vec<PathBuf> = candidates
            .into_iter()
            .filter_map(|n| match &n.facet {
                Facet::Folder(p)
                    if n.count > 0
                        && !n.offline
                        && !offline_roots.iter().any(|r| p.starts_with(r))
                        && library.selection.left_out(p).is_none() =>
                {
                    Some(p.clone())
                }
                _ => None,
            })
            .collect();
        if eligible.is_empty() {
            return false;
        }
        let cur_folder = if library.selection.album.is_none() {
            library.selection.folder.as_ref()
        } else {
            None
        };
        let next_folder = if let Some(cur) = cur_folder
            && let Some(pos) = eligible.iter().position(|p| p == cur)
        {
            if eligible.len() == 1 {
                return false;
            }
            let next_idx = if forward {
                (pos + 1) % eligible.len()
            } else {
                (pos + eligible.len() - 1) % eligible.len()
            };
            eligible[next_idx].clone()
        } else if let Some(cur) = cur_folder
            && let Some(cur_all_pos) = folder_nodes
                .iter()
                .position(|n| matches!(&n.facet, Facet::Folder(p) if p == cur))
        {
            // Current folder isn't eligible (e.g. empty or excluded): pick the nearest eligible
            // folder in the requested direction, wrapping around.
            let eligible_set: HashSet<&Path> = eligible.iter().map(PathBuf::as_path).collect();
            let ordered = |range: std::ops::Range<usize>| {
                folder_nodes[range].iter().find_map(|n| match &n.facet {
                    Facet::Folder(p) if eligible_set.contains(p.as_path()) => Some(p.clone()),
                    _ => None,
                })
            };
            if forward {
                ordered(cur_all_pos + 1..folder_nodes.len())
                    .or_else(|| eligible.first().cloned())
                    .unwrap()
            } else {
                folder_nodes[..cur_all_pos]
                    .iter()
                    .rev()
                    .find_map(|n| match &n.facet {
                        Facet::Folder(p) if eligible_set.contains(p.as_path()) => Some(p.clone()),
                        _ => None,
                    })
                    .or_else(|| eligible.last().cloned())
                    .unwrap()
            }
        } else if forward {
            eligible[0].clone()
        } else {
            eligible[eligible.len() - 1].clone()
        };

        let prev_scroll = self.overview.as_ref().map(|ov| ov.ui.scroll_y_dip);
        self.forget_selected_images();
        let has_folders = !self.config.library_folders.is_empty();
        let roots = self.config.library_folders.clone();
        if let Some(library) = &mut self.library {
            let prev_folder = library.selection.folder.clone();
            let prev_album = library.selection.album.clone();
            if library.pending_scroll.is_none()
                && let (Some(prev), None, Some(y)) = (prev_folder, prev_album, prev_scroll)
            {
                library.folder_scrolls.insert(prev, y);
            }
            library.selection.folder = Some(next_folder.clone());
            library.selection.album = None;
            library.pending_scroll = Some(
                library.folder_scrolls.get(&next_folder).copied().unwrap_or(0.0),
            );
            // Expand ancestors so the chosen folder is visible in the sidebar when stepping
            // through collapsed subfolders.
            for ancestor in next_folder.ancestors().skip(1) {
                if roots.iter().any(|root| ancestor.starts_with(root)) {
                    library.expanded.insert(Facet::Folder(ancestor.to_path_buf()));
                }
            }
            // Keep the chosen folder scrolled into view in the sidebar.
            let facet = Facet::Folder(next_folder);
            let (row_idx, row_count) = {
                let rows = library.rows(has_folders, &self.albums);
                let idx = rows.iter().position(|r| matches!(r, Row::Node(n) if n.facet == facet));
                (idx, rows.len())
            };
            if let Some(row_idx) = row_idx {
                if self.panels.focus == UiFocus::Panel(PanelId::Folders) {
                    library.focused_row = Some(row_idx);
                }
                if library.list_h > 0.0 {
                    let top = row_idx as f32 * ROW_H;
                    let bottom = top + ROW_H;
                    let max = (row_count as f32 * ROW_H + 8.0 - library.list_h).max(0.0);
                    if top < library.scroll {
                        library.scroll = top.clamp(0.0, max);
                    } else if bottom > library.scroll + library.list_h {
                        library.scroll = (bottom - library.list_h).clamp(0.0, max);
                    }
                }
            }
            self.rejected_hide.reset_for_view_change();
            if is_repeat {
                library.folder_cycle_held = true;
            }
            if is_repeat || library.query_in_flight {
                library.query_deferred = true;
            } else {
                library.query(&self.config, &self.albums);
            }
        }
        true
    }

    /// Sends the final coalesced library query after `Ctrl+Tab` / `Ctrl+Shift+Tab` is released.
    pub fn flush_deferred_library_query(&mut self) {
        if let Some(library) = &mut self.library {
            library.folder_cycle_held = false;
            if library.query_deferred {
                library.query(&self.config, &self.albums);
            }
        }
    }

    /// Shows everything but this folder, or that one again as well.
    fn leave_out_folder(&mut self, folder: PathBuf) {
        let selection = self.library.as_ref().map(|l| &l.selection);
        let left_out = selection.and_then(|s| s.left_out(&folder)).cloned();
        self.choose_in_library(&Facet::Without(left_out.unwrap_or(folder)));
    }

    /// See `AppCore::exclude_at`.
    pub(crate) fn exclude_in_sidebar(&mut self, client_w_dip: f32, client_h_dip: f32, x: f32, y: f32) -> bool {
        if !self.is_over_sidebar(client_w_dip, client_h_dip, x, y) {
            return false;
        }
        let Some(SidebarHit::Node(Facet::Folder(folder))) = self.sidebar_hit(client_w_dip, client_h_dip, x, y) else {
            return false;
        };
        self.leave_out_folder(folder);
        true
    }

    /// Shows everything in the chosen folder. `false` if that was the case already.
    pub(crate) fn clear_library_choices(&mut self) -> bool {
        let Some(library) = self.library.as_mut().filter(|l| l.selection.is_narrowed()) else {
            return false;
        };
        let Selection { folder, album, .. } = std::mem::take(&mut library.selection);
        library.selection = Selection { folder, album, ..Default::default() };
        library.query(&self.config, &self.albums);
        true
    }

    /// Keyboard navigation while the Folders panel has focus.
    pub fn sidebar_key(
        &mut self,
        key: &TextKey,
        client_w_dip: f32,
        client_h_dip: f32,
    ) -> SidebarOutcome {
        let Some(layout) = self.sidebar_layout(client_w_dip, client_h_dip) else {
            self.panels.focus = UiFocus::Grid;
            return SidebarOutcome::Redraw;
        };
        let has_folders = !self.config.library_folders.is_empty();
        let actionable_indices = |lib: &LibraryCore, albums: &AlbumStore| -> Vec<usize> {
            lib.rows(has_folders, albums)
                .into_iter()
                .enumerate()
                .filter_map(|(i, row)| match row {
                    Row::Hint(_) | Row::Caption(..) => None,
                    Row::All | Row::Node(_) | Row::Album(_) | Row::Search(_) => Some(i),
                })
                .collect()
        };
        let reveal = |lib: &mut LibraryCore, row_idx: usize, total: usize| {
            lib.list_h = layout.list.height();
            let top = row_idx as f32 * ROW_H;
            let bottom = top + ROW_H;
            let max = layout.max_scroll(total);
            if top < lib.scroll {
                lib.scroll = top.clamp(0.0, max);
            } else if bottom > lib.scroll + layout.list.height() {
                lib.scroll = (bottom - layout.list.height()).clamp(0.0, max);
            }
        };
        match key {
            TextKey::Escape => {
                self.panels.focus = UiFocus::Grid;
                return SidebarOutcome::Redraw;
            }
            TextKey::Down | TextKey::Up | TextKey::Home | TextKey::End => {
                if let Some(lib) = self.library.as_mut() {
                    let indices = actionable_indices(lib, &self.albums);
                    let total = lib.rows(has_folders, &self.albums).len();
                    if indices.is_empty() {
                        lib.focused_row = None;
                        return SidebarOutcome::Redraw;
                    }
                    let cur_pos = lib
                        .focused_row
                        .and_then(|r| indices.iter().position(|&i| i == r));
                    let next_idx = match key {
                        TextKey::Home => indices[0],
                        TextKey::End => indices[indices.len() - 1],
                        TextKey::Down => match cur_pos {
                            Some(p) => indices[(p + 1).min(indices.len() - 1)],
                            None => indices[0],
                        },
                        TextKey::Up => match cur_pos {
                            Some(p) => indices[p.saturating_sub(1)],
                            None => indices[0],
                        },
                        _ => unreachable!(),
                    };
                    lib.focused_row = Some(next_idx);
                    reveal(lib, next_idx, total);
                }
                return SidebarOutcome::Redraw;
            }
            TextKey::Right | TextKey::Left => {
                if let Some(lib) = self.library.as_mut()
                    && let Some(idx) = lib.focused_row
                {
                    let expand = *key == TextKey::Right;
                    let facet = lib.rows(has_folders, &self.albums).get(idx).and_then(|row| {
                        match row {
                            Row::Node(n) if n.has_children => Some(n.facet.clone()),
                            _ => None,
                        }
                    });
                    if let Some(facet) = facet {
                        if expand {
                            lib.expanded.insert(facet);
                        } else {
                            lib.expanded.remove(&facet);
                        }
                        self.sidebar_scroll(client_w_dip, client_h_dip, 0.0);
                    }
                }
                return SidebarOutcome::Redraw;
            }
            TextKey::Enter => {
                enum Target { All, Facet(Facet), Search(String) }
                let target = self.library.as_ref().and_then(|lib| {
                    let idx = lib.focused_row?;
                    match lib.rows(has_folders, &self.albums).get(idx)? {
                        Row::All => Some(Target::All),
                        Row::Node(n) => Some(Target::Facet(n.facet.clone())),
                        Row::Album(a) => Some(Target::Facet(Facet::Album(a.name.clone()))),
                        Row::Search(s) => Some(Target::Search(s.name.clone())),
                        Row::Hint(_) | Row::Caption(..) => None,
                    }
                });
                match target {
                    Some(Target::All) => {
                        let chosen = self.library.as_ref().and_then(|l| {
                            let folder = l.selection.folder.clone().map(Facet::Folder);
                            folder.or_else(|| l.selection.album.clone().map(Facet::Album))
                        });
                        if let Some(facet) = chosen {
                            self.choose_in_library(&facet);
                        }
                    }
                    Some(Target::Facet(facet)) => self.click_choice(&facet),
                    Some(Target::Search(name)) => return self.open_search(&name),
                    None => {}
                }
                return SidebarOutcome::Redraw;
            }
            _ => SidebarOutcome::Redraw,
        }
    }

    /// Handles a click into the sidebar or the bar above the images.
    pub fn sidebar_click(
        &mut self,
        client_w_dip: f32,
        client_h_dip: f32,
        x: f32,
        y: f32,
        double: bool,
    ) -> SidebarOutcome {
        if !self.is_over_sidebar(client_w_dip, client_h_dip, x, y) {
            return self.context_bar_click(client_w_dip, client_h_dip, x, y);
        }
        self.panels.focus = UiFocus::Panel(PanelId::Folders);
        match self.sidebar_hit(client_w_dip, client_h_dip, x, y) {
            None => {}
            Some(SidebarHit::AddFolder) => return SidebarOutcome::PickFolder,
            Some(SidebarHit::Import) => return SidebarOutcome::Import,
            Some(SidebarHit::Expander(facet)) => {
                if let Some(library) = &mut self.library
                    && !library.expanded.remove(&facet)
                {
                    library.expanded.insert(facet);
                }
            }
            Some(SidebarHit::Remove(path)) => {
                return SidebarOutcome::UndoToast(self.remove_library_folder(&path));
            }
            Some(SidebarHit::All) => {
                let chosen = self.library.as_ref().and_then(|l| {
                    let folder = l.selection.folder.clone().map(Facet::Folder);
                    folder.or_else(|| l.selection.album.clone().map(Facet::Album))
                });
                if let Some(facet) = chosen {
                    self.choose_in_library(&facet);
                }
            }
            Some(SidebarHit::NewAlbum) => self.ask_for_new_album(),
            Some(SidebarHit::SaveSearch) => return self.ask_to_save_search(),
            Some(SidebarHit::Saved(Entry::Album(name))) => self.click_choice(&Facet::Album(name)),
            Some(SidebarHit::Saved(Entry::Search(name))) => return self.open_search(&name),
            Some(SidebarHit::Node(facet)) if double => {
                // The first click may have taken the choice back.
                if self.library.as_ref().is_some_and(|l| !l.selection.contains(&facet)) {
                    self.choose_in_library(&facet);
                }
                if let Some(library) = &mut self.library
                    && library.nodes.iter().any(|n| n.facet == facet && n.has_children)
                    && !library.expanded.remove(&facet)
                {
                    library.expanded.insert(facet);
                }
            }
            Some(SidebarHit::Node(facet)) => self.click_choice(&facet),
        }
        self.sidebar_scroll(client_w_dip, client_h_dip, 0.0);
        SidebarOutcome::Redraw
    }

    /// Chooses a folder or album. If it is chosen already, that is only taken back if wanted: a
    /// double-click opens and closes folders and starts with such a click.
    fn click_choice(&mut self, facet: &Facet) {
        let is_chosen = self.library.as_ref().is_some_and(|l| l.selection.contains(facet));
        if !is_chosen || self.config.library_click_deselects {
            self.choose_in_library(facet);
        }
    }

    pub fn sidebar_panel(&self, client_w_dip: f32, client_h_dip: f32) -> Option<Panel> {
        let library = self.library.as_ref()?;
        let layout = self.sidebar_layout(client_w_dip, client_h_dip)?;
        let focused = self.panels.focus == UiFocus::Panel(PanelId::Folders);
        let mut p = Panel { card: layout.card, shapes: Vec::with_capacity(160) };
        p.boxed(layout.card, 0.0, Some(Ink::Card), None);
        let rows = library.rows(!self.config.library_folders.is_empty(), &self.albums);
        let search = self.current_search();
        let drop_on = self.drop_target(client_w_dip, client_h_dip).map(|(row, _)| row);
        for (index, row) in rows.iter().enumerate() {
            let r = layout.row(index, library.scroll);
            if r.bottom < layout.list.top || r.top > layout.list.bottom {
                continue;
            }
            if drop_on == Some(index) {
                let target = DipRect::new(r.left, r.top + 1.0, r.width(), ROW_H - 2.0);
                p.boxed(target, 5.0, Some(Ink::Hover), Some((Ink::AccentBorder, 1.5)));
            } else if focused && library.focused_row == Some(index) {
                let target = DipRect::new(r.left, r.top + 1.0, r.width(), ROW_H - 2.0);
                p.boxed(target, 5.0, None, Some((Ink::AccentBorder, 1.0)));
            }
            match row {
                Row::All => {
                    let on = library.selection.folder.is_none() && library.selection.album.is_none();
                    let count = Some(library.total);
                    self.sidebar_entry(&mut p, r, 0, "All photos", count, on, &SidebarHit::All);
                }
                Row::Caption(text, hit) => {
                    let rect = DipRect::new(r.left + 10.0, r.top + 4.0, r.width() - 40.0, ROW_H - 4.0);
                    p.text(rect, *text, TextStyle::Small, Ink::Dim);
                    let on_button = library.hovered.as_ref() == Some(hit);
                    let ink = if on_button { Ink::Text } else { Ink::Muted };
                    p.text(remove_button(r), "+", TextStyle::Title, ink);
                }
                Row::Album(album) => {
                    let on = library.selection.album.as_ref() == Some(&album.name);
                    let hit = SidebarHit::Saved(Entry::Album(album.name.clone()));
                    let count = Some(album.images.len());
                    self.sidebar_entry(&mut p, r, 0, &album.name, count, on, &hit);
                }
                Row::Search(saved) => {
                    let hit = SidebarHit::Saved(Entry::Search(saved.name.clone()));
                    let on = saved.what == search;
                    self.sidebar_entry(&mut p, r, 0, &saved.name, None, on, &hit);
                }
                Row::Hint(text) => {
                    let rect = DipRect::new(r.left + 10.0, r.top, r.width() - 14.0, ROW_H);
                    p.text(rect, *text, TextStyle::Small, Ink::Muted);
                }
                Row::Node(node) => {
                    let on = library.selection.contains(&node.facet);
                    let hit = SidebarHit::Node(node.facet.clone());
                    let label = node_label(node, &library.selection);
                    self.sidebar_entry(&mut p, r, node.depth, &label, Some(node.count), on, &hit);
                    if node.has_children {
                        let arrow = if library.expanded.contains(&node.facet) { "▾" } else { "▸" };
                        let left = text_left(r, node.depth) - 15.0;
                        let hovered =
                            library.hovered == Some(SidebarHit::Expander(node.facet.clone()));
                        let ink = if hovered { Ink::Text } else { Ink::Muted };
                        p.text(DipRect::new(left, r.top, 14.0, ROW_H), arrow, TextStyle::SmallCenter, ink);
                    }
                    let Facet::Folder(path) = &node.facet else { continue };
                    let on_button = library.hovered == Some(SidebarHit::Remove(path.clone()));
                    let on_row = matches!(&library.hovered,
                        Some(SidebarHit::Node(f) | SidebarHit::Expander(f)) if *f == node.facet);
                    if match self.config.library_remove_button {
                        RemoveButton::Always => true,
                        RemoveButton::Hover => on_button || on_row,
                        RemoveButton::Off => false,
                    } {
                        let ink = if on_button { Ink::Red } else { Ink::Muted };
                        p.text(remove_button(r), "✕", TextStyle::SmallCenter, ink);
                    }
                }
            }
        }
        // Covers list entries that are scrolled half out of sight.
        let title = DipRect::new(layout.card.left, layout.card.top, layout.card.width(), TITLE_H);
        p.boxed(title, 0.0, Some(Ink::Card), None);
        let label_w = (layout.add.left - layout.card.left - 14.0).max(20.0);
        p.text(
            DipRect::new(layout.card.left + 10.0, title.top, label_w, TITLE_H),
            "Library",
            TextStyle::Title,
            Ink::Text,
        );
        let hovered = library.hovered == Some(SidebarHit::AddFolder);
        let urgent = self.config.library_folders.is_empty();
        let fill = match (hovered, urgent) {
            (true, _) => Ink::Hover,
            (false, true) => Ink::Accent,
            (false, false) => Ink::Pill,
        };
        let add_label = if layout.card.width() < 220.0 { "+ Add" } else { "+ Add folder" };
        p.boxed(layout.add, 5.0, Some(fill), Some((Ink::Border, 1.0)));
        p.text(layout.add, add_label, TextStyle::SmallCenter, Ink::Text);
        let close_hovered = self.panels.close_hovered == Some(PanelId::Folders);
        if close_hovered {
            p.boxed(layout.close, 4.0, Some(Ink::Hover), None);
        }
        let close_ink = if close_hovered { Ink::Red } else { Ink::Muted };
        p.text(layout.close, "✕", TextStyle::SmallCenter, close_ink);
        let bottom = DipRect::new(layout.card.left, layout.status.top, layout.card.width(), STATUS_H);
        p.boxed(bottom, 0.0, Some(Ink::Card), None);
        let status = match library.progress {
            Some(0) => "Checking folders…".to_string(),
            Some(n) => format!("Reading new photos… {n}"),
            None if self.config.library_folders.is_empty() => String::new(),
            None => "Up to date".to_string(),
        };
        p.text(layout.status, status, TextStyle::Small, Ink::Dim);
        let fill = if library.hovered == Some(SidebarHit::Import) { Ink::Hover } else { Ink::Pill };
        p.boxed(layout.import, 5.0, Some(fill), Some((Ink::Border, 1.0)));
        p.text(layout.import, "Import…", TextStyle::SmallCenter, Ink::Text);
        let max = layout.max_scroll(rows.len());
        if max > 0.0 {
            let h = layout.list.height();
            let thumb = (h * h / (h + max)).max(24.0);
            let y = layout.list.top + (h - thumb) * (library.scroll / max).clamp(0.0, 1.0);
            p.boxed(DipRect::new(layout.card.right - 5.0, y, 3.0, thumb), 1.5, Some(Ink::Border), None);
        }
        if focused {
            p.boxed(
                DipRect::new(layout.card.left, layout.card.top, layout.card.width(), 2.0),
                0.0,
                Some(Ink::AccentBorder),
                None,
            );
        }
        let border_x = match layout.side {
            PanelSide::Left => layout.card.right - 1.0,
            PanelSide::Right => layout.card.left,
        };
        p.boxed(
            DipRect::new(border_x, layout.card.top, 1.0, layout.card.height()),
            0.0,
            Some(Ink::Border),
            None,
        );
        Some(p)
    }

    fn has_remove_button(&self, hit: &SidebarHit) -> bool {
        self.config.library_remove_button != RemoveButton::Off
            && matches!(hit, SidebarHit::Node(Facet::Folder(_)))
    }

    /// Width for the name of a sidebar entry. The number is centered in 44 to its right.
    fn entry_room(&self, r: DipRect, depth: u8, count: Option<usize>, hit: &SidebarHit) -> f32 {
        let button = if self.has_remove_button(hit) { 22.0 } else { 4.0 };
        let number = count.map_or(0.0, |n| {
            22.0 + text_width(&n.to_string(), TextStyle::SmallCenter) * 0.5 + 6.0
        });
        (r.right - button - number - text_left(r, depth)).max(20.0)
    }

    /// Tells the whole name or path where the mouse points at one that had to be shortened.
    pub fn shortened_tip(&self, client_w_dip: f32, client_h_dip: f32, x: f32, y: f32) -> Option<TooltipState> {
        if self.is_over_popup(client_w_dip, client_h_dip, x, y) {
            return None;
        }
        if let Some(tip) = self.properties_tip(client_w_dip, client_h_dip, x, y) {
            return Some(tip);
        }
        let (folders, rect) = if self.is_over_sidebar(client_w_dip, client_h_dip, x, y) {
            self.shortened_entry(client_w_dip, client_h_dip, x, y)?
        } else {
            self.shortened_title(client_w_dip, client_h_dip, x, y)?
        };
        // The renderers draw it centered in a box of this size.
        let width = client_w_dip - 40.0;
        Some(TooltipState {
            text: fit_path(&folders, TextStyle::SmallCenter, width, self.config.long_names),
            anchor_x_dip: (rect.left + rect.right) * 0.5,
            anchor_y_dip: rect.bottom - 4.0,
            below: true,
        })
    }

    fn shortened_entry(&self, client_w_dip: f32, client_h_dip: f32, x: f32, y: f32) -> Option<(Vec<String>, DipRect)> {
        let library = self.library.as_ref()?;
        let layout = self.sidebar_layout(client_w_dip, client_h_dip)?;
        if !layout.list.contains(x, y) {
            return None;
        }
        let rows = library.rows(!self.config.library_folders.is_empty(), &self.albums);
        let index = ((y - layout.list.top + library.scroll) / ROW_H).floor() as usize;
        let (depth, name, count, hit) = match rows.get(index)? {
            Row::Album(album) => {
                let hit = SidebarHit::Saved(Entry::Album(album.name.clone()));
                (0, album.name.clone(), Some(album.images.len()), hit)
            }
            Row::Search(search) => {
                let hit = SidebarHit::Saved(Entry::Search(search.name.clone()));
                (0, search.name.clone(), None, hit)
            }
            Row::Node(node) => {
                let label = node_label(node, &library.selection);
                (node.depth, label, Some(node.count), SidebarHit::Node(node.facet.clone()))
            }
            Row::All | Row::Caption(..) | Row::Hint(_) => return None,
        };
        let rect = layout.row(index, library.scroll);
        let room = self.entry_room(rect, depth, count, &hit);
        (text_width(&name, TextStyle::Small) > room).then(|| (vec![name], rect))
    }

    #[allow(clippy::too_many_arguments)]
    fn sidebar_entry(
        &self,
        p: &mut Panel,
        r: DipRect,
        depth: u8,
        label: &str,
        count: Option<usize>,
        on: bool,
        hit: &SidebarHit,
    ) {
        let hovered = self.library.as_ref().is_some_and(|l| l.hovered.as_ref() == Some(hit));
        if on || hovered {
            let row = DipRect::new(r.left, r.top + 1.0, r.width(), ROW_H - 2.0);
            p.boxed(row, 5.0, Some(if on { Ink::Accent } else { Ink::Hover }), None);
        }
        let left = text_left(r, depth);
        let is_left_out = matches!(hit, SidebarHit::Node(Facet::Folder(f))
            if self.library.as_ref().is_some_and(|l| l.selection.left_out(f).is_some()));
        let ink = match on || hovered {
            true => Ink::Text,
            false if is_left_out => Ink::Dim,
            false => Ink::Muted,
        };
        let room = self.entry_room(r, depth, count, hit);
        let label = fit(label, TextStyle::Small, room, self.config.long_names);
        p.text(DipRect::new(left, r.top, room, ROW_H), label, TextStyle::Small, ink);
        let right = if self.has_remove_button(hit) { 22.0 } else { 4.0 };
        let number = DipRect::new(r.right - right - 44.0, r.top, 44.0, ROW_H);
        p.shapes.push(Shape::Text {
            rect: number,
            text: count.map(|n| n.to_string()).unwrap_or_default(),
            style: TextStyle::SmallCenter,
            ink: Ink::Dim,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::album_popup::FileOpStart;
    use crate::core::config::{AppConfig, EscapeKey, GridViews};
    use crate::core::metadata::{ImageRatingMeta, RecentSelfWrite};
    use crate::core::overview::OverviewState;
    use crate::core::popup::PopupOutcome;
    use crate::core::shot::{Setting, Shot, ShotRange};
    use crate::core::tags::TagSet;
    use crate::core::ui::TextKey;
    use std::sync::mpsc::channel;

    const W: f32 = 1200.0;
    const H: f32 = 800.0;

    struct Window {
        core: AppCore,
        worker: MetadataWorker,
        inbox: Receiver<LibraryMessage>,
        dir: PathBuf,
    }

    impl Window {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("imgview_side_{name}_{}", std::process::id()));
            for file in ["one/a.jpg", "one/b.jpg", "two/a.jpg"] {
                let path = dir.join(file);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                image::RgbImage::from_pixel(8, 8, image::Rgb([90; 3])).save(path).unwrap();
            }
            let worker = MetadataWorker::new(RecentSelfWrite::default(), |_| {});
            let config = AppConfig { library_folders: vec![dir.join("one")], ..Default::default() };
            let mut core = AppCore::new(config, RecentSelfWrite::default(), None, false);
            let (send, inbox) = channel();
            core.open_library(&worker, Selection::default(), move |m| {
                let _ = send.send(m);
            });
            core.overview = Some(Box::new(crate::core::app::OverviewCore {
                ui: OverviewState::default(),
                thumbs: crate::core::thumbnails::ThumbnailScheduler::new(128, || {}),
                thumb_dim: 128,
                undo: Vec::new(),
                ratings_left: 0,
                rebuild_due: false,
            }));
            Self { core, worker, inbox, dir }
        }

        fn settle(&mut self) {
            let mut quiet = false;
            while let Ok(message) =
                self.inbox.recv_timeout(Duration::from_millis(if quiet { 150 } else { 10_000 }))
            {
                self.core.handle_library_message(&self.worker, message);
                quiet = self.core.library.as_ref().unwrap().progress.is_none();
            }
        }

        /// Clicks the sidebar entry with this label.
        fn click(&mut self, label: &str) -> SidebarOutcome {
            let panel = self.core.sidebar_panel(W, H).unwrap();
            let rect = panel
                .shapes
                .iter()
                .find_map(|s| match s {
                    Shape::Text { rect, text, .. } if text == label => Some(*rect),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("no entry {label}"));
            self.core.sidebar_click(W, H, rect.left + 2.0, rect.top + 4.0, false)
        }

        fn sidebar_texts(&self) -> Vec<(String, DipRect)> {
            let shapes = self.core.sidebar_panel(W, H).unwrap().shapes.into_iter();
            let texts = shapes.filter_map(|s| match s {
                Shape::Text { rect, text, .. } => Some((text, rect)),
                _ => None,
            });
            texts.collect()
        }

        /// Points at the entry with this label and clicks it, or `x` in its row.
        fn point_and_click(&mut self, label: &str, x: Option<f32>, double: bool) -> SidebarOutcome {
            let texts = self.sidebar_texts();
            let rect = texts.iter().find(|(t, _)| t == label).unwrap_or_else(|| panic!("{texts:?}")).1;
            let (x, y) = (x.unwrap_or(rect.left + 2.0), rect.top + 12.0);
            self.core.sidebar_hover(W, H, x, y);
            self.core.sidebar_click(W, H, x, y, double)
        }

        fn shown(&self) -> Vec<String> {
            let items = &self.core.folder_index.items;
            items
                .iter()
                .map(|p| p.strip_prefix(&self.dir).unwrap().to_string_lossy().replace('\\', "/"))
                .collect()
        }
    }

    impl Drop for Window {
        fn drop(&mut self) {
            self.core.library = None;
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn sidebar_adds_narrows_and_removes() {
        let mut w = Window::new("clicks");
        w.settle();
        assert_eq!(w.shown(), ["one/a.jpg", "one/b.jpg"]);
        assert_eq!(w.click("+ Add folder"), SidebarOutcome::PickFolder);
        let two = w.dir.join("two");
        assert!(w.core.add_library_folder(two.clone()).starts_with("Added"));
        assert!(w.core.add_library_folder(two.join("sub")).contains("no photos were found"));
        w.settle();
        assert_eq!(w.shown(), ["one/a.jpg", "one/b.jpg", "two/a.jpg"]);
        assert_eq!(w.click("two"), SidebarOutcome::Redraw);
        w.settle();
        assert_eq!(w.shown(), ["two/a.jpg"]);
        assert_eq!(w.core.library_title().unwrap(), "Library  —  two");
        assert!(matches!(w.core.remove_library_folder(&two), text if text.contains("stay")));
        w.settle();
        assert_eq!(w.shown(), ["one/a.jpg", "one/b.jpg"]);
        assert!(two.join("a.jpg").exists());
        assert_eq!(
            w.core.sidebar_click(W, H, PanelId::Folders.default_width() + 5.0, 300.0, false),
            SidebarOutcome::Outside
        );
        assert!(w.core.panel_rect(PanelId::Folders, 500.0, H).is_none(), "no room in a small window");

        // Keyboard focus: Down + Enter selects folder, Escape returns focus to Grid.
        w.core.panels.focus = UiFocus::Panel(PanelId::Folders);
        assert_eq!(w.core.sidebar_key(&TextKey::Down, W, H), SidebarOutcome::Redraw);
        assert_eq!(w.core.sidebar_key(&TextKey::Down, W, H), SidebarOutcome::Redraw);
        assert_eq!(w.core.sidebar_key(&TextKey::Enter, W, H), SidebarOutcome::Redraw);
        assert!(w.core.library.as_ref().unwrap().selection.folder.is_some());
        assert_eq!(w.core.sidebar_key(&TextKey::Escape, W, H), SidebarOutcome::Redraw);
        assert_eq!(w.core.panels.focus, UiFocus::Grid);
    }

    #[test]
    fn subfolders_can_be_removed_and_brought_back() {
        let mut w = Window::new("subfolders");
        let day = w.dir.join("one").join("day");
        std::fs::create_dir_all(day.join("raw")).unwrap();
        for file in ["one/day/c.jpg", "one/day/raw/d.jpg"] {
            std::fs::copy(w.dir.join("one/a.jpg"), w.dir.join(file)).unwrap();
        }
        w.core.sync_library_folders();
        w.settle();
        let all = ["one/a.jpg", "one/b.jpg", "one/day/c.jpg", "one/day/raw/d.jpg"];
        assert_eq!(w.shown(), all);

        // Clicking the chosen folder again changes nothing, unless wanted.
        let one = Some(w.dir.join("one"));
        let chosen = |w: &Window| w.core.library.as_ref().unwrap().selection.folder.clone();
        w.point_and_click("one", None, false);
        w.point_and_click("one", None, false);
        assert_eq!(chosen(&w), one);
        w.point_and_click("All photos", None, false);
        assert_eq!(chosen(&w), None);
        w.core.config.library_click_deselects = true;
        w.point_and_click("one", None, false);
        w.point_and_click("one", None, false);
        assert_eq!(chosen(&w), None);

        // A double-click chooses a folder and opens it, another one closes it.
        let listed = |w: &Window, label: &str| w.sidebar_texts().iter().any(|(t, _)| t == label);
        w.core.library.as_mut().unwrap().expanded.clear();
        for (open, deselects) in [(true, true), (false, true), (true, false), (false, false), (true, false)] {
            w.core.config.library_click_deselects = deselects;
            w.point_and_click("one", None, false);
            w.point_and_click("one", None, true);
            assert_eq!(listed(&w, "day"), open);
            assert_eq!(chosen(&w), one);
        }

        // The button is only there if it is wanted.
        let list_top = w.core.sidebar_layout(W, H).unwrap().list.top;
        let x = w.core.sidebar_layout(W, H).unwrap().list.right - 10.0;
        let remove_count = |w: &Window| {
            w.sidebar_texts()
                .iter()
                .filter(|(t, r)| t == "✕" && r.top >= list_top)
                .count()
        };
        w.core.config.library_remove_button = RemoveButton::Off;
        w.core.sidebar_hover(W, H, x, 300.0);
        assert_eq!(remove_count(&w), 0);
        w.core.config.library_remove_button = RemoveButton::Always;
        assert_eq!(remove_count(&w), 2);
        w.core.config.library_remove_button = RemoveButton::Hover;
        assert_eq!(remove_count(&w), 0);

        w.point_and_click("day", None, false);
        w.settle();
        assert_eq!(w.shown(), all[2..]);
        let SidebarOutcome::UndoToast(text) = w.point_and_click("day", Some(x), false) else {
            panic!("not removed");
        };
        assert!(text.contains("day") && text.contains("stay"), "{text}");
        w.settle();
        assert_eq!(w.shown(), all[..2]);
        assert!(!listed(&w, "day") && day.join("c.jpg").exists());

        // Only while the message is there
        assert_eq!(w.core.undo_folder_removal(), None);
        w.core.toast = Some(crate::core::toast::ToastState::with_undo(text));
        let panel = w.core.toast_panel(W, H).unwrap();
        let undo = panel.shapes.iter().find_map(|s| match s {
            Shape::Text { rect, text, .. } if text == "Undo" => Some(*rect),
            _ => None,
        });
        let undo = undo.unwrap();
        assert_eq!(w.core.toast_click(W, H, undo.left - 9.0, undo.top + 4.0), Some(PopupOutcome::Redraw));
        assert!(!w.core.config.library_hidden_folders.is_empty());
        let outcome = w.core.toast_click(W, H, undo.left + 9.0, undo.top + 4.0);
        assert!(matches!(outcome, Some(PopupOutcome::Toast(_))), "{outcome:?}");
        w.settle();
        assert_eq!(w.shown(), all[2..], "the folder is chosen again");

        // Adding the inner folder of a removed one brings back only that.
        w.core.remove_library_folder(&day);
        w.settle();
        assert!(w.core.add_library_folder(day.join("raw")).starts_with("Added"));
        w.core.choose_in_library(&Facet::Folder(w.dir.join("one")));
        w.settle();
        assert_eq!(w.shown(), ["one/a.jpg", "one/b.jpg", "one/day/raw/d.jpg"]);
        assert!(listed(&w, "raw"), "the way to it is open");
        let text = w.core.add_library_folder(w.dir.join("one"));
        assert!(text.contains("shown again"), "{text}");
        w.settle();
        assert_eq!(w.shown(), all);
        assert_eq!(w.core.config.library_folders, [w.dir.join("one")]);
        // Already there: chosen
        assert!(w.core.add_library_folder(day.clone()).contains("already"));
        assert_eq!(w.core.library.as_ref().unwrap().selection.folder, Some(day));
    }

    /// Choosing something can make entries of other columns disappear.
    #[test]
    fn browse_entries_are_clicked_where_they_are_shown() {
        let mut w = Window::new("aligned");
        w.settle();
        w.core.toggle_browse(&w.worker);
        let lenses = |count: usize| {
            let node = |i: usize| FacetNode {
                facet: Facet::Lens(format!("L{i}")),
                label: format!("L{i}"),
                depth: 0,
                has_children: false,
                count: 1,
                offline: false,
            };
            (0..count).map(node).collect::<Vec<_>>()
        };
        let list = |core: &AppCore| {
            let shapes = core.browse_docked_panel(W, H).unwrap().shapes.into_iter();
            let texts = shapes.filter_map(|s| match s {
                Shape::Text { rect, text, .. } if text.starts_with('L') && text != "Lens" => Some((text, rect)),
                _ => None,
            });
            texts.collect::<Vec<_>>()
        };
        w.core.library.as_mut().unwrap().nodes = lenses(40);
        w.core.browse_docked_scroll(W, H, 30.0);
        let height = w.core.browse_docked_panel(W, H).unwrap().card.height();
        for left in [20, 5] {
            w.core.library.as_mut().unwrap().nodes = lenses(left);
            assert_eq!(w.core.browse_docked_panel(W, H).unwrap().card.height(), height);
            for (label, rect) in list(&w.core) {
                w.core.library.as_mut().unwrap().selection = Selection::default();
                w.core.browse_docked_click(W, H, rect.left + 2.0, rect.top + 5.0);
                assert_eq!(w.core.chosen().lenses, [label]);
            }
        }
    }

    /// Clicks the entry with this text in the Browse panel or the bar above the images.
    fn click_text(core: &mut AppCore, in_panel: bool, label: &str) {
        let panel = if in_panel {
            core.browse_docked_panel(W, H).unwrap()
        } else {
            core.context_panels(W, H).pop().unwrap()
        };
        let rect = panel.shapes.iter().find_map(|s| match s {
            Shape::Text { rect, text, .. } if text == label => Some(*rect),
            _ => None,
        });
        let rect = rect.unwrap_or_else(|| panic!("no entry {label}: {panel:?}"));
        let (x, y) = (rect.left + 2.0, rect.top + 6.0);
        if in_panel {
            core.browse_docked_click(W, H, x, y);
        } else {
            assert_eq!(core.sidebar_click(W, H, x, y, false), SidebarOutcome::RebuildFilter, "{label}");
            core.resort_shown();
        }
    }

    fn bar_texts(core: &AppCore) -> Vec<String> {
        let panel = core.context_panels(W, H).pop().unwrap();
        let texts = panel.shapes.into_iter().filter_map(|s| match s {
            Shape::Text { text, .. } if text != "✕" => Some(text),
            _ => None,
        });
        texts.collect()
    }

    #[test]
    fn browse_panel_and_bar_narrow_down_the_library() {
        use crate::core::metadata::{write_image_metadata, MetaEdit};
        let mut w = Window::new("choose");
        let set = |file: &str, tag: &str| {
            let tags = TagSet::new([tag.to_string()]);
            let edit = MetaEdit::between(
                &ImageRatingMeta::default(),
                &ImageRatingMeta { tags, ..Default::default() },
            );
            write_image_metadata(&w.dir.join(file), &edit, false, true).unwrap();
        };
        set("one/a.jpg", "Animals/Owl");
        set("one/b.jpg", "Places/Alps");
        w.core.add_library_folder(w.dir.join("two"));
        w.settle();
        assert_eq!(bar_texts(&w.core), ["All photos"]);
        w.click("one");
        w.core.toggle_browse(&w.worker);
        assert!(w.core.is_browse_docked());
        click_text(&mut w.core, true, "Animals");
        w.settle();
        assert_eq!(w.shown(), ["one/a.jpg"]);
        click_text(&mut w.core, true, "Places");
        w.settle();
        assert_eq!(w.shown(), ["one/a.jpg", "one/b.jpg"], "one of the tags is enough");
        w.core.folder_index.filter.jpeg_files = true;
        assert_eq!(bar_texts(&w.core), ["one", "Animals", "Places", "JPEG", "Clear all"]);
        // Too narrow for all of them, but nothing leaves the bar.
        for width in [320.0, 640.0, 900.0] {
            let panel = w.core.context_panels(width, H).pop().unwrap();
            for shape in &panel.shapes {
                let (Shape::Box { rect, .. } | Shape::Text { rect, .. }) = shape else { continue };
                assert!(rect.left >= panel.card.left && rect.right <= panel.card.right, "{shape:?}");
            }
        }

        click_text(&mut w.core, false, "Animals");
        w.settle();
        assert_eq!(w.shown(), ["one/b.jpg"]);
        // "All photos" only changes the folder.
        w.click("All photos");
        w.settle();
        assert_eq!(w.shown(), ["one/b.jpg"]);
        click_text(&mut w.core, false, "Clear all");
        w.settle();
        assert_eq!((w.shown().len(), bar_texts(&w.core)), (3, vec!["All photos".to_string()]));
        assert!(!w.core.is_list_narrowed());
        // Camera data is below headings that can be folded.
        let texts = |core: &AppCore| -> Vec<String> {
            let shapes = core.browse_docked_panel(W, H).unwrap().shapes.into_iter();
            shapes.filter_map(|s| if let Shape::Text { text, .. } = s { Some(text) } else { None }).collect()
        };
        assert!(!texts(&w.core).contains(&"Lens".to_string()));
        w.core.library.as_mut().unwrap().nodes.push(FacetNode {
            facet: Facet::Lens("35 mm".into()),
            label: "35 mm".into(),
            depth: 0,
            has_children: false,
            count: 1,
            offline: false,
        });
        assert!(texts(&w.core).contains(&"35 mm".to_string()));
        click_text(&mut w.core, true, "Lens");
        assert!(!texts(&w.core).contains(&"35 mm".to_string()));
        click_text(&mut w.core, true, "Lens");
        click_text(&mut w.core, true, "35 mm");
        assert_eq!(w.core.chosen().lenses, ["35 mm"]);
        w.core.toggle_browse(&w.worker);
        assert!(!w.core.is_browse_docked());
    }

    #[test]
    fn a_new_rating_moves_an_image_only_while_the_grid_is_open() {
        let mut w = Window::new("byrating");
        w.core.set_sort_order(|c| {
            c.sort_key = crate::core::config::SortKey::Rating;
            c.sort_descending = true;
        });
        w.core.resort_library();
        w.settle();
        let b = w.dir.join("one").join("b.jpg");
        let rated = |rating| ImageRatingMeta { rating, ..Default::default() };
        let grid = w.core.overview.take();
        w.core.rating_cache.insert(b.clone(), rated(5));
        w.core.resort_library();
        w.settle();
        assert_eq!(w.shown(), ["one/a.jpg", "one/b.jpg"]);
        w.core.resort_shown();
        assert_eq!(w.shown(), ["one/b.jpg", "one/a.jpg"]);
        w.core.overview = grid;
        w.core.rating_cache.insert(b, rated(0));
        w.core.resort_library();
        w.settle();
        assert_eq!(w.shown(), ["one/a.jpg", "one/b.jpg"]);
    }

    #[test]
    fn views_change_as_configured() {
        use Action::{ToggleLibrary, ToggleOverview};
        let mut w = Window::new("views");
        w.settle();
        let (dir, core) = (w.dir.clone(), &mut w.core);
        let busy = |change| matches!(change, ViewChange::Refused(m) if m.contains("still running"));

        // In the library, nothing viewed or picked
        assert_eq!(core.view_change(ToggleLibrary, false), ViewChange::LeaveLibrary);
        assert_eq!(core.view_change(ToggleLibrary, true), ViewChange::LeaveLibrary);
        assert!(matches!(core.view_change(ToggleOverview, false), ViewChange::Refused(_)));
        let viewed = dir.join("one").join("a.jpg");
        core.current_path = Some(viewed.clone());
        assert_eq!(core.view_change(ToggleOverview, false), ViewChange::FolderOf(viewed));
        assert!(busy(core.view_change(ToggleOverview, true)));
        let picked = core.folder_index.items[1].clone();
        core.overview.as_mut().unwrap().ui.select_only(&core.folder_index.items, 1);
        assert_eq!(core.view_change(ToggleOverview, false), ViewChange::FolderOf(picked));
        core.config.grid_views = GridViews::LibraryOnly;
        assert_eq!(core.view_change(ToggleOverview, false), ViewChange::LeaveLibrary);

        // Viewing one of its images
        core.config.grid_views = GridViews::Both;
        core.overview = None;
        assert_eq!(core.view_change(ToggleLibrary, true), ViewChange::OpenGrid);

        // Without the library
        core.leave_library();
        assert!(core.library.is_none() && core.folder_index.folder.is_none());
        assert!(core.folder_index.items.is_empty());
        let whole = ViewChange::OpenLibrary(Selection::default());
        assert_eq!(core.view_change(ToggleOverview, true), ViewChange::OpenGrid);
        assert_eq!(core.view_change(ToggleLibrary, false), whole);
        assert!(busy(core.view_change(ToggleLibrary, true)));
        core.config.grid_views = GridViews::OverviewOnly;
        assert_eq!(core.view_change(ToggleLibrary, false), ViewChange::OpenGrid);
        core.config.grid_views = GridViews::LibraryOnly;
        let narrowed = Selection { folder: Some(dir.join("one")), ..Default::default() };
        assert_eq!(core.view_change(ToggleOverview, false), ViewChange::OpenLibrary(narrowed));
        core.current_path = Some(dir.join("two").join("a.jpg"));
        assert_eq!(core.view_change(ToggleOverview, false), whole, "not in the library");
    }

    #[test]
    fn escape_leads_back_to_where_the_image_was_picked() {
        let mut w = Window::new("escape");
        w.settle();
        let core = &mut w.core;
        let leads = |core: &AppCore| (core.escape_closes_grid(), core.escape_opens_grid());
        assert_eq!(core.active_view(), crate::core::config::BackgroundView::Library);
        assert!(core.grid_is_home, "there was no image to begin with");
        assert_eq!(leads(core), (false, false));
        core.config.escape_key = EscapeKey::ToImage;
        assert_eq!(leads(core), (true, false));
        core.config.escape_key = EscapeKey::StepBack;

        let grid = core.overview.take();
        assert_eq!(
            core.active_view(),
            crate::core::config::BackgroundView::Viewing,
            "viewing an image opened from the library must use Viewing, not Library"
        );
        assert_eq!(leads(core), (false, true));
        core.config.escape_key = EscapeKey::Off;
        assert_eq!(leads(core), (false, false));
        core.config.escape_key = EscapeKey::StepBack;
        core.leave_library();
        assert!(!core.escape_opens_grid(), "no folder is loaded");
        core.folder_index.folder = Some(w.dir.clone());
        assert!(core.escape_opens_grid());
        core.config.grid_views = GridViews::LibraryOnly;
        assert!(!core.escape_opens_grid());

        // An image opened from outside
        core.grid_is_home = false;
        core.config.grid_views = GridViews::Both;
        assert!(!core.escape_opens_grid());
        core.overview = grid;
        assert_eq!(core.active_view(), crate::core::config::BackgroundView::Overview);
        assert_eq!(leads(core), (true, false));
        core.fullscreen = true;
        assert_eq!(leads(core), (false, false), "leaves fullscreen first");
    }

    #[test]
    fn the_context_menu_removes_the_clicked_folder_but_no_files() {
        let mut w = Window::new("menu");
        std::fs::create_dir_all(w.dir.join("one").join("sub")).unwrap();
        std::fs::copy(w.dir.join("one/a.jpg"), w.dir.join("one/sub/c.jpg")).unwrap();
        w.core.add_library_folder(w.dir.join("two"));
        w.settle();
        assert_eq!(w.shown().len(), 4);
        let panel = w.core.sidebar_panel(W, H).unwrap();
        let place = |label: &str| {
            let found = panel.shapes.iter().find_map(|s| match s {
                Shape::Text { rect, text, .. } if text == label => Some(*rect),
                _ => None,
            });
            found.map(|r| (r.left + 2.0, r.top + 4.0)).unwrap()
        };
        let (x, y) = place("All photos");
        assert!(w.core.sidebar_menu(W, H, x, y).is_empty());
        assert_eq!(w.core.library_command(LibraryCommand::RemoveFolder), PopupOutcome::Redraw);
        let (x, y) = place("sub");
        let menu = w.core.sidebar_menu(W, H, x, y);
        assert!(matches!(menu.last(), Some(MenuEntry::Item { label, .. }) if label.contains("sub")));
        let removed = w.core.library_command(LibraryCommand::RemoveFolder);
        assert!(matches!(removed, PopupOutcome::UndoToast(text) if text.contains("stay")));
        w.settle();
        assert_eq!(w.shown(), ["one/a.jpg", "one/b.jpg", "two/a.jpg"]);
        let (x, y) = place("one");
        let menu = w.core.sidebar_menu(W, H, x, y);
        let again = MenuCommand::Library(LibraryCommand::RestoreFolders);
        assert!(matches!(menu.last(), Some(MenuEntry::Item { command, .. }) if *command == again));
        assert!(w.dir.join("one/sub/c.jpg").exists() && w.dir.join("one/a.jpg").exists());
    }

    #[test]
    fn albums_searches_and_removed_folders_survive_a_rename() {
        let mut w = Window::new("follow");
        for file in ["one/day/c.jpg", "one/day/private/d.jpg"] {
            let to = w.dir.join(file);
            std::fs::create_dir_all(to.parent().unwrap()).unwrap();
            image::RgbImage::from_pixel(9, file.len() as u32, image::Rgb([90; 3])).save(to).unwrap();
        }
        w.core.sync_library_folders();
        w.settle();
        w.click("one");
        w.core.reveal_folder(&w.dir.join("one/day"));
        w.core.remove_library_folder(&w.dir.join("one/day/private"));
        w.core.albums.add("Best", &[w.dir.join("one/day/c.jpg")]).unwrap();
        w.core.albums.save_search("Day", w.core.current_search()).unwrap();
        w.settle();
        assert_eq!(w.shown(), ["one/day/c.jpg"]);

        let new = w.dir.join("one/night");
        std::fs::rename(w.dir.join("one/day"), &new).unwrap();
        w.core.library.as_ref().unwrap().worker.rescan();
        w.settle();
        assert_eq!(w.shown(), ["one/night/c.jpg"], "still chosen, still without the removed folder");
        assert_eq!(w.core.config.library_hidden_folders, [new.join("private")]);
        assert_eq!(w.core.albums.album("Best").unwrap().images, [new.join("c.jpg")]);
        assert_eq!(w.core.albums.search("Day").unwrap().what.folder, Some(new));
    }

    /// Does what the window does with an answer of the folder menu. Deleting is only simulated.
    fn run_folder_task(w: &mut Window, outcome: PopupOutcome) -> crate::core::folder_ops::FolderTaskDone {
        let PopupOutcome::FileOp(op) = outcome else { panic!("{outcome:?}") };
        let FileOpStart::Run(op) = w.core.begin_file_op(op, false, false) else { panic!() };
        let FileOpKind::Folder(task) = &op.kind else { panic!() };
        match (op.job(), task) {
            (Some(job), _) => job().unwrap(),
            (None, FolderTask::Recycle(folder)) => std::fs::remove_dir_all(folder).unwrap(),
            _ => panic!("left to the system"),
        }
        let done = w.core.finish_folder_task(task, true);
        w.settle();
        done
    }

    fn folder_menu(w: &mut Window, folder: &str, command: LibraryCommand) -> PopupOutcome {
        w.core.library.as_mut().unwrap().menu_target = Some(MenuTarget::Folder(w.dir.join(folder)));
        w.core.library_command(command)
    }

    #[test]
    fn everything_follows_a_folder_that_is_renamed_and_moved_here() {
        let mut w = Window::new("ownmove");
        let day = w.dir.join("one/day");
        std::fs::create_dir_all(day.join("empty")).unwrap();
        image::RgbImage::from_pixel(9, 7, image::Rgb([90; 3])).save(day.join("c.jpg")).unwrap();
        w.core.sync_library_folders();
        w.settle();
        w.core.reveal_folder(&day);
        w.settle();
        assert_eq!(w.shown(), ["one/day/c.jpg"]);
        w.core.current_path = Some(day.join("c.jpg"));
        w.core.albums.add("Best", &[day.join("c.jpg")]).unwrap();
        w.core.albums.save_search("Day", w.core.current_search()).unwrap();
        w.core.user_transforms.insert(day.join("c.jpg"), Default::default());

        assert_eq!(folder_menu(&mut w, "one/day", LibraryCommand::RenameFolder), PopupOutcome::Redraw);
        let renamed = answer(&mut w.core, "Night");
        let done = run_folder_task(&mut w, renamed);
        assert_eq!(done.message.as_deref(), Some("Renamed to \u{201c}Night\u{201d}"));
        let c = w.dir.join("one/Night/c.jpg");
        assert!(done.moved.contains(&c) && done.removed.is_empty());
        assert_eq!(w.shown(), ["one/Night/c.jpg"], "still chosen");
        assert_eq!(w.core.current_path.as_ref(), Some(&c));
        assert!(w.core.user_transforms.contains_key(&c));
        assert_eq!(w.core.albums.album("Best").unwrap().images, [c]);
        let saved = |w: &Window| w.core.albums.search("Day").unwrap().what.folder.clone().unwrap();
        assert_eq!(saved(&w), w.dir.join("one/Night"));
        assert!(w.sidebar_texts().iter().any(|(t, _)| t == "Night"));

        // Out of the library: the album still finds its photo there.
        let asked = folder_menu(&mut w, "one/Night", LibraryCommand::MoveFolder);
        assert!(matches!(asked, PopupOutcome::AskFolder(..)));
        let moved = w.core.folder_chosen(w.dir.join("two"));
        run_folder_task(&mut w, moved);
        assert!(w.dir.join("two/Night/c.jpg").exists() && !w.dir.join("one/Night").exists());
        assert_eq!(w.core.albums.album("Best").unwrap().images, [w.dir.join("two/Night/c.jpg")]);
        assert_eq!(w.core.config.library_folders, [w.dir.join("one")]);
        assert_eq!(w.shown(), ["one/a.jpg", "one/b.jpg"], "all that is left");

        // The folder that was added to the library.
        folder_menu(&mut w, "one", LibraryCommand::RenameFolder);
        let renamed = answer(&mut w.core, "1");
        run_folder_task(&mut w, renamed);
        assert_eq!(w.core.config.library_folders, [w.dir.join("1")]);
        assert_eq!(w.shown(), ["1/a.jpg", "1/b.jpg"]);
    }

    #[test]
    fn folders_are_created_and_deleted_in_the_library() {
        let mut w = Window::new("newfolder");
        w.settle();
        folder_menu(&mut w, "one", LibraryCommand::NewFolder);
        let created = answer(&mut w.core, "Prints");
        run_folder_task(&mut w, created);
        assert!(w.dir.join("one/Prints").is_dir());
        assert!(w.sidebar_texts().iter().any(|(t, _)| t == "Prints"), "listed although it is empty");
        folder_menu(&mut w, "one", LibraryCommand::NewFolder);
        assert_eq!(answer(&mut w.core, "Prints"), PopupOutcome::Redraw, "taken");
        assert!(w.core.is_popup_open());
        w.core.close_popups();

        let photos = [w.dir.join("one/a.jpg"), w.dir.join("two/a.jpg")];
        w.core.albums.add("Best", &photos).unwrap();
        // Changed by another program since it was shown.
        image::RgbImage::from_pixel(9, 9, image::Rgb([1; 3])).save(&photos[0]).unwrap();
        folder_menu(&mut w, "one", LibraryCommand::DeleteFolder);
        let PopupOutcome::FileOp(op) = w.core.popup_key(&TextKey::Enter) else { panic!() };
        assert!(matches!(w.core.begin_file_op(op, false, false), FileOpStart::Refused(_)));
        w.settle();
        folder_menu(&mut w, "one", LibraryCommand::DeleteFolder);
        w.core.popup_key(&TextKey::Down);
        assert_eq!(w.core.popup_key(&TextKey::Enter), PopupOutcome::Redraw, "cancelled");
        folder_menu(&mut w, "one", LibraryCommand::DeleteFolder);
        let deleted = w.core.popup_key(&TextKey::Enter);
        let done = run_folder_task(&mut w, deleted);
        assert!(done.removed.contains(&photos[0]) && !done.removed.contains(&photos[1]));
        assert_eq!(w.core.albums.album("Best").unwrap().images, [photos[1].clone()]);
        assert!(w.core.config.library_folders.is_empty());
    }

    #[test]
    fn a_missing_library_folder_is_located() {
        let mut w = Window::new("locate");
        w.settle();
        w.core.albums.add("Best", &[w.dir.join("one/b.jpg")]).unwrap();
        std::fs::rename(w.dir.join("one"), w.dir.join("1")).unwrap();
        w.core.library.as_ref().unwrap().worker.rescan();
        w.settle();
        let row = w.sidebar_texts().into_iter().find(|(t, _)| t.starts_with("one")).unwrap().1;
        for (to, works) in [("two", false), ("1", true)] {
            let menu = w.core.sidebar_menu(W, H, row.left + 2.0, row.top + 4.0);
            assert!(matches!(&menu[0], MenuEntry::Item { label, .. } if label.starts_with("Locate")));
            let asked = w.core.library_command(LibraryCommand::LocateFolder);
            assert!(matches!(asked, PopupOutcome::AskFolder(..)));
            assert_eq!(w.core.folder_chosen(w.dir.join(to)), PopupOutcome::Redraw);
            w.settle();
            let folder = if works { "1" } else { "one" };
            assert_eq!(w.core.config.library_folders, [w.dir.join(folder)]);
            assert_eq!(w.core.albums.album("Best").unwrap().images, [w.dir.join(folder).join("b.jpg")]);
        }
        assert_eq!(w.shown(), ["1/a.jpg", "1/b.jpg"]);
    }

    #[test]
    fn an_image_from_elsewhere_closes_the_library() {
        let mut w = Window::new("leave");
        w.settle();
        let inside = w.dir.join("one").join("b.jpg");
        assert!(w.core.activate_in_library(&inside));
        assert_eq!(w.core.folder_index.current_index, Some(1));
        // Same name as an image in the library, but in another folder.
        assert!(!w.core.activate_in_library(&w.dir.join("two").join("b.jpg")));
        assert!(w.core.library.is_none());
    }

    #[test]
    fn changes_to_an_image_with_a_name_we_have_just_written_are_noticed() {
        let mut w = Window::new("samename");
        w.settle();
        let (one, two) = (w.dir.join("one").join("a.jpg"), w.dir.join("two").join("a.jpg"));
        crate::core::metadata::record_self_write(&w.core.recent_self_write, "a.jpg");
        w.core.library_file_written(&one);
        let library = w.core.library.as_ref().unwrap().id;
        let event = CatalogEvent::Changed(vec![one, two.clone()]);
        let fx = w.core.handle_library_message(&w.worker, LibraryMessage { library, event });
        assert_eq!(fx.changed_files, [two]);
    }

    #[test]
    fn changed_files_are_neither_moved_nor_deleted_unseen() {
        let mut w = Window::new("stale");
        w.settle();
        let paths = w.core.folder_index.items.clone();
        let op = |kind| FileOp { kind, paths: paths.to_vec(), pairs: 0 };
        let elsewhere = w.dir.join("two");
        assert_eq!(w.core.check_library_files(&op(FileOpKind::Recycle)), Ok(()));
        image::RgbImage::from_pixel(9, 9, image::Rgb([1; 3])).save(&paths[1]).unwrap();
        for kind in [FileOpKind::Recycle, FileOpKind::Move(elsewhere.clone())] {
            assert!(w.core.check_library_files(&op(kind)).is_err());
        }
        assert_eq!(w.core.check_library_files(&op(FileOpKind::Copy(elsewhere))), Ok(()));
        // Refusing also made it look again.
        w.settle();
        assert_eq!(w.core.check_library_files(&op(FileOpKind::Recycle)), Ok(()));
        // Our own ratings don't get in the way, even before they have been read back.
        image::RgbImage::from_pixel(7, 9, image::Rgb([2; 3])).save(&paths[0]).unwrap();
        w.core.library_file_written(&paths[0]);
        assert_eq!(w.core.check_library_files(&op(FileOpKind::Recycle)), Ok(()));
    }

    /// Types into the open popup and presses `Enter`.
    fn answer(core: &mut AppCore, text: &str) -> PopupOutcome {
        core.popup_key(&TextKey::Insert(text.into()));
        core.popup_key(&TextKey::Enter)
    }

    fn select(core: &mut AppCore, index: usize) {
        core.overview.as_mut().unwrap().ui.select_only(&core.folder_index.items, index);
    }

    #[test]
    fn images_join_and_leave_albums_without_being_deleted() {
        let mut w = Window::new("album");
        w.settle();
        select(&mut w.core, 1);
        assert_eq!(w.core.toggle_album_picker(), None);
        let added = answer(&mut w.core, "Best");
        assert_eq!(added, PopupOutcome::Toast("Added 1 image to Best".into()));
        w.core.popup_key(&TextKey::Escape);
        w.click("one");
        assert_eq!(w.click("Best"), SidebarOutcome::Redraw);
        w.settle();
        assert_eq!(w.shown(), ["one/b.jpg"]);
        assert_eq!(bar_texts(&w.core), ["Album: Best"]);

        // Deleting asks what is meant; the first answer keeps the file.
        let op = |core: &AppCore| core.file_op(FileOpKind::Recycle, core.folder_index.items.to_vec());
        let delete = op(&w.core);
        assert!(w.core.asks_before_delete(&delete));
        w.core.popup_key(&TextKey::Down);
        let answer_to_delete = w.core.popup_key(&TextKey::Enter);
        assert_eq!(answer_to_delete, PopupOutcome::FileOp(delete.clone()));
        assert!(!w.core.asks_before_delete(&delete), "answered already");
        assert!(w.core.asks_before_delete(&delete), "but only once");
        assert!(matches!(w.core.popup_key(&TextKey::Enter), PopupOutcome::Toast(t) if t.contains("stays")));
        assert!(!w.core.is_popup_open());
        w.settle();
        assert!(w.shown().is_empty() && w.dir.join("one/b.jpg").exists());
        assert_eq!(w.core.overview_empty_text(), "This album is still empty");

        // Outside of an album it just goes on.
        w.click("All photos");
        w.settle();
        assert_eq!(w.shown().len(), 2);
        let mut delete = op(&w.core);
        assert!(w.core.asks_before_delete(&delete), "there are several");
        w.core.close_popups();
        delete.paths.truncate(1);
        assert!(!w.core.asks_before_delete(&delete));

        // It may have to wait for ratings to be saved, but the user is not asked again.
        w.core.delete_confirmed = true;
        let start = w.core.begin_file_op(delete.clone(), false, true);
        assert!(matches!(start, FileOpStart::Waits(_)) && !w.core.delete_confirmed);
        let waiting = *w.core.pending_file_op.take().unwrap();
        assert_eq!(w.core.resume_file_op(waiting, false, false), FileOpStart::Run(delete));
    }

    #[test]
    fn albums_name_missing_images_until_told_to_forget_them() {
        let mut w = Window::new("missing");
        let (a, b, outside) =
            (w.dir.join("one").join("a.jpg"), w.dir.join("one").join("b.jpg"), w.dir.join("two").join("a.jpg"));
        w.core.albums.add("Best", &[a.clone(), b.clone(), outside.clone()]).unwrap();
        w.settle();
        w.click("Best");
        w.settle();
        assert_eq!(w.shown(), ["one/a.jpg", "one/b.jpg", "two/a.jpg"]);
        // Moved by us: stays in the album.
        let to = w.dir.join("two").join("moved.jpg");
        std::fs::rename(&b, &to).unwrap();
        let gone = HashSet::from([b.clone()]);
        let kind = FileOpKind::Move(w.dir.join("two"));
        assert_eq!(w.core.albums_after_file_op(&kind, &gone, &[(b, to)]), None);
        w.core.library_files_moved(&gone);
        w.settle();
        assert_eq!(w.shown(), ["one/a.jpg", "two/a.jpg", "two/moved.jpg"]);
        // Moved by another program: missing, but not forgotten.
        std::fs::remove_file(&outside).unwrap();
        w.core.library.as_ref().unwrap().worker.rescan();
        w.settle();
        assert_eq!(bar_texts(&w.core), ["Album: Best (1 not found)"]);
        assert_eq!(w.core.albums.album("Best").unwrap().images.len(), 3);
        let menu = w.core.saved_menu(Entry::Album("Best".into()));
        assert!(matches!(&menu[1], MenuEntry::Item { label, .. } if label == "Forget 1 Not Found…"));
        w.core.library_command(LibraryCommand::ForgetMissing);
        w.core.popup_key(&TextKey::Enter);
        assert_eq!(w.core.albums.album("Best").unwrap().images.len(), 3, "first answer: cancel");
        w.core.library_command(LibraryCommand::ForgetMissing);
        w.core.popup_key(&TextKey::Down);
        w.core.popup_key(&TextKey::Enter);
        w.settle();
        assert_eq!(bar_texts(&w.core), ["Album: Best"]);
        // Deleted by us.
        w.core.albums_after_file_op(&FileOpKind::Recycle, &HashSet::from([a]), &[]);
        assert_eq!(w.core.albums.album("Best").unwrap().images.len(), 1);
    }

    #[test]
    fn saved_searches_bring_back_every_choice() {
        let mut w = Window::new("search");
        w.settle();
        assert!(matches!(w.core.ask_to_save_search(), SidebarOutcome::Toast(_)), "nothing chosen");
        w.click("one");
        w.core.folder_index.filter.jpeg_files = true;
        w.core.folder_index.search_query = "b.".into();
        w.core.resort_shown();
        let low = Shot { iso: 100, ..Default::default() };
        let chosen = &mut w.core.library.as_mut().unwrap().selection;
        chosen.lenses = vec!["35 mm".into()];
        chosen.ranges = vec![ShotRange::of(Setting::Iso, &low).unwrap()];
        assert_eq!(bar_texts(&w.core)[..3], ["one", "35 mm", "ISO up to 200"]);
        let what = w.core.current_search();
        assert_eq!(w.core.ask_to_save_search(), SidebarOutcome::Redraw);
        answer(&mut w.core, "My b");
        assert!(!w.core.is_popup_open());

        w.core.clear_filters();
        w.click("All photos");
        w.settle();
        assert_eq!(w.shown().len(), 2);
        assert_ne!(w.core.current_search(), what);
        assert_eq!(w.click("My b"), SidebarOutcome::RebuildFilter);
        w.settle();
        assert!(w.shown().is_empty(), "taken with neither");
        assert_eq!(w.core.current_search(), what);
        w.core.clear_library_choices();
        w.settle();
        assert_eq!(w.shown(), ["one/b.jpg"]);
        assert!(w.core.search_bar.open && w.core.search_bar.query == "b.");

        // The name is taken, so the popup stays.
        w.core.ask_to_save_search();
        answer(&mut w.core, "my B");
        assert!(w.core.is_popup_open());
        w.core.close_popups();

        // Never shows more than what was saved.
        w.core.clear_filters();
        w.core.remove_library_folder(&w.dir.join("one"));
        assert!(matches!(w.core.open_search("My b"), SidebarOutcome::Toast(t) if t.contains("folder")));
        assert!(!w.core.is_list_narrowed());

        w.core.library.as_mut().unwrap().menu_target =
            Some(MenuTarget::Entry(Entry::Search("My b".into())));
        w.core.library_command(LibraryCommand::Delete);
        w.core.popup_key(&TextKey::Enter);
        assert!(w.core.albums.searches().is_empty());
    }

    #[test]
    fn folders_can_be_left_out() {
        let mut w = Window::new("without");
        for file in ["one/day/c.jpg", "one/day/raw/d.jpg", "one/x/e.jpg"] {
            let path = w.dir.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::copy(w.dir.join("one/a.jpg"), path).unwrap();
        }
        w.core.sync_library_folders();
        w.settle();
        let (one, day) = (w.dir.join("one"), w.dir.join("one").join("day"));
        let leave_out = |w: &mut Window, folder: &str| {
            folder_menu(w, folder, LibraryCommand::LeaveOutFolder);
            w.settle();
        };
        let count = |w: &Window, folder: &Path| {
            let nodes = &w.core.library.as_ref().unwrap().nodes;
            nodes.iter().find(|n| n.facet == Facet::Folder(folder.to_path_buf())).unwrap().count
        };
        let without = |w: &Window| w.core.library.as_ref().unwrap().selection.without.clone();

        leave_out(&mut w, "one/day");
        let rest = ["one/a.jpg", "one/b.jpg", "one/x/e.jpg"];
        assert_eq!(w.shown(), rest);
        assert_eq!((count(&w, &one), count(&w, &day)), (3, 2), "it still tells what is in it");
        assert_eq!(w.core.library.as_ref().unwrap().total, 3);
        assert_eq!(bar_texts(&w.core)[..2], ["All photos", "Not in day"]);
        assert!(w.sidebar_texts().iter().any(|(t, _)| t == "day (excluded)"));
        assert!(w.core.is_list_narrowed());

        // The folder around it can be chosen as well, and further ones left out.
        w.click("one");
        w.settle();
        assert_eq!(w.shown(), rest);
        leave_out(&mut w, "one/x");
        assert_eq!(w.shown(), rest[..2]);
        let what = w.core.current_search();
        w.core.albums.save_search("Rest", what.clone()).unwrap();

        // The same with a click.
        let texts = w.sidebar_texts();
        let rect = texts.iter().find(|(t, _)| t == "one").unwrap().1;
        for left_out in [3, 2] {
            assert!(w.core.exclude_at(W, H, rect.left + 2.0, rect.top + 12.0));
            assert_eq!(without(&w).contains(&one), left_out == 3);
            w.settle();
        }
        w.core.choose_in_library(&Facet::Folder(one.clone()));
        for folder in [&day, &one.join("x")] {
            w.core.choose_in_library(&Facet::Without(folder.clone()));
        }
        w.settle();

        // Clicking it in the bar takes it back, and so does choosing the folder or one in it.
        click_text(&mut w.core, false, "Not in x");
        assert_eq!(without(&w), std::slice::from_ref(&day));
        w.core.choose_in_library(&Facet::Folder(day.join("raw")));
        w.settle();
        assert_eq!((w.shown(), without(&w)), (vec!["one/day/raw/d.jpg".to_string()], vec![]));

        // Leaving out the folder around the chosen one shows all the others.
        leave_out(&mut w, "one/day");
        assert_eq!(w.shown(), rest);
        // From inside, the menu brings back the whole folder.
        leave_out(&mut w, "one/day/raw");
        assert_eq!(w.shown().len(), 5);

        w.click("Rest");
        w.settle();
        assert_eq!((w.shown(), w.core.current_search()), (vec!["one/a.jpg".into(), "one/b.jpg".into()], what));

        // Taken out of the library and back
        w.core.toast = Some(crate::core::toast::ToastState::with_undo(w.core.remove_library_folder(&day)));
        assert_eq!(without(&w), [one.join("x")]);
        w.core.undo_folder_removal().unwrap();
        w.settle();
        assert_eq!(w.shown(), rest[..2]);

        // It has another name now.
        folder_menu(&mut w, "one/day", LibraryCommand::RenameFolder);
        let renamed = answer(&mut w.core, "Night");
        run_folder_task(&mut w, renamed);
        assert_eq!(w.shown(), rest[..2]);
        w.core.clear_filters();
        w.settle();
        assert_eq!(w.shown().len(), 5);
    }

    #[test]
    fn images_are_dragged_onto_folders_and_albums() {
        use crate::core::drag::DragStep;
        let mut w = Window::new("drag");
        for file in ["one/a.xmp", "one/a.arw", "one/a.arw.xmp", "one/trip/inner/x.txt", "one/trip/a.jpg"] {
            let path = w.dir.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, file).unwrap();
        }
        w.core.albums.create("Best").unwrap();
        w.core.sync_library_folders();
        w.settle();
        w.click("one");
        w.settle();
        assert_eq!(w.shown(), ["one/a.arw", "one/a.jpg", "one/b.jpg", "one/trip/a.jpg"]);
        let on = |w: &Window, label: &str| {
            let texts = w.sidebar_texts();
            let rect = texts.iter().find(|(t, _)| t == label).unwrap_or_else(|| panic!("{texts:?}")).1;
            (rect.left + 2.0, rect.top + 12.0)
        };
        let selected = |w: &Window| w.core.overview.as_ref().unwrap().ui.selected_count();
        let grab = |w: &mut Window, to: (f32, f32)| {
            let from = (600.0, 300.0);
            w.core.press_image(0, false, false, false, from);
            assert_eq!(w.core.drag_moved(W, H, (603.0, 300.0)), DragStep::Nothing, "still a click");
            assert_eq!(w.core.drag_moved(W, H, to), DragStep::Begin);
            let paths = w.core.file_op_targets().unwrap();
            w.core.start_drag(paths);
            w.core.drag_moved(W, H, to);
        };
        let label = |w: &mut Window, copy: bool| -> Vec<String> {
            let start = Instant::now();
            while !w.core.drag_tick(W, H, copy) && start.elapsed() < Duration::from_secs(5) {
                std::thread::sleep(Duration::from_millis(5));
            }
            let shapes = w.core.drag_panel(W, H).unwrap().shapes.into_iter();
            shapes.filter_map(|s| if let Shape::Text { text, .. } = s { Some(text) } else { None }).collect()
        };

        // A click on one of several selected images selects only that one, but not before the button
        // is released: they may be dragged.
        w.core.press_image(0, false, false, false, (600.0, 300.0));
        w.core.press_image(1, false, true, false, (600.0, 300.0));
        assert_eq!(selected(&w), 2);
        w.core.press_image(0, false, false, false, (600.0, 300.0));
        assert_eq!(selected(&w), 2);
        assert_eq!(w.core.drop_images(W, H, false), PopupOutcome::Redraw);
        assert_eq!(selected(&w), 1);
        w.core.press_image(1, false, true, false, (600.0, 300.0));

        // Nothing happens beside a target.
        let trip = on(&w, "trip");
        grab(&mut w, (700.0, 400.0));
        assert_eq!(label(&mut w, false)[1], "Drop on a folder (Ctrl: copy) or album");
        assert_eq!(w.core.drop_images(W, H, false), PopupOutcome::Redraw);
        assert_eq!(selected(&w), 2);

        let to = on(&w, "Best");
        grab(&mut w, to);
        assert!(matches!(w.core.drop_images(W, H, false), PopupOutcome::Toast(t) if t == "Added 2 images to Best"));
        assert_eq!(w.core.albums.album("Best").unwrap().images.len(), 2);

        // Resting on a closed folder opens it.
        grab(&mut w, trip);
        assert!(w.core.is_closed_folder(&w.dir.join("one").join("trip")));
        let text = label(&mut w, false);
        assert!(text[0].starts_with("2 images + 2 XMP"), "{text:?}");
        assert_eq!(text[1], "Move to trip");
        assert_eq!(label(&mut w, true)[1], "Copy to trip");
        assert_eq!(label(&mut w, false)[1], "Move to trip");
        label(&mut w, false);
        assert!(!w.core.is_closed_folder(&w.dir.join("one").join("trip")));

        // The files of a picture stay together, and the one that is there is not replaced.
        let PopupOutcome::FileOp(op) = w.core.drop_images(W, H, false) else { panic!() };
        assert!(!w.core.is_dragging_images());
        let FileOpStart::Run(op) = w.core.begin_file_op(op, false, false) else { panic!() };
        let FileOpKind::Move(dest) = &op.kind else { panic!() };
        let files: Vec<PathBuf> = op.paths.iter().cloned().chain(op.sidecars()).collect();
        let mut moved = Vec::new();
        assert!(crate::core::overview::transfer_files(&files, dest, false, &mut moved).is_empty());
        for file in ["a (1).jpg", "a (1).arw", "a (1).xmp", "a (1).arw.xmp"] {
            assert!(dest.join(file).exists(), "{file}");
        }
        assert_eq!(std::fs::read(dest.join("a.jpg")).unwrap(), b"one/trip/a.jpg");
        let one = w.dir.join("one");
        assert_eq!(std::fs::read_dir(&one).unwrap().count(), 2, "b.jpg and trip");

        // The message takes it back, with the names and the sidecars of before and new ones.
        let removed = op.removed_paths();
        assert!(w.core.albums_after_file_op(&op.kind, &removed, &moved).is_none());
        w.core.apply_file_op_removals(&removed);
        assert!(w.core.can_undo_file_op());
        w.core.toast = Some(w.core.file_op_toast(&op, removed.len()));
        w.core.last_edit_id += 1;
        std::fs::remove_file(dest.join("a (1).arw.xmp")).unwrap();
        std::fs::write(dest.join("a (1).jpg.xmp"), "new").unwrap();
        std::fs::write(one.join("a.arw"), "other").unwrap();
        let undo = |w: &mut Window| {
            let Some(PopupOutcome::FileOp(op)) = w.core.undo_from_toast() else { panic!() };
            let FileOpStart::Run(op) = w.core.begin_file_op(op, false, false) else { panic!() };
            let result = op.job().unwrap()();
            let FileOpKind::Rename(job) = &op.kind else { panic!() };
            (result, w.core.finish_rename(job).1)
        };
        let (result, message) = undo(&mut w);
        assert!(result.unwrap_err().contains("another file in its old place") && message.is_none());
        assert_eq!(std::fs::read(one.join("a.arw")).unwrap(), b"other");
        assert!(dest.join("a (1).arw").exists() && dest.join("a (1).jpg").exists());
        std::fs::remove_file(one.join("a.arw")).unwrap();
        assert_eq!(undo(&mut w), (Ok(()), Some("Moved a.arw back to one".into())));
        for file in ["a.jpg", "a.arw", "a.xmp", "a.jpg.xmp"] {
            assert!(one.join(file).exists(), "{file}");
        }
        assert_eq!(std::fs::read_dir(dest).unwrap().count(), 2, "a.jpg and inner, as before");
        assert!(w.core.albums.album("Best").unwrap().images.contains(&one.join("a.jpg")));
        assert!(matches!(w.core.undo_from_toast(), Some(PopupOutcome::Toast(_))), "only once");
    }

    #[test]
    fn what_is_out_of_sight_does_not_stay_selected() {
        let mut w = Window::new("hidden");
        w.settle();
        let select_all = |core: &mut AppCore| {
            let items = core.folder_index.items.clone();
            let ui = &mut core.overview.as_mut().unwrap().ui;
            // As if ratings were still being read, so that images turning up later join in.
            ui.select_all(&items, &core.folder_index.filter, "", true);
            assert_eq!(ui.selected_count(), items.len());
        };
        select_all(&mut w.core);
        w.click("one");
        assert_eq!(w.core.overview.as_ref().unwrap().ui.selected_count(), 0);
        w.settle();
        w.core.sync_overview_items(W, H);
        assert_eq!(w.core.overview.as_ref().unwrap().ui.selected_count(), 0);
        select_all(&mut w.core);
        assert_eq!(w.click("Library"), SidebarOutcome::Redraw);
        assert_eq!(w.core.overview.as_ref().unwrap().ui.selected_count(), 2, "just the title");
    }

    #[test]
    fn settings_from_a_file_keep_the_folders_unless_it_has_its_own() {
        let mut w = Window::new("import");
        w.settle();
        let two = w.dir.join("two");
        let _ = w.core.replace_config(AppConfig::default());
        assert_eq!(w.core.config.library_folders, [w.dir.join("one")]);
        w.click("one");
        let _ = w.core.replace_config(AppConfig { library_folders: vec![two], ..Default::default() });
        assert_eq!(w.core.library.as_ref().unwrap().selection, Selection::default());
        w.settle();
        assert_eq!(w.shown(), ["two/a.jpg"]);
    }

    #[test]
    fn choices_by_metadata_wait_until_the_files_have_been_checked() {
        let mut w = Window::new("unsafe");
        w.settle();
        let path = w.dir.join("one").join("a.jpg");
        let paths = [path.clone()];
        w.core.library.as_mut().unwrap().unverified.insert(path);
        assert!(!w.core.is_library_choice_unsafe(&paths), "chosen by name");
        w.core.library.as_mut().unwrap().selection.cameras = vec!["X100V".into()];
        assert!(w.core.is_library_choice_unsafe(&paths), "another photo may have that name now");
        w.core.library.as_mut().unwrap().selection.cameras.clear();
        w.core.folder_index.filter.rejected = true;
        assert!(w.core.is_library_choice_unsafe(&paths));
        w.core.library.as_mut().unwrap().unverified.clear();
        assert!(!w.core.is_library_choice_unsafe(&paths));
    }

    #[test]
    fn a_view_never_replaces_what_has_just_been_edited() {
        let mut w = Window::new("edit");
        w.settle();
        let path = w.dir.join("one").join("a.jpg");
        let edited =
            ImageRatingMeta { rating: 5, tags: TagSet::new(["New".into()]), ..Default::default() };
        w.core.rating_cache.insert(path.clone(), edited.clone());
        w.core.resort_library();
        w.settle();
        assert_eq!(w.core.rating_cache[&path], edited);
    }

    #[test]
    fn ctrl_tab_cycles_eligible_folders_remembers_scroll_and_coalesces() {
        let mut w = Window::new("ctrl_tab");
        let one = w.dir.join("one");
        let sub = one.join("sub");
        let empty = one.join("empty");
        let two = w.dir.join("two");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::create_dir_all(&empty).unwrap();
        std::fs::write(sub.join("s.jpg"), "sub").unwrap();
        w.core.add_library_folder(two.clone());
        w.settle();

        // Collapse `one` so `sub` is hidden, mark a synthetic offline folder, and exclude nothing yet.
        let offline = w.dir.join("offline_root");
        {
            let lib = w.core.library.as_mut().unwrap();
            lib.expanded.remove(&Facet::Folder(one.clone()));
            lib.nodes.push(FacetNode {
                facet: Facet::Folder(offline.clone()),
                label: "offline_root".into(),
                count: 5,
                depth: 0,
                has_children: false,
                offline: true,
            });
        }
        // Keep a filter and select an image so we verify filters persist while selection clears.
        w.core.folder_index.filter.accepted = true;
        w.core.press_image(0, false, false, false, (600.0, 300.0));
        assert_eq!(w.core.overview.as_ref().unwrap().ui.selected_count(), 1);

        // Default: skip collapsed (`sub`), skip empty (`empty`), skip offline (`offline_root`).
        assert!(w.core.config.ctrl_tab_skip_collapsed);
        assert!(w.core.cycle_library_folder(true, false));
        assert_eq!(w.core.chosen().folder.as_deref(), Some(one.as_path()));
        assert_eq!(w.core.overview.as_ref().unwrap().ui.selected_count(), 0);
        assert!(w.core.folder_index.filter.accepted);
        w.settle();

        // Scroll in `one` is remembered when stepping to `two` and back.
        w.core.overview.as_mut().unwrap().ui.scroll_y_dip = 140.0;
        assert!(w.core.cycle_library_folder(true, false));
        assert_eq!(w.core.chosen().folder.as_deref(), Some(two.as_path()));
        w.settle();
        assert_eq!(w.core.overview.as_ref().unwrap().ui.scroll_y_dip, 0.0);

        // Wrap around back to `one` restores scroll (and works while Folders panel is hidden).
        w.core.toggle_panel(PanelId::Folders);
        assert!(!w.core.is_panel_visible(PanelId::Folders));
        assert!(w.core.cycle_library_folder(true, false));
        assert_eq!(w.core.chosen().folder.as_deref(), Some(one.as_path()));
        w.settle();
        assert_eq!(w.core.overview.as_ref().unwrap().ui.scroll_y_dip, 140.0);

        // Excluding `two` skips it when cycling.
        w.core.library.as_mut().unwrap().selection.without.push(two.clone());
        assert!(!w.core.cycle_library_folder(true, false), "only `one` is eligible now");
        w.core.library.as_mut().unwrap().selection.without.clear();

        // With `ctrl_tab_skip_collapsed = false`, `sub` is visited and `one` is expanded.
        w.core.config.ctrl_tab_skip_collapsed = false;
        assert!(!w.core.library.as_ref().unwrap().expanded.contains(&Facet::Folder(one.clone())));
        assert!(w.core.cycle_library_folder(true, false));
        assert_eq!(w.core.chosen().folder.as_deref(), Some(sub.as_path()));
        assert!(w.core.library.as_ref().unwrap().expanded.contains(&Facet::Folder(one.clone())));
        w.settle();

        // Holding down (`is_repeat = true`) coalesces queries until `flush_deferred_library_query`.
        let q_before = w.core.library.as_ref().unwrap().query_id;
        assert!(w.core.cycle_library_folder(true, true));
        assert_eq!(w.core.chosen().folder.as_deref(), Some(two.as_path()));
        assert_eq!(w.core.library.as_ref().unwrap().query_id, q_before, "no query while held");
        assert!(w.core.cycle_library_folder(true, true));
        assert_eq!(w.core.chosen().folder.as_deref(), Some(one.as_path()));
        assert_eq!(w.core.library.as_ref().unwrap().query_id, q_before, "still coalesced");
        w.core.flush_deferred_library_query();
        assert_ne!(w.core.library.as_ref().unwrap().query_id, q_before, "one final query on release");
        w.settle();
    }
}

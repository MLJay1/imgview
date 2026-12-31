//! What the sidebar of the library does with whole folders: create, rename, move, copy and delete.

use crate::core::albums::path_key;
use crate::core::app::AppCore;
use crate::core::catalog::Facet;
use crate::core::library::quoted_name;
use crate::core::library_folders::FolderMoves;
use crate::core::overview::{FileOp, FileOpKind};
use crate::core::popup::PopupOutcome;
use crate::core::rename::{check_name, rename_no_replace};
use std::collections::{HashMap, HashSet};
use std::io::{Error, ErrorKind};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Runs like other file operations, see `FileOpKind::Folder`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FolderTask {
    Create(PathBuf),
    /// To another name, another place, or both.
    Move { from: PathBuf, to: PathBuf },
    Copy { from: PathBuf, to: PathBuf },
    Recycle(PathBuf),
}

/// What the window has to do after a folder task.
#[derive(Debug, Default)]
pub struct FolderTaskDone {
    pub message: Option<String>,
    /// Images that are gone.
    pub removed: HashSet<PathBuf>,
    /// Images that are somewhere else: the old and the new places.
    pub moved: Vec<PathBuf>,
}

impl FolderTask {
    pub fn op(self) -> FileOp {
        FileOp { kind: FileOpKind::Folder(self), paths: Vec::new(), pairs: 0 }
    }

    /// Whether the system does it, because it shows its progress or has the Recycle Bin.
    pub fn is_for_system(&self) -> bool {
        matches!(self, Self::Copy { .. } | Self::Recycle(_))
    }

    /// Does what isn't left to the system. Never replaces anything.
    pub fn run(&self) -> Result<(), String> {
        match self {
            Self::Create(folder) => {
                std::fs::create_dir(folder).map_err(|e| explain("create", folder, folder, &e))
            }
            Self::Move { from, to } => {
                // We may be reading a photo in it ourselves right now, which is over soon.
                for _ in 0..10 {
                    match rename_no_replace(from, to) {
                        Err(e) if is_in_use(&e) => std::thread::sleep(Duration::from_millis(150)),
                        done => return done.map_err(|e| explain("move", from, to, &e)),
                    }
                }
                rename_no_replace(from, to).map_err(|e| explain("move", from, to, &e))
            }
            Self::Copy { .. } | Self::Recycle(_) => Ok(()),
        }
    }
}

fn is_in_use(e: &Error) -> bool {
    const SHARING_VIOLATION: i32 = 32;
    cfg!(windows)
        && (e.kind() == ErrorKind::PermissionDenied || e.raw_os_error() == Some(SHARING_VIOLATION))
}

fn explain(verb: &str, folder: &Path, to: &Path, e: &Error) -> String {
    match e.kind() {
        ErrorKind::AlreadyExists => format!("There is already a {} in that place", quoted_name(to)),
        ErrorKind::CrossesDevices => {
            "That is another drive. Copy the folder there, then delete this one".to_string()
        }
        _ if verb == "move" && is_in_use(e) => {
            format!("{} can't be moved or renamed: another program has something in it open", quoted_name(folder))
        }
        _ => format!("Could not {verb} {}: {e}", quoted_name(folder)),
    }
}

/// Copies a folder with everything in it. `to` must not exist yet.
#[cfg(any(not(windows), test))]
pub fn copy_folder(from: &Path, to: &Path) -> Result<(), String> {
    fn copy(from: &Path, to: &Path) -> std::io::Result<()> {
        // Listed first, so that it never finds its own copies.
        let entries = std::fs::read_dir(from)?.collect::<std::io::Result<Vec<_>>>()?;
        std::fs::create_dir(to)?;
        for entry in entries {
            let (source, target) = (entry.path(), to.join(entry.file_name()));
            let kind = entry.file_type()?;
            if kind.is_dir() {
                copy(&source, &target)?;
                continue;
            }
            #[cfg(unix)]
            if kind.is_symlink() {
                std::os::unix::fs::symlink(std::fs::read_link(&source)?, &target)?;
                continue;
            }
            std::fs::OpenOptions::new().write(true).create_new(true).open(&target)?;
            crate::core::overview::copy_onto(&source, &target, false)?;
        }
        Ok(())
    }
    copy(from, to).map_err(|e| format!("Not everything in {} was copied: {e}", quoted_name(from)))
}

fn is_same_place(a: &Path, b: &Path) -> bool {
    path_key(a) == path_key(b) || matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b)
}

fn is_inside(folder: &Path, path: &Path) -> bool {
    let below = |folder: &Path, path: &Path| PathBuf::from(path_key(path)).starts_with(path_key(folder));
    below(folder, path)
        || matches!((folder.canonicalize(), path.canonicalize()), (Ok(f), Ok(p)) if below(&f, &p))
}

/// The task for copying or moving `folder` into `dest`, which the user has chosen.
pub(crate) fn transfer_into(folder: PathBuf, dest: &Path, copy: bool) -> Result<FolderTask, String> {
    let Some(name) = folder.file_name() else { return Err("A whole drive can't be moved or copied".into()) };
    if is_inside(&folder, dest) {
        return Err("A folder can't go into itself".into());
    }
    if !copy {
        if folder.parent().is_some_and(|parent| is_same_place(parent, dest)) {
            return Err(format!("{} is in that folder already", quoted_name(&folder)));
        }
        return Ok(FolderTask::Move { to: dest.join(name), from: folder });
    }
    let free = |name: &PathBuf| name.symlink_metadata().is_err();
    let numbered = |n: u32| {
        let mut name = name.to_os_string();
        name.push(format!(" ({n})"));
        dest.join(name)
    };
    let to = std::iter::once(dest.join(name)).chain((1..1000).map(numbered)).find(free);
    to.map(|to| FolderTask::Copy { from: folder, to }).ok_or_else(|| "There are too many copies already".into())
}

/// The path of a folder called `name` in `parent`, if it can have that name. `old` is what it was
/// called so far.
pub(crate) fn named_folder(parent: &Path, name: &str, old: Option<&Path>) -> Result<PathBuf, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("Type a name first".into());
    }
    check_name(name).map_err(|e| e.replace("file names", "folder names"))?;
    let folder = parent.join(name);
    // Upper and lower case may change.
    let is_itself = old.is_some_and(|old| path_key(old) == path_key(&folder));
    if !is_itself && folder.symlink_metadata().is_ok() {
        return Err("There is something with this name already".into());
    }
    Ok(folder)
}

impl AppCore {
    /// Call when `task` has run, or part of it. Everything that refers to the folder follows it.
    pub fn finish_folder_task(&mut self, task: &FolderTask, done: bool) -> FolderTaskDone {
        self.renaming = false;
        let mut out = FolderTaskDone::default();
        match task {
            FolderTask::Create(folder) if done => {
                if let (Some(library), Some(parent)) = (&mut self.library, folder.parent()) {
                    library.expanded.insert(Facet::Folder(parent.to_path_buf()));
                }
                out.message = Some(format!("Created {}", quoted_name(folder)));
            }
            FolderTask::Move { from, to } if done => {
                let error = self.folder_moved(from, to, &mut out.moved);
                out.message = Some(error.unwrap_or_else(|| {
                    if from.parent() == to.parent() {
                        format!("Renamed to {}", quoted_name(to))
                    } else {
                        let place = to.parent().unwrap_or(to);
                        format!("Moved {} to {}", quoted_name(to), quoted_name(place))
                    }
                }));
            }
            FolderTask::Copy { from, to } if done => {
                let place = to.parent().unwrap_or(to);
                out.message = Some(format!("Copied {} to {}", quoted_name(from), quoted_name(place)));
            }
            // Asked again, because a part may be left.
            FolderTask::Recycle(folder) if done && matches!(folder.try_exists(), Ok(false)) => {
                out.removed = self.images_in(folder);
                let bin = if cfg!(windows) { "Recycle Bin" } else { "Trash" };
                let error = self.folder_deleted(folder, &out.removed);
                let message = format!("Moved {} to the {bin}", quoted_name(folder));
                out.message = Some(error.unwrap_or(message));
            }
            FolderTask::Recycle(folder) if done => {
                out.message = Some(format!("{} is still there: not everything could be deleted", quoted_name(folder)));
            }
            _ => {}
        }
        self.library_files_moved(&out.removed);
        out
    }

    /// Every image in `folder` that we know anything about.
    fn images_in(&self, folder: &Path) -> HashSet<PathBuf> {
        let folder = PathBuf::from(path_key(folder));
        let known = self.folder_index.all_items.iter();
        let known = known.chain(&self.current_path).chain(self.rating_cache.keys());
        let known = known.chain(self.user_transforms.keys()).chain(&self.unreadable_ratings);
        let known = known.chain(self.albums.albums().iter().flat_map(|a| &a.images));
        known.filter(|p| Path::new(&path_key(p)).starts_with(&folder)).cloned().collect()
    }

    /// Returns what went wrong.
    fn folder_moved(&mut self, from: &Path, to: &Path, touched: &mut Vec<PathBuf>) -> Option<String> {
        let places = FolderMoves::new(&[(from.to_path_buf(), to.to_path_buf())]);
        let images = self.images_in(from).into_iter();
        let map: HashMap<PathBuf, PathBuf> =
            images.filter_map(|p| places.new_place(&p).map(|to| (p, to))).collect();
        self.last_rename = None;
        self.last_move = None;
        *touched = self.files_have_new_names(&map);
        let own_folders = [
            &mut self.last_transfer_dir,
            &mut self.last_export_dir,
            &mut self.folder_index.folder,
        ];
        for folder in own_folders.into_iter().flatten() {
            places.follow(folder);
        }
        let mut folders = self.config.library();
        folders.follow(&places);
        if let Some(library) = &self.library {
            library.worker.folder_moved(from.to_path_buf(), to.to_path_buf(), folders);
        }
        let error = self.follow_folders(&places).err();
        // It may have left the library.
        self.sync_library_folders();
        error
    }

    /// Returns what went wrong.
    fn folder_deleted(&mut self, folder: &Path, images: &HashSet<PathBuf>) -> Option<String> {
        self.tag_edits.files_deleted(images);
        let forgotten = self.albums.forget(images);
        let mut folders = self.config.library();
        folders.shown.retain(|f| !f.starts_with(folder));
        if folders != self.config.library() {
            self.change_library(folders);
        }
        if let Some(library) = &mut self.library {
            library.selection.without.retain(|w| !w.starts_with(folder));
        }
        let shown = self.library.as_mut().and_then(|library| library.selection.folder.as_mut());
        if let Some(shown) = shown.filter(|f| f.starts_with(folder))
            && let Some(parent) = folder.parent()
        {
            *shown = parent.to_path_buf();
            self.sync_library_folders();
            self.resort_library();
        }
        self.albums_changed();
        forgotten.err()
    }

    /// The answer to the question where the folder should go.
    pub(crate) fn transfer_folder(&mut self, folder: PathBuf, dest: &Path, copy: bool) -> PopupOutcome {
        match transfer_into(folder, dest, copy) {
            Ok(task) => {
                self.last_transfer_dir = Some(dest.to_path_buf());
                if let FolderTask::Move { ref from, .. } | FolderTask::Copy { ref from, .. } = task {
                    let hidden = self.hidden_rejected_in_folder(from);
                    if hidden > 0 {
                        self.ask_to_transfer_folder(task, hidden);
                        return PopupOutcome::Redraw;
                    }
                }
                PopupOutcome::FileOp(task.op())
            }
            Err(message) => PopupOutcome::Toast(message),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("imgview_folder_{name}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("a/sub")).unwrap();
        fs::create_dir_all(dir.join("b")).unwrap();
        fs::write(dir.join("a/sub/photo.jpg"), "photo").unwrap();
        fs::write(dir.join("a/notes.txt"), "notes").unwrap();
        fs::write(dir.join("b/other.jpg"), "other").unwrap();
        dir
    }

    #[test]
    fn a_folder_never_replaces_another_one() {
        let dir = temp_dir("clash");
        let (a, b) = (dir.join("a"), dir.join("b"));
        assert!(named_folder(&dir, "b", Some(&a)).is_err());
        assert_eq!(named_folder(&dir, " c ", Some(&a)), Ok(dir.join("c")));
        for wrong in ["", " ", "x/y", "..", "CON"] {
            assert!(named_folder(&dir, wrong, None).is_err(), "{wrong}");
        }
        // Someone else was faster.
        for task in [FolderTask::Create(b.clone()), FolderTask::Move { from: a.clone(), to: b.clone() }] {
            assert!(task.run().unwrap_err().contains("already"), "{task:?}");
        }
        assert!(copy_folder(&a, &b).is_err());
        assert_eq!(fs::read_dir(&b).unwrap().count(), 1, "nothing was added to it");
        assert!(a.join("sub/photo.jpg").exists());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_folder_does_not_go_into_itself() {
        let dir = temp_dir("itself");
        let a = dir.join("a");
        for copy in [true, false] {
            for dest in [a.clone(), a.join("sub")] {
                assert!(transfer_into(a.clone(), &dest, copy).is_err());
            }
        }
        assert!(transfer_into(a.clone(), &dir, false).is_err(), "is there already");
        let to = dir.join("b/a");
        let task = transfer_into(a.clone(), &dir.join("b"), false);
        assert_eq!(task, Ok(FolderTask::Move { from: a.clone(), to }));
        let Ok(FolderTask::Copy { from, to }) = transfer_into(a, &dir, true) else { panic!() };
        assert_eq!(to, dir.join("a (1)"));
        copy_folder(&from, &to).unwrap();
        assert_eq!(fs::read(to.join("sub/photo.jpg")).unwrap(), b"photo");
        assert_eq!(fs::read(to.join("notes.txt")).unwrap(), b"notes");
        assert!(from.join("sub/photo.jpg").exists());
        let _ = fs::remove_dir_all(dir);
    }
}

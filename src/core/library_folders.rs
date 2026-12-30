//! Which folders belong to the library: those that were added, with everything below them, except
//! for subfolders that were taken out again. Only rules, no disk access.

use crate::core::albums::path_key;
use crate::core::catalog::is_skipped_dir;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LibraryFolders {
    /// Can be inside a hidden folder, or one that is skipped because of its name.
    pub shown: Vec<PathBuf>,
    /// Can only be inside a shown folder.
    pub hidden: Vec<PathBuf>,
    /// Whether the videos in them belong to the library as well.
    pub videos: bool,
}

/// What adding a folder came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Added {
    /// It wasn't part of the library. Folders below it that were taken out before stay out.
    New { still_hidden: usize },
    /// It was there already; now also the folders below it that had been taken out.
    Restored(usize),
    Already,
}

/// Folders that are somewhere else now, or have another name.
#[derive(Debug, Default)]
pub struct FolderMoves {
    /// `path_key` of the old place, and the new one. The deepest folders come first.
    moves: Vec<(PathBuf, PathBuf)>,
}

impl FolderMoves {
    pub fn new(moves: &[(PathBuf, PathBuf)]) -> Self {
        let mut moves: Vec<(PathBuf, PathBuf)> =
            moves.iter().map(|(from, to)| (path_key(from).into(), to.clone())).collect();
        moves.sort_by_key(|(from, _)| std::cmp::Reverse(from.components().count()));
        Self { moves }
    }

    /// Where a file or folder is now, if it was in one of them.
    pub fn new_place(&self, path: &Path) -> Option<PathBuf> {
        let key = PathBuf::from(path_key(path));
        let (from, to) = self.moves.iter().find(|(from, _)| key.starts_with(from))?;
        let rest = path.components().skip(from.components().count());
        Some(rest.fold(to.clone(), |place, part| place.join(part)))
    }

    /// Changes `path` to its new place. `false` if it stays where it is.
    pub fn follow(&self, path: &mut PathBuf) -> bool {
        match self.new_place(path) {
            Some(place) => {
                *path = place;
                true
            }
            None => false,
        }
    }
}

fn deepest<'a>(folders: &'a [PathBuf], dir: &Path) -> Option<&'a Path> {
    folders
        .iter()
        .filter(|f| dir.starts_with(f))
        .max_by_key(|f| f.components().count())
        .map(PathBuf::as_path)
}

impl LibraryFolders {
    /// Whether the images in `dir` are part of the library. The closest decision counts.
    pub fn contains(&self, dir: &Path) -> bool {
        let Some(shown) = deepest(&self.shown, dir) else { return false };
        let is_skipped = dir
            .strip_prefix(shown)
            .is_ok_and(|rest| rest.iter().any(|name| is_skipped_dir(&name.to_string_lossy())));
        let hidden = deepest(&self.hidden, dir).filter(|h| h.starts_with(shown) && *h != shown);
        !is_skipped && hidden.is_none()
    }

    /// Whether `dir` or something below it may be part of the library.
    pub fn leads_to(&self, dir: &Path) -> bool {
        self.contains(dir) || self.shown.iter().any(|f| f.starts_with(dir))
    }

    /// Folders below `dir` that were taken out.
    pub fn hidden_below(&self, dir: &Path) -> usize {
        self.hidden.iter().filter(|h| h.starts_with(dir) && *h != dir).count()
    }

    /// For comparing with paths from `path_key`.
    pub fn keyed(&self) -> Self {
        let keys = |list: &[PathBuf]| list.iter().map(|f| path_key(f).into()).collect();
        Self { shown: keys(&self.shown), hidden: keys(&self.hidden), videos: self.videos }
    }

    /// `folder` written like the folders that are known: Windows doesn't care about upper and
    /// lower case, and the same photos must not be listed twice.
    pub fn respell(&self, folder: PathBuf) -> PathBuf {
        let key = PathBuf::from(path_key(&folder));
        for known in self.shown.iter().chain(&self.hidden) {
            let known_key = PathBuf::from(path_key(known));
            if let Ok(rest) = key.strip_prefix(&known_key) {
                let own: Vec<_> = folder.components().collect();
                let rest = &own[own.len().saturating_sub(rest.components().count())..];
                return rest.iter().fold(known.clone(), |path, part| path.join(part));
            }
            if let Ok(rest) = known_key.strip_prefix(&key)
                && let Some(same) = known.ancestors().nth(rest.components().count())
            {
                return same.to_path_buf();
            }
        }
        folder
    }

    /// Adds `folder` (see `respell`) and everything below it.
    pub fn add(&mut self, folder: &Path) -> Added {
        let hidden = self.hidden_below(folder);
        if self.contains(folder) {
            if hidden == 0 {
                return Added::Already;
            }
            self.hidden.retain(|h| !h.starts_with(folder));
            self.tidy();
            return Added::Restored(hidden);
        }
        self.hidden.retain(|h| h != folder);
        if !self.contains(folder) {
            self.shown.push(folder.to_path_buf());
        }
        self.tidy();
        Added::New { still_hidden: hidden }
    }

    /// Takes `folder` and everything below it out of the library.
    pub fn remove(&mut self, folder: &Path) {
        self.shown.retain(|f| !f.starts_with(folder));
        self.hidden.retain(|h| !h.starts_with(folder));
        if self.contains(folder) {
            self.hidden.push(folder.to_path_buf());
        }
        self.tidy();
    }

    /// Keeps the folders that have moved. `false` if there are none.
    pub fn follow(&mut self, moves: &FolderMoves) -> bool {
        let mut any = false;
        for folder in self.shown.iter_mut().chain(&mut self.hidden) {
            any |= moves.follow(folder);
        }
        if any {
            self.tidy();
        }
        any
    }

    /// Drops entries that make no difference.
    fn tidy(&mut self) {
        for i in (0..self.shown.len()).rev() {
            let folder = self.shown.remove(i);
            if !self.contains(&folder) {
                self.shown.insert(i, folder);
            }
        }
        for i in (0..self.hidden.len()).rev() {
            let folder = self.hidden.remove(i);
            if self.contains(&folder) {
                self.hidden.insert(i, folder);
            }
        }
    }
}

/// Applies what changed here between `before` and `ours` to `saved`, which another window may have
/// changed as well.
pub fn merge_changes(mut saved: Vec<PathBuf>, ours: &[PathBuf], before: &[PathBuf]) -> Vec<PathBuf> {
    saved.retain(|f| ours.contains(f) || !before.contains(f));
    for folder in ours.iter().filter(|f| !before.contains(f)) {
        if !saved.contains(folder) {
            saved.push(folder.clone());
        }
    }
    saved
}

#[cfg(test)]
mod tests {
    use super::*;

    fn library(shown: &[&str], hidden: &[&str]) -> LibraryFolders {
        let paths = |list: &[&str]| list.iter().map(PathBuf::from).collect();
        LibraryFolders { shown: paths(shown), hidden: paths(hidden), videos: false }
    }

    fn has(folders: &LibraryFolders, dir: &str) -> bool {
        folders.contains(Path::new(dir))
    }

    #[test]
    fn a_subfolder_can_be_taken_out_and_brought_back() {
        let mut f = library(&["/p"], &[]);
        f.remove(Path::new("/p/a"));
        assert_eq!(f, library(&["/p"], &["/p/a"]));
        assert!(has(&f, "/p") && has(&f, "/p/ab") && !has(&f, "/p/a") && !has(&f, "/p/a/x"));
        assert_eq!(f.add(Path::new("/p/a")), Added::New { still_hidden: 0 });
        assert_eq!(f, library(&["/p"], &[]), "no second entry for it");
        assert_eq!(f.add(Path::new("/p/a")), Added::Already);
        // Adding the folder that has it brings it back as well.
        f.remove(Path::new("/p/a"));
        f.remove(Path::new("/p/b/c"));
        assert_eq!(f.add(Path::new("/p")), Added::Restored(2));
        assert_eq!(f, library(&["/p"], &[]));
        // Taking out the whole folder forgets the details.
        f.remove(Path::new("/p/a"));
        f.remove(Path::new("/p"));
        assert_eq!(f, LibraryFolders::default());
    }

    #[test]
    fn a_folder_inside_one_that_was_taken_out_comes_back_alone() {
        let mut f = library(&["/p"], &["/p/a"]);
        assert_eq!(f.add(Path::new("/p/a/b")), Added::New { still_hidden: 0 });
        assert!(has(&f, "/p/a/b/x") && !has(&f, "/p/a") && !has(&f, "/p/a/c"));
        assert!(f.leads_to(Path::new("/p/a")) && !f.leads_to(Path::new("/p/a/c")));
        // A parent of everything neither loses it nor shows what was taken out.
        assert_eq!(f.add(Path::new("/")), Added::New { still_hidden: 1 });
        assert!(has(&f, "/p/a/b") && !has(&f, "/p/a") && has(&f, "/q"));
        let mut again = f.clone();
        again.remove(Path::new("/p/a/b"));
        assert!(!again.leads_to(Path::new("/p/a")));
        assert_eq!(f.add(Path::new("/p/a")), Added::New { still_hidden: 0 });
        assert_eq!(f, library(&["/"], &[]));
    }

    #[test]
    fn skipped_folders_only_belong_to_it_if_added_themselves() {
        let mut f = library(&["/p"], &[]);
        assert!(!has(&f, "/p/.cache/x"));
        assert_eq!(f.add(Path::new("/p/.cache")), Added::New { still_hidden: 0 });
        assert!(has(&f, "/p/.cache/x") && !has(&f, "/p/.other"));
    }

    #[test]
    fn folders_changed_in_another_window_are_kept() {
        let folders = |names: &[&str]| names.iter().map(PathBuf::from).collect::<Vec<_>>();
        let merged = |saved: &[&str], ours: &[&str]| {
            merge_changes(folders(saved), &folders(ours), &folders(&["a", "b"]))
        };
        assert_eq!(merged(&["a", "b", "new"], &["a", "b"]), folders(&["a", "b", "new"]));
        assert_eq!(merged(&["b"], &["a", "b"]), folders(&["b"]));
        assert_eq!(merged(&["a", "b", "new"], &["b", "mine"]), folders(&["b", "new", "mine"]));
        assert_eq!(merged(&["b", "mine"], &["b", "mine"]), folders(&["b", "mine"]));
    }

    #[cfg(windows)]
    #[test]
    fn folders_are_followed_to_their_new_place() {
        let moves = [("/p/2025", "/p/2025 Trips"), ("/p/2025/rome", "/q/rome"), ("/gone", "/p/x")];
        let moves = FolderMoves::new(&moves.map(|(a, b)| (a.into(), b.into())));
        let place = |path: &str| moves.new_place(Path::new(path));
        assert_eq!(place("/p/2025/day/a.jpg"), Some("/p/2025 Trips/day/a.jpg".into()));
        assert_eq!(place("/p/2025"), Some("/p/2025 Trips".into()));
        assert_eq!(place("/p/2025/rome/a.jpg"), Some("/q/rome/a.jpg".into()), "the closest one counts");
        assert_eq!((place("/p/2025b/a.jpg"), place("/p")), (None, None));
        assert_eq!(place("/P/2025").is_some(), cfg!(windows));

        let mut folders = library(&["/p", "/gone"], &["/p/2025/private"]);
        assert!(folders.follow(&moves));
        assert_eq!(folders, library(&["/p"], &["/p/2025 Trips/private"]), "listed only once");
        assert!(!folders.follow(&moves));
    }

    #[test]
    fn upper_and_lower_case_are_the_same_folder() {
        let f = library(&[r"C:\Photos\Alps"], &[]);
        assert_eq!(f.respell(r"c:\photos\ALPS\Day 1".into()), Path::new(r"C:\Photos\Alps\Day 1"));
        assert_eq!(f.respell(r"c:\photos".into()), Path::new(r"C:\Photos"));
        assert_eq!(f.respell(r"D:\x".into()), Path::new(r"D:\x"));
    }
}

//! Albums and saved searches. Unlike the index of the library they can't be rebuilt from the
//! photos, so they are stored with the settings. An album only lists files; nothing here ever
//! touches a photo.

use crate::core::catalog::Excluded;
use crate::core::config::{lock_file, replace_file, AppConfig};
use crate::core::folder::{natural_cmp_fallback, FilterOption};
use crate::core::library_folders::FolderMoves;
use crate::core::shot::ShotRange;
use crate::core::tags::UNTAGGED;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Raise when an older imgview could no longer keep everything in the file.
const VERSION: u32 = 3;
const MAX_NAME: usize = 80;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Album {
    pub name: String,
    pub images: Vec<PathBuf>,
}

/// Everything that decides which images the library shows.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SearchFor {
    pub folder: Option<PathBuf>,
    pub album: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub without: Vec<PathBuf>,
    pub tags: Vec<String>,
    pub dates: Vec<String>,
    pub cameras: Vec<String>,
    pub lenses: Vec<String>,
    pub ranges: Vec<ShotRange>,
    pub options: Vec<FilterOption>,
    pub text: String,
    /// All of the tags have to apply instead of one.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub all_tags: bool,
    #[serde(skip_serializing_if = "Excluded::is_empty")]
    pub not: Excluded,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub not_options: Vec<FilterOption>,
}

impl SearchFor {
    /// Older versions of imgview would show something else, so they must not touch the file.
    fn version(&self) -> u32 {
        let is_untagged = self.tags.iter().any(|t| t == UNTAGGED);
        if self.all_tags || is_untagged || !self.not.is_empty() || !self.not_options.is_empty() {
            VERSION
        } else if !self.without.is_empty() {
            2
        } else {
            1
        }
    }

    /// Included and excluded.
    pub fn tag_lists(&self) -> [&Vec<String>; 2] {
        [&self.tags, &self.not.tags]
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedSearch {
    pub name: String,
    pub what: SearchFor,
}

/// How the tags of a saved search were changed.
#[derive(Debug, Clone)]
pub struct SearchTags {
    pub name: String,
    /// Of `SearchFor::tag_lists`.
    pub list: usize,
    pub before: Vec<String>,
    pub after: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlbumsBackup {
    pub version: u32,
    #[serde(default)]
    pub albums: Vec<Album>,
    #[serde(default)]
    pub searches: Vec<SavedSearch>,
}

/// What `AlbumStore::merge_backup` added to the existing albums and saved searches.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct BackupMerge {
    pub albums_added: usize,
    pub albums_updated: usize,
    pub searches_added: usize,
}

impl BackupMerge {
    pub fn any(self) -> bool {
        self.albums_added > 0 || self.albums_updated > 0 || self.searches_added > 0
    }
}

type Stored = AlbumsBackup;

/// An album or saved search, by name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entry {
    Album(String),
    Search(String),
}

impl Entry {
    pub fn name(&self) -> &str {
        match self {
            Self::Album(name) | Self::Search(name) => name,
        }
    }
}

/// Paths compare like this on the current system.
pub fn path_key(path: &Path) -> String {
    let path = path.to_string_lossy();
    if cfg!(windows) { path.replace('/', "\\").to_lowercase() } else { path.into_owned() }
}

fn same_name(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

/// The images of an album, by folder.
#[derive(Debug, Default)]
pub struct AlbumImages {
    folders: HashMap<String, (PathBuf, HashMap<String, PathBuf>)>,
}

impl AlbumImages {
    pub fn new(images: &[PathBuf]) -> Self {
        let mut folders: HashMap<String, (PathBuf, HashMap<String, PathBuf>)> = HashMap::new();
        for path in images {
            let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else { continue };
            let folder =
                folders.entry(path_key(dir)).or_insert_with(|| (dir.to_path_buf(), HashMap::new()));
            folder.1.insert(path_key(Path::new(name)), path.clone());
        }
        Self { folders }
    }

    /// Those in `dir`, by the `path_key` of their name.
    pub fn in_folder(&self, dir: &Path) -> Option<&HashMap<String, PathBuf>> {
        self.folders.get(&path_key(dir)).map(|(_, images)| images)
    }

    pub fn folders(&self) -> impl Iterator<Item = (&PathBuf, &HashMap<String, PathBuf>)> {
        self.folders.values().map(|(dir, images)| (dir, images))
    }
}

/// What is known of the file. Other windows change it too, so every change starts with reading it.
#[derive(Debug, Default)]
pub struct AlbumStore {
    /// `None` until it is needed, and in tests that don't store anything.
    file: Option<PathBuf>,
    stored: Stored,
    /// The file is there, but can't be read. It is left alone.
    pub unreadable: bool,
}

fn read(file: &Path) -> Result<Stored, String> {
    let mut content = fs::read(file);
    for _ in 0..5 {
        // A backup program may be busy with it for a moment.
        if !content.as_ref().is_err_and(|e| e.kind() != ErrorKind::NotFound) {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
        content = fs::read(file);
    }
    let refused = |why: String| format!("Nothing was changed: {} {why}", file.display());
    let content = match content {
        Ok(content) => content,
        Err(e) if e.kind() == ErrorKind::NotFound => {
            return Ok(Stored { version: VERSION, ..Default::default() });
        }
        Err(e) => return Err(refused(format!("can't be read ({e})"))),
    };
    let stored: Stored = serde_json::from_slice(&content)
        .map_err(|e| refused(format!("is damaged or from a newer imgview ({e})")))?;
    if stored.version > VERSION {
        return Err(refused("was written by a newer imgview".into()));
    }
    Ok(stored)
}

fn lock(file: &Path) -> Result<fs::File, String> {
    lock_file(file).map_err(|e| match e.kind() {
        ErrorKind::WouldBlock => "Another window is changing the albums, try again in a moment".into(),
        _ => format!("The albums can't be saved: {e}"),
    })
}

impl AlbumStore {
    /// Reads what other windows may have changed. `true` if there was anything.
    pub fn reload(&mut self) -> bool {
        // Tests must not touch the albums of the installed app.
        if self.file.is_none() && !cfg!(test) {
            self.file = AppConfig::default_config_path().map(|p| p.with_file_name("albums.json"));
        }
        let Some(file) = &self.file else { return false };
        match read(file) {
            Ok(stored) => {
                self.unreadable = false;
                std::mem::replace(&mut self.stored, stored.clone()) != stored
            }
            Err(_) => {
                self.unreadable = true;
                false
            }
        }
    }

    pub fn albums(&self) -> &[Album] {
        &self.stored.albums
    }

    pub fn searches(&self) -> &[SavedSearch] {
        &self.stored.searches
    }

    pub fn album(&self, name: &str) -> Option<&Album> {
        self.stored.albums.iter().find(|a| same_name(&a.name, name))
    }

    pub fn search(&self, name: &str) -> Option<&SavedSearch> {
        self.stored.searches.iter().find(|s| same_name(&s.name, name))
    }

    fn change<T>(
        &mut self,
        change: impl FnOnce(&mut Stored) -> Result<T, String>,
    ) -> Result<T, String> {
        self.reload();
        let Some(file) = &self.file else { return change(&mut self.stored) };
        let _lock = lock(file)?;
        let before = read(file)?;
        let mut stored = before.clone();
        let result = change(&mut stored)?;
        stored.albums.sort_by(|a, b| natural_cmp_fallback(&a.name, &b.name));
        stored.searches.sort_by(|a, b| natural_cmp_fallback(&a.name, &b.name));
        if stored != before {
            stored.version = stored.searches.iter().map(|s| s.what.version()).max().unwrap_or(1);
            serde_json::to_vec_pretty(&stored)
                .map_err(std::io::Error::from)
                .and_then(|json| replace_file(file, &json))
                .map_err(|e| format!("The albums could not be saved: {e}"))?;
        }
        self.stored = stored;
        Ok(result)
    }

    /// Adds images to an album, which is created if there is none. Returns how many are new in it.
    pub fn add(&mut self, album: &str, images: &[PathBuf]) -> Result<usize, String> {
        let name = checked_name(album)?;
        let images: Vec<PathBuf> =
            images.iter().filter_map(|p| std::path::absolute(p).ok()).collect();
        if images.iter().any(|p| p.to_str().is_none()) {
            return Err("Nothing was added: a file name contains invalid characters".into());
        }
        self.change(|stored| {
            let index = stored.albums.iter().position(|a| same_name(&a.name, &name));
            let index = index.unwrap_or_else(|| {
                stored.albums.push(Album { name, images: Vec::new() });
                stored.albums.len() - 1
            });
            let album = &mut stored.albums[index];
            let mut known: HashSet<String> = album.images.iter().map(|p| path_key(p)).collect();
            let before = album.images.len();
            album.images.extend(images.into_iter().filter(|p| known.insert(path_key(p))));
            Ok(album.images.len() - before)
        })
    }

    /// An empty album. Fails if the name is taken.
    pub fn create(&mut self, name: &str) -> Result<String, String> {
        let name = checked_name(name)?;
        self.change(|stored| {
            if stored.albums.iter().any(|a| same_name(&a.name, &name)) {
                return Err(taken(&name));
            }
            stored.albums.push(Album { name: name.clone(), images: Vec::new() });
            Ok(name)
        })
    }

    /// Returns how many images were taken out. The files stay where they are.
    pub fn remove(&mut self, album: &str, images: &[PathBuf]) -> Result<usize, String> {
        let gone: HashSet<String> = images.iter().map(|p| path_key(p)).collect();
        self.change(|stored| {
            let Some(album) = stored.albums.iter_mut().find(|a| same_name(&a.name, album)) else {
                return Ok(0);
            };
            let before = album.images.len();
            album.images.retain(|p| !gone.contains(&path_key(p)));
            Ok(before - album.images.len())
        })
    }

    pub fn save_search(&mut self, name: &str, what: SearchFor) -> Result<String, String> {
        let name = checked_name(name)?;
        self.change(|stored| {
            if stored.searches.iter().any(|s| same_name(&s.name, &name)) {
                return Err(taken(&name));
            }
            stored.searches.push(SavedSearch { name: name.clone(), what });
            Ok(name)
        })
    }

    pub fn rename(&mut self, entry: &Entry, name: &str) -> Result<String, String> {
        let name = checked_name(name)?;
        self.change(|stored| {
            let old = entry.name();
            let mut names: Vec<&mut String> = match entry {
                Entry::Album(_) => stored.albums.iter_mut().map(|a| &mut a.name).collect(),
                Entry::Search(_) => stored.searches.iter_mut().map(|s| &mut s.name).collect(),
            };
            if !same_name(old, &name) && names.iter().any(|n| same_name(n, &name)) {
                return Err(taken(&name));
            }
            let Some(slot) = names.iter_mut().find(|n| same_name(n, old)) else {
                return Err(format!("\u{201c}{old}\u{201d} no longer exists"));
            };
            slot.clone_from(&name);
            if let Entry::Album(_) = entry {
                for search in &mut stored.searches {
                    if let Some(album) = search.what.album.as_mut().filter(|a| same_name(a, old)) {
                        album.clone_from(&name);
                    }
                }
            }
            Ok(name)
        })
    }

    pub fn delete(&mut self, entry: &Entry) -> Result<(), String> {
        self.change(|stored| {
            match entry {
                Entry::Album(name) => stored.albums.retain(|a| !same_name(&a.name, name)),
                Entry::Search(name) => stored.searches.retain(|s| !same_name(&s.name, name)),
            }
            Ok(())
        })
    }

    /// Files have been moved or renamed: `(from, to)`. They may have swapped names.
    pub fn follow(&mut self, moved: &[(PathBuf, PathBuf)]) -> Result<(), String> {
        let to: HashMap<String, &PathBuf> = moved
            .iter()
            .filter(|(from, to)| from != to && to.to_str().is_some())
            .map(|(from, to)| (path_key(from), to))
            .collect();
        self.reload();
        let concerned = |p: &PathBuf| to.contains_key(&path_key(p));
        if !self.unreadable && !self.stored.albums.iter().flat_map(|a| &a.images).any(concerned) {
            return Ok(());
        }
        self.change(|stored| {
            for album in &mut stored.albums {
                for image in &mut album.images {
                    if let Some(to) = to.get(&path_key(image)) {
                        *image = (*to).clone();
                    }
                }
                let mut seen = HashSet::new();
                album.images.retain(|p| seen.insert(path_key(p)));
            }
            Ok(())
        })
    }

    /// Whole folders have been moved or renamed by another program. `false` if that concerns no
    /// album and no search.
    pub fn follow_folders(&mut self, moves: &FolderMoves) -> Result<bool, String> {
        let follow = |stored: &mut Stored| {
            let mut any = false;
            for album in &mut stored.albums {
                let before = album.images.clone();
                album.images.iter_mut().for_each(|image| {
                    moves.follow(image);
                });
                if album.images != before {
                    any = true;
                    let mut seen = HashSet::new();
                    album.images.retain(|p| seen.insert(path_key(p)));
                }
            }
            let searches = stored.searches.iter_mut().map(|s| &mut s.what);
            for folder in searches.flat_map(|what| what.folder.iter_mut().chain(&mut what.without)) {
                any |= moves.follow(folder);
            }
            any
        };
        self.reload();
        if !self.unreadable && !follow(&mut self.stored.clone()) {
            return Ok(false);
        }
        self.change(|stored| Ok(follow(stored)))
    }

    /// Gives saved searches the tags that `new_tags` returns for a search and one of its
    /// `tag_lists`. Returns what has changed.
    pub fn change_search_tags(
        &mut self,
        new_tags: impl Fn(&SavedSearch, usize) -> Option<Vec<String>>,
    ) -> Result<Vec<SearchTags>, String> {
        let change = |stored: &mut Stored| {
            let mut changed = Vec::new();
            for search in &mut stored.searches {
                let new = [new_tags(search, 0), new_tags(search, 1)];
                let lists = [&mut search.what.tags, &mut search.what.not.tags];
                for (list, (tags, new)) in lists.into_iter().zip(new).enumerate() {
                    if let Some(after) = new.filter(|new| new != tags) {
                        let before = std::mem::replace(tags, after.clone());
                        changed.push(SearchTags { name: search.name.clone(), list, before, after });
                    }
                }
            }
            changed
        };
        self.reload();
        if !self.unreadable && change(&mut self.stored.clone()).is_empty() {
            return Ok(Vec::new());
        }
        self.change(|stored| Ok(change(stored)))
    }

    /// Snapshot of all albums and saved searches for a settings backup.
    pub fn export_backup(&mut self) -> Result<AlbumsBackup, String> {
        self.reload();
        if self.unreadable {
            return Err("albums.json can't be read".into());
        }
        let version = self
            .stored
            .searches
            .iter()
            .map(|s| s.what.version())
            .max()
            .unwrap_or(1);
        Ok(AlbumsBackup {
            version,
            albums: self.stored.albums.clone(),
            searches: self.stored.searches.clone(),
        })
    }

    /// Adds albums and saved searches from a settings backup without replacing existing ones.
    /// Existing albums with the same name receive any missing photos; saved searches with the
    /// same name and different criteria are added under a numbered name.
    pub fn merge_backup(&mut self, backup: AlbumsBackup) -> Result<BackupMerge, String> {
        if backup.version > VERSION {
            return Err("the albums in this backup were written by a newer imgview".into());
        }
        if backup.albums.is_empty() && backup.searches.is_empty() {
            return Ok(BackupMerge::default());
        }
        self.change(|stored| {
            let mut summary = BackupMerge::default();
            for album in backup.albums {
                let Ok(name) = checked_name(&album.name) else { continue };
                let valid_images: Vec<PathBuf> = album
                    .images
                    .into_iter()
                    .filter(|p| p.to_str().is_some())
                    .collect();
                if let Some(existing) = stored.albums.iter_mut().find(|a| same_name(&a.name, &name)) {
                    let mut known: HashSet<String> =
                        existing.images.iter().map(|p| path_key(p)).collect();
                    let before = existing.images.len();
                    existing
                        .images
                        .extend(valid_images.into_iter().filter(|p| known.insert(path_key(p))));
                    if existing.images.len() > before {
                        summary.albums_updated += 1;
                    }
                } else {
                    let mut known = HashSet::new();
                    let images: Vec<PathBuf> =
                        valid_images.into_iter().filter(|p| known.insert(path_key(p))).collect();
                    stored.albums.push(Album { name, images });
                    summary.albums_added += 1;
                }
            }
            for search in backup.searches {
                let Ok(name) = checked_name(&search.name) else { continue };
                if let Some(existing) = stored.searches.iter().find(|s| same_name(&s.name, &name)) {
                    if existing.what == search.what {
                        continue;
                    }
                    let unique = (2..10_000)
                        .map(|n| {
                            let suffix = format!(" ({n})");
                            let max_base = MAX_NAME.saturating_sub(suffix.chars().count());
                            let base: String = name.chars().take(max_base).collect();
                            format!("{}{suffix}", base.trim_end())
                        })
                        .find(|cand| !stored.searches.iter().any(|s| same_name(&s.name, cand)));
                    if let Some(unique) = unique {
                        stored.searches.push(SavedSearch { name: unique, what: search.what });
                        summary.searches_added += 1;
                    }
                } else {
                    stored.searches.push(SavedSearch { name, what: search.what });
                    summary.searches_added += 1;
                }
            }
            Ok(summary)
        })
    }

    /// The user has deleted these files.
    pub fn forget(&mut self, deleted: &HashSet<PathBuf>) -> Result<(), String> {
        let gone: HashSet<String> = deleted.iter().map(|p| path_key(p)).collect();
        self.reload();
        let concerned = |p: &PathBuf| gone.contains(&path_key(p));
        if !self.unreadable && !self.stored.albums.iter().flat_map(|a| &a.images).any(concerned) {
            return Ok(());
        }
        self.change(|stored| {
            for album in &mut stored.albums {
                album.images.retain(|p| !gone.contains(&path_key(p)));
            }
            Ok(())
        })
    }
}

fn taken(name: &str) -> String {
    format!("\u{201c}{name}\u{201d} already exists")
}

fn checked_name(name: &str) -> Result<String, String> {
    let name = name.trim();
    match name.chars().count() {
        0 => Err("Type a name first".into()),
        n if n > MAX_NAME => Err("That name is too long".into()),
        _ => Ok(name.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("imgview_albums_{name}_{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            Self(dir)
        }

        /// A window with its own copy of the albums.
        fn window(&self) -> AlbumStore {
            let mut store = AlbumStore { file: Some(self.0.join("albums.json")), ..Default::default() };
            store.reload();
            store
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn photos(names: &[&str]) -> Vec<PathBuf> {
        let dir = std::env::temp_dir().join("photos");
        names.iter().map(|n| dir.join(n)).collect()
    }

    fn names(store: &AlbumStore, album: &str) -> Vec<String> {
        let images = &store.album(album).unwrap().images;
        images.iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect()
    }

    #[test]
    fn windows_do_not_undo_each_others_changes() {
        let dir = Folder::new("windows");
        let (mut one, mut two) = (dir.window(), dir.window());
        assert_eq!(one.add("Best", &photos(&["a.jpg", "b.jpg"])), Ok(2));
        assert_eq!(two.add("best", &photos(&["b.jpg", "c.jpg"])), Ok(1), "same album");
        assert_eq!(names(&two, "Best"), ["a.jpg", "b.jpg", "c.jpg"]);
        assert_eq!(one.create("Best"), Err(taken("Best")));
        assert_eq!(one.remove("Best", &photos(&["a.jpg"])), Ok(1));
        two.save_search("Album", SearchFor { album: Some("Best".into()), ..Default::default() }).unwrap();
        assert_eq!(one.rename(&Entry::Album("Best".into()), " Top "), Ok("Top".into()));
        assert!(two.reload());
        assert_eq!(names(&two, "Top"), ["b.jpg", "c.jpg"]);
        assert_eq!(two.search("Album").unwrap().what.album.as_deref(), Some("Top"));

        // Many at once.
        std::thread::scope(|scope| {
            for i in 0..8 {
                let mut window = dir.window();
                scope.spawn(move || window.add("Top", &photos(&[&format!("{i}.jpg")])).unwrap());
            }
        });
        assert_eq!(dir.window().album("Top").unwrap().images.len(), 10);
        assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 2, "no temporary files are left");
    }

    #[test]
    fn a_file_that_is_not_understood_is_left_alone() {
        let dir = Folder::new("damaged");
        dir.window().add("Best", &photos(&["a.jpg"])).unwrap();
        let file = dir.0.join("albums.json");
        for content in ["{ \"version\": 1, \"albums\": [", "{ \"version\": 99 }", ""] {
            fs::write(&file, content).unwrap();
            let mut window = dir.window();
            assert!(window.unreadable);
            assert!(window.add("New", &photos(&["b.jpg"])).is_err());
            assert!(window.delete(&Entry::Album("Best".into())).is_err());
            assert!(window.follow(&[(photos(&["a.jpg"]).remove(0), "b".into())]).is_err());
            assert_eq!(fs::read_to_string(&file).unwrap(), content);
        }
    }

    #[test]
    fn albums_and_searches_follow_folders() {
        let folder = Folder::new("folders");
        let mut store = folder.window();
        let old = [PathBuf::from("/p/old/a.jpg"), "/p/old/sub/b.jpg".into(), "/p/other/a.jpg".into()];
        store.add("Best", &old).unwrap();
        let at = |place: &str| std::path::absolute(place).unwrap();
        let what = SearchFor { folder: Some(at("/p/old/sub")), ..Default::default() };
        store.save_search("Sub", what).unwrap();
        let version = || read(&folder.0.join("albums.json")).unwrap().version;
        assert_eq!(version(), 1, "older versions can still use it");
        let what = SearchFor { without: vec![at("/p/old")], ..Default::default() };
        store.save_search("Rest", what).unwrap();
        assert_eq!(version(), 2);
        let not = Excluded { tags: vec!["Family".into()], ..Default::default() };
        let what = SearchFor { not, not_options: vec![FilterOption::Rejected], ..Default::default() };
        store.save_search("Not family", what.clone()).unwrap();
        assert_eq!((version(), &folder.window().search("Not family").unwrap().what), (3, &what));
        store.delete(&Entry::Search("Not family".into())).unwrap();
        assert_eq!(version(), 2);
        let moves = |from, to| FolderMoves::new(&[(at(from), at(to))]);
        assert_eq!(store.follow_folders(&moves("/p/elsewhere", "/p/new")), Ok(false));
        assert_eq!(store.follow_folders(&moves("/p/old", "/p/new")), Ok(true));
        let stored = folder.window();
        let images = &stored.album("Best").unwrap().images;
        assert_eq!(*images, ["/p/new/a.jpg", "/p/new/sub/b.jpg", "/p/other/a.jpg"].map(at));
        assert_eq!(stored.search("Sub").unwrap().what.folder, Some(at("/p/new/sub")));
        assert_eq!(stored.search("Rest").unwrap().what.without, [at("/p/new")]);
        // Another window may have noticed as well.
        assert_eq!(store.follow_folders(&moves("/p/old", "/p/new")), Ok(false));
    }

    #[test]
    fn albums_follow_renamed_and_moved_files() {
        let mut store = AlbumStore::default();
        store.add("Best", &photos(&["a.jpg", "b.jpg", "c.jpg", "d.jpg"])).unwrap();
        let p = photos(&["a.jpg", "b.jpg", "c.jpg", "new.jpg"]);
        let moved = [(&p[0], &p[1]), (&p[1], &p[0]), (&p[2], &p[3])];
        store.follow(&moved.map(|(a, b)| (a.clone(), b.clone()))).unwrap();
        assert_eq!(names(&store, "Best"), ["b.jpg", "a.jpg", "new.jpg", "d.jpg"]);
        store.forget(&photos(&["d.jpg", "other.jpg"]).into_iter().collect()).unwrap();
        assert_eq!(names(&store, "Best"), ["b.jpg", "a.jpg", "new.jpg"]);
    }

    #[test]
    fn settings_backup_includes_albums_and_import_merges_without_replacing() {
        use crate::core::app::AppCore;
        use crate::core::metadata::RecentSelfWrite;

        let dir = Folder::new("backup");
        let backup_path = dir.0.join("settings-backup.json");

        // Source window has custom settings, two albums, and two saved searches.
        let mut src_cfg = AppConfig::default();
        src_cfg.slideshow_interval_ms = 5000;
        let mut src = AppCore::new(src_cfg, RecentSelfWrite::default(), None, false);
        src.albums.add("Best", &photos(&["a.jpg", "b.jpg"])).unwrap();
        src.albums.add("FromBackup", &photos(&["c.jpg"])).unwrap();
        let search_same = SearchFor { tags: vec!["Owl".into()], ..Default::default() };
        let search_conflict = SearchFor { tags: vec!["Italy".into()], ..Default::default() };
        src.albums.save_search("Birds", search_same.clone()).unwrap();
        src.albums.save_search("Trip", search_conflict.clone()).unwrap();

        let msg = src.export_backup_to_path(&backup_path).unwrap();
        assert!(msg.contains("albums"), "{msg}");

        // Destination window already has its own albums.json on disk with existing entries.
        let mut dst = AppCore::new(AppConfig::default(), RecentSelfWrite::default(), None, false);
        dst.albums = dir.window();
        dst.albums.add("Best", &photos(&["b.jpg", "local.jpg"])).unwrap();
        dst.albums.add("LocalOnly", &photos(&["only.jpg"])).unwrap();
        dst.albums.save_search("Birds", search_same.clone()).unwrap();
        let local_trip = SearchFor { tags: vec!["Austria".into()], ..Default::default() };
        dst.albums.save_search("Trip", local_trip.clone()).unwrap();

        let (_, toast) = dst.import_backup_from_path(&backup_path).unwrap();
        assert_eq!(dst.config.slideshow_interval_ms, 5000);
        assert!(toast.contains("album") && toast.contains("saved search"), "{toast}");

        // Reload from disk to confirm atomic persistence.
        let disk = dir.window();
        assert_eq!(names(&disk, "Best"), ["b.jpg", "local.jpg", "a.jpg"]);
        assert_eq!(names(&disk, "LocalOnly"), ["only.jpg"]);
        assert_eq!(names(&disk, "FromBackup"), ["c.jpg"]);
        assert_eq!(disk.searches().len(), 3, "Birds deduped, Trip kept + Trip (2) added");
        assert_eq!(disk.search("Birds").unwrap().what, search_same);
        assert_eq!(disk.search("Trip").unwrap().what, local_trip);
        assert_eq!(disk.search("Trip (2)").unwrap().what, search_conflict);

        // Importing a legacy backup (settings only, no albums_backup) leaves existing albums alone.
        let legacy_path = dir.0.join("legacy-settings.json");
        AppConfig { show_toasts: false, ..AppConfig::default() }.save_to_path(&legacy_path).unwrap();
        let (_, toast) = dst.import_backup_from_path(&legacy_path).unwrap();
        assert_eq!(toast, "Imported settings");
        assert!(!dst.config.show_toasts);
        assert_eq!(dir.window().albums().len(), 3);
        assert_eq!(dir.window().searches().len(), 3);
    }
}

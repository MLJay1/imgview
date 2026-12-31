//! The index behind the library: what the photo folders added by the user contain. It is a cache;
//! ratings, labels and tags live in the images and their sidecars, and the index can be deleted at
//! any time. Everything here runs on one background thread that exists while the library is open.

use crate::core::albums::{path_key, AlbumImages};
use crate::core::bursts::{find_bursts, read_look, to_look_at, Frame, Look};
use crate::core::config::{replace_file_with, SortKey, SortOrder};
use crate::core::dates::{date_label, day_number, file_date, is_date, Days};
use crate::core::decode::{contain_decoder_panic, read_capture_info, read_image_dimensions};
use crate::core::folder::natural_cmp_fallback;
use crate::core::library_folders::LibraryFolders;
use crate::core::metadata::{read_metadata_and_exif, ImageRatingMeta};
use crate::core::properties::{DetailsAccumulator, DetailsReply};
use crate::core::shot::{Setting, Shot, ShotRange};
use crate::core::tags::{tag_leaf, ColorLabel, TagSet, UNTAGGED};
use crate::core::video::is_listed;
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::ffi::OsStr;
use std::fs;
use std::hash::{Hash, Hasher};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering as Atomic};
use std::sync::mpsc::{channel, Receiver, Sender, TryRecvError};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

/// Raise when the stored form or the meaning of a field changes; older files are then rebuilt.
const INDEX_VERSION: u32 = 4;
const READ_THREADS: usize = 4;
const READ_CHUNK: usize = 32;
/// The list on screen is refreshed this often while new files are being read.
const VIEW_INTERVAL: Duration = Duration::from_millis(1000);
const SAVE_INTERVAL: Duration = Duration::from_secs(30);

// ============================================================================
// Stored index
// ============================================================================

/// What a file system says about a file without opening it. The change time is updated by every
/// write, even if the program restores the modification time afterwards, as we do.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
struct Stamp(u64, i64, i64);

/// Short enough to keep one for every image shown.
pub fn short_hash(value: impl Hash) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

/// Whether none of `paths` was replaced by another file since the library read it, for example by
/// a program that renames photos. `stamps` is that of the view. Files that are unknown or gone
/// don't count. Reads each folder once.
pub fn is_as_shown<'a>(paths: impl Iterator<Item = &'a PathBuf>, stamps: &HashMap<u64, u64>) -> bool {
    let mut expected: HashMap<&Path, HashMap<&OsStr, u64>> = HashMap::new();
    for path in paths {
        if let (Some(dir), Some(name), Some(stamp)) =
            (path.parent(), path.file_name(), stamps.get(&short_hash(path)))
        {
            expected.entry(dir).or_default().insert(name, *stamp);
        }
    }
    expected.into_iter().all(|(dir, files)| {
        // If the folder can't be read, nothing can be moved or deleted there either.
        list_dir(dir).unwrap_or_default().iter().all(|item| {
            files.get(OsStr::new(&item.name)).is_none_or(|stamp| *stamp == short_hash(item.stamp))
        })
    })
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Photo {
    #[serde(rename = "n")]
    name: String,
    /// Of the image and both possible sidecars (`IMG.xmp`, `IMG.CR3.xmp`).
    #[serde(rename = "s")]
    stamps: [Stamp; 3],
    /// `2026/05/01 12:30:00`; file date if the image has none.
    #[serde(rename = "d")]
    taken: String,
    #[serde(rename = "c", default)]
    shot: Shot,
    #[serde(rename = "m", with = "stored_meta", default)]
    /// `None`: the file could not be read, or is stored online only.
    meta: Option<ImageRatingMeta>,
    /// Only read for photos that may be part of a burst, and only if those are shown as one.
    #[serde(rename = "l", default, skip_serializing_if = "Option::is_none")]
    look: Option<Look>,
    /// Pixel dimensions `(width, height)` after EXIF orientation. `None` in old indexes until
    /// backfilled in the background; `Some((0, 0))` when unknown (e.g. videos).
    #[serde(rename = "w", default, skip_serializing_if = "Option::is_none")]
    dims: Option<(u32, u32)>,
}

fn frames(photos: &[Photo]) -> Vec<Frame<'_>> {
    photos
        .iter()
        .map(|p| Frame { name: &p.name, camera: &p.shot.camera, taken: &p.taken, look: p.look.as_ref() })
        .collect()
}

mod stored_meta {
    use super::*;
    use serde::{Deserializer, Serializer};

    #[derive(Serialize, Deserialize)]
    struct Stored(u8, u8, String, Vec<String>);

    pub fn serialize<S: Serializer>(meta: &Option<ImageRatingMeta>, s: S) -> Result<S::Ok, S::Error> {
        meta.as_ref()
            .map(|m| {
                let label = if m.color.is_none() { "" } else { m.color.name() };
                Stored(m.rating, m.pick_label, label.to_string(), m.tags.as_slice().to_vec())
            })
            .serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<ImageRatingMeta>, D::Error> {
        let stored = Option::<Stored>::deserialize(d)?;
        Ok(stored.map(|Stored(rating, pick_label, label, tags)| ImageRatingMeta {
            rating,
            pick_label,
            color: ColorLabel::from_text(&label),
            tags: TagSet::new(tags),
        }))
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Index {
    version: u32,
    /// Photos by folder, in natural name order.
    folders: BTreeMap<PathBuf, Vec<Photo>>,
    /// Folders of the library without photos of their own.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    empty: BTreeSet<PathBuf>,
    /// Folders that have disappeared lately, and new ones; see `take_moved_folders`. Stored too, or
    /// folders that moved would not be recognised if the library is closed in between.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    gone: BTreeMap<PathBuf, Gone>,
    /// `true`: since before the last pass.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    fresh: BTreeMap<PathBuf, bool>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Gone {
    photos: Vec<Photo>,
    /// Since before the last pass.
    waited: bool,
}

/// Where the index is stored: with the caches, not with the settings.
pub fn cache_dir() -> Option<PathBuf> {
    let from_env = |name| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    let base = if cfg!(windows) {
        from_env("LOCALAPPDATA")
    } else {
        from_env("XDG_CACHE_HOME").or_else(|| Some(from_env("HOME")?.join(".cache")))
    };
    base.map(|dir| dir.join("imgview"))
}

impl Index {
    fn load(path: &Path) -> Self {
        fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Self>(&bytes).ok())
            .filter(|index| index.version == INDEX_VERSION)
            .unwrap_or_else(|| Self { version: INDEX_VERSION, ..Default::default() })
    }

    /// Never leaves a half-written file, even if two windows save at the same time.
    fn save(&self, path: &Path) -> io::Result<()> {
        let dir = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
        fs::create_dir_all(dir)?;
        replace_file_with(path, &serde_json::to_vec(self)?, false)
    }

    /// Call when all folders have been looked at. Returns those that were moved or renamed:
    /// `(from, to)`. The others wait for one more pass: if a folder is moved during a pass, that one
    /// may only see that it is gone, or only that there is a new one.
    fn take_moved_folders(&mut self, library: &LibraryFolders) -> Vec<(PathBuf, PathBuf)> {
        let leaves = self.moved_leaves();
        let moved = self.moved_tops(library, &leaves);
        for (from, to) in &leaves {
            self.gone.remove(from);
            self.fresh.remove(to);
        }
        let folders = &self.folders;
        self.gone.retain(|dir, gone| !std::mem::replace(&mut gone.waited, true) && !folders.contains_key(dir));
        self.fresh.retain(|_, waited| !std::mem::replace(waited, true));
        moved
    }

    /// Folders with photos of which most are in a new folder now. In doubt, a folder is left out.
    fn moved_leaves(&self) -> Vec<(PathBuf, PathBuf)> {
        // The change time is left out: copying to another drive sets it.
        fn mark(photo: &Photo) -> (&str, u64, i64) {
            (&photo.name, photo.stamps[0].0, photo.stamps[0].1)
        }
        let gone = self.gone.iter().filter(|(dir, _)| !self.folders.contains_key(*dir));
        let gone: Vec<(&PathBuf, &Vec<Photo>)> = gone.map(|(dir, gone)| (dir, &gone.photos)).collect();
        if gone.is_empty() {
            return Vec::new();
        }
        let mut places: HashMap<(&str, u64, i64), Vec<&PathBuf>> = HashMap::new();
        for dir in self.fresh.keys() {
            for photo in self.folders.get(dir).into_iter().flatten() {
                places.entry(mark(photo)).or_default().push(dir);
            }
        }
        let same_end = |a: &Path, b: &Path| {
            a.components().rev().zip(b.components().rev()).take_while(|(a, b)| a == b).count()
        };
        let mut moved: Vec<(&Path, &Path)> = Vec::new();
        for (from, photos) in gone {
            let mut shared: HashMap<&PathBuf, usize> = HashMap::new();
            for dir in photos.iter().filter_map(|p| places.get(&mark(p))).flatten() {
                *shared.entry(dir).or_default() += 1;
            }
            // Most photos of both folders have to be the same: a few copies are no sign of a move.
            shared.retain(|dir, n| *n * 2 > photos.len().max(self.folders[*dir].len()));
            let closest = shared.keys().map(|dir| same_end(from, dir)).max();
            let mut fitting = shared.keys().filter(|dir| Some(same_end(from, dir)) == closest);
            if let (Some(to), None) = (fitting.next(), fitting.next()) {
                moved.push((from, to));
            }
        }
        let claims = |to: &Path| moved.iter().filter(|(_, t)| *t == to).count();
        let clear = moved.iter().filter(|(_, to)| claims(to) == 1);
        clear.map(|(from, to)| (from.to_path_buf(), to.to_path_buf())).collect()
    }

    /// If a folder above `leaves` was moved, it is that one: it may have no photos of its own.
    fn moved_tops(&self, library: &LibraryFolders, leaves: &[(PathBuf, PathBuf)]) -> Vec<(PathBuf, PathBuf)> {
        let is_root_above = |dir: &Path| library.shown.iter().any(|root| root.starts_with(dir));
        let was_there = |dir: &Path| {
            let known = self.folders.keys().filter(|d| !self.fresh.contains_key(*d)).chain(self.gone.keys());
            known.into_iter().any(|d| d.starts_with(dir))
        };
        let top = |(from, to): &(PathBuf, PathBuf)| {
            let (mut from, mut to) = (from.as_path(), to.as_path());
            while from.file_name() == to.file_name()
                && let (Some(above), Some(new)) = (from.parent(), to.parent())
                && !is_root_above(above)
                && !is_root_above(new)
                && (path_key(above) == path_key(new)
                    || matches!(above.try_exists(), Ok(false)) && !was_there(new))
            {
                (from, to) = (above, new);
            }
            (from.to_path_buf(), to.to_path_buf())
        };
        let tops: Vec<(PathBuf, PathBuf)> = leaves.iter().map(top).collect();
        let mut out: Vec<(PathBuf, PathBuf)> = Vec::new();
        for (leaf, (from, to)) in leaves.iter().zip(&tops) {
            // Its folders may also have been spread, or put together in one.
            let is_clear = tops.iter().all(|(f, t)| (f == from) == (t == to));
            let found = if is_clear { (from.clone(), to.clone()) } else { leaf.clone() };
            if !out.contains(&found) {
                out.push(found);
            }
        }
        out
    }
}

// ============================================================================
// Reading folders
// ============================================================================

struct DirItem {
    name: String,
    is_dir: bool,
    /// The content is not on this computer; reading it would download it.
    online_only: bool,
    stamp: Stamp,
}

/// Names that can't be represented as text are left out, and so are links to other folders,
/// which could form a circle.
#[cfg(not(windows))]
fn list_dir(dir: &Path) -> io::Result<Vec<DirItem>> {
    use std::os::unix::fs::MetadataExt;
    let mut out = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let Ok(name) = entry.file_name().into_string() else { continue };
        let Ok(kind) = entry.file_type() else { continue };
        // Links to files are followed.
        let Ok(m) = fs::metadata(entry.path()) else { continue };
        if kind.is_symlink() && m.is_dir() {
            continue;
        }
        let nanos = |s: i64, ns: i64| s.wrapping_mul(1_000_000_000).wrapping_add(ns);
        out.push(DirItem {
            name,
            is_dir: m.is_dir(),
            online_only: false,
            stamp: Stamp(m.len(), nanos(m.mtime(), m.mtime_nsec()), nanos(m.ctime(), m.ctime_nsec())),
        });
    }
    Ok(out)
}

/// `std::fs::read_dir` doesn't report the change time, and asking for it file by file is slow.
#[cfg(windows)]
fn list_dir(dir: &Path) -> io::Result<Vec<DirItem>> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{CloseHandle, ERROR_NO_MORE_FILES};
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FileIdBothDirectoryInfo, GetFileInformationByHandleEx,
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_ID_BOTH_DIR_INFO,
        FILE_LIST_DIRECTORY, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    /// Set in the tags of links; cloud folders have tags without it.
    const NAME_SURROGATE: u32 = 0x2000_0000;
    /// 100 ns steps from 1601 to 1970.
    const UNIX_EPOCH_TICKS: i64 = 116_444_736_000_000_000;

    let absolute = std::path::absolute(dir)?;
    let mut wide: Vec<u16> = absolute.as_os_str().encode_wide().collect();
    // Allows paths longer than 260 characters.
    if wide.starts_with(&[92, 92]) {
        if wide.get(2) != Some(&63) {
            wide.splice(..2, r"\\?\UNC\".encode_utf16());
        }
    } else {
        wide.splice(..0, r"\\?\".encode_utf16());
    }
    wide.push(0);
    // SAFETY: `wide` is NUL-terminated and outlives the call.
    let handle = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            FILE_LIST_DIRECTORY.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )
    }?;
    let mut out = Vec::new();
    // `u64` for the alignment that the entries need.
    let mut buf = vec![0u64; 8 * 1024];
    let size = buf.len() * 8;
    let result = loop {
        // SAFETY: the buffer is writable and `size` bytes long.
        let read = unsafe {
            GetFileInformationByHandleEx(
                handle,
                FileIdBothDirectoryInfo,
                buf.as_mut_ptr().cast(),
                size as u32,
            )
        };
        if let Err(e) = read {
            break if e.code() == ERROR_NO_MORE_FILES.to_hresult() { Ok(()) } else { Err(e) };
        }
        let mut offset = 0;
        loop {
            // SAFETY: the system fills the buffer with a chain of entries that lie within it, each
            // followed by its name.
            let (next, name, info) = unsafe {
                let info = buf.as_ptr().cast::<u8>().add(offset).cast::<FILE_ID_BOTH_DIR_INFO>();
                let len = (*info).FileNameLength as usize / 2;
                let name = std::slice::from_raw_parts((&raw const (*info).FileName).cast::<u16>(), len);
                ((*info).NextEntryOffset as usize, String::from_utf16(name), &*info)
            };
            let has = |flag: u32| info.FileAttributes & flag != 0;
            let is_link =
                has(FILE_ATTRIBUTE_REPARSE_POINT.0) && info.EaSize & NAME_SURROGATE != 0;
            let is_dir = has(FILE_ATTRIBUTE_DIRECTORY.0);
            if let Ok(name) = name
                && name != "."
                && name != ".."
                && !(is_dir && is_link)
            {
                let nanos = |ticks: i64| (ticks - UNIX_EPOCH_TICKS).saturating_mul(100);
                out.push(DirItem {
                    name,
                    is_dir,
                    online_only: has(
                        FILE_ATTRIBUTE_OFFLINE.0 | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS.0,
                    ),
                    stamp: Stamp(
                        info.EndOfFile as u64,
                        nanos(info.LastWriteTime),
                        nanos(info.ChangeTime),
                    ),
                });
            }
            if next == 0 {
                break;
            }
            offset += next;
        }
    };
    // SAFETY: the handle is ours and not used afterwards.
    unsafe {
        let _ = CloseHandle(handle);
    }
    result?;
    Ok(out)
}

pub(crate) fn is_skipped_dir(name: &str) -> bool {
    name.starts_with(['.', '$']) || name.eq_ignore_ascii_case("System Volume Information")
}

/// Reads what the index keeps of one image. Blocking.
fn read_photo(dir: &Path, item: &DirItem, stamps: [Stamp; 3]) -> Photo {
    let path = dir.join(&item.name);
    let (meta, taken, shot, dims) = if item.online_only {
        (None, None, Shot::default(), None)
    } else {
        contain_decoder_panic((None, None, Shot::default(), None), || match read_metadata_and_exif(&path) {
            Ok((meta, exif)) => {
                let (taken, shot) = read_capture_info(&path, exif.as_deref());
                let dims = Some(read_image_dimensions(&path, exif.as_deref()).unwrap_or((0, 0)));
                (Some(meta), taken, shot, dims)
            }
            Err(_) => (None, None, Shot::default(), None),
        })
    };
    let modified = || file_date(u128::try_from(item.stamp.1).unwrap_or(0));
    Photo {
        name: item.name.clone(),
        stamps,
        taken: taken.filter(|d| is_date(d)).unwrap_or_else(modified),
        shot,
        meta,
        look: None,
        dims,
    }
}

// ============================================================================
// Views
// ============================================================================

/// One entry of the sidebar or of the Browse panel.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Facet {
    Folder(PathBuf),
    /// Everything but the photos in this folder and below it.
    Without(PathBuf),
    Tag(String),
    /// `2026`, `2026/05` or `2026/05/01`.
    Date(String),
    Camera(String),
    Lens(String),
    Range(ShotRange),
    /// Colour label, see `FilterOption::Label`. The library leaves these to the filter.
    Label(u8),
    Album(String),
}

/// Whether `name` is `above` or below it, such as `Places/Europe` and `places`.
fn is_same_or_below(name: &str, above: &str) -> bool {
    let (name, above) = (name.to_lowercase(), above.to_lowercase());
    name.strip_prefix(&above).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// Includes or excludes an entry, or takes that back. An exclusion always wins, so one that would
/// hide all of what is being included ends, and so does an inclusion that would show nothing.
fn choose<T: Clone>(
    chosen: &mut Vec<T>,
    not: &mut Vec<T>,
    value: &T,
    exclude: bool,
    is_below: impl Fn(&T, &T) -> bool,
) {
    let is_same = |other: &T| is_below(other, value) && is_below(value, other);
    if not.iter().any(is_same) {
        not.retain(|n| !is_same(n));
        return;
    }
    if !exclude && chosen.iter().any(is_same) {
        chosen.retain(|c| !is_same(c));
        return;
    }
    let list = if exclude { &mut *not } else { &mut *chosen };
    list.retain(|other| !is_below(other, value) && !is_below(value, other));
    list.push(value.clone());
    if exclude {
        chosen.retain(|c| !is_below(c, value));
    } else {
        not.retain(|n| !is_below(value, n));
    }
}

/// The same for `/`-separated names. One replaces those above and below it: after `2025`, choosing
/// `2025/08` narrows down to that month.
pub fn choose_nested(chosen: &mut Vec<String>, not: &mut Vec<String>, name: &str, exclude: bool) {
    choose(chosen, not, &name.to_string(), exclude, |a, b| is_same_or_below(a, b));
}

/// Whether an image has one of the chosen tags, or `all` of them.
pub fn has_chosen_tags(chosen: &[String], all: bool, tags: &TagSet) -> bool {
    let mut has = chosen.iter().map(|t| tags.is_under(t));
    chosen.is_empty() || if all { has.all(|h| h) } else { has.any(|h| h) }
}

/// What is not to be shown.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Excluded {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub dates: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub cameras: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub lenses: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub ranges: Vec<ShotRange>,
}

impl Excluded {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// What the library shows: a folder, an album or everything. One of the chosen tags has to apply,
/// and one of the dates, one of the cameras, and so on, but nothing that is excluded.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Selection {
    pub folder: Option<PathBuf>,
    /// Never together with a folder.
    pub album: Option<String>,
    /// Folders that are left out, with everything below them. The chosen one is never among them.
    pub without: Vec<PathBuf>,
    pub tags: Vec<String>,
    pub dates: Vec<String>,
    pub cameras: Vec<String>,
    pub lenses: Vec<String>,
    /// One of the ranges of each setting has to apply.
    pub ranges: Vec<ShotRange>,
    /// Images need all of the chosen tags. Only with two or more of them.
    pub all_tags: bool,
    pub not: Excluded,
}

impl Selection {
    /// Whether anything but the folder or album is chosen.
    pub fn is_narrowed(&self) -> bool {
        !self.without.is_empty() || self.needs_metadata()
    }

    /// Whether what the files contain decides what is shown.
    pub fn needs_metadata(&self) -> bool {
        let Self { folder: _, album: _, without: _, tags, dates, cameras, lenses, ranges, all_tags: _, not } = self;
        let names = [tags, dates, cameras, lenses];
        !not.is_empty() || !ranges.is_empty() || names.iter().any(|chosen| !chosen.is_empty())
    }

    /// The folder that is left out and has `dir` in it.
    pub fn left_out(&self, dir: &Path) -> Option<&PathBuf> {
        self.without.iter().find(|w| dir.starts_with(w))
    }

    pub fn contains(&self, facet: &Facet) -> bool {
        match facet {
            Facet::Folder(p) => self.folder.as_ref() == Some(p),
            Facet::Without(p) => self.without.contains(p),
            Facet::Tag(t) => self.tags.iter().any(|c| c.to_lowercase() == t.to_lowercase()),
            Facet::Date(d) => self.dates.contains(d),
            Facet::Camera(c) => self.cameras.contains(c),
            Facet::Lens(l) => self.lenses.contains(l),
            Facet::Range(r) => self.ranges.contains(r),
            Facet::Label(_) => false,
            Facet::Album(a) => self.album.as_ref() == Some(a),
        }
    }

    pub fn excludes(&self, facet: &Facet) -> bool {
        match facet {
            Facet::Folder(p) | Facet::Without(p) => self.without.contains(p),
            Facet::Tag(t) => self.not.tags.iter().any(|n| n.to_lowercase() == t.to_lowercase()),
            Facet::Date(d) => self.not.dates.contains(d),
            Facet::Camera(c) => self.not.cameras.contains(c),
            Facet::Lens(l) => self.not.lenses.contains(l),
            Facet::Range(r) => self.not.ranges.contains(r),
            Facet::Label(_) | Facet::Album(_) => false,
        }
    }

    /// Includes something, or takes back that it is included or excluded.
    pub fn toggle(&mut self, facet: &Facet) {
        self.choose(facet, false);
    }

    /// Excludes something, or takes that back.
    pub fn exclude(&mut self, facet: &Facet) {
        match facet {
            Facet::Folder(p) => self.choose(&Facet::Without(p.clone()), false),
            Facet::Album(_) => {}
            _ => self.choose(facet, true),
        }
    }

    fn choose(&mut self, facet: &Facet, exclude: bool) {
        match facet {
            Facet::Folder(_) if self.contains(facet) => self.folder = None,
            Facet::Folder(p) => {
                self.without.retain(|w| !p.starts_with(w));
                (self.folder, self.album) = (Some(p.clone()), None);
            }
            Facet::Without(p) if self.contains(facet) => self.without.retain(|w| w != p),
            Facet::Without(p) => {
                self.without.retain(|w| !w.starts_with(p));
                self.without.push(p.clone());
                self.folder.take_if(|f| f.starts_with(p));
            }
            Facet::Album(_) if self.contains(facet) => self.album = None,
            Facet::Album(a) => (self.folder, self.album) = (None, Some(a.clone())),
            Facet::Tag(t) => {
                choose_nested(&mut self.tags, &mut self.not.tags, t, exclude);
                self.all_tags &= self.tags.len() > 1;
            }
            Facet::Date(d) => choose_nested(&mut self.dates, &mut self.not.dates, d, exclude),
            Facet::Camera(c) => choose(&mut self.cameras, &mut self.not.cameras, c, exclude, |a, b| a == b),
            Facet::Lens(l) => choose(&mut self.lenses, &mut self.not.lenses, l, exclude, |a, b| a == b),
            Facet::Range(r) => choose(&mut self.ranges, &mut self.not.ranges, r, exclude, |a, b| a == b),
            Facet::Label(_) => {}
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FacetNode {
    pub facet: Facet,
    pub label: String,
    pub depth: u8,
    pub has_children: bool,
    /// Images it would show together with the other choices.
    pub count: usize,
    /// A library folder that can't be reached, such as an unplugged drive.
    pub offline: bool,
}

/// Images and choices for one selection.
#[derive(Debug, Default)]
pub struct LibraryView {
    pub query_id: u64,
    pub items: Vec<PathBuf>,
    pub metas: HashMap<PathBuf, ImageRatingMeta>,
    /// Shown, but not known what they contain.
    pub unreadable: HashSet<PathBuf>,
    /// What the files looked like when they were read; see `is_as_shown`.
    pub stamps: HashMap<u64, u64>,
    /// Shown as remembered from last time; their folders haven't been looked at yet.
    pub unverified: HashSet<PathBuf>,
    /// If sorted by date.
    pub days: Days,
    /// Photo -> number of its burst, if bursts are shown as one image.
    pub bursts: HashMap<PathBuf, u32>,
    pub nodes: Vec<FacetNode>,
    /// Every tag of the library, whatever is chosen, with the number of images that have it.
    pub all_tags: Vec<FacetNode>,
    /// Images left out because they can't be read, so that nobody knows whether they fit.
    pub unknown: usize,
    /// Images in all folders that fit the other choices.
    pub total: usize,
    /// Images of the album that aren't where they were.
    pub missing: Vec<PathBuf>,
    /// Rejected photos across the whole library (for whole-folder confirmation counts).
    pub rejected_paths: Vec<PathBuf>,
}

#[derive(Debug)]
pub enum CatalogEvent {
    View(Box<LibraryView>),
    /// Files read so far in this pass; `None` when it is finished.
    Progress(Option<usize>),
    /// Images rewritten by another program since the index last saw them.
    Changed(Vec<PathBuf>),
    /// Folders are somewhere else now: `(from, to)`.
    Moved(Vec<(PathBuf, PathBuf)>),
    /// The answer to `CatalogWorker::find_tagged`.
    Tagged(Box<TaggedPhotos>),
    /// The answer to `CatalogWorker::locate`: these are other photos.
    NotLocated { from: PathBuf, to: PathBuf },
    /// The answer to `CatalogWorker::summarize` for the Properties panel.
    Details(Box<DetailsReply>),
}

/// All photos of the library that have certain tags, whatever is chosen at the moment.
#[derive(Debug, Default)]
pub struct TaggedPhotos {
    pub id: u64,
    pub photos: HashMap<PathBuf, ImageRatingMeta>,
    /// Have the tags too, but their drive isn't connected.
    pub offline: usize,
    /// Not known what they contain.
    pub unreadable: usize,
}

/// For finding out whether a photo is in the library already.
#[derive(Debug, Clone)]
pub struct KnownPhoto {
    pub path: PathBuf,
    pub size: u64,
    pub taken: String,
}

enum Command {
    /// Answered when all folders have been looked at.
    List(Sender<Vec<KnownPhoto>>),
    /// Likewise, with an event.
    FindTagged { id: u64, tags: Vec<String> },
    SetFolders(LibraryFolders),
    Show(Query),
    Rescan,
    /// These images are gone.
    Forget(HashSet<PathBuf>),
    /// We have just written to this image ourselves.
    Refresh(PathBuf),
    Locate { from: PathBuf, to: PathBuf },
    /// We have moved a folder ourselves; these are the ones of the library now.
    FolderMoved { from: PathBuf, to: PathBuf, folders: LibraryFolders },
    /// Summarizes camera/file details for the Properties panel selection.
    Summarize { id: u64, paths: Vec<PathBuf> },
}

/// What the window wants to see.
struct Query {
    id: u64,
    selection: Selection,
    /// The images of the album in `selection`.
    album: Option<Arc<AlbumImages>>,
    order: SortOrder,
    bursts: bool,
}

/// Handle of the background thread, which ends when this is dropped.
pub struct CatalogWorker {
    commands: Sender<Command>,
    pause_until: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
}

fn clock_ms() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

impl CatalogWorker {
    pub fn start(
        index_file: Option<PathBuf>,
        folders: LibraryFolders,
        on_event: impl Fn(CatalogEvent) + Send + 'static,
    ) -> Self {
        let (commands, inbox) = channel();
        let pause_until = Arc::new(AtomicU64::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let (pause, stopped) = (Arc::clone(&pause_until), Arc::clone(&stop));
        let _ = std::thread::Builder::new().name("imgview-library".into()).spawn(move || {
            let index = index_file.as_deref().map(Index::load).unwrap_or_default();
            let to_backfill_dims: BTreeSet<PathBuf> = index
                .folders
                .iter()
                .filter(|(_, photos)| photos.iter().any(|p| p.dims.is_none() && p.meta.is_some()))
                .map(|(dir, _)| dir.clone())
                .collect();
            Worker {
                index,
                index_file,
                folders,
                inbox,
                on_event: Box::new(on_event),
                pause_until: pause,
                stop: stopped,
                query: None,
                verified: HashSet::new(),
                offline: HashSet::new(),
                queue: VecDeque::new(),
                extra: HashMap::new(),
                refresh: HashSet::new(),
                own_writes: HashSet::new(),
                bursts: false,
                to_look_through: BTreeSet::new(),
                to_backfill_dims,
                pass_again: false,
                asked: Vec::new(),
                tags_asked: None,
                progress: None,
                view_due: false,
                last_view: Instant::now(),
                unsaved: false,
                last_save: Instant::now(),
            }
            .run();
        });
        Self { commands, pause_until, stop }
    }

    pub fn set_folders(&self, folders: LibraryFolders) {
        let _ = self.commands.send(Command::SetFolders(folders));
    }

    pub fn show(
        &self,
        id: u64,
        selection: Selection,
        album: Option<Arc<AlbumImages>>,
        order: SortOrder,
        bursts: bool,
    ) {
        let query = Query { id, selection, album, order, bursts };
        let _ = self.commands.send(Command::Show(query));
    }

    pub fn rescan(&self) {
        let _ = self.commands.send(Command::Rescan);
    }

    pub fn refresh(&self, path: PathBuf) {
        let _ = self.commands.send(Command::Refresh(path));
    }

    pub fn forget(&self, paths: HashSet<PathBuf>) {
        let _ = self.commands.send(Command::Forget(paths));
    }

    /// The user says that the missing folder `from` is now at `to`. Answered with an event.
    pub fn locate(&self, from: PathBuf, to: PathBuf) {
        let _ = self.commands.send(Command::Locate { from, to });
    }

    pub fn folder_moved(&self, from: PathBuf, to: PathBuf, folders: LibraryFolders) {
        let _ = self.commands.send(Command::FolderMoved { from, to, folders });
    }

    /// Everything in the library, as soon as it is up to date. Fails if it closes before.
    pub fn known_photos(&self) -> Receiver<Vec<KnownPhoto>> {
        let (reply, answer) = channel();
        let _ = self.commands.send(Command::List(reply));
        answer
    }

    /// Asks for the photos with one of these tags or a tag below them, as soon as the library is up
    /// to date.
    pub fn find_tagged(&self, id: u64, tags: Vec<String>) {
        let _ = self.commands.send(Command::FindTagged { id, tags });
    }

    /// Asks for aggregated camera/file details of `paths` for the Properties panel.
    pub fn summarize(&self, id: u64, paths: Vec<PathBuf>) {
        let _ = self.commands.send(Command::Summarize { id, paths });
    }

    /// Leaves the disk to the viewer for a moment.
    pub fn pause_briefly(&self) {
        self.pause_until.store(clock_ms() + 600, Atomic::Relaxed);
    }
}

impl Drop for CatalogWorker {
    fn drop(&mut self) {
        self.stop.store(true, Atomic::Release);
    }
}

struct Worker {
    index: Index,
    index_file: Option<PathBuf>,
    folders: LibraryFolders,
    inbox: Receiver<Command>,
    on_event: Box<dyn Fn(CatalogEvent) + Send>,
    pause_until: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
    query: Option<Query>,
    /// Folders compared with the disk since the library was opened.
    verified: HashSet<PathBuf>,
    offline: HashSet<PathBuf>,
    /// Folders still to visit in this pass.
    queue: VecDeque<PathBuf>,
    /// Folders outside the library with images of the album that is shown. Only these images (by
    /// `path_key` of their name) are read there.
    extra: HashMap<PathBuf, HashSet<String>>,
    /// Folders in which we have written to files ourselves, and those files.
    refresh: HashSet<PathBuf>,
    own_writes: HashSet<PathBuf>,
    bursts: bool,
    /// Folders in which there may be bursts that haven't been found yet.
    to_look_through: BTreeSet<PathBuf>,
    /// Folders from older indexes whose photos don't have dimensions yet.
    to_backfill_dims: BTreeSet<PathBuf>,
    pass_again: bool,
    /// Waiting for the end of this pass.
    asked: Vec<Sender<Vec<KnownPhoto>>>,
    tags_asked: Option<(u64, Vec<String>)>,
    progress: Option<usize>,
    view_due: bool,
    last_view: Instant,
    unsaved: bool,
    last_save: Instant,
}

impl Worker {
    fn run(mut self) {
        #[cfg(windows)]
        // SAFETY: only changes the priority of this thread.
        unsafe {
            use windows::Win32::System::Threading::{
                GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
            };
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
        }
        self.start_pass();
        while self.take_commands(true) {
            if let Some(dir) = self.refresh.iter().next().cloned() {
                self.refresh.remove(&dir);
                self.visit(&dir, false);
                // Those the index already knew about must not hide a later change by others.
                if !self.refresh.contains(&dir) {
                    self.own_writes.retain(|path| path.parent() != Some(&dir));
                }
            } else if let Some(dir) = self.queue.pop_front() {
                self.visit(&dir, true);
                if self.queue.is_empty() {
                    self.finish_pass();
                }
            } else if let Some(dir) = self.to_look_through.first().cloned()
                && !self.look_through(&dir)
            {
                self.to_look_through.remove(&dir);
            } else if let Some(dir) = self.to_backfill_dims.first().cloned()
                && !self.backfill_dims(&dir)
            {
                self.to_backfill_dims.remove(&dir);
            }
            self.answer_tags();
            let idle = self.is_idle();
            if self.view_due && (idle || self.last_view.elapsed() >= VIEW_INTERVAL) {
                self.send_view();
            }
            if self.unsaved && (idle || self.last_save.elapsed() >= SAVE_INTERVAL) {
                self.save();
            }
        }
        // Until now, a folder taken out of the library could come back without reading it again.
        let known = |index: &Index| index.folders.len() + index.empty.len();
        let before = known(&self.index);
        self.index.folders.retain(|dir, _| self.folders.contains(dir) || self.extra.contains_key(dir));
        self.index.empty.retain(|dir| self.folders.contains(dir));
        self.unsaved |= known(&self.index) != before;
        self.save();
        // After the work, where it delays nothing.
        if self.index_file.is_some() && !cfg!(test) {
            crate::core::thumb_cache::trim_thumbnail_cache();
        }
    }

    fn is_idle(&self) -> bool {
        self.queue.is_empty()
            && self.refresh.is_empty()
            && self.to_look_through.is_empty()
            && self.to_backfill_dims.is_empty()
    }

    /// Handles what the window asked for. `false` to end. Between two folders it sleeps if there is
    /// nothing else to do.
    fn take_commands(&mut self, between_folders: bool) -> bool {
        loop {
            if self.stop.load(Atomic::Acquire) {
                return false;
            }
            let idle = self.is_idle();
            let command = if between_folders && idle {
                match self.inbox.recv() {
                    Ok(command) => command,
                    Err(_) => return false,
                }
            } else {
                match self.inbox.try_recv() {
                    Ok(command) => command,
                    Err(TryRecvError::Disconnected) => return false,
                    Err(TryRecvError::Empty) => {
                        if self.pause_until.load(Atomic::Relaxed) > clock_ms() {
                            std::thread::sleep(Duration::from_millis(50));
                            continue;
                        }
                        return true;
                    }
                }
            };
            match command {
                Command::List(reply) => {
                    self.asked.push(reply);
                    if self.progress.is_none() {
                        self.answer();
                    }
                }
                Command::FindTagged { id, tags } => {
                    self.tags_asked = Some((id, tags));
                    self.answer_tags();
                }
                Command::SetFolders(folders) => {
                    self.folders = folders;
                    self.verified.retain(|dir| self.folders.contains(dir));
                    self.follow_album();
                    self.start_pass();
                    self.send_view();
                }
                Command::Show(query) => {
                    if query.bursts != self.bursts {
                        self.bursts = query.bursts;
                        let folders = self.index.folders.keys().filter(|_| query.bursts);
                        self.to_look_through = folders.cloned().collect();
                    }
                    self.query = Some(query);
                    let new = self.follow_album();
                    let idle = self.queue.is_empty();
                    self.queue.extend(new);
                    if idle && !self.queue.is_empty() {
                        self.progress = Some(0);
                        (self.on_event)(CatalogEvent::Progress(self.progress));
                    }
                    self.send_view();
                }
                Command::Rescan => {
                    if self.queue.is_empty() {
                        self.start_pass();
                    } else {
                        // Folders visited already may have changed since.
                        self.pass_again = true;
                    }
                }
                Command::Forget(paths) => {
                    let mut by_folder: HashMap<&Path, HashSet<&OsStr>> = HashMap::new();
                    for path in &paths {
                        if let (Some(dir), Some(name)) = (path.parent(), path.file_name()) {
                            by_folder.entry(dir).or_default().insert(name);
                        }
                    }
                    for (dir, names) in by_folder {
                        if let Some(photos) = self.index.folders.get_mut(dir) {
                            photos.retain(|p| !names.contains(OsStr::new(&p.name)));
                            if photos.is_empty() {
                                self.index.folders.remove(dir);
                                if self.folders.contains(dir) {
                                    self.index.empty.insert(dir.to_path_buf());
                                }
                            }
                            self.unsaved = true;
                        }
                    }
                    self.send_view();
                }
                Command::Refresh(path) => {
                    if let Some(dir) = path.parent().filter(|d| self.index.folders.contains_key(*d)) {
                        self.refresh.insert(dir.to_path_buf());
                        self.own_writes.insert(path);
                    }
                }
                Command::Locate { from, to } => self.locate(from, to),
                Command::FolderMoved { from, to, folders } => {
                    self.move_in_index(&from, &to);
                    self.folders = folders;
                    let (own, index) = (&self.folders, &mut self.index);
                    let left: Vec<PathBuf> = {
                        let below = index.folders.range(to.clone()..).map(|(dir, _)| dir);
                        let below = below.take_while(|dir| dir.starts_with(&to));
                        below.filter(|dir| !own.contains(dir)).cloned().collect()
                    };
                    for dir in left {
                        index.folders.remove(&dir);
                    }
                    index.empty.retain(|dir| !dir.starts_with(&to) || own.contains(dir));
                    self.send_view();
                }
                Command::Summarize { id, paths } => {
                    self.summarize(id, &paths);
                }
            }
        }
    }

    fn summarize(&self, id: u64, paths: &[PathBuf]) {
        let mut by_dir: HashMap<&Path, Vec<&OsStr>> = HashMap::new();
        for p in paths {
            if let (Some(dir), Some(name)) = (p.parent(), p.file_name()) {
                by_dir.entry(dir).or_default().push(name);
            }
        }
        let mut acc = DetailsAccumulator::default();
        for (dir, names) in by_dir {
            let Some(photos) = self.index.folders.get(dir) else {
                // Still record the folder for paths not yet indexed.
                for name in names {
                    acc.push(&dir.join(name), "", &Shot::default(), None, None);
                }
                continue;
            };
            let lookup: HashMap<&str, &Photo> =
                photos.iter().map(|p| (p.name.as_str(), p)).collect();
            for name in names {
                let path = dir.join(name);
                let key = name.to_string_lossy();
                if let Some(photo) = lookup.get(key.as_ref()) {
                    let dims = photo.dims.filter(|&(w, h)| w > 0 && h > 0);
                    let size = (photo.stamps[0].0 > 0).then_some(photo.stamps[0].0);
                    acc.push(&path, &photo.taken, &photo.shot, dims, size);
                } else {
                    acc.push(&path, "", &Shot::default(), None, None);
                }
            }
        }
        (self.on_event)(CatalogEvent::Details(Box::new(DetailsReply {
            id,
            summary: acc.finish(),
        })));
    }

    /// Checks whether the photos known from `from` are in `to`, and takes over what is known of them.
    fn locate(&mut self, from: PathBuf, to: PathBuf) {
        const ENOUGH: usize = 500;
        let below = self.index.folders.range(from.clone()..).map(|(dir, _)| dir);
        let below: Vec<PathBuf> = below.take_while(|dir| dir.starts_with(&from)).cloned().collect();
        let place = |dir: &Path| dir.strip_prefix(&from).map_or_else(|_| to.clone(), |rest| to.join(rest));
        let (mut found, mut of) = (0, 0);
        for dir in &below {
            let there: HashMap<String, Stamp> =
                list_dir(&place(dir)).unwrap_or_default().into_iter().map(|i| (i.name, i.stamp)).collect();
            // Cameras use the same names again. A rating changes the size, a copy may change the date.
            let is_there = |photo: &&Photo| {
                let known = photo.stamps[0];
                there.get(&photo.name).is_some_and(|now| now.0 == known.0 || now.1 == known.1)
            };
            let photos = &self.index.folders[dir];
            of += photos.len();
            found += photos.iter().filter(is_there).count();
            if of >= ENOUGH {
                break;
            }
        }
        // Without an index there is nothing to compare with, and the user has chosen it.
        if of > 0 && found * 2 <= of {
            (self.on_event)(CatalogEvent::NotLocated { from, to });
            return;
        }
        self.move_in_index(&from, &to);
        (self.on_event)(CatalogEvent::Moved(vec![(from, to)]));
    }

    /// Takes over what is known of the photos in `from` for `to`.
    fn move_in_index(&mut self, from: &Path, to: &Path) {
        let place = |dir: &Path| match dir.strip_prefix(from) {
            Ok(rest) if rest.as_os_str().is_empty() => to.to_path_buf(),
            Ok(rest) => to.join(rest),
            Err(_) => dir.to_path_buf(),
        };
        let below = |dir: &&PathBuf| dir.starts_with(from);
        let index = &mut self.index;
        let dirs = index.folders.range(from.to_path_buf()..).map(|(dir, _)| dir);
        let dirs: Vec<PathBuf> = dirs.take_while(below).cloned().collect();
        for dir in dirs {
            if let Some(photos) = index.folders.remove(&dir) {
                index.folders.entry(place(&dir)).or_insert(photos);
            }
        }
        let dirs: Vec<PathBuf> =
            index.empty.range(from.to_path_buf()..).take_while(below).cloned().collect();
        for dir in dirs {
            index.empty.remove(&dir);
            index.empty.insert(place(&dir));
        }
        self.unsaved = true;
    }

    /// Finds out which folders outside the library the album needs. Returns those that have to be
    /// read for it.
    fn follow_album(&mut self) -> Vec<PathBuf> {
        let album = self.query.as_ref().and_then(|q| q.album.clone()).unwrap_or_default();
        let folders = self.folders.keyed();
        let extra: HashMap<PathBuf, HashSet<String>> = album
            .folders()
            .filter(|(dir, _)| !folders.contains(Path::new(&path_key(dir))))
            .map(|(dir, images)| (dir.clone(), images.keys().cloned().collect()))
            .collect();
        let new = extra.iter().filter(|(dir, names)| self.extra.get(*dir) != Some(names));
        let new = new.map(|(dir, _)| dir.clone()).collect();
        // What was only read for another album doesn't belong to the library.
        for dir in self.extra.keys().filter(|dir| !extra.contains_key(*dir)) {
            self.unsaved |= self.index.folders.remove(dir).is_some();
        }
        self.extra = extra;
        new
    }

    fn answer(&mut self) {
        if self.asked.is_empty() {
            return;
        }
        let folders = self.index.folders.iter().filter(|(dir, _)| self.folders.contains(dir));
        let known: Vec<KnownPhoto> = folders
            .flat_map(|(dir, photos)| {
                photos.iter().map(|photo| KnownPhoto {
                    path: dir.join(&photo.name),
                    size: photo.stamps[0].0,
                    taken: photo.taken.clone(),
                })
            })
            .collect();
        for reply in self.asked.drain(..) {
            let _ = reply.send(known.clone());
        }
    }

    fn answer_tags(&mut self) {
        if self.progress.is_some() || !self.refresh.is_empty() {
            return;
        }
        let Some((id, tags)) = self.tags_asked.take() else { return };
        let mut found = TaggedPhotos { id, ..Default::default() };
        for (dir, photos) in &self.index.folders {
            if !self.folders.contains(dir) && !self.extra.contains_key(dir) {
                continue;
            }
            let is_offline = dir.ancestors().any(|d| self.offline.contains(d));
            for photo in photos {
                match &photo.meta {
                    None => found.unreadable += 1,
                    Some(meta) if !tags.iter().any(|t| meta.tags.is_under(t)) => {}
                    Some(_) if is_offline => found.offline += 1,
                    Some(meta) => {
                        found.photos.insert(dir.join(&photo.name), meta.clone());
                    }
                }
            }
        }
        (self.on_event)(CatalogEvent::Tagged(Box::new(found)));
    }

    fn start_pass(&mut self) {
        self.queue = top_level(&self.folders.shown).into_iter().chain(self.extra.keys().cloned()).collect();
        self.progress = Some(0);
        if self.queue.is_empty() {
            self.finish_pass();
        } else {
            (self.on_event)(CatalogEvent::Progress(self.progress));
        }
    }

    fn finish_pass(&mut self) {
        if std::mem::take(&mut self.pass_again) {
            self.start_pass();
            return;
        }
        self.progress = None;
        self.unsaved |= !self.index.gone.is_empty() || !self.index.fresh.is_empty();
        let moved = self.index.take_moved_folders(&self.folders);
        if !moved.is_empty() {
            (self.on_event)(CatalogEvent::Moved(moved));
        }
        self.answer();
        // Which files are up to date now.
        self.view_due = true;
        (self.on_event)(CatalogEvent::Progress(None));
    }

    fn save(&mut self) {
        if std::mem::take(&mut self.unsaved)
            && let Some(path) = &self.index_file
        {
            let _ = self.index.save(path);
        }
        self.last_save = Instant::now();
    }

    /// Brings the index up to date with one folder.
    fn visit(&mut self, dir: &Path, with_subfolders: bool) {
        let only = self.extra.get(dir).cloned();
        let with_subfolders = with_subfolders && only.is_none();
        let items = match list_dir(dir) {
            Ok(items) => items,
            Err(_) if only.is_some() => {
                self.view_due |= self.index.folders.remove(dir).is_some();
                return;
            }
            Err(e) => {
                if self.folders.shown.iter().any(|r| r == dir) {
                    self.view_due |= self.offline.insert(dir.to_path_buf());
                } else if e.kind() == io::ErrorKind::NotFound {
                    self.forget_below(dir, |_| false);
                }
                return;
            }
        };
        self.view_due |= self.offline.remove(dir);
        if with_subfolders {
            let subdirs: HashSet<PathBuf> = items
                .iter()
                .filter(|i| i.is_dir)
                .map(|i| dir.join(&i.name))
                .collect();
            self.forget_below(dir, |child| subdirs.contains(child));
            self.queue.extend(subdirs.into_iter().filter(|child| self.folders.leads_to(child)));
        }
        if only.is_none() && !self.folders.contains(dir) {
            return;
        }

        let fold = |name: &str| if cfg!(windows) { name.to_lowercase() } else { name.to_string() };
        let sidecars: HashMap<String, Stamp> = items
            .iter()
            .filter(|i| !i.is_dir && i.name.to_ascii_lowercase().ends_with(".xmp"))
            .map(|i| (fold(&i.name), i.stamp))
            .collect();
        let stamps_of = |item: &DirItem| {
            let sidecar = |name: &str| {
                sidecars.get(&fold(&format!("{name}.xmp"))).copied().unwrap_or_default()
            };
            let stem = item.name.rsplit_once('.').map_or(item.name.as_str(), |(stem, _)| stem);
            [item.stamp, sidecar(stem), sidecar(&item.name)]
        };
        let known = self.index.folders.remove(dir);
        let is_new = known.is_none() && only.is_none();
        let known: HashMap<String, Photo> = known
            .unwrap_or_default()
            .into_iter()
            .map(|p| (p.name.clone(), p))
            .collect();
        let known_count = known.len();
        let images: Vec<&DirItem> = items
            .iter()
            .filter(|i| !i.is_dir && is_listed(Path::new(&i.name), self.folders.videos))
            .filter(|i| only.as_ref().is_none_or(|only| only.contains(&path_key(Path::new(&i.name)))))
            .collect();
        if is_new && !images.is_empty() {
            self.index.fresh.insert(dir.to_path_buf(), false);
        }
        let is_empty = images.is_empty() && only.is_none();
        if is_empty != self.index.empty.contains(dir) {
            if is_empty {
                self.index.empty.insert(dir.to_path_buf());
            } else {
                self.index.empty.remove(dir);
            }
            self.unsaved = true;
            self.view_due = true;
        }
        let mut photos = Vec::with_capacity(images.len());
        let mut to_read: Vec<(&DirItem, [Stamp; 3], bool)> = Vec::new();
        let mut kept: HashMap<String, (Stamp, Option<Look>)> = HashMap::new();
        for item in images {
            let stamps = stamps_of(item);
            match known.get(&item.name) {
                Some(photo) if photo.stamps == stamps => photos.push(photo.clone()),
                old => {
                    // Still listed as it was if the library closes before its turn.
                    if let Some(old) = old {
                        kept.insert(item.name.clone(), (old.stamps[0], old.look.clone()));
                        photos.push(old.clone());
                    }
                    to_read.push((item, stamps, old.is_some()));
                }
            }
        }
        let mut changed = Vec::new();
        self.unsaved |= !to_read.is_empty() || photos.len() != known_count;
        self.view_due |= photos.len() != known_count;
        self.store(dir, photos);
        for chunk in to_read.chunks(READ_CHUNK) {
            let share = chunk.len().div_ceil(READ_THREADS);
            let mut read: Vec<Photo> = std::thread::scope(|scope| {
                let jobs: Vec<_> = chunk
                    .chunks(share)
                    .map(|part| {
                        scope.spawn(move || {
                            part.iter().map(|(item, s, _)| read_photo(dir, item, *s)).collect::<Vec<_>>()
                        })
                    })
                    .collect();
                jobs.into_iter().flat_map(|job| job.join().unwrap_or_default()).collect()
            });
            for photo in &mut read {
                if let Some((stamp, look)) = kept.remove(&photo.name)
                    && (stamp == photo.stamps[0]
                        || self.own_writes.contains(&dir.join(&photo.name)))
                {
                    // We only write metadata.
                    photo.look = look;
                }
            }
            changed.extend(
                chunk
                    .iter()
                    .filter(|c| c.2)
                    .map(|(item, ..)| dir.join(&item.name))
                    .filter(|path| !self.own_writes.remove(path)),
            );
            // A folder may hold thousands of new images, so don't wait for its end.
            let mut photos = self.index.folders.remove(dir).unwrap_or_default();
            let names: HashSet<&str> = read.iter().map(|p| p.name.as_str()).collect();
            photos.retain(|p| !names.contains(p.name.as_str()));
            photos.extend(read);
            self.store(dir, photos);
            self.view_due = true;
            if with_subfolders && let Some(done) = self.progress.as_mut() {
                *done += chunk.len();
                (self.on_event)(CatalogEvent::Progress(self.progress));
            }
            if self.last_view.elapsed() >= VIEW_INTERVAL {
                self.send_view();
            }
            if !self.take_commands(false) {
                return;
            }
        }
        if self.bursts {
            self.to_look_through.insert(dir.to_path_buf());
        }
        self.view_due |= self.verified.insert(dir.to_path_buf());
        if !changed.is_empty() {
            (self.on_event)(CatalogEvent::Changed(changed));
        }
    }

    /// Reads what is needed to find the bursts in a folder, a few photos at a time. `false` when
    /// there is nothing left to do.
    fn look_through(&mut self, dir: &Path) -> bool {
        let Some(photos) = self.index.folders.get_mut(dir) else { return false };
        let to_read = to_look_at(&frames(photos));
        let chunk = &to_read[..to_read.len().min(READ_CHUNK)];
        if chunk.is_empty() {
            return false;
        }
        let paths: Vec<(usize, PathBuf)> = chunk.iter().map(|&i| (i, dir.join(&photos[i].name))).collect();
        let looks: Vec<(usize, Look)> = std::thread::scope(|scope| {
            let jobs: Vec<_> = paths
                .chunks(paths.len().div_ceil(READ_THREADS))
                .map(|part| {
                    let read = |(i, path): &(usize, PathBuf)| Some((*i, read_look(path)?));
                    scope.spawn(move || part.iter().filter_map(read).collect::<Vec<_>>())
                })
                .collect();
            jobs.into_iter().flat_map(|job| job.join().unwrap_or_default()).collect()
        });
        // What can't be opened now is tried again when the folder is visited next.
        let all_read = looks.len() == chunk.len();
        self.unsaved |= !looks.is_empty();
        self.view_due |= !looks.is_empty();
        for (i, look) in looks {
            photos[i].look = Some(look);
        }
        all_read && to_read.len() > READ_CHUNK
    }

    /// Reads missing pixel dimensions for an older index, a few photos at a time.
    /// Returns `true` if more photos remain in `dir`.
    fn backfill_dims(&mut self, dir: &Path) -> bool {
        let Some(photos) = self.index.folders.get_mut(dir) else { return false };
        let missing: Vec<usize> = photos
            .iter()
            .enumerate()
            .filter(|(_, p)| p.dims.is_none() && p.meta.is_some())
            .map(|(i, _)| i)
            .collect();
        let chunk = &missing[..missing.len().min(READ_CHUNK)];
        if chunk.is_empty() {
            return false;
        }
        let paths: Vec<(usize, PathBuf)> =
            chunk.iter().map(|&i| (i, dir.join(&photos[i].name))).collect();
        let results: Vec<(usize, (u32, u32))> = std::thread::scope(|scope| {
            let jobs: Vec<_> = paths
                .chunks(paths.len().div_ceil(READ_THREADS))
                .map(|part| {
                    scope.spawn(move || {
                        part.iter()
                            .map(|(i, path)| (*i, read_image_dimensions(path, None).unwrap_or((0, 0))))
                            .collect::<Vec<_>>()
                    })
                })
                .collect();
            jobs.into_iter().flat_map(|job| job.join().unwrap_or_default()).collect()
        });
        for (i, dims) in results {
            photos[i].dims = Some(dims);
        }
        self.unsaved = true;
        missing.len() > READ_CHUNK
    }

    fn store(&mut self, dir: &Path, mut photos: Vec<Photo>) {
        if photos.is_empty() {
            self.index.folders.remove(dir);
            return;
        }
        photos.sort_by(|a, b| natural_cmp_fallback(&a.name, &b.name));
        self.index.folders.insert(dir.to_path_buf(), photos);
    }

    /// Forgets the folders below `dir`, except for those within a child that `keep` accepts.
    fn forget_below(&mut self, dir: &Path, keep: impl Fn(&Path) -> bool) {
        let is_gone = |path: &&PathBuf| {
            let child = path.strip_prefix(dir).ok().and_then(|rest| rest.iter().next());
            child.is_some_and(|name| !keep(&dir.join(name)))
        };
        let start = dir.to_path_buf();
        let below = self.index.empty.range(start.clone()..).take_while(|path| path.starts_with(dir));
        let gone_empty: Vec<PathBuf> = below.filter(is_gone).cloned().collect();
        let below = self.index.folders.range(start..).map(|(path, _)| path);
        let gone: Vec<PathBuf> = below
            .take_while(|path| path.starts_with(dir))
            .filter(|path| !self.extra.contains_key(*path))
            .filter(is_gone)
            .cloned()
            .collect();
        for path in &gone_empty {
            self.index.empty.remove(path);
        }
        for path in &gone {
            if let Some(photos) = self.index.folders.remove(path) {
                self.index.gone.insert(path.clone(), Gone { photos, waited: false });
            }
        }
        let any = !gone.is_empty() || !gone_empty.is_empty();
        self.unsaved |= any;
        self.view_due |= any;
    }

    fn send_view(&mut self) {
        self.view_due = false;
        self.last_view = Instant::now();
        let Some(query) = &self.query else { return };
        let mut view = build_view(&self.index, &self.folders, &self.offline, &self.extra, query);
        view.query_id = query.id;
        view.unverified = view
            .items
            .iter()
            .filter(|p| p.parent().is_some_and(|dir| !self.verified.contains(dir)))
            .cloned()
            .collect();
        (self.on_event)(CatalogEvent::View(Box::new(view)));
    }
}

/// Folders that are not inside another one of the list.
fn top_level(roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    let mut sorted: Vec<&PathBuf> = roots.iter().collect();
    sorted.sort();
    for root in sorted {
        if !out.iter().any(|kept| root.starts_with(kept)) {
            out.push(root.clone());
        }
    }
    out
}

/// Number of images for every `/`-separated name and the names above it.
#[derive(Default)]
struct Counts {
    entries: HashMap<String, (String, usize)>,
    /// Folders may differ in case only.
    exact_case: bool,
}

impl Counts {
    /// Counts one image (or several with the same `names`) once per name. Those that don't `count`
    /// are only listed.
    fn add<'a>(
        &mut self,
        names: impl Iterator<Item = &'a str>,
        images: usize,
        counts: impl Fn(&str) -> bool,
    ) {
        let mut seen: HashSet<String> = HashSet::new();
        for name in names {
            for end in name.match_indices('/').map(|(i, _)| i).chain([name.len()]) {
                let key = &name[..end];
                let key = if self.exact_case { key.to_string() } else { key.to_lowercase() };
                if seen.insert(key.clone()) {
                    let images = if counts(&name[..end]) { images } else { 0 };
                    self.entries.entry(key).or_insert_with(|| (name[..end].to_string(), 0)).1 += images;
                }
            }
        }
    }

    /// One image. What is excluded still tells how many images that hides; they don't count for the
    /// other entries.
    fn add_unless<'a>(&mut self, names: impl Iterator<Item = &'a str>, not: &[String], is_excluded: bool) {
        self.add(names, 1, |name| !is_excluded || not.iter().any(|n| is_same_or_below(name, n)));
    }

    /// One image that fits all other choices.
    fn add_tags(&mut self, tags: &TagSet, selection: &Selection) {
        if selection.all_tags && !has_chosen_tags(&selection.tags, true, tags) {
            return;
        }
        let not = &selection.not.tags;
        let untagged = tags.is_empty().then_some(UNTAGGED);
        let names = tags.iter().map(String::as_str).chain(untagged);
        self.add_unless(names, not, not.iter().any(|t| tags.is_under(t)));
    }

    /// Also has the names in `chosen`: a choice that no longer fits anything stays visible, so that
    /// it can be taken back.
    fn into_choices(
        mut self,
        chosen: [&[String]; 2],
        newest_first: bool,
        facet: impl Fn(&str) -> Facet,
        selection: &Selection,
    ) -> Vec<FacetNode> {
        for name in chosen.into_iter().flatten() {
            self.add([name.as_str()].into_iter(), 0, |_| true);
        }
        self.into_nodes(newest_first, facet, |f| selection.contains(f) || selection.excludes(f))
    }

    /// Parents before their children, siblings in natural order.
    fn into_nodes(
        self,
        newest_first: bool,
        facet: impl Fn(&str) -> Facet,
        keep: impl Fn(&Facet) -> bool,
    ) -> Vec<FacetNode> {
        let mut entries: Vec<(String, usize)> = self.entries.into_values().collect();
        entries.sort_by(|(a, _), (b, _)| {
            let (mut a, mut b) = (a.split('/'), b.split('/'));
            loop {
                match (a.next(), b.next()) {
                    (None, None) => return Ordering::Equal,
                    (None, Some(_)) => return Ordering::Less,
                    (Some(_), None) => return Ordering::Greater,
                    (Some(a), Some(b)) => match natural_cmp_fallback(a, b) {
                        Ordering::Equal => {}
                        order if newest_first => return order.reverse(),
                        order => return order,
                    },
                }
            }
        });
        let mut nodes: Vec<FacetNode> = entries
            .into_iter()
            .map(|(name, count)| FacetNode {
                facet: facet(&name),
                label: tag_leaf(&name).to_string(),
                depth: name.matches('/').count().min(200) as u8,
                has_children: false,
                count,
                offline: false,
            })
            .filter(|node| node.count > 0 || keep(&node.facet))
            .collect();
        for i in 1..nodes.len() {
            nodes[i - 1].has_children = nodes[i].depth > nodes[i - 1].depth;
        }
        nodes
    }
}

/// Tags of the given images as a tree, for a folder that isn't part of the library.
pub fn tag_nodes<'a>(images: impl Iterator<Item = &'a TagSet>, selection: &Selection) -> Vec<FacetNode> {
    let mut tags = Counts::default();
    for image in images {
        tags.add_tags(image, selection);
    }
    let chosen = [selection.tags.as_slice(), &selection.not.tags];
    tags.into_choices(chosen, false, |t| Facet::Tag(t.to_string()), selection)
}

/// Everything that fits the selection. The number next to an entry takes the choices of the other
/// kinds into account, so it always is what choosing only that one would show.
fn build_view<'a>(
    index: &'a Index,
    library: &LibraryFolders,
    offline: &HashSet<PathBuf>,
    extra: &HashMap<PathBuf, HashSet<String>>,
    query: &'a Query,
) -> LibraryView {
    static NO_PHOTOS: Vec<Photo> = Vec::new();
    let Query { selection, order, .. } = query;
    let album = query.album.as_deref().filter(|_| selection.album.is_some());
    let mut found: HashSet<&Path> = HashSet::new();
    let mut view = LibraryView::default();
    let mut hits: Vec<(&Path, &Photo)> = Vec::new();
    let (mut tags, mut dates) = (Counts::default(), Counts::default());
    let (mut cameras, mut lenses) = (HashMap::<&str, usize>::new(), HashMap::<&str, usize>::new());
    let mut ranges: BTreeMap<ShotRange, usize> = BTreeMap::new();
    let not = &selection.not;
    let is_in = |photo: &Photo, dates: &[String]| {
        dates.iter().any(|d| {
            let rest = photo.taken.strip_prefix(d.as_str());
            rest.is_some_and(|rest| !rest.starts_with(|c: char| c.is_ascii_digit()))
        })
    };
    let mut unknown = 0;
    // Returns how many images fit all choices but the folder.
    let mut look_in = |dir: &'a Path, photos: &'a [Photo]| -> usize {
        let of_album = album.map(|a| a.in_folder(dir));
        let in_folder = selection.folder.as_ref().is_none_or(|f| dir.starts_with(f));
        let left_out = selection.left_out(dir).is_some();
        let mut in_others = 0;
        for photo in photos {
            if photo.meta.as_ref().is_some_and(|m| m.pick_label == crate::core::metadata::PICK_REJECTED) {
                view.rejected_paths.push(dir.join(&photo.name));
            }
            let shot = &photo.shot;
            // What isn't known might be what is excluded.
            let is_unread = photo.meta.is_none();
            let one_of = |names: &[String], name: &String| names.contains(name);
            let in_range = |setting: Setting| {
                let of_setting = |ranges: &'a [ShotRange]| ranges.iter().filter(move |r| r.setting == setting);
                let (mut chosen, mut excluded) = (of_setting(&selection.ranges).peekable(), of_setting(&not.ranges));
                (chosen.peek().is_none() || chosen.any(|r| r.contains(shot)))
                    && !excluded.any(|r| is_unread || r.contains(shot))
            };
            let photo_tags = photo.meta.as_ref().map(|m| &m.tags);
            let is_tag_excluded = photo_tags.map_or(!not.tags.is_empty(), |t| not.tags.iter().any(|n| t.is_under(n)));
            let has_tags = photo_tags.map_or(selection.tags.is_empty(), |t| {
                has_chosen_tags(&selection.tags, selection.all_tags, t)
            });
            let is_date_excluded = is_in(photo, &not.dates);
            let fits = [
                has_tags && !is_tag_excluded,
                (selection.dates.is_empty() || is_in(photo, &selection.dates)) && !is_date_excluded,
                (selection.cameras.is_empty() || one_of(&selection.cameras, &shot.camera))
                    && !(one_of(&not.cameras, &shot.camera) || is_unread && !not.cameras.is_empty()),
                (selection.lenses.is_empty() || one_of(&selection.lenses, &shot.lens))
                    && !(one_of(&not.lenses, &shot.lens) || is_unread && !not.lenses.is_empty()),
                in_range(Setting::ALL[0]),
                in_range(Setting::ALL[1]),
                in_range(Setting::ALL[2]),
                in_range(Setting::ALL[3]),
            ];
            let misses = fits.iter().filter(|fit| !**fit).count();
            // Whether it fits all choices but those of one kind.
            let fits_others = |kind: usize| misses == usize::from(!fits[kind]);
            in_others += usize::from(misses == 0);
            let shown = match of_album {
                None => in_folder,
                Some(images) => {
                    let image = images.and_then(|i| i.get(&path_key(Path::new(&photo.name))));
                    image.is_some_and(|image| {
                        found.insert(image);
                        true
                    })
                }
            };
            if !shown || left_out {
                continue;
            }
            // The date is known: that of the file, at least.
            unknown += usize::from(is_unread && misses > 0 && fits[1]);
            if fits_others(0) && let Some(list) = photo_tags {
                tags.add_tags(list, selection);
            }
            if fits_others(1) && let Some(day) = photo.taken.get(..10) {
                dates.add_unless([day].into_iter(), &not.dates, is_date_excluded);
            }
            if fits_others(2) && !shot.camera.is_empty() {
                *cameras.entry(&shot.camera).or_default() += 1;
            }
            if fits_others(3) && !shot.lens.is_empty() {
                *lenses.entry(&shot.lens).or_default() += 1;
            }
            for (i, setting) in Setting::ALL.into_iter().enumerate() {
                if fits_others(4 + i) && let Some(range) = ShotRange::of(setting, shot) {
                    *ranges.entry(range).or_default() += 1;
                }
            }
            if misses == 0 {
                hits.push((dir, photo));
            }
        }
        in_others
    };
    // An empty folder never has photos that fit.
    let with_empty = !selection.needs_metadata();
    let roots = top_level(&library.shown);
    for root in &roots {
        let is_offline = offline.contains(root);
        let mut folders = Counts { exact_case: !cfg!(windows), ..Default::default() };
        folders.entries.insert(String::new(), (String::new(), 0));
        let below = index
            .folders
            .range(root.clone()..)
            .take_while(|(dir, _)| dir.starts_with(root))
            .filter(|(dir, _)| {
                !is_offline && !extra.contains_key(*dir) && library.contains(dir)
            });
        let empty = index.empty.range(root.clone()..).take_while(|dir| dir.starts_with(root));
        let empty = empty.filter(|dir| with_empty && !is_offline && library.contains(dir));
        for (dir, photos) in below.chain(empty.map(|dir| (dir, &NO_PHOTOS))) {
            let in_others = look_in(dir, photos);
            let left_out = selection.left_out(dir);
            view.total += if left_out.is_some() { 0 } else { in_others };
            // The first entry stands for the root, so that it counts everything below it.
            let name_of = |dir: &Path| -> String {
                let rest = dir.strip_prefix(root).unwrap_or(Path::new(""));
                rest.iter().flat_map(|part| ["/".into(), part.to_string_lossy()]).collect()
            };
            // A folder that is left out still tells what is in it, but those above don't count it.
            let from = left_out.map_or(0, |w| name_of(w).len());
            folders.add([name_of(dir).as_str()].into_iter(), in_others, |name| name.len() >= from);
        }
        let to_path = |name: &str| Facet::Folder(root.join(name.trim_start_matches('/')));
        let keep = |facet: &Facet| {
            let has_left_out = |f: &PathBuf| selection.without.iter().any(|w| w.starts_with(f));
            with_empty
                || *facet == Facet::Folder(root.clone())
                || selection.contains(facet)
                || matches!(facet, Facet::Folder(f) if has_left_out(f))
        };
        let mut nodes = folders.into_nodes(false, to_path, keep);
        if let Some(first) = nodes.first_mut() {
            first.facet = Facet::Folder(root.clone());
            first.label = root
                .file_name()
                .map_or_else(|| root.display().to_string(), |n| n.to_string_lossy().into_owned());
            first.offline = is_offline;
        }
        view.nodes.extend(nodes);
    }
    for (dir, photos) in extra.keys().filter_map(|dir| index.folders.get_key_value(dir)) {
        look_in(dir, photos);
    }
    view.unknown = unknown;
    if let Some(album) = album {
        let all = album.folders().flat_map(|(_, images)| images.values());
        view.missing = all.filter(|image| !found.contains(image.as_path())).cloned().collect();
        view.missing.sort();
    }
    let whole_library = index.folders.iter().filter(|(dir, _)| library.contains(dir) || extra.contains_key(*dir));
    let all_tags = whole_library.flat_map(|(_, photos)| photos).filter_map(|p| p.meta.as_ref());
    view.all_tags = tag_nodes(all_tags.map(|m| &m.tags).filter(|t| !t.is_empty()), &Selection::default());
    let tag = |t: &str| Facet::Tag(t.to_string());
    view.nodes.extend(tags.into_choices([&selection.tags, &not.tags], false, tag, selection));
    let date = |d: &str| Facet::Date(d.to_string());
    let mut days = dates.into_choices([&selection.dates, &not.dates], true, date, selection);
    for node in &mut days {
        if let Facet::Date(date) = &node.facet {
            node.label = date_label(date);
        }
    }
    view.nodes.extend(days);
    let node = |facet: Facet, label: String, count: usize| FacetNode {
        facet,
        label,
        depth: 0,
        has_children: false,
        count,
        offline: false,
    };
    // As with tags and dates, what is chosen stays visible.
    let names = [
        (cameras, [&selection.cameras, &not.cameras], Facet::Camera as fn(String) -> Facet),
        (lenses, [&selection.lenses, &not.lenses], Facet::Lens),
    ];
    for (mut counts, chosen, facet) in names {
        for name in chosen.into_iter().flatten() {
            counts.entry(name).or_default();
        }
        let mut names: Vec<(&str, usize)> = counts.into_iter().collect();
        names.sort_by(|a, b| natural_cmp_fallback(a.0, b.0));
        let nodes = names.into_iter().map(|(n, count)| node(facet(n.to_string()), n.to_string(), count));
        view.nodes.extend(nodes);
    }
    for range in selection.ranges.iter().chain(&not.ranges) {
        ranges.entry(*range).or_default();
    }
    view.nodes.extend(ranges.into_iter().map(|(r, count)| node(Facet::Range(r), r.label(), count)));

    // Folders in natural order; the photos within them already are.
    let mut rank: Vec<&Path> = hits.iter().map(|(dir, _)| *dir).collect();
    rank.dedup();
    rank.sort_by(|a, b| natural_cmp_fallback(&a.to_string_lossy(), &b.to_string_lossy()));
    if query.bursts {
        for (dir, photos) in rank.iter().filter_map(|dir| index.folders.get_key_value(*dir)) {
            for burst in find_bursts(&frames(photos)) {
                // Different for every burst.
                let id = view.bursts.len() as u32;
                view.bursts.extend(burst.into_iter().map(|i| (dir.join(&photos[i].name), id)));
            }
        }
    }
    let rank: HashMap<&Path, usize> = rank.into_iter().enumerate().map(|(i, dir)| (dir, i)).collect();
    hits.sort_by_key(|(dir, _)| rank[dir]);
    match order.key {
        // The window sorts by rating: it also knows those that haven't been saved yet.
        SortKey::Name | SortKey::Rating => {}
        SortKey::DateTaken => hits.sort_by(|a, b| a.1.taken.cmp(&b.1.taken)),
        SortKey::DateModified => hits.sort_by_key(|(_, photo)| photo.stamps[0].1),
        SortKey::Size => hits.sort_by_key(|(_, photo)| photo.stamps[0].0),
    }
    if order.descending && order.key != SortKey::Rating {
        hits.reverse();
    }
    for (dir, photo) in hits {
        let path = dir.join(&photo.name);
        match order.key {
            SortKey::DateTaken => {
                view.days.insert(short_hash(&path), day_number(&photo.taken));
            }
            SortKey::DateModified => {
                let modified = u128::try_from(photo.stamps[0].1).unwrap_or(0);
                view.days.insert(short_hash(&path), day_number(&file_date(modified)));
            }
            SortKey::Name | SortKey::Size | SortKey::Rating => {}
        }
        view.stamps.insert(short_hash(&path), short_hash(photo.stamps[0]));
        match &photo.meta {
            Some(meta) => {
                view.metas.insert(path.clone(), meta.clone());
            }
            None => {
                view.unreadable.insert(path.clone());
            }
        }
        view.items.push(path);
    }
    view
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::metadata::{write_image_metadata, MetaEdit};

    struct Lib {
        dir: PathBuf,
        worker: CatalogWorker,
        events: Receiver<CatalogEvent>,
        query_id: u64,
        album: Option<Vec<PathBuf>>,
        bursts: bool,
    }

    impl Lib {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("imgview_lib_{name}_{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            for (path, rgb) in [
                ("photos/2026/a10.jpg", 10),
                ("photos/2026/a9.jpg", 20),
                ("photos/2026/trip/b.png", 30),
                ("photos/old/c.jpg", 40),
                ("photos/.thumbs/hidden.jpg", 50),
            ] {
                let path = dir.join(path);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                image::RgbImage::from_pixel(8, 8, image::Rgb([rgb; 3])).save(path).unwrap();
            }
            fs::write(dir.join("photos/notes.txt"), "no image").unwrap();
            let (worker, events) = Self::open(&dir);
            Self { dir, worker, events, query_id: 0, album: None, bursts: false }
        }

        fn open(dir: &Path) -> (CatalogWorker, Receiver<CatalogEvent>) {
            let (send, events) = channel();
            let index = dir.join("cache/index.json");
            let folders = LibraryFolders { shown: vec![dir.join("photos")], ..Default::default() };
            let worker =
                CatalogWorker::start(Some(index), folders, move |e| {
                    let _ = send.send(e);
                });
            (worker, events)
        }

        /// The view once everything has been checked, and the changes reported until then.
        fn show(&mut self, selection: &Selection, key: SortKey) -> (LibraryView, Vec<PathBuf>) {
            self.query_id += 1;
            let album = self.album.as_ref().map(|images| Arc::new(AlbumImages::new(images)));
            let order = SortOrder { key, descending: false };
            self.worker.show(self.query_id, selection.clone(), album, order, self.bursts);
            self.worker.rescan();
            let (mut last, mut changed, mut finished) = (None, Vec::new(), false);
            loop {
                let wait = Duration::from_millis(if finished { 150 } else { 20_000 });
                match self.events.recv_timeout(wait) {
                    Ok(CatalogEvent::View(view)) if view.query_id == self.query_id => last = Some(*view),
                    Ok(CatalogEvent::Progress(p)) => finished = p.is_none(),
                    Ok(CatalogEvent::Changed(paths)) => changed.extend(paths),
                    Ok(_) => {}
                    Err(_) => return (last.expect("a view"), changed),
                }
            }
        }

        fn names(view: &LibraryView) -> Vec<String> {
            view.items.iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect()
        }
    }

    impl Drop for Lib {
        fn drop(&mut self) {
            self.worker.stop.store(true, Atomic::Release);
            self.worker.rescan();
            std::thread::sleep(Duration::from_millis(50));
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    fn edit(path: &Path, f: impl FnOnce(&mut ImageRatingMeta)) {
        let mut meta = ImageRatingMeta::default();
        f(&mut meta);
        write_image_metadata(path, &MetaEdit::between(&ImageRatingMeta::default(), &meta), false, true)
            .unwrap();
    }

    fn node<'a>(view: &'a LibraryView, label: &str) -> &'a FacetNode {
        view.nodes.iter().find(|n| n.label == label).unwrap_or_else(|| panic!("{label}: {:?}", view.nodes))
    }

    #[test]
    fn bursts_are_found_once_and_survive_ratings() {
        use crate::core::bursts::tests::{save_photo, scene};
        let mut lib = Lib::new("bursts");
        let dir = lib.dir.join("photos/burst");
        fs::create_dir_all(&dir).unwrap();
        for (name, subject, shift, taken) in [
            ("1.jpg", 1, 0.0, "2026:05:01 12:30:10.1"),
            ("2.jpg", 1, 0.05, "2026:05:01 12:30:10.3"),
            ("3.jpg", 1, 0.1, "2026:05:01 12:30:10.5"),
            // Something else right afterwards, and the first one again an hour later.
            ("4.jpg", 2, 0.0, "2026:05:01 12:30:10.7"),
            ("5.jpg", 1, 0.0, "2026:05:01 13:30:10"),
        ] {
            save_photo(&dir.join(name), &scene(subject, shift), taken);
        }
        let burst = |view: &LibraryView| {
            let mut names: Vec<String> =
                view.bursts.keys().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
            names.sort();
            names
        };
        let everything = Selection::default();
        assert!(lib.show(&everything, SortKey::Name).0.bursts.is_empty());
        lib.bursts = true;
        let (view, _) = lib.show(&everything, SortKey::Name);
        assert_eq!(burst(&view), ["1.jpg", "2.jpg", "3.jpg"]);

        // Our own ratings don't break it up, not even for a moment.
        edit(&dir.join("2.jpg"), |m| m.rating = 5);
        lib.worker.refresh(dir.join("2.jpg"));
        loop {
            match lib.events.recv_timeout(Duration::from_secs(20)).unwrap() {
                CatalogEvent::View(view) => {
                    assert_eq!(burst(&view).len(), 3);
                    if view.metas[&dir.join("2.jpg")].rating == 5 {
                        break;
                    }
                }
                _ => {}
            }
        }

        // Known right away next time.
        lib.worker.stop.store(true, Atomic::Release);
        lib.worker.rescan();
        while lib.events.recv().is_ok() {}
        let index = Index::load(&lib.dir.join("cache/index.json"));
        let looked_at = index.folders[&dir].iter().filter(|p| p.look.is_some()).count();
        assert_eq!((looked_at, find_bursts(&frames(&index.folders[&dir]))), (4, vec![vec![0, 1, 2]]));
    }

    #[test]
    fn library_lists_subfolders_and_narrows_down_by_tag_and_folder() {
        let mut lib = Lib::new("browse");
        let photos = lib.dir.join("photos");
        edit(&photos.join("2026/a9.jpg"), |m| m.tags = TagSet::new(["Animals/Owl".into()]));
        edit(&photos.join("old/c.jpg"), |m| {
            m.tags = TagSet::new(["animals/Fox".into()]);
            m.rating = 4;
        });
        let (view, _) = lib.show(&Selection::default(), SortKey::Name);
        assert_eq!(Lib::names(&view), ["a9.jpg", "a10.jpg", "b.png", "c.jpg"]);
        assert!(view.unverified.is_empty() && view.unreadable.is_empty());
        assert_eq!(view.metas[&photos.join("old/c.jpg")].rating, 4);
        assert_eq!((node(&view, "photos").count, node(&view, "2026").count), (4, 3));
        assert_eq!((node(&view, "trip").depth, node(&view, "trip").count), (2, 1));
        assert!(node(&view, "2026").has_children && !node(&view, "trip").has_children);

        let mut selection = Selection::default();
        selection.toggle(&Facet::Tag("Animals".into()));
        let (view, _) = lib.show(&selection, SortKey::Name);
        assert_eq!(Lib::names(&view), ["a9.jpg", "c.jpg"]);
        // Counts of the other kinds follow the choice.
        assert_eq!(view.total, 2);
        assert_eq!((node(&view, "photos").count, node(&view, "2026").count), (2, 1));
        selection.toggle(&Facet::Folder(photos.join("old")));
        let (view, _) = lib.show(&selection, SortKey::Name);
        assert_eq!(Lib::names(&view), ["c.jpg"]);
        assert_eq!(view.total, 2, "what 'All photos' would show");
        assert!(!view.nodes.iter().any(|n| n.label == "Owl"));
    }

    #[test]
    fn an_album_shows_images_from_anywhere_and_names_the_missing() {
        let mut lib = Lib::new("album");
        let (photos, outside) = (lib.dir.join("photos"), lib.dir.join("outside"));
        fs::create_dir_all(outside.join("sub")).unwrap();
        for name in ["x.jpg", "y.jpg", "sub/z.jpg"] {
            fs::copy(photos.join("old/c.jpg"), outside.join(name)).unwrap();
        }
        let hidden = photos.join(".thumbs/hidden.jpg");
        let owl = photos.join("2026/a9.jpg");
        edit(&owl, |m| m.tags = TagSet::new(["Owl".into()]));
        let gone = photos.join("2026/gone.jpg");
        lib.album = Some(vec![owl, outside.join("x.jpg"), gone.clone(), hidden]);
        let mut selection = Selection { album: Some("Best".into()), ..Default::default() };
        let (view, _) = lib.show(&selection, SortKey::Name);
        assert_eq!(Lib::names(&view), ["x.jpg", "hidden.jpg", "a9.jpg"]);
        assert_eq!(view.missing, [gone.clone()]);
        assert!(view.unverified.is_empty());
        assert_eq!((view.total, node(&view, "2026").count), (4, 3), "folders replace the album");
        assert_eq!(node(&view, "Owl").count, 1);
        selection.toggle(&Facet::Tag("Owl".into()));
        let (view, _) = lib.show(&selection, SortKey::Name);
        assert_eq!((Lib::names(&view), view.missing), (vec!["a9.jpg".to_string()], vec![gone]));

        // Another image of the same folder joins, and one disappears.
        selection.tags.clear();
        lib.album = Some(vec![outside.join("x.jpg"), outside.join("y.jpg")]);
        let (view, _) = lib.show(&selection, SortKey::Name);
        assert_eq!(Lib::names(&view), ["x.jpg", "y.jpg"]);
        fs::remove_file(outside.join("x.jpg")).unwrap();
        let (view, _) = lib.show(&selection, SortKey::Name);
        assert_eq!((Lib::names(&view), view.missing.len()), (vec!["y.jpg".to_string()], 1));

        selection.toggle(&Facet::Folder(photos.join("old")));
        lib.album = None;
        let (view, _) = lib.show(&selection, SortKey::Name);
        assert_eq!((Lib::names(&view), view.missing.len()), (vec!["c.jpg".to_string()], 0));
        assert_eq!(view.total, 4, "nothing of the album is left in the library");
    }

    #[test]
    fn index_survives_a_restart_and_notices_changes_that_keep_size_and_date() {
        let mut lib = Lib::new("restart");
        let photos = lib.dir.join("photos");
        let path = photos.join("2026/a9.jpg");
        edit(&path, |m| m.rating = 3);
        lib.show(&Selection::default(), SortKey::Name);
        lib.worker.stop.store(true, Atomic::Release);
        lib.worker.rescan();
        std::thread::sleep(Duration::from_millis(200));

        // While the library is closed: a new rating with the old date, a new file, a deleted one.
        let before = fs::metadata(&path).unwrap();
        edit(&path, |m| m.rating = 5);
        let after = fs::metadata(&path).unwrap();
        assert_eq!((before.len(), before.modified().unwrap()), (after.len(), after.modified().unwrap()));
        fs::copy(&path, photos.join("old/new.jpg")).unwrap();
        fs::remove_dir_all(photos.join("2026/trip")).unwrap();

        let index = Index::load(&lib.dir.join("cache/index.json"));
        assert_eq!(index.folders.values().map(Vec::len).sum::<usize>(), 4, "saved on closing");
        (lib.worker, lib.events) = Lib::open(&lib.dir);
        let (view, changed) = lib.show(&Selection::default(), SortKey::Name);
        assert_eq!(Lib::names(&view), ["a9.jpg", "a10.jpg", "c.jpg", "new.jpg"]);
        assert_eq!(view.metas[&path].rating, 5);
        assert_eq!(changed, [path]);
    }

    #[test]
    fn our_own_writes_are_picked_up_without_reporting_them() {
        let mut lib = Lib::new("own");
        let path = lib.dir.join("photos/old/c.jpg");
        lib.show(&Selection::default(), SortKey::Name);
        edit(&path, |m| m.color = ColorLabel::Green);
        lib.worker.refresh(path.clone());
        let (view, changed) = lib.show(&Selection::default(), SortKey::Name);
        assert_eq!(view.metas[&path].color, ColorLabel::Green);
        assert!(changed.is_empty(), "{changed:?}");
        lib.worker.forget(HashSet::from([path.clone()]));
        fs::remove_file(&path).unwrap();
        let (view, _) = lib.show(&Selection::default(), SortKey::Name);
        assert_eq!(view.items.len(), 3);
    }

    #[test]
    fn a_file_replaced_behind_our_back_is_not_as_shown() {
        let mut lib = Lib::new("swap");
        let photos = lib.dir.join("photos").join("2026");
        let (a, b) = (photos.join("a9.jpg"), photos.join("a10.jpg"));
        let (view, _) = lib.show(&Selection::default(), SortKey::Name);
        assert_eq!(view.stamps.len(), 4);
        assert!(is_as_shown(view.items.iter(), &view.stamps));
        // Another program swaps the names of two photos of the same size and date.
        let same_date = fs::metadata(&a).unwrap().modified().unwrap();
        fs::File::options().write(true).open(&b).unwrap().set_modified(same_date).unwrap();
        let (view, _) = lib.show(&Selection::default(), SortKey::Name);
        assert!(is_as_shown(view.items.iter(), &view.stamps));
        let away = photos.join("away.jpg");
        for (from, to) in [(&a, &away), (&b, &a), (&away, &b)] {
            fs::rename(from, to).unwrap();
        }
        assert!(!is_as_shown([&a].into_iter(), &view.stamps));
        assert!(!is_as_shown(view.items.iter(), &view.stamps));
        let others = view.items.iter().filter(|p| **p != a && **p != b);
        assert!(is_as_shown(others, &view.stamps));
        let (view, changed) = lib.show(&Selection::default(), SortKey::Name);
        assert_eq!(changed.len(), 2);
        assert!(is_as_shown(view.items.iter(), &view.stamps));
        // Unknown or gone: nothing to protect.
        fs::remove_file(&a).unwrap();
        assert!(is_as_shown([&a, &away].into_iter(), &view.stamps));
    }

    #[test]
    fn folders_without_photos_are_listed() {
        let mut lib = Lib::new("empty");
        let photos = lib.dir.join("photos");
        fs::create_dir_all(photos.join("2027/january/raw")).unwrap();
        let folders = |view: &LibraryView| -> Vec<(String, usize)> {
            let nodes = view.nodes.iter().filter(|n| matches!(n.facet, Facet::Folder(_)));
            nodes.map(|n| (n.label.clone(), n.count)).collect()
        };
        let listed = |names: &[(&str, usize)]| -> Vec<(String, usize)> {
            names.iter().map(|(name, count)| (name.to_string(), *count)).collect()
        };
        let mut selection = Selection::default();
        let (view, _) = lib.show(&selection, SortKey::Name);
        let with_photos = [("photos", 4), ("2026", 3), ("trip", 1)];
        let all = [&with_photos[..], &[("2027", 0), ("january", 0), ("raw", 0), ("old", 1)]].concat();
        assert_eq!(folders(&view), listed(&all));
        assert_eq!(view.items.len(), 4);

        // Not while looking for something
        selection.toggle(&Facet::Date("1990".into()));
        assert_eq!(folders(&lib.show(&selection, SortKey::Name).0), listed(&[("photos", 0)]));

        // The last photo leaves a folder, another one gets its first, and one disappears.
        selection = Selection::default();
        fs::rename(photos.join("old/c.jpg"), photos.join("2027/january/c.jpg")).unwrap();
        fs::remove_dir(photos.join("2027/january/raw")).unwrap();
        let (view, _) = lib.show(&selection, SortKey::Name);
        let all = [&with_photos[..], &[("2027", 1), ("january", 1), ("old", 0)]].concat();
        assert_eq!(folders(&view), listed(&all));

        // Our own move takes the last photo out.
        let last = photos.join("2027/january/c.jpg");
        fs::remove_file(&last).unwrap();
        lib.worker.forget(HashSet::from([last]));
        let (view, _) = lib.show(&selection, SortKey::Name);
        assert!(folders(&view).contains(&("january".into(), 0)));

        // Known right away the next time, and gone with the folder above.
        fs::remove_dir_all(photos.join("2027")).unwrap();
        let (view, _) = lib.show(&selection, SortKey::Name);
        assert_eq!(folders(&view), listed(&[("photos", 3), ("2026", 3), ("trip", 1), ("old", 0)]));
        lib.worker.stop.store(true, Atomic::Release);
        lib.worker.rescan();
        std::thread::sleep(Duration::from_millis(100));
        let index = Index::load(&lib.dir.join("cache/index.json"));
        assert_eq!(index.empty, BTreeSet::from([photos.clone(), photos.join("old")]));
    }

    #[test]
    fn a_folder_taken_out_disappears_and_comes_back() {
        let mut lib = Lib::new("hide");
        let photos = lib.dir.join("photos");
        let all = LibraryFolders { shown: vec![photos.clone()], ..Default::default() };
        let mut folders = all.clone();
        lib.show(&Selection::default(), SortKey::Name);
        folders.remove(&photos.join("2026"));
        lib.worker.set_folders(folders.clone());
        let (view, _) = lib.show(&Selection::default(), SortKey::Name);
        assert_eq!((Lib::names(&view), view.total), (vec!["c.jpg".to_string()], 1));
        let removed = Facet::Folder(photos.join("2026"));
        assert!(!view.nodes.iter().any(|n| n.facet == removed));
        // One folder inside it is wanted after all, and is found below its parents.
        folders.add(&photos.join("2026/trip"));
        lib.worker.set_folders(folders.clone());
        let (view, _) = lib.show(&Selection::default(), SortKey::Name);
        assert_eq!(Lib::names(&view), ["b.png", "c.jpg"]);
        assert_eq!((node(&view, "2026").count, node(&view, "trip").count), (1, 1));
        // The images of an album are shown wherever they are.
        lib.album = Some(vec![photos.join("2026/a9.jpg")]);
        let album = Selection { album: Some("Best".into()), ..Default::default() };
        assert_eq!(Lib::names(&lib.show(&album, SortKey::Name).0), ["a9.jpg"]);
        lib.album = None;
        lib.worker.set_folders(all);
        let (view, changed) = lib.show(&Selection::default(), SortKey::Name);
        assert_eq!((view.items.len(), changed.len()), (4, 0));
        assert!(view.unverified.is_empty());

        folders.remove(&photos.join("2026"));
        lib.worker.set_folders(folders);
        lib.show(&Selection::default(), SortKey::Name);
        lib.worker.stop.store(true, Atomic::Release);
        lib.worker.rescan();
        std::thread::sleep(Duration::from_millis(200));
        let index = Index::load(&lib.dir.join("cache/index.json"));
        assert_eq!(index.folders.into_keys().collect::<Vec<_>>(), [photos.join("old")]);
    }

    impl Lib {
        /// Folders reported as moved by a complete pass, relative to `photos`.
        fn moved(&mut self) -> Vec<(String, String)> {
            let photos = self.dir.join("photos");
            let name = |p: &Path| p.strip_prefix(&photos).unwrap().to_string_lossy().replace('\\', "/");
            self.worker.rescan();
            let mut out = Vec::new();
            let mut finished = false;
            while let Ok(event) =
                self.events.recv_timeout(Duration::from_millis(if finished { 150 } else { 20_000 }))
            {
                match event {
                    CatalogEvent::Progress(p) => finished = p.is_none(),
                    CatalogEvent::Moved(moves) => out.extend(moves.iter().map(|(a, b)| (name(a), name(b)))),
                    _ => {}
                }
            }
            out.sort();
            out
        }

        fn rename(&self, from: &str, to: &str) {
            let photos = self.dir.join("photos");
            let to = photos.join(to);
            fs::create_dir_all(to.parent().unwrap()).unwrap();
            fs::rename(photos.join(from), to).unwrap();
        }

        fn reopen(&mut self) {
            self.worker.stop.store(true, Atomic::Release);
            self.worker.rescan();
            // Until the thread has saved the index and ended.
            while self.events.recv_timeout(Duration::from_secs(20)).is_ok() {}
            (self.worker, self.events) = Self::open(&self.dir);
        }
    }

    fn pairs(of: &[(&str, &str)]) -> Vec<(String, String)> {
        of.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
    }

    #[test]
    fn moved_and_renamed_folders_are_recognised() {
        let mut lib = Lib::new("moved");
        assert_eq!(lib.moved(), [], "all folders are new");
        lib.rename("2026", "2026 Trips");
        assert_eq!(lib.moved(), pairs(&[("2026", "2026 Trips")]), "one move, not one per folder");
        assert_eq!(lib.moved(), [], "reported only once");

        // While the library is closed, and to a place that has other photos
        lib.reopen();
        lib.rename("2026 Trips/trip", "old/trip");
        assert_eq!(lib.moved(), pairs(&[("2026 Trips/trip", "old/trip")]));

        // Into a new folder without photos of its own, whose name changes later
        lib.rename("old/trip", "all/2026/trip");
        assert_eq!(lib.moved(), pairs(&[("old/trip", "all/2026/trip")]));
        lib.rename("all", "everything");
        assert_eq!(lib.moved(), pairs(&[("all", "everything")]));
        lib.rename("everything", "Everything");
        if cfg!(windows) {
            assert_eq!(lib.moved(), pairs(&[("everything", "Everything")]));
        }
    }

    #[test]
    fn unclear_moves_are_not_guessed() {
        let mut lib = Lib::new("unclear");
        let photos = lib.dir.join("photos");
        lib.moved();
        // Two copies: either could be the one.
        fs::create_dir_all(photos.join("x/one")).unwrap();
        fs::create_dir_all(photos.join("x/two")).unwrap();
        let file = photos.join("old/c.jpg");
        let modified = fs::metadata(&file).unwrap().modified().unwrap();
        for copy in ["x/one/c.jpg", "x/two/c.jpg"] {
            fs::copy(&file, photos.join(copy)).unwrap();
            let copy = fs::OpenOptions::new().write(true).open(photos.join(copy)).unwrap();
            copy.set_modified(modified).unwrap();
        }
        fs::remove_dir_all(photos.join("old")).unwrap();
        assert_eq!(lib.moved(), []);
        // Another photo of the same name
        fs::remove_dir_all(photos.join("2026/trip")).unwrap();
        fs::create_dir_all(photos.join("trip")).unwrap();
        image::RgbImage::new(9, 9).save(photos.join("trip/b.png")).unwrap();
        assert_eq!(lib.moved(), []);
        // Only one of many photos went there.
        for i in 0..4 {
            image::RgbImage::new(20 + i, 9).save(photos.join(format!("x/one/{i}.png"))).unwrap();
        }
        lib.moved();
        fs::create_dir_all(photos.join("best")).unwrap();
        fs::rename(photos.join("x/one/0.png"), photos.join("best/0.png")).unwrap();
        fs::remove_dir_all(photos.join("x/one")).unwrap();
        assert_eq!(lib.moved(), []);
    }

    #[test]
    fn a_move_is_recognised_even_if_the_library_closes_in_between() {
        let lib = Lib::new("halfway");
        let photos = lib.dir.join("photos");
        let library = LibraryFolders { shown: vec![photos.clone()], ..Default::default() };
        let photo = Photo {
            name: "a.jpg".into(),
            stamps: [Stamp(5, 6, 7), Stamp::default(), Stamp::default()],
            taken: String::new(),
            shot: Shot::default(),
            meta: None,
            look: None,
            dims: None,
        };
        let (a, b) = (photos.join("a"), photos.join("b"));
        let disappear = |index: &mut Index| {
            index.gone.insert(a.clone(), Gone { photos: vec![photo.clone()], waited: false });
        };
        let appear = |index: &mut Index| {
            index.folders.insert(b.clone(), vec![photo.clone()]);
            index.fresh.insert(b.clone(), false);
        };
        // The folder is moved during a pass, which only sees one half of it, and the library is
        // closed before the next one.
        let halves: [&dyn Fn(&mut Index); 2] = [&disappear, &appear];
        for (first, second) in [(0, 1), (1, 0)] {
            let mut index = Index { version: INDEX_VERSION, ..Default::default() };
            halves[first](&mut index);
            assert!(index.take_moved_folders(&library).is_empty());
            let file = lib.dir.join("halfway.json");
            index.save(&file).unwrap();
            let mut index = Index::load(&file);
            halves[second](&mut index);
            assert_eq!(index.take_moved_folders(&library), [(a.clone(), b.clone())]);
            assert!(index.gone.is_empty() && index.fresh.is_empty());
        }
        // Much later, it is another folder.
        let mut index = Index { version: INDEX_VERSION, ..Default::default() };
        disappear(&mut index);
        assert!(index.take_moved_folders(&library).is_empty());
        assert!(index.take_moved_folders(&library).is_empty());
        appear(&mut index);
        assert!(index.take_moved_folders(&library).is_empty());
    }

    #[test]
    fn a_missing_library_folder_is_only_replaced_by_one_with_its_photos() {
        let mut lib = Lib::new("locate");
        let (photos, away) = (lib.dir.join("photos"), lib.dir.join("away/pictures"));
        lib.show(&Selection::default(), SortKey::Name);
        fs::create_dir_all(away.parent().unwrap()).unwrap();
        fs::rename(&photos, &away).unwrap();
        lib.show(&Selection::default(), SortKey::Name);
        let answer = |to: &Path| {
            lib.worker.locate(photos.clone(), to.to_path_buf());
            loop {
                match lib.events.recv_timeout(Duration::from_secs(20)).unwrap() {
                    CatalogEvent::Moved(moves) => return Some(moves),
                    CatalogEvent::NotLocated { .. } => return None,
                    _ => {}
                }
            }
        };
        assert_eq!(answer(&lib.dir.join("cache")), None);
        assert_eq!(answer(&away.join("2026")), None);
        assert_eq!(answer(&away), Some(vec![(photos.clone(), away.clone())]));
        lib.worker.set_folders(LibraryFolders { shown: vec![away.clone()], ..Default::default() });
        let (view, changed) = lib.show(&Selection::default(), SortKey::Name);
        assert_eq!((view.items.len(), changed.len()), (4, 0));
        assert!(!node(&view, "pictures").offline);
    }

    #[test]
    fn an_unplugged_folder_is_hidden_but_not_forgotten() {
        let mut lib = Lib::new("offline");
        let (photos, away) = (lib.dir.join("photos"), lib.dir.join("away"));
        lib.show(&Selection::default(), SortKey::Name);
        fs::rename(&photos, &away).unwrap();
        let (view, _) = lib.show(&Selection::default(), SortKey::Name);
        assert!(view.items.is_empty() && node(&view, "photos").offline);
        fs::rename(&away, &photos).unwrap();
        let (view, changed) = lib.show(&Selection::default(), SortKey::Name);
        assert_eq!((view.items.len(), changed.len()), (4, 0));
    }

    #[test]
    fn dates_and_sizes_sort_and_group() {
        let photo = |name: &str, taken: &str, camera: &str, size: u64| Photo {
            name: name.into(),
            stamps: [Stamp(size, 0, 0), Stamp::default(), Stamp::default()],
            taken: taken.into(),
            shot: Shot {
                camera: camera.into(),
                lens: format!("{} mm", size * 20),
                iso: 100 * size as u32,
                aperture: 28,
                shutter: 4000,
                focal_length: 20 * size as u32,
            },
            meta: Some(ImageRatingMeta::default()),
            look: None,
            dims: None,
        };
        let root = PathBuf::from("root");
        let folders = LibraryFolders { shown: vec![root.clone()], ..Default::default() };
        let index = Index {
            version: INDEX_VERSION,
            gone: BTreeMap::new(),
            fresh: BTreeMap::new(),
            empty: BTreeSet::new(),
            folders: BTreeMap::from([(
                root.clone(),
                vec![
                    photo("a", "2026/05/02 10:00:00", "X100V", 3),
                    photo("b", "2025/12/31 23:59:59", "X100V", 2),
                    photo("c", "2026/05/01 08:00:00", "", 1),
                ],
            )]),
        };
        let view = |selection: &Selection, key| {
            let order = SortOrder { key, descending: false };
            let query = Query { id: 0, selection: selection.clone(), album: None, order, bursts: false };
            build_view(&index, &folders, &HashSet::new(), &HashMap::new(), &query)
        };
        let all = view(&Selection::default(), SortKey::DateTaken);
        assert_eq!(Lib::names(&all), ["b", "c", "a"]);
        let dates: Vec<_> = all
            .nodes
            .iter()
            .filter(|n| matches!(n.facet, Facet::Date(_)))
            .map(|n| (n.label.as_str(), n.count))
            .collect();
        assert_eq!(
            dates,
            [("2026", 2), ("May", 2), ("2", 1), ("1", 1), ("2025", 1), ("December", 1), ("31", 1)]
        );
        let mut selection = Selection::default();
        selection.toggle(&Facet::Date("2026".into()));
        let year = view(&selection, SortKey::Size);
        assert_eq!(Lib::names(&year), ["c", "a"]);
        assert_eq!(node(&year, "X100V").count, 1);
        assert_eq!(node(&year, "2025").count, 1, "other years stay selectable");
        assert!(year.days.is_empty() && all.days[&short_hash(root.join("b"))] == 20251231);
        // Several of one kind add up; a month replaces the year it is in.
        selection.toggle(&Facet::Date("2025/12".into()));
        assert_eq!(Lib::names(&view(&selection, SortKey::Size)), ["c", "b", "a"]);
        selection.toggle(&Facet::Date("2025".into()));
        selection.toggle(&Facet::Date("2026/05/01".into()));
        assert_eq!(selection.dates, ["2025", "2026/05/01"]);
        assert_eq!(Lib::names(&view(&selection, SortKey::Size)), ["c", "b"]);
        selection.toggle(&Facet::Camera("X100V".into()));
        assert_eq!(Lib::names(&view(&selection, SortKey::Size)), ["b"]);
        assert_eq!(node(&view(&selection, SortKey::Size), "May").count, 1);

        // ISO 300, 200 and 100, focal length 60, 40 and 20 mm for a, b and c.
        let named = |view: &LibraryView, label: &str| node(view, label).facet.clone();
        let mut selection = Selection::default();
        selection.toggle(&named(&all, "ISO up to 200"));
        assert!(selection.is_narrowed());
        let low = view(&selection, SortKey::Name);
        assert_eq!(Lib::names(&low), ["b", "c"]);
        let count = |view: &LibraryView, label: &str| node(view, label).count;
        assert_eq!((count(&low, "ISO 201 – 800"), count(&low, "f/1.9 – f/2.8")), (1, 2));
        assert_eq!((count(&low, "36 – 70 mm"), low.total), (1, 2));
        assert!(!low.nodes.iter().any(|n| n.label == "60 mm"), "no such lens at a low ISO");
        selection.toggle(&named(&all, "36 – 70 mm"));
        assert_eq!(Lib::names(&view(&selection, SortKey::Name)), ["b"], "settings narrow down");
        selection.toggle(&named(&all, "ISO 201 – 800"));
        assert_eq!(Lib::names(&view(&selection, SortKey::Name)), ["a", "b"], "ranges add up");
        selection.toggle(&named(&all, "20 mm"));
        let none = view(&selection, SortKey::Name);
        assert!(none.items.is_empty());
        assert_eq!((count(&none, "20 mm"), count(&none, "40 mm")), (0, 1), "can be taken back");
    }

    #[test]
    fn overlapping_folders_are_counted_once() {
        let roots = ["/p/a/b", "/p/a", "/p/ab"].map(PathBuf::from);
        assert_eq!(top_level(&roots), ["/p/a", "/p/ab"].map(PathBuf::from));
    }

    #[test]
    fn exclusions_always_win_and_the_unknown_stays_hidden() {
        let photo = |name: &str, taken: &str, lens: &str, tags: Option<&[&str]>| Photo {
            name: name.into(),
            stamps: [Stamp(1, 0, 0), Stamp::default(), Stamp::default()],
            taken: format!("{taken} 10:00:00"),
            shot: Shot { lens: lens.into(), ..Default::default() },
            meta: tags.map(|tags| ImageRatingMeta {
                tags: TagSet::new(tags.iter().map(|t| t.to_string())),
                ..Default::default()
            }),
            look: None,
            dims: None,
        };
        let root = PathBuf::from("root");
        let folders = LibraryFolders { shown: vec![root.clone()], ..Default::default() };
        let photos = vec![
            photo("a", "2025/07/01", "50 mm", Some(&["Berlin", "Family/Anna"])),
            photo("b", "2025/08/01", "35 mm", Some(&["Berlin"])),
            photo("c", "2024/08/01", "", Some(&["Family"])),
            photo("d", "2025/08/02", "50 mm", Some(&[])),
            photo("e", "2025/08/03", "", None),
        ];
        let index = Index { version: INDEX_VERSION, folders: BTreeMap::from([(root, photos)]), ..Default::default() };
        let view = |selection: &Selection| {
            let order = SortOrder { key: SortKey::Name, descending: false };
            let query = Query { id: 0, selection: selection.clone(), album: None, order, bursts: false };
            build_view(&index, &folders, &HashSet::new(), &HashMap::new(), &query)
        };
        let facet = |name: &str| match name.trim_start_matches('-') {
            date if date.starts_with("20") => Facet::Date(date.into()),
            lens if lens.ends_with("mm") => Facet::Lens(lens.into()),
            "Untagged" => Facet::Tag(UNTAGGED.into()),
            tag => Facet::Tag(tag.into()),
        };
        // Clicked one after the other; `-` excludes, `&` asks for all tags.
        let choose = |clicks: &[&str]| {
            let mut selection = Selection::default();
            for click in clicks {
                match *click {
                    "&" => selection.all_tags = true,
                    name if name.starts_with('-') => selection.exclude(&facet(name)),
                    name => selection.toggle(&facet(name)),
                }
            }
            selection
        };
        let cases: [(&[&str], &str); 20] = [
            (&["Berlin", "-Family"], "b"),
            (&["-Family", "Berlin"], "b"),
            (&["-Family"], "bd"),
            (&["Untagged"], "d"),
            (&["-Untagged"], "abc"),
            (&["Berlin", "Untagged"], "abd"),
            (&["Berlin", "Family"], "abc"),
            (&["Berlin", "Family", "&"], "a"),
            (&["-2024"], "abde"),
            (&["2025", "-2025/08"], "a"),
            (&["-2025/08", "2025"], "a"),
            // What is excluded as a whole can't be included in part, so the last click counts.
            (&["-2025", "2025/08"], "bde"),
            (&["2025/08", "-2025"], "c"),
            (&["Family/Anna", "-Family"], "bd"),
            // No lens isn't this lens, but a file that can't be read may have been taken with it.
            (&["-50 mm"], "bc"),
            (&["-50 mm", "-Family"], "b"),
            // Any click takes an exclusion back.
            (&["-Family", "Family"], "abcde"),
            (&["-Family", "-Family"], "abcde"),
            (&["Family", "-family"], "bd"),
            (&["Berlin", "Family", "&", "Family", "Untagged"], "abd"),
        ];
        for (clicks, shown) in cases {
            assert_eq!(Lib::names(&view(&choose(clicks))).concat(), shown, "{clicks:?}");
        }
        assert!(choose(&["-2024"]).needs_metadata(), "files are checked before they are deleted");

        let count = |view: &LibraryView, name: &str| {
            view.nodes.iter().find(|n| n.facet == facet(name)).map(|n| n.count)
        };
        let of = |clicks: &[&str], names: &[&str]| {
            let view = view(&choose(clicks));
            names.iter().map(|n| count(&view, n)).collect::<Vec<_>>()
        };
        assert_eq!(of(&[], &["Untagged", "Berlin", "Family", "2025"]), [Some(1), Some(2), Some(2), Some(4)]);
        // It keeps its own number, the others are without it.
        assert_eq!(of(&["-Family"], &["Family", "Berlin", "Untagged"]), [Some(2), Some(1), Some(1)]);
        assert_eq!(of(&["-2025/08"], &["2025", "2025/08", "2025/08/02"]), [Some(1), Some(3), Some(1)]);
        assert_eq!(of(&["Berlin", "Family", "&"], &["Berlin", "Family/Anna", "Untagged"]), [Some(1), Some(1), None]);
        assert_eq!((view(&choose(&["-Family"])).unknown, view(&choose(&["-2024"])).unknown), (1, 0));
        let nodes = view(&choose(&["Berlin"])).nodes;
        assert_eq!(nodes.iter().find(|n| matches!(n.facet, Facet::Tag(_))).unwrap().label, "Untagged");
        assert!(view(&choose(&[])).all_tags.iter().all(|n| n.label != "Untagged"));
    }

    #[test]
    fn old_index_backfills_dimensions_and_summarizes() {
        let mut lib = Lib::new("dims_backfill");
        let (view, _) = lib.show(&Selection::default(), SortKey::Name);
        assert_eq!(view.items.len(), 4);
        // Save and strip `"w"` to simulate a pre-Step-2 index (same INDEX_VERSION).
        lib.worker.stop.store(true, Atomic::Release);
        lib.worker.rescan();
        std::thread::sleep(Duration::from_millis(80));
        let index_path = lib.dir.join("cache/index.json");
        let mut idx = Index::load(&index_path);
        for photos in idx.folders.values_mut() {
            for p in photos {
                assert_eq!(p.dims, Some((8, 8)));
                p.dims = None;
            }
        }
        idx.save(&index_path).unwrap();

        // Reopen: existing photos remain usable and dims backfill in the background.
        let (worker, events) = Lib::open(&lib.dir);
        let dir = lib.dir.join("photos/2026");
        let paths = vec![dir.join("a9.jpg"), dir.join("a10.jpg")];
        let start = Instant::now();
        let mut got_dims = false;
        while start.elapsed() < Duration::from_secs(10) {
            worker.summarize(99, paths.clone());
            if let Ok(CatalogEvent::Details(reply)) = events.recv_timeout(Duration::from_millis(200))
                && reply.id == 99
                && reply.summary.dims == Some(crate::core::properties::DimsSum::Single(8, 8))
            {
                assert_eq!(reply.summary.count, 2);
                got_dims = true;
                break;
            }
        }
        assert!(got_dims, "background dimension backfill should populate summarize reply");
        worker.stop.store(true, Atomic::Release);
        worker.rescan();
    }
}

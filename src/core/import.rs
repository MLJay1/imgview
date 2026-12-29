//! Copies photos from a memory card into the library, into folders named by their capture date.
//!
//! The card is only read. Photos that are in the library already are left out, which is decided by
//! what is in the files and never by their names alone; if in doubt, a photo is imported. Every
//! copy is read back from the disk before it gets its name, and RAW, JPEG and sidecar of a picture
//! arrive together or not at all.

use crate::core::app::AppCore;
use crate::core::catalog::KnownPhoto;
use crate::core::config::Action;
use crate::core::decode::is_supported_extension;
use crate::core::video::{is_media, is_video};
use crate::core::library::next_id;
use crate::core::metadata::TMP_MARKER;
use crate::core::overview::{base_len, fold_name, FileOp, FileOpKind};
use crate::core::paint::{Ink, Panel, Shape, TextStyle};
use crate::core::popup::{PopupOutcome, TaskMessage, TaskSender};
use crate::core::rename::{check_name, expand, explain, file_label, parse_pattern, rename_picture, Part, Picture};
use crate::core::ui::{truncate_middle, DipRect, SearchBarState, TextKey, TOOLBAR_HEIGHT_DIP};
use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::hash::Hasher;
use std::io::{self, ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

pub const DEFAULT_IMPORT_PATTERN: &str = "{YYYY}/{YYYY}-{MM}-{DD}";
/// Ways to sort photos into folders that many people use.
const PRESETS: [&str; 9] = [
    DEFAULT_IMPORT_PATTERN,
    "{YYYY}/{MM}/{DD}",
    "{YYYY}/{MM}",
    "{YYYY}/{MM} {Month}",
    "{YYYY}/{YYYY}-{MM}-{DD}/{Camera}",
    "{Camera}/{YYYY}/{YYYY}-{MM}-{DD}",
    "{YYYY}-{MM}-{DD}",
    "{YYYY}",
    "",
];
const COPIERS: usize = 2;
const READERS: usize = 4;
const BLOCK: usize = 1 << 20;
/// How much of a file is compared in each place.
const PIECE: u64 = 64 * 1024;
const PROGRESS_EVERY: Duration = Duration::from_millis(500);
/// Left free on the drive, for the library and other programs.
const SPARE_SPACE: u64 = 64 << 20;
const CARD_W: f32 = 580.0;
const ROW_H: f32 = 28.0;
const PRESET_H: f32 = 26.0;
const MAX_ROWS: usize = 3;
const MAX_ERRORS: usize = 8;

/// What cameras store for themselves.
const HOUSEKEEPING: [&str; 16] = [
    "thm", "lrv", "ctg", "ind", "dat", "db", "bin", "bdm", "cpi", "mpl", "xml", "bdmv", "inp",
    "int", "tbl", "sav",
];

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

fn count(n: usize, one: &str) -> String {
    format!("{n} {one}{}", if n == 1 { "" } else { "s" })
}

fn size_text(bytes: u64) -> String {
    let mb = bytes as f64 / (1024.0 * 1024.0);
    if mb >= 1024.0 { format!("{:.1} GB", mb / 1024.0) } else { format!("{:.0} MB", mb.ceil()) }
}

fn has_extension(name: &Path, extension: &str) -> bool {
    name.extension().is_some_and(|e| e.eq_ignore_ascii_case(extension))
}

fn is_xmp(name: &Path) -> bool {
    has_extension(name, "xmp")
}

/// Calls `work` for every item on a few threads, until `stop` is set.
fn in_parallel<T: Send>(threads: usize, items: &mut [T], stop: &AtomicBool, work: impl Fn(&mut T) + Sync) {
    let queue = Mutex::new(items.iter_mut());
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                while !stop.load(Ordering::Relaxed) {
                    let Some(item) = lock(&queue).next() else { break };
                    work(item);
                }
            });
        }
    });
}

// ============================================================================
// What is on the card
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Card {
    path: PathBuf,
    label: String,
}

/// Drives that have a folder for photos the way cameras create it. Blocking.
#[cfg(windows)]
fn find_cards() -> Vec<Card> {
    use windows::core::HSTRING;
    use windows::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW};
    use windows::Win32::System::Diagnostics::Debug::{SetThreadErrorMode, SEM_FAILCRITICALERRORS};
    // Some card readers appear as fixed drives.
    const REMOVABLE_OR_FIXED: [u32; 2] = [2, 3];
    // SAFETY: only affects this thread, which would otherwise ask for a card in empty readers.
    let drives = unsafe {
        let _ = SetThreadErrorMode(SEM_FAILCRITICALERRORS, None);
        GetLogicalDrives()
    };
    let letters = (0..26u8).filter(|i| drives & (1 << i) != 0).map(|i| char::from(b'A' + i));
    let mut cards = Vec::new();
    for letter in letters {
        let root = format!("{letter}:\\");
        let wide = HSTRING::from(root.as_str());
        // SAFETY: the string is NUL-terminated and outlives the calls.
        let is_drive = REMOVABLE_OR_FIXED.contains(&unsafe { GetDriveTypeW(&wide) });
        if !is_drive || !Path::new(&root).join("DCIM").is_dir() {
            continue;
        }
        let mut name = [0u16; 64];
        // SAFETY: as above, and `name` is writable.
        let named =
            unsafe { GetVolumeInformationW(&wide, Some(&mut name), None, None, None, None) }.is_ok();
        let len = name.iter().position(|c| *c == 0).unwrap_or(0);
        let label = match String::from_utf16_lossy(&name[..len]) {
            name if named && !name.trim().is_empty() => format!("{} ({letter}:)", name.trim()),
            _ => format!("Memory card ({letter}:)"),
        };
        cards.push(Card { path: root.into(), label });
    }
    cards
}

#[cfg(not(windows))]
fn find_cards() -> Vec<Card> {
    let user = std::env::var("USER").unwrap_or_default();
    let places = [format!("/run/media/{user}"), format!("/media/{user}"), "/mnt".to_string()];
    let mounted = places.iter().flat_map(|p| fs::read_dir(p).into_iter().flatten().flatten());
    let cards = mounted.map(|e| e.path()).filter(|p| p.join("DCIM").is_dir());
    let mut cards: Vec<Card> = cards.map(|p| Card { label: file_label(&p), path: p }).collect();
    cards.sort_by(|a, b| a.path.cmp(&b.path));
    cards
}

#[derive(Debug, Default)]
struct CardPicture {
    picture: Picture,
    size: u64,
    /// The library has it.
    is_known: bool,
}

#[derive(Debug, Default)]
pub struct CardScan {
    pictures: Vec<CardPicture>,
    videos: usize,
    /// Files that are neither photos nor something the camera only keeps for itself.
    others: usize,
    /// Folders or files that can't be read.
    unread: usize,
}

impl CardScan {
    fn new_pictures(&self) -> impl Iterator<Item = &CardPicture> {
        self.pictures.iter().filter(|p| !p.is_known)
    }

    /// "12 new photos and 3 videos"
    fn new_text(&self, kind: &str) -> String {
        let total = self.new_pictures().count();
        let videos = self.new_pictures().filter(|p| p.picture.is_video()).count();
        match (total - videos, videos) {
            (photos, 0) => count(photos, &format!("{kind}photo")),
            (0, videos) => count(videos, &format!("{kind}video")),
            (photos, videos) => format!("{} and {}", count(photos, &format!("{kind}photo")), count(videos, "video")),
        }
    }

    /// What stays on the card although the user may expect otherwise.
    fn left_out(&self) -> Option<String> {
        let mut parts = Vec::new();
        if self.videos > 0 {
            parts.push(count(self.videos, "video"));
        }
        if self.others > 0 {
            parts.push(count(self.others, "other file"));
        }
        if self.unread > 0 {
            parts.push(format!("{} that can't be read", count(self.unread, "folder")));
        }
        (!parts.is_empty()).then(|| format!("Not imported: {}", parts.join(", ")))
    }
}

/// Lists the photos below `root`; if it is a memory card, those in its folder for photos. Many
/// cameras keep their videos somewhere else on the card, so these are taken from everywhere.
fn list_card(root: &Path, with_videos: bool, stop: &AtomicBool) -> CardScan {
    let photos = Some(root.join("DCIM")).filter(|d| d.is_dir()).unwrap_or(root.to_path_buf());
    let mut scan = CardScan::default();
    let mut found: HashMap<(PathBuf, String), CardPicture> = HashMap::new();
    let mut folders = vec![root.to_path_buf()];
    while let Some(folder) = folders.pop() {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let Ok(entries) = fs::read_dir(&folder) else {
            scan.unread += 1;
            continue;
        };
        for entry in entries {
            // Listing the rest may work, but nobody knows what is missing.
            let Ok(entry) = entry else {
                scan.unread += 1;
                break;
            };
            let name = entry.file_name();
            let is_hidden = name.to_string_lossy().starts_with(['.', '$']);
            let Ok(kind) = entry.file_type() else { continue };
            if is_hidden || name == "System Volume Information" {
                continue;
            }
            if kind.is_dir() {
                folders.push(entry.path());
            }
            if !kind.is_file() {
                continue;
            }
            let name = Path::new(&name);
            let is_photo = folder.starts_with(&photos) && is_supported_extension(name);
            // Sidecars without an image or video are sorted out below.
            if is_photo || is_xmp(name) || (with_videos && is_video(name)) {
                let mut base = fold_name(name.as_os_str());
                base.truncate(base_len(Path::new(&base)));
                let picture = found.entry((folder.clone(), base)).or_default();
                picture.picture.files.push(entry.path());
                picture.size += entry.metadata().map_or(0, |m| m.len());
            } else if is_video(name) {
                scan.videos += 1;
            } else if folder.starts_with(&photos)
                && !HOUSEKEEPING.iter().any(|e| has_extension(name, e))
            {
                scan.others += 1;
            }
        }
    }
    for (_, mut picture) in found {
        let files = &mut picture.picture.files;
        files.sort_by_key(|f| (is_xmp(f), is_video(f), f.clone()));
        if let Some(first) = files.first().filter(|f| is_xmp(f)) {
            scan.others += if first.starts_with(&photos) { files.len() } else { 0 };
        } else {
            scan.pictures.push(picture);
        }
    }
    scan
}

pub(crate) fn is_online_only(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // Offline, recall on open, recall on data access: reading it would download it.
        meta.file_attributes() & (0x1000 | 0x4_0000 | 0x40_0000) != 0
    }
    #[cfg(not(windows))]
    {
        let _ = meta;
        false
    }
}

/// Whether both files are the same shot. Compares samples from all over the files. The
/// beginning of a JPEG may differ, because that is where ratings and tags are written to.
fn is_same_photo(card: &Path, other: &Path) -> bool {
    let compare = || -> io::Result<bool> {
        let other_meta = fs::metadata(other)?;
        if is_online_only(&other_meta) {
            return Ok(false);
        }
        let (mut a, mut b) = (File::open(card)?, File::open(other)?);
        let (a_len, b_len) = (a.metadata()?.len(), other_meta.len());
        let is_jpeg = |p| has_extension(p, "jpg") || has_extension(p, "jpeg");
        let short = a_len.min(b_len);
        let may_differ = is_jpeg(card) && is_jpeg(other) && short > PIECE;
        if short == 0 || (a_len != b_len && !may_differ) {
            return Ok(false);
        }
        let (mut a_buf, mut b_buf) = (vec![0; PIECE as usize], vec![0; PIECE as usize]);
        let mut same_at = |a_at: u64, b_at: u64, len: u64| -> io::Result<bool> {
            let (a_buf, b_buf) = (&mut a_buf[..len as usize], &mut b_buf[..len as usize]);
            a.seek(SeekFrom::Start(a_at))?;
            b.seek(SeekFrom::Start(b_at))?;
            a.read_exact(a_buf)?;
            b.read_exact(b_buf)?;
            Ok(a_buf == b_buf)
        };
        let len = PIECE.min(short);
        // Counted from the end, where they line up even if the beginning has grown.
        let span = (short * 3 / 4).saturating_sub(len);
        for i in 0..=8 {
            let back = len + span * i / 8;
            if !same_at(a_len - back, b_len - back, len)? {
                return Ok(false);
            }
        }
        Ok(may_differ || same_at(0, 0, len)?)
    };
    compare().unwrap_or(false)
}

/// Marks the pictures whose images are all in the library.
fn mark_known(pictures: &mut [CardPicture], library: &[KnownPhoto], stop: &AtomicBool) {
    let mut by_size: HashMap<u64, Vec<&Path>> = HashMap::new();
    let mut by_date: HashMap<&str, Vec<&Path>> = HashMap::new();
    for photo in library {
        by_size.entry(photo.size).or_default().push(&photo.path);
        by_date.entry(&photo.taken).or_default().push(&photo.path);
    }
    in_parallel(READERS, pictures, stop, |picture| {
        let taken = picture.picture.taken.as_str();
        let mut images = picture.picture.files.iter().filter(|f| !is_xmp(f));
        picture.is_known = images.all(|image| {
            let size = fs::metadata(image).map_or(0, |m| m.len());
            // A rated JPEG has another size.
            let candidates = by_size.get(&size).into_iter().chain(by_date.get(taken)).flatten();
            candidates.into_iter().any(|path| is_same_photo(image, path))
        });
    });
}

#[derive(Debug)]
pub enum ImportMessage {
    Cards(Vec<Card>),
    Working { id: u64, text: String },
    Ready { id: u64, scan: CardScan },
    Failed { id: u64, text: String },
    Copied { done: usize, total: usize },
}

/// Reads the card and compares it with the library. Blocking.
fn scan_card(id: u64, root: &Path, with_videos: bool, library: &Receiver<Vec<KnownPhoto>>, stop: &AtomicBool, send: &TaskSender) {
    let send = |message| send(TaskMessage::Import(message));
    let mut scan = list_card(root, with_videos, stop);
    if scan.pictures.is_empty() && !root.is_dir() {
        return send(ImportMessage::Failed { id, text: "This folder can't be read".into() });
    }
    let total = scan.pictures.len();
    let progress = Mutex::new((0, Instant::now()));
    in_parallel(READERS, &mut scan.pictures, stop, |picture| {
        picture.picture.read_capture_info();
        let mut progress = lock(&progress);
        progress.0 += 1;
        if progress.1.elapsed() >= PROGRESS_EVERY {
            progress.1 = Instant::now();
            let text = format!("Reading the capture dates… {} of {total}", progress.0);
            send(ImportMessage::Working { id, text });
        }
    });
    scan.pictures.sort_by(|a, b| {
        let key = |p: &CardPicture| (p.picture.taken.clone(), p.picture.files[0].clone());
        key(a).cmp(&key(b))
    });
    send(ImportMessage::Working { id, text: "Comparing with the library…".into() });
    let known = loop {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        // Answers once all of its folders have been looked at.
        match library.recv_timeout(Duration::from_millis(200)) {
            Ok(known) => break known,
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                return send(ImportMessage::Failed { id, text: "The library was closed".into() });
            }
        }
    };
    mark_known(&mut scan.pictures, &known, stop);
    if !stop.load(Ordering::Relaxed) {
        send(ImportMessage::Ready { id, scan });
    }
}

// ============================================================================
// Copying
// ============================================================================

/// One pattern for each level of folders.
fn parse_folders(pattern: &str) -> Result<Vec<Vec<Part>>, String> {
    let levels = pattern.split(['/', '\\']).map(str::trim).filter(|level| !level.is_empty());
    let parse = |level| {
        let parts = parse_pattern(level)?;
        if parts.iter().any(|p| matches!(p, Part::Seq(..) | Part::Orig)) {
            return Err("{Seq} and {Orig} are only for file names".to_string());
        }
        Ok(parts)
    };
    levels.map(parse).collect()
}

fn folder_for(levels: &[Vec<Part>], picture: &Picture) -> Result<PathBuf, String> {
    let mut folder = PathBuf::new();
    for level in levels {
        let name = expand(level, picture, 0);
        check_name(&name)?;
        folder.push(name);
    }
    Ok(folder)
}

#[cfg(windows)]
fn free_space(folder: &Path) -> Option<u64> {
    use windows::core::HSTRING;
    use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let mut free = 0u64;
    // SAFETY: the string is NUL-terminated, and `free` outlives the call.
    unsafe { GetDiskFreeSpaceExW(&HSTRING::from(folder.as_os_str()), Some(&mut free), None, None) }.ok()?;
    Some(free)
}

#[cfg(not(windows))]
fn free_space(folder: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(folder.as_os_str().as_bytes()).ok()?;
    // SAFETY: the path is NUL-terminated, and a zeroed `statvfs` is valid.
    unsafe {
        let mut stat: libc::statvfs = std::mem::zeroed();
        (libc::statvfs(path.as_ptr(), &mut stat) == 0)
            .then(|| (stat.f_bavail as u64).saturating_mul(stat.f_frsize as u64))
    }
}

/// Fills `buf` as far as the file reaches, so that both passes hash the same blocks.
fn read_block(file: &mut File, buf: &mut [u8]) -> io::Result<usize> {
    let mut len = 0;
    while len < buf.len() {
        match file.read(&mut buf[len..]) {
            Ok(0) => break,
            Ok(n) => len += n,
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(len)
}

/// Length and hash of what is on the disk, not of what the system still remembers of it.
#[cfg(windows)]
fn hash_from_disk(path: &Path) -> io::Result<(u64, u64)> {
    use std::os::windows::fs::OpenOptionsExt;
    const NO_BUFFERING: u32 = 0x2000_0000;
    const ALIGN: usize = 4096;
    let mut file = OpenOptions::new().read(true).custom_flags(NO_BUFFERING).open(path)?;
    let mut buf = vec![0u8; BLOCK + ALIGN];
    let start = buf.as_ptr().align_offset(ALIGN);
    let buf = &mut buf[start..start + BLOCK];
    let (mut len, mut hash) = (0, DefaultHasher::new());
    loop {
        // Only the last block is shorter, and nothing may be read after it.
        let n = file.read(buf)?;
        if n > 0 {
            hash.write(&buf[..n]);
        }
        len += n as u64;
        if n < BLOCK {
            return Ok((len, hash.finish()));
        }
    }
}

#[cfg(not(windows))]
fn hash_from_disk(path: &Path) -> io::Result<(u64, u64)> {
    use std::os::fd::AsRawFd;
    let file = File::open(path)?;
    // SAFETY: the descriptor is open. The file has been synced, so this drops it from memory.
    unsafe { libc::posix_fadvise(file.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED) };
    drop(file);
    hash_file(path)
}

fn hash_file(path: &Path) -> io::Result<(u64, u64)> {
    let mut file = File::open(path)?;
    let mut buf = vec![0u8; BLOCK];
    let (mut len, mut hash) = (0, DefaultHasher::new());
    loop {
        let n = read_block(&mut file, &mut buf)?;
        if n > 0 {
            hash.write(&buf[..n]);
        }
        len += n as u64;
        if n < BLOCK {
            return Ok((len, hash.finish()));
        }
    }
}

/// Copies `from` to the new file `to` and makes sure that it arrived.
fn copy_verified(from: &Path, to: &Path, cancelled: &AtomicBool) -> Result<(), String> {
    let text = |e: io::Error| e.to_string();
    let mut input = File::open(from).map_err(text)?;
    let meta = input.metadata().map_err(text)?;
    let mut out = OpenOptions::new().write(true).create_new(true).open(to).map_err(text)?;
    let mut buf = vec![0u8; BLOCK];
    let (mut len, mut hash) = (0, DefaultHasher::new());
    loop {
        if cancelled.load(Ordering::Relaxed) {
            return Err("cancelled".into());
        }
        let n = read_block(&mut input, &mut buf).map_err(text)?;
        if n > 0 {
            hash.write(&buf[..n]);
            out.write_all(&buf[..n]).map_err(text)?;
        }
        len += n as u64;
        if n < BLOCK {
            break;
        }
    }
    if len != meta.len() {
        return Err("it could not be read completely".into());
    }
    if let Ok(modified) = meta.modified() {
        let _ = out.set_times(fs::FileTimes::new().set_modified(modified));
    }
    out.sync_all().map_err(text)?;
    drop(out);
    if !has_arrived(to, (len, hash.finish())).map_err(text)? {
        return Err("the copy differs from the original".into());
    }
    Ok(())
}

/// Whether the disk holds what was written to `file`.
fn has_arrived(file: &Path, expected: (u64, u64)) -> io::Result<bool> {
    // Not every drive can do it the strict way.
    let found = match hash_from_disk(file) {
        Ok(found) if found.0 == expected.0 => found,
        _ => hash_file(file)?,
    };
    Ok(found == expected)
}

/// Call after `copy` has been synced.
#[cfg(any(not(windows), test))]
pub(crate) fn is_identical_on_disk(original: &Path, copy: &Path) -> io::Result<bool> {
    has_arrived(copy, hash_file(original)?)
}

/// Files that are removed again unless they got their final names.
struct TempFiles(Vec<(usize, PathBuf)>);

impl Drop for TempFiles {
    fn drop(&mut self) {
        for (_, path) in &self.0 {
            let _ = fs::remove_file(path);
        }
    }
}

/// The images and sidecars of a folder by the picture they belong to.
type FolderNames = HashMap<String, Vec<String>>;

fn list_names(folder: &Path) -> io::Result<FolderNames> {
    let mut names = FolderNames::new();
    for entry in fs::read_dir(folder)? {
        let name = entry?.file_name();
        if is_media(Path::new(&name)) || is_xmp(Path::new(&name)) {
            let mut base = fold_name(&name);
            base.truncate(base_len(Path::new(&base)));
            names.entry(base).or_default().push(name.to_string_lossy().into_owned());
        }
    }
    Ok(names)
}

/// An import for the file operation thread, and afterwards what came of it.
pub struct ImportJob {
    root: PathBuf,
    target: PathBuf,
    /// The files of each picture and the folder they go to.
    pictures: Vec<(Vec<PathBuf>, PathBuf)>,
    bytes: u64,
    /// Known before; only for the final message.
    known: usize,
    left_out: Option<String>,
    progress: Option<TaskSender>,
    cancelled: AtomicBool,
    done: AtomicUsize,
    /// Found to be in their folder already.
    there: AtomicUsize,
    errors: Mutex<Vec<String>>,
    names: Mutex<HashMap<PathBuf, FolderNames>>,
}

impl std::fmt::Debug for ImportJob {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ImportJob({} pictures to {:?})", self.pictures.len(), self.target)
    }
}

impl PartialEq for ImportJob {
    fn eq(&self, other: &Self) -> bool {
        self.pictures == other.pictures
    }
}
impl Eq for ImportJob {}

impl ImportJob {
    /// Imports everything. Pictures that fail don't stop the others; see `errors`.
    pub fn run(&self) -> Result<(), String> {
        if !self.target.is_dir() {
            return Err(format!("{} can't be found", self.target.display()));
        }
        if let Some(free) = free_space(&self.target)
            && free < self.bytes.saturating_add(SPARE_SPACE)
        {
            let (needed, free) = (size_text(self.bytes), size_text(free));
            return Err(format!("Not enough space: the photos need {needed}, {free} are free"));
        }
        let next = AtomicUsize::new(0);
        let last = Mutex::new(Instant::now());
        let gone = AtomicBool::new(false);
        std::thread::scope(|scope| {
            for _ in 0..COPIERS.min(self.pictures.len()) {
                scope.spawn(|| {
                    while !self.cancelled.load(Ordering::Relaxed) && !gone.load(Ordering::Relaxed) {
                        let next = next.fetch_add(1, Ordering::Relaxed);
                        let Some((files, folder)) = self.pictures.get(next) else { break };
                        match self.import_picture(files, folder) {
                            Ok(true) => self.done.fetch_add(1, Ordering::Relaxed),
                            Ok(false) => self.there.fetch_add(1, Ordering::Relaxed),
                            Err(_) if self.cancelled.load(Ordering::Relaxed) => break,
                            Err(e) => {
                                lock(&self.errors).push(format!("{}: {e}", file_label(&files[0])));
                                // Without the card or the drive, all others would fail as well.
                                if !self.root.is_dir() || !self.target.is_dir() {
                                    gone.store(true, Ordering::Relaxed);
                                }
                                continue;
                            }
                        };
                        let mut last = lock(&last);
                        if let Some(send) = &self.progress
                            && last.elapsed() >= PROGRESS_EVERY
                        {
                            *last = Instant::now();
                            let (done, total) = (self.finished(), self.pictures.len());
                            send(TaskMessage::Import(ImportMessage::Copied { done, total }));
                        }
                    }
                });
            }
        });
        Ok(())
    }

    fn finished(&self) -> usize {
        self.done.load(Ordering::Relaxed) + self.there.load(Ordering::Relaxed)
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }

    /// `false` if all of it is there already.
    fn import_picture(&self, files: &[PathBuf], folder: &Path) -> Result<bool, String> {
        fs::create_dir_all(folder).map_err(|e| e.to_string())?;
        let mut copies = TempFiles(Vec::new());
        let mut first = 0;
        loop {
            let (n, wanted) = self.choose_number(files, folder, first).map_err(|e| e.to_string())?;
            if wanted.is_empty() {
                return Ok(false);
            }
            for &i in wanted.iter().filter(|i| !copies.0.iter().any(|(copied, _)| copied == *i)).collect::<Vec<_>>() {
                static COUNTER: AtomicUsize = AtomicUsize::new(0);
                let number = COUNTER.fetch_add(1, Ordering::Relaxed);
                let name = file_label(&files[i]);
                let tmp = folder.join(format!(".{name}{TMP_MARKER}{}.{number}", std::process::id()));
                // First, so that half a copy is removed as well.
                copies.0.push((i, tmp.clone()));
                copy_verified(&files[i], &tmp, &self.cancelled)?;
            }
            let renames = copies
                .0
                .iter()
                .filter(|(i, _)| wanted.contains(i))
                .map(|(i, tmp)| (tmp.clone(), folder.join(numbered(&files[*i], n))))
                .collect();
            match rename_picture(&renames) {
                Ok(()) => {
                    copies.0.retain(|(i, _)| !wanted.contains(i));
                    return Ok(true);
                }
                // Another program was faster.
                Err(e) if e.kind() == ErrorKind::AlreadyExists && first < 10_000 => first = n + 1,
                Err(e) => return Err(explain(&e)),
            }
        }
    }

    /// Under which number the picture fits into `folder` without getting in the way of another
    /// one, and which of its files are missing there.
    fn choose_number(&self, files: &[PathBuf], folder: &Path, first: usize) -> io::Result<(usize, Vec<usize>)> {
        for n in first..=first + 10_000 {
            let ours: Vec<String> = files.iter().map(|f| numbered(f, n)).collect();
            let mut base = fold_name(OsStr::new(&ours[0]));
            base.truncate(base_len(Path::new(&base)));
            let there = {
                let mut names = lock(&self.names);
                if !names.contains_key(folder) {
                    names.insert(folder.to_path_buf(), list_names(folder)?);
                }
                let taken = names.entry(folder.to_path_buf()).or_default();
                match taken.get(&base) {
                    Some(there) => there.clone(),
                    None => {
                        taken.insert(base, ours);
                        return Ok((n, (0..files.len()).collect()));
                    }
                }
            };
            let place = |name: &String| ours.iter().position(|o| fold_name(OsStr::new(o)) == fold_name(OsStr::new(name)));
            // Sidecars may have been changed since. They only count along with their image.
            let mut images = there.iter().filter(|name| !is_xmp(Path::new(name))).peekable();
            let is_ours = images.peek().is_some()
                && images.all(|name| {
                    place(name).is_some_and(|i| is_same_photo(&files[i], &folder.join(name)))
                });
            if is_ours {
                let found: Vec<usize> = there.iter().filter_map(place).collect();
                return Ok((n, (0..files.len()).filter(|i| !found.contains(i)).collect()));
            }
        }
        Err(ErrorKind::AlreadyExists.into())
    }

    fn count(&self, n: usize) -> String {
        let videos = self.pictures.iter().filter(|(files, _)| is_video(&files[0])).count();
        match self.pictures.len() - videos {
            _ if videos == 0 => count(n, "photo"),
            0 => count(n, "video"),
            _ if n == 1 => "1 photo or video".to_string(),
            _ => format!("{n} photos and videos"),
        }
    }

    /// What to tell the user, and whether everything went well.
    fn summary(&self) -> (Vec<String>, bool) {
        let (done, there) = (self.done.load(Ordering::Relaxed), self.there.load(Ordering::Relaxed));
        let missing = self.pictures.len() - done - there;
        let mut lines = vec![format!("Imported {}", self.count(done))];
        if self.known + there > 0 {
            let known = self.known + there;
            let verb = if known == 1 { "was" } else { "were" };
            lines[0].push_str(&format!(", {known} {verb} in the library already"));
        }
        if missing > 0 {
            let reason = if self.cancelled.load(Ordering::Relaxed) { ", because it was cancelled" } else { "" };
            let verb = if missing == 1 { "is" } else { "are" };
            lines.push(format!("{} {verb} still only on the card{reason}.", self.count(missing)));
        }
        lines.extend(self.left_out.clone());
        (lines, missing == 0)
    }
}

fn numbered(file: &Path, n: usize) -> String {
    let name = file_label(file);
    if n == 0 {
        return name;
    }
    let (base, end) = name.split_at(base_len(Path::new(&name)));
    format!("{base} ({n}){end}")
}

// ============================================================================
// The popup
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Hit {
    Source(usize),
    ChooseSource,
    Target(usize),
    ChooseTarget,
    /// Opens and closes the list of patterns.
    Presets,
    Start,
}

#[derive(Debug)]
enum Stage {
    /// Nothing to import from has been chosen.
    Idle,
    Working(String),
    Ready(CardScan),
    Failed(String),
}

/// Tells a background thread to end when it is dropped.
#[derive(Debug, Default)]
struct Stop(Arc<AtomicBool>);

impl Drop for Stop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

#[derive(Debug)]
pub struct ImportState {
    /// Tells the answers of earlier scans from the current one.
    id: u64,
    stop: Stop,
    /// `None` while looking for them.
    cards: Option<Vec<Card>>,
    source: Option<PathBuf>,
    targets: Vec<PathBuf>,
    target: Option<PathBuf>,
    input: SearchBarState,
    stage: Stage,
    /// Folder of each new picture below the target.
    folders: Result<Vec<PathBuf>, String>,
    hovered: Option<Hit>,
    asking_for_source: bool,
    /// Used for the last import.
    last_pattern: String,
    /// The highlighted entry of the list of patterns, while it is open.
    preset: Option<usize>,
}

#[derive(Debug)]
pub enum ImportPopup {
    Choose(ImportState),
    /// What happened, if not everything went well.
    Report(Vec<String>),
}

impl ImportState {
    fn sources(&self) -> Vec<Card> {
        let mut cards = self.cards.clone().unwrap_or_default();
        cards.truncate(MAX_ROWS);
        if let Some(path) = &self.source
            && !cards.iter().any(|c| c.path == *path)
        {
            cards.truncate(MAX_ROWS - 1);
            cards.insert(0, Card { path: path.clone(), label: path.display().to_string() });
        }
        cards
    }

    fn scan(&self) -> Option<&CardScan> {
        match &self.stage {
            Stage::Ready(scan) => Some(scan),
            _ => None,
        }
    }

    /// Call when the pattern or the pictures have changed.
    fn plan(&mut self) {
        self.folders = parse_folders(&self.input.query).and_then(|levels| {
            let pictures = self.scan().into_iter().flat_map(CardScan::new_pictures);
            pictures.map(|p| folder_for(&levels, &p.picture)).collect()
        });
    }

    /// The pattern used last comes first if it is an own one.
    fn presets(&self) -> Vec<&str> {
        let own = Some(self.last_pattern.as_str()).filter(|p| !PRESETS.contains(p));
        own.into_iter().chain(PRESETS).collect()
    }

    /// Opens the list at the pattern in use.
    fn open_presets(&mut self) {
        let current = self.presets().iter().position(|p| *p == self.input.query);
        self.preset = Some(current.unwrap_or(0));
    }

    fn choose_preset(&mut self, index: usize) {
        if let Some(pattern) = self.presets().get(index).map(|p| p.to_string()) {
            self.input.cursor = pattern.len();
            self.input.query = pattern;
            self.input.select_all = false;
            self.plan();
        }
        self.preset = None;
    }

    /// The folder a pattern leads to, for the first new photo.
    fn example(&self, pattern: &str) -> String {
        let sample = Picture { taken: "2026/05/01 12:30:00".into(), camera: "Camera".into(), ..Default::default() };
        let first = self.scan().and_then(|s| s.new_pictures().next()).map(|p| &p.picture);
        let folder = parse_folders(pattern).and_then(|levels| folder_for(&levels, first.unwrap_or(&sample)));
        folder.map_or_else(|e| e, |f| f.display().to_string())
    }

    fn problem(&self) -> Option<String> {
        let (source, target) = (self.source.as_ref()?, self.target.as_ref()?);
        target.starts_with(source).then(|| "Choose a folder outside of the one to import from".into())
    }

    fn can_start(&self) -> bool {
        self.target.is_some()
            && self.problem().is_none()
            && self.scan().is_some()
            && self.folders.as_ref().is_ok_and(|f| !f.is_empty())
    }
}

struct Layout {
    card: DipRect,
    title: DipRect,
    /// Of what to import from, and where to.
    columns: [DipRect; 2],
    hits: Vec<(DipRect, Hit)>,
    pattern_caption: f32,
    input: DipRect,
    lines: [DipRect; 4],
    footer: DipRect,
}

fn card_at(client_w_dip: f32, show_toolbar: bool) -> (f32, f32, f32) {
    let w = CARD_W.min(client_w_dip - 16.0);
    let top = if show_toolbar { TOOLBAR_HEIGHT_DIP + 10.0 } else { 14.0 };
    ((client_w_dip - w) * 0.5, top, w)
}

fn compute_layout(state: &ImportState, client_w_dip: f32, show_toolbar: bool) -> Layout {
    let (x, top, w) = card_at(client_w_dip, show_toolbar);
    let title = DipRect::new(x + 14.0, top + 8.0, w - 28.0, 22.0);
    let half = (w - 24.0 - 12.0) * 0.5;
    let caption = title.bottom + 8.0;
    let columns = [x + 12.0, x + 24.0 + half].map(|left| DipRect::new(left, caption, half, 14.0));
    let mut hits = Vec::new();
    let mut column = |i: usize, rows: Vec<Hit>| {
        for (slot, hit) in rows.into_iter().enumerate() {
            let y = columns[i].bottom + 4.0 + slot as f32 * ROW_H;
            hits.push((DipRect::new(columns[i].left, y, half, ROW_H - 4.0), hit));
        }
    };
    let sources = (0..state.sources().len()).map(Hit::Source).chain([Hit::ChooseSource]);
    let targets = (0..state.targets.len()).map(Hit::Target).chain([Hit::ChooseTarget]);
    column(0, sources.collect());
    column(1, targets.collect());
    // Always the same height, so that nothing jumps when a card is found.
    let pattern_caption = columns[0].bottom + 4.0 + (MAX_ROWS + 1) as f32 * ROW_H + 6.0;
    let input = DipRect::new(x + 12.0, pattern_caption + 18.0, w - 24.0, 30.0);
    let lines = [0.0, 26.0, 46.0, 66.0].map(|y| DipRect::new(x + 14.0, input.bottom + 4.0 + y, w - 28.0, 18.0));
    let start = DipRect::new(x + 12.0, lines[3].bottom + 8.0, w - 24.0, 30.0);
    hits.push((start, Hit::Start));
    let button = DipRect::new(input.right - 30.0, input.top + 2.0, 28.0, input.height() - 4.0);
    hits.push((button, Hit::Presets));
    let footer = DipRect::new(x + 14.0, start.bottom + 12.0, w - 28.0, 18.0);
    let card = DipRect::new(x, top, w, footer.bottom + 6.0 - top);
    Layout { card, title, columns, hits, pattern_caption, input, lines, footer }
}

/// The open list of patterns below the input; higher up if the window is too small.
fn preset_rows(state: &ImportState, client_w_dip: f32, client_h_dip: f32, show_toolbar: bool) -> (DipRect, Vec<DipRect>) {
    let input = compute_layout(state, client_w_dip, show_toolbar).input;
    let count = if state.preset.is_some() { state.presets().len() } else { 0 };
    let h = count as f32 * PRESET_H + 8.0;
    let top = (input.bottom + 3.0).min(client_h_dip - h - 8.0).max(8.0);
    let card = DipRect::new(input.left, top, input.width(), h);
    let row = |i: usize| DipRect::new(card.left + 4.0, top + 4.0 + i as f32 * PRESET_H, card.width() - 8.0, PRESET_H);
    (card, (0..count).map(row).collect())
}

fn report_layout(lines: usize, client_w_dip: f32, show_toolbar: bool) -> DipRect {
    let (x, top, w) = card_at(client_w_dip, show_toolbar);
    DipRect::new(x, top, w, 36.0 + lines as f32 * 20.0 + 38.0)
}

impl AppCore {
    /// Stops the import that is running. Returns what to tell the user, or `None` if there is none.
    pub fn cancel_import(&self) -> Option<&'static str> {
        self.running_import.as_ref().map(|job| {
            job.cancel();
            "Cancelling the import…"
        })
    }

    /// Opens the popup and looks for memory cards. The library has to be open.
    pub fn open_import(&mut self) {
        self.close_menus();
        self.close_popups();
        let mut targets = Vec::new();
        for folder in self.config.import_folder.iter().chain(&self.config.library_folders) {
            if !targets.contains(folder) && targets.len() < MAX_ROWS {
                targets.push(folder.clone());
            }
        }
        let mut input =
            SearchBarState { query: self.config.import_pattern.clone(), ..Default::default() };
        input.open_and_focus();
        input.select_all = false;
        input.cursor = input.query.len();
        let mut state = ImportState {
            id: next_id(),
            stop: Stop::default(),
            cards: None,
            source: None,
            target: targets.first().cloned(),
            targets,
            input,
            stage: Stage::Idle,
            folders: Ok(Vec::new()),
            hovered: None,
            asking_for_source: false,
            last_pattern: self.config.import_pattern.clone(),
            preset: None,
        };
        state.plan();
        self.import = Some(Box::new(ImportPopup::Choose(state)));
        if let Some(send) = self.tasks.clone() {
            std::thread::spawn(move || {
                send(TaskMessage::Import(ImportMessage::Cards(find_cards())));
            });
        }
    }

    fn import_state(&mut self) -> Option<&mut ImportState> {
        match self.import.as_deref_mut()? {
            ImportPopup::Choose(state) => Some(state),
            ImportPopup::Report(_) => None,
        }
    }

    fn import_from(&mut self, source: PathBuf) {
        let library = self.library.as_ref().map(|l| l.known_photos());
        let send = self.tasks.clone();
        let with_videos = self.config.library().videos;
        let Some(state) = self.import_state() else { return };
        // Ends the scan before.
        state.stop = Stop::default();
        state.id = next_id();
        state.source = Some(source.clone());
        state.stage = Stage::Working("Looking for photos…".into());
        state.plan();
        if let (Some(send), Some(library)) = (send, library) {
            let (id, stop) = (state.id, Arc::clone(&state.stop.0));
            std::thread::spawn(move || scan_card(id, &source, with_videos, &library, &stop, &send));
        }
    }

    pub(crate) fn import_message(&mut self, message: ImportMessage) -> PopupOutcome {
        if let ImportMessage::Copied { done, total } = message {
            if self.running_import.is_none() {
                return PopupOutcome::Redraw;
            }
            let key = self.config.keybinds.get(&Action::ImportPhotos);
            let hint = key.map(|c| format!("  •  {} cancels", c.display())).unwrap_or_default();
            return PopupOutcome::Toast(format!("Importing… {done} of {total}{hint}"));
        }
        let Some(state) = self.import_state() else { return PopupOutcome::Redraw };
        match message {
            ImportMessage::Cards(cards) if state.cards.is_none() => {
                let first = cards.first().map(|c| c.path.clone()).filter(|_| state.source.is_none());
                state.cards = Some(cards);
                if let Some(first) = first {
                    self.import_from(first);
                }
            }
            ImportMessage::Working { id, text } if id == state.id => state.stage = Stage::Working(text),
            ImportMessage::Failed { id, text } if id == state.id => state.stage = Stage::Failed(text),
            ImportMessage::Ready { id, scan } if id == state.id => {
                state.stage = Stage::Ready(scan);
                state.plan();
            }
            // Of an earlier scan.
            _ => {}
        }
        PopupOutcome::Redraw
    }

    /// The answer to `PopupOutcome::AskFolder`.
    pub fn import_folder_chosen(&mut self, folder: PathBuf) {
        let folder = self.config.library().respell(folder);
        let Some(state) = self.import_state() else { return };
        if state.asking_for_source {
            return self.import_from(folder);
        }
        state.targets.retain(|t| *t != folder);
        state.targets.insert(0, folder.clone());
        state.targets.truncate(MAX_ROWS);
        state.target = Some(folder);
    }

    pub(crate) fn import_key(&mut self, key: &TextKey) -> PopupOutcome {
        match key {
            TextKey::Escape | TextKey::Enter | TextKey::Up | TextKey::Down
                if let Some(state) = self.import_state()
                    && let Some(index) = state.preset =>
            {
                match key {
                    TextKey::Enter => state.choose_preset(index),
                    TextKey::Up => state.preset = Some(index.saturating_sub(1)),
                    TextKey::Down => state.preset = Some((index + 1).min(state.presets().len() - 1)),
                    _ => state.preset = None,
                }
            }
            TextKey::Escape => self.import = None,
            TextKey::Down => {
                if let Some(state) = self.import_state() {
                    state.open_presets();
                }
            }
            TextKey::Enter if self.import_state().is_none() => self.import = None,
            TextKey::Enter => return self.start_import(),
            _ => {
                if let Some(state) = self.import_state()
                    && state.input.edit(key)
                {
                    state.preset = None;
                    state.plan();
                }
            }
        }
        PopupOutcome::Redraw
    }

    fn import_hit(&self, client_w_dip: f32, x: f32, y: f32) -> Option<Hit> {
        let ImportPopup::Choose(state) = self.import.as_deref()? else { return None };
        let layout = compute_layout(state, client_w_dip, self.is_toolbar_shown());
        layout.hits.iter().find(|(rect, _)| rect.contains(x, y)).map(|(_, hit)| *hit)
    }

    /// The pattern in the open list below the mouse.
    fn preset_at(&self, w: f32, h: f32, x: f32, y: f32) -> Option<usize> {
        let ImportPopup::Choose(state) = self.import.as_deref()? else { return None };
        let (_, rows) = preset_rows(state, w, h, self.is_toolbar_shown());
        rows.iter().position(|row| row.contains(x, y))
    }

    pub(crate) fn import_hover(&mut self, client_w_dip: f32, client_h_dip: f32, x: f32, y: f32) -> bool {
        let preset = self.preset_at(client_w_dip, client_h_dip, x, y);
        if let Some(state) = self.import_state()
            && state.preset.is_some()
        {
            state.hovered = None;
            return preset.is_some() && std::mem::replace(&mut state.preset, preset) != preset;
        }
        let hit = self.import_hit(client_w_dip, x, y);
        self.import_state().is_some_and(|s| std::mem::replace(&mut s.hovered, hit) != hit)
    }

    pub(crate) fn import_click(&mut self, client_w_dip: f32, client_h_dip: f32, x: f32, y: f32) -> PopupOutcome {
        let preset = self.preset_at(client_w_dip, client_h_dip, x, y);
        if let Some(state) = self.import_state()
            && state.preset.take().is_some()
        {
            // A click somewhere else only closes the list.
            if let Some(index) = preset {
                state.choose_preset(index);
            }
            return PopupOutcome::Redraw;
        }
        let hit = self.import_hit(client_w_dip, x, y);
        let toolbar = self.is_toolbar_shown();
        let card = match self.import.as_deref() {
            Some(ImportPopup::Choose(state)) => compute_layout(state, client_w_dip, toolbar).card,
            Some(ImportPopup::Report(lines)) => report_layout(lines.len(), client_w_dip, toolbar),
            None => return PopupOutcome::Redraw,
        };
        if !card.contains(x, y) {
            self.import = None;
            return PopupOutcome::Redraw;
        }
        let start_at = self.last_transfer_dir.clone();
        let Some(state) = self.import_state() else { return PopupOutcome::Redraw };
        match hit {
            Some(Hit::Source(i)) => {
                if let Some(card) = state.sources().into_iter().nth(i) {
                    self.import_from(card.path);
                }
            }
            Some(Hit::Target(i)) => state.target = state.targets.get(i).cloned(),
            Some(Hit::ChooseSource) => {
                state.asking_for_source = true;
                return PopupOutcome::AskFolder("Import photos from…", state.source.clone());
            }
            Some(Hit::ChooseTarget) => {
                state.asking_for_source = false;
                return PopupOutcome::AskFolder("Import photos to…", state.target.clone().or(start_at));
            }
            Some(Hit::Presets) => {
                state.open_presets();
            }
            Some(Hit::Start) => return self.start_import(),
            None => {}
        }
        PopupOutcome::Redraw
    }

    fn start_import(&mut self) -> PopupOutcome {
        if self.import_state().is_none_or(|state| !state.can_start()) {
            return PopupOutcome::Redraw;
        }
        let Some(ImportPopup::Choose(state)) = self.import.take().map(|p| *p) else {
            return PopupOutcome::Redraw;
        };
        let ImportState { stage: Stage::Ready(scan), folders: Ok(folders), .. } = &state else {
            return PopupOutcome::Redraw;
        };
        let (Some(root), Some(target)) = (&state.source, &state.target) else {
            return PopupOutcome::Redraw;
        };
        self.config.import_folder = Some(target.clone());
        self.config.import_pattern = state.input.query.clone();
        self.save_config();
        // The photos are shown in the library as they arrive.
        let all: BTreeSet<PathBuf> = folders.iter().map(|f| target.join(f)).collect();
        for folder in std::iter::once(target).chain(&all) {
            if !self.config.library().contains(folder) {
                self.add_library_folder(folder.clone());
            }
        }
        let new: Vec<&CardPicture> = scan.new_pictures().collect();
        let job = ImportJob {
            root: root.clone(),
            target: target.clone(),
            pictures: new.iter().zip(folders).map(|(p, f)| (p.picture.files.clone(), target.join(f))).collect(),
            bytes: new.iter().map(|p| p.size).sum(),
            known: scan.pictures.len() - new.len(),
            left_out: scan.left_out(),
            progress: self.tasks.clone(),
            cancelled: AtomicBool::new(false),
            done: AtomicUsize::new(0),
            there: AtomicUsize::new(0),
            errors: Mutex::default(),
            names: Mutex::default(),
        };
        let paths = new.iter().flat_map(|p| p.picture.files.clone()).collect();
        PopupOutcome::FileOp(FileOp { kind: FileOpKind::Import(Arc::new(job)), paths, pairs: 0 })
    }

    /// Call when `job` has run. Returns the message to show; problems get a popup of their own.
    pub fn finish_import(&mut self, job: &ImportJob, error: Option<String>) -> Option<String> {
        self.running_import = None;
        self.library_files_moved(&HashSet::new());
        let (mut lines, complete) = job.summary();
        let errors = lock(&job.errors);
        if complete && errors.is_empty() && error.is_none() {
            return Some(lines.join("  •  "));
        }
        lines.extend(error);
        lines.extend(errors.iter().take(MAX_ERRORS).cloned());
        if errors.len() > MAX_ERRORS {
            lines.push(format!("… and {} more", errors.len() - MAX_ERRORS));
        }
        self.close_menus();
        self.close_popups();
        self.import = Some(Box::new(ImportPopup::Report(lines)));
        None
    }

    pub(crate) fn import_panel(&self, client_w_dip: f32) -> Option<Panel> {
        let toolbar = self.is_toolbar_shown();
        let state = match self.import.as_deref()? {
            ImportPopup::Choose(state) => state,
            ImportPopup::Report(lines) => {
                let card = report_layout(lines.len(), client_w_dip, toolbar);
                let mut p = Panel::new(card);
                let line = |y: f32| DipRect::new(card.left + 14.0, card.top + y, card.width() - 28.0, 20.0);
                p.text(line(8.0), "Not all photos were imported", TextStyle::Title, Ink::Text);
                let chars = (card.width() / 6.6) as usize;
                for (i, text) in lines.iter().enumerate() {
                    let ink = if i == 1 { Ink::Gold } else { Ink::Text };
                    let text = truncate_middle(text, chars);
                    p.text(line(36.0 + i as f32 * 20.0), text, TextStyle::Small, ink);
                }
                p.footer(line(card.height() - 24.0), "Nothing on the card was changed  •  Esc close");
                return Some(p);
            }
        };
        let layout = compute_layout(state, client_w_dip, toolbar);
        let mut p = Panel::new(layout.card);
        p.text(layout.title, "Import photos", TextStyle::Title, Ink::Text);
        for (rect, text) in layout.columns.into_iter().zip(["FROM", "TO"]) {
            p.text(rect, text, TextStyle::Small, Ink::Muted);
        }
        let i = layout.input;
        let border = if state.folders.is_ok() { Ink::AccentBorder } else { Ink::Red };
        p.boxed(i, 6.0, Some(Ink::Pill), Some((border, 1.2)));
        let sources = state.sources();
        for &(rect, hit) in &layout.hits {
            let chars = ((rect.width() - 20.0) / 6.6).max(5.0) as usize;
            let (label, selected) = match hit {
                Hit::Source(i) => {
                    let Some(card) = sources.get(i) else { continue };
                    (card.label.clone(), state.source.as_ref() == Some(&card.path))
                }
                Hit::Target(i) => {
                    let Some(folder) = state.targets.get(i) else { continue };
                    (folder.display().to_string(), state.target.as_ref() == Some(folder))
                }
                Hit::ChooseSource => ("Choose folder…".to_string(), false),
                Hit::ChooseTarget => ("Other folder…".to_string(), false),
                Hit::Presets => {
                    if state.hovered == Some(hit) || state.preset.is_some() {
                        p.boxed(rect, 5.0, Some(Ink::Hover), None);
                    }
                    p.text(rect, "▾", TextStyle::BodyCenter, Ink::Text);
                    continue;
                }
                Hit::Start => {
                    let new = state.scan().filter(|s| s.new_pictures().next().is_some());
                    let label = new.map_or("Import".into(), |s| format!("Import {}", s.new_text("")));
                    let can_start = state.can_start();
                    p.pill(rect, can_start, can_start && state.hovered == Some(hit));
                    p.text(rect, label, TextStyle::BodyCenter, if can_start { Ink::Text } else { Ink::Dim });
                    continue;
                }
            };
            p.pill(rect, selected, state.hovered == Some(hit));
            let text = DipRect::new(rect.left + 10.0, rect.top, rect.width() - 16.0, rect.height());
            let ink = if selected { Ink::Text } else { Ink::Muted };
            p.text(text, truncate_middle(&label, chars), TextStyle::Small, ink);
        }
        p.caption(layout.pattern_caption, "SUBFOLDERS");
        p.shapes.push(Shape::Input {
            rect: DipRect::new(i.left + 9.0, i.top, i.width() - 44.0, i.height()),
            text: state.input.query.clone(),
            placeholder: "All photos directly in the folder",
            cursor: state.input.cursor,
            select_all: state.input.select_all,
            focused: true,
        });
        let chars = (layout.lines[0].width() / 6.4) as usize;
        let mut line = |slot: usize, text: String, ink: Ink| {
            p.text(layout.lines[slot], truncate_middle(&text, chars), TextStyle::Small, ink);
        };
        match &state.folders {
            Err(e) => line(0, e.clone(), Ink::Red),
            Ok(folders) => {
                if let (Some(first), Some(target)) = (folders.first(), &state.target) {
                    line(0, format!("For example {}", target.join(first).display()), Ink::Dim);
                }
            }
        }
        match &state.stage {
            Stage::Idle if state.cards.is_none() => line(1, "Looking for memory cards…".into(), Ink::Muted),
            Stage::Idle => {
                line(1, "No memory card found. Insert one and open this again, or choose a folder.".into(), Ink::Text);
            }
            Stage::Working(text) => line(1, text.clone(), Ink::Muted),
            Stage::Failed(text) => line(1, text.clone(), Ink::Red),
            Stage::Ready(scan) => {
                let new = scan.new_pictures().count();
                let known = scan.pictures.len() - new;
                let size = size_text(scan.new_pictures().map(|p| p.size).sum());
                let folders = state.folders.iter().flatten().collect::<BTreeSet<_>>().len();
                let text = match (new, known) {
                    (0, 0) => "No photos found".to_string(),
                    (0, _) => "All photos are in the library already".to_string(),
                    _ => format!("{}, {size}, into {}", scan.new_text("new "), count(folders, "folder")),
                };
                line(1, text, Ink::Text);
                if new > 0 && known > 0 {
                    line(2, format!("Left out because the library has them already: {known}"), Ink::Muted);
                }
                if let Some(text) = state.problem() {
                    line(3, text, Ink::Red);
                } else if let Some(text) = scan.left_out() {
                    line(3, text, Ink::Gold);
                }
            }
        }
        p.footer(layout.footer, "{YYYY} {MM} {Month} {DD} {Camera} {Folder}  •  ↓ list  •  Enter import  •  Esc close");
        Some(p)
    }

    /// The list of patterns, while it is open.
    pub(crate) fn preset_panel(&self, client_w_dip: f32, client_h_dip: f32) -> Option<Panel> {
        let ImportPopup::Choose(state) = self.import.as_deref()? else { return None };
        let highlighted = state.preset?;
        let (card, rows) = preset_rows(state, client_w_dip, client_h_dip, self.is_toolbar_shown());
        let mut p = Panel::new(card);
        let chars = (card.width() * 0.5 / 6.6) as usize;
        for (i, (row, pattern)) in rows.into_iter().zip(state.presets()).enumerate() {
            if i == highlighted {
                p.boxed(row, 5.0, Some(Ink::Accent), None);
            }
            let label = if pattern.is_empty() { "No subfolders" } else { pattern };
            let half = row.width() * 0.5;
            let left = DipRect::new(row.left + 8.0, row.top, half - 8.0, PRESET_H);
            let right = DipRect::new(row.left + half + 8.0, row.top, half - 16.0, PRESET_H);
            p.text(left, truncate_middle(label, chars), TextStyle::Small, Ink::Text);
            p.text(right, truncate_middle(&state.example(pattern), chars), TextStyle::Small, Ink::Muted);
        }
        Some(p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::catalog::Selection;
    use crate::core::config::{AppConfig, ShowVideos};
    use crate::core::metadata::{write_image_metadata, MetaEdit, MetadataWorker, RecentSelfWrite};
    use std::sync::mpsc::channel;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("imgview_import_{name}_{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(dir.join("card/DCIM/100")).unwrap();
            fs::create_dir_all(dir.join("lib")).unwrap();
            // Without links or short names in it.
            Self(dir)
        }

        fn card(&self, name: &str) -> PathBuf {
            self.0.join("card/DCIM/100").join(name)
        }

        fn lib(&self) -> PathBuf {
            self.0.join("lib")
        }

        /// All files below `folder` with their content.
        fn files(&self, folder: &str) -> Vec<(String, Vec<u8>)> {
            let root = self.0.join(folder);
            let (mut out, mut folders) = (Vec::new(), vec![root.clone()]);
            while let Some(folder) = folders.pop() {
                for entry in fs::read_dir(folder).unwrap().flatten() {
                    let path = entry.path();
                    if path.is_dir() {
                        folders.push(path);
                    } else {
                        let name = path.strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/");
                        out.push((name, fs::read(path).unwrap()));
                    }
                }
            }
            out.sort();
            out
        }

        fn names(&self, folder: &str) -> Vec<String> {
            self.files(folder).into_iter().map(|(name, _)| name).collect()
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// Content that is different everywhere for each `seed`.
    fn noise(seed: u32, len: usize) -> Vec<u8> {
        let mut x = seed.wrapping_mul(2_654_435_761) | 1;
        let next = || {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            (x >> 8) as u8
        };
        std::iter::repeat_with(next).take(len).collect()
    }

    fn jpeg(path: &Path, seed: u32) {
        let image = image::RgbImage::from_raw(400, 300, noise(seed, 400 * 300 * 3)).unwrap();
        image.save(path).unwrap();
    }

    fn job(dir: &TempDir, pictures: &[&[&str]]) -> ImportJob {
        let pictures = pictures.iter().map(|files| {
            (files.iter().map(|f| dir.card(f)).collect::<Vec<_>>(), dir.lib().join("2026/2026-05-01"))
        });
        ImportJob {
            root: dir.0.join("card"),
            target: dir.lib(),
            pictures: pictures.collect(),
            bytes: 1,
            known: 0,
            left_out: None,
            progress: None,
            cancelled: AtomicBool::new(false),
            done: AtomicUsize::new(0),
            there: AtomicUsize::new(0),
            errors: Mutex::default(),
            names: Mutex::default(),
        }
    }

    fn counts(job: &ImportJob) -> (usize, usize, usize) {
        let there = job.there.load(Ordering::Relaxed);
        (job.done.load(Ordering::Relaxed), there, lock(&job.errors).len())
    }

    #[test]
    fn pictures_stay_together_and_nothing_is_replaced() {
        let dir = TempDir::new("together");
        for (i, name) in ["A.CR3", "A.JPG", "A.xmp", "B.JPG", "C.CR3"].iter().enumerate() {
            fs::write(dir.card(name), noise(i as u32 + 1, 3 * BLOCK / 2)).unwrap();
        }
        let old = std::time::SystemTime::now() - Duration::from_secs(90_000);
        File::options().write(true).open(dir.card("A.CR3")).unwrap().set_modified(old).unwrap();
        // Other photos with the same names: one of them is only there as a JPEG.
        let day = dir.lib().join("2026/2026-05-01");
        fs::create_dir_all(&day).unwrap();
        fs::write(day.join("A.JPG"), noise(77, 3 * BLOCK / 2)).unwrap();
        // Windows doesn't tell upper from lower case.
        let other = if cfg!(windows) { "c.jpg" } else { "C.jpg" };
        fs::write(day.join(other), b"another photo").unwrap();
        let (card, before) = (dir.files("card"), dir.files("lib"));

        let pictures: [&[&str]; 3] = [&["A.CR3", "A.JPG", "A.xmp"], &["B.JPG"], &["C.CR3"]];
        let first = job(&dir, &pictures);
        first.run().unwrap();
        assert_eq!(counts(&first), (3, 0, 0));
        assert_eq!(first.summary(), (vec!["Imported 3 photos".to_string()], true));
        let after = dir.files("lib");
        assert!(before.iter().all(|file| after.contains(file)));
        let names = ["A (1).CR3", "A (1).JPG", "A (1).xmp", "A.JPG", "B.JPG", "C (1).CR3", other];
        assert_eq!(dir.names("lib"), names.map(|n| format!("2026/2026-05-01/{n}")));
        assert_eq!(fs::read(day.join("A (1).CR3")).unwrap(), fs::read(dir.card("A.CR3")).unwrap());
        let age = fs::metadata(day.join("A (1).CR3")).unwrap().modified().unwrap().elapsed().unwrap();
        assert!(age.as_secs() >= 89_000, "the file date is kept");

        // Again: nothing to do, also if the sidecar has been edited since. What is missing comes back.
        fs::write(day.join("A (1).xmp"), b"rated since").unwrap();
        fs::remove_file(day.join("A (1).JPG")).unwrap();
        let second = job(&dir, &pictures);
        second.run().unwrap();
        assert_eq!(counts(&second), (1, 2, 0));
        assert_eq!(dir.names("lib").len(), names.len());
        assert_eq!(fs::read(day.join("A (1).xmp")).unwrap(), b"rated since");
        assert_eq!(dir.files("card"), card, "the card is only read");
    }

    #[test]
    fn a_picture_that_fails_leaves_nothing_behind() {
        let dir = TempDir::new("fails");
        for name in ["A.CR3", "B.JPG"] {
            fs::write(dir.card(name), noise(3, 100_000)).unwrap();
        }
        // The JPEG of A can't be read.
        let failing = job(&dir, &[&["A.CR3", "A.JPG"], &["B.JPG"]]);
        failing.run().unwrap();
        assert_eq!(counts(&failing), (1, 0, 1));
        assert_eq!(dir.names("lib"), ["2026/2026-05-01/B.JPG"]);
        let (lines, complete) = failing.summary();
        assert!(!complete && lines[1].contains("1 photo is still only on the card"), "{lines:?}");

        let full = ImportJob { bytes: u64::MAX, ..job(&dir, &[&["A.CR3"]]) };
        assert!(full.run().unwrap_err().contains("Not enough space"));
        let unplugged = ImportJob { target: dir.0.join("gone"), ..job(&dir, &[&["A.CR3"]]) };
        assert!(unplugged.run().is_err() && !dir.0.join("gone").exists());

        let cancelled = job(&dir, &[&["A.CR3"]]);
        cancelled.cancel();
        assert!(cancelled.import_picture(&[dir.card("A.CR3")], &dir.lib()).is_err());
        assert_eq!(dir.names("lib"), ["2026/2026-05-01/B.JPG"]);
    }

    #[test]
    fn copies_are_checked_on_the_disk_whatever_their_size() {
        let dir = TempDir::new("sizes");
        for len in [0, 1, 4096, BLOCK - 1, BLOCK, BLOCK + 1, 2 * BLOCK, 2 * BLOCK + 5000] {
            let (from, to) = (dir.card("a.jpg"), dir.lib().join(format!("{len}.jpg")));
            fs::write(&from, noise(9, len)).unwrap();
            copy_verified(&from, &to, &AtomicBool::new(false)).unwrap();
            assert_eq!(hash_from_disk(&to).unwrap(), hash_file(&from).unwrap(), "{len}");
            assert!(copy_verified(&from, &to, &AtomicBool::new(false)).is_err(), "it exists");
        }
    }

    #[test]
    fn photos_are_recognised_by_their_content() {
        let dir = TempDir::new("same");
        let (card, copy, other) = (dir.card("a.jpg"), dir.lib().join("x.jpg"), dir.lib().join("a.jpg"));
        jpeg(&card, 1);
        fs::copy(&card, &copy).unwrap();
        assert!(is_same_photo(&card, &copy));
        let edit = MetaEdit { rating: Some(4), add_tags: vec!["Places/Alps".into()], ..Default::default() };
        write_image_metadata(&copy, &edit, false, false).unwrap();
        assert_ne!(fs::metadata(&copy).unwrap().len(), fs::metadata(&card).unwrap().len());
        assert!(is_same_photo(&card, &copy), "rated since");

        // Name and size say nothing.
        let mut bytes = fs::read(&card).unwrap();
        fs::write(&other, noise(5, bytes.len())).unwrap();
        assert!(!is_same_photo(&card, &other));
        let middle = bytes.len() / 2;
        bytes[middle..].fill(0);
        fs::write(&other, &bytes).unwrap();
        assert!(!is_same_photo(&card, &other), "a damaged copy doesn't count");
        for len in [0, 10] {
            fs::write(dir.card("s.jpg"), &bytes[..len]).unwrap();
            fs::write(&other, &bytes[..len]).unwrap();
            assert_eq!(is_same_photo(&dir.card("s.jpg"), &other), len > 0);
        }
        assert!(!is_same_photo(&card, &dir.0.join("missing.jpg")));
    }

    #[test]
    fn folders_are_named_by_the_pattern() {
        let picture = Picture {
            files: vec![PathBuf::from("/card/DCIM/100CANON/a.jpg")],
            taken: "2026/05/01 12:30:00".into(),
            camera: "R7".into(),
        };
        let folder = |pattern: &str| {
            let levels = parse_folders(pattern)?;
            folder_for(&levels, &picture).map(|f| f.to_string_lossy().replace('\\', "/"))
        };
        assert_eq!(folder(DEFAULT_IMPORT_PATTERN).unwrap(), "2026/2026-05-01");
        assert_eq!(folder(r" {Camera}\{MM}/ ").unwrap(), "R7/05");
        assert_eq!(folder("").unwrap(), "");
        assert_eq!(folder("{YYYY}/{MM} {Month}").unwrap(), "2026/05 May");
        assert!(PRESETS.iter().all(|p| folder(p).is_ok()));
        for wrong in ["{Seq}", "{Orig}/{YYYY}", "../{YYYY}", "a:b", "{Nope}", "CON"] {
            assert!(folder(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn videos_are_taken_from_the_whole_card() {
        let dir = TempDir::new("videos");
        jpeg(&dir.card("a.jpg"), 1);
        fs::write(dir.card("a.mov"), b"of the moment").unwrap();
        fs::write(dir.card("b.mp4"), b"video").unwrap();
        fs::write(dir.card("b.mp4.xmp"), b"<x/>").unwrap();
        let clips = dir.0.join("card/PRIVATE/M4ROOT/CLIP");
        fs::create_dir_all(&clips).unwrap();
        fs::write(clips.join("C0001.MP4"), b"video").unwrap();
        fs::write(clips.join("C0001M01.XML"), b"<x/>").unwrap();
        let scan = list_card(&dir.0.join("card"), true, &AtomicBool::new(false));
        let mut files: Vec<usize> = scan.pictures.iter().map(|p| p.picture.files.len()).collect();
        files.sort_unstable();
        assert_eq!((files, scan.left_out()), (vec![1, 2, 2], None));
        assert_eq!(scan.new_text("new "), "1 new photo and 2 videos");
    }

    #[test]
    fn the_popup_imports_what_the_library_does_not_have() {
        let dir = TempDir::new("popup");
        jpeg(&dir.card("a.jpg"), 1);
        jpeg(&dir.card("b.jpg"), 2);
        fs::write(dir.card("b.xmp"), b"<x/>").unwrap();
        fs::write(dir.card("c.mp4"), b"video").unwrap();
        fs::write(dir.card("c.thm"), b"preview").unwrap();
        fs::write(dir.card("note.txt"), b"text").unwrap();
        // It is in the library under another name.
        fs::copy(dir.card("a.jpg"), dir.lib().join("holiday.jpg")).unwrap();

        let config = AppConfig {
            library_folders: vec![dir.lib()],
            import_pattern: "{Folder}".into(),
            videos: ShowVideos::Off,
            ..Default::default()
        };
        let mut core = AppCore::new(config, RecentSelfWrite::default(), None, false);
        let worker = MetadataWorker::new(RecentSelfWrite::default(), |_| {});
        core.open_library(&worker, Selection::default(), |_| {});
        core.open_import();
        assert!(core.is_popup_open());
        // Set only now, so that no real cards are looked for.
        let (send, inbox) = channel();
        let send = Mutex::new(send);
        core.tasks = Some(Arc::new(move |m| {
            let _ = send.lock().unwrap().send(m);
        }));
        assert_eq!(core.import_key(&TextKey::Enter), PopupOutcome::Redraw, "nothing chosen yet");
        let root = dir.0.join("card");
        core.import_message(ImportMessage::Cards(vec![Card { path: root, label: "EOS".into() }]));
        while core.import_state().unwrap().scan().is_none() {
            core.handle_task(inbox.recv_timeout(Duration::from_secs(20)).unwrap());
        }
        let panel = core.import_panel(1000.0).unwrap();
        let has = |text: &str| {
            panel.shapes.iter().any(|s| matches!(s, Shape::Text { text: t, .. } if t.contains(text)))
        };
        assert!(has("Import 1 photo") && has("has them already: 1") && has("EOS"), "{panel:?}");
        assert!(has("Not imported: 1 video, 1 other file"), "{panel:?}");

        // The list of patterns starts with the own one, and a click next to it only closes it.
        let input = core.import_state().map(|s| compute_layout(s, 1000.0, true).input).unwrap();
        let click = |core: &mut AppCore, x: f32, y: f32| core.import_click(1000.0, 800.0, x, y);
        click(&mut core, input.right - 10.0, input.top + 10.0);
        let list = core.preset_panel(1000.0, 800.0).unwrap();
        let row = |text: &str| {
            let found = list.shapes.iter().find_map(|s| match s {
                Shape::Text { rect, text: t, .. } if t == text => Some(*rect),
                _ => None,
            });
            found.unwrap_or_else(|| panic!("no {text}: {list:?}"))
        };
        assert!(row("{Folder}").top < row("{YYYY}/{MM}").top);
        click(&mut core, 5.0, 5.0);
        assert!(core.import.is_some() && core.preset_panel(1000.0, 800.0).is_none());
        for (pattern, keys) in [("{YYYY}/{MM}", 0), ("{Folder}", 1)] {
            core.import_key(&TextKey::Down);
            if keys == 0 {
                click(&mut core, row(pattern).left, row(pattern).top + 3.0);
            } else {
                assert_eq!(core.import_state().unwrap().preset, Some(3), "starts at the one in use");
                core.import_key(&TextKey::Down);
                (0..4).for_each(|_| drop(core.import_key(&TextKey::Up)));
                core.import_key(&TextKey::Enter);
            }
            assert_eq!(core.import_state().unwrap().input.query, pattern);
        }

        let state = core.import_state().unwrap();
        state.target = Some(dir.0.join("card/DCIM"));
        assert!(!state.can_start(), "not onto the card itself");
        state.target = Some(dir.0.join("lib"));
        let PopupOutcome::FileOp(op) = core.import_key(&TextKey::Enter) else { panic!("not started") };
        assert!(!core.is_popup_open());
        core.file_op_started(&op);
        assert!(core.running_import.is_some());
        op.job().unwrap()().unwrap();
        let FileOpKind::Import(job) = &op.kind else { panic!() };
        let message = core.finish_import(job, None).unwrap();
        assert!(message.starts_with("Imported 1 photo, 1 was"), "{message}");
        assert!(message.contains("1 video"), "{message}");
        assert_eq!(dir.names("lib"), ["100/b.jpg", "100/b.xmp", "holiday.jpg"]);
        assert_eq!(core.config.library_folders, [dir.lib()]);
        assert_eq!(core.config.import_folder, Some(dir.lib()));
        assert_eq!(core.config.import_pattern, "{Folder}");

        // The next import starts with the same folders.
        core.config.import_pattern = "{YYYY}".into();
        core.tasks = None;
        core.open_import();
        let state = core.import_state().unwrap();
        assert_eq!((state.input.query.as_str(), state.target.clone()), ("{YYYY}", Some(dir.lib())));

        // Problems get a popup.
        assert_eq!(core.finish_import(job, Some("The drive is full".into())), None);
        assert!(core.is_popup_open());
        core.import_key(&TextKey::Enter);
        assert!(!core.is_popup_open() && core.running_import.is_none());
        core.library = None;
    }
}

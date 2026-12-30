//! Finds identical files and images that look alike among the images that are shown, and lists
//! them in groups, the one most worth keeping first. Runs only when asked to.

use crate::core::app::AppCore;
use crate::core::folder::FolderIndex;
use crate::core::metadata::{ImageRatingMeta, PICK_REJECTED};
use crate::core::overview::{base_len, fold_name};
use crate::core::popup::{PopupOutcome, TaskMessage, TaskSender};
use crate::core::thumb_cache::decode_cached_thumbnail;
use crate::core::thumbnails::{decode_overview_thumbnail, DecodedThumbnail};
use crate::core::video::is_video;
use serde::{Deserialize, Serialize};
use std::cmp::Reverse;
use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::hash::Hasher;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const WORKERS: usize = 4;
/// Of the 128 bits of a fingerprint. Saving again or scaling down changes a few of them.
const MAX_DIFFERENT_BITS: u32 = 8;
const PROGRESS_EVERY: Duration = Duration::from_millis(700);

/// Images to show because they have a counterpart: `(group, place in the group)`.
#[derive(Debug, Clone, Default)]
pub struct DuplicateView {
    pub similar: bool,
    pub groups: HashMap<PathBuf, (u32, u32)>,
}

/// Stops the search when dropped.
#[derive(Debug)]
pub struct DuplicateSearch {
    id: u64,
    cancelled: Arc<AtomicBool>,
}

impl Drop for DuplicateSearch {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

/// Only what a search needs to know about a file.
#[derive(Debug, Clone)]
struct Candidate {
    path: PathBuf,
    size: u64,
}

/// Files that can be compared: one path per file, and nothing that would have to be downloaded.
fn candidates(paths: Vec<PathBuf>) -> Vec<Candidate> {
    let mut seen = HashSet::new();
    paths
        .into_iter()
        .filter_map(|path| {
            let meta = std::fs::metadata(&path).ok()?;
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                // FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS
                if meta.file_attributes() & (0x1000 | 0x40_0000) != 0 {
                    return None;
                }
            }
            // The same file reached through a link is no copy: deleting it would delete the photo.
            let real = std::fs::canonicalize(&path).ok()?;
            seen.insert(real).then_some(Candidate { path, size: meta.len() })
        })
        .collect()
}

/// Tells a file from all others, whatever path leads to it.
#[cfg(windows)]
fn file_identity(path: &Path) -> Option<(u64, u64)> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
    };
    let file = File::open(path).ok()?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the handle belongs to `file`, which is open until the end.
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }.ok()?;
    let index = u64::from(info.nFileIndexHigh) << 32 | u64::from(info.nFileIndexLow);
    // Some network drives don't have any.
    (index != 0).then_some((u64::from(info.dwVolumeSerialNumber), index))
}

#[cfg(not(windows))]
fn file_identity(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path).ok().map(|m| (m.dev(), m.ino()))
}

/// Leaves one path per file. `candidates` doesn't see through a folder of this computer that is
/// also reached over the network, or through hard links.
fn drop_aliases(group: &mut Vec<PathBuf>) {
    let mut seen = HashSet::new();
    group.retain(|path| file_identity(path).is_none_or(|id| seen.insert(id)));
}

/// Runs `work` for every index on a few threads and collects what it returns.
fn on_threads<T: Send>(
    count: usize,
    cancelled: &AtomicBool,
    progress: &(dyn Fn(usize) + Sync),
    work: impl Fn(usize) -> Option<T> + Sync,
) -> Vec<(usize, T)> {
    let (next, done) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let results = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..WORKERS.min(count) {
            scope.spawn(|| {
                while !cancelled.load(Ordering::Relaxed) {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    if i >= count {
                        break;
                    }
                    if let Some(value) = work(i) {
                        results.lock().unwrap_or_else(|e| e.into_inner()).push((i, value));
                    }
                    progress(done.fetch_add(1, Ordering::Relaxed) + 1);
                }
            });
        }
    });
    let mut results = results.into_inner().unwrap_or_else(|e| e.into_inner());
    results.sort_by_key(|r| r.0);
    results
}

/// 128 bits of the content, and whether all of it could be read.
fn content_hash(path: &Path) -> Option<(u64, u64)> {
    let mut file = File::open(path).ok()?;
    let (mut a, mut b) = (DefaultHasher::new(), DefaultHasher::new());
    b.write_u8(1);
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        match file.read(&mut buf) {
            Ok(0) => return Some((a.finish(), b.finish())),
            Ok(n) => {
                a.write(&buf[..n]);
                b.write(&buf[..n]);
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return None,
        }
    }
}

fn find_identical(
    files: &[Candidate],
    cancelled: &AtomicBool,
    progress: &(dyn Fn(usize, usize) + Sync),
) -> Vec<Vec<PathBuf>> {
    let mut by_size: HashMap<u64, Vec<&Candidate>> = HashMap::new();
    for file in files.iter().filter(|f| f.size > 0) {
        by_size.entry(file.size).or_default().push(file);
    }
    // Only files of the same size have to be read.
    let mut to_read: Vec<&Candidate> =
        by_size.into_values().filter(|same| same.len() > 1).flatten().collect();
    to_read.sort_by(|a, b| a.path.cmp(&b.path));
    let hashes = on_threads(to_read.len(), cancelled, &|n| progress(n, to_read.len()), |i| {
        content_hash(&to_read[i].path)
    });
    let mut same: HashMap<(u64, u64, u64), Vec<PathBuf>> = HashMap::new();
    for (i, (a, b)) in hashes {
        same.entry((to_read[i].size, a, b)).or_default().push(to_read[i].path.clone());
    }
    same.into_values().filter(|group| group.len() > 1).collect()
}

/// What an image looks like: whether brightness rises or falls between neighbouring parts of it,
/// left to right and top to bottom. Independent of size, compression and exposure.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub(crate) struct Fingerprint {
    #[serde(rename = "b")]
    bits: u128,
    /// Width divided by height.
    #[serde(rename = "a")]
    aspect: f32,
}

pub(crate) fn fingerprint(thumb: &DecodedThumbnail) -> Option<Fingerprint> {
    const N: usize = 9;
    let (w, h) = (thumb.width as usize, thumb.height as usize);
    if w < N || h < N || thumb.bgra.len() < w * h * 4 {
        return None;
    }
    let mut cells = [[0f32; N]; N];
    for (row, line) in cells.iter_mut().enumerate() {
        for (col, cell) in line.iter_mut().enumerate() {
            let (x0, x1) = (col * w / N, (col + 1) * w / N);
            let (y0, y1) = (row * h / N, (row + 1) * h / N);
            let mut sum = 0u64;
            for y in y0..y1 {
                for p in thumb.bgra[(y * w + x0) * 4..(y * w + x1) * 4].chunks_exact(4) {
                    sum += u64::from(p[0]) * 29 + u64::from(p[1]) * 150 + u64::from(p[2]) * 77;
                }
            }
            *cell = sum as f32 / ((x1 - x0) * (y1 - y0) * 256) as f32;
        }
    }
    let all = || cells.iter().flatten().copied();
    if all().fold(f32::MIN, f32::max) - all().fold(f32::MAX, f32::min) < 8.0 {
        return None; // Blank images all look the same.
    }
    let mut bits = 0u128;
    for a in 0..N - 1 {
        for b in 0..N - 1 {
            bits = bits << 2
                | u128::from(cells[a][b + 1] > cells[a][b]) << 1
                | u128::from(cells[a + 1][b] > cells[a][b]);
        }
    }
    Some(Fingerprint { bits, aspect: w as f32 / h as f32 })
}

pub(crate) fn look_alike(a: &Fingerprint, b: &Fingerprint, max_different_bits: u32) -> bool {
    (a.bits ^ b.bits).count_ones() <= max_different_bits
        && (a.aspect / b.aspect - 1.0).abs() < 0.04
}

/// RAW and JPEG of one shot always look alike; that doesn't make one of them superfluous.
fn same_picture(a: &Path, b: &Path) -> bool {
    let base = |p: &Path| {
        let mut name = fold_name(p.file_name().unwrap_or_default());
        name.truncate(base_len(Path::new(&name)));
        name
    };
    a.parent() == b.parent() && base(a) == base(b)
}

fn find_similar(
    files: &[Candidate],
    decode: fn(&Path, u32) -> Option<DecodedThumbnail>,
    cancelled: &AtomicBool,
    progress: &(dyn Fn(usize, usize) + Sync),
) -> Vec<Vec<PathBuf>> {
    let prints = on_threads(files.len(), cancelled, &|n| progress(n, files.len()), |i| {
        // A broken file must not end the search.
        crate::core::decode::contain_decoder_panic(None, || decode(&files[i].path, 192))
            .as_ref()
            .and_then(fingerprint)
    });
    // Everything that looks like something in a group belongs to that group.
    let mut group: Vec<usize> = (0..prints.len()).collect();
    fn root(group: &mut [usize], mut i: usize) -> usize {
        while group[i] != i {
            group[i] = group[group[i]];
            i = group[i];
        }
        i
    }
    for i in 0..prints.len() {
        if cancelled.load(Ordering::Relaxed) {
            return Vec::new();
        }
        for j in 0..i {
            if look_alike(&prints[i].1, &prints[j].1, MAX_DIFFERENT_BITS)
                && !same_picture(&files[prints[i].0].path, &files[prints[j].0].path)
            {
                let (a, b) = (root(&mut group, i), root(&mut group, j));
                group[a.max(b)] = a.min(b);
            }
        }
    }
    let mut out: HashMap<usize, Vec<PathBuf>> = HashMap::new();
    for (i, print) in prints.iter().enumerate() {
        out.entry(root(&mut group, i)).or_default().push(files[print.0].path.clone());
    }
    out.into_values().filter(|g| g.len() > 1).collect()
}

fn search(id: u64, similar: bool, paths: Vec<PathBuf>, decode: Decoder, cancelled: &AtomicBool, send: &TaskSender) {
    let last = Mutex::new(Instant::now());
    let progress = |done: usize, total: usize| {
        let mut last = last.lock().unwrap_or_else(|e| e.into_inner());
        if last.elapsed() >= PROGRESS_EVERY {
            *last = Instant::now();
            send(TaskMessage::DuplicateProgress { id, done, total });
        }
    };
    let files = candidates(paths);
    let groups = if similar {
        find_similar(&files, decode, cancelled, &progress)
    } else {
        find_identical(&files, cancelled, &progress)
    };
    let sizes: HashMap<&PathBuf, u64> = files.iter().map(|f| (&f.path, f.size)).collect();
    let groups = groups
        .into_iter()
        .map(|mut g| {
            drop_aliases(&mut g);
            g
        })
        .filter(|g| g.len() > 1)
        .map(|g| g.into_iter().map(|p| (sizes.get(&p).copied().unwrap_or(0), p)).collect())
        .collect();
    if !cancelled.load(Ordering::Relaxed) {
        send(TaskMessage::Duplicates { id, similar, groups });
    }
}

type Decoder = fn(&Path, u32) -> Option<DecodedThumbnail>;

impl FolderIndex {
    /// Restricts the visible list to the groups and sorts it by them.
    pub(crate) fn show_duplicates_only(&mut self) {
        let Some(view) = &self.duplicates else { return };
        let mut members: HashMap<u32, u32> = HashMap::new();
        for (group, _) in self.items.iter().filter_map(|p| view.groups.get(p)) {
            *members.entry(*group).or_default() += 1;
        }
        // What has lost its counterpart, or whose counterpart is filtered out, is no duplicate any more.
        let place =
            |p: &PathBuf| view.groups.get(p).filter(|(group, _)| members.get(group) > Some(&1));
        let mut items = std::mem::take(&mut self.items);
        items.retain(|p| place(p).is_some());
        items.sort_by_key(|p| place(p).copied());
        self.items = items;
    }

    /// File name below a thumbnail.
    pub fn card_name(&self, path: &Path) -> String {
        let name = crate::core::pairs::display_name(path, self.partner(path));
        match self.duplicates.as_ref().and_then(|d| d.groups.get(path)) {
            Some((group, _)) => format!("#{} {name}", group + 1),
            None => name,
        }
    }
}

impl AppCore {
    /// Starts comparing the visible images. The overview should be open.
    pub fn find_duplicates(&mut self, similar: bool) -> &'static str {
        let mut paths = self.folder_index.items.to_vec();
        if similar {
            // Many videos start with the same black frame.
            paths.retain(|p| !is_video(p));
        }
        let Some(send) = self.tasks.clone().filter(|_| paths.len() > 1) else {
            return "There is nothing to compare";
        };
        let id = crate::core::library::next_id();
        let cancelled = Arc::new(AtomicBool::new(false));
        self.duplicate_search = Some(DuplicateSearch { id, cancelled: Arc::clone(&cancelled) });
        let decode: Decoder =
            if self.library.is_some() { decode_cached_thumbnail } else { decode_overview_thumbnail };
        std::thread::spawn(move || search(id, similar, paths, decode, &cancelled, &send));
        "Comparing images…"
    }

    pub(crate) fn duplicate_progress(&self, id: u64, done: usize, total: usize) -> PopupOutcome {
        if self.duplicate_search.as_ref().is_some_and(|s| s.id == id) {
            PopupOutcome::Toast(format!("Comparing images… {done} of {total}"))
        } else {
            PopupOutcome::Redraw
        }
    }

    pub(crate) fn show_duplicates(
        &mut self,
        id: u64,
        similar: bool,
        groups: Vec<Vec<(u64, PathBuf)>>,
    ) -> PopupOutcome {
        if self.duplicate_search.as_ref().is_none_or(|s| s.id != id) {
            return PopupOutcome::Redraw;
        }
        self.duplicate_search = None;
        if groups.is_empty() {
            let what = if similar { "similar images" } else { "identical files" };
            return PopupOutcome::Toast(format!("No {what} found"));
        }
        let position: HashMap<&PathBuf, usize> =
            self.folder_index.items.iter().enumerate().map(|(i, p)| (p, i)).collect();
        let unknown = ImageRatingMeta::default();
        // The best one first: what the user has chosen, then the largest file.
        let mut groups: Vec<Vec<PathBuf>> = groups
            .into_iter()
            .map(|mut group| {
                group.sort_by_key(|(size, path)| {
                    let meta = self.rating_cache.get(path).unwrap_or(&unknown);
                    let rejected = meta.pick_label == PICK_REJECTED;
                    let pick = if rejected { 0 } else { meta.pick_label };
                    (
                        rejected,
                        Reverse((pick, meta.rating, meta.tags.as_slice().len(), *size)),
                        // "photo - copy.jpg" is the copy.
                        path.as_os_str().len(),
                        position.get(path).copied(),
                    )
                });
                group.into_iter().map(|(_, path)| path).collect()
            })
            .collect();
        groups.sort_by_key(|group| group.iter().filter_map(|p| position.get(p)).min().copied());
        let count: usize = groups.iter().map(Vec::len).sum();
        let message = format!(
            "{count} {} in {} group{}",
            if similar { "similar images" } else { "identical files" },
            groups.len(),
            if groups.len() == 1 { "" } else { "s" }
        );
        let groups = groups
            .into_iter()
            .enumerate()
            .flat_map(|(g, paths)| {
                paths.into_iter().enumerate().map(move |(i, p)| (p, (g as u32, i as u32)))
            })
            .collect();
        self.folder_index.duplicates = Some(DuplicateView { similar, groups });
        PopupOutcome::RebuildAndToast(message)
    }

    /// Selects everything but the first image of each group.
    pub fn select_extra_copies(&mut self) {
        let index = &self.folder_index;
        let (Some(view), Some(ov)) = (&index.duplicates, self.overview.as_mut()) else { return };
        let mut seen = HashSet::new();
        let extra = index
            .items
            .iter()
            .filter(|p| view.groups.get(*p).is_some_and(|(group, _)| !seen.insert(*group)))
            .cloned()
            .collect();
        ov.ui.select(extra);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::config::AppConfig;
    use crate::core::metadata::RecentSelfWrite;
    use image::imageops::{resize, FilterType};
    use image::{Rgb, RgbImage};
    use std::fs;

    /// A smooth pattern that is different for every `seed`.
    fn picture(seed: u32) -> RgbImage {
        let s = seed as f32;
        RgbImage::from_fn(480, 320, |x, y| {
            let (x, y) = (x as f32 / 60.0, y as f32 / 60.0);
            let v = ((x * (1.0 + s * 0.7) + s).sin() + (y * (1.3 + s * 0.4) - s * 2.0).cos()) * 60.0 + 128.0;
            Rgb([v as u8, (v * 0.8) as u8, (255.0 - v) as u8])
        })
    }

    fn sorted(groups: Vec<Vec<PathBuf>>) -> Vec<Vec<String>> {
        let mut out: Vec<Vec<String>> = groups
            .iter()
            .map(|g| {
                let mut names: Vec<String> =
                    g.iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
                names.sort();
                names
            })
            .collect();
        out.sort();
        out
    }

    #[test]
    fn copies_are_found_and_different_images_are_not() {
        let dir = std::env::temp_dir().join(format!("imgview_dupes_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        for seed in 0..6 {
            picture(seed).save(dir.join(format!("p{seed}.png"))).unwrap();
        }
        fs::copy(dir.join("p1.png"), dir.join("copy of p1.png")).unwrap();
        // Smaller and compressed; and the JPEG a camera saves next to a RAW.
        resize(&picture(2), 300, 200, FilterType::Triangle).save(dir.join("p2 small.jpg")).unwrap();
        picture(3).save(dir.join("p3.jpg")).unwrap();
        for i in 0..2 {
            RgbImage::from_pixel(300, 200, Rgb([i, 0, 0])).save(dir.join(format!("blank{i}.png"))).unwrap();
        }
        let mut paths: Vec<PathBuf> = fs::read_dir(&dir).unwrap().flatten().map(|e| e.path()).collect();
        // The same file under another path must never count as a copy.
        paths.push(dir.join(".").join("p4.png"));
        paths.push(dir.join("missing.png"));
        let files = candidates(paths);
        assert_eq!(files.len(), 11);
        let go = AtomicBool::new(false);
        assert_eq!(sorted(find_identical(&files, &go, &|_, _| ())), [["copy of p1.png", "p1.png"]]);
        assert_eq!(
            sorted(find_similar(&files, decode_overview_thumbnail, &go, &|_, _| ())),
            [["copy of p1.png", "p1.png"], ["p2 small.jpg", "p2.png"]]
        );
        // Neither must a hard link, or this computer's own network share.
        let mut group = vec![dir.join("p1.png"), dir.join("copy of p1.png"), dir.join("link.png")];
        fs::hard_link(&group[0], &group[2]).unwrap();
        #[cfg(windows)]
        {
            let local = dir.canonicalize().unwrap().to_string_lossy().into_owned();
            let drive = local.trim_start_matches(r"\\?\").replacen(':', "$", 1);
            let shared = PathBuf::from(format!(r"\\localhost\{drive}\p1.png"));
            // Only where administrators have access to it.
            if shared.exists() {
                group.push(shared);
            }
        }
        drop_aliases(&mut group);
        assert_eq!(group, [dir.join("p1.png"), dir.join("copy of p1.png")]);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn groups_start_with_the_best_image_and_vanish_with_their_copies() {
        let mut core = AppCore::new(AppConfig::default(), RecentSelfWrite::default(), None, false);
        let names = ["a.jpg", "b.jpg", "c.jpg", "d.jpg", "e.jpg"].map(PathBuf::from);
        core.folder_index.set_items(PathBuf::from("."), names.to_vec(), None);
        core.rating_cache.insert("c.jpg".into(), ImageRatingMeta { rating: 3, ..Default::default() });
        core.rating_cache
            .insert("e.jpg".into(), ImageRatingMeta { pick_label: PICK_REJECTED, ..Default::default() });
        core.duplicate_search = Some(DuplicateSearch { id: 7, cancelled: Arc::default() });
        let groups = vec![
            vec![(9, "e.jpg".into()), (1, "b.jpg".into())],
            vec![(5, "a.jpg".into()), (1, "c.jpg".into()), (6, "d.jpg".into())],
        ];
        assert_eq!(core.show_duplicates(6, true, groups.clone()), PopupOutcome::Redraw, "outdated");
        assert!(matches!(core.show_duplicates(7, true, groups), PopupOutcome::RebuildAndToast(_)));
        core.folder_index.rebuild_filtered_items(&core.rating_cache, None);
        let shown = |core: &AppCore| -> Vec<String> {
            core.folder_index.items.iter().map(|p| core.folder_index.card_name(p)).collect()
        };
        assert_eq!(shown(&core), ["#1 c.jpg", "#1 d.jpg", "#1 a.jpg", "#2 b.jpg", "#2 e.jpg"]);

        core.folder_index.remove_paths(&HashSet::from([PathBuf::from("e.jpg")]));
        core.folder_index.rebuild_filtered_items(&core.rating_cache, None);
        assert_eq!(shown(&core), ["#1 c.jpg", "#1 d.jpg", "#1 a.jpg"]);
    }
}

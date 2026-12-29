//! Bursts shown as one image in the library (`stack_bursts`, off by default). Photos belong
//! together if the same camera took them within a second of each other *and* they look alike. Time
//! alone is never enough, and in doubt they stay apart.
//!
//! The library thread finds the bursts; what is hidden is decided after filtering. So a closed
//! stack never contains anything that the filter leaves out. File operations on it include all its
//! photos, ratings and tags only go to the one that is shown.

use crate::core::app::AppCore;
use crate::core::decode::{contain_decoder_panic, read_exif_fields};
use crate::core::dates::day_number;
use crate::core::duplicates::{fingerprint, look_alike, Fingerprint};
use crate::core::folder::FolderIndex;
use crate::core::metadata::{ImageRatingMeta, PICK_REJECTED};
use crate::core::overview::{base_len, fold_name, FileOp};
use crate::core::thumbnails::decode_overview_thumbnail;
use crate::core::ui::{DipRect, GalleryItemLayout};
use crate::core::video::{badge_text, is_video};
use serde::{Deserialize, Serialize};
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// Longest time between two photos of a burst.
const MAX_GAP_MS: i64 = 1000;
/// Bits of the fingerprint in which a photo may differ from the one before. Measured with real
/// photos: a slightly moved camera or subject changes up to about 25, another photo at least 39.
const MAX_STEP: u32 = 24;
/// And from the first one, so that panning doesn't lead to something else entirely.
const MAX_DRIFT: u32 = 36;

/// What has to be read from a photo to compare it with its neighbours.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Look {
    /// Part of the second in which it was taken. Not all cameras write it.
    #[serde(rename = "t", default, skip_serializing_if = "Option::is_none")]
    ms: Option<u16>,
    /// `None`: blank or can't be decoded.
    #[serde(rename = "p", default, skip_serializing_if = "Option::is_none")]
    print: Option<Fingerprint>,
}

/// Blocking. `None` if the file can't be opened at the moment.
pub fn read_look(path: &Path) -> Option<Look> {
    std::fs::File::open(path).ok()?;
    let read = || {
        let fields = read_exif_fields(path, None);
        let ms = fields.iter().find(|f| f.tag == exif::Tag::SubSecTimeOriginal).and_then(|f| match &f.value {
            exif::Value::Ascii(text) => milliseconds(text.first()?),
            _ => None,
        });
        Look { ms, print: decode_overview_thumbnail(path, 192).as_ref().and_then(fingerprint) }
    };
    Some(contain_decoder_panic(Look { ms: None, print: None }, read))
}

/// `"5"` is half a second, just like `"500"`.
fn milliseconds(text: &[u8]) -> Option<u16> {
    let digits: Vec<u8> = text.iter().copied().take_while(u8::is_ascii_digit).collect();
    let padded = digits.iter().copied().chain([b'0'; 2]).take(3);
    (!digits.is_empty()).then(|| padded.fold(0, |ms, d| ms * 10 + u16::from(d - b'0')))
}

/// What the library knows about a photo.
pub struct Frame<'a> {
    pub name: &'a str,
    pub camera: &'a str,
    pub taken: &'a str,
    pub look: Option<&'a Look>,
}

/// One press of the shutter: a photo, or RAW and JPEG.
struct Shot<'a> {
    files: Vec<usize>,
    camera: &'a str,
    /// Only good for comparing times of the same day.
    seconds: i64,
    look: Option<&'a Look>,
}

impl Shot<'_> {
    fn ms(&self) -> Option<i64> {
        Some(self.seconds * 1000 + i64::from(self.look?.ms?))
    }

    fn is_soon_after(&self, earlier: &Self) -> bool {
        let gap = match (earlier.ms(), self.ms()) {
            (Some(a), Some(b)) => b - a,
            _ => (self.seconds - earlier.seconds) * 1000,
        };
        self.camera == earlier.camera && (0..=MAX_GAP_MS).contains(&gap)
    }

    fn looks_like(&self, other: &Self, max_bits: u32) -> bool {
        let print = |shot: &Self| shot.look.and_then(|l| l.print);
        matches!((print(self), print(other)), (Some(a), Some(b)) if look_alike(&a, &b, max_bits))
    }
}

/// The photos of one folder in the order they were taken. `frames` are in the order of their names.
fn shots<'a>(frames: &[Frame<'a>]) -> Vec<Shot<'a>> {
    let mut out: Vec<Shot> = Vec::new();
    let mut known: HashMap<(&str, &str, String), usize> = HashMap::new();
    for (i, frame) in frames.iter().enumerate() {
        // Without a camera, the date may just be that of the file.
        let part = |range| frame.taken.get(range).and_then(|t: &str| t.parse::<i64>().ok());
        let (false, Some(h), Some(m), Some(s)) =
            (frame.camera.is_empty(), part(11..13), part(14..16), part(17..19))
        else {
            continue;
        };
        let mut base = fold_name(frame.name.as_ref());
        base.truncate(base_len(Path::new(&base)));
        let at = *known.entry((frame.camera, frame.taken, base)).or_insert(out.len());
        if at == out.len() {
            let seconds = i64::from(day_number(frame.taken)) * 86_400 + h * 3600 + m * 60 + s;
            out.push(Shot { files: Vec::new(), camera: frame.camera, seconds, look: None });
        }
        out[at].files.push(i);
        out[at].look = out[at].look.or(frame.look);
    }
    out.sort_by_key(|s| (s.camera, s.seconds, s.look.and_then(|l| l.ms)));
    out
}

/// The photos that could belong to a burst but haven't been looked at yet.
pub fn to_look_at(frames: &[Frame]) -> Vec<usize> {
    let shots = shots(frames);
    let mut out: Vec<usize> = shots
        .windows(2)
        .filter(|pair| pair[0].camera == pair[1].camera && pair[1].seconds - pair[0].seconds <= 1)
        .flatten()
        .filter(|shot| shot.look.is_none())
        .map(|shot| shot.files[0])
        .collect();
    out.dedup();
    out
}

/// The bursts among the photos of one folder.
pub fn find_bursts(frames: &[Frame]) -> Vec<Vec<usize>> {
    let mut runs: Vec<Vec<Shot>> = Vec::new();
    for shot in shots(frames) {
        match runs.last_mut() {
            Some(run)
                if shot.is_soon_after(&run[run.len() - 1])
                    && shot.looks_like(&run[run.len() - 1], MAX_STEP)
                    && shot.looks_like(&run[0], MAX_DRIFT) =>
            {
                run.push(shot);
            }
            _ => runs.push(vec![shot]),
        }
    }
    runs.iter()
        // Copies of one photo have exactly the same time.
        .filter(|run| run.windows(2).any(|w| w[0].ms().is_none() || w[0].ms() != w[1].ms()))
        .map(|run| run.iter().flat_map(|shot| shot.files.iter().copied()).collect())
        .collect()
}

/// Which photos of the visible list are represented by another one.
#[derive(Debug, Clone, Default)]
pub struct Stacks {
    /// Photo -> number of its burst.
    pub bursts: HashMap<PathBuf, u32>,
    /// Shown photo -> the others of its burst.
    closed: HashMap<PathBuf, Vec<PathBuf>>,
    /// Photos of the stacks that the user has opened.
    opened: HashSet<PathBuf>,
    /// Place of a photo in its open stack, and the size of that.
    places: HashMap<PathBuf, (usize, usize)>,
}

impl Stacks {
    /// The photos hidden behind this one.
    pub fn behind(&self, path: &Path) -> &[PathBuf] {
        self.closed.get(path).map_or(&[], Vec::as_slice)
    }

    pub fn hidden_count(&self) -> usize {
        self.hidden_behind(|_| true)
    }

    pub fn hidden_behind(&self, is_meant: impl Fn(&Path) -> bool) -> usize {
        self.closed.iter().filter(|(shown, _)| is_meant(shown)).map(|(_, others)| others.len()).sum()
    }

    pub fn is_open(&self, path: &Path) -> bool {
        self.places.contains_key(path)
    }

    pub fn is_stack(&self, path: &Path) -> bool {
        self.is_open(path) || self.closed.contains_key(path)
    }

    pub fn rename(&mut self, renamed: impl Fn(&PathBuf) -> PathBuf) {
        self.bursts = self.bursts.iter().map(|(p, id)| (renamed(p), *id)).collect();
        self.closed = self
            .closed
            .iter()
            .map(|(p, others)| (renamed(p), others.iter().map(&renamed).collect()))
            .collect();
        self.opened = self.opened.iter().map(&renamed).collect();
        self.places = self.places.iter().map(|(p, place)| (renamed(p), *place)).collect();
    }

    /// If a shown photo is gone, the next one of its burst takes its place in `items`.
    pub(crate) fn drop_removed(&mut self, items: &mut [PathBuf], is_removed: impl Fn(&PathBuf) -> bool) {
        self.bursts.retain(|p, _| !is_removed(p));
        self.opened.retain(|p| !is_removed(p));
        self.places.retain(|p, _| !is_removed(p));
        let gone: HashSet<PathBuf> = self.closed.keys().filter(|p| is_removed(p)).cloned().collect();
        let mut slots: HashMap<PathBuf, &mut PathBuf> =
            items.iter_mut().filter(|p| gone.contains(*p)).map(|p| (p.clone(), p)).collect();
        for (shown, mut others) in std::mem::take(&mut self.closed) {
            others.retain(|p| !is_removed(p));
            if !is_removed(&shown) {
                if !others.is_empty() {
                    self.closed.insert(shown, others);
                }
            } else if !others.is_empty()
                && let Some(slot) = slots.remove(&shown)
            {
                let next = others.remove(0);
                slot.clone_from(&next);
                if !others.is_empty() {
                    self.closed.insert(next, others);
                }
            }
        }
    }

    /// Shows a hidden photo in place of the one that stands for it, which is returned.
    pub(crate) fn bring_to_front(&mut self, path: &Path) -> Option<PathBuf> {
        let shown = self.closed.iter().find(|(_, others)| others.iter().any(|p| p == path))?.0.clone();
        let mut others = self.closed.remove(&shown)?;
        for p in others.iter_mut().filter(|p| *p == path) {
            p.clone_from(&shown);
        }
        self.closed.insert(path.to_path_buf(), others);
        Some(shown)
    }
}

impl FolderIndex {
    /// Leaves one photo of each closed stack in the visible list: the one that is open, or the one
    /// the user likes best.
    pub(crate) fn stack_bursts(&mut self, ratings: &HashMap<PathBuf, ImageRatingMeta>, active: Option<&Path>) {
        let stacks = &mut self.stacks;
        let before = std::mem::take(&mut stacks.closed);
        stacks.places.clear();
        if stacks.bursts.is_empty() || self.duplicates.is_some() {
            return;
        }
        let mut groups: HashMap<u32, Vec<usize>> = HashMap::new();
        for (i, path) in self.items.iter().enumerate() {
            if let Some(id) = stacks.bursts.get(path) {
                groups.entry(*id).or_default().push(i);
            }
        }
        let mut hidden = vec![false; self.items.len()];
        let unread = ImageRatingMeta::default();
        for group in groups.into_values().filter(|g| g.len() > 1) {
            let paths = || group.iter().map(|&i| &self.items[i]);
            if paths().any(|p| stacks.opened.contains(p)) {
                stacks.opened.extend(paths().cloned());
                stacks.places.extend(paths().enumerate().map(|(n, p)| (p.clone(), (n + 1, group.len()))));
                continue;
            }
            let best = group.iter().copied().min_by_key(|&i| {
                let path = &self.items[i];
                let meta = ratings.get(path).unwrap_or(&unread);
                // Doesn't change just because the shown one gets another rating.
                let was_shown = before.get(path).is_some_and(|others| others.len() + 1 >= group.len());
                let rejected = meta.pick_label == PICK_REJECTED;
                let pick = if rejected { 0 } else { meta.pick_label };
                (active != Some(path.as_path()), !was_shown, rejected, Reverse((pick, meta.rating)))
            });
            let Some(best) = best else { continue };
            let others: Vec<usize> = group.iter().copied().filter(|&i| i != best).collect();
            for &i in &others {
                hidden[i] = true;
            }
            let others = others.into_iter().map(|i| self.items[i].clone()).collect();
            stacks.closed.insert(self.items[best].clone(), others);
        }
        let mut hidden = hidden.into_iter();
        self.items.retain(|_| hidden.next() != Some(true));
    }

    /// Mark in the corner of a card: the number of photos of a closed stack, or the place in an
    /// open one.
    pub fn stack_badge(&self, card: &GalleryItemLayout, path: &Path) -> Option<(DipRect, String)> {
        let label = match self.stacks.places.get(path) {
            Some((place, count)) => format!("{place}/{count} ▾"),
            None => format!("{} ▸", self.stacks.closed.get(path)?.len() + 1),
        };
        Some(place_badge(card, label))
    }

    /// The mark of a stack or a video.
    pub fn card_badge(&self, card: &GalleryItemLayout, path: &Path) -> Option<(DipRect, String)> {
        let video = || is_video(path).then(|| place_badge(card, badge_text(path)));
        self.stack_badge(card, path).or_else(video)
    }
}

fn place_badge(card: &GalleryItemLayout, label: String) -> (DipRect, String) {
    let w = 10.0 + 6.0 * label.chars().count() as f32;
    // Left of the dot for accepted and rejected photos.
    let right = card.thumb_rect.right - 14.0;
    (DipRect::new(right - w, card.thumb_rect.top + 3.0, w, 16.0), label)
}

impl AppCore {
    /// Turns stacks on or off and returns what to tell the user. The visible list has to be
    /// rebuilt afterwards.
    pub fn toggle_bursts(&mut self) -> &'static str {
        self.config.stack_bursts = !self.config.stack_bursts;
        self.save_config();
        self.folder_index.stacks = Stacks::default();
        let in_library = self.resort_library();
        match (self.config.stack_bursts, in_library) {
            (false, _) => "All photos of a burst are shown",
            (true, true) => "Bursts are shown as one image as soon as they are found",
            (true, false) => "Bursts are shown as one image in the library",
        }
    }

    /// The photo whose stack the user means: the one that is viewed or chosen in the grid.
    pub(crate) fn focused_stack(&self) -> Option<PathBuf> {
        let path = if self.overview.is_some() { self.overview_focused_path() } else { self.current_path.clone() };
        path.filter(|p| self.folder_index.stacks.is_stack(p))
    }

    /// Opens or closes the stack of the card `index`, or of the current photo. Returns why if there
    /// is none. The visible list has to be rebuilt afterwards.
    pub fn toggle_stack(&mut self, index: Option<usize>) -> Result<(), &'static str> {
        let path = match index {
            Some(i) => self.folder_index.items.get(i).cloned(),
            None => self.focused_stack(),
        };
        let Some(path) = path.filter(|p| self.folder_index.stacks.is_stack(p)) else {
            return Err(match (self.config.stack_bursts, self.library.is_some()) {
                (_, false) => "Bursts are only shown as one image in the library",
                (false, true) => "Turn on Stack Bursts first, in the menu or with its shortcut",
                (true, true) => "This photo isn't part of a burst",
            });
        };
        // Its shortcut then closes it again.
        if let (Some(index), Some(ov)) = (index, self.overview.as_mut()) {
            ov.ui.focus(&self.folder_index.items, index);
        }
        let stacks = &mut self.folder_index.stacks;
        if let Some(others) = stacks.closed.get(&path) {
            stacks.opened.extend(others.iter().cloned());
            stacks.opened.insert(path);
            return Ok(());
        }
        let id = stacks.bursts.get(&path).copied();
        let bursts = &stacks.bursts;
        stacks.opened.retain(|p| bursts.get(p).copied() != id);
        self.resort_shown();
        // What was chosen in the stack is now the photo that stands for it.
        let stacks = &self.folder_index.stacks;
        let fronts: HashMap<&PathBuf, &PathBuf> =
            stacks.closed.iter().flat_map(|(front, others)| others.iter().map(move |p| (p, front))).collect();
        let shown = |p: &PathBuf| fronts.get(p).map_or_else(|| p.clone(), |front| (*front).clone());
        if let Some(ov) = self.overview.as_mut() {
            ov.ui.rename(shown);
        }
        Ok(())
    }

    /// The images chosen in the grid, with those in closed stacks.
    pub(crate) fn chosen_with_stacked(&self) -> Result<Vec<PathBuf>, &'static str> {
        let paths = self.overview_targets_ready()?;
        let index = &self.folder_index;
        if index.stacks.closed.is_empty() {
            return Ok(paths);
        }
        // Each stack in the usual order, for example to number the photos.
        let position: HashMap<&PathBuf, usize> = index
            .all_items
            .iter()
            .enumerate()
            .filter(|(_, p)| index.stacks.bursts.contains_key(*p))
            .map(|(i, p)| (p, i))
            .collect();
        let paths: Vec<PathBuf> = paths
            .into_iter()
            .flat_map(|p| {
                let mut all = index.stacks.behind(&p).to_vec();
                all.push(p);
                all.sort_by_key(|p| position.get(p).copied());
                all
            })
            .collect();
        if self.is_library_choice_unsafe(&paths) {
            return Err("Still checking these files for changes, try again in a moment");
        }
        Ok(paths)
    }

    /// `op` without the photos that are hidden in closed stacks, and how many those are.
    pub(crate) fn without_stacked(&self, op: &FileOp) -> (FileOp, usize) {
        let index = &self.folder_index;
        let all: HashSet<&PathBuf> = op.paths.iter().collect();
        let mut hidden: HashSet<&Path> = HashSet::new();
        let mut count = 0;
        // Only the photo itself is affected if it is viewed.
        for path in op.paths.iter().flat_map(|p| index.stacks.behind(p)).filter(|p| all.contains(p)) {
            count += 1;
            hidden.insert(path);
            hidden.extend(index.partner(path));
        }
        let shown = op.paths.iter().filter(|p| !hidden.contains(p.as_path())).cloned().collect();
        (self.file_op(op.kind.clone(), shown), count)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::core::config::AppConfig;
    use crate::core::metadata::RecentSelfWrite;
    use crate::core::overview::{FileOpKind, OverviewState};
    use crate::core::popup::PopupOutcome;
    use crate::core::ui::TextKey;
    use exif::{experimental::Writer, Field, In, Tag, Value};
    use image::{Rgb, RgbImage};

    /// A scene that is different for every `subject`; `shift` moves the camera a little.
    pub(crate) fn scene(subject: u32, shift: f32) -> RgbImage {
        let s = subject as f32;
        RgbImage::from_fn(480, 320, |x, y| {
            let (x, y) = (x as f32 / 60.0 + shift, y as f32 / 60.0);
            let v = ((x * (1.0 + s * 0.7) + s).sin() + (y * (1.3 + s * 0.4) - s * 2.0).cos()) * 60.0;
            Rgb([(v + 128.0) as u8, (v * 0.8 + 100.0) as u8, (127.0 - v) as u8])
        })
    }

    /// Saves `image` as a camera would. `taken`: `2026:05:01 12:30:00.25`, the fraction is optional.
    pub(crate) fn save_photo(path: &Path, image: &RgbImage, taken: &str) {
        let (time, fraction) = taken.split_once('.').unwrap_or((taken, ""));
        let text = |tag, text: &str| Field {
            tag,
            ifd_num: In::PRIMARY,
            value: Value::Ascii(vec![text.as_bytes().to_vec()]),
        };
        let mut fields = vec![text(Tag::Model, "X100V"), text(Tag::DateTimeOriginal, time)];
        if !fraction.is_empty() {
            fields.push(text(Tag::SubSecTimeOriginal, fraction));
        }
        let mut writer = Writer::new();
        fields.iter().for_each(|f| writer.push_field(f));
        let mut tiff = std::io::Cursor::new(Vec::new());
        writer.write(&mut tiff, false).unwrap();
        let tiff = tiff.into_inner();
        let mut jpeg = std::io::Cursor::new(Vec::new());
        image.write_to(&mut jpeg, image::ImageFormat::Jpeg).unwrap();
        let mut out = vec![0xFF, 0xD8, 0xFF, 0xE1];
        out.extend((tiff.len() as u16 + 8).to_be_bytes());
        out.extend(b"Exif\0\0");
        out.extend(tiff);
        out.extend(&jpeg.into_inner()[2..]);
        std::fs::write(path, out).unwrap();
    }

    fn look(subject: u32, shift: f32, ms: Option<u16>) -> Look {
        let rgba = image::DynamicImage::from(scene(subject, shift)).into_rgba8();
        let (width, height) = rgba.dimensions();
        let bgra = rgba.into_raw();
        let thumb = crate::core::thumbnails::DecodedThumbnail {
            path: PathBuf::new(),
            width,
            height,
            bgra,
            has_alpha: false,
        };
        Look { ms, print: fingerprint(&thumb) }
    }

    /// Names of the photos in each burst. A photo is `(name, second, look)`.
    fn bursts_of(photos: &[(&str, u32, Look)]) -> Vec<Vec<String>> {
        let times: Vec<String> = photos.iter().map(|p| format!("2026/05/01 12:30:{:02}", p.1)).collect();
        let frames: Vec<Frame> = photos
            .iter()
            .zip(&times)
            .map(|((name, _, look), taken)| Frame { name, camera: "X100V", taken, look: Some(look) })
            .collect();
        let bursts = find_bursts(&frames).into_iter();
        bursts.map(|b| b.into_iter().map(|i| photos[i].0.to_string()).collect()).collect()
    }

    #[test]
    fn only_photos_that_look_alike_and_follow_quickly_belong_together() {
        assert_eq!([&b"5"[..], b"05", b"123456", b"14\0", b" "].map(milliseconds), [
            Some(500), Some(50), Some(123), Some(140), None
        ]);
        let at = |ms| Some(ms);
        // Another subject right after the first one, taken within the same second.
        let photos = [
            ("1.jpg", 10, look(1, 0.0, at(0))),
            ("2.jpg", 10, look(1, 0.05, at(100))),
            ("3.jpg", 10, look(1, 0.1, at(200))),
            ("4.jpg", 10, look(2, 0.0, at(300))),
            ("5.jpg", 10, look(2, 0.05, at(400))),
        ];
        assert_eq!(bursts_of(&photos), [vec!["1.jpg", "2.jpg", "3.jpg"], vec!["4.jpg", "5.jpg"]]);

        // The same subject, but more than a second later.
        let late = [("1.jpg", 10, look(1, 0.0, at(900))), ("2.jpg", 12, look(1, 0.0, at(0)))];
        assert!(bursts_of(&late).is_empty());
        let soon = [("1.jpg", 10, look(1, 0.0, at(900))), ("2.jpg", 11, look(1, 0.0, at(800)))];
        assert_eq!(bursts_of(&soon).len(), 1);
        // Not every camera writes fractions of seconds.
        let coarse = [("1.jpg", 10, look(1, 0.0, None)), ("2.jpg", 10, look(1, 0.05, None))];
        assert_eq!(bursts_of(&coarse).len(), 1);

        // RAW and JPEG are one photo, and so are a photo and its edited copy.
        let single = [("1.cr3", 10, look(1, 0.0, None)), ("1.jpg", 10, look(1, 0.0, None))];
        assert!(bursts_of(&single).is_empty());
        let copy = [("1.jpg", 10, look(1, 0.0, at(5))), ("1-edit.jpg", 10, look(1, 0.0, at(5)))];
        assert!(bursts_of(&copy).is_empty());
        // Blank or unreadable: in doubt, no stack.
        let blank = Look { ms: None, print: None };
        assert!(bursts_of(&[("1.jpg", 10, blank.clone()), ("2.jpg", 10, blank)]).is_empty());
    }

    #[test]
    fn panning_never_leads_to_a_stack_of_different_pictures() {
        let photos: Vec<(String, Look)> =
            (0..60).map(|i| (format!("{i:02}.jpg"), look(1, i as f32 * 0.12, Some(i * 16)))).collect();
        let photos: Vec<(&str, u32, Look)> =
            photos.iter().map(|(name, look)| (name.as_str(), 10, look.clone())).collect();
        let bursts = bursts_of(&photos);
        assert!(bursts.len() > 1, "{bursts:?}");
        let print = |name: &String| photos.iter().find(|p| p.0 == name).unwrap().2.print.unwrap();
        for burst in &bursts {
            assert!(burst.iter().all(|name| look_alike(&print(&burst[0]), &print(name), MAX_DRIFT)));
        }
    }

    /// A grid with the bursts `a1`–`a4` and `b1`–`b2`, and `c`.
    pub(crate) fn grid() -> AppCore {
        let mut core = AppCore::new(AppConfig::default(), RecentSelfWrite::default(), None, false);
        let names = ["a1", "a2", "a3", "a4", "b1", "b2", "c"].map(PathBuf::from);
        core.folder_index.set_items(PathBuf::from("."), names.to_vec(), None);
        core.folder_index.stacks.bursts = names[..6]
            .iter()
            .enumerate()
            .map(|(i, p)| (p.clone(), u32::from(i > 3)))
            .collect();
        for name in names {
            core.rating_cache.insert(name, ImageRatingMeta::default());
        }
        core.overview = Some(Box::new(crate::core::app::OverviewCore {
            ui: OverviewState::default(),
            thumbs: crate::core::thumbnails::ThumbnailScheduler::new(128, || {}),
            thumb_dim: 128,
            undo: Vec::new(),
            ratings_left: 0,
            rebuild_due: false,
        }));
        core.resort_shown();
        core
    }

    fn shown(core: &AppCore) -> Vec<&str> {
        core.folder_index.items.iter().map(|p| p.to_str().unwrap()).collect()
    }

    fn rate(core: &mut AppCore, name: &str, rating: u8) {
        core.rating_cache.insert(name.into(), ImageRatingMeta { rating, ..Default::default() });
    }

    #[test]
    fn a_stack_shows_the_best_photo_and_opens_in_place() {
        let mut core = grid();
        assert_eq!(shown(&core), ["a1", "b1", "c"]);
        assert_eq!(core.folder_index.total(), 3);
        core.toggle_stack(Some(0)).unwrap();
        core.resort_shown();
        assert_eq!(shown(&core), ["a1", "a2", "a3", "a4", "b1", "c"]);
        core.toggle_stack(None).unwrap();
        core.resort_shown();
        assert_eq!(shown(&core), ["a1", "b1", "c"], "the shortcut is about the same stack");
        core.toggle_stack(None).unwrap();
        core.resort_shown();
        // Closing it again leaves the best one, which is then the selected one.
        rate(&mut core, "a3", 4);
        core.overview.as_mut().unwrap().ui.select_only(&core.folder_index.items, 1);
        core.toggle_stack(Some(1)).unwrap();
        core.resort_shown();
        assert_eq!(shown(&core), ["a3", "b1", "c"]);
        assert_eq!(core.overview_focused_path(), Some("a3".into()));
        // A lower rating doesn't exchange the photo that is being looked at.
        rate(&mut core, "a3", 0);
        rate(&mut core, "a4", 5);
        core.resort_shown();
        assert_eq!(shown(&core), ["a3", "b1", "c"]);
        assert!(core.toggle_stack(Some(2)).is_err(), "not part of a burst");

        // The one that is open is never hidden.
        core.folder_index.set_active_path(Path::new("a2"));
        assert_eq!((shown(&core), core.folder_index.current_index), (vec!["a2", "b1", "c"], Some(0)));
        core.current_path = Some("a4".into());
        core.resort_shown();
        assert_eq!(shown(&core), ["a4", "b1", "c"]);
    }

    #[test]
    fn a_stack_only_holds_what_the_filter_shows() {
        let mut core = grid();
        for name in ["a2", "a4", "b2"] {
            rate(&mut core, name, 5);
        }
        core.folder_index.search_query = "a".into();
        core.folder_index.filter.toggle(crate::core::folder::FilterOption::Star5);
        core.resort_shown();
        assert_eq!(shown(&core), ["a2"]);
        core.overview.as_mut().unwrap().ui.select_only(&core.folder_index.items, 0);
        assert_eq!(core.file_op_targets().unwrap(), ["a2", "a4"].map(PathBuf::from));
    }

    #[test]
    fn deleting_a_closed_stack_asks_and_names_the_number() {
        let mut core = grid();
        rate(&mut core, "a3", 1);
        core.folder_index.stacks.closed.clear();
        core.folder_index.items = core.folder_index.all_items.clone();
        core.resort_shown();
        assert_eq!(shown(&core)[0], "a3");
        core.overview.as_mut().unwrap().ui.select_only(&core.folder_index.items, 0);
        let paths = core.file_op_targets().unwrap();
        assert_eq!(paths, ["a1", "a2", "a3", "a4"].map(PathBuf::from), "in the usual order");
        let op = core.file_op(FileOpKind::Recycle, paths);
        assert!(core.asks_before_delete(&op));
        let texts = format!("{:?}", core.album_popup_panel(1000.0));
        assert!(texts.contains("Delete 4 images?") && texts.contains("not the 3 in closed stacks"), "{texts}");
        // The first answer is the careful one.
        let answer = core.popup_key(&TextKey::Enter);
        assert_eq!(answer, PopupOutcome::FileOp(core.file_op(FileOpKind::Recycle, vec!["a3".into()])));
        core.delete_confirmed = false;
        assert!(core.asks_before_delete(&op));
        core.popup_key(&TextKey::Down);
        assert_eq!(core.popup_key(&TextKey::Enter), PopupOutcome::FileOp(op.clone()));
        core.delete_confirmed = false;

        // What is visible is deleted without a question: single photos, and one that is viewed.
        let c = core.file_op(FileOpKind::Recycle, vec!["c".into()]);
        assert!(!core.asks_before_delete(&c));
        core.overview = None;
        core.current_path = Some("a3".into());
        let viewed = core.file_op_targets().unwrap();
        assert_eq!(viewed, [PathBuf::from("a3")]);
        let viewed = core.file_op(FileOpKind::Recycle, viewed);
        assert!(!core.asks_before_delete(&viewed));

        // The next one of the burst takes its place.
        core.folder_index.set_active_path(Path::new("a3"));
        let next = core.folder_index.remove_paths(&HashSet::from(["a3".into()]));
        assert_eq!((next, shown(&core)), (Some("a1".into()), vec!["a1", "b1", "c"]));
        assert_eq!(core.folder_index.stacks.behind(Path::new("a1")), ["a2", "a4"].map(PathBuf::from));
    }
}

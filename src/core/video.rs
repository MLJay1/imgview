//! Videos in the grids (`videos` in the settings). They are shown, opened with the default player
//! and moved, copied, renamed and deleted like images, but never decoded here and never written
//! to: ratings and tags go into an XMP sidecar. While a single image is viewed they are left out,
//! so stepping never stops at one.

use crate::core::catalog::short_hash;
use crate::core::dates::{civil_time, local_offset};
use crate::core::decode::is_supported_extension;
use crate::core::import::is_online_only;
use crate::core::thumbnails::DecodedThumbnail;
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Mutex;
use std::time::UNIX_EPOCH;

const EXTENSIONS: [&str; 20] = [
    "mp4", "mov", "avi", "mts", "m2ts", "mxf", "mkv", "crm", "3gp", "m4v", "wmv", "insv", "braw",
    "mpg", "360", "r3d", "webm", "mpeg", "3g2", "ogv",
];
/// More boxes than this in one place aren't from a camera.
const MAX_BOXES: usize = 4096;
/// Seconds between 1904, where these files start counting, and 1970.
const EPOCH_1904: u64 = 2_082_844_800;
const MAX_REMEMBERED: usize = 100_000;

/// Seconds by `short_hash` of the path, for the videos that have been drawn.
static LENGTHS: Mutex<Option<HashMap<u64, u32>>> = Mutex::new(None);

pub fn is_video(path: &Path) -> bool {
    path.extension().is_some_and(|e| EXTENSIONS.iter().any(|x| e.eq_ignore_ascii_case(x)))
}

/// Images and videos: whatever may have a sidecar.
pub fn is_media(path: &Path) -> bool {
    is_supported_extension(path) || is_video(path)
}

/// Whether the grids list this file, if they show videos.
pub fn is_listed(path: &Path, videos: bool) -> bool {
    is_supported_extension(path) || (videos && is_video(path))
}

#[derive(Debug, Default, PartialEq)]
struct Info {
    seconds: u32,
    /// Seconds since 1970, by whatever clock the camera used.
    created: Option<u64>,
    /// `2026/05/01 12:30:00` where it was taken, if the file says so.
    local: Option<String>,
}

struct Part {
    kind: [u8; 4],
    start: u64,
    end: u64,
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

fn u64_at(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_be_bytes(b.get(at..at + 8)?.try_into().ok()?))
}

/// The boxes between `at` and `end`; `start` and `end` of each are those of its content.
fn boxes(file: &mut File, mut at: u64, end: u64) -> io::Result<Vec<Part>> {
    let mut out = Vec::new();
    while out.len() < MAX_BOXES && at.saturating_add(8) <= end {
        file.seek(SeekFrom::Start(at))?;
        let mut head = [0u8; 16];
        file.read_exact(&mut head[..8])?;
        let (mut size, mut header) = (u64::from(u32_at(&head, 0).unwrap_or(0)), 8);
        if size == 1 {
            file.read_exact(&mut head[8..])?;
            (size, header) = (u64_at(&head, 8).unwrap_or(0), 16);
        } else if size == 0 {
            size = end - at;
        }
        let Some(next) = at.checked_add(size).filter(|next| size >= header && *next <= end) else { break };
        out.push(Part { kind: [head[4], head[5], head[6], head[7]], start: at + header, end: next });
        at = next;
    }
    Ok(out)
}

/// The content of a box that is expected to be small.
fn content(file: &mut File, b: &Part) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    file.seek(SeekFrom::Start(b.start))?;
    file.take((b.end - b.start).min(64 * 1024)).read_to_end(&mut out)?;
    Ok(out)
}

/// Length and creation time from the movie header.
fn read_header(b: &[u8], info: &mut Info) -> Option<()> {
    let (created, scale, length) = match b.first()? {
        1 => (u64_at(b, 4)?, u32_at(b, 20)?, u64_at(b, 24)?),
        _ => (u64::from(u32_at(b, 4)?), u32_at(b, 12)?, u64::from(u32_at(b, 16)?)),
    };
    info.created = created.checked_sub(EPOCH_1904).filter(|s| (1..1 << 34).contains(s));
    let unknown = length == u64::from(u32::MAX) || length == u64::MAX;
    if !unknown && scale > 0 {
        let scale = u64::from(scale);
        info.seconds = u32::try_from(length.saturating_add(scale / 2) / scale).unwrap_or(0);
    }
    Some(())
}

/// Apple devices also store the local time: `2026-05-01T12:30:00+0200`.
fn read_local_time(file: &mut File, meta: &Part) -> io::Result<Option<String>> {
    // In MP4 files, four more bytes come first.
    let mut parts = boxes(file, meta.start, meta.end)?;
    if !parts.iter().any(|b| &b.kind == b"keys") {
        parts = boxes(file, meta.start + 4, meta.end)?;
    }
    let find = |kind: &[u8; 4]| parts.iter().find(|b| &b.kind == kind);
    let (Some(keys), Some(values)) = (find(b"keys"), find(b"ilst")) else { return Ok(None) };
    let names = boxes(file, keys.start + 8, keys.end)?;
    let mut number = 0;
    for (i, name) in names.iter().enumerate() {
        if content(file, name)? == b"com.apple.quicktime.creationdate" {
            number = i as u32 + 1;
        }
    }
    let entry = boxes(file, values.start, values.end)?;
    let Some(entry) = entry.iter().find(|b| number > 0 && u32::from_be_bytes(b.kind) == number) else {
        return Ok(None);
    };
    let data = boxes(file, entry.start, entry.end)?;
    let Some(data) = data.iter().find(|b| &b.kind == b"data") else { return Ok(None) };
    let text = content(file, data)?;
    let text = String::from_utf8_lossy(text.get(8..).unwrap_or_default()).into_owned();
    let time = text.get(..19).filter(|t| t.is_ascii());
    Ok(time.map(|t| format!("{} {}", t[..10].replace('-', "/"), &t[11..])))
}

/// What the header of an MP4 or MOV file says, which is what nearly all cameras and phones write.
fn read_info(path: &Path) -> io::Result<Info> {
    let mut info = Info::default();
    let mut file = File::open(path)?;
    let end = file.metadata()?.len();
    let mut head = [0u8; 8];
    file.read_exact(&mut head)?;
    if !matches!(&head[4..], b"ftyp" | b"moov" | b"mdat" | b"wide" | b"free" | b"skip") {
        return Ok(info);
    }
    let Some(movie) = boxes(&mut file, 0, end)?.into_iter().find(|b| &b.kind == b"moov") else {
        return Ok(info);
    };
    for part in boxes(&mut file, movie.start, movie.end)? {
        match &part.kind {
            b"mvhd" => {
                let header = content(&mut file, &part)?;
                read_header(&header, &mut info);
            }
            b"meta" => info.local = read_local_time(&mut file, &part)?,
            _ => {}
        }
    }
    Ok(info)
}

/// When a video was taken, as text like for images. The clock in the file should be in UTC, but
/// many cameras write their local time. The date of the file, from when the recording ended, tells
/// which one it is.
pub fn date_taken(path: &Path) -> Option<String> {
    if is_online_only(&std::fs::metadata(path).ok()?) {
        return None;
    }
    let info = read_info(path).ok()?;
    if info.local.is_some() {
        return info.local;
    }
    let created = info.created?;
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    let written = modified.duration_since(UNIX_EPOCH).ok()?.as_secs();
    let offset = local_offset(created);
    let is_near = |start: i64| {
        let since = written as i64 - start;
        (-120..=i64::from(info.seconds) + 120).contains(&since)
    };
    let created = created as i64;
    let is_local = !is_near(created) && is_near(created - offset);
    Some(civil_time(if is_local { created } else { created + offset }))
}

/// The system's thumbnail, or a plain one if it has none. Also remembers the length. Blocking.
pub fn thumbnail(path: &Path, max_dim: u32) -> Option<DecodedThumbnail> {
    let online_only = is_online_only(&std::fs::metadata(path).ok()?);
    if !online_only {
        let seconds = read_info(path).map_or(0, |info| info.seconds);
        let mut lengths = LENGTHS.lock().unwrap_or_else(|e| e.into_inner());
        let lengths = lengths.get_or_insert_default();
        if lengths.len() >= MAX_REMEMBERED {
            lengths.clear();
        }
        lengths.insert(short_hash(path), seconds);
    }
    #[cfg(windows)]
    let found = (!online_only).then(|| crate::platform::windows::shell_thumb::load(path, max_dim)).flatten();
    #[cfg(not(windows))]
    let found = crate::platform::linux::shell_thumb::load(path, max_dim);
    found.or_else(|| {
        let (width, height) = (160, 90);
        let bgra = [48u8, 44, 42, 255].repeat((width * height) as usize);
        Some(DecodedThumbnail { path: path.to_path_buf(), width, height, bgra, has_alpha: false })
    })
}

/// "1:05", or "1:02:03" for more than an hour.
fn length_text(seconds: u32) -> String {
    let (h, m, s) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

/// The mark on the card of a video, with its length once that is known.
pub fn badge_text(path: &Path) -> String {
    let lengths = LENGTHS.lock().unwrap_or_else(|e| e.into_inner());
    match lengths.as_ref().and_then(|l| l.get(&short_hash(path))) {
        Some(&seconds) if seconds > 0 => format!("▶ {}", length_text(seconds)),
        _ => "▶".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::folder::{FolderIndex, GalleryFilter};
    use crate::core::metadata::{read_image_metadata, ImageRatingMeta};
    use std::path::PathBuf;
    use std::time::Duration;

    fn atom(kind: &[u8; 4], content: &[u8]) -> Vec<u8> {
        [&(content.len() as u32 + 8).to_be_bytes()[..], kind, content].concat()
    }

    fn movie(created: u64, seconds: u32, local: Option<&str>) -> Vec<u8> {
        let mut header = vec![0u8; 100];
        header[4..8].copy_from_slice(&((created + EPOCH_1904) as u32).to_be_bytes());
        header[12..16].copy_from_slice(&600u32.to_be_bytes());
        header[16..20].copy_from_slice(&(seconds * 600).to_be_bytes());
        let mut parts = atom(b"mvhd", &header);
        if let Some(local) = local {
            let name = b"com.apple.quicktime.creationdate";
            let keys = [&[0, 0, 0, 0, 0, 0, 0, 2][..], &atom(b"mdta", b"other"), &atom(b"mdta", name)].concat();
            let data = atom(b"data", &[&[0u8; 8][..], local.as_bytes()].concat());
            let values = atom(&2u32.to_be_bytes(), &data);
            parts.extend(atom(b"meta", &[atom(b"keys", &keys), atom(b"ilst", &values)].concat()));
        }
        // Cameras write the header after the recording.
        [atom(b"ftyp", b"mp42"), atom(b"mdat", &[7; 5000]), atom(b"moov", &parts)].concat()
    }

    struct Dir(PathBuf);
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn dir(name: &str) -> Dir {
        let dir = std::env::temp_dir().join(format!("imgview_video_{name}_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Dir(dir)
    }

    #[test]
    fn length_and_date_come_from_the_header() {
        let dir = dir("header");
        // 1 May 2026, 12:30:00.
        let noon = 1_777_638_600u64;
        let offset = local_offset(noon);
        let write = |name: &str, bytes: &[u8], ended: u64| {
            let path = dir.0.join(name);
            std::fs::write(&path, bytes).unwrap();
            let file = File::options().write(true).open(&path).unwrap();
            file.set_modified(UNIX_EPOCH + Duration::from_secs(ended)).unwrap();
            path
        };
        let real = (noon as i64 - offset) as u64;
        // A phone counts in UTC, a camera on its own clock: both were taken at half past twelve.
        let phone = write("phone.mp4", &movie(real, 65, None), real + 65);
        let camera = write("camera.MOV", &movie(noon, 3723, None), real + 3723);
        // Copied years later: nothing to compare with, so it counts as UTC.
        let copied = write("copied.mp4", &movie(real, 5, None), real + 90_000_000);
        for path in [&phone, &camera, &copied] {
            assert_eq!(date_taken(path).as_deref(), Some("2026/05/01 12:30:00"), "{path:?}");
        }
        let apple = write("apple.mov", &movie(real, 5, Some("2026-04-30T23:59:01+0900")), real);
        assert_eq!(date_taken(&apple).as_deref(), Some("2026/04/30 23:59:01"));

        assert!(thumbnail(&phone, 128).is_some_and(|t| t.bgra.len() as u32 == t.width * t.height * 4));
        assert!(thumbnail(&camera, 128).is_some());
        assert_eq!((badge_text(&phone), badge_text(&camera)), ("▶ 1:05".into(), "▶ 1:02:03".into()));

        // Nothing to find in these, and no endless loop either.
        for (name, bytes) in [("a.avi", &b"RIFF1234AVI LIST"[..]), ("b.mp4", b"\0\0\0\x08ftyp\0\0\0\0moov"), ("c.mp4", b"")] {
            let path = write(name, bytes, real);
            assert_eq!(date_taken(&path), None, "{name}");
            assert!(thumbnail(&path, 128).is_some(), "{name} still has a card");
        }
        let mut broken = movie(real, 5, Some("x"));
        for i in broken.len() - 280..broken.len() {
            let kept = std::mem::replace(&mut broken[i], 0xFF);
            let _ = read_info(&write("broken.mp4", &broken[..], real));
            broken[i] = kept;
        }
    }

    #[test]
    fn ratings_of_a_video_never_touch_it_or_the_sidecar_of_its_photo() {
        use crate::core::metadata::{write_image_metadata, MetaEdit};
        let dir = dir("sidecar");
        let video = dir.0.join("IMG_1.MOV");
        let photo_sidecar = dir.0.join("IMG_1.xmp");
        std::fs::write(&video, movie(1_777_638_600, 5, None)).unwrap();
        std::fs::write(&photo_sidecar, "<x:xmpmeta>of the photo</x:xmpmeta>").unwrap();
        let before = std::fs::read(&video).unwrap();
        let rated = ImageRatingMeta { rating: 4, ..Default::default() };
        let edit = MetaEdit::between(&ImageRatingMeta::default(), &rated);
        write_image_metadata(&video, &edit, true, true).unwrap();
        assert_eq!(read_image_metadata(&video).unwrap().rating, 4);
        assert_eq!(std::fs::read(&video).unwrap(), before);
        assert_eq!(std::fs::read_to_string(&photo_sidecar).unwrap(), "<x:xmpmeta>of the photo</x:xmpmeta>");
        assert!(dir.0.join("IMG_1.MOV.xmp").is_file());
    }

    #[test]
    fn stepping_never_stops_at_a_video() {
        let p = |name: &str| PathBuf::from(name);
        let all = vec![p("1.mp4"), p("2.jpg"), p("3.MOV"), p("4.jpg"), p("5.mkv")];
        let mut index = FolderIndex::default();
        let show = |index: &mut FolderIndex, grid: bool| {
            index.show_videos = grid;
            let items = (all.clone(), Default::default());
            index.set_items_with_filter(p("."), items, GalleryFilter::default(), &HashMap::new(), Some(&p("2.jpg")));
        };
        show(&mut index, false);
        assert_eq!((index.total(), index.display_position()), (2, Some((1, 2))));
        assert_eq!(index.step(1, true), Some(p("4.jpg")));
        assert_eq!(index.step(1, true), Some(p("2.jpg")));
        show(&mut index, true);
        assert_eq!((index.total(), index.items.len(), index.total_videos()), (5, 5, 3));
        // The image to go on with after deleting one is never a video.
        let gone = [p("2.jpg")].into_iter().collect();
        assert_eq!(index.remove_paths(&gone), Some(p("4.jpg")));
        let gone = [p("4.jpg")].into_iter().collect();
        assert_eq!(index.remove_paths(&gone), None);
    }
}

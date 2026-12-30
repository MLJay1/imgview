//! Saving rotations: writes the way an image is turned on the screen into its EXIF orientation. The
//! pixels are never touched, so nothing is lost however often an image is turned.

use crate::core::app::{AppCore, MetaEventEffects};
use crate::core::canvas::ViewTransform;
use crate::core::metadata::{
    add_orientation, atomic_write_file, detect_container, file_stamp, read_exif_xmp, same_metadata,
    untouched_parts, ContainerKind, MetadataWorker,
};
use crate::core::overview::plural;
use crate::core::xmp::Rdf;
use std::fs;
use std::path::{Path, PathBuf};

const TAG_ORIENTATION: u16 = 0x0112;
const TIFF_TYPE_SHORT: u16 = 3;
const XMP_ORIENTATION: &str = "tiff:Orientation";
const UNKNOWN_LAYOUT: &str = "Its metadata has an unknown layout, so the file was left unchanged";

/// Whether the way an image is turned can be stored in this kind of file. JPEG XL keeps it inside
/// the compressed image, and RAW files are never written to.
pub fn can_store_turn(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
        matches!(
            e.to_ascii_lowercase().as_str(),
            "jpg" | "jpeg" | "jpe" | "jfif" | "png" | "apng" | "webp"
        )
    })
}

// ============================================================================
// Files
// ============================================================================

/// Places inside an EXIF block that hold an orientation.
struct Orientation {
    value: u16,
    /// Of the image itself; `None` if it isn't stored.
    at: Option<usize>,
    /// Of the embedded thumbnail, if it says the same.
    thumbnail_at: Option<usize>,
    little_endian: bool,
}

fn find_orientation(tiff: &[u8]) -> Option<Orientation> {
    let little_endian = match tiff.get(..4)? {
        [b'I', b'I', 0x2A, 0x00] => true,
        [b'M', b'M', 0x00, 0x2A] => false,
        _ => return None,
    };
    let short = |at: usize| -> Option<u16> {
        let raw = tiff.get(at..at.checked_add(2)?)?.try_into().ok()?;
        Some(if little_endian { u16::from_le_bytes(raw) } else { u16::from_be_bytes(raw) })
    };
    let long = |at: usize| -> Option<usize> {
        let raw = tiff.get(at..at.checked_add(4)?)?.try_into().ok()?;
        Some(if little_endian { u32::from_le_bytes(raw) } else { u32::from_be_bytes(raw) } as usize)
    };
    // Position of the value and of the next directory. An entry of another type is not ours to change.
    let in_directory = |ifd: usize| -> Option<(Option<usize>, usize)> {
        let count = usize::from(short(ifd)?);
        let mut found = None;
        for i in 0..count {
            let entry = ifd + 2 + i * 12;
            if short(entry)? == TAG_ORIENTATION {
                if found.is_some() || short(entry + 2)? != TIFF_TYPE_SHORT || long(entry + 4)? != 1 {
                    return None;
                }
                found = Some(entry + 8);
            }
        }
        Some((found, long(ifd + 2 + count * 12)?))
    };
    let (at, next) = in_directory(long(4)?)?;
    // Everything else means "as stored", also for the decoder.
    let value = at.and_then(short).filter(|v| (1..=8).contains(v)).unwrap_or(1);
    let thumbnail_at = (next != 0)
        .then(|| in_directory(next))
        .flatten()
        .and_then(|(at, _)| at)
        .filter(|at| short(*at) == Some(value));
    Some(Orientation { value, at, thumbnail_at, little_endian })
}

/// Position of the digit of an orientation in an XMP packet. Some programs prefer it to EXIF.
fn find_xmp_orientation(xmp: &str) -> Option<usize> {
    let after = xmp.find(XMP_ORIENTATION)? + XMP_ORIENTATION.len();
    let rest = xmp.as_bytes().get(after..)?;
    let digit = rest.iter().position(|b| !matches!(b, b'=' | b'"' | b'\'' | b'>') && !b.is_ascii_whitespace())?;
    let ends = matches!(rest.get(digit + 1), Some(b'"' | b'\'' | b'<'));
    (rest[digit].is_ascii_digit() && ends).then_some(after + digit)
}

fn position_of(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    let first = *needle.first()?;
    let last = haystack.len().checked_sub(needle.len())?;
    (0..=last).find(|&i| haystack[i] == first && haystack[i..i + needle.len()] == *needle)
}

/// PNG protects every chunk with a checksum.
fn renew_png_checksums(bytes: &mut [u8]) {
    let mut pos = 8;
    while let Some(head) = bytes.get(pos..pos + 8) {
        let len = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as usize;
        let is_metadata = matches!(&head[4..], b"eXIf" | b"iTXt");
        let Some(end) = pos.checked_add(8 + len).filter(|end| end + 4 <= bytes.len()) else { return };
        if is_metadata {
            let sum = crc32fast::hash(&bytes[pos + 4..end]);
            bytes[end..end + 4].copy_from_slice(&sum.to_be_bytes());
        }
        pos = end + 4;
    }
}

/// `bytes`, an image file, with its orientation turned further by `turn`.
fn turned(path: &Path, bytes: &[u8], turn: ViewTransform) -> Result<Vec<u8>, String> {
    let kind = detect_container(bytes);
    if !matches!(kind, ContainerKind::Jpeg | ContainerKind::Png | ContainerKind::Webp) {
        return Err("This format can't hold a rotation".into());
    }
    let is_stored =
        |exif: &Option<Vec<u8>>| exif.as_deref().and_then(find_orientation).is_some_and(|o| o.at.is_some());
    let (exif, _) = read_exif_xmp(kind, bytes);
    if exif.as_deref().is_some_and(|e| find_orientation(e).is_none()) {
        return Err(UNKNOWN_LAYOUT.into());
    }
    // Only a file that has no orientation yet has to be put together again.
    let old = if is_stored(&exif) { bytes.to_vec() } else { add_orientation(path, kind, bytes)? };
    let (exif, xmp) = read_exif_xmp(kind, &old);
    let exif = exif.ok_or(UNKNOWN_LAYOUT)?;
    let found = find_orientation(&exif).ok_or(UNKNOWN_LAYOUT)?;
    let at = found.at.ok_or("There is no room for a rotation in its metadata")?;
    let value = ViewTransform::from_exif(found.value).then(turn).to_exif();

    let mut new = old.clone();
    let start = position_of(&old, &exif).ok_or(UNKNOWN_LAYOUT)?;
    let raw = if found.little_endian { value.to_le_bytes() } else { value.to_be_bytes() };
    for place in [Some(at), found.thumbnail_at].into_iter().flatten() {
        new[start + place..start + place + 2].copy_from_slice(&raw);
    }
    if let Some(xmp) = &xmp
        && let Some(digit) = find_xmp_orientation(xmp)
    {
        let start = position_of(&old, xmp.as_bytes()).ok_or(UNKNOWN_LAYOUT)?;
        new[start + digit] = b'0' + value as u8;
    }
    if kind == ContainerKind::Png {
        renew_png_checksums(&mut new);
    }

    // Before anything is replaced: the same image, the same ratings and tags, turned as wanted.
    let (new_exif, new_xmp) = read_exif_xmp(kind, &new);
    let as_wanted = new_exif.as_deref().and_then(find_orientation).is_some_and(|o| o.value == value);
    let in_xmp = new_xmp.as_deref().and_then(|x| Rdf::scan(x)?.value(XMP_ORIENTATION));
    let same_image = match (untouched_parts(kind, bytes), untouched_parts(kind, &new)) {
        (Some(a), Some(b)) => a == b,
        _ => false,
    };
    if as_wanted
        && same_image
        && in_xmp.is_none_or(|v| v == value.to_string())
        && same_metadata(kind, &old, &new)
    {
        Ok(new)
    } else {
        Err(UNKNOWN_LAYOUT.into())
    }
}

/// Turns an image file. The file date changes on purpose: that is how other programs notice that
/// their thumbnails are out of date.
pub(super) fn write_turn(path: &Path, turn: ViewTransform) -> Result<(), String> {
    let before = file_stamp(path);
    if before.is_none() {
        return Err("The image no longer exists".into());
    }
    let bytes = fs::read(path).map_err(|e| format!("Failed to read the file: {e}"))?;
    atomic_write_file(path, &turned(path, &bytes, turn)?, false, before)
}

// ============================================================================
// Window
// ============================================================================

/// What has happened to the rotations that are being saved.
#[derive(Debug, Default)]
pub struct TurnsBeingSaved {
    waiting: std::collections::HashMap<PathBuf, ViewTransform>,
    saved: usize,
    failed: Vec<(PathBuf, String)>,
    /// The window closes once all of them are saved.
    then_close: bool,
}

impl TurnsBeingSaved {
    pub fn is_empty(&self) -> bool {
        self.waiting.is_empty()
    }
}

impl AppCore {
    /// Images that are turned on the screen, but not in their files.
    pub fn unsaved_turns(&self) -> usize {
        let is_unsaved = |(path, turn): &(&PathBuf, &ViewTransform)| !turn.is_identity() && can_store_turn(path);
        self.user_transforms.iter().filter(is_unsaved).count()
    }

    /// Writes all rotations into the files. Returns what to tell the user.
    pub fn save_turns(&mut self, meta_worker: &MetadataWorker, file_op_busy: bool) -> String {
        if self.edits_blocked(file_op_busy) {
            return "Files are being changed, try again in a moment".into();
        }
        let mut started = 0;
        for (path, turn) in self.user_transforms.iter().filter(|(path, _)| can_store_turn(path)) {
            // Without what is on its way already.
            let waiting = self.turns_being_saved.waiting.get(path).copied().unwrap_or_default();
            let missing = waiting.inverse().then(*turn);
            if !missing.is_identity() {
                self.turns_being_saved.waiting.insert(path.clone(), *turn);
                meta_worker.enqueue_turn(path.clone(), missing);
                started += 1;
            }
        }
        if started > 0 {
            return format!("Saving the rotation of {}…", plural(started));
        }
        if self.user_transforms.values().any(|turn| !turn.is_identity()) && self.turns_being_saved.is_empty() {
            return "Only JPEG, PNG and WebP files can store a rotation".into();
        }
        "No unsaved rotations".into()
    }

    /// The same for "Save" in the question on closing. `true` if there is nothing to wait for.
    pub fn save_turns_and_close(&mut self, meta_worker: &MetadataWorker, file_op_busy: bool) -> (bool, String) {
        let message = self.save_turns(meta_worker, file_op_busy);
        self.turns_being_saved.then_close = !self.turns_being_saved.is_empty();
        (self.unsaved_turns() == 0, message)
    }

    /// A file has been turned, or not. Everything already decoded is turned along, so that nothing
    /// has to be loaded again.
    pub(crate) fn turn_written(
        &mut self,
        path: PathBuf,
        turn: ViewTransform,
        result: Result<(), String>,
        fx: &mut MetaEventEffects,
    ) {
        let saving = &mut self.turns_being_saved;
        if let Some(waiting) = saving.waiting.remove(&path) {
            let left = turn.inverse().then(waiting);
            if !left.is_identity() {
                saving.waiting.insert(path.clone(), left);
            }
        }
        match result {
            Ok(()) => {
                saving.saved += 1;
                if let Some(shown) = self.user_transforms.remove(&path) {
                    let left = turn.inverse().then(shown);
                    if !left.is_identity() {
                        self.user_transforms.insert(path.clone(), left);
                    }
                }
                if self.current_path.as_ref() == Some(&path)
                    && let Some(meta) = &mut self.current_meta
                {
                    meta.base_orientation = meta.base_orientation.then(turn);
                }
                self.ram_cache.turn_path(&path, turn);
                self.turn_compared(&path, turn);
                self.library_file_written(&path);
                fx.turned = Some((path, turn));
            }
            Err(error) => saving.failed.push((path, error)),
        }
        fx.update_title = true;
        fx.redraw = true;
        if !self.turns_being_saved.is_empty() {
            return;
        }
        let done = std::mem::take(&mut self.turns_being_saved);
        match done.failed.first() {
            None => {
                fx.toast = Some(format!("Saved the rotation of {}", plural(done.saved)));
                fx.close = done.then_close;
            }
            Some((path, error)) => {
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                let more = match done.failed.len() {
                    1 => String::new(),
                    n => format!(" and {} more", n - 1),
                };
                fx.warning = Some(format!("Not rotated: {name}{more}. {error}"));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::config::AppConfig;
    use crate::core::decode::decode_file;
    use crate::core::metadata::{read_image_metadata, write_image_metadata, MetaEdit, MetadataEvent, RecentSelfWrite};
    use crate::core::popup::PopupOutcome;
    use crate::core::thumbnails::try_extract_jpeg_exif_thumbnail;
    use crate::core::ui::TextKey;
    use std::sync::mpsc::{channel, Receiver};
    use std::time::Duration;

    const CW: ViewTransform = ViewTransform::ROTATE_CW;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("imgview_turn_{name}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn picture(path: &Path) {
        image::RgbImage::from_fn(40, 24, |x, y| image::Rgb([x as u8 * 6, y as u8 * 9, 80])).save(path).unwrap();
    }

    fn rate(path: &Path) {
        let edit = MetaEdit { rating: Some(4), add_tags: vec!["Places/Wien".into()], ..Default::default() };
        write_image_metadata(path, &edit, false, false).unwrap();
    }

    #[test]
    fn every_turn_is_stored_without_touching_pixels_or_ratings() {
        let dir = temp_dir("formats");
        for name in ["a.jpg", "b.png", "c.webp"] {
            for rated in [false, true] {
                let path = dir.join(name);
                picture(&path);
                if rated {
                    rate(&path);
                }
                let (before, meta) = (decode_file(&path).unwrap(), read_image_metadata(&path).unwrap());
                let mut wanted = before.meta.base_orientation;
                // Every orientation comes up as the start and as the result.
                for turn in [CW, CW, CW, CW, ViewTransform::FLIP_H, CW, CW, CW, CW, ViewTransform::FLIP_V] {
                    write_turn(&path, turn).unwrap();
                    wanted = wanted.then(turn);
                    let after = decode_file(&path).unwrap();
                    assert_eq!(after.meta.base_orientation, wanted, "{name}");
                    assert!(after.bgra == before.bgra, "{name}: pixels");
                    assert_eq!(read_image_metadata(&path).unwrap(), meta, "{name}");
                    image::open(&path).unwrap();
                }
            }
        }
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 3, "no temp files stay behind");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_camera_photo_only_changes_in_its_orientation() {
        let source = Path::new("test_assets/DSC05828.JPG");
        if !source.exists() {
            return;
        }
        let dir = temp_dir("camera");
        let path = dir.join("a.jpg");
        fs::copy(source, &path).unwrap();
        let old = fs::read(&path).unwrap();
        let thumbnail = || try_extract_jpeg_exif_thumbnail(&path, 160).map(|t| (t.width, t.height));
        let before = thumbnail();
        write_turn(&path, CW).unwrap();
        let new = fs::read(&path).unwrap();
        assert_eq!(old.len(), new.len());
        assert!(old.iter().zip(&new).filter(|(a, b)| a != b).count() <= 2);
        assert_eq!(thumbnail(), before.map(|(w, h)| (h, w)));
        write_turn(&path, CW.inverse()).unwrap();
        assert!(fs::read(&path).unwrap() == old, "turned back, it is the same file again");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_orientation_in_xmp_follows_and_unknown_layouts_are_refused() {
        let xmp = r#"<rdf:Description tiff:Orientation="6" xmp:Rating="2"/>"#;
        assert_eq!(find_xmp_orientation(xmp).map(|at| &xmp[at..=at]), Some("6"));
        let element = "<tiff:Orientation>8</tiff:Orientation>";
        assert_eq!(find_xmp_orientation(element).map(|at| &element[at..=at]), Some("8"));
        assert_eq!(find_xmp_orientation(r#"tiff:Orientation="16""#), None);

        let dir = temp_dir("refused");
        let path = dir.join("a.jpg");
        picture(&path);
        write_turn(&path, CW).unwrap();
        let good = fs::read(&path).unwrap();
        // The same entry as a LONG, and an EXIF block that isn't one.
        let at = position_of(&good, b"\x12\x01\x03\x00").unwrap();
        let mut long = good.clone();
        long[at + 2] = 4;
        let mut broken = good.clone();
        let tiff = position_of(&good, b"Exif\0\0").unwrap() + 6;
        broken[tiff] = b'X';
        for bad in [long, broken, b"\xFF\x0Ajust a JPEG XL".to_vec(), Vec::new()] {
            fs::write(&path, &bad).unwrap();
            assert!(write_turn(&path, CW).is_err());
            assert!(fs::read(&path).unwrap() == bad, "left alone");
        }
        assert!(write_turn(&dir.join("gone.jpg"), CW).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    fn core_with(files: &[PathBuf]) -> (AppCore, MetadataWorker, Receiver<MetadataEvent>) {
        let mut core = AppCore::new(AppConfig::default(), RecentSelfWrite::default(), None, false);
        core.folder_index.clear(files[0].parent().unwrap().to_path_buf());
        core.folder_index.all_items = files.to_vec().into();
        core.folder_index.items = files.to_vec().into();
        core.current_path = Some(files[0].clone());
        let (tx, rx) = channel();
        let worker = MetadataWorker::new(RecentSelfWrite::default(), move |ev| {
            let _ = tx.send(ev);
        });
        (core, worker, rx)
    }

    fn next(core: &mut AppCore, worker: &MetadataWorker, rx: &Receiver<MetadataEvent>) -> MetaEventEffects {
        core.handle_metadata_event(worker, rx.recv_timeout(Duration::from_secs(20)).unwrap())
    }

    #[test]
    fn the_title_has_a_star_until_the_rotation_is_saved() {
        let dir = temp_dir("title");
        let files = [dir.join("a.jpg"), dir.join("b.cr3")];
        picture(&files[0]);
        fs::write(&files[1], b"raw").unwrap();
        let (mut core, worker, rx) = core_with(&files);
        assert!(!core.format_current_title().starts_with('*'));
        // A RAW can only be turned on the screen, so there is nothing to save.
        core.user_transforms.insert(files[1].clone(), CW);
        assert!(!core.format_current_title().starts_with('*'));
        assert!(core.save_turns(&worker, false).contains("JPEG"));
        assert!(!core.asks_before_closing());

        core.user_transforms.insert(files[0].clone(), CW);
        assert!(core.format_current_title().starts_with('*'));
        // It isn't lost in another folder either.
        core.clear_per_folder_state(&worker);
        assert_eq!(core.unsaved_turns(), 1);

        core.save_turns(&worker, false);
        core.save_turns(&worker, false);
        // Turned again while the first turn is being saved.
        core.user_transforms.insert(files[0].clone(), CW.then(CW));
        let mut fx = next(&mut core, &worker, &rx);
        while fx.toast.is_none() {
            fx = next(&mut core, &worker, &rx);
        }
        assert_eq!(fx.turned, Some((files[0].clone(), CW)));
        assert_eq!(decode_file(&files[0]).unwrap().meta.base_orientation, CW);
        assert_eq!(core.user_transforms.get(&files[0]), Some(&CW), "the second turn is left");
        assert!(core.format_current_title().starts_with('*'));
        core.save_turns(&worker, false);
        next(&mut core, &worker, &rx);
        assert_eq!(decode_file(&files[0]).unwrap().meta.base_orientation, CW.then(CW));
        assert!(!core.format_current_title().starts_with('*'));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn closing_asks_and_only_happens_once_everything_is_saved() {
        let dir = temp_dir("closing");
        let files = [dir.join("a.jpg"), dir.join("b.jpg")];
        files.iter().for_each(|f| picture(f));
        let (mut core, worker, rx) = core_with(&files);
        for file in &files {
            core.user_transforms.insert(file.clone(), CW);
        }
        core.config.ask_to_save_rotations = false;
        assert!(!core.asks_before_closing());
        core.config.ask_to_save_rotations = true;
        assert!(core.asks_before_closing());
        assert_eq!(core.popup_key(&TextKey::Enter), PopupOutcome::SaveTurnsAndClose);

        // One of them can't be written: the window stays open and says so.
        fs::write(&files[1], b"not an image any more").unwrap();
        assert!(!core.save_turns_and_close(&worker, false).0);
        assert!(!next(&mut core, &worker, &rx).close);
        let fx = next(&mut core, &worker, &rx);
        assert!(!fx.close && fx.warning.unwrap().contains("b.jpg"));
        assert_eq!(core.unsaved_turns(), 1);

        picture(&files[1]);
        core.save_turns_and_close(&worker, false);
        assert!(next(&mut core, &worker, &rx).close);
        assert!(!core.asks_before_closing());

        core.user_transforms.insert(files[0].clone(), CW);
        assert!(core.asks_before_closing());
        core.popup_key(&TextKey::Down);
        assert_eq!(core.popup_key(&TextKey::Enter), PopupOutcome::Close);
        assert!(!core.asks_before_closing(), "dropped");
        let _ = fs::remove_dir_all(&dir);
    }
}

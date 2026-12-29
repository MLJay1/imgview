//! Thumbnails on disk, for the library only. Opening the embedded preview of a RAW file is about
//! as fast as reading a cached thumbnail, so only images that were slow to decode are stored.

use crate::core::catalog::cache_dir;
use crate::core::thumbnails::{decode_overview_thumbnail, DecodedThumbnail};
use crate::core::video::is_video;
use image::codecs::jpeg::JpegEncoder;
use image::{ExtendedColorType, ImageFormat};
use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

/// Decoding must take at least this long to be worth a file.
const SLOW: Duration = Duration::from_millis(20);
const MAX_CACHE_BYTES: u64 = 512 * 1024 * 1024;
/// A thumbnail in use gets a new date at most this often; the oldest ones are deleted first.
const TOUCH_AFTER: Duration = Duration::from_secs(24 * 60 * 60);

fn thumb_dir() -> Option<PathBuf> {
    cache_dir().map(|dir| dir.join("thumbnails"))
}

/// The name changes with the image, so an outdated thumbnail is never found again.
fn cache_file(dir: &Path, path: &Path, max_dim: u32) -> Option<PathBuf> {
    let meta = fs::metadata(path).ok()?;
    let mut hasher = DefaultHasher::new();
    (path, meta.len(), meta.modified().ok()?, max_dim).hash(&mut hasher);
    Some(dir.join(format!("{:016x}.jpg", hasher.finish())))
}

fn load(file: &Path, path: &Path) -> Option<DecodedThumbnail> {
    let bytes = fs::read(file).ok()?;
    let image = image::load_from_memory_with_format(&bytes, ImageFormat::Jpeg).ok()?.into_rgba8();
    let (width, height) = image.dimensions();
    let mut bgra = image.into_raw();
    for pixel in bgra.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    let is_old = fs::metadata(file)
        .and_then(|m| m.modified())
        .is_ok_and(|t| t.elapsed().is_ok_and(|age| age > TOUCH_AFTER));
    if is_old && let Ok(f) = fs::OpenOptions::new().write(true).open(file) {
        let _ = f.set_modified(SystemTime::now());
    }
    Some(DecodedThumbnail { path: path.to_path_buf(), width, height, bgra, has_alpha: false })
}

fn store(file: &Path, thumb: &DecodedThumbnail) -> Option<()> {
    let rgb: Vec<u8> = thumb.bgra.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0]]).collect();
    let mut bytes = Vec::new();
    JpegEncoder::new_with_quality(&mut bytes, 88)
        .encode(&rgb, thumb.width, thumb.height, ExtendedColorType::Rgb8)
        .ok()?;
    fs::create_dir_all(file.parent()?).ok()?;
    // Complete or not there at all, also for a second window.
    let tmp = file.with_extension(format!("{}.tmp", std::process::id()));
    let written = fs::write(&tmp, bytes).and_then(|()| fs::rename(&tmp, file));
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    written.ok()
}

fn decode_with(dir: &Path, path: &Path, max_dim: u32, slow: Duration) -> Option<DecodedThumbnail> {
    let file = cache_file(dir, path, max_dim);
    if let Some(thumb) = file.as_deref().and_then(|file| load(file, path)) {
        return Some(thumb);
    }
    let start = Instant::now();
    let thumb = decode_overview_thumbnail(path, max_dim)?;
    if start.elapsed() >= slow
        && !thumb.has_alpha
        && let Some(file) = &file
    {
        store(file, &thumb);
    }
    Some(thumb)
}

/// Like `decode_overview_thumbnail`, but remembers what took long.
pub fn decode_cached_thumbnail(path: &Path, max_dim: u32) -> Option<DecodedThumbnail> {
    match thumb_dir() {
        // The system remembers those itself, and their length has to be read anyway.
        _ if is_video(path) => decode_overview_thumbnail(path, max_dim),
        Some(dir) => decode_with(&dir, path, max_dim, SLOW),
        None => decode_overview_thumbnail(path, max_dim),
    }
}

/// Deletes the thumbnails not used for the longest time once there are too many.
pub fn trim_thumbnail_cache() {
    if let Some(dir) = thumb_dir() {
        trim(&dir, MAX_CACHE_BYTES);
    }
}

/// Whether we made this file; anything else in the folder is not ours to delete.
fn is_cache_file(path: &Path) -> bool {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    name.split_once('.').is_some_and(|(hash, ext)| {
        hash.len() == 16
            && hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            && (ext == "jpg" || ext.ends_with(".tmp") || ext == "tmp")
    })
}

fn trim(dir: &Path, max_bytes: u64) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    let mut files: Vec<(SystemTime, u64, PathBuf)> = entries
        .flatten()
        .filter(|e| is_cache_file(&e.path()))
        .filter_map(|e| {
            let meta = e.metadata().ok().filter(fs::Metadata::is_file)?;
            Some((meta.modified().ok()?, meta.len(), e.path()))
        })
        .collect();
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    if total <= max_bytes {
        return;
    }
    files.sort();
    for (_, size, path) in files {
        // Some room, so that this isn't needed again right away.
        if total <= max_bytes / 10 * 9 {
            break;
        }
        if fs::remove_file(path).is_ok() {
            total -= size;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slow_images_are_cached_until_they_change_and_the_oldest_go_first() {
        let dir = std::env::temp_dir().join(format!("imgview_thumbs_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let (cache, photo) = (dir.join("cache"), dir.join("a.png"));
        let count = || fs::read_dir(&cache).map_or(0, Iterator::count);
        image::RgbImage::from_pixel(300, 200, image::Rgb([200, 40, 10])).save(&photo).unwrap();

        let fast = decode_with(&cache, &photo, 128, Duration::from_secs(60)).unwrap();
        assert_eq!(count(), 0, "not worth it");
        let slow = decode_with(&cache, &photo, 128, Duration::ZERO).unwrap();
        assert_eq!((slow.width, slow.height, count()), (fast.width, fast.height, 1));
        let cached = load(&cache_file(&cache, &photo, 128).unwrap(), &photo).unwrap();
        assert_eq!((cached.width, cached.height), (slow.width, slow.height));
        let off = cached.bgra.iter().zip(&slow.bgra).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
        assert!(off <= 6, "colours differ by {off}");

        image::RgbImage::from_pixel(310, 200, image::Rgb([0, 0, 255])).save(&photo).unwrap();
        let changed = decode_with(&cache, &photo, 128, Duration::ZERO).unwrap();
        assert!(changed.bgra[0] > 200 && count() == 2);

        let newest = cache_file(&cache, &photo, 128).unwrap();
        let old = SystemTime::now() - Duration::from_secs(1000);
        for file in fs::read_dir(&cache).unwrap().flatten().filter(|f| f.path() != newest) {
            fs::File::options().write(true).open(file.path()).unwrap().set_modified(old).unwrap();
        }
        // Someone else's file, although it is the oldest and largest.
        let photo_there = cache.join("IMG_0001.jpg");
        fs::write(&photo_there, vec![1; 100_000]).unwrap();
        fs::File::options().write(true).open(&photo_there).unwrap().set_modified(SystemTime::UNIX_EPOCH).unwrap();
        trim(&cache, fs::metadata(&newest).unwrap().len() * 3 / 2);
        assert!(newest.exists() && photo_there.exists() && count() == 2);
        let _ = fs::remove_dir_all(&dir);
    }
}

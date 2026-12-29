//! Thumbnails that file managers have made, for videos (freedesktop.org thumbnail standard).

use crate::core::thumbnails::{build_oriented_thumbnail, DecodedThumbnail};
use crate::core::canvas::ViewTransform;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

/// The file names are hashes of the address as GLib writes it.
fn uri(path: &Path) -> String {
    let mut out = String::from("file://");
    for &b in path.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || b"-._~!$&'()*+,;=:@/".contains(&b) {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Blocking. `None` if no file manager has shown the video since it was last changed.
pub fn load(path: &Path, max_dim: u32) -> Option<DecodedThumbnail> {
    let path = std::path::absolute(path).ok()?;
    let cache = std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from).filter(|p| p.is_absolute());
    let cache = cache.or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".cache")))?;
    let name = format!("{:x}.png", md5::compute(uri(&path)));
    let changed = fs::metadata(&path).ok()?.modified().ok()?;
    let sizes: &[&str] = match max_dim {
        0..=128 => &["normal", "large", "x-large", "xx-large"],
        129..=256 => &["large", "x-large", "xx-large", "normal"],
        _ => &["x-large", "xx-large", "large", "normal"],
    };
    let file = sizes.iter().map(|size| cache.join("thumbnails").join(size).join(&name)).find(|file| {
        fs::metadata(file).and_then(|m| m.modified()).is_ok_and(|made| made >= changed)
    })?;
    let image = image::load_from_memory_with_format(&fs::read(file).ok()?, image::ImageFormat::Png).ok()?;
    let image = image.into_rgba8();
    let (w, h) = image.dimensions();
    let mut bgra = image.into_raw();
    for pixel in bgra.chunks_exact_mut(4) {
        pixel.swap(0, 2);
        pixel[3] = 255;
    }
    let (width, height, bgra) = build_oriented_thumbnail(w, h, &bgra, ViewTransform::default(), max_dim);
    Some(DecodedThumbnail { path, width, height, bgra, has_alpha: false })
}

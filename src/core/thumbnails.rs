use crate::core::canvas::ViewTransform;
use crate::core::decode::{decode_file_with_mode, is_raw_extension, DecodeMode};
use rawler::decoders::RawDecodeParams;
use rawler::rawsource::RawSource;
use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};

pub const THUMB_MAX_DIM: u32 = 128;

#[derive(Debug, Clone)]
pub struct DecodedThumbnail {
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
    pub has_alpha: bool,
}

/// Fast aspect-preserving downscale of BGRA8 pixels to fit within `max_dim × max_dim`,
/// baking `orientation` directly into the tiny thumbnail so gallery cards draw upright.
pub fn build_oriented_thumbnail(
    src_w: u32,
    src_h: u32,
    src_bgra: &[u8],
    orientation: ViewTransform,
    max_dim: u32,
) -> (u32, u32, Vec<u8>) {
    if src_w == 0 || src_h == 0 {
        return (1, 1, vec![0, 0, 0, 255]);
    }
    let scale = (f64::from(max_dim) / f64::from(src_w))
        .min(f64::from(max_dim) / f64::from(src_h))
        .min(1.0);
    let mid_w = ((f64::from(src_w) * scale).round() as u32).clamp(1, max_dim);
    let mid_h = ((f64::from(src_h) * scale).round() as u32).clamp(1, max_dim);

    // Box-averaged area downscale for clean, alias-free tiny thumbnails.
    let mut small = vec![0u8; (mid_w as usize) * (mid_h as usize) * 4];
    let sw = src_w as usize;
    let sh = src_h as usize;
    let mw = mid_w as usize;
    let mh = mid_h as usize;

    for dy in 0..mh {
        let y0 = (dy * sh) / mh;
        let y1 = (((dy + 1) * sh) / mh).max(y0 + 1).min(sh);
        for dx in 0..mw {
            let x0 = (dx * sw) / mw;
            let x1 = (((dx + 1) * sw) / mw).max(x0 + 1).min(sw);
            let mut sum_b = 0u64;
            let mut sum_g = 0u64;
            let mut sum_r = 0u64;
            let mut sum_a = 0u64;
            let mut count = 0u64;
            // Stride sampling for huge sources (>16x shrink) keeps downscaling sub-millisecond.
            let step_y = ((y1 - y0) / 4).max(1);
            let step_x = ((x1 - x0) / 4).max(1);
            let mut sy = y0;
            while sy < y1 {
                let row = sy * sw * 4;
                let mut sx = x0;
                while sx < x1 {
                    let off = row + sx * 4;
                    sum_b += u64::from(src_bgra[off]);
                    sum_g += u64::from(src_bgra[off + 1]);
                    sum_r += u64::from(src_bgra[off + 2]);
                    sum_a += u64::from(src_bgra[off + 3]);
                    count += 1;
                    sx += step_x;
                }
                sy += step_y;
            }
            let dst = (dy * mw + dx) * 4;
            if count > 0 {
                small[dst] = (sum_b / count) as u8;
                small[dst + 1] = (sum_g / count) as u8;
                small[dst + 2] = (sum_r / count) as u8;
                small[dst + 3] = (sum_a / count) as u8;
            }
        }
    }

    if orientation.is_identity() {
        return (mid_w, mid_h, small);
    }

    // Bake the D4 EXIF orientation into the tiny <= 128x128 thumbnail buffer (costs < 0.05 ms).
    let (out_w, out_h) = orientation.effective_dimensions(mid_w, mid_h);
    let mut oriented = vec![0u8; (out_w as usize) * (out_h as usize) * 4];
    let cx_in = (mid_w as f32 - 1.0) * 0.5;
    let cy_in = (mid_h as f32 - 1.0) * 0.5;
    let cx_out = (out_w as f32 - 1.0) * 0.5;
    let cy_out = (out_h as f32 - 1.0) * 0.5;

    for sy in 0..mid_h {
        let ry = sy as f32 - cy_in;
        for sx in 0..mid_w {
            let rx = sx as f32 - cx_in;
            let nx = rx * f32::from(orientation.m11) + ry * f32::from(orientation.m21) + cx_out;
            let ny = rx * f32::from(orientation.m12) + ry * f32::from(orientation.m22) + cy_out;
            let dx = (nx.round() as i32).clamp(0, out_w as i32 - 1) as usize;
            let dy = (ny.round() as i32).clamp(0, out_h as i32 - 1) as usize;
            let src_off = ((sy as usize) * mw + (sx as usize)) * 4;
            let dst_off = (dy * (out_w as usize) + dx) * 4;
            oriented[dst_off..dst_off + 4].copy_from_slice(&small[src_off..src_off + 4]);
        }
    }
    (out_w, out_h, oriented)
}

/// Fast path for gallery thumbnails:
/// - RAW files extract tiny embedded `thumbnail_image()` / `preview_image()` first (~1–3 ms!).
/// - Other formats decode via `FastPreview` and box-downscale to `<= 128 px`.
pub fn decode_thumbnail(path: &Path) -> Option<DecodedThumbnail> {
    if is_raw_extension(path)
        && let Ok(rawfile) = RawSource::new(path)
        && let Ok(decoder) = rawler::get_decoder(&rawfile)
    {
        let params = RawDecodeParams::default();
        let orient_u16 = decoder
            .raw_metadata(&rawfile, &params)
            .ok()
            .and_then(|m| m.exif.orientation)
            .unwrap_or(1);
        let thumb_img = decoder
            .thumbnail_image(&rawfile, &params)
            .ok()
            .flatten()
            .or_else(|| decoder.preview_image(&rawfile, &params).ok().flatten())
            .or_else(|| decoder.full_image(&rawfile, &params).ok().flatten());
        if let Some(dyn_img) = thumb_img {
            let rgb = dyn_img.to_rgb8();
            let (w, h) = rgb.dimensions();
            let mut bgra = Vec::with_capacity((w as usize) * (h as usize) * 4);
            for px in rgb.as_raw().chunks_exact(3) {
                bgra.extend_from_slice(&[px[2], px[1], px[0], 255]);
            }
            let (tw, th, thumb_bgra) =
                build_oriented_thumbnail(w, h, &bgra, ViewTransform::from_exif(orient_u16), THUMB_MAX_DIM);
            return Some(DecodedThumbnail {
                path: path.to_path_buf(),
                width: tw,
                height: th,
                bgra: thumb_bgra,
                has_alpha: false,
            });
        }
    }

    let decoded = decode_file_with_mode(path, DecodeMode::FastPreview).ok()?;
    let (tw, th, thumb_bgra) = build_oriented_thumbnail(
        decoded.meta.texture_width,
        decoded.meta.texture_height,
        &decoded.bgra,
        decoded.meta.base_orientation,
        THUMB_MAX_DIM,
    );
    Some(DecodedThumbnail {
        path: path.to_path_buf(),
        width: tw,
        height: th,
        bgra: thumb_bgra,
        has_alpha: decoded.meta.has_alpha,
    })
}

struct ThumbQueueInner {
    queue: VecDeque<(PathBuf, u64)>,
    queued_set: HashSet<PathBuf>,
    shutdown: bool,
}

/// Single dedicated low-priority thumbnail worker so gallery thumbnail loading NEVER competes
/// with Priority-0 interactive image decoding or `N±1` neighbor prefetching.
pub struct ThumbnailScheduler {
    inner: Arc<(Mutex<ThumbQueueInner>, Condvar)>,
    generation: Arc<AtomicU64>,
    alive: Arc<AtomicBool>,
}

impl ThumbnailScheduler {
    pub fn new<F>(on_ready: F) -> Self
    where
        F: Fn(DecodedThumbnail) + Send + Sync + 'static,
    {
        let inner = Arc::new((
            Mutex::new(ThumbQueueInner {
                queue: VecDeque::new(),
                queued_set: HashSet::new(),
                shutdown: false,
            }),
            Condvar::new(),
        ));
        let generation = Arc::new(AtomicU64::new(0));
        let alive = Arc::new(AtomicBool::new(true));

        let inner_bg = Arc::clone(&inner);
        let gen_bg = Arc::clone(&generation);
        let alive_bg = Arc::clone(&alive);

        std::thread::Builder::new()
            .name("imgview-thumb-worker".into())
            .spawn(move || {
                loop {
                    let item = {
                        let (lock, cv) = &*inner_bg;
                        let mut guard = lock.lock().unwrap();
                        loop {
                            if guard.shutdown {
                                return;
                            }
                            if let Some((path, job_gen)) = guard.queue.pop_front() {
                                guard.queued_set.remove(&path);
                                if job_gen != gen_bg.load(Ordering::Acquire) {
                                    continue;
                                }
                                break path;
                            }
                            guard = cv.wait(guard).unwrap();
                        }
                    };

                    if !alive_bg.load(Ordering::Acquire) {
                        return;
                    }
                    if let Some(thumb) = decode_thumbnail(&item)
                        && alive_bg.load(Ordering::Acquire)
                    {
                        on_ready(thumb);
                    }
                }
            })
            .ok();

        Self {
            inner,
            generation,
            alive,
        }
    }

    /// Replaces the pending thumbnail batch with the currently visible gallery slice.
    pub fn request_visible(&self, paths: Vec<PathBuf>) {
        let next_gen = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        let (lock, cv) = &*self.inner;
        let mut guard = lock.lock().unwrap();
        guard.queue.clear();
        guard.queued_set.clear();
        for p in paths {
            if guard.queued_set.insert(p.clone()) {
                guard.queue.push_back((p, next_gen));
            }
        }
        cv.notify_one();
    }
}

impl Drop for ThumbnailScheduler {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::Release);
        let (lock, cv) = &*self.inner;
        let mut guard = lock.lock().unwrap();
        guard.shutdown = true;
        guard.queue.clear();
        guard.queued_set.clear();
        cv.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thumbnail_bakes_rotation_and_downscales_cleanly() {
        // 200x100 solid blue image rotated 90° CW -> 64x128 thumbnail
        let mut bgra = Vec::with_capacity(200 * 100 * 4);
        for _ in 0..(200 * 100) {
            bgra.extend_from_slice(&[240, 20, 10, 255]);
        }
        let (tw, th, out) = build_oriented_thumbnail(200, 100, &bgra, ViewTransform::ROTATE_CW, 128);
        assert_eq!((tw, th), (64, 128));
        assert_eq!(&out[0..4], &[240, 20, 10, 255]);
    }
}

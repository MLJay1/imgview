use crate::core::canvas::ViewTransform;
use crate::core::cr3::{next_jpeg_segment, read_tiff_u16, read_tiff_u32, tiff_byte_order};
use crate::core::decode::{
    decode_for_thumbnail_fallback, downscale_bgra_box, downscale_rgb_to_bgra_box, is_cr3_extension,
    has_fast_scrub_preview, is_jpeg_extension, is_raw_extension, try_decode_fast_scrub_preview,
    DecodedImage,
};
use crate::core::video::is_video;
use rawler::decoders::RawDecodeParams;
use rawler::rawsource::RawSource;
use std::collections::{HashSet, VecDeque};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
#[cfg(windows)]
use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
};
use zune_core::bytestream::ZCursor;
use zune_core::colorspace::ColorSpace as ZuneColorSpace;
use zune_core::options::DecoderOptions as ZuneOptions;
use zune_jpeg::JpegDecoder;

pub const THUMB_MAX_DIM: u32 = 128;

pub fn recommended_thumb_max_dim(dpi: f32) -> u32 {
    ((72.0 * (dpi.max(96.0) / 96.0)).ceil() as u32).clamp(80, 160)
}

#[derive(Debug, Clone)]
pub struct DecodedThumbnail {
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
    #[cfg_attr(not(windows), allow(dead_code))]
    pub has_alpha: bool,
}

fn fit_thumb_dims(src_w: u32, src_h: u32, max_dim: u32) -> (u32, u32) {
    let scale = (f64::from(max_dim) / f64::from(src_w))
        .min(f64::from(max_dim) / f64::from(src_h))
        .min(1.0);
    let mid_w = ((f64::from(src_w) * scale).round() as u32).clamp(1, max_dim);
    let mid_h = ((f64::from(src_h) * scale).round() as u32).clamp(1, max_dim);
    (mid_w, mid_h)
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
    let expected = (src_w as usize)
        .checked_mul(src_h as usize)
        .and_then(|p| p.checked_mul(4));
    if src_w == 0 || src_h == 0 || expected.is_none_or(|n| src_bgra.len() < n) {
        return (1, 1, vec![0, 0, 0, 255]);
    }
    let (mid_w, mid_h) = fit_thumb_dims(src_w, src_h, max_dim);
    let small = downscale_bgra_box(src_w, src_h, src_bgra, mid_w, mid_h);
    if orientation.is_identity() {
        return (mid_w, mid_h, small);
    }
    bake_orientation_in_small_bgra(mid_w, mid_h, &small, orientation)
}

/// Bakes a D4 EXIF orientation transform directly into a small BGRA8 thumbnail buffer.
pub fn bake_orientation_in_small_bgra(
    mid_w: u32,
    mid_h: u32,
    small: &[u8],
    orientation: ViewTransform,
) -> (u32, u32, Vec<u8>) {
    if orientation.is_identity() || mid_w == 0 || mid_h == 0 {
        return (mid_w, mid_h, small.to_vec());
    }

    let mw = mid_w as usize;
    // Bake the D4 EXIF orientation into the tiny thumbnail buffer (costs < 0.05 ms).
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

/// Fast direct RGB8 -> oriented BGRA8 thumbnail downscaler (avoids allocating a full-res BGRA buffer).
pub fn build_oriented_thumbnail_rgb8(
    src_w: u32,
    src_h: u32,
    src_rgb: &[u8],
    orientation: ViewTransform,
    max_dim: u32,
) -> (u32, u32, Vec<u8>) {
    if src_w == 0 || src_h == 0 || src_rgb.len() < (src_w as usize) * (src_h as usize) * 3 {
        return (1, 1, vec![0, 0, 0, 255]);
    }
    let (mid_w, mid_h) = fit_thumb_dims(src_w, src_h, max_dim);
    let small = downscale_rgb_to_bgra_box(src_w, src_h, src_rgb, mid_w, mid_h);
    if orientation.is_identity() {
        return (mid_w, mid_h, small);
    }
    bake_orientation_in_small_bgra(mid_w, mid_h, &small, orientation)
}

/// Derives an instant gallery thumbnail from an already-decoded image (< 0.1 ms, zero disk I/O).
pub fn thumbnail_from_decoded(path: &Path, decoded: &DecodedImage, max_dim: u32) -> DecodedThumbnail {
    let (tw, th, thumb_bgra) = build_oriented_thumbnail(
        decoded.meta.texture_width,
        decoded.meta.texture_height,
        &decoded.bgra,
        decoded.meta.base_orientation,
        max_dim,
    );
    DecodedThumbnail {
        path: path.to_path_buf(),
        width: tw,
        height: th,
        bgra: thumb_bgra,
        has_alpha: decoded.meta.has_alpha,
    }
}

fn read_jpeg_app1_exif(path: &Path) -> Option<Vec<u8>> {
    let mut file = File::open(path).ok()?;
    let mut soi = [0u8; 2];
    file.read_exact(&mut soi).ok()?;
    if soi != [0xFF, 0xD8] {
        return None;
    }
    // Exif comes right at the start; a broken file may have any number of segments.
    for _ in 0..64 {
        let (marker, payload_pos, payload_len) = next_jpeg_segment(&mut file)?;
        if marker == 0xE1 && payload_len >= 6 && payload_len <= 1024 * 1024 {
            let mut payload = vec![0u8; payload_len];
            file.read_exact(&mut payload).ok()?;
            if payload.starts_with(b"Exif\0\0") {
                return Some(payload[6..].to_vec());
            }
        } else {
            file.seek(SeekFrom::Start(payload_pos + payload_len as u64)).ok()?;
        }
    }
    None
}

fn extract_ifd1_jpeg_from_tiff(tiff: &[u8]) -> Option<(&[u8], u16)> {
    if tiff.len() < 8 {
        return None;
    }
    let le = tiff_byte_order(tiff)?;
    let ifd0_off = read_tiff_u32(tiff, 4, le) as usize;
    if ifd0_off + 2 > tiff.len() {
        return None;
    }
    let ifd0_count = read_tiff_u16(tiff, ifd0_off, le) as usize;
    let ifd0_end = ifd0_off.checked_add(2)?.checked_add(ifd0_count.checked_mul(12)?)?;
    if ifd0_end + 4 > tiff.len() {
        return None;
    }

    let mut orient0 = 1u16;
    for i in 0..ifd0_count {
        let off = ifd0_off + 2 + i * 12;
        if read_tiff_u16(tiff, off, le) == 0x0112 {
            let v = read_tiff_u16(tiff, off + 8, le);
            if (1..=8).contains(&v) {
                orient0 = v;
            }
        }
    }

    let ifd1_off = read_tiff_u32(tiff, ifd0_end, le) as usize;
    if ifd1_off == 0 || ifd1_off + 2 > tiff.len() {
        return None;
    }
    let ifd1_count = read_tiff_u16(tiff, ifd1_off, le) as usize;
    let ifd1_end = ifd1_off.checked_add(2)?.checked_add(ifd1_count.checked_mul(12)?)?;
    if ifd1_end > tiff.len() {
        return None;
    }

    let mut thumb_off = None;
    let mut thumb_len = None;
    let mut orient1 = None;
    for i in 0..ifd1_count {
        let off = ifd1_off + 2 + i * 12;
        match read_tiff_u16(tiff, off, le) {
            0x0201 => thumb_off = Some(read_tiff_u32(tiff, off + 8, le) as usize),
            0x0202 => thumb_len = Some(read_tiff_u32(tiff, off + 8, le) as usize),
            0x0112 => {
                let v = read_tiff_u16(tiff, off + 8, le);
                if (1..=8).contains(&v) {
                    orient1 = Some(v);
                }
            }
            _ => {}
        }
    }
    let (to, tl) = (thumb_off?, thumb_len?);
    let end = to.checked_add(tl)?;
    if end > tiff.len() || tl < 16 {
        return None;
    }
    let slice = &tiff[to..end];
    if slice[0] != 0xFF || slice[1] != 0xD8 {
        return None;
    }
    // Use IFD0 orientation (some cameras omit IFD1 orientation or leave it 1).
    let orient = if orient0 != 1 {
        orient0
    } else {
        orient1.unwrap_or(1)
    };
    Some((slice, orient))
}

/// Tier 1 fast path: extracts embedded EXIF IFD1 JPEG thumbnail from the header alone (< 0.3 ms!).
pub fn try_extract_jpeg_exif_thumbnail(path: &Path, max_dim: u32) -> Option<DecodedThumbnail> {
    let tiff = read_jpeg_app1_exif(path)?;
    let (jpeg_slice, orient) = extract_ifd1_jpeg_from_tiff(&tiff)?;
    decode_embedded_jpeg_thumbnail(path, jpeg_slice, orient, max_dim)
}

#[cfg_attr(not(windows), allow(dead_code))]
fn skip_wic_for_thumbnail(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| {
            matches!(
                e.to_ascii_lowercase().as_str(),
                "jxl"
                    | "psd"
                    | "psb"
                    | "hdr"
                    | "dds"
                    | "pnm"
                    | "ppm"
                    | "pgm"
                    | "pbm"
                    | "pam"
                    | "ff"
                    | "qoi"
                    | "tga"
            )
        })
}

/// Strips symmetric solid-black letterbox/pillarbox bars that cameras bake into fixed 4:3
/// (`160×120`) EXIF IFD1 / RAW `THMB` embedded thumbnails for 3:2, 16:9, or 1:1 photos.
/// Uses `top.min(bottom)` / `left.min(right)` symmetry so legitimate dark skies or dark
/// foregrounds on one side are never cropped, and never alters pure-black images.
fn crop_embedded_letterbox_bars(w: u32, h: u32, bgra: Vec<u8>) -> (u32, u32, Vec<u8>) {
    let sw = w as usize;
    let sh = h as usize;
    // Only the small fixed-format thumbnails get bars baked in; larger previews never do.
    if w > 360 || h > 360 {
        return (w, h, bgra);
    }
    if sw < 32 || sh < 32 || bgra.len() < sw.saturating_mul(sh).saturating_mul(4) {
        return (w, h, bgra);
    }

    let row_stats = |y: usize| -> (u32, usize, u8) {
        let base = y * sw * 4;
        let mut sum = 0u64;
        let mut non_black = 0usize;
        let mut peak = 0u8;
        for x in 0..sw {
            let off = base + x * 4;
            let v = bgra[off].max(bgra[off + 1]).max(bgra[off + 2]);
            sum += u64::from(v);
            if v > 22 {
                non_black += 1;
            }
            if v > peak {
                peak = v;
            }
        }
        ((sum / sw as u64) as u32, non_black, peak)
    };

    let col_stats = |x: usize| -> (u32, usize, u8) {
        let mut sum = 0u64;
        let mut non_black = 0usize;
        let mut peak = 0u8;
        for y in 0..sh {
            let off = (y * sw + x) * 4;
            let v = bgra[off].max(bgra[off + 1]).max(bgra[off + 2]);
            sum += u64::from(v);
            if v > 22 {
                non_black += 1;
            }
            if v > peak {
                peak = v;
            }
        }
        ((sum / sh as u64) as u32, non_black, peak)
    };

    let is_bar = |(mean, non_black, peak): (u32, usize, u8), len: usize| -> bool {
        mean <= 10 && non_black * 20 <= len && peak <= 44
    };

    // 1. Check horizontal letterbox bars (top & bottom — standard 3:2 / 16:9 inside 160x120 4:3).
    let max_y = (sh * 28) / 100;
    let mut top = 0usize;
    while top < max_y && is_bar(row_stats(top), sw) {
        top += 1;
    }
    let mut bottom = 0usize;
    while bottom < max_y && is_bar(row_stats(sh - 1 - bottom), sw) {
        bottom += 1;
    }
    let mut sym_y = top.min(bottom);
    if sym_y >= 4 {
        // Trim up to 2 JPEG 8×8 DCT ringing transition rows right inside the black bar.
        for _ in 0..2 {
            if sym_y >= max_y || sym_y + 2 >= sh / 2 {
                break;
            }
            let tb = row_stats(sym_y).0;
            let ti = row_stats(sym_y + 1).0;
            let bb = row_stats(sh - 1 - sym_y).0;
            let bi = row_stats(sh - 2 - sym_y).0;
            let top_fringe = tb <= 14 || (ti >= 12 && tb * 10 < ti * 7);
            let bot_fringe = bb <= 14 || (bi >= 12 && bb * 10 < bi * 7);
            if top_fringe && bot_fringe {
                sym_y += 1;
            } else {
                break;
            }
        }
        let new_h = sh - 2 * sym_y;
        // Guard against cropping a pure-black lens-cap photo.
        let has_content = (sym_y..sh - sym_y).step_by((new_h / 8).max(1)).any(|y| row_stats(y).2 > 16);
        if has_content && new_h >= 24 {
            let start = sym_y * sw * 4;
            let end = (sh - sym_y) * sw * 4;
            return (w, new_h as u32, bgra[start..end].to_vec());
        }
        return (w, h, bgra);
    }

    // 2. Check vertical pillarbox bars (left & right — e.g. 1:1 / 4:5 inside 160x120 4:3).
    let max_x = (sw * 28) / 100;
    let mut left = 0usize;
    while left < max_x && is_bar(col_stats(left), sh) {
        left += 1;
    }
    let mut right = 0usize;
    while right < max_x && is_bar(col_stats(sw - 1 - right), sh) {
        right += 1;
    }
    let mut sym_x = left.min(right);
    if sym_x >= 4 {
        for _ in 0..2 {
            if sym_x >= max_x || sym_x + 2 >= sw / 2 {
                break;
            }
            let lb = col_stats(sym_x).0;
            let li = col_stats(sym_x + 1).0;
            let rb = col_stats(sw - 1 - sym_x).0;
            let ri = col_stats(sw - 2 - sym_x).0;
            let left_fringe = lb <= 14 || (li >= 12 && lb * 10 < li * 7);
            let right_fringe = rb <= 14 || (ri >= 12 && rb * 10 < ri * 7);
            if left_fringe && right_fringe {
                sym_x += 1;
            } else {
                break;
            }
        }
        let new_w = sw - 2 * sym_x;
        let has_content = (sym_x..sw - sym_x).step_by((new_w / 8).max(1)).any(|x| col_stats(x).2 > 16);
        if has_content && new_w >= 24 {
            let mut out = Vec::with_capacity(new_w * sh * 4);
            for y in 0..sh {
                let row_start = (y * sw + sym_x) * 4;
                out.extend_from_slice(&bgra[row_start..row_start + new_w * 4]);
            }
            return (new_w as u32, h, out);
        }
    }

    (w, h, bgra)
}

fn decode_embedded_jpeg_thumbnail(
    path: &Path,
    jpeg_slice: &[u8],
    orient: u16,
    max_dim: u32,
) -> Option<DecodedThumbnail> {
    let opts = ZuneOptions::default().jpeg_set_out_colorspace(ZuneColorSpace::BGRA);
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(jpeg_slice), opts);
    decoder.decode_headers().ok()?;
    let info = decoder.info()?;
    let w = u32::from(info.width);
    let h = u32::from(info.height);
    if w < 64 || h < 48 {
        return None;
    }
    let bgra = decoder.decode().ok()?;
    let (cw, ch, cropped) = crop_embedded_letterbox_bars(w, h, bgra);
    let (tw, th, thumb_bgra) =
        build_oriented_thumbnail(cw, ch, &cropped, ViewTransform::from_exif(orient), max_dim);
    Some(DecodedThumbnail {
        path: path.to_path_buf(),
        width: tw,
        height: th,
        bgra: thumb_bgra,
        has_alpha: false,
    })
}

/// Fast CR3 gallery thumbnail extractor: reads only `moov` (~50 KB) and decodes the tiny 160×120
/// `THMB` JPEG (~10–17 KB) directly to BGRA8 in ~0.3 ms (vs ~100 ms decoding full 32MP PreviewBig).
fn try_extract_cr3_thumbnail(path: &Path, max_dim: u32) -> Option<DecodedThumbnail> {
    let need_prvw = max_dim > 160;
    let idx = crate::core::cr3::parse_cr3_header(path, need_prvw)?;
    let orient = idx
        .cmt1
        .as_deref()
        .map_or(1, crate::core::cr3::read_tiff_ifd0_orientation);
    if !need_prvw
        && let Some(ref thmb) = idx.thmb_jpeg
        && let Some(decoded) = decode_embedded_jpeg_thumbnail(path, thmb, orient, max_dim)
    {
        return Some(decoded);
    }
    if let Some(prvw) = idx.prvw
        && let Some(prvw_bytes) = crate::core::cr3::read_file_range(path, prvw.range)
        && let Some(decoded) = decode_embedded_jpeg_thumbnail(path, &prvw_bytes, orient, max_dim)
    {
        return Some(decoded);
    }
    if let Some(ref thmb) = idx.thmb_jpeg
        && let Some(decoded) = decode_embedded_jpeg_thumbnail(path, thmb, orient, max_dim)
    {
        return Some(decoded);
    }
    None
}

/// Multi-tier ultra-fast thumbnail decoder:
/// 1. JPEG header-only EXIF IFD1 embedded thumbnail (~0.3 ms, never reads scan payload!)
/// 2. CR3 header-only `THMB`/`PRVW` embedded JPEG (~0.3 ms, never decodes 32–45 MP PreviewBig!)
/// 3. TIFF-based RAW (ARW/CR2/NEF/DNG/PEF/SRW) header-only IFD1/IFD0 embedded JPEG (~0.5 ms!)
/// 4. Camera RAW `rawler` fallback (`thumbnail_image()` / `preview_image()`)
/// 5. Windows Imaging Component (WIC) scaled decode (native 1/8 DCT scaling + HEIC/AVIF!)
/// 6. Pure-Rust fallback (`decode_for_thumbnail_fallback` for JXL/QOI/TGA with tiny-buffer ICC!)
pub fn decode_thumbnail_with_max_dim(path: &Path, max_dim: u32) -> Option<DecodedThumbnail> {
    if is_jpeg_extension(path)
        && let Some(thumb) = try_extract_jpeg_exif_thumbnail(path, max_dim)
    {
        return Some(thumb);
    }

    if is_cr3_extension(path)
        && let Some(thumb) = try_extract_cr3_thumbnail(path, max_dim)
    {
        return Some(thumb);
    }

    if is_raw_extension(path)
        && let Some((jpg, orient)) = crate::core::cr3::extract_tiff_raw_thumbnail_jpeg(path)
        && let Some(thumb) = decode_embedded_jpeg_thumbnail(path, &jpg, orient, max_dim)
    {
        return Some(thumb);
    }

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
            let (tw, th, thumb_bgra) = {
                let rgb = dyn_img.to_rgb8();
                let (w, h) = rgb.dimensions();
                if w <= 360 && h <= 360 {
                    let mut bgra = Vec::with_capacity((w as usize) * (h as usize) * 4);
                    for px in rgb.as_raw().chunks_exact(3) {
                        bgra.extend_from_slice(&[px[2], px[1], px[0], 255]);
                    }
                    let (cw, ch, cropped) = crop_embedded_letterbox_bars(w, h, bgra);
                    build_oriented_thumbnail(
                        cw,
                        ch,
                        &cropped,
                        ViewTransform::from_exif(orient_u16),
                        max_dim,
                    )
                } else {
                    build_oriented_thumbnail_rgb8(
                        w,
                        h,
                        rgb.as_raw(),
                        ViewTransform::from_exif(orient_u16),
                        max_dim,
                    )
                }
            };
            return Some(DecodedThumbnail {
                path: path.to_path_buf(),
                width: tw,
                height: th,
                bgra: thumb_bgra,
                has_alpha: false,
            });
        }
    }

    #[cfg(windows)]
    if !is_raw_extension(path)
        && !skip_wic_for_thumbnail(path)
        && let Some(thumb) = crate::platform::windows::wic::decode_wic_thumbnail(path, max_dim, None)
    {
        return Some(thumb);
    }

    let (tw, th, thumb_bgra, has_alpha) = decode_for_thumbnail_fallback(path, max_dim)?;
    Some(DecodedThumbnail {
        path: path.to_path_buf(),
        width: tw,
        height: th,
        bgra: thumb_bgra,
        has_alpha,
    })
}

/// Sharper thumbnails for the large cards of the folder overview: uses WIC 1/8 DCT scaling for
/// JPEGs on Windows (single open, zero full-res decode) and the ~1600 px embedded preview cameras
/// store in RAW files, because the usual 160x120 EXIF thumbnail looks blurry at larger sizes.
pub fn decode_overview_thumbnail(path: &Path, max_dim: u32) -> Option<DecodedThumbnail> {
    if is_video(path) {
        return crate::core::video::thumbnail(path, max_dim);
    }
    #[cfg(windows)]
    if max_dim > 160
        && is_jpeg_extension(path)
        && let Some(thumb) =
            crate::platform::windows::wic::decode_wic_thumbnail(path, max_dim, None)
    {
        return Some(thumb);
    }
    if max_dim > 160 && has_fast_scrub_preview(path) {
        let preview = try_decode_fast_scrub_preview(path);
        if let Some(img) = &preview
            && img.meta.texture_width.max(img.meta.texture_height) >= max_dim
        {
            return Some(thumbnail_from_decoded(path, img, max_dim));
        }
        if let Some(img) = &preview {
            return Some(thumbnail_from_decoded(path, img, max_dim));
        }
    }
    decode_thumbnail_with_max_dim(path, max_dim)
}

#[allow(dead_code)]
pub fn decode_thumbnail(path: &Path) -> Option<DecodedThumbnail> {
    decode_thumbnail_with_max_dim(path, THUMB_MAX_DIM)
}

struct ThumbQueueInner {
    queue: VecDeque<(PathBuf, u64)>,
    queued_set: HashSet<PathBuf>,
    in_flight: HashSet<PathBuf>,
    queue_dim: u32,
    shutdown: bool,
}

/// Bounded multi-threaded low-priority thumbnail worker pool with coalesced batch UI wakeup.
pub struct ThumbnailScheduler {
    inner: Arc<(Mutex<ThumbQueueInner>, Condvar)>,
    ready_batch: Arc<Mutex<Vec<(DecodedThumbnail, u32)>>>,
    notify_pending: Arc<AtomicBool>,
    max_dim: Arc<AtomicU32>,
    generation: Arc<AtomicU64>,
    alive: Arc<AtomicBool>,
}

impl ThumbnailScheduler {
    pub fn new<F>(initial_max_dim: u32, on_notify: F) -> Self
    where
        F: Fn() + Send + Sync + 'static,
    {
        Self::with_decoder(
            initial_max_dim.clamp(64, 256),
            decode_thumbnail_with_max_dim,
            on_notify,
        )
    }

    pub fn with_decoder<F>(
        initial_max_dim: u32,
        decode: fn(&Path, u32) -> Option<DecodedThumbnail>,
        on_notify: F,
    ) -> Self
    where
        F: Fn() + Send + Sync + 'static,
    {
        let inner = Arc::new((
            Mutex::new(ThumbQueueInner {
                queue: VecDeque::new(),
                queued_set: HashSet::new(),
                in_flight: HashSet::new(),
                queue_dim: initial_max_dim,
                shutdown: false,
            }),
            Condvar::new(),
        ));
        let ready_batch = Arc::new(Mutex::new(Vec::new()));
        let notify_pending = Arc::new(AtomicBool::new(false));
        let max_dim = Arc::new(AtomicU32::new(initial_max_dim));
        let generation = Arc::new(AtomicU64::new(0));
        let alive = Arc::new(AtomicBool::new(true));
        let notify_cb = Arc::new(on_notify);

        let worker_count = std::thread::available_parallelism()
            .map(|n| (n.get() / 2).clamp(2, 4))
            .unwrap_or(3);

        for idx in 0..worker_count {
            let inner_bg = Arc::clone(&inner);
            let batch_bg = Arc::clone(&ready_batch);
            let pending_bg = Arc::clone(&notify_pending);
            let dim_bg = Arc::clone(&max_dim);
            let gen_bg = Arc::clone(&generation);
            let alive_bg = Arc::clone(&alive);
            let cb_bg = Arc::clone(&notify_cb);

            std::thread::Builder::new()
                .name(format!("imgview-thumb-worker-{idx}"))
                .spawn(move || {
                    #[cfg(windows)]
                    {
                        unsafe {
                            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
                        }
                        crate::platform::windows::wic::ensure_com_initialized();
                    }
                    #[cfg(target_os = "linux")]
                    unsafe {
                        let _ = libc::nice(5);
                    }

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
                                    if !guard.in_flight.insert(path.clone()) {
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
                        let cur_dim = dim_bg.load(Ordering::Acquire);
                        let thumb_opt = crate::core::decode::contain_decoder_panic(None, || {
                            decode(&item, cur_dim)
                        });
                        {
                            let (lock, _) = &*inner_bg;
                            lock.lock().unwrap().in_flight.remove(&item);
                        }
                        if let Some(thumb) = thumb_opt
                            && alive_bg.load(Ordering::Acquire)
                        {
                            {
                                let mut batch = batch_bg.lock().unwrap();
                                batch.push((thumb, cur_dim));
                            }
                            if pending_bg
                                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                                .is_ok()
                            {
                                cb_bg();
                            }
                        }
                    }
                })
                .ok();
        }

        Self {
            inner,
            ready_batch,
            notify_pending,
            max_dim,
            generation,
            alive,
        }
    }

    pub fn set_max_dim(&self, max_dim: u32) {
        self.max_dim.store(max_dim.clamp(64, 512), Ordering::Release);
    }

    pub fn max_dim(&self) -> u32 {
        self.max_dim.load(Ordering::Acquire)
    }

    /// Drains all completed thumbnails accumulated since the last UI wakeup.
    pub fn drain_ready(&self) -> Vec<DecodedThumbnail> {
        self.drain_ready_with_dim().into_iter().map(|(t, _)| t).collect()
    }

    /// Drains all completed thumbnails together with the `max_dim` they were decoded at.
    pub fn drain_ready_with_dim(&self) -> Vec<(DecodedThumbnail, u32)> {
        // Clear pending BEFORE locking & draining so any concurrent push re-arms notification cleanly.
        self.notify_pending.store(false, Ordering::Release);
        let mut guard = self.ready_batch.lock().unwrap();
        std::mem::take(&mut *guard)
    }

    /// Replaces the pending thumbnail batch with the prioritized gallery slice.
    pub fn request_visible(&self, paths: Vec<PathBuf>) {
        let cur_dim = self.max_dim.load(Ordering::Acquire);
        let (lock, cv) = &*self.inner;
        let mut guard = lock.lock().unwrap();
        // Avoid bumping generation and thrashing the queue when an identical batch is re-requested.
        if guard.queue_dim == cur_dim {
            let mut incoming = paths.iter().filter(|p| !guard.in_flight.contains(*p));
            let same = guard
                .queue
                .iter()
                .all(|(q, _)| incoming.next() == Some(q))
                && incoming.next().is_none();
            if same {
                return;
            }
        }
        let next_gen = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        guard.queue_dim = cur_dim;
        guard.queue.clear();
        guard.queued_set.clear();
        for p in paths {
            if !guard.in_flight.contains(&p) && guard.queued_set.insert(p.clone()) {
                guard.queue.push_back((p, next_gen));
            }
        }
        cv.notify_all();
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

    #[test]
    fn jpeg_exif_ifd1_thumbnail_extracts_and_rotates() {
        use std::io::Cursor;
        // Build a tiny 80x60 embedded JPEG thumbnail (solid green)
        let thumb_rgb = image::RgbImage::from_pixel(80, 60, image::Rgb([10, 230, 20]));
        let mut thumb_jpg = Vec::new();
        image::DynamicImage::ImageRgb8(thumb_rgb)
            .write_to(&mut Cursor::new(&mut thumb_jpg), image::ImageFormat::Jpeg)
            .unwrap();

        // Build minimal little-endian TIFF with IFD0 (Orientation=6 -> 90° CW) and IFD1 (embedded JPEG)
        let mut tiff = Vec::new();
        tiff.extend_from_slice(&[b'I', b'I', 0x2A, 0x00]);
        tiff.extend_from_slice(&8u32.to_le_bytes()); // IFD0 offset = 8
        // IFD0: 1 entry (Orientation=6), next IFD = 8 + 2 + 12 + 4 = 26
        tiff.extend_from_slice(&1u16.to_le_bytes());
        tiff.extend_from_slice(&0x0112u16.to_le_bytes());
        tiff.extend_from_slice(&3u16.to_le_bytes());
        tiff.extend_from_slice(&1u32.to_le_bytes());
        tiff.extend_from_slice(&6u16.to_le_bytes());
        tiff.extend_from_slice(&0u16.to_le_bytes());
        tiff.extend_from_slice(&26u32.to_le_bytes()); // IFD1 offset = 26
        // IFD1: 2 entries (0x0201 offset, 0x0202 len), next IFD = 0
        let thumb_off = 26 + 2 + 2 * 12 + 4;
        tiff.extend_from_slice(&2u16.to_le_bytes());
        tiff.extend_from_slice(&0x0201u16.to_le_bytes());
        tiff.extend_from_slice(&4u16.to_le_bytes());
        tiff.extend_from_slice(&1u32.to_le_bytes());
        tiff.extend_from_slice(&(thumb_off as u32).to_le_bytes());
        tiff.extend_from_slice(&0x0202u16.to_le_bytes());
        tiff.extend_from_slice(&4u16.to_le_bytes());
        tiff.extend_from_slice(&1u32.to_le_bytes());
        tiff.extend_from_slice(&(thumb_jpg.len() as u32).to_le_bytes());
        tiff.extend_from_slice(&0u32.to_le_bytes());
        assert_eq!(tiff.len(), thumb_off);
        tiff.extend_from_slice(&thumb_jpg);

        // Wrap in a fake JPEG containing APP1 Exif + EOI
        let mut outer = vec![0xFF, 0xD8, 0xFF, 0xE1];
        let seg_len = (2 + 6 + tiff.len()) as u16;
        outer.extend_from_slice(&seg_len.to_be_bytes());
        outer.extend_from_slice(b"Exif\0\0");
        outer.extend_from_slice(&tiff);
        outer.extend_from_slice(&[0xFF, 0xD9]);

        let tmp = std::env::temp_dir().join(format!("imgview_exif_thumb_{}.jpg", std::process::id()));
        std::fs::write(&tmp, &outer).unwrap();
        let extracted = try_extract_jpeg_exif_thumbnail(&tmp, 128)
            .expect("should extract IFD1 thumbnail from header alone");
        let _ = std::fs::remove_file(&tmp);
        // 80x60 rotated 90° CW -> 60x80!
        assert_eq!((extracted.width, extracted.height), (60, 80));
        assert!(extracted.bgra[1] > 180, "expected green channel high");
    }

    #[test]
    fn overview_thumbnails_are_as_sharp_as_the_card_needs() {
        let dir = std::env::temp_dir().join(format!("imgview_ovthumb_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.jpg");
        image::RgbImage::new(1600, 1000).save(&path).unwrap();
        for dim in [128, 256, 512] {
            let t = decode_overview_thumbnail(&path, dim).unwrap();
            assert_eq!(t.width.max(t.height), dim);
            assert_eq!(t.bgra.len(), (t.width * t.height * 4) as usize);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn strips_camera_letterbox_bars_without_cropping_dark_skies() {
        // 1. 160x120 (4:3) embedded thumbnail with 7px black bars top/bottom (3:2 photo inside)
        //    plus a dark sky (luma ~6) in rows 7..16 on the top only.
        let (w, h) = (160u32, 120u32);
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let off = ((y * w + x) * 4) as usize;
                let (r, g, b) = if y < 7 || y >= 113 {
                    (0, 0, 0) // baked-in camera letterbox bar
                } else if y < 18 {
                    (4, 5, 6) // dark night sky at top of photo
                } else {
                    (180, 140, 80) // lit subject + bottom trees
                };
                bgra[off] = b;
                bgra[off + 1] = g;
                bgra[off + 2] = r;
                bgra[off + 3] = 255;
            }
        }
        let (cw, ch, cropped) = crop_embedded_letterbox_bars(w, h, bgra);
        assert_eq!((cw, ch), (160, 106), "should crop symmetric 7px bars while preserving dark sky");
        // Bottom row of cropped image should be lit trees, not black!
        let bot_off = ((ch - 1) * cw * 4) as usize;
        assert!(cropped[bot_off + 2] > 150);

        // 2. Genuine 4:3 night photo (dark sky at top only, NO bar at bottom) must NOT be cropped!
        let mut night = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let off = ((y * w + x) * 4) as usize;
                let val = if y < 25 { 2 } else { 140 };
                night[off] = val;
                night[off + 1] = val;
                night[off + 2] = val;
                night[off + 3] = 255;
            }
        }
        let (nw, nh, _) = crop_embedded_letterbox_bars(w, h, night);
        assert_eq!((nw, nh), (160, 120));

        // 3. Pure-black lens-cap photo must NOT be cropped!
        let black = vec![0u8; (w * h * 4) as usize];
        let (bw, bh, _) = crop_embedded_letterbox_bars(w, h, black);
        assert_eq!((bw, bh), (160, 120));
    }

    #[test]
    fn decodes_thumbnails_on_real_test_assets() {
        let dir = Path::new("test_assets");
        if !dir.exists() {
            return;
        }
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let p = entry.path();
            if crate::core::decode::is_supported_extension(&p) {
                let t0 = std::time::Instant::now();
                let thumb = decode_thumbnail_with_max_dim(&p, 96)
                    .unwrap_or_else(|| panic!("thumbnail failed on {}", p.display()));
                println!(
                    "[Thumb] {:32} {}x{} in {:?}",
                    p.file_name().unwrap().to_string_lossy(),
                    thumb.width,
                    thumb.height,
                    t0.elapsed()
                );
                assert!(thumb.width > 0 && thumb.width <= 96);
                assert!(thumb.height > 0 && thumb.height <= 96);
            }
        }
    }
}

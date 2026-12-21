use crate::core::canvas::ViewTransform;
use image::ImageDecoder;
use jxl_oxide::{AuxBoxData, EnumColourEncoding, JxlImage, RenderingIntent};
use qcms::{DataType, Intent, Profile, Transform};
use std::fs;
use std::io::Cursor;
use std::path::Path;
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

/// D3D11 Feature Level 11.0+ maximum 2D texture dimension.
pub const MAX_GPU_TEXTURE_DIM: u32 = 16_384;

/// Lightweight metadata kept in window state after GPU texture upload (pixels can be freed!).
#[derive(Debug, Clone)]
pub struct ImageMeta {
    /// Physical dimensions of the uploaded GPU bitmap (may be capped if source > 16,384 px).
    pub texture_width: u32,
    pub texture_height: u32,
    /// Original un-capped pixel dimensions (before user view rotation, after decoder-applied orientation).
    pub natural_width: u32,
    pub natural_height: u32,
    /// Base orientation from EXIF (applied on GPU at zero CPU cost!).
    pub base_orientation: ViewTransform,
    /// True if any pixel has alpha < 255 (controls checkerboard & D2D alpha mode).
    pub has_alpha: bool,
    pub file_size_bytes: u64,
    pub format_name: &'static str,
    pub color_space: String,
    pub date_label: Option<String>,
}

#[derive(Debug, Clone)]
pub struct DecodedImage {
    pub meta: ImageMeta,
    /// BGRA8 pixels (`texture_width * texture_height * 4`). Premultiplied if `meta.has_alpha` is true,
    /// otherwise opaque `BGRX` (`a == 255`).
    pub bgra: Vec<u8>,
}

pub const SUPPORTED_EXTENSIONS: &[&str] = &[
    "jpg", "jpeg", "jpe", "jfif", "png", "webp", "gif", "bmp", "tif", "tiff", "ico", "tga", "qoi",
    "jxl",
];

pub fn is_supported_extension(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    let lower = ext.to_ascii_lowercase();
    SUPPORTED_EXTENSIONS.contains(&lower.as_str())
}

fn is_jxl_magic(bytes: &[u8]) -> bool {
    if bytes.len() >= 2 && bytes[0] == 0xFF && bytes[1] == 0x0A {
        return true;
    }
    bytes.len() >= 12
        && bytes[0..12]
            == [
                0x00, 0x00, 0x00, 0x0C, 0x4A, 0x58, 0x4C, 0x20, 0x0D, 0x0A, 0x87, 0x0A,
            ]
}

#[derive(Debug, Default)]
struct ExifSummary {
    orientation: u16,
    date_taken: Option<String>,
    exif_color_space: Option<String>,
}

fn extract_exif_fields(exif: &exif::Exif) -> ExifSummary {
    let mut summary = ExifSummary {
        orientation: 1,
        date_taken: None,
        exif_color_space: None,
    };

    if let Some(field) = exif.get_field(exif::Tag::Orientation, exif::In::PRIMARY)
        && let Some(v) = field.value.get_uint(0)
    {
        summary.orientation = v as u16;
    }

    if let Some(field) = exif
        .get_field(exif::Tag::DateTimeOriginal, exif::In::PRIMARY)
        .or_else(|| exif.get_field(exif::Tag::DateTime, exif::In::PRIMARY))
    {
        let raw = field.display_value().to_string();
        let normalized = normalize_exif_date(&raw);
        if !normalized.is_empty() {
            summary.date_taken = Some(normalized);
        }
    }

    if let Some(field) = exif.get_field(exif::Tag::ColorSpace, exif::In::PRIMARY)
        && let Some(v) = field.value.get_uint(0)
    {
        summary.exif_color_space = match v {
            1 => Some("sRGB".to_string()),
            2 => Some("AdobeRGB".to_string()),
            _ => None,
        };
    }

    summary
}

fn parse_exif_from_container(bytes: &[u8]) -> ExifSummary {
    match exif::Reader::new().read_from_container(&mut Cursor::new(bytes)) {
        Ok(exif) => extract_exif_fields(&exif),
        Err(_) => ExifSummary {
            orientation: 1,
            ..Default::default()
        },
    }
}

fn parse_exif_from_raw_tiff(tiff_bytes: &[u8]) -> ExifSummary {
    match exif::Reader::new().read_raw(tiff_bytes.to_vec()) {
        Ok(exif) => extract_exif_fields(&exif),
        Err(_) => ExifSummary {
            orientation: 1,
            ..Default::default()
        },
    }
}

fn normalize_exif_date(raw: &str) -> String {
    let trimmed = raw.trim().trim_matches('"');
    let mut parts = trimmed.splitn(2, ' ');
    let date_part = parts.next().unwrap_or("").replace([':', '-'], "/");
    match parts.next() {
        Some(time_part) if !date_part.is_empty() => format!("{date_part} {time_part}"),
        _ => date_part,
    }
}

/// Properly parses the ICC `desc` tag (`desc` v2 ASCII or `mluc` v4 UTF-16BE) from the ICC header tag table.
pub fn parse_icc_description(icc: &[u8]) -> Option<String> {
    if icc.len() < 132 {
        return None;
    }
    let tag_count = u32::from_be_bytes(icc[128..132].try_into().ok()?) as usize;
    let table_end = 132usize.checked_add(tag_count.checked_mul(12)?)?;
    if table_end > icc.len() {
        return None;
    }

    for i in 0..tag_count {
        let entry = &icc[132 + i * 12..132 + (i + 1) * 12];
        if &entry[0..4] != b"desc" {
            continue;
        }
        let offset = u32::from_be_bytes(entry[4..8].try_into().ok()?) as usize;
        let size = u32::from_be_bytes(entry[8..12].try_into().ok()?) as usize;
        let end = offset.checked_add(size)?;
        if end > icc.len() || size < 12 {
            return None;
        }
        let tag = &icc[offset..end];
        match &tag[0..4] {
            // ICC v2 'desc'
            b"desc" => {
                let ascii_len = u32::from_be_bytes(tag[8..12].try_into().ok()?) as usize;
                let str_end = 12usize.checked_add(ascii_len)?.min(tag.len());
                let raw = &tag[12..str_end];
                let s = String::from_utf8_lossy(raw)
                    .trim_end_matches('\0')
                    .trim()
                    .to_string();
                return (!s.is_empty()).then_some(s);
            }
            // ICC v4 'mluc' (multiLocalizedUnicodeType)
            b"mluc" if tag.len() >= 28 => {
                let rec_count = u32::from_be_bytes(tag[8..12].try_into().ok()?) as usize;
                if rec_count == 0 {
                    return None;
                }
                let str_len = u32::from_be_bytes(tag[20..24].try_into().ok()?) as usize;
                let str_off = u32::from_be_bytes(tag[24..28].try_into().ok()?) as usize;
                let str_end = str_off.checked_add(str_len)?;
                if str_end > tag.len() || str_len < 2 {
                    return None;
                }
                let u16s: Vec<u16> = tag[str_off..str_end]
                    .chunks_exact(2)
                    .map(|c| u16::from_be_bytes([c[0], c[1]]))
                    .collect();
                let s = String::from_utf16_lossy(&u16s)
                    .trim_end_matches('\0')
                    .trim()
                    .to_string();
                return (!s.is_empty()).then_some(s);
            }
            _ => return None,
        }
    }
    None
}

fn friendly_icc_label(icc: &[u8]) -> String {
    let Some(desc) = parse_icc_description(icc) else {
        return "ICC".to_string();
    };
    let lower = desc.to_ascii_lowercase();
    if lower.contains("display p3") || lower == "p3" || lower.contains("dci-p3") {
        "Display P3".to_string()
    } else if lower.contains("adobe rgb") || lower.contains("adobergb") {
        "AdobeRGB".to_string()
    } else if lower.contains("prophoto") {
        "ProPhoto".to_string()
    } else if lower.contains("linear") && lower.contains("srgb") {
        "Linear sRGB".to_string()
    } else if lower.contains("srgb") {
        "sRGB".to_string()
    } else if desc.len() <= 18 {
        desc
    } else {
        "ICC".to_string()
    }
}

/// Cached output sRGB profile (pre-cached once per process instead of per image!).
fn cached_output_profile() -> &'static Profile {
    static OUTPUT_PROFILE: OnceLock<Box<Profile>> = OnceLock::new();
    OUTPUT_PROFILE
        .get_or_init(|| {
            let mut profile = Profile::new_sRGB();
            profile.precache_output_transform();
            profile
        })
        .as_ref()
}

/// Returns true only for known standard gamma-encoded sRGB profiles where transform is a no-op.
fn is_standard_srgb_icc(icc: &[u8]) -> bool {
    let Some(desc) = parse_icc_description(icc) else {
        return false;
    };
    let lower = desc.to_ascii_lowercase();
    !lower.contains("linear")
        && !lower.contains("scrgb")
        && !lower.contains("v4")
        && (lower == "srgb"
            || lower.contains("srgb iec61966-2.1")
            || lower.contains("srgb built-in")
            || lower.contains("srgb color space profile"))
}

/// Applies ICC -> sRGB color transform directly in-place on straight (un-premultiplied) BGRA8.
fn apply_icc_to_bgra8_in_place(bgra: &mut [u8], icc_bytes: &[u8]) {
    if is_standard_srgb_icc(icc_bytes) {
        return;
    }
    let Some(input_profile) = Profile::new_from_slice(icc_bytes, false) else {
        return;
    };
    let output_profile = cached_output_profile();
    let Some(transform) = Transform::new(
        &input_profile,
        output_profile,
        DataType::BGRA8,
        Intent::default(),
    ) else {
        return;
    };
    transform.apply(bgra);
}

/// Single-pass RGB8 -> opaque BGRX8 using uninitialized capacity (avoids double-writing RAM!).
fn rgb8_to_bgrx8(rgb: &[u8]) -> Vec<u8> {
    let pixel_count = rgb.len() / 3;
    let byte_len = pixel_count * 4;
    let mut bgra: Vec<u8> = Vec::with_capacity(byte_len);
    let out = bgra.spare_capacity_mut();
    for (src, dst) in rgb.chunks_exact(3).zip(out.chunks_exact_mut(4)) {
        dst[0].write(src[2]);
        dst[1].write(src[1]);
        dst[2].write(src[0]);
        dst[3].write(255);
    }
    // SAFETY: `pixel_count * 4 == byte_len` and every element in `out[..byte_len]` was written above.
    unsafe {
        bgra.set_len(byte_len);
    }
    bgra
}

/// Single-pass Luma8 -> opaque BGRX8 (zero redundant memset).
fn luma8_to_bgrx8(gray: &[u8]) -> Vec<u8> {
    let byte_len = gray.len() * 4;
    let mut bgra: Vec<u8> = Vec::with_capacity(byte_len);
    let out = bgra.spare_capacity_mut();
    for (&v, dst) in gray.iter().zip(out.chunks_exact_mut(4)) {
        dst[0].write(v);
        dst[1].write(v);
        dst[2].write(v);
        dst[3].write(255);
    }
    // SAFETY: `gray.len() * 4 == byte_len` and every element in `out[..byte_len]` was written above.
    unsafe {
        bgra.set_len(byte_len);
    }
    bgra
}

/// Single-pass LumaA8 -> straight BGRA8, returning `has_alpha`.
fn lumaa8_to_bgra8(gray_a: &[u8]) -> (Vec<u8>, bool) {
    let pixel_count = gray_a.len() / 2;
    let byte_len = pixel_count * 4;
    let mut bgra: Vec<u8> = Vec::with_capacity(byte_len);
    let out = bgra.spare_capacity_mut();
    let mut has_alpha = false;
    for (src, dst) in gray_a.chunks_exact(2).zip(out.chunks_exact_mut(4)) {
        let v = src[0];
        let a = src[1];
        if a != 255 {
            has_alpha = true;
        }
        dst[0].write(v);
        dst[1].write(v);
        dst[2].write(v);
        dst[3].write(a);
    }
    // SAFETY: `pixel_count * 4 == byte_len` and every element in `out[..byte_len]` was written above.
    unsafe {
        bgra.set_len(byte_len);
    }
    (bgra, has_alpha)
}

/// Swizzles RGBA8 -> straight BGRA8 **in-place** (zero extra allocation!), returning `has_alpha`.
fn rgba8_to_bgra8_in_place(buf: &mut [u8]) -> bool {
    let mut has_alpha = false;
    for px in buf.chunks_exact_mut(4) {
        px.swap(0, 2);
        if px[3] != 255 {
            has_alpha = true;
        }
    }
    has_alpha
}

/// Premultiplies straight BGRA8 **in-place** (only called when `has_alpha == true`).
fn premultiply_bgra8_in_place(bgra: &mut [u8]) {
    for px in bgra.chunks_exact_mut(4) {
        let a = px[3] as u32;
        if a == 255 {
            continue;
        }
        if a == 0 {
            px[0] = 0;
            px[1] = 0;
            px[2] = 0;
        } else {
            px[0] = ((px[0] as u32 * a + 127) / 255) as u8;
            px[1] = ((px[1] as u32 * a + 127) / 255) as u8;
            px[2] = ((px[2] as u32 * a + 127) / 255) as u8;
        }
    }
}

/// Fast 2x/N-box downscale for ultra-large images exceeding D3D11's 16,384 px hardware limit.
fn downscale_bgra_if_oversized(width: u32, height: u32, bgra: Vec<u8>) -> (u32, u32, Vec<u8>) {
    if width <= MAX_GPU_TEXTURE_DIM && height <= MAX_GPU_TEXTURE_DIM {
        return (width, height, bgra);
    }
    let scale = (MAX_GPU_TEXTURE_DIM as f64 / width as f64)
        .min(MAX_GPU_TEXTURE_DIM as f64 / height as f64);
    let new_w = ((width as f64 * scale).floor() as u32).clamp(1, MAX_GPU_TEXTURE_DIM);
    let new_h = ((height as f64 * scale).floor() as u32).clamp(1, MAX_GPU_TEXTURE_DIM);

    let mut out = vec![0u8; (new_w as usize) * (new_h as usize) * 4];
    for dy in 0..new_h {
        let sy = ((dy as u64 * height as u64) / new_h as u64) as usize;
        let src_row = sy * (width as usize) * 4;
        let dst_row = (dy as usize) * (new_w as usize) * 4;
        for dx in 0..new_w {
            let sx = ((dx as u64 * width as u64) / new_w as u64) as usize;
            let s = src_row + sx * 4;
            let d = dst_row + (dx as usize) * 4;
            out[d..d + 4].copy_from_slice(&bgra[s..s + 4]);
        }
    }
    (new_w, new_h, out)
}

struct JxlDecoded {
    width: u32,
    height: u32,
    bgra_straight: Vec<u8>,
    has_alpha: bool,
    color_space: String,
    icc_to_apply: Option<Vec<u8>>,
    exif: ExifSummary,
}

fn decode_jxl_bytes(bytes: &[u8]) -> Result<JxlDecoded, String> {
    let mut image = JxlImage::builder()
        .read(Cursor::new(bytes))
        .map_err(|e| format!("JXL open failed: {e}"))?;

    // Extract EXIF from JXL container (handles Brotli-compressed `brob` EXIF boxes automatically!).
    let exif = match image.aux_boxes().first_exif() {
        Ok(AuxBoxData::Data(raw_exif)) => {
            let off = raw_exif.tiff_header_offset() as usize;
            parse_exif_from_raw_tiff(&raw_exif.payload()[off..])
        }
        _ => ExifSummary {
            orientation: 1,
            ..Default::default()
        },
    };

    // Remember original color space label before requesting sRGB rendering.
    let original_icc = image.rendered_icc();
    let original_label = if !original_icc.is_empty() {
        friendly_icc_label(&original_icc)
    } else {
        "sRGB".to_string()
    };

    // Ask jxl-oxide to render directly to perceptual sRGB in float space (handles linear, XYB,
    // Display P3, grayscale, etc. cleanly without 8-bit banding or linear-darkness bugs).
    image.request_color_encoding(EnumColourEncoding::srgb(RenderingIntent::Perceptual));

    let render = image
        .render_frame(0)
        .map_err(|e| format!("JXL render failed: {e}"))?;

    // Use `stream()` so jxl-oxide writes ONLY color + alpha channels directly to u8
    // (avoiding a giant intermediate f32 FrameBuffer and ignoring depth/spot extra channels!).
    let mut stream = render.stream();
    let width = stream.width();
    let height = stream.height();
    let channels = stream.channels() as usize;
    let pixel_count = (width as usize) * (height as usize);
    let mut raw = vec![0u8; pixel_count * channels];
    stream.write_to_buffer(&mut raw);

    let (bgra_straight, has_alpha) = match channels {
        1 => (luma8_to_bgrx8(&raw), false),
        2 => lumaa8_to_bgra8(&raw),
        3 => (rgb8_to_bgrx8(&raw), false),
        4 => {
            let has_alpha = rgba8_to_bgra8_in_place(&mut raw);
            (raw, has_alpha)
        }
        _ => {
            // CMYK / CMYKA (rare): simple CMYK -> BGRA conversion
            let mut out = vec![255u8; pixel_count * 4];
            let mut has_alpha = false;
            for (src, dst) in raw.chunks_exact(channels).zip(out.chunks_exact_mut(4)) {
                let c = src[0] as u32;
                let m = src[1] as u32;
                let y = src[2] as u32;
                let k = src[3] as u32;
                let inv_k = 255 - k;
                dst[2] = (((255 - c) * inv_k + 127) / 255) as u8;
                dst[1] = (((255 - m) * inv_k + 127) / 255) as u8;
                dst[0] = (((255 - y) * inv_k + 127) / 255) as u8;
                if channels >= 5 {
                    dst[3] = src[4];
                    if src[4] != 255 {
                        has_alpha = true;
                    }
                }
            }
            (out, has_alpha)
        }
    };

    // If jxl-oxide couldn't internally convert a custom embedded ICC profile to sRGB,
    // `rendered_icc()` will still contain that non-sRGB ICC so qcms can apply it.
    let rendered_icc = image.rendered_icc();
    let icc_to_apply = (!rendered_icc.is_empty() && !is_standard_srgb_icc(&rendered_icc))
        .then_some(rendered_icc);

    Ok(JxlDecoded {
        width,
        height,
        bgra_straight,
        has_alpha,
        color_space: original_label,
        icc_to_apply,
        exif,
    })
}

fn format_label(fmt: image::ImageFormat) -> &'static str {
    match fmt {
        image::ImageFormat::Jpeg => "JPEG",
        image::ImageFormat::Png => "PNG",
        image::ImageFormat::WebP => "WebP",
        image::ImageFormat::Gif => "GIF",
        image::ImageFormat::Bmp => "BMP",
        image::ImageFormat::Tiff => "TIFF",
        image::ImageFormat::Ico => "ICO",
        image::ImageFormat::Tga => "TGA",
        image::ImageFormat::Qoi => "QOI",
        _ => "Image",
    }
}

fn format_file_mtime(path: &Path) -> Option<String> {
    let modified = fs::metadata(path).ok()?.modified().ok()?;
    format_system_time_utc_approx(modified)
}

fn format_system_time_utc_approx(t: SystemTime) -> Option<String> {
    let secs = t.duration_since(UNIX_EPOCH).ok()?.as_secs();
    // Howard Hinnant's civil_from_days algorithm (zero external crate overhead).
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    Some(format!(
        "{year:04}/{m:02}/{d:02} {hour:02}:{minute:02}:{second:02}"
    ))
}

/// Decodes an image file into BGRA8 + metadata with minimal memory copies.
pub fn decode_file(path: &Path) -> Result<DecodedImage, String> {
    let bytes = fs::read(path).map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
    let file_size_bytes = bytes.len() as u64;
    let mut decoded = decode_bytes(&bytes, file_size_bytes, path)?;
    if decoded.meta.date_label.is_none() {
        decoded.meta.date_label = format_file_mtime(path);
    }
    Ok(decoded)
}

pub fn decode_bytes(
    bytes: &[u8],
    file_size_bytes: u64,
    path: &Path,
) -> Result<DecodedImage, String> {
    let ext_is_jxl = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("jxl"));

    let (
        natural_width,
        natural_height,
        mut bgra,
        has_alpha,
        icc_to_apply,
        color_space,
        format_name,
        base_orientation,
        date_label,
    ) = if ext_is_jxl || is_jxl_magic(bytes) {
        // jxl-oxide `stream()` already applies JXL orientation, so GPU base_orientation is IDENTITY.
        let jxl = decode_jxl_bytes(bytes)?;
        (
            jxl.width,
            jxl.height,
            jxl.bgra_straight,
            jxl.has_alpha,
            jxl.icc_to_apply,
            jxl.color_space,
            "JPEG XL",
            ViewTransform::IDENTITY,
            jxl.exif.date_taken,
        )
    } else {
        let exif_summary = parse_exif_from_container(bytes);
        let reader = image::ImageReader::new(Cursor::new(bytes))
            .with_guessed_format()
            .map_err(|e| format!("Format detection failed: {e}"))?;
        let fmt = reader
            .format()
            .ok_or_else(|| format!("Unsupported image format: {}", path.display()))?;
        let mut decoder = reader
            .into_decoder()
            .map_err(|e| format!("Decoder init failed: {e}"))?;
        let icc = decoder.icc_profile().ok().flatten();
        let dyn_img = image::DynamicImage::from_decoder(decoder)
            .map_err(|e| format!("Image decode failed: {e}"))?;

        let (w, h) = (dyn_img.width(), dyn_img.height());
        // Zero-extra-copy fast paths by native decoded pixel layout!
        let (bgra_straight, has_alpha) = match dyn_img {
            image::DynamicImage::ImageRgb8(rgb) => (rgb8_to_bgrx8(rgb.as_raw()), false),
            image::DynamicImage::ImageLuma8(gray) => (luma8_to_bgrx8(gray.as_raw()), false),
            image::DynamicImage::ImageLumaA8(gray_a) => lumaa8_to_bgra8(gray_a.as_raw()),
            image::DynamicImage::ImageRgba8(rgba) => {
                let mut raw = rgba.into_raw();
                let has_alpha = rgba8_to_bgra8_in_place(&mut raw);
                (raw, has_alpha)
            }
            other => {
                let mut raw = other.into_rgba8().into_raw();
                let has_alpha = rgba8_to_bgra8_in_place(&mut raw);
                (raw, has_alpha)
            }
        };

        let color_space = if let Some(ref icc_bytes) = icc {
            friendly_icc_label(icc_bytes)
        } else {
            exif_summary
                .exif_color_space
                .unwrap_or_else(|| "sRGB".to_string())
        };

        (
            w,
            h,
            bgra_straight,
            has_alpha,
            icc,
            color_space,
            format_label(fmt),
            ViewTransform::from_exif(exif_summary.orientation),
            exif_summary.date_taken,
        )
    };

    // Apply ICC transform on straight BGRA8 before premultiplication.
    if let Some(ref icc_bytes) = icc_to_apply {
        apply_icc_to_bgra8_in_place(&mut bgra, icc_bytes);
    }

    if has_alpha {
        premultiply_bgra8_in_place(&mut bgra);
    }

    let (texture_width, texture_height, bgra) =
        downscale_bgra_if_oversized(natural_width, natural_height, bgra);

    Ok(DecodedImage {
        meta: ImageMeta {
            texture_width,
            texture_height,
            natural_width,
            natural_height,
            base_orientation,
            has_alpha,
            file_size_bytes,
            format_name,
            color_space,
            date_label,
        },
        bgra,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_synthetic_transparent_png_and_premultiplies_alpha() {
        let mut img = image::RgbaImage::new(2, 2);
        img.put_pixel(0, 0, image::Rgba([200, 100, 50, 255]));
        img.put_pixel(1, 0, image::Rgba([200, 100, 50, 0]));
        img.put_pixel(0, 1, image::Rgba([200, 100, 50, 128]));
        img.put_pixel(1, 1, image::Rgba([255, 255, 255, 255]));

        let mut png_bytes = Vec::new();
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut Cursor::new(&mut png_bytes), image::ImageFormat::Png)
            .unwrap();

        let decoded = decode_bytes(&png_bytes, png_bytes.len() as u64, Path::new("test.png"))
            .expect("should decode synthetic png");
        assert_eq!((decoded.meta.texture_width, decoded.meta.texture_height), (2, 2));
        assert_eq!(decoded.meta.format_name, "PNG");
        assert!(decoded.meta.has_alpha);
        assert_eq!(&decoded.bgra[0..4], &[50, 100, 200, 255]);
        assert_eq!(&decoded.bgra[4..8], &[0, 0, 0, 0]);
        assert_eq!(decoded.bgra[11], 128);
        assert!((decoded.bgra[10] as i32 - 100).abs() <= 1);
    }

    #[test]
    fn decodes_opaque_jpeg_without_alpha_flag() {
        let img = image::RgbImage::from_pixel(4, 4, image::Rgb([120, 40, 200]));
        let mut jpg_bytes = Vec::new();
        image::DynamicImage::ImageRgb8(img)
            .write_to(&mut Cursor::new(&mut jpg_bytes), image::ImageFormat::Jpeg)
            .unwrap();

        let decoded = decode_bytes(&jpg_bytes, jpg_bytes.len() as u64, Path::new("test.jpg"))
            .expect("should decode synthetic jpeg");
        assert_eq!((decoded.meta.natural_width, decoded.meta.natural_height), (4, 4));
        assert_eq!(decoded.meta.format_name, "JPEG");
        assert!(!decoded.meta.has_alpha);
        assert_eq!(decoded.bgra[3], 255);
    }

    #[test]
    fn icc_desc_parser_reads_v2_description_tag_only() {
        // Minimal synthetic ICC v2 header + 1 'desc' tag = "Display P3"
        let mut icc = vec![0u8; 200];
        icc[128..132].copy_from_slice(&1u32.to_be_bytes());
        icc[132..136].copy_from_slice(b"desc");
        icc[136..140].copy_from_slice(&144u32.to_be_bytes());
        icc[140..144].copy_from_slice(&32u32.to_be_bytes());
        icc[144..148].copy_from_slice(b"desc");
        let name = b"Display P3\0";
        icc[152..156].copy_from_slice(&(name.len() as u32).to_be_bytes());
        icc[156..156 + name.len()].copy_from_slice(name);

        assert_eq!(parse_icc_description(&icc).as_deref(), Some("Display P3"));
        assert_eq!(friendly_icc_label(&icc), "Display P3");
        assert!(!is_standard_srgb_icc(&icc));
    }

    #[test]
    fn detects_jxl_magic_headers() {
        assert!(is_jxl_magic(&[0xFF, 0x0A, 0x00]));
        assert!(is_jxl_magic(&[
            0x00, 0x00, 0x00, 0x0C, 0x4A, 0x58, 0x4C, 0x20, 0x0D, 0x0A, 0x87, 0x0A
        ]));
        assert!(!is_jxl_magic(&[0x89, 0x50, 0x4E, 0x47]));
    }
}

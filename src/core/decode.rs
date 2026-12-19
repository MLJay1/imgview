use image::ImageDecoder;
use jxl_oxide::JxlImage;
use qcms::{DataType, Intent, Profile, Transform};
use std::fs;
use std::io::Cursor;
use std::path::Path;

#[derive(Debug, Clone)]
pub struct DecodedImage {
    pub width: u32,
    pub height: u32,
    /// Premultiplied BGRA8 pixels (`width * height * 4`), ready for Direct2D `CreateBitmap`.
    pub bgra_premul: Vec<u8>,
    pub file_size_bytes: u64,
    pub format_name: &'static str,
    pub color_space: String,
    pub date_label: Option<String>,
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
    // Bare JXL codestream: FF 0A
    if bytes.len() >= 2 && bytes[0] == 0xFF && bytes[1] == 0x0A {
        return true;
    }
    // JXL ISOBMFF container: 00 00 00 0C 4A 58 4C 20 0D 0A 87 0A
    bytes.len() >= 12
        && bytes[0..12] == [0x00, 0x00, 0x00, 0x0C, 0x4A, 0x58, 0x4C, 0x20, 0x0D, 0x0A, 0x87, 0x0A]
}

#[derive(Debug, Default)]
struct ExifSummary {
    orientation: u16,
    date_taken: Option<String>,
    exif_color_space: Option<String>,
}

fn parse_exif_summary(bytes: &[u8]) -> ExifSummary {
    let mut summary = ExifSummary {
        orientation: 1,
        date_taken: None,
        exif_color_space: None,
    };

    let Ok(exif) = exif::Reader::new().read_from_container(&mut Cursor::new(bytes)) else {
        return summary;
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
        // EXIF dates look like "2026-08-19 06:59:27" or "2026:08:19 06:59:27".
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

fn normalize_exif_date(raw: &str) -> String {
    let trimmed = raw.trim().trim_matches('"');
    let mut parts = trimmed.splitn(2, ' ');
    let date_part = parts.next().unwrap_or("").replace([':', '-'], "/");
    match parts.next() {
        Some(time_part) if !date_part.is_empty() => format!("{date_part} {time_part}"),
        _ => date_part,
    }
}

fn detect_icc_label(icc_bytes: &[u8]) -> String {
    // Check ASCII substring hints in ICC description tag for clean human-readable labels.
    let ascii: String = icc_bytes
        .iter()
        .map(|&b| if (0x20..=0x7E).contains(&b) { b as char } else { ' ' })
        .collect();
    let lower = ascii.to_ascii_lowercase();
    if lower.contains("display p3") || lower.contains("p3") {
        "Display P3".to_string()
    } else if lower.contains("adobe rgb") || lower.contains("adobergb") {
        "AdobeRGB".to_string()
    } else if lower.contains("prophoto") {
        "ProPhoto".to_string()
    } else if lower.contains("srgb") {
        "sRGB".to_string()
    } else {
        "ICC".to_string()
    }
}

fn apply_icc_to_rgba8(rgba: &mut [u8], icc_bytes: &[u8]) {
    let Some(input_profile) = Profile::new_from_slice(icc_bytes, false) else {
        return;
    };
    let mut output_profile = Profile::new_sRGB();
    output_profile.precache_output_transform();
    let Some(transform) = Transform::new(
        &input_profile,
        &output_profile,
        DataType::RGBA8,
        Intent::default(),
    ) else {
        return;
    };
    transform.apply(rgba);
}

fn apply_exif_orientation(img: image::RgbaImage, orientation: u16) -> image::RgbaImage {
    match orientation {
        2 => image::imageops::flip_horizontal(&img),
        3 => image::imageops::rotate180(&img),
        4 => image::imageops::flip_vertical(&img),
        5 => image::imageops::flip_horizontal(&image::imageops::rotate90(&img)),
        6 => image::imageops::rotate90(&img),
        7 => image::imageops::flip_horizontal(&image::imageops::rotate270(&img)),
        8 => image::imageops::rotate270(&img),
        _ => img,
    }
}

fn rgba_to_premultiplied_bgra(rgba: &[u8]) -> Vec<u8> {
    let mut bgra = Vec::with_capacity(rgba.len());
    for px in rgba.chunks_exact(4) {
        let r = px[0] as u32;
        let g = px[1] as u32;
        let b = px[2] as u32;
        let a = px[3] as u32;
        if a == 255 {
            bgra.push(b as u8);
            bgra.push(g as u8);
            bgra.push(r as u8);
            bgra.push(255);
        } else if a == 0 {
            bgra.extend_from_slice(&[0, 0, 0, 0]);
        } else {
            let pr = ((r * a + 127) / 255) as u8;
            let pg = ((g * a + 127) / 255) as u8;
            let pb = ((b * a + 127) / 255) as u8;
            bgra.push(pb);
            bgra.push(pg);
            bgra.push(pr);
            bgra.push(a as u8);
        }
    }
    bgra
}

fn decode_jxl_bytes(bytes: &[u8]) -> Result<(image::RgbaImage, Option<Vec<u8>>), String> {
    let image = JxlImage::builder()
        .read(Cursor::new(bytes))
        .map_err(|e| format!("JXL open failed: {e}"))?;
    let icc = image.rendered_icc();
    let render = image
        .render_frame(0)
        .map_err(|e| format!("JXL render failed: {e}"))?;
    let fb = render.image_all_channels();
    let width = fb.width() as u32;
    let height = fb.height() as u32;
    let channels = fb.channels();
    let buf = fb.buf();

    let pixel_count = (width as usize) * (height as usize);
    let mut rgba = vec![0u8; pixel_count * 4];

    match channels {
        1 => {
            for (i, &l) in buf.iter().take(pixel_count).enumerate() {
                let v = (l.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                rgba[i * 4] = v;
                rgba[i * 4 + 1] = v;
                rgba[i * 4 + 2] = v;
                rgba[i * 4 + 3] = 255;
            }
        }
        2 => {
            for (i, px) in buf.chunks_exact(2).take(pixel_count).enumerate() {
                let v = (px[0].clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                let a = (px[1].clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                rgba[i * 4] = v;
                rgba[i * 4 + 1] = v;
                rgba[i * 4 + 2] = v;
                rgba[i * 4 + 3] = a;
            }
        }
        3 => {
            for (i, px) in buf.chunks_exact(3).take(pixel_count).enumerate() {
                rgba[i * 4] = (px[0].clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                rgba[i * 4 + 1] = (px[1].clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                rgba[i * 4 + 2] = (px[2].clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                rgba[i * 4 + 3] = 255;
            }
        }
        _ => {
            for (i, px) in buf.chunks_exact(channels).take(pixel_count).enumerate() {
                rgba[i * 4] = (px[0].clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                rgba[i * 4 + 1] = (px[1].clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                rgba[i * 4 + 2] = (px[2].clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                rgba[i * 4 + 3] = (px[3].clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            }
        }
    }

    let img = image::RgbaImage::from_raw(width, height, rgba)
        .ok_or_else(|| "JXL buffer size mismatch".to_string())?;
    Ok((img, (!icc.is_empty()).then_some(icc)))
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

/// Decodes an image file into premultiplied BGRA8 + metadata.
pub fn decode_file(path: &Path) -> Result<DecodedImage, String> {
    let bytes = fs::read(path).map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
    let file_size_bytes = bytes.len() as u64;
    decode_bytes(&bytes, file_size_bytes, path)
}

pub fn decode_bytes(bytes: &[u8], file_size_bytes: u64, path: &Path) -> Result<DecodedImage, String> {
    let exif_summary = parse_exif_summary(bytes);
    let ext_is_jxl = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("jxl"));

    let (mut rgba_img, icc_opt, format_name) = if ext_is_jxl || is_jxl_magic(bytes) {
        let (img, icc) = decode_jxl_bytes(bytes)?;
        (img, icc, "JPEG XL")
    } else {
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
        (dyn_img.to_rgba8(), icc, format_label(fmt))
    };

    let color_space = if let Some(ref icc) = icc_opt {
        let label = detect_icc_label(icc);
        if label != "sRGB" {
            apply_icc_to_rgba8(rgba_img.as_mut(), icc);
        }
        label
    } else {
        exif_summary
            .exif_color_space
            .unwrap_or_else(|| "sRGB".to_string())
    };

    if exif_summary.orientation > 1 {
        rgba_img = apply_exif_orientation(rgba_img, exif_summary.orientation);
    }

    let (width, height) = rgba_img.dimensions();
    let bgra_premul = rgba_to_premultiplied_bgra(rgba_img.as_raw());

    Ok(DecodedImage {
        width,
        height,
        bgra_premul,
        file_size_bytes,
        format_name,
        color_space,
        date_label: exif_summary.date_taken,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_synthetic_png_and_premultiplies_alpha() {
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
        assert_eq!((decoded.width, decoded.height), (2, 2));
        assert_eq!(decoded.format_name, "PNG");
        // Pixel (0, 0): BGRA [50, 100, 200, 255]
        assert_eq!(&decoded.bgra_premul[0..4], &[50, 100, 200, 255]);
        // Pixel (1, 0): alpha 0 -> premultiplied [0, 0, 0, 0]
        assert_eq!(&decoded.bgra_premul[4..8], &[0, 0, 0, 0]);
        // Pixel (0, 1): alpha 128 -> B ~25, G ~50, R ~100
        assert_eq!(decoded.bgra_premul[11], 128);
        assert!((decoded.bgra_premul[10] as i32 - 100).abs() <= 1);
    }

    #[test]
    fn decodes_synthetic_jpeg() {
        let img = image::RgbImage::from_pixel(4, 4, image::Rgb([120, 40, 200]));
        let mut jpg_bytes = Vec::new();
        image::DynamicImage::ImageRgb8(img)
            .write_to(&mut Cursor::new(&mut jpg_bytes), image::ImageFormat::Jpeg)
            .unwrap();

        let decoded = decode_bytes(&jpg_bytes, jpg_bytes.len() as u64, Path::new("test.jpg"))
            .expect("should decode synthetic jpeg");
        assert_eq!((decoded.width, decoded.height), (4, 4));
        assert_eq!(decoded.format_name, "JPEG");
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

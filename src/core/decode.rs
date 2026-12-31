use crate::core::canvas::ViewTransform;
use crate::core::shot::Shot;
use image::{AnimationDecoder, ImageDecoder};
use jxl_oxide::{AuxBoxData, EnumColourEncoding, JxlImage, RenderingIntent};
use qcms::{DataType, Intent, Profile, Transform};
use rawler::decoders::RawDecodeParams;
use rawler::imgop::chromatic_adaption::adapt_bradford;
use rawler::imgop::develop::{Intermediate, ProcessingStep, RawDevelop};
use rawler::imgop::matrix::{multiply, normalize, pseudo_inverse, transform_1d, IDENTITY_MATRIX_3};
use rawler::imgop::sensor::bayer::ppg::PPGDemosaic;
use rawler::imgop::sensor::{Demosaic, SensorType};
use rawler::imgop::srgb::srgb_apply_gamma;
use rawler::imgop::xyz::{Illuminant, SRGB_TO_XYZ_D65};
use rawler::imgop::{Dim2, Point, Rect};
use rawler::pixarray::PixF32;
use rawler::rawimage::{RawImage, RawImageData, RawPhotometricInterpretation};
use rawler::rawsource::RawSource;
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use zune_core::bytestream::ZCursor;
use zune_core::colorspace::ColorSpace as ZuneColorSpace;
use zune_core::options::DecoderOptions as ZuneOptions;
use zune_jpeg::JpegDecoder;

/// D3D11 Feature Level 11.0+ maximum 2D texture dimension.
pub const MAX_GPU_TEXTURE_DIM: u32 = 16_384;

/// Maximum decoded pixel count (256 Mi px = 16384 × 16384), shared across decoders.
const MAX_DECODE_PIXELS: u64 = 256 * 1024 * 1024;

/// Controls whether camera RAW files decode their fast embedded JPEG preview or run full demosaicing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum DecodeMode {
    #[default]
    FastPreview,
    RawDemosaic,
}

/// Rich camera EXIF details displayed lazily in the Info HUD (`I`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExifDetails {
    pub camera: Option<String>,
    pub lens: Option<String>,
    pub focal_length: Option<String>,
    pub aperture: Option<String>,
    pub shutter: Option<String>,
    pub iso: Option<String>,
    pub exposure_bias: Option<String>,
}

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
    #[allow(dead_code)]
    pub is_raw: bool,
    #[allow(dead_code)]
    pub is_raw_demosaiced: bool,
    /// True for transient medium-resolution progressive frames (e.g. CR3 1620×1080 `PRVW`)
    /// displayed immediately during rapid scrubbing before the full-res preview upgrades in place.
    pub is_progressive_preview: bool,
    /// True if the source file contains multiple animation frames (GIF, animated WebP, APNG, animated JXL).
    pub is_animated: bool,
    pub file_size_bytes: u64,
    pub format_name: &'static str,
    pub color_space: String,
    pub date_label: Option<String>,
    pub exif_details: ExifDetails,
}

impl ImageMeta {
    /// Constructs lightweight placeholder metadata when displaying an already-uploaded
    /// gallery thumbnail as an instant 0 ms bridge during rapid superscrubbing.
    pub fn thumbnail_preview(path: &Path, width: u32, height: u32, has_alpha: bool) -> Self {
        Self {
            texture_width: width,
            texture_height: height,
            natural_width: width,
            natural_height: height,
            base_orientation: ViewTransform::IDENTITY,
            has_alpha,
            is_raw: is_raw_extension(path),
            is_raw_demosaiced: false,
            is_progressive_preview: true,
            is_animated: false,
            file_size_bytes: 0,
            format_name: "Preview",
            color_space: "sRGB".into(),
            date_label: None,
            exif_details: ExifDetails::default(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct AnimFrame {
    pub bgra: Vec<u8>,
    pub delay_ms: u32,
    #[cfg_attr(not(windows), allow(dead_code))]
    pub has_alpha: bool,
}

#[derive(Debug, Clone)]
pub struct DecodedAnimation {
    #[cfg_attr(not(windows), allow(dead_code))]
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
    pub frames: Vec<AnimFrame>,
}

#[derive(Debug, Clone)]
pub struct DecodedImage {
    pub meta: ImageMeta,
    /// BGRA8 pixels (`texture_width * texture_height * 4`). Premultiplied if `meta.has_alpha` is true,
    /// otherwise opaque `BGRX` (`a == 255`).
    pub bgra: Vec<u8>,
}

pub const STANDARD_EXTENSIONS: &[&str] = &[
    "jpg",
    "jpeg",
    "jpe",
    "jfif",
    "png",
    "apng",
    "webp",
    "gif",
    "bmp",
    "tif",
    "tiff",
    "ico",
    "cur",
    "tga",
    "qoi",
    "jxl",
    "heic",
    "heif",
    "hif",
    "avif",
    "dds",
    "hdr",
    "pnm",
    "ppm",
    "pgm",
    "pbm",
    "pam",
    "ff",
    "psd",
    "psb",
    #[cfg(windows)]
    "jxr",
];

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

fn ftyp_brand_matches(bytes: &[u8], brands: &[&[u8; 4]]) -> bool {
    if bytes.len() < 12 || &bytes[4..8] != b"ftyp" {
        return false;
    }
    let box_size = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
    let end = if box_size >= 16 {
        box_size.min(bytes.len())
    } else {
        bytes.len().min(64)
    };
    let major = &bytes[8..12];
    if brands.iter().any(|b| major == *b) {
        return true;
    }
    let mut off = 16;
    while off + 4 <= end {
        let compat = &bytes[off..off + 4];
        if brands.iter().any(|b| compat == *b) {
            return true;
        }
        off += 4;
    }
    false
}

pub fn is_avif_magic(bytes: &[u8]) -> bool {
    ftyp_brand_matches(bytes, &[b"avif", b"avis"])
}

pub fn is_heic_magic(bytes: &[u8]) -> bool {
    ftyp_brand_matches(bytes, &[b"heic", b"heix", b"hevc", b"hevx", b"mif1", b"msf1"])
}

fn is_avif_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("avif"))
}

fn is_heic_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| {
            e.eq_ignore_ascii_case("heic")
                || e.eq_ignore_ascii_case("heif")
                || e.eq_ignore_ascii_case("hif")
        })
}

fn is_jxr_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("jxr"))
}

#[cfg(windows)]
fn is_wic_only_extension(path: &Path) -> bool {
    is_jxr_extension(path)
}

#[cfg(windows)]
fn wic_format_label(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "heic" | "heif" | "hif" => "HEIC",
        "avif" => "AVIF",
        "jxr" => "JPEG XR",
        _ => "Image",
    }
}

pub const RAW_EXTENSIONS: &[&str] = &[
    "cr2", "cr3", "crw", "nef", "nrw", "arw", "srf", "sr2", "dng", "raf", "orf", "ori", "rw2",
    "rwl", "pef", "srw", "3fr", "fff", "erf", "kdc", "k25", "dcr", "mrw", "mdc", "iiq", "mef",
    "mos", "x3f", "ari",
];

pub fn is_raw_extension(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    let lower = ext.to_ascii_lowercase();
    RAW_EXTENSIONS.contains(&lower.as_str())
}

pub fn is_supported_extension(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    let lower = ext.to_ascii_lowercase();
    STANDARD_EXTENSIONS.contains(&lower.as_str()) || RAW_EXTENSIONS.contains(&lower.as_str())
}

#[derive(Debug, Default)]
struct ExifSummary {
    orientation: u16,
    date_taken: Option<String>,
    date_offset_secs: Option<i32>,
    exif_color_space: Option<String>,
    details: ExifDetails,
    /// As in `Shot`.
    iso: u32,
    aperture: u32,
    shutter: u32,
    focal_length: u32,
}

fn combine_camera_name(make: Option<&str>, model: Option<&str>) -> Option<String> {
    let mk = make.map(str::trim).unwrap_or("");
    let md = model.map(str::trim).unwrap_or("");
    if md.is_empty() && mk.is_empty() {
        None
    } else if mk.is_empty() {
        Some(md.to_string())
    } else if md.is_empty() {
        Some(mk.to_string())
    } else if md.to_ascii_lowercase().starts_with(&mk.to_ascii_lowercase()) {
        Some(md.to_string())
    } else {
        Some(format!("{mk} {md}"))
    }
}

fn format_focal_mm(mm: f64) -> Option<String> {
    if !mm.is_finite() || mm <= 0.0 {
        return None;
    }
    if (mm - mm.round()).abs() < 0.05 {
        Some(format!("{:.0} mm", mm))
    } else {
        Some(format!("{:.1} mm", mm))
    }
}

fn format_aperture(fnum: f64) -> Option<String> {
    if !fnum.is_finite() || fnum <= 0.0 {
        return None;
    }
    if (fnum - fnum.round()).abs() < 0.05 {
        Some(format!("f/{:.0}", fnum))
    } else {
        Some(format!("f/{:.1}", fnum))
    }
}

fn format_shutter(num: u32, den: u32) -> Option<String> {
    if num == 0 || den == 0 {
        return None;
    }
    let secs = f64::from(num) / f64::from(den);
    if secs >= 0.4 {
        if (secs - secs.round()).abs() < 0.05 {
            Some(format!("{:.0} s", secs))
        } else {
            Some(format!("{:.1} s", secs))
        }
    } else {
        let inv = (1.0 / secs).round() as u32;
        Some(format!("1/{} s", inv.max(1)))
    }
}

fn format_ev(ev: f64) -> Option<String> {
    if !ev.is_finite() {
        return None;
    }
    if ev.abs() < 0.01 {
        Some("0 EV".to_string())
    } else {
        Some(format!("{ev:+.1} EV"))
    }
}

fn extract_exif_fields(exif: &exif::Exif) -> ExifSummary {
    let mut summary = ExifSummary {
        orientation: 1,
        date_taken: None,
        ..Default::default()
    };

    if let Some(field) = exif.get_field(exif::Tag::Orientation, exif::In::PRIMARY)
        && let Some(v) = field.value.get_uint(0)
    {
        summary.orientation = v as u16;
    }

    let date_candidates = [
        (exif::Tag::DateTimeOriginal, exif::Tag::OffsetTimeOriginal),
        (exif::Tag::DateTimeDigitized, exif::Tag::OffsetTimeDigitized),
        (exif::Tag::DateTime, exif::Tag::OffsetTime),
    ];
    for (date_tag, offset_tag) in date_candidates {
        if let Some(field) = exif.get_field(date_tag, exif::In::PRIMARY) {
            let raw = field.display_value().to_string();
            let (normalized, inline_offset) = normalize_exif_date(&raw);
            if crate::core::dates::is_date(&normalized) {
                let tag_offset = exif
                    .get_field(offset_tag, exif::In::PRIMARY)
                    .or_else(|| exif.get_field(exif::Tag::OffsetTimeOriginal, exif::In::PRIMARY))
                    .and_then(|f| crate::core::dates::parse_utc_offset(&f.display_value().to_string()));
                summary.date_taken = Some(normalized);
                summary.date_offset_secs = tag_offset.or(inline_offset);
                break;
            }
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

    let ascii_str = |tag: exif::Tag| -> Option<String> {
        exif.get_field(tag, exif::In::PRIMARY).and_then(|f| {
            let s = f.display_value().to_string();
            let clean = s.trim().trim_matches('"').trim();
            (!clean.is_empty()).then(|| clean.to_string())
        })
    };
    summary.details.camera = combine_camera_name(
        ascii_str(exif::Tag::Make).as_deref(),
        ascii_str(exif::Tag::Model).as_deref(),
    );
    summary.details.lens = ascii_str(exif::Tag::LensModel);

    if let Some(field) = exif.get_field(exif::Tag::FocalLength, exif::In::PRIMARY)
        && let exif::Value::Rational(ref v) = field.value
        && let Some(r) = v.first()
        && r.denom != 0
    {
        let mm = f64::from(r.num) / f64::from(r.denom);
        summary.details.focal_length = format_focal_mm(mm);
        summary.focal_length = mm.round() as u32;
    }
    if let Some(field) = exif.get_field(exif::Tag::FNumber, exif::In::PRIMARY)
        && let exif::Value::Rational(ref v) = field.value
        && let Some(r) = v.first()
        && r.denom != 0
    {
        let fnum = f64::from(r.num) / f64::from(r.denom);
        summary.details.aperture = format_aperture(fnum);
        summary.aperture = (fnum * 10.0).round() as u32;
    }
    if let Some(field) = exif.get_field(exif::Tag::ExposureTime, exif::In::PRIMARY)
        && let exif::Value::Rational(ref v) = field.value
        && let Some(r) = v.first()
    {
        summary.details.shutter = format_shutter(r.num, r.denom);
        summary.shutter = crate::core::shot::micros(r.num, r.denom);
    }
    if let Some(field) = exif.get_field(exif::Tag::PhotographicSensitivity, exif::In::PRIMARY)
        && let Some(iso) = field.value.get_uint(0)
        && iso > 0
    {
        summary.details.iso = Some(format!("ISO {iso}"));
        summary.iso = iso;
    }
    if let Some(field) = exif.get_field(exif::Tag::ExposureBiasValue, exif::In::PRIMARY)
        && let exif::Value::SRational(ref v) = field.value
        && let Some(r) = v.first()
        && r.denom != 0
    {
        summary.details.exposure_bias = format_ev(f64::from(r.num) / f64::from(r.denom));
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

/// The EXIF blocks of an image, read from the header of the file only. Canon CR3 files have several.
/// `embedded` is the block if the caller has it already.
fn read_exif_blocks(path: &Path, embedded: Option<&[u8]>) -> Vec<exif::Exif> {
    let from_tiff = |bytes: &[u8]| {
        exif::Reader::new()
            .continue_on_error(true)
            .read_raw(bytes.to_vec())
            .or_else(|e| e.distill_partial_result(|_| {}))
            .ok()
    };
    let read_head = |offset: u64, len: u64| -> Option<Vec<u8>> {
        use std::io::{Read, Seek, SeekFrom};
        let mut file = fs::File::open(path).ok()?;
        file.seek(SeekFrom::Start(offset)).ok()?;
        let mut head = Vec::new();
        file.take(len).read_to_end(&mut head).ok()?;
        Some(head)
    };
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or_default().to_ascii_lowercase();
    let block = match ext.as_str() {
        _ if embedded.is_some() => from_tiff(embedded.unwrap_or_default()),
        "jpg" | "jpeg" | "png" | "webp" | "jxl" => None,
        "cr3" => {
            return crate::core::cr3::parse_cr3_header(path, false)
                .map(|idx| [idx.cmt1, idx.cmt2].into_iter().flatten().filter_map(|b| from_tiff(&b)).collect())
                .unwrap_or_default();
        }
        // Fujifilm: the EXIF block is in the embedded JPEG, whose position is stored at byte 84.
        "raf" => read_head(84, 4)
            .and_then(|b| b.try_into().ok())
            .and_then(|b| read_head(u64::from(u32::from_be_bytes(b)), 256 * 1024))
            .and_then(|jpeg| exif::Reader::new().read_from_container(&mut Cursor::new(jpeg)).ok()),
        "heic" | "heif" | "hif" | "avif" => fs::File::open(path).ok().and_then(|f| {
            exif::Reader::new().read_from_container(&mut std::io::BufReader::new(f)).ok()
        }),
        // Files based on TIFF keep the interesting part at the start, before the image data.
        _ if is_raw_extension(path) || matches!(ext.as_str(), "tif" | "tiff") => {
            read_head(0, 512 * 1024).and_then(|head| from_tiff(&head))
        }
        _ => None,
    };
    block.into_iter().collect()
}

/// Capture date (`2026/05/01 12:30:00`), optional EXIF UTC offset in seconds (`OffsetTimeOriginal`),
/// and camera data, read from the header of the file only.
pub fn read_capture_timestamp(path: &Path, embedded: Option<&[u8]>) -> (Option<String>, Option<i32>, Shot) {
    if crate::core::video::is_video(path) {
        return (crate::core::video::date_taken(path), None, Shot::default());
    }
    let is_cr3 = embedded.is_none() && is_cr3_extension(path);
    let summary = if is_cr3 {
        crate::core::cr3::parse_cr3_header(path, false)
            .map(|idx| parse_cr3_exif_summary(&idx, path).0)
            .unwrap_or_default()
    } else {
        read_exif_blocks(path, embedded).first().map(extract_exif_fields).unwrap_or_default()
    };
    // Cameras write "----" for a lens they don't know.
    let lens = summary.details.lens.filter(|l| l.contains(char::is_alphanumeric));
    let shot = Shot {
        camera: summary.details.camera.unwrap_or_default(),
        lens: lens.unwrap_or_default(),
        iso: summary.iso,
        aperture: summary.aperture,
        shutter: summary.shutter,
        focal_length: summary.focal_length,
    };
    (summary.date_taken, summary.date_offset_secs, shot)
}

/// Capture date (`2026/05/01 12:30:00`) and camera data, read from the header of the file only.
/// `embedded` is the EXIF block if the caller has it already.
pub fn read_capture_info(path: &Path, embedded: Option<&[u8]>) -> (Option<String>, Shot) {
    let (date, _, shot) = read_capture_timestamp(path, embedded);
    (date, shot)
}

/// Pixel dimensions `(width, height)` after EXIF orientation, read from file headers only.
/// `embedded` is the EXIF block if the caller has it already.
pub fn read_image_dimensions(path: &Path, embedded: Option<&[u8]>) -> Option<(u32, u32)> {
    if crate::core::video::is_video(path) {
        return None;
    }
    contain_decoder_panic(None, || read_image_dimensions_inner(path, embedded))
}

fn read_image_dimensions_inner(path: &Path, embedded: Option<&[u8]>) -> Option<(u32, u32)> {
    let apply_orient = |(w, h): (u32, u32), orient: u32| -> Option<(u32, u32)> {
        if w == 0 || h == 0 {
            return None;
        }
        Some(if matches!(orient, 5..=8) { (h, w) } else { (w, h) })
    };
    let exif_orient = |blocks: &[exif::Exif]| -> u32 {
        blocks
            .iter()
            .find_map(|b| b.get_field(exif::Tag::Orientation, exif::In::PRIMARY)?.value.get_uint(0))
            .unwrap_or(1)
    };
    let exif_dims = |blocks: &[exif::Exif]| -> Option<(u32, u32)> {
        for b in blocks {
            for (wt, ht) in [
                (exif::Tag::PixelXDimension, exif::Tag::PixelYDimension),
                (exif::Tag::ImageWidth, exif::Tag::ImageLength),
            ] {
                if let (Some(w), Some(h)) = (
                    b.get_field(wt, exif::In::PRIMARY).and_then(|f| f.value.get_uint(0)),
                    b.get_field(ht, exif::In::PRIMARY).and_then(|f| f.value.get_uint(0)),
                ) && w > 0
                    && h > 0
                {
                    return Some((w, h));
                }
            }
        }
        None
    };

    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();

    if ext == "cr3" {
        let idx = crate::core::cr3::parse_cr3_header(path, false)?;
        let blocks: Vec<exif::Exif> = [idx.cmt1, idx.cmt2]
            .into_iter()
            .flatten()
            .filter_map(|b| exif::Reader::new().continue_on_error(true).read_raw(b).ok())
            .collect();
        let orient = exif_orient(&blocks);
        let raw_dims = idx
            .preview_big
            .map(|p| (p.width, p.height))
            .or_else(|| exif_dims(&blocks))
            .or_else(|| idx.prvw.map(|p| (p.width, p.height)))?;
        return apply_orient(raw_dims, orient);
    }

    if ext == "jxl" {
        use std::io::Read;
        let file = fs::File::open(path).ok()?;
        let mut buf = Vec::new();
        file.take(64 * 1024).read_to_end(&mut buf).ok()?;
        let mut uninit = JxlImage::builder().build_uninit();
        let mut pos = 0;
        while pos < buf.len() {
            let consumed = uninit.feed_bytes(&buf[pos..]).ok()?;
            pos += consumed;
            match uninit.try_init().ok()? {
                jxl_oxide::InitializeResult::Initialized(img) => {
                    let (w, h) = (img.width(), img.height());
                    return (w > 0 && h > 0).then_some((w, h));
                }
                jxl_oxide::InitializeResult::NeedMoreData(next) => {
                    uninit = next;
                    if consumed == 0 {
                        break;
                    }
                }
            }
        }
        return None;
    }

    if ext == "psd" {
        use std::io::Read;
        let mut head = [0u8; 22];
        fs::File::open(path).ok()?.read_exact(&mut head).ok()?;
        if &head[0..4] == b"8BPS" {
            let h = u32::from_be_bytes([head[14], head[15], head[16], head[17]]);
            let w = u32::from_be_bytes([head[18], head[19], head[20], head[21]]);
            return (w > 0 && h > 0).then_some((w, h));
        }
        return None;
    }

    if let Ok(reader) = image::ImageReader::open(path)
        && let Ok(reader) = reader.with_guessed_format()
        && let Ok((w, h)) = reader.into_dimensions()
        && w > 0
        && h > 0
    {
        let blocks = if embedded.is_some() {
            read_exif_blocks(path, embedded)
        } else if matches!(ext.as_str(), "jpg" | "jpeg" | "tif" | "tiff" | "webp" | "png") {
            fs::File::open(path)
                .ok()
                .and_then(|f| exif::Reader::new().read_from_container(&mut std::io::BufReader::new(f)).ok())
                .into_iter()
                .collect()
        } else {
            Vec::new()
        };
        return apply_orient((w, h), exif_orient(&blocks));
    }

    let blocks = read_exif_blocks(path, embedded);
    let dims = exif_dims(&blocks)?;
    apply_orient(dims, exif_orient(&blocks))
}

/// All EXIF fields of an image. `embedded` is the EXIF block if the caller has it already.
pub fn read_exif_fields(path: &Path, embedded: Option<&[u8]>) -> Vec<exif::Field> {
    read_exif_blocks(path, embedded)
        .iter()
        .flat_map(|block| block.fields())
        .map(|f| exif::Field { tag: f.tag, ifd_num: f.ifd_num, value: f.value.clone() })
        .collect()
}

fn normalize_exif_date(raw: &str) -> (String, Option<i32>) {
    let trimmed = raw.trim().trim_matches('"').trim();
    let sep = trimmed.find([' ', 'T', 't']);
    let (raw_date, raw_time) = match sep {
        Some(idx) => (&trimmed[..idx], Some(trimmed[idx + 1..].trim())),
        None => (trimmed, None),
    };
    let date_part = raw_date.replace([':', '-'], "/");
    let Some(time_raw) = raw_time.filter(|t| !t.is_empty() && !date_part.is_empty()) else {
        return (date_part, None);
    };
    // Split off any trailing ISO-8601 timezone offset (`Z`, `+02:00`, `-05:00`) and fractional secs.
    let (time_no_tz, offset) = if let Some(base) = time_raw.strip_suffix(['Z', 'z']) {
        (base, Some(0))
    } else if let Some(pos) = time_raw.rfind(['+', '-']) {
        match crate::core::dates::parse_utc_offset(&time_raw[pos..]) {
            Some(secs) => (&time_raw[..pos], Some(secs)),
            None => (time_raw, None),
        }
    } else {
        (time_raw, None)
    };
    let time_part = time_no_tz.split('.').next().unwrap_or(time_no_tz).trim();
    if time_part.is_empty() {
        (date_part, offset)
    } else {
        (format!("{date_part} {time_part}"), offset)
    }
}

/// Properly parses the ICC `desc` tag (`desc` v2 ASCII or `mluc` v4 UTF-16BE) from the ICC tag table.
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

fn build_bgra8_icc_transform(icc_bytes: &[u8]) -> Option<Transform> {
    if is_standard_srgb_icc(icc_bytes) {
        return None;
    }
    let input_profile = Profile::new_from_slice(icc_bytes, false)?;
    Transform::new(
        &input_profile,
        cached_output_profile(),
        DataType::BGRA8,
        Intent::default(),
    )
}

fn apply_icc_transform_to_bgra8_in_place(bgra: &mut [u8], transform: &Transform) {
    let threads = std::thread::available_parallelism()
        .map(|n| n.get().clamp(1, 8))
        .unwrap_or(1);
    if bgra.len() < 1_048_576 || threads <= 1 {
        transform.apply(bgra);
        return;
    }

    let total_px = bgra.len() / 4;
    let chunk_px = total_px.div_ceil(threads).max(65_536);
    let chunk_bytes = chunk_px * 4;
    std::thread::scope(|s| {
        for chunk in bgra.chunks_mut(chunk_bytes) {
            s.spawn(move || {
                transform.apply(chunk);
            });
        }
    });
}

fn apply_icc_to_bgra8_in_place(bgra: &mut [u8], icc_bytes: &[u8]) {
    if let Some(transform) = build_bgra8_icc_transform(icc_bytes) {
        apply_icc_transform_to_bgra8_in_place(bgra, &transform);
    }
}

/// Single-pass RGB8 -> opaque BGRX8 using uninitialized capacity (parallelized for >= 512K px).
fn rgb8_to_bgrx8(rgb: &[u8]) -> Vec<u8> {
    let pixel_count = rgb.len() / 3;
    let byte_len = pixel_count * 4;
    let mut bgra: Vec<u8> = Vec::with_capacity(byte_len);
    let out = bgra.spare_capacity_mut();
    let threads = std::thread::available_parallelism()
        .map(|n| n.get().clamp(1, 8))
        .unwrap_or(1);
    if pixel_count < 524_288 || threads <= 1 {
        for (src, dst) in rgb.chunks_exact(3).zip(out.chunks_exact_mut(4)) {
            dst[0].write(src[2]);
            dst[1].write(src[1]);
            dst[2].write(src[0]);
            dst[3].write(255);
        }
    } else {
        let chunk_px = pixel_count.div_ceil(threads);
        std::thread::scope(|s| {
            for (src_chunk, dst_chunk) in rgb
                .chunks(chunk_px * 3)
                .zip(out.chunks_mut(chunk_px * 4))
            {
                s.spawn(move || {
                    for (src, dst) in src_chunk.chunks_exact(3).zip(dst_chunk.chunks_exact_mut(4)) {
                        dst[0].write(src[2]);
                        dst[1].write(src[1]);
                        dst[2].write(src[0]);
                        dst[3].write(255);
                    }
                });
            }
        });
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

fn rgba8_to_bgra8_in_place(buf: &mut [u8]) -> bool {
    let threads = std::thread::available_parallelism()
        .map(|n| n.get().clamp(1, 8))
        .unwrap_or(1);
    if buf.len() < 2_097_152 || threads <= 1 {
        let mut has_alpha = false;
        for px in buf.chunks_exact_mut(4) {
            px.swap(0, 2);
            if px[3] != 255 {
                has_alpha = true;
            }
        }
        return has_alpha;
    }
    let total_px = buf.len() / 4;
    let chunk_bytes = total_px.div_ceil(threads) * 4;
    let any_alpha = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|s| {
        for chunk in buf.chunks_mut(chunk_bytes) {
            let flag = &any_alpha;
            s.spawn(move || {
                let mut local = false;
                for px in chunk.chunks_exact_mut(4) {
                    px.swap(0, 2);
                    if px[3] != 255 {
                        local = true;
                    }
                }
                if local {
                    flag.store(true, std::sync::atomic::Ordering::Relaxed);
                }
            });
        }
    });
    any_alpha.load(std::sync::atomic::Ordering::Relaxed)
}

pub fn premultiply_bgra8_in_place(bgra: &mut [u8]) -> bool {
    let threads = std::thread::available_parallelism()
        .map(|n| n.get().clamp(1, 8))
        .unwrap_or(1);
    let premul_slice = |slice: &mut [u8]| -> bool {
        let mut has_alpha = false;
        for px in slice.chunks_exact_mut(4) {
            let a = px[3] as u32;
            if a == 255 {
                continue;
            }
            has_alpha = true;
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
        has_alpha
    };
    if bgra.len() < 2_097_152 || threads <= 1 {
        return premul_slice(bgra);
    }
    let total_px = bgra.len() / 4;
    let chunk_bytes = total_px.div_ceil(threads) * 4;
    let any_alpha = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|s| {
        for chunk in bgra.chunks_mut(chunk_bytes) {
            let flag = &any_alpha;
            s.spawn(move || {
                if premul_slice(chunk) {
                    flag.store(true, std::sync::atomic::Ordering::Relaxed);
                }
            });
        }
    });
    any_alpha.load(std::sync::atomic::Ordering::Relaxed)
}

fn unpremultiply_bgra8_in_place(bgra: &mut [u8]) {
    for px in bgra.chunks_exact_mut(4) {
        let a = u32::from(px[3]);
        if a > 0 && a < 255 {
            px[0] = ((u32::from(px[0]) * 255 + a / 2) / a).min(255) as u8;
            px[1] = ((u32::from(px[1]) * 255 + a / 2) / a).min(255) as u8;
            px[2] = ((u32::from(px[2]) * 255 + a / 2) / a).min(255) as u8;
        }
    }
}

fn apply_icc_and_premultiply(
    bgra: &mut [u8],
    icc_transform: Option<&Transform>,
    has_alpha: bool,
    alpha_is_premultiplied: bool,
) {
    if let Some(transform) = icc_transform {
        if has_alpha && alpha_is_premultiplied {
            unpremultiply_bgra8_in_place(bgra);
            apply_icc_transform_to_bgra8_in_place(bgra, transform);
            premultiply_bgra8_in_place(bgra);
        } else {
            apply_icc_transform_to_bgra8_in_place(bgra, transform);
            if has_alpha {
                premultiply_bgra8_in_place(bgra);
            }
        }
    } else if has_alpha && !alpha_is_premultiplied {
        premultiply_bgra8_in_place(bgra);
    }
}

#[inline]
fn tonemap_hdr_channel_to_srgb_u8(v: f32) -> u8 {
    if !v.is_finite() || v <= 0.0 {
        return 0;
    }
    // Extended Reinhard tone-mapping curve (preserves midtones while rolling off bright HDR highlights).
    let mapped = v / (1.0 + v);
    (srgb_apply_gamma(mapped).clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

fn dyn_image_to_bgra(dyn_img: image::DynamicImage) -> (u32, u32, Vec<u8>, bool) {
    let (w, h) = (dyn_img.width(), dyn_img.height());
    let (bgra, has_alpha) = match dyn_img {
        image::DynamicImage::ImageRgb8(rgb) => (rgb8_to_bgrx8(rgb.as_raw()), false),
        image::DynamicImage::ImageLuma8(gray) => (luma8_to_bgrx8(gray.as_raw()), false),
        image::DynamicImage::ImageLumaA8(gray_a) => lumaa8_to_bgra8(gray_a.as_raw()),
        image::DynamicImage::ImageRgba8(rgba) => {
            let mut raw = rgba.into_raw();
            let has_alpha = rgba8_to_bgra8_in_place(&mut raw);
            (raw, has_alpha)
        }
        image::DynamicImage::ImageRgb32F(rgb_f) => {
            let src = rgb_f.as_raw();
            let pixel_count = src.len() / 3;
            let byte_len = pixel_count * 4;
            let mut bgra = Vec::with_capacity(byte_len);
            let out = bgra.spare_capacity_mut();
            for (px, dst) in src.chunks_exact(3).zip(out.chunks_exact_mut(4)) {
                dst[0].write(tonemap_hdr_channel_to_srgb_u8(px[2]));
                dst[1].write(tonemap_hdr_channel_to_srgb_u8(px[1]));
                dst[2].write(tonemap_hdr_channel_to_srgb_u8(px[0]));
                dst[3].write(255);
            }
            // SAFETY: every element in `out[..byte_len]` was written above.
            unsafe {
                bgra.set_len(byte_len);
            }
            (bgra, false)
        }
        image::DynamicImage::ImageRgba32F(rgba_f) => {
            let src = rgba_f.as_raw();
            let pixel_count = src.len() / 4;
            let byte_len = pixel_count * 4;
            let mut bgra = Vec::with_capacity(byte_len);
            let out = bgra.spare_capacity_mut();
            let mut has_alpha = false;
            for (px, dst) in src.chunks_exact(4).zip(out.chunks_exact_mut(4)) {
                let a = (px[3].clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                if a != 255 {
                    has_alpha = true;
                }
                dst[0].write(tonemap_hdr_channel_to_srgb_u8(px[2]));
                dst[1].write(tonemap_hdr_channel_to_srgb_u8(px[1]));
                dst[2].write(tonemap_hdr_channel_to_srgb_u8(px[0]));
                dst[3].write(a);
            }
            // SAFETY: every element in `out[..byte_len]` was written above.
            unsafe {
                bgra.set_len(byte_len);
            }
            (bgra, has_alpha)
        }
        other => {
            let mut raw = other.into_rgba8().into_raw();
            let has_alpha = rgba8_to_bgra8_in_place(&mut raw);
            (raw, has_alpha)
        }
    };
    (w, h, bgra, has_alpha)
}

/// Strided box-averaged downscaler into packed BGRA8 (`SRC_BPP = 4` for BGRA8, `SRC_BPP = 3` for RGB8).
fn box_downscale_to_bgra<const SRC_BPP: usize, const SRC_IS_RGB: bool>(
    src_w: u32,
    src_h: u32,
    src: &[u8],
    dst_w: u32,
    dst_h: u32,
) -> Vec<u8> {
    let sw = src_w as usize;
    let sh = src_h as usize;
    let dw = dst_w.max(1) as usize;
    let dh = dst_h.max(1) as usize;
    if sw == 0 || sh == 0 || src.len() < sw.saturating_mul(sh).saturating_mul(SRC_BPP) {
        return vec![0u8; dw * dh * 4];
    }

    let mut out = vec![0u8; dw * dh * 4];
    for dy in 0..dh {
        let y0 = (dy * sh) / dh;
        let y1 = (((dy + 1) * sh) / dh).max(y0 + 1).min(sh);
        let step_y = ((y1 - y0) / 4).max(1);
        for dx in 0..dw {
            let x0 = (dx * sw) / dw;
            let x1 = (((dx + 1) * sw) / dw).max(x0 + 1).min(sw);
            let step_x = ((x1 - x0) / 4).max(1);
            let mut sb = 0u64;
            let mut sg = 0u64;
            let mut sr = 0u64;
            let mut sa = 0u64;
            let mut cnt = 0u64;
            let mut sy = y0;
            while sy < y1 {
                let row = sy * sw * SRC_BPP;
                let mut sx = x0;
                while sx < x1 {
                    let s = row + sx * SRC_BPP;
                    if SRC_IS_RGB {
                        sr += u64::from(src[s]);
                        sg += u64::from(src[s + 1]);
                        sb += u64::from(src[s + 2]);
                    } else {
                        sb += u64::from(src[s]);
                        sg += u64::from(src[s + 1]);
                        sr += u64::from(src[s + 2]);
                        sa += u64::from(src[s + 3]);
                    }
                    cnt += 1;
                    sx += step_x;
                }
                sy += step_y;
            }
            let d = (dy * dw + dx) * 4;
            if cnt > 0 {
                out[d] = (sb / cnt) as u8;
                out[d + 1] = (sg / cnt) as u8;
                out[d + 2] = (sr / cnt) as u8;
                out[d + 3] = if SRC_IS_RGB { 255 } else { (sa / cnt) as u8 };
            }
        }
    }
    out
}

/// Fast strided box-averaged downscaler for BGRA8 buffers (shared by texture limit capping,
/// thumbnail generation, and Linux wgpu texture uploads).
pub fn downscale_bgra_box(src_w: u32, src_h: u32, src: &[u8], dst_w: u32, dst_h: u32) -> Vec<u8> {
    box_downscale_to_bgra::<4, false>(src_w, src_h, src, dst_w, dst_h)
}

/// Fast strided box-averaged downscaler from RGB8 straight into opaque BGRA8.
pub fn downscale_rgb_to_bgra_box(
    src_w: u32,
    src_h: u32,
    src: &[u8],
    dst_w: u32,
    dst_h: u32,
) -> Vec<u8> {
    box_downscale_to_bgra::<3, true>(src_w, src_h, src, dst_w, dst_h)
}

fn downscale_bgra_if_oversized(width: u32, height: u32, bgra: Vec<u8>) -> (u32, u32, Vec<u8>) {
    if width <= MAX_GPU_TEXTURE_DIM && height <= MAX_GPU_TEXTURE_DIM {
        return (width, height, bgra);
    }
    let scale = (MAX_GPU_TEXTURE_DIM as f64 / width as f64)
        .min(MAX_GPU_TEXTURE_DIM as f64 / height as f64);
    let new_w = ((width as f64 * scale).floor() as u32).clamp(1, MAX_GPU_TEXTURE_DIM);
    let new_h = ((height as f64 * scale).floor() as u32).clamp(1, MAX_GPU_TEXTURE_DIM);
    let out = downscale_bgra_box(width, height, &bgra, new_w, new_h);
    (new_w, new_h, out)
}

fn normalize_wb_coeffs(wb: [f32; 4], channels: usize) -> [f32; 4] {
    let ch = channels.min(4);
    if ch == 0 || wb[..ch].iter().any(|&v| !v.is_finite() || v <= 0.0) {
        return [1.0; 4];
    }
    let min_wb = wb[..ch].iter().copied().fold(f32::INFINITY, f32::min);
    if !min_wb.is_finite() || min_wb <= 0.0 {
        return [1.0; 4];
    }
    let mut out = [1.0f32; 4];
    for i in 0..ch {
        out[i] = wb[i] / min_wb;
    }
    out
}

fn compute_cam2rgb_matrix(raw_image: &RawImage) -> Option<[[f32; 4]; 3]> {
    let (illu, matrix) = raw_image
        .color_matrix_find_first([
            Illuminant::D65,
            Illuminant::A,
            Illuminant::B,
            Illuminant::C,
            Illuminant::D50,
            Illuminant::D55,
            Illuminant::D75,
            Illuminant::Daylight,
            Illuminant::Flash,
        ])
        .unwrap_or_else(|| (Illuminant::D65, IDENTITY_MATRIX_3.as_flattened().to_vec()));
    let d65_matrix = if illu == Illuminant::D65 {
        matrix
    } else if matrix.len() == 9 {
        let m3 = transform_1d::<3, 3>(&matrix)?;
        adapt_bradford(&illu, &Illuminant::D65, &m3)
            .as_flattened()
            .to_vec()
    } else {
        return None;
    };

    let mut xyz2cam: [[f32; 3]; 4] = [[0.0; 3]; 4];
    let components = (d65_matrix.len() / 3).min(4);
    for i in 0..components {
        for j in 0..3 {
            xyz2cam[i][j] = d65_matrix[i * 3 + j];
        }
    }
    let rgb2cam = normalize(multiply(&xyz2cam, &SRGB_TO_XYZ_D65));
    Some(pseudo_inverse(rgb2cam))
}

/// 16 KB L1-cached linear `[0.0, 1.0]` -> sRGB `u8` lookup table (exact to 0 LSB, eliminates
/// 96 million `powf(1.0 / 2.4)` calls per 32 MP RAW demosaic!).
const SRGB_LUT_MAX: usize = 16_384;

fn srgb_gamma_lut() -> &'static [u8; SRGB_LUT_MAX + 1] {
    static LUT: OnceLock<Box<[u8; SRGB_LUT_MAX + 1]>> = OnceLock::new();
    LUT.get_or_init(|| {
        let mut table = vec![0u8; SRGB_LUT_MAX + 1].into_boxed_slice();
        for (i, slot) in table.iter_mut().enumerate() {
            let lin = i as f32 / SRGB_LUT_MAX as f32;
            *slot = (srgb_apply_gamma(lin).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
        }
        table.try_into().expect("exact LUT size")
    })
}

#[inline(always)]
fn linear_to_srgb_u8_fast(v: f32, lut: &[u8; SRGB_LUT_MAX + 1]) -> u8 {
    let idx = (v.clamp(0.0, 1.0) * (SRGB_LUT_MAX as f32) + 0.5) as usize;
    lut[idx.min(SRGB_LUT_MAX)]
}

#[inline]
fn camera_rgb_to_srgb_u8(cam: [f32; 3], cam2rgb: &[[f32; 3]; 3]) -> [u8; 3] {
    let lut = srgb_gamma_lut();
    let r = cam[0].clamp(0.0, 1.0);
    let g = cam[1].clamp(0.0, 1.0);
    let b = cam[2].clamp(0.0, 1.0);
    let sr = (cam2rgb[0][0] * r + cam2rgb[0][1] * g + cam2rgb[0][2] * b).clamp(0.0, 1.0);
    let sg = (cam2rgb[1][0] * r + cam2rgb[1][1] * g + cam2rgb[1][2] * b).clamp(0.0, 1.0);
    let sb = (cam2rgb[2][0] * r + cam2rgb[2][1] * g + cam2rgb[2][2] * b).clamp(0.0, 1.0);
    [
        linear_to_srgb_u8_fast(sr, lut),
        linear_to_srgb_u8_fast(sg, lut),
        linear_to_srgb_u8_fast(sb, lut),
    ]
}

fn develop_raw_fallback(raw_image: &RawImage) -> Result<(u32, u32, Vec<u8>), String> {
    let inter = RawDevelop::new_with(&[
        ProcessingStep::Rescale,
        ProcessingStep::Demosaic,
        ProcessingStep::FujiRotate,
        ProcessingStep::CropActiveArea,
        ProcessingStep::CropDefault,
    ])
    .develop_intermediate(raw_image)
    .map_err(|e| format!("RAW demosaic failed: {e}"))?;

    let identity: [[f32; 4]; 3] = [
        [1.0, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
    ];
    let cam2rgb = compute_cam2rgb_matrix(raw_image).unwrap_or(identity);

    match inter {
        Intermediate::Monochrome(pix) => {
            let dim = pix.dim();
            let byte_len = dim.w * dim.h * 4;
            let mut bgra: Vec<u8> = Vec::with_capacity(byte_len);
            let out = bgra.spare_capacity_mut();
            for (&l, dst) in pix.data.iter().zip(out.chunks_exact_mut(4)) {
                let v = (srgb_apply_gamma(l.clamp(0.0, 1.0)).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                dst[0].write(v);
                dst[1].write(v);
                dst[2].write(v);
                dst[3].write(255);
            }
            unsafe {
                bgra.set_len(byte_len);
            }
            Ok((dim.w as u32, dim.h as u32, bgra))
        }
        Intermediate::ThreeColor(pix) => {
            let wb = normalize_wb_coeffs(raw_image.wb_coeffs, 3);
            let m3 = [
                [cam2rgb[0][0], cam2rgb[0][1], cam2rgb[0][2]],
                [cam2rgb[1][0], cam2rgb[1][1], cam2rgb[1][2]],
                [cam2rgb[2][0], cam2rgb[2][1], cam2rgb[2][2]],
            ];
            let dim = pix.dim();
            let byte_len = dim.w * dim.h * 4;
            let mut bgra: Vec<u8> = Vec::with_capacity(byte_len);
            let out = bgra.spare_capacity_mut();
            for (rgb, dst) in pix.data.iter().zip(out.chunks_exact_mut(4)) {
                let cam = [rgb[0] * wb[0], rgb[1] * wb[1], rgb[2] * wb[2]];
                let srgb = camera_rgb_to_srgb_u8(cam, &m3);
                dst[0].write(srgb[2]);
                dst[1].write(srgb[1]);
                dst[2].write(srgb[0]);
                dst[3].write(255);
            }
            unsafe {
                bgra.set_len(byte_len);
            }
            Ok((dim.w as u32, dim.h as u32, bgra))
        }
        Intermediate::FourColor(pix) => {
            let wb = normalize_wb_coeffs(raw_image.wb_coeffs, 4);
            let dim = pix.dim();
            let byte_len = dim.w * dim.h * 4;
            let mut bgra: Vec<u8> = Vec::with_capacity(byte_len);
            let out = bgra.spare_capacity_mut();
            for (c4, dst) in pix.data.iter().zip(out.chunks_exact_mut(4)) {
                let v0 = (c4[0] * wb[0]).clamp(0.0, 1.0);
                let v1 = (c4[1] * wb[1]).clamp(0.0, 1.0);
                let v2 = (c4[2] * wb[2]).clamp(0.0, 1.0);
                let v3 = (c4[3] * wb[3]).clamp(0.0, 1.0);
                let sr = (cam2rgb[0][0] * v0
                    + cam2rgb[0][1] * v1
                    + cam2rgb[0][2] * v2
                    + cam2rgb[0][3] * v3)
                    .clamp(0.0, 1.0);
                let sg = (cam2rgb[1][0] * v0
                    + cam2rgb[1][1] * v1
                    + cam2rgb[1][2] * v2
                    + cam2rgb[1][3] * v3)
                    .clamp(0.0, 1.0);
                let sb = (cam2rgb[2][0] * v0
                    + cam2rgb[2][1] * v1
                    + cam2rgb[2][2] * v2
                    + cam2rgb[2][3] * v3)
                    .clamp(0.0, 1.0);
                dst[0].write((srgb_apply_gamma(sb).clamp(0.0, 1.0) * 255.0 + 0.5) as u8);
                dst[1].write((srgb_apply_gamma(sg).clamp(0.0, 1.0) * 255.0 + 0.5) as u8);
                dst[2].write((srgb_apply_gamma(sr).clamp(0.0, 1.0) * 255.0 + 0.5) as u8);
                dst[3].write(255);
            }
            unsafe {
                bgra.set_len(byte_len);
            }
            Ok((dim.w as u32, dim.h as u32, bgra))
        }
    }
}

fn merge_exif_summaries(primary: ExifSummary, secondary: ExifSummary) -> ExifSummary {
    let known = |first: u32, second: u32| if first > 0 { first } else { second };
    ExifSummary {
        iso: known(secondary.iso, primary.iso),
        aperture: known(secondary.aperture, primary.aperture),
        shutter: known(secondary.shutter, primary.shutter),
        focal_length: known(secondary.focal_length, primary.focal_length),
        orientation: if primary.orientation > 1 {
            primary.orientation
        } else {
            secondary.orientation
        },
        date_taken: secondary.date_taken.or(primary.date_taken),
        date_offset_secs: secondary.date_offset_secs.or(primary.date_offset_secs),
        exif_color_space: primary.exif_color_space.or(secondary.exif_color_space),
        details: ExifDetails {
            camera: primary.details.camera.or(secondary.details.camera),
            lens: secondary.details.lens.or(primary.details.lens),
            focal_length: secondary.details.focal_length.or(primary.details.focal_length),
            aperture: secondary.details.aperture.or(primary.details.aperture),
            shutter: secondary.details.shutter.or(primary.details.shutter),
            iso: secondary.details.iso.or(primary.details.iso),
            exposure_bias: secondary.details.exposure_bias.or(primary.details.exposure_bias),
        },
    }
}

/// Canon CR3's `CMT2` box is a standalone TIFF whose root IFD directly contains ExifIFD tags
/// (ExposureTime, FNumber, ISO, FocalLength, LensModel, DateTimeOriginal). Appends a tiny 1-entry
/// wrapper IFD0 pointing `0x8769` (ExifIFDPointer) at the original root IFD without shifting any
/// offsets so `kamadak-exif` parses every ExifIFD tag natively.
fn parse_exif_from_cmt2_tiff(cmt2: &[u8]) -> ExifSummary {
    if cmt2.len() < 8 {
        return ExifSummary {
            orientation: 1,
            ..Default::default()
        };
    }
    let le = match &cmt2[0..4] {
        [b'I', b'I', 0x2A, 0x00] => true,
        [b'M', b'M', 0x00, 0x2A] => false,
        _ => {
            return ExifSummary {
                orientation: 1,
                ..Default::default()
            };
        }
    };
    let old_ifd0 = if le {
        u32::from_le_bytes([cmt2[4], cmt2[5], cmt2[6], cmt2[7]])
    } else {
        u32::from_be_bytes([cmt2[4], cmt2[5], cmt2[6], cmt2[7]])
    };
    let mut wrapped = Vec::with_capacity(cmt2.len() + 20);
    wrapped.extend_from_slice(cmt2);
    if wrapped.len() % 2 != 0 {
        wrapped.push(0);
    }
    let new_ifd0 = wrapped.len() as u32;
    let put16 = |dst: &mut Vec<u8>, v: u16| {
        if le {
            dst.extend_from_slice(&v.to_le_bytes());
        } else {
            dst.extend_from_slice(&v.to_be_bytes());
        }
    };
    let put32 = |dst: &mut Vec<u8>, v: u32| {
        if le {
            dst.extend_from_slice(&v.to_le_bytes());
        } else {
            dst.extend_from_slice(&v.to_be_bytes());
        }
    };
    // Patch header IFD0 pointer -> new wrapper IFD0
    let new_off_bytes = if le {
        new_ifd0.to_le_bytes()
    } else {
        new_ifd0.to_be_bytes()
    };
    wrapped[4..8].copy_from_slice(&new_off_bytes);
    // Emit 1-entry IFD0: tag 0x8769 (ExifIFDPointer), type 4 (LONG), count 1, value = old_ifd0
    put16(&mut wrapped, 1);
    put16(&mut wrapped, 0x8769);
    put16(&mut wrapped, 4);
    put32(&mut wrapped, 1);
    put32(&mut wrapped, old_ifd0);
    put32(&mut wrapped, 0);
    parse_exif_from_raw_tiff(&wrapped)
}

fn parse_cr3_exif_summary(idx: &crate::core::cr3::Cr3HeaderIndex, path: &Path) -> (ExifSummary, Option<String>) {
    let s1 = idx
        .cmt1
        .as_deref()
        .map(parse_exif_from_raw_tiff)
        .unwrap_or(ExifSummary {
            orientation: 1,
            ..Default::default()
        });
    let s2 = idx
        .cmt2
        .as_deref()
        .map(parse_exif_from_cmt2_tiff)
        .unwrap_or(ExifSummary {
            orientation: 1,
            ..Default::default()
        });
    let summary = merge_exif_summaries(s1, s2);
    let date_label = summary
        .date_taken
        .clone()
        .or_else(|| format_file_mtime(path));
    (summary, date_label)
}

fn decode_cr3_jpeg_payload(
    jpeg_bytes: &[u8],
    file_size_bytes: u64,
    natural_override: Option<(u32, u32)>,
    is_progressive_preview: bool,
    exif_summary: &ExifSummary,
    date_label: Option<String>,
) -> Option<DecodedImage> {
    if !is_jpeg_magic(jpeg_bytes) {
        return None;
    }
    let (w, h, mut bgra, icc) = decode_jpeg_direct_bgra(jpeg_bytes).ok()?;
    let color_space = if let Some(ref icc_bytes) = icc {
        let label = friendly_icc_label(icc_bytes);
        apply_icc_to_bgra8_in_place(&mut bgra, icc_bytes);
        format!("{label} (RAW Preview)")
    } else {
        let base = exif_summary
            .exif_color_space
            .as_deref()
            .unwrap_or("sRGB");
        format!("{base} (RAW Preview)")
    };
    let (tw, th, bgra) = downscale_bgra_if_oversized(w, h, bgra);
    let (nw, nh) = natural_override
        .filter(|&(ow, oh)| ow > 0 && oh > 0)
        .unwrap_or((w, h));
    Some(DecodedImage {
        meta: ImageMeta {
            texture_width: tw,
            texture_height: th,
            natural_width: nw,
            natural_height: nh,
            base_orientation: ViewTransform::from_exif(exif_summary.orientation),
            has_alpha: false,
            is_raw: true,
            is_raw_demosaiced: false,
            is_progressive_preview,
            is_animated: false,
            file_size_bytes,
            format_name: "RAW Preview",
            color_space,
            date_label,
            exif_details: exif_summary.details.clone(),
        },
        bgra,
    })
}

pub fn is_cr3_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("cr3"))
}

/// Returns `true` if `path` supports an ultra-fast (<8 ms) medium-resolution scrub preview
/// (CR3 `PRVW`, TIFF-RAW embedded JPEG preview, or JPEG MPF/EXIF embedded preview).
pub fn has_fast_scrub_preview(path: &Path) -> bool {
    is_raw_extension(path) || is_jpeg_extension(path)
}

/// Decodes a compact, ultra-fast (<8 ms) medium-resolution preview for rapid arrow-key
/// "superscrubbing" without allocating or uploading full 24–60 MP frames.
/// Returns `None` if no fast scrub preview is available for `path`.
pub fn try_decode_fast_scrub_preview(path: &Path) -> Option<DecodedImage> {
    contain_decoder_panic(None, || try_decode_fast_scrub_preview_inner(path))
}

fn try_decode_fast_scrub_preview_inner(path: &Path) -> Option<DecodedImage> {
    if is_cr3_extension(path) {
        return try_decode_cr3_compact_preview(path);
    }

    // TIFF-based RAWs (ARW, CR2, NEF, DNG, PEF, SRW, etc.): header-only embedded JPEG (~4–8 ms).
    if is_raw_extension(path) {
        if let Some(full) = try_decode_tiff_raw_fast_preview(path) {
            return Some(full);
        }
        if let Some((jpg, orient)) = crate::core::cr3::extract_tiff_raw_thumbnail_jpeg(path)
            && let Ok((w, h, mut bgra, icc)) = decode_jpeg_direct_bgra(&jpg)
        {
            if let Some(ref icc_bytes) = icc {
                apply_icc_to_bgra8_in_place(&mut bgra, icc_bytes);
            }
            let file_size_bytes = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
            return Some(DecodedImage {
                meta: ImageMeta {
                    texture_width: w,
                    texture_height: h,
                    natural_width: w,
                    natural_height: h,
                    base_orientation: ViewTransform::from_exif(orient),
                    has_alpha: false,
                    is_raw: true,
                    is_raw_demosaiced: false,
                    is_progressive_preview: true,
                    is_animated: false,
                    file_size_bytes,
                    format_name: "RAW Preview",
                    color_space: "sRGB (RAW Preview)".to_string(),
                    date_label: format_file_mtime(path),
                    exif_details: ExifDetails::default(),
                },
                bgra,
            });
        }
    }

    // Large camera JPEGs: cross-platform CIPA DC-007 MPF embedded HD preview (~5 ms, 1616×1080)
    // with instant EXIF IFD1 thumbnail fallback (~0.6 ms) during rapid arrow-key scrubbing!
    if is_jpeg_extension(path) {
        if let Some(mpf) = try_decode_jpeg_mpf_preview(path) {
            return Some(mpf);
        }
        if let Some(thumb) = crate::core::thumbnails::try_extract_jpeg_exif_thumbnail(path, 320) {
            let file_size_bytes = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
            return Some(DecodedImage {
                meta: ImageMeta {
                    texture_width: thumb.width,
                    texture_height: thumb.height,
                    natural_width: thumb.width,
                    natural_height: thumb.height,
                    base_orientation: ViewTransform::IDENTITY,
                    has_alpha: false,
                    is_raw: false,
                    is_raw_demosaiced: false,
                    is_progressive_preview: true,
                    is_animated: false,
                    file_size_bytes,
                    format_name: "JPEG",
                    color_space: "sRGB".to_string(),
                    date_label: format_file_mtime(path),
                    exif_details: ExifDetails::default(),
                },
                bgra: thumb.bgra,
            });
        }
    }

    None
}

fn try_decode_jpeg_mpf_preview(path: &Path) -> Option<DecodedImage> {
    let mpf = crate::core::cr3::extract_jpeg_mpf_preview(path)?;
    let (w, h, mut bgra, icc) = decode_jpeg_direct_bgra(&mpf.jpeg_bytes).ok()?;
    if w < 320 || h < 240 {
        return None;
    }
    if let Some(ref icc_bytes) = icc {
        apply_icc_to_bgra8_in_place(&mut bgra, icc_bytes);
    }
    Some(DecodedImage {
        meta: ImageMeta {
            texture_width: w,
            texture_height: h,
            natural_width: w,
            natural_height: h,
            base_orientation: ViewTransform::from_exif(mpf.orientation),
            has_alpha: false,
            is_raw: false,
            is_raw_demosaiced: false,
            is_progressive_preview: true,
            is_animated: false,
            file_size_bytes: mpf.file_size,
            format_name: "JPEG",
            color_space: "sRGB".to_string(),
            date_label: format_file_mtime(path),
            exif_details: ExifDetails::default(),
        },
        bgra,
    })
}

pub fn is_jpeg_extension(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
        matches!(
            e.to_ascii_lowercase().as_str(),
            "jpg" | "jpeg" | "jpe" | "jfif"
        )
    })
}

/// Fast-path header-only TIFF-based RAW preview decoder (Sony ARW, Canon CR2, Nikon NEF/NRW,
/// DNG, PEF, SRW, ORF, RW2): bypasses `rawler` mmap/`cameras.toml`/MakerNotes completely,
/// decoding the full embedded JPEG preview directly to BGRA8 in ~4–8 ms!
fn try_decode_tiff_raw_fast_preview(path: &Path) -> Option<DecodedImage> {
    let extracted = crate::core::cr3::extract_tiff_raw_preview_jpeg(path)?;
    let (w, h, mut bgra, icc) = decode_jpeg_direct_bgra(&extracted.jpeg_bytes).ok()?;
    // Guard against tiny thumbnail-only IFDs: require a genuine preview (>= 400 px on long edge).
    if w.max(h) < 400 {
        return None;
    }
    let color_space = if let Some(ref icc_bytes) = icc {
        let label = friendly_icc_label(icc_bytes);
        apply_icc_to_bgra8_in_place(&mut bgra, icc_bytes);
        format!("{label} (RAW Preview)")
    } else {
        "sRGB (RAW Preview)".to_string()
    };
    let (tw, th, bgra) = downscale_bgra_if_oversized(w, h, bgra);
    let date_label = extracted
        .date_time
        .as_deref()
        .map(|s| normalize_exif_date(s).0)
        .filter(|s| crate::core::dates::is_date(s))
        .or_else(|| format_file_mtime(path));
    let exif_details = ExifDetails {
        camera: combine_camera_name(extracted.make.as_deref(), extracted.model.as_deref()),
        lens: extracted.lens,
        focal_length: extracted
            .focal_length
            .filter(|&(_, d)| d != 0)
            .and_then(|(n, d)| format_focal_mm(f64::from(n) / f64::from(d))),
        aperture: extracted
            .fnumber
            .filter(|&(_, d)| d != 0)
            .and_then(|(n, d)| format_aperture(f64::from(n) / f64::from(d))),
        shutter: extracted
            .exposure_time
            .and_then(|(n, d)| format_shutter(n, d)),
        iso: extracted.iso.filter(|&v| v > 0).map(|v| format!("ISO {v}")),
        exposure_bias: extracted
            .exposure_bias
            .filter(|&(_, d)| d != 0)
            .and_then(|(n, d)| format_ev(f64::from(n) / f64::from(d))),
    };
    Some(DecodedImage {
        meta: ImageMeta {
            texture_width: tw,
            texture_height: th,
            natural_width: w,
            natural_height: h,
            base_orientation: ViewTransform::from_exif(extracted.orientation),
            has_alpha: false,
            is_raw: true,
            is_raw_demosaiced: false,
            is_progressive_preview: false,
            is_animated: false,
            file_size_bytes: extracted.file_size,
            format_name: "RAW Preview",
            color_space,
            date_label,
            exif_details,
        },
        bgra,
    })
}

/// Decodes ONLY the compact ~1620×1080 `PRVW` JPEG (~7 MB BGRA8 vs ~129 MB full PreviewBig)
/// for low-memory neighbor prefetching and rapid scrubbing on Canon CR3 files.
/// Returns `None` if the file is not a CR3 or has no aspect-matched `PRVW`.
pub fn try_decode_cr3_compact_preview(path: &Path) -> Option<DecodedImage> {
    if !is_cr3_extension(path) {
        return None;
    }
    let idx = crate::core::cr3::parse_cr3_header(path, true)?;
    if !idx.has_matching_progressive_prvw() {
        return None;
    }
    let (prvw, big) = (idx.prvw?, idx.preview_big?);
    let (exif_summary, date_label) = parse_cr3_exif_summary(&idx, path);
    let prvw_bytes = crate::core::cr3::read_file_range(path, prvw.range)?;
    decode_cr3_jpeg_payload(
        &prvw_bytes,
        idx.file_size,
        Some((big.width, big.height)),
        true,
        &exif_summary,
        date_label,
    )
}

/// Fast-path Canon CR3 preview decoder: parses only `ftyp`+`moov` (~50 KB), reads the embedded
/// full-resolution JPEG directly from `mdat`, and decodes straight to BGRA8 via SIMD `zune-jpeg`
/// (bypassing `rawler` mmap/MakerNotes/CTMD/LensDB and the intermediate RGB8 copy).
fn try_decode_cr3_fast_preview(path: &Path) -> Option<DecodedImage> {
    let idx = crate::core::cr3::parse_cr3_header(path, true)?;
    let (exif_summary, date_label) = parse_cr3_exif_summary(&idx, path);
    if let Some(big) = idx.preview_big
        && let Some(jpeg_bytes) = crate::core::cr3::read_file_range(path, big.range)
        && let Some(img) = decode_cr3_jpeg_payload(
            &jpeg_bytes,
            idx.file_size,
            None,
            false,
            &exif_summary,
            date_label.clone(),
        )
    {
        return Some(img);
    }
    if let Some(prvw) = idx.prvw
        && let Some(jpeg_bytes) = crate::core::cr3::read_file_range(path, prvw.range)
        && let Some(img) = decode_cr3_jpeg_payload(
            &jpeg_bytes,
            idx.file_size,
            None,
            false,
            &exif_summary,
            date_label,
        )
    {
        return Some(img);
    }
    None
}

/// Interactive two-stage decode for rapid scrubbing:
/// For large Canon CR3 files in `FastPreview` mode, emits the 1620×1080 embedded `PRVW` (~6 ms)
/// immediately via `on_progressive`, then checks `should_continue_full()` before decoding the full
/// resolution `PreviewBig` (~75 ms). If the user has already scrubbed past this frame, skips the
/// expensive full-res decode completely and returns `None`!
pub fn decode_file_progressive(
    path: &Path,
    mode: DecodeMode,
    on_progressive: impl FnOnce(DecodedImage),
    should_continue_full: impl Fn() -> bool,
) -> Option<Result<DecodedImage, String>> {
    contain_decoder_panic(Some(Err(DECODER_CRASHED.to_string())), || {
        decode_file_progressive_inner(path, mode, on_progressive, should_continue_full)
    })
}

fn decode_file_progressive_inner(
    path: &Path,
    mode: DecodeMode,
    on_progressive: impl FnOnce(DecodedImage),
    should_continue_full: impl Fn() -> bool,
) -> Option<Result<DecodedImage, String>> {
    if mode == DecodeMode::FastPreview
        && is_cr3_extension(path)
        && let Some(idx) = crate::core::cr3::parse_cr3_header(path, true)
    {
        let (exif_summary, date_label) = parse_cr3_exif_summary(&idx, path);
        let mut emitted_progressive = false;
        if idx.has_matching_progressive_prvw()
            && let (Some(prvw), Some(big)) = (idx.prvw, idx.preview_big)
            && let Some(prvw_bytes) = crate::core::cr3::read_file_range(path, prvw.range)
            && let Some(prvw_img) = decode_cr3_jpeg_payload(
                &prvw_bytes,
                idx.file_size,
                Some((big.width, big.height)),
                true,
                &exif_summary,
                date_label.clone(),
            )
        {
            on_progressive(prvw_img);
            emitted_progressive = true;
            if !should_continue_full() {
                return None;
            }
        }
        if let Some(big) = idx.preview_big
            && let Some(big_bytes) = crate::core::cr3::read_file_range(path, big.range)
            && let Some(full_img) = decode_cr3_jpeg_payload(
                &big_bytes,
                idx.file_size,
                None,
                false,
                &exif_summary,
                date_label,
            )
        {
            return Some(Ok(full_img));
        }
        if emitted_progressive && !should_continue_full() {
            return None;
        }
    } else if mode == DecodeMode::FastPreview
        && is_jpeg_extension(path)
        && let Some(mpf) = try_decode_jpeg_mpf_preview(path)
    {
        // Two-stage progressive camera JPEG: emit embedded ~1616×1080 MPF preview in ~5 ms
        // (16× faster time-to-first-frame!), then upgrade to native 24–60 MP only if still active!
        on_progressive(mpf);
        if !should_continue_full() {
            return None;
        }
    }

    Some(decode_file_with_mode(path, mode))
}

/// Low-memory strip-fused RAW Bayer PPG development pipeline.
///
/// `rawler`'s stock `RawDevelop::develop_intermediate()` clones `RawImage`, copies the full `f32`
/// sensor buffer again, allocates a full 404 MB `RgbF32` for PPG, allocates a *second* 404 MB
/// `RgbF32` for color calibration, and allocates a *third* 387 MB `RgbF32` for cropping (~1.0+ GB
/// peak RAM on a 32 MP CR3!). It also applies white balance *after* PPG and uses the discontinuous
/// `clip_euclidean_norm_avg` highlight clipper, which creates dark-salmon rings and grey branch
/// outlines near clipped highlights.
///
/// Instead, this function:
/// 1. Scales `raw_image` in place and moves `Vec<f32>` out with zero copies.
/// 2. Applies min-normalized white balance and camera-space `[0.0, 1.0]` highlight clipping
///    *before* demosaicing so PPG's color-difference interpolation stays balanced and saturated
///    highlights clip cleanly to neutral white without magenta casts.
/// 3. Runs `PPGDemosaic` in 320-row horizontal strips (~28 MB each instead of ~404 MB) with a
///    6-row overlap border so every PPG stencil is bit-for-bit identical to full-frame PPG.
/// 4. Fuses crop + camera-space clamp + D65 `cam2rgb` matrix + sRGB `[0.0, 1.0]` clamp +
///    sRGB gamma + BGRX8 quantization directly into the final `Vec<u8>` in parallel per strip.
///
/// Falls back cleanly to `develop_raw_fallback()` for non-Bayer / X-Trans / monochrome / Fuji-rotated RAWs.
fn develop_raw_to_bgrx8_low_mem(mut raw_image: RawImage) -> Result<(u32, u32, Vec<u8>), String> {
    let bayer_cfa = match &raw_image.photometric {
        RawPhotometricInterpretation::Cfa(cfg)
            if raw_image.cpp == 1
                && raw_image.fuji_rotation_width.is_none()
                && cfg.cfa.is_rgb()
                && cfg.sensor == SensorType::Bayer
                && cfg.cfa.width == 2
                && cfg.cfa.height == 2 =>
        {
            Some((cfg.cfa.clone(), cfg.colors.clone()))
        }
        _ => None,
    };

    let Some((cfa, colors)) = bayer_cfa else {
        return develop_raw_fallback(&raw_image);
    };

    let active_area = raw_image
        .active_area
        .unwrap_or_else(|| Rect::new(Point::zero(), Dim2::new(raw_image.width, raw_image.height)));
    let mut crop = raw_image.crop_area.or(raw_image.active_area).unwrap_or(active_area);
    if let Some(aa) = raw_image.active_area {
        crop = crop.adapt(&aa);
    }
    let out_w = crop.width();
    let out_h = crop.height();

    let expected_raw_len = raw_image
        .width
        .checked_mul(raw_image.height)
        .ok_or_else(|| "RAW sensor dimensions overflow".to_string())?;
    let raw_data_len = match &raw_image.data {
        RawImageData::Integer(v) => v.len(),
        RawImageData::Float(v) => v.len(),
    };
    if raw_image.width == 0 || raw_image.height == 0 || raw_data_len != expected_raw_len {
        return Err(format!(
            "RAW sensor data length mismatch (got {raw_data_len}, expected {expected_raw_len})"
        ));
    }
    if active_area
        .x()
        .checked_add(active_area.width())
        .is_none_or(|e| e > raw_image.width)
        || active_area
            .y()
            .checked_add(active_area.height())
            .is_none_or(|e| e > raw_image.height)
    {
        return Err("RAW active area lies outside sensor dimensions".to_string());
    }

    if active_area.width() < 16
        || active_area.height() < 16
        || out_w == 0
        || out_h == 0
        || crop
            .x()
            .checked_add(out_w)
            .is_none_or(|e| e > active_area.width())
        || crop
            .y()
            .checked_add(out_h)
            .is_none_or(|e| e > active_area.height())
    {
        return develop_raw_fallback(&raw_image);
    }

    let Some(cam2rgb4) = compute_cam2rgb_matrix(&raw_image) else {
        return develop_raw_fallback(&raw_image);
    };
    let cam2rgb: [[f32; 3]; 3] = [
        [cam2rgb4[0][0], cam2rgb4[0][1], cam2rgb4[0][2]],
        [cam2rgb4[1][0], cam2rgb4[1][1], cam2rgb4[1][2]],
        [cam2rgb4[2][0], cam2rgb4[2][1], cam2rgb4[2][2]],
    ];
    let wb = normalize_wb_coeffs(raw_image.wb_coeffs, 3);

    // In-place rescale and zero-copy move of the f32 sensor data out of `raw_image`.
    raw_image
        .apply_scaling()
        .map_err(|e| format!("RAW scaling failed: {e}"))?;
    let raw_w = raw_image.width;
    let raw_h = raw_image.height;
    let mut f32_data =
        match std::mem::replace(&mut raw_image.data, RawImageData::Integer(Vec::new())) {
            RawImageData::Float(v) => v,
            RawImageData::Integer(v) => v.into_iter().map(f32::from).collect(),
        };
    drop(raw_image);
    let expected_f32_len = raw_w
        .checked_mul(raw_h)
        .ok_or_else(|| "RAW sensor dimensions overflow".to_string())?;
    if f32_data.len() != expected_f32_len {
        return Err(format!(
            "RAW scaled sensor length mismatch (got {}, expected {expected_f32_len})",
            f32_data.len()
        ));
    }

    let threads = std::thread::available_parallelism()
        .map(|n| n.get().clamp(1, 8))
        .unwrap_or(4);

    // Apply min-normalized white balance and camera-space highlight clipping BEFORE PPG demosaicing.
    let wb_chunk_rows = (raw_h / threads).max(64);
    std::thread::scope(|s| {
        let mut rem = f32_data.as_mut_slice();
        let mut row_base = 0usize;
        while row_base < raw_h {
            let take = (raw_h - row_base).min(wb_chunk_rows);
            let (chunk, rest) = rem.split_at_mut(take * raw_w);
            rem = rest;
            let cfa_ref = &cfa;
            s.spawn(move || {
                for (local_r, row) in chunk.chunks_exact_mut(raw_w).enumerate() {
                    let row_idx = row_base + local_r;
                    let wb_even = wb[cfa_ref.color_at(row_idx, 0)];
                    let wb_odd = wb[cfa_ref.color_at(row_idx, 1)];
                    let mut pairs = row.chunks_exact_mut(2);
                    for pair in &mut pairs {
                        pair[0] = (pair[0] * wb_even).clamp(0.0, 1.0);
                        pair[1] = (pair[1] * wb_odd).clamp(0.0, 1.0);
                    }
                    if let Some(last) = pairs.into_remainder().first_mut() {
                        *last = (*last * wb_even).clamp(0.0, 1.0);
                    }
                }
            });
            row_base += take;
        }
    });

    let pixels = PixF32::new_with(f32_data, raw_w, raw_h);

    let byte_len = out_w
        .checked_mul(out_h)
        .and_then(|p| p.checked_mul(4))
        .ok_or_else(|| "RAW output buffer overflow".to_string())?;
    let mut bgra: Vec<u8> = Vec::with_capacity(byte_len);
    let out_spare = &mut bgra.spare_capacity_mut()[..byte_len];
    let lut = srgb_gamma_lut();
    let ppg = PPGDemosaic::new();

    // 320-row strips (~28 MB each for 32 MP) with 6-row overlap so PPG's ±3 stencil is exact.
    const STRIP_ROWS: usize = 320;
    const PPG_PAD: usize = 6;
    let crop_x = crop.x();
    let crop_y = crop.y();
    let act_x = active_area.x();
    let act_y = active_area.y();
    let act_w = active_area.width();
    let act_h = active_area.height();

    for y_out_start in (0..out_h).step_by(STRIP_ROWS) {
        let y_out_end = (y_out_start + STRIP_ROWS).min(out_h);
        let act_y0 = crop_y + y_out_start;
        let act_y1 = crop_y + y_out_end;
        let pad_top = act_y0.min(PPG_PAD);
        let pad_bot = (act_h - act_y1).min(PPG_PAD);
        let strip_act_y0 = act_y0 - pad_top;
        let strip_h = (act_y1 + pad_bot) - strip_act_y0;
        let strip_roi = Rect::new(Point::new(act_x, act_y + strip_act_y0), Dim2::new(act_w, strip_h));

        let rgb_strip = ppg.demosaic(&pixels, &cfa, &colors, strip_roi);
        let strip_w = rgb_strip.width;
        let valid_rows = y_out_end - y_out_start;
        let min_src_len = (pad_top + valid_rows)
            .checked_mul(strip_w)
            .ok_or_else(|| "RAW demosaic strip overflow".to_string())?;
        if strip_w < crop_x + out_w || rgb_strip.data.len() < min_src_len {
            return Err("RAW demosaic strip dimensions mismatch".to_string());
        }
        let dst_slice = &mut out_spare[y_out_start * out_w * 4..y_out_end * out_w * 4];
        let src_data = &rgb_strip.data;
        let chunk_rows = (valid_rows / threads).max(16);

        std::thread::scope(|s| {
            let mut dst_rem = dst_slice;
            let mut local_row = 0usize;
            while local_row < valid_rows {
                let take = (valid_rows - local_row).min(chunk_rows);
                let (dst_chunk, rest) = dst_rem.split_at_mut(take * out_w * 4);
                dst_rem = rest;
                let src_row_start = pad_top + local_row;
                s.spawn(move || {
                    for r_idx in 0..take {
                        let src_row = &src_data[(src_row_start + r_idx) * strip_w + crop_x
                            ..(src_row_start + r_idx) * strip_w + crop_x + out_w];
                        let dst_row = &mut dst_chunk[r_idx * out_w * 4..(r_idx + 1) * out_w * 4];
                        for (pix, dst) in src_row.iter().zip(dst_row.chunks_exact_mut(4)) {
                            let r = pix[0].clamp(0.0, 1.0);
                            let g = pix[1].clamp(0.0, 1.0);
                            let b = pix[2].clamp(0.0, 1.0);
                            let sr = cam2rgb[0][0] * r + cam2rgb[0][1] * g + cam2rgb[0][2] * b;
                            let sg = cam2rgb[1][0] * r + cam2rgb[1][1] * g + cam2rgb[1][2] * b;
                            let sb = cam2rgb[2][0] * r + cam2rgb[2][1] * g + cam2rgb[2][2] * b;
                            dst[0].write(linear_to_srgb_u8_fast(sb, lut));
                            dst[1].write(linear_to_srgb_u8_fast(sg, lut));
                            dst[2].write(linear_to_srgb_u8_fast(sr, lut));
                            dst[3].write(255);
                        }
                    }
                });
                local_row += take;
            }
        });
    }
    // SAFETY: every row in `0..out_h` and every pixel in `0..out_w` was initialized above.
    unsafe {
        bgra.set_len(byte_len);
    }

    Ok((out_w as u32, out_h as u32, bgra))
}

fn decode_raw_file(path: &Path, mode: DecodeMode) -> Result<DecodedImage, String> {
    if mode == DecodeMode::FastPreview {
        if is_cr3_extension(path)
            && let Some(fast) = try_decode_cr3_fast_preview(path)
        {
            return Ok(fast);
        }
        if !is_cr3_extension(path)
            && let Some(fast) = try_decode_tiff_raw_fast_preview(path)
        {
            return Ok(fast);
        }
    }
    let file_size_bytes = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let rawfile = RawSource::new(path)
        .map_err(|e| format!("Failed to open RAW {}: {e}", path.display()))?;
    let decoder = rawler::get_decoder(&rawfile)
        .map_err(|e| format!("Unsupported RAW {}: {e}", path.display()))?;
    let params = RawDecodeParams::default();

    let md = decoder.raw_metadata(&rawfile, &params).ok();
    let md_orientation = md
        .as_ref()
        .and_then(|m| m.exif.orientation)
        .unwrap_or(1);
    let exif_details = md.as_ref().map_or_else(ExifDetails::default, |m| {
        let iso_val = m
            .exif
            .iso_speed
            .or_else(|| m.exif.iso_speed_ratings.map(u32::from))
            .or(m.exif.recommended_exposure_index);
        ExifDetails {
            camera: combine_camera_name(Some(&m.make), Some(&m.model)),
            lens: m
                .exif
                .lens_model
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            focal_length: m
                .exif
                .focal_length
                .filter(|r| r.d != 0)
                .and_then(|r| format_focal_mm(f64::from(r.n) / f64::from(r.d))),
            aperture: m
                .exif
                .fnumber
                .filter(|r| r.d != 0)
                .and_then(|r| format_aperture(f64::from(r.n) / f64::from(r.d))),
            shutter: m
                .exif
                .exposure_time
                .and_then(|r| format_shutter(r.n, r.d)),
            iso: iso_val.filter(|&v| v > 0).map(|v| format!("ISO {v}")),
            exposure_bias: m
                .exif
                .exposure_bias
                .filter(|r| r.d != 0)
                .and_then(|r| format_ev(f64::from(r.n) / f64::from(r.d))),
        }
    });
    let date_label = md
        .as_ref()
        .and_then(|m| {
            [
                m.exif.date_time_original.as_deref(),
                m.exif.create_date.as_deref(),
                m.exif.modify_date.as_deref(),
            ]
            .into_iter()
            .flatten()
            .map(|s| normalize_exif_date(s).0)
            .find(|s| crate::core::dates::is_date(s))
        })
        .or_else(|| format_file_mtime(path));

    if mode == DecodeMode::FastPreview {
        let preview_opt = decoder
            .full_image(&rawfile, &params)
            .ok()
            .flatten()
            .or_else(|| decoder.preview_image(&rawfile, &params).ok().flatten())
            .or_else(|| decoder.thumbnail_image(&rawfile, &params).ok().flatten());

        if let Some(dyn_img) = preview_opt {
            let (w, h, mut bgra, has_alpha) = dyn_image_to_bgra(dyn_img);
            if has_alpha {
                premultiply_bgra8_in_place(&mut bgra);
            }
            let (tw, th, bgra) = downscale_bgra_if_oversized(w, h, bgra);
            return Ok(DecodedImage {
                meta: ImageMeta {
                    texture_width: tw,
                    texture_height: th,
                    natural_width: w,
                    natural_height: h,
                    base_orientation: ViewTransform::from_exif(md_orientation),
                    has_alpha,
                    is_raw: true,
                    is_raw_demosaiced: false,
                    is_progressive_preview: false,
                    is_animated: false,
                    file_size_bytes,
                    format_name: "RAW Preview",
                    color_space: "sRGB (RAW Preview)".to_string(),
                    date_label,
                    exif_details,
                },
                bgra,
            });
        }
    }

    // Full RAW sensor decode & low-memory strip-fused sRGB development.
    let raw_image = decoder
        .raw_image(&rawfile, &params, false)
        .map_err(|e| format!("RAW sensor decode failed: {e}"))?;
    // Release the mmap'd RAW file and decoder MakerNotes/BMFF structs BEFORE demosaic buffers!
    drop(decoder);
    drop(rawfile);
    let orientation_u16 = {
        let raw_o = raw_image.orientation.to_u16();
        if raw_o > 1 && raw_o <= 8 {
            raw_o
        } else {
            md_orientation
        }
    };
    let (w, h, bgra) = develop_raw_to_bgrx8_low_mem(raw_image)?;
    let (tw, th, bgra) = downscale_bgra_if_oversized(w, h, bgra);

    Ok(DecodedImage {
        meta: ImageMeta {
            texture_width: tw,
            texture_height: th,
            natural_width: w,
            natural_height: h,
            base_orientation: ViewTransform::from_exif(orientation_u16),
            has_alpha: false,
            is_raw: true,
            is_raw_demosaiced: true,
            is_progressive_preview: false,
            is_animated: false,
            file_size_bytes,
            format_name: "RAW",
            color_space: "sRGB (RAW)".to_string(),
            date_label,
            exif_details,
        },
        bgra,
    })
}

struct JxlDecoded {
    width: u32,
    height: u32,
    bgra: Vec<u8>,
    has_alpha: bool,
    alpha_is_premultiplied: bool,
    is_animated: bool,
    color_space: String,
    icc_to_apply: Option<Vec<u8>>,
    exif: ExifSummary,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum JxlChannelLayout {
    Gray,
    GrayAlpha,
    Rgb,
    Rgba,
    Cmyk,
    Cmyka,
}

/// Selects the semantic channel layout plus optional `Black` and `Alpha` plane indices
/// (into `color_channels + extra_channel_index`) from JXL header extra-channel metadata,
/// ignoring non-color/non-alpha extra channels (Depth, SpotColour, SelectionMask, etc.).
fn jxl_select_channels(
    color_channels: usize,
    ec_types: &[jxl_oxide::ExtraChannelType],
) -> Option<(JxlChannelLayout, Option<usize>, Option<(usize, bool)>)> {
    let black_idx = if color_channels == 3 {
        ec_types
            .iter()
            .position(|ty| matches!(ty, jxl_oxide::ExtraChannelType::Black))
            .map(|i| color_channels + i)
    } else {
        None
    };
    let alpha_info = ec_types.iter().enumerate().find_map(|(i, ty)| match *ty {
        jxl_oxide::ExtraChannelType::Alpha { alpha_associated } => {
            Some((color_channels + i, alpha_associated))
        }
        _ => None,
    });
    let layout = match (color_channels, black_idx.is_some(), alpha_info.is_some()) {
        (1, false, false) => JxlChannelLayout::Gray,
        (1, false, true) => JxlChannelLayout::GrayAlpha,
        (3, false, false) => JxlChannelLayout::Rgb,
        (3, false, true) => JxlChannelLayout::Rgba,
        (3, true, false) => JxlChannelLayout::Cmyk,
        (3, true, true) => JxlChannelLayout::Cmyka,
        _ => return None,
    };
    Some((layout, black_idx, alpha_info))
}

/// Opens a JPEG XL codestream/container while checking `ImageHeader` dimensions against
/// `MAX_DECODE_PIXELS` before feeding frame payloads or allocating frame buffers.
fn open_jxl_image_checked(bytes: &[u8]) -> Result<JxlImage, String> {
    let mut uninit = JxlImage::builder()
        .pool(jxl_oxide::JxlThreadPool::rayon_global())
        .build_uninit();
    let mut pos = 0usize;
    let mut chunk = 4096usize;
    let mut image = loop {
        if pos >= bytes.len() {
            return Err("JXL open failed: unexpected EOF before image header".to_string());
        }
        let end = pos.saturating_add(chunk).min(bytes.len());
        let consumed = uninit
            .feed_bytes(&bytes[pos..end])
            .map_err(|e| format!("JXL open failed: {e}"))?;
        pos += consumed;
        match uninit
            .try_init()
            .map_err(|e| format!("JXL open failed: {e}"))?
        {
            jxl_oxide::InitializeResult::NeedMoreData(next) => {
                uninit = next;
                if consumed == 0 {
                    if end == bytes.len() {
                        return Err("JXL open failed: truncated image header".to_string());
                    }
                    chunk = chunk.saturating_mul(2);
                } else {
                    chunk = 4096;
                }
            }
            jxl_oxide::InitializeResult::Initialized(img) => break img,
        }
    };

    let w = u64::from(image.width());
    let h = u64::from(image.height());
    if w == 0 || h == 0 || w.saturating_mul(h) > MAX_DECODE_PIXELS {
        return Err("JXL dimensions exceed safe memory limit".to_string());
    }

    // Boxes after the codestream can hold EXIF, so feed everything, but damage behind a complete
    // image must not stop the image itself from opening.
    while pos < bytes.len() {
        match image.feed_bytes(&bytes[pos..]) {
            Ok(0) => break,
            Ok(consumed) => pos += consumed,
            Err(_) if image.is_loading_done() => break,
            Err(e) => return Err(format!("JXL open failed: {e}")),
        }
    }
    if let Err(e) = image.finalize()
        && !image.is_loading_done()
    {
        return Err(format!("JXL open failed: {e}"));
    }
    Ok(image)
}

fn check_jxl_frame_pixel_cap(image: &JxlImage, keyframe_idx: usize) -> Result<(), String> {
    if let Some(fh) = image.frame_header(keyframe_idx) {
        let fw = u64::from(fh.width);
        let fh_h = u64::from(fh.height);
        if fw == 0 || fh_h == 0 || fw.saturating_mul(fh_h) > MAX_DECODE_PIXELS {
            return Err("JXL frame dimensions exceed safe memory limit".to_string());
        }
    }
    Ok(())
}

#[inline(always)]
fn f32_to_u8_clamped(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

/// Converts `jxl-oxide` planar `f32` channels in canonical `layout` order straight to BGRA8
/// in parallel across CPU cores (zero intermediate interleaved float buffer).
fn jxl_planar_f32_to_bgra8(
    planes: &[&[f32]],
    pixel_count: usize,
    layout: JxlChannelLayout,
) -> (Vec<u8>, bool) {
    let byte_len = pixel_count * 4;
    let mut bgra: Vec<u8> = Vec::with_capacity(byte_len);
    let out = &mut bgra.spare_capacity_mut()[..byte_len];
    let threads = std::thread::available_parallelism()
        .map(|n| n.get().clamp(1, 8))
        .unwrap_or(1);
    let any_alpha = std::sync::atomic::AtomicBool::new(false);

    let convert_range =
        |start: usize, end: usize, d_chunk: &mut [std::mem::MaybeUninit<u8>]| -> bool {
            let mut local_alpha = false;
            match layout {
                JxlChannelLayout::Gray => {
                    let p0 = &planes[0][start..end];
                    for (&v, dst) in p0.iter().zip(d_chunk.chunks_exact_mut(4)) {
                        let g = f32_to_u8_clamped(v);
                        dst[0].write(g);
                        dst[1].write(g);
                        dst[2].write(g);
                        dst[3].write(255);
                    }
                }
                JxlChannelLayout::GrayAlpha => {
                    let p0 = &planes[0][start..end];
                    let p1 = &planes[1][start..end];
                    for ((&v, &av), dst) in
                        p0.iter().zip(p1.iter()).zip(d_chunk.chunks_exact_mut(4))
                    {
                        let g = f32_to_u8_clamped(v);
                        let a = f32_to_u8_clamped(av);
                        if a != 255 {
                            local_alpha = true;
                        }
                        dst[0].write(g);
                        dst[1].write(g);
                        dst[2].write(g);
                        dst[3].write(a);
                    }
                }
                JxlChannelLayout::Rgb => {
                    let pr = &planes[0][start..end];
                    let pg = &planes[1][start..end];
                    let pb = &planes[2][start..end];
                    for (i, dst) in d_chunk.chunks_exact_mut(4).enumerate() {
                        dst[0].write(f32_to_u8_clamped(pb[i]));
                        dst[1].write(f32_to_u8_clamped(pg[i]));
                        dst[2].write(f32_to_u8_clamped(pr[i]));
                        dst[3].write(255);
                    }
                }
                JxlChannelLayout::Rgba => {
                    let pr = &planes[0][start..end];
                    let pg = &planes[1][start..end];
                    let pb = &planes[2][start..end];
                    let pa = &planes[3][start..end];
                    for (i, dst) in d_chunk.chunks_exact_mut(4).enumerate() {
                        let a = f32_to_u8_clamped(pa[i]);
                        if a != 255 {
                            local_alpha = true;
                        }
                        dst[0].write(f32_to_u8_clamped(pb[i]));
                        dst[1].write(f32_to_u8_clamped(pg[i]));
                        dst[2].write(f32_to_u8_clamped(pr[i]));
                        dst[3].write(a);
                    }
                }
                JxlChannelLayout::Cmyk | JxlChannelLayout::Cmyka => {
                    let has_a = layout == JxlChannelLayout::Cmyka;
                    for (i, dst) in d_chunk.chunks_exact_mut(4).enumerate() {
                        let idx = start + i;
                        let c = f32_to_u8_clamped(planes[0][idx]) as u32;
                        let m = f32_to_u8_clamped(planes[1][idx]) as u32;
                        let y = f32_to_u8_clamped(planes[2][idx]) as u32;
                        let k = f32_to_u8_clamped(planes[3][idx]) as u32;
                        // JPEG XL stores CMYK inverted: 0 is full ink, 1 is no ink.
                        dst[2].write(((c * k + 127) / 255) as u8);
                        dst[1].write(((m * k + 127) / 255) as u8);
                        dst[0].write(((y * k + 127) / 255) as u8);
                        if has_a {
                            let a = f32_to_u8_clamped(planes[4][idx]);
                            if a != 255 {
                                local_alpha = true;
                            }
                            dst[3].write(a);
                        } else {
                            dst[3].write(255);
                        }
                    }
                }
            }
            local_alpha
        };

    if pixel_count < 262_144 || threads <= 1 {
        let ha = convert_range(0, pixel_count, out);
        unsafe {
            bgra.set_len(byte_len);
        }
        return (bgra, ha);
    }

    let chunk_px = pixel_count.div_ceil(threads);
    std::thread::scope(|s| {
        for (chunk_idx, d_chunk) in out.chunks_mut(chunk_px * 4).enumerate() {
            let start = chunk_idx * chunk_px;
            let end = (start + chunk_px).min(pixel_count);
            let flag = &any_alpha;
            s.spawn(move || {
                if convert_range(start, end, d_chunk) {
                    flag.store(true, std::sync::atomic::Ordering::Relaxed);
                }
            });
        }
    });
    // SAFETY: `out` has length `byte_len` and every element in `out[..byte_len]` was written above.
    unsafe {
        bgra.set_len(byte_len);
    }
    (bgra, any_alpha.load(std::sync::atomic::Ordering::Relaxed))
}

fn jxl_render_to_bgra8(render: &jxl_oxide::Render) -> Result<(u32, u32, Vec<u8>, bool, bool), String> {
    let color_channels = render.color_channels().len();
    let ec_types: Vec<jxl_oxide::ExtraChannelType> =
        render.extra_channels().0.iter().map(|ec| ec.ty()).collect();
    let (layout, black_idx, alpha_info) = jxl_select_channels(color_channels, &ec_types)
        .ok_or_else(|| format!("Unsupported JXL color channel count ({color_channels})"))?;

    // `image_planar()` applies orientation and returns color planes followed by all extra planes.
    let all_planes = render.image_planar();
    let first = all_planes
        .first()
        .ok_or_else(|| "JXL render produced no channels".to_string())?;
    let width = first.width() as u32;
    let height = first.height() as u32;
    let pixel_count = (width as usize)
        .checked_mul(height as usize)
        .filter(|&p| (p as u64) <= MAX_DECODE_PIXELS)
        .ok_or_else(|| "JXL image dimensions exceed safe memory limit".to_string())?;

    let mut selected_indices = Vec::with_capacity(5);
    for ch in 0..color_channels {
        selected_indices.push(ch);
    }
    if let Some(k_idx) = black_idx {
        selected_indices.push(k_idx);
    }
    let alpha_is_premultiplied = if let Some((a_idx, associated)) = alpha_info {
        selected_indices.push(a_idx);
        associated
    } else {
        false
    };

    let mut planes: Vec<&[f32]> = Vec::with_capacity(selected_indices.len());
    for idx in selected_indices {
        let fb = all_planes
            .get(idx)
            .ok_or_else(|| "JXL channel buffer missing".to_string())?;
        let buf = fb.buf();
        if buf.len() < pixel_count {
            return Err("JXL framebuffer truncated".to_string());
        }
        planes.push(&buf[..pixel_count]);
    }

    let (bgra, has_alpha) = jxl_planar_f32_to_bgra8(&planes, pixel_count, layout);
    Ok((width, height, bgra, has_alpha, alpha_is_premultiplied))
}

fn decode_jxl_bytes(bytes: &[u8]) -> Result<JxlDecoded, String> {
    let mut image = open_jxl_image_checked(bytes)?;

    let exif = match image.aux_boxes().first_exif() {
        Ok(AuxBoxData::Data(raw_exif)) => {
            let off = raw_exif.tiff_header_offset() as usize;
            if off < raw_exif.payload().len() {
                parse_exif_from_raw_tiff(&raw_exif.payload()[off..])
            } else {
                ExifSummary {
                    orientation: 1,
                    ..Default::default()
                }
            }
        }
        _ => ExifSummary {
            orientation: 1,
            ..Default::default()
        },
    };

    let original_icc = image.rendered_icc();
    let original_label = if !original_icc.is_empty() {
        friendly_icc_label(&original_icc)
    } else {
        "sRGB".to_string()
    };

    let is_cmyk = image.pixel_format().has_black();
    if !is_cmyk {
        image.request_color_encoding(EnumColourEncoding::srgb(RenderingIntent::Perceptual));
    }

    check_jxl_frame_pixel_cap(&image, 0)?;
    let render = image
        .render_frame(0)
        .map_err(|e| format!("JXL render failed: {e}"))?;

    let (width, height, bgra, has_alpha, alpha_is_premultiplied) = jxl_render_to_bgra8(&render)?;
    // Release multi-plane f32 framebuffer immediately (can be 100+ MB on high-MP JXL).
    drop(render);

    let is_animated = image.image_header().metadata.animation.is_some()
        && image.num_loaded_keyframes() > 1;
    let rendered_icc = image.rendered_icc();
    drop(image);
    // CMYK JXL pixels are converted directly to sRGB BGRA8 above; never hand a CMYK ICC profile to qcms BGRA8.
    let icc_to_apply = (!is_cmyk
        && !rendered_icc.is_empty()
        && !is_standard_srgb_icc(&rendered_icc))
    .then_some(rendered_icc);

    Ok(JxlDecoded {
        width,
        height,
        bgra,
        has_alpha,
        alpha_is_premultiplied,
        is_animated,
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
        image::ImageFormat::Dds => "DDS",
        image::ImageFormat::Hdr => "HDR",
        image::ImageFormat::Pnm => "PNM",
        image::ImageFormat::Farbfeld => "Farbfeld",
        _ => "Image",
    }
}

fn is_cur_magic(bytes: &[u8]) -> bool {
    bytes.len() >= 6
        && bytes[0] == 0
        && bytes[1] == 0
        && bytes[2] == 2
        && bytes[3] == 0
        && u16::from_le_bytes([bytes[4], bytes[5]]) > 0
}

fn is_psd_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("psd") || e.eq_ignore_ascii_case("psb"))
}

fn is_cur_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("cur"))
}

fn decode_cur_bytes(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>, bool), String> {
    if !is_cur_magic(bytes) {
        return Err("Invalid CUR cursor header".to_string());
    }
    // Windows CUR containers are identical to ICO except bytes[2..4] == 2 (cursor) instead of 1 (icon).
    let mut patched = bytes.to_vec();
    patched[2] = 1;
    patched[3] = 0;
    let decoder = image::codecs::ico::IcoDecoder::new(Cursor::new(&patched))
        .map_err(|e| format!("CUR decode failed: {e}"))?;
    let dyn_img =
        image::DynamicImage::from_decoder(decoder).map_err(|e| format!("CUR decode failed: {e}"))?;
    Ok(dyn_image_to_bgra(dyn_img))
}

fn format_file_mtime(path: &Path) -> Option<String> {
    let modified = fs::metadata(path).ok()?.modified().ok()?;
    crate::core::dates::local_time(modified)
}

#[cfg(windows)]
fn decode_via_wic(path: &Path, file_size_bytes: u64) -> Result<DecodedImage, String> {
    let wic = crate::platform::windows::wic::decode_wic_full(path)?;
    let mut bgra = wic.bgra_straight;
    if wic.has_alpha {
        premultiply_bgra8_in_place(&mut bgra);
    }
    let (tw, th, bgra) = downscale_bgra_if_oversized(wic.width, wic.height, bgra);
    Ok(DecodedImage {
        meta: ImageMeta {
            texture_width: tw,
            texture_height: th,
            natural_width: wic.width,
            natural_height: wic.height,
            base_orientation: ViewTransform::from_exif(wic.orientation),
            has_alpha: wic.has_alpha,
            is_raw: false,
            is_raw_demosaiced: false,
            is_progressive_preview: false,
            is_animated: false,
            file_size_bytes,
            format_name: wic_format_label(path),
            color_space: "sRGB".to_string(),
            date_label: format_file_mtime(path),
            exif_details: ExifDetails::default(),
        },
        bgra,
    })
}

struct HeicDecoded {
    width: u32,
    height: u32,
    bgra_straight: Vec<u8>,
    has_alpha: bool,
    icc: Option<Vec<u8>>,
    exif: ExifSummary,
}

fn decode_heic_bytes(bytes: &[u8]) -> Result<HeicDecoded, String> {
    let (icc, exif) = if let Ok(ctx) = heic_rs::context::Context::open(bytes) {
        let primary = ctx.images().into_iter().next();
        let icc = primary
            .and_then(|id| ctx.props(id).ok())
            .and_then(|p| ctx.icc(&p).map(|b| b.to_vec()));
        let exif = primary
            .and_then(|id| ctx.exif(id).ok().flatten())
            .and_then(|item| heic_rs::metadata::exif_tiff(item).ok())
            .map(parse_exif_from_raw_tiff)
            .unwrap_or_default();
        (icc, exif)
    } else {
        (None, ExifSummary::default())
    };

    let options = heic_rs::DecodeOptions {
        layout: heic_rs::PixelLayout::Bgra8,
        apply_transforms: true,
        decode_alpha: true,
        ..heic_rs::DecodeOptions::default()
    };
    let image = heic_rs::decode(bytes, &options).map_err(|e| format!("HEIC decode failed: {e}"))?;
    let has_alpha = image.data.chunks_exact(4).any(|px| px[3] != 255);
    Ok(HeicDecoded {
        width: image.width,
        height: image.height,
        bgra_straight: image.data,
        has_alpha,
        icc,
        exif,
    })
}

/// Runs a decoder so that a panic inside it (a third-party codec hitting a malformed file)
/// becomes `on_panic` instead of taking the viewer or its worker thread down.
pub fn contain_decoder_panic<T>(on_panic: T, decode: impl FnOnce() -> T) -> T {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(decode)).unwrap_or(on_panic)
}

const DECODER_CRASHED: &str = "This file is damaged or unsupported (the decoder crashed on it)";

/// Decodes an image file with the requested mode (`FastPreview` or `RawDemosaic`).
pub fn decode_file_with_mode(path: &Path, mode: DecodeMode) -> Result<DecodedImage, String> {
    contain_decoder_panic(Err(DECODER_CRASHED.to_string()), || {
        decode_file_with_mode_inner(path, mode)
    })
}

fn decode_file_with_mode_inner(path: &Path, mode: DecodeMode) -> Result<DecodedImage, String> {
    if is_raw_extension(path) {
        return decode_raw_file(path, mode);
    }
    #[cfg(windows)]
    if is_wic_only_extension(path) {
        let size = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        return decode_via_wic(path, size);
    }
    #[cfg(not(windows))]
    if is_jxr_extension(path) {
        return Err("JPEG XR (.jxr) is only supported on Windows".to_string());
    }
    let bytes = fs::read(path).map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
    let file_size_bytes = bytes.len() as u64;
    let raw = match decode_raw_bytes(&bytes, file_size_bytes, path) {
        Ok(r) => {
            // Release compressed file bytes BEFORE ICC conversion, premultiplication, and downscale!
            drop(bytes);
            r
        }
        #[cfg(windows)]
        Err(first_err) => {
            drop(bytes);
            let mut decoded = decode_via_wic(path, file_size_bytes).map_err(|_| first_err)?;
            if decoded.meta.date_label.is_none() {
                decoded.meta.date_label = format_file_mtime(path);
            }
            return Ok(decoded);
        }
        #[cfg(not(windows))]
        Err(first_err) => return Err(first_err),
    };
    let mut decoded = finalize_raw_decoded(raw);
    if decoded.meta.date_label.is_none() {
        decoded.meta.date_label = format_file_mtime(path);
    }
    Ok(decoded)
}

fn gif_has_multiple_frames(bytes: &[u8]) -> bool {
    if bytes.len() < 14 || (!bytes.starts_with(b"GIF89a") && !bytes.starts_with(b"GIF87a")) {
        return false;
    }
    let packed = bytes[10];
    let mut pos = 13usize;
    if (packed & 0x80) != 0 {
        let gct_size = 3usize * (1usize << ((packed & 0x07) + 1));
        pos = pos.saturating_add(gct_size);
    }
    let mut frames = 0u32;
    while pos < bytes.len() {
        match bytes[pos] {
            0x2C => {
                // Image Descriptor
                frames += 1;
                if frames >= 2 {
                    return true;
                }
                if pos + 10 > bytes.len() {
                    break;
                }
                let lp = bytes[pos + 9];
                pos += 10;
                if (lp & 0x80) != 0 {
                    let lct_size = 3usize * (1usize << ((lp & 0x07) + 1));
                    pos = pos.saturating_add(lct_size);
                }
                // LZW minimum code size + sub-blocks
                pos += 1;
                while pos < bytes.len() {
                    let sz = bytes[pos] as usize;
                    pos += 1;
                    if sz == 0 {
                        break;
                    }
                    pos = pos.saturating_add(sz);
                }
            }
            0x21 => {
                // Extension block
                pos += 2;
                while pos < bytes.len() {
                    let sz = bytes[pos] as usize;
                    pos += 1;
                    if sz == 0 {
                        break;
                    }
                    pos = pos.saturating_add(sz);
                }
            }
            0x3B => break, // Trailer
            _ => pos += 1,
        }
    }
    false
}

fn png_has_actl_chunk(bytes: &[u8]) -> bool {
    if bytes.len() < 8 || &bytes[0..8] != b"\x89PNG\r\n\x1a\n" {
        return false;
    }
    let mut pos = 8usize;
    while pos + 12 <= bytes.len() {
        let len = u32::from_be_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]])
            as usize;
        let ctype = &bytes[pos + 4..pos + 8];
        if ctype == b"acTL" {
            return true;
        }
        if ctype == b"IDAT" || ctype == b"IEND" {
            return false;
        }
        let Some(next) = pos.checked_add(12).and_then(|v| v.checked_add(len)) else {
            return false;
        };
        pos = next;
    }
    false
}

/// Checks quickly whether a file header represents a potentially animated GIF, WebP, APNG, or JXL.
pub fn might_be_animated(path: &Path, header: &[u8]) -> bool {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    if ext == "gif" || header.starts_with(b"GIF89a") || header.starts_with(b"GIF87a") {
        return true;
    }
    if (ext == "webp"
        || (header.len() >= 12 && &header[0..4] == b"RIFF" && &header[8..12] == b"WEBP"))
        && header.len() >= 21
        && &header[12..16] == b"VP8X"
        && (header[20] & 0x02) != 0
    {
        return true;
    }
    if (ext == "png" || ext == "apng" || header.starts_with(b"\x89PNG\r\n\x1a\n"))
        && png_has_actl_chunk(header)
    {
        return true;
    }
    ext == "jxl" || is_jxl_magic(header)
}

fn collect_animation_frames<I>(
    path: &Path,
    mut iter: I,
    icc_transform: Option<&Transform>,
    should_continue: &dyn Fn() -> bool,
) -> Option<DecodedAnimation>
where
    I: Iterator<Item = image::ImageResult<image::Frame>>,
{
    const MAX_ANIM_RAM_BYTES: usize = 256 * 1024 * 1024;
    let mut frames = Vec::new();
    let mut total_bytes = 0usize;
    let mut anim_w = 0u32;
    let mut anim_h = 0u32;

    loop {
        if !should_continue() {
            return None;
        }
        let Some(frame_res) = iter.next() else {
            break;
        };
        let Ok(frame) = frame_res else {
            break;
        };
        let (numer, denom) = frame.delay().numer_denom_ms();
        let raw_ms = if denom > 0 { numer / denom } else { 100 };
        // Per browser GIF/WebP standard: delays <= 10 ms normalize to 100 ms.
        let delay_ms = if raw_ms <= 10 { 100 } else { raw_ms }.clamp(16, 60_000);

        let rgba = frame.into_buffer();
        let (fw, fh) = rgba.dimensions();
        let mut bgra = rgba.into_raw();
        let has_alpha = rgba8_to_bgra8_in_place(&mut bgra);
        if let Some(transform) = icc_transform {
            apply_icc_transform_to_bgra8_in_place(&mut bgra, transform);
        }
        if has_alpha {
            premultiply_bgra8_in_place(&mut bgra);
        }
        let (tw, th, bgra) = downscale_bgra_if_oversized(fw, fh, bgra);
        if total_bytes + bgra.len() > MAX_ANIM_RAM_BYTES && !frames.is_empty() {
            break;
        }
        anim_w = tw;
        anim_h = th;
        total_bytes += bgra.len();
        frames.push(AnimFrame {
            bgra,
            delay_ms,
            has_alpha,
        });
    }

    (frames.len() > 1).then(|| DecodedAnimation {
        path: path.to_path_buf(),
        width: anim_w,
        height: anim_h,
        frames,
    })
}

fn jxl_frame_delay_ms(duration_ticks: u32, tps_num: u32, tps_den: u32) -> u32 {
    if duration_ticks == 0 || tps_num == 0 {
        return 100;
    }
    let ms = (u128::from(duration_ticks) * 1000 * u128::from(tps_den)) / u128::from(tps_num);
    ms.clamp(16, 60_000) as u32
}

fn decode_jxl_animation(
    path: &Path,
    bytes: &[u8],
    should_continue: &dyn Fn() -> bool,
) -> Option<DecodedAnimation> {
    const MAX_ANIM_RAM_BYTES: usize = 256 * 1024 * 1024;
    let mut image = open_jxl_image_checked(bytes).ok()?;
    let (tps_num, tps_den) = {
        let anim = image.image_header().metadata.animation.as_ref()?;
        (anim.tps_numerator, anim.tps_denominator)
    };
    let num_frames = image.num_loaded_keyframes();
    if num_frames <= 1 || tps_num == 0 {
        return None;
    }
    let is_cmyk = image.pixel_format().has_black();
    if !is_cmyk {
        image.request_color_encoding(EnumColourEncoding::srgb(RenderingIntent::Perceptual));
    }
    let rendered_icc = image.rendered_icc();
    let icc_transform = (!is_cmyk && !rendered_icc.is_empty())
        .then(|| build_bgra8_icc_transform(&rendered_icc))
        .flatten();

    let mut frames = Vec::with_capacity(num_frames);
    let mut total_bytes = 0usize;
    let mut anim_w = 0u32;
    let mut anim_h = 0u32;

    for idx in 0..num_frames {
        if !should_continue() {
            return None;
        }
        if check_jxl_frame_pixel_cap(&image, idx).is_err() {
            break;
        }
        let Ok(render) = image.render_frame(idx) else {
            break;
        };
        let raw_ms = jxl_frame_delay_ms(render.duration(), tps_num, tps_den);

        let Ok((w, h, mut bgra, has_alpha, alpha_is_premultiplied)) = jxl_render_to_bgra8(&render)
        else {
            continue;
        };
        // Release float32 render buffer before post-processing and frame storage.
        drop(render);
        apply_icc_and_premultiply(
            &mut bgra,
            icc_transform.as_ref(),
            has_alpha,
            alpha_is_premultiplied,
        );
        let (tw, th, bgra) = downscale_bgra_if_oversized(w, h, bgra);
        if total_bytes + bgra.len() > MAX_ANIM_RAM_BYTES && !frames.is_empty() {
            break;
        }
        anim_w = tw;
        anim_h = th;
        total_bytes += bgra.len();
        frames.push(AnimFrame {
            bgra,
            delay_ms: raw_ms,
            has_alpha,
        });
    }

    (frames.len() > 1).then(|| DecodedAnimation {
        path: path.to_path_buf(),
        width: anim_w,
        height: anim_h,
        frames,
    })
}

/// Decodes multi-frame GIF, animated WebP, APNG, or animated JPEG XL on a background thread
/// (returns `None` for still images). Checks `should_continue` before each frame and returns
/// `None` as soon as it says no.
pub fn decode_animation_while(
    path: &Path,
    should_continue: &dyn Fn() -> bool,
) -> Option<DecodedAnimation> {
    contain_decoder_panic(None, || decode_animation_inner(path, should_continue))
}

fn decode_animation_inner(
    path: &Path,
    should_continue: &dyn Fn() -> bool,
) -> Option<DecodedAnimation> {
    if !should_continue() {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    if !might_be_animated(path, &bytes) {
        return None;
    }
    if bytes.starts_with(b"GIF8") {
        let dec = image::codecs::gif::GifDecoder::new(Cursor::new(bytes)).ok()?;
        collect_animation_frames(path, dec.into_frames(), None, should_continue)
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        let mut dec = image::codecs::webp::WebPDecoder::new(Cursor::new(bytes)).ok()?;
        if !dec.has_animation() {
            return None;
        }
        let icc = dec.icc_profile().ok().flatten();
        let transform = icc.as_deref().and_then(build_bgra8_icc_transform);
        collect_animation_frames(path, dec.into_frames(), transform.as_ref(), should_continue)
    } else if bytes.starts_with(b"\x89PNG\r\n\x1a\n") && png_has_actl_chunk(&bytes) {
        let mut dec = image::codecs::png::PngDecoder::new(Cursor::new(bytes)).ok()?;
        if !dec.is_apng().unwrap_or(false) {
            return None;
        }
        let icc = dec.icc_profile().ok().flatten();
        let transform = icc.as_deref().and_then(build_bgra8_icc_transform);
        let apng = dec.apng().ok()?;
        collect_animation_frames(path, apng.into_frames(), transform.as_ref(), should_continue)
    } else if is_jxl_magic(&bytes) {
        decode_jxl_animation(path, &bytes, should_continue)
    } else {
        None
    }
}

#[cfg(test)]
pub fn decode_file(path: &Path) -> Result<DecodedImage, String> {
    decode_file_with_mode(path, DecodeMode::FastPreview)
}

/// Lightweight fallback thumbnail decoder for formats WIC does not natively decode (e.g. JXL, QOI, TGA):
/// decodes raw BGRA, downscales to `<= max_dim × max_dim` FIRST, then runs ICC conversion & alpha
/// premultiplication on the tiny thumbnail buffer (~1,500× faster ICC work than full-frame).
pub fn decode_for_thumbnail_fallback(path: &Path, max_dim: u32) -> Option<(u32, u32, Vec<u8>, bool)> {
    let bytes = fs::read(path).ok()?;
    let ext_is_jxl = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("jxl"));

    let (w, h, bgra_pixels, has_alpha, alpha_is_premultiplied, icc_to_apply, base_orientation) =
        if ext_is_jxl || is_jxl_magic(&bytes) {
            let jxl = decode_jxl_bytes(&bytes).ok()?;
            (
                jxl.width,
                jxl.height,
                jxl.bgra,
                jxl.has_alpha,
                jxl.alpha_is_premultiplied,
                jxl.icc_to_apply,
                ViewTransform::IDENTITY,
            )
        } else if is_avif_extension(path) || is_avif_magic(&bytes) {
            let avif = crate::core::avif::decode_avif_bytes(&bytes).ok()?;
            (
                avif.width,
                avif.height,
                avif.bgra_straight,
                avif.has_alpha,
                false,
                avif.icc_profile,
                avif.orientation,
            )
        } else if is_heic_extension(path) || is_heic_magic(&bytes) {
            let heic = decode_heic_bytes(&bytes).ok()?;
            (
                heic.width,
                heic.height,
                heic.bgra_straight,
                heic.has_alpha,
                false,
                heic.icc,
                ViewTransform::IDENTITY,
            )
        } else if is_psd_extension(path) || crate::core::psd::is_psd_magic(&bytes) {
            let psd = crate::core::psd::decode_psd_bytes(&bytes).ok()?;
            let orient = psd
                .exif_tiff
                .as_deref()
                .map(parse_exif_from_raw_tiff)
                .map_or(ViewTransform::IDENTITY, |e| ViewTransform::from_exif(e.orientation));
            (
                psd.width,
                psd.height,
                psd.bgra_straight,
                psd.has_alpha,
                false,
                psd.icc_profile,
                orient,
            )
        } else if is_cur_extension(path) || is_cur_magic(&bytes) {
            let (w, h, bgra_straight, has_alpha) = decode_cur_bytes(&bytes).ok()?;
            (
                w,
                h,
                bgra_straight,
                has_alpha,
                false,
                None,
                ViewTransform::IDENTITY,
            )
        } else if is_jpeg_magic(&bytes) {
            let exif_summary = parse_exif_from_container(&bytes);
            let (w, h, bgra_straight, icc) = decode_jpeg_direct_bgra(&bytes).ok()?;
            (
                w,
                h,
                bgra_straight,
                false,
                false,
                icc,
                ViewTransform::from_exif(exif_summary.orientation),
            )
        } else {
            let exif_summary = parse_exif_from_container(&bytes);
            let reader = image::ImageReader::new(Cursor::new(&bytes))
                .with_guessed_format()
                .ok()?;
            let mut decoder = reader.into_decoder().ok()?;
            let icc = decoder.icc_profile().ok().flatten();
            let dyn_img = image::DynamicImage::from_decoder(decoder).ok()?;
            let (w, h, bgra_straight, has_alpha) = dyn_image_to_bgra(dyn_img);
            (
                w,
                h,
                bgra_straight,
                has_alpha,
                false,
                icc,
                ViewTransform::from_exif(exif_summary.orientation),
            )
        };

    // Release compressed file bytes immediately before downscale/ICC/premultiply.
    drop(bytes);
    let (tw, th, mut thumb_bgra) = crate::core::thumbnails::build_oriented_thumbnail(
        w,
        h,
        &bgra_pixels,
        base_orientation,
        max_dim,
    );
    drop(bgra_pixels);
    let icc_transform = icc_to_apply.as_deref().and_then(build_bgra8_icc_transform);
    apply_icc_and_premultiply(
        &mut thumb_bgra,
        icc_transform.as_ref(),
        has_alpha,
        alpha_is_premultiplied,
    );
    Some((tw, th, thumb_bgra, has_alpha))
}

fn is_jpeg_magic(bytes: &[u8]) -> bool {
    bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF
}

/// Direct SIMD `zune-jpeg` -> BGRA8 fast path: decodes YCbCr straight into BGRA8
/// with zero intermediate RGB8 buffer and zero R<->B swizzle pass!
/// Falls back cleanly to `image`'s decoder for CMYK/YCCK JPEGs that don't support BGRA output.
fn decode_jpeg_direct_bgra(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>, Option<Vec<u8>>), String> {
    let opts = ZuneOptions::default().jpeg_set_out_colorspace(ZuneColorSpace::BGRA);
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(bytes), opts);
    if decoder.decode_headers().is_ok() {
        let icc = decoder.icc_profile();
        if let Some(info) = decoder.info()
            && let Ok(bgra) = decoder.decode()
        {
            return Ok((u32::from(info.width), u32::from(info.height), bgra, icc));
        }
    }
    // Fallback for CMYK/YCCK or unusual JPEGs via `image` crate.
    let mut img_dec = image::codecs::jpeg::JpegDecoder::new(Cursor::new(bytes))
        .map_err(|e| format!("JPEG decode failed: {e}"))?;
    let icc = img_dec.icc_profile().ok().flatten();
    let dyn_img = image::DynamicImage::from_decoder(img_dec)
        .map_err(|e| format!("JPEG decode failed: {e}"))?;
    let (w, h, bgra, _) = dyn_image_to_bgra(dyn_img);
    Ok((w, h, bgra, icc))
}

struct RawDecodedImage {
    natural_width: u32,
    natural_height: u32,
    bgra: Vec<u8>,
    has_alpha: bool,
    alpha_is_premultiplied: bool,
    is_animated: bool,
    icc_to_apply: Option<Vec<u8>>,
    color_space: String,
    format_name: &'static str,
    base_orientation: ViewTransform,
    date_label: Option<String>,
    exif_details: ExifDetails,
    file_size_bytes: u64,
}

fn decode_raw_bytes(
    bytes: &[u8],
    file_size_bytes: u64,
    path: &Path,
) -> Result<RawDecodedImage, String> {
    let ext_is_jxl = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("jxl"));

    let (
        natural_width,
        natural_height,
        bgra,
        has_alpha,
        alpha_is_premultiplied,
        is_animated,
        icc_to_apply,
        color_space,
        format_name,
        base_orientation,
        date_label,
        exif_details,
    ) = if ext_is_jxl || is_jxl_magic(bytes) {
        let jxl = decode_jxl_bytes(bytes)?;
        (
            jxl.width,
            jxl.height,
            jxl.bgra,
            jxl.has_alpha,
            jxl.alpha_is_premultiplied,
            jxl.is_animated,
            jxl.icc_to_apply,
            jxl.color_space,
            "JPEG XL",
            ViewTransform::IDENTITY,
            jxl.exif.date_taken,
            jxl.exif.details,
        )
    } else if is_avif_extension(path) || is_avif_magic(bytes) {
        let avif = crate::core::avif::decode_avif_bytes(bytes)?;
        let exif_summary = parse_exif_from_container(bytes);
        let color_space = if let Some(ref icc_bytes) = avif.icc_profile {
            friendly_icc_label(icc_bytes)
        } else {
            exif_summary
                .exif_color_space
                .unwrap_or_else(|| "sRGB".to_string())
        };
        // Per MIAF/AVIF spec, container `irot`/`imir` orientation stays authoritative over EXIF.
        (
            avif.width,
            avif.height,
            avif.bgra_straight,
            avif.has_alpha,
            false,
            false,
            avif.icc_profile,
            color_space,
            "AVIF",
            avif.orientation,
            exif_summary.date_taken,
            exif_summary.details,
        )
    } else if is_heic_extension(path) || is_heic_magic(bytes) {
        let heic = decode_heic_bytes(bytes)?;
        let color_space = if let Some(ref icc_bytes) = heic.icc {
            friendly_icc_label(icc_bytes)
        } else {
            heic.exif
                .exif_color_space
                .unwrap_or_else(|| "sRGB".to_string())
        };
        (
            heic.width,
            heic.height,
            heic.bgra_straight,
            heic.has_alpha,
            false,
            false,
            heic.icc,
            color_space,
            "HEIC",
            ViewTransform::IDENTITY,
            heic.exif.date_taken,
            heic.exif.details,
        )
    } else if is_psd_extension(path) || crate::core::psd::is_psd_magic(bytes) {
        let psd = crate::core::psd::decode_psd_bytes(bytes)?;
        let exif_summary = psd
            .exif_tiff
            .as_deref()
            .map(parse_exif_from_raw_tiff)
            .unwrap_or(ExifSummary {
                orientation: 1,
                ..Default::default()
            });
        let color_space = if let Some(ref icc_bytes) = psd.icc_profile {
            friendly_icc_label(icc_bytes)
        } else {
            exif_summary
                .exif_color_space
                .unwrap_or_else(|| "sRGB".to_string())
        };
        (
            psd.width,
            psd.height,
            psd.bgra_straight,
            psd.has_alpha,
            false,
            false,
            psd.icc_profile,
            color_space,
            "PSD",
            ViewTransform::from_exif(exif_summary.orientation),
            exif_summary.date_taken,
            exif_summary.details,
        )
    } else if is_cur_extension(path) || is_cur_magic(bytes) {
        let (w, h, bgra_straight, has_alpha) = decode_cur_bytes(bytes)?;
        (
            w,
            h,
            bgra_straight,
            has_alpha,
            false,
            false,
            None,
            "sRGB".to_string(),
            "CUR",
            ViewTransform::IDENTITY,
            None,
            ExifDetails::default(),
        )
    } else if is_jpeg_magic(bytes) {
        let exif_summary = parse_exif_from_container(bytes);
        let (w, h, bgra_straight, icc) = decode_jpeg_direct_bgra(bytes)?;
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
            false,
            false,
            false,
            icc,
            color_space,
            "JPEG",
            ViewTransform::from_exif(exif_summary.orientation),
            exif_summary.date_taken,
            exif_summary.details,
        )
    } else {
        let exif_summary = parse_exif_from_container(bytes);
        let reader = image::ImageReader::new(Cursor::new(bytes))
            .with_guessed_format()
            .map_err(|e| format!("Format detection failed: {e}"))?;
        let fmt = reader
            .format()
            .ok_or_else(|| format!("Unsupported image format: {}", path.display()))?;
        let is_anim = match fmt {
            image::ImageFormat::Gif => gif_has_multiple_frames(bytes),
            image::ImageFormat::WebP => {
                bytes.len() >= 21 && &bytes[12..16] == b"VP8X" && (bytes[20] & 0x02) != 0
            }
            image::ImageFormat::Png => png_has_actl_chunk(bytes),
            _ => false,
        };
        let mut decoder = reader
            .into_decoder()
            .map_err(|e| format!("Decoder init failed: {e}"))?;
        let icc = decoder.icc_profile().ok().flatten();
        let dyn_img = image::DynamicImage::from_decoder(decoder)
            .map_err(|e| format!("Image decode failed: {e}"))?;

        let (w, h, bgra_straight, has_alpha) = dyn_image_to_bgra(dyn_img);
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
            false,
            is_anim,
            icc,
            color_space,
            format_label(fmt),
            ViewTransform::from_exif(exif_summary.orientation),
            exif_summary.date_taken,
            exif_summary.details,
        )
    };

    Ok(RawDecodedImage {
        natural_width,
        natural_height,
        bgra,
        has_alpha,
        alpha_is_premultiplied,
        is_animated,
        icc_to_apply,
        color_space,
        format_name,
        base_orientation,
        date_label,
        exif_details,
        file_size_bytes,
    })
}

fn finalize_raw_decoded(mut raw: RawDecodedImage) -> DecodedImage {
    let icc_transform = raw
        .icc_to_apply
        .as_deref()
        .and_then(build_bgra8_icc_transform);
    apply_icc_and_premultiply(
        &mut raw.bgra,
        icc_transform.as_ref(),
        raw.has_alpha,
        raw.alpha_is_premultiplied,
    );
    let (texture_width, texture_height, bgra) =
        downscale_bgra_if_oversized(raw.natural_width, raw.natural_height, raw.bgra);

    DecodedImage {
        meta: ImageMeta {
            texture_width,
            texture_height,
            natural_width: raw.natural_width,
            natural_height: raw.natural_height,
            base_orientation: raw.base_orientation,
            has_alpha: raw.has_alpha,
            is_raw: false,
            is_raw_demosaiced: false,
            is_progressive_preview: false,
            is_animated: raw.is_animated,
            file_size_bytes: raw.file_size_bytes,
            format_name: raw.format_name,
            color_space: raw.color_space,
            date_label: raw.date_label,
            exif_details: raw.exif_details,
        },
        bgra,
    }
}

#[cfg(test)]
pub fn decode_bytes(
    bytes: &[u8],
    file_size_bytes: u64,
    path: &Path,
) -> Result<DecodedImage, String> {
    let raw = decode_raw_bytes(bytes, file_size_bytes, path)?;
    Ok(finalize_raw_decoded(raw))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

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

    #[test]
    fn handles_corrupt_and_empty_files_gracefully() {
        assert!(decode_bytes(&[], 0, Path::new("empty.jpg")).is_err());
        assert!(decode_bytes(b"not an image at all!", 20, Path::new("corrupt.png")).is_err());
        assert!(decode_bytes(&[0xFF, 0xD8, 0xFF, 0x00], 4, Path::new("trunc.jpg")).is_err());
    }

    #[test]
    fn caps_oversized_20k_image_to_d3d11_texture_limit() {
        let img = image::RgbImage::from_pixel(20_000, 16, image::Rgb([40, 120, 220]));
        let mut png_bytes = Vec::new();
        image::DynamicImage::ImageRgb8(img)
            .write_to(&mut Cursor::new(&mut png_bytes), image::ImageFormat::Png)
            .unwrap();

        let decoded = decode_bytes(&png_bytes, png_bytes.len() as u64, Path::new("wide.png"))
            .expect("should decode and downscale oversized PNG");
        assert_eq!(decoded.meta.natural_width, 20_000);
        assert_eq!(decoded.meta.natural_height, 16);
        assert!(decoded.meta.texture_width <= MAX_GPU_TEXTURE_DIM);
        assert!(decoded.meta.texture_height <= MAX_GPU_TEXTURE_DIM);
        assert_eq!(
            decoded.bgra.len(),
            (decoded.meta.texture_width as usize) * (decoded.meta.texture_height as usize) * 4
        );
    }

    #[test]
    fn decodes_multi_frame_animated_gif() {
        let f1 = image::Frame::from_parts(
            image::RgbaImage::from_pixel(4, 4, image::Rgba([255, 0, 0, 255])),
            0,
            0,
            image::Delay::from_numer_denom_ms(50, 1),
        );
        let f2 = image::Frame::from_parts(
            image::RgbaImage::from_pixel(4, 4, image::Rgba([0, 0, 255, 255])),
            0,
            0,
            image::Delay::from_numer_denom_ms(80, 1),
        );
        let tmp = std::env::temp_dir().join(format!("imgview_anim_test_{}.gif", std::process::id()));
        {
            let file = fs::File::create(&tmp).unwrap();
            let mut enc = image::codecs::gif::GifEncoder::new(file);
            enc.encode_frame(f1).unwrap();
            enc.encode_frame(f2).unwrap();
        }
        let anim = decode_animation_while(&tmp, &|| true).expect("2-frame GIF should decode as animation");
        let _ = fs::remove_file(&tmp);
        assert_eq!(anim.frames.len(), 2);
        assert_eq!((anim.width, anim.height), (4, 4));
        assert!(anim.frames[0].delay_ms >= 16);
    }

    #[test]
    fn decodes_real_test_assets_if_present() {
        let dir = Path::new("test_assets");
        if !dir.exists() {
            return;
        }
        let mut entries: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| is_supported_extension(p))
            .collect();
        entries.sort();
        assert!(!entries.is_empty());

        for path in &entries {
            let t0 = Instant::now();
            let decoded = decode_file_with_mode(path, DecodeMode::FastPreview)
                .unwrap_or_else(|e| panic!("FastPreview failed on {}: {e}", path.display()));
            let dt = t0.elapsed();
            println!(
                "[FastPreview] {:32} {}x{} fmt={:11} orient={:?} cs={:18} date={:?} in {:?}",
                path.file_name().unwrap().to_string_lossy(),
                decoded.meta.natural_width,
                decoded.meta.natural_height,
                decoded.meta.format_name,
                decoded.meta.base_orientation,
                decoded.meta.color_space,
                decoded.meta.date_label,
                dt
            );
            assert!(decoded.meta.natural_width > 0 && decoded.meta.natural_height > 0);
        }

        // Also test full RAW demosaicing on the first CR3 and first ARW and verify orientation parity!
        for ext in ["cr3", "arw"] {
            if let Some(raw_path) = entries.iter().find(|p| {
                p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case(ext))
            }) {
                let preview = decode_file_with_mode(raw_path, DecodeMode::FastPreview).unwrap();
                let t0 = Instant::now();
                let demosaiced = decode_file_with_mode(raw_path, DecodeMode::RawDemosaic)
                    .unwrap_or_else(|e| panic!("RawDemosaic failed on {}: {e}", raw_path.display()));
                let dt = t0.elapsed();
                println!(
                    "[RawDemosaic] {:32} {}x{} orient={:?} in {:?}",
                    raw_path.file_name().unwrap().to_string_lossy(),
                    demosaiced.meta.natural_width,
                    demosaiced.meta.natural_height,
                    demosaiced.meta.base_orientation,
                    dt
                );
                assert!(demosaiced.meta.is_raw && demosaiced.meta.is_raw_demosaiced);
                assert_eq!(
                    preview.meta.base_orientation,
                    demosaiced.meta.base_orientation,
                    "Preview and demosaiced RAW must agree on orientation for {}",
                    raw_path.display()
                );
                assert!(demosaiced.meta.natural_width > 1000 && demosaiced.meta.natural_height > 1000);
            }
        }
    }

    #[test]
    fn cr3_progressive_scrub_emits_fast_prvw_and_cancels_cleanly() {
        let p = Path::new("test_assets/1L3A0076.CR3");
        if !p.exists() {
            return;
        }
        let t0 = Instant::now();
        let mut saw_prog = None;
        let full = decode_file_progressive(
            p,
            DecodeMode::FastPreview,
            |img| {
                println!(
                    "[CR3 Progressive PRVW] tex={}x{} nat={}x{} in {:?}",
                    img.meta.texture_width,
                    img.meta.texture_height,
                    img.meta.natural_width,
                    img.meta.natural_height,
                    t0.elapsed()
                );
                saw_prog = Some(img);
            },
            || false, // Simulate rapid scrub cancelling the full decode!
        );
        assert!(full.is_none(), "should skip full PreviewBig decode when scrubbed past");
        let prvw = saw_prog.expect("should emit progressive 1620x1080 PRVW");
        assert!(prvw.meta.is_progressive_preview);
        assert_eq!((prvw.meta.texture_width, prvw.meta.texture_height), (1620, 1080));
        assert_eq!((prvw.meta.natural_width, prvw.meta.natural_height), (6960, 4640));
        println!("[CR3 Fast EXIF] {:?}", prvw.meta.exif_details);
        assert!(prvw.meta.exif_details.camera.is_some(), "CMT1 camera expected");
        assert!(prvw.meta.exif_details.shutter.is_some(), "CMT2 shutter expected");
        assert!(prvw.meta.exif_details.aperture.is_some(), "CMT2 aperture expected");
        assert!(prvw.meta.exif_details.iso.is_some(), "CMT2 ISO expected");
        assert!(prvw.meta.exif_details.focal_length.is_some(), "CMT2 focal length expected");
        assert!(prvw.meta.date_label.is_some(), "CR3 date expected");
    }

    #[test]
    fn capture_info_has_lens_and_settings() {
        use exif::{Field, In, Rational, Tag, Value};
        let field = |tag, value| Field { tag, ifd_num: In::PRIMARY, value };
        let ratio = |num, denom| Value::Rational(vec![Rational { num, denom }]);
        let read = |lens: &str| {
            let fields = [
                field(Tag::Model, Value::Ascii(vec![b"X100V".to_vec()])),
                field(Tag::LensModel, Value::Ascii(vec![lens.into()])),
                field(Tag::PhotographicSensitivity, Value::Short(vec![640])),
                field(Tag::FNumber, ratio(28, 10)),
                field(Tag::ExposureTime, ratio(1, 250)),
                field(Tag::FocalLength, ratio(231, 10)),
            ];
            let mut writer = exif::experimental::Writer::new();
            fields.iter().for_each(|f| writer.push_field(f));
            let mut tiff = Cursor::new(Vec::new());
            writer.write(&mut tiff, true).unwrap();
            read_capture_info(Path::new("a.jpg"), Some(tiff.get_ref())).1
        };
        let shot = read("23mm F2");
        assert_eq!((shot.camera.as_str(), shot.lens.as_str()), ("X100V", "23mm F2"));
        assert_eq!((shot.iso, shot.aperture, shot.shutter, shot.focal_length), (640, 28, 4000, 23));
        assert_eq!(read("----").lens, "", "not a lens");

        for name in ["1L3A0076.CR3", "DSC00910.ARW", "DSC05828.JPG"] {
            let path = Path::new("test_assets").join(name);
            if !path.exists() {
                continue; // Not in the repository.
            }
            let (_, embedded) = crate::core::metadata::read_metadata_and_exif(&path).unwrap();
            let shot = read_capture_info(&path, embedded.as_deref()).1;
            assert!(!shot.camera.is_empty() && !shot.lens.is_empty(), "{name}: {shot:?}");
            assert!(shot.iso > 0 && shot.aperture > 0 && shot.focal_length > 0, "{name}: {shot:?}");
            assert!(shot.shutter > 0, "{name}: {shot:?}");
        }
    }

    #[test]
    fn strip_demosaic_matches_full_frame_reference() {
        for raw_file in ["test_assets/1L3A0076.CR3", "test_assets/DSC00910.ARW"] {
            let p = Path::new(raw_file);
            if !p.exists() {
                continue;
            }
            let rawfile = RawSource::new(p).unwrap();
            let decoder = rawler::get_decoder(&rawfile).unwrap();
            let params = RawDecodeParams::default();
            let mut ref_raw = decoder.raw_image(&rawfile, &params, false).unwrap();
            let low_raw = ref_raw.clone();

            // Single-ROI full-frame PPG reference of the same pre-WB + camera-clip + cam2rgb + sRGB pipeline.
            let (cfa, colors) = match &ref_raw.photometric {
                RawPhotometricInterpretation::Cfa(cfg) => (cfg.cfa.clone(), cfg.colors.clone()),
                other => panic!("expected CFA for {raw_file}, got {other:?}"),
            };
            let active_area = ref_raw.active_area.unwrap_or_else(|| {
                Rect::new(Point::zero(), Dim2::new(ref_raw.width, ref_raw.height))
            });
            let mut crop = ref_raw.crop_area.or(ref_raw.active_area).unwrap_or(active_area);
            if let Some(aa) = ref_raw.active_area {
                crop = crop.adapt(&aa);
            }
            let cam2rgb4 = compute_cam2rgb_matrix(&ref_raw).expect("cam2rgb matrix");
            let cam2rgb = [
                [cam2rgb4[0][0], cam2rgb4[0][1], cam2rgb4[0][2]],
                [cam2rgb4[1][0], cam2rgb4[1][1], cam2rgb4[1][2]],
                [cam2rgb4[2][0], cam2rgb4[2][1], cam2rgb4[2][2]],
            ];
            let wb = normalize_wb_coeffs(ref_raw.wb_coeffs, 3);
            ref_raw.apply_scaling().unwrap();
            let rw_raw = ref_raw.width;
            let rh_raw = ref_raw.height;
            let mut ref_f32 = match ref_raw.data {
                RawImageData::Float(v) => v,
                RawImageData::Integer(v) => v.into_iter().map(f32::from).collect(),
            };
            for (r, row) in ref_f32.chunks_exact_mut(rw_raw).enumerate() {
                for (c, v) in row.iter_mut().enumerate() {
                    *v = (*v * wb[cfa.color_at(r, c)]).clamp(0.0, 1.0);
                }
            }
            let ref_pixels = PixF32::new_with(ref_f32, rw_raw, rh_raw);
            let ref_rgb = PPGDemosaic::new().demosaic(&ref_pixels, &cfa, &colors, active_area);
            let rw = crop.width();
            let rh = crop.height();
            let mut ref_bgra = vec![0u8; rw * rh * 4];
            for ry in 0..rh {
                let src_row = &ref_rgb.data
                    [(crop.y() + ry) * ref_rgb.width + crop.x()..(crop.y() + ry) * ref_rgb.width + crop.x() + rw];
                let dst_row = &mut ref_bgra[ry * rw * 4..(ry + 1) * rw * 4];
                for (pix, dst) in src_row.iter().zip(dst_row.chunks_exact_mut(4)) {
                    let srgb = camera_rgb_to_srgb_u8(*pix, &cam2rgb);
                    dst[0] = srgb[2];
                    dst[1] = srgb[1];
                    dst[2] = srgb[0];
                    dst[3] = 255;
                }
            }

            let t0 = Instant::now();
            let (lw, lh, low_bgra) = develop_raw_to_bgrx8_low_mem(low_raw).unwrap();
            println!(
                "[StripDemosaic] {:24} {}x{} in {:?}",
                raw_file,
                lw,
                lh,
                t0.elapsed()
            );

            assert_eq!((lw, lh), (rw as u32, rh as u32));
            assert_eq!(low_bgra.len(), ref_bgra.len());
            let max_diff = low_bgra
                .iter()
                .zip(ref_bgra.iter())
                .map(|(&a, &b)| a.abs_diff(b))
                .max()
                .unwrap_or(0);
            assert_eq!(
                max_diff, 0,
                "strip demosaic differed from full-frame reference by {max_diff} on {raw_file}"
            );
        }
    }

    #[test]
    fn raw_highlight_clipping_is_monotonic_and_neutral_white() {
        let approx = |a: f32, b: f32| (a - b).abs() < 1e-4;

        // 1. normalize_wb_coeffs cases
        let daylight = normalize_wb_coeffs([1.47, 1.0, 1.85, f32::NAN], 3);
        assert!(approx(daylight[0], 1.47) && approx(daylight[1], 1.0) && approx(daylight[2], 1.85));

        let warm = normalize_wb_coeffs([0.85, 1.0, 2.2, f32::NAN], 3);
        assert!(approx(warm[0], 1.0) && approx(warm[1], 1.0 / 0.85) && approx(warm[2], 2.2 / 0.85));

        let unnorm = normalize_wb_coeffs([2048.0, 1024.0, 1536.0, 1024.0], 3);
        assert!(approx(unnorm[0], 2.0) && approx(unnorm[1], 1.0) && approx(unnorm[2], 1.5));

        let nan_fb = normalize_wb_coeffs([f32::NAN, 1.0, 1.5, 1.0], 3);
        assert_eq!(nan_fb, [1.0, 1.0, 1.0, 1.0]);

        // Canon EOS R7 D65 cam2rgb matrix (computed from D65 color matrix * SRGB_TO_XYZ_D65)
        let mut xyz2cam: [[f32; 3]; 4] = [[0.0; 3]; 4];
        let r7_d65 = [
            1.0424f32, -0.3138, -0.1300, -0.4221, 1.1938, 0.2584, -0.0547, 0.1658, 0.6183,
        ];
        for i in 0..3 {
            for j in 0..3 {
                xyz2cam[i][j] = r7_d65[i * 3 + j];
            }
        }
        let cam2rgb4 = pseudo_inverse(normalize(multiply(&xyz2cam, &SRGB_TO_XYZ_D65)));
        let cam2rgb = [
            [cam2rgb4[0][0], cam2rgb4[0][1], cam2rgb4[0][2]],
            [cam2rgb4[1][0], cam2rgb4[1][1], cam2rgb4[1][2]],
            [cam2rgb4[2][0], cam2rgb4[2][1], cam2rgb4[2][2]],
        ];

        // 2. Warm highlight ramp must be monotonically non-decreasing with no discontinuity step.
        let mut prev = [0u8; 3];
        for step in 0..=120 {
            let t = 0.4 + (step as f32) * 0.01;
            let cam = [t * 1.6, t * 0.6, t * 0.1];
            let srgb = camera_rgb_to_srgb_u8(cam, &cam2rgb);
            if step > 0 {
                for ch in 0..3 {
                    assert!(
                        srgb[ch] >= prev[ch],
                        "channel {ch} dropped from {} to {} at t={t:.2} (prev={prev:?}, cur={srgb:?})",
                        prev[ch],
                        srgb[ch]
                    );
                    assert!(
                        srgb[ch].abs_diff(prev[ch]) <= 12,
                        "channel {ch} jumped discontinuously from {} to {} at t={t:.2}",
                        prev[ch],
                        srgb[ch]
                    );
                }
            }
            prev = srgb;
        }

        // 3. Saturated sensor pixel [1.0, 1.0, 1.0] must clip to pure neutral white [255, 255, 255].
        for raw_wb in [[1.4717f32, 1.0, 1.8516, f32::NAN], [0.85, 1.0, 2.2, f32::NAN]] {
            let wb = normalize_wb_coeffs(raw_wb, 3);
            let cam = [1.0 * wb[0], 1.0 * wb[1], 1.0 * wb[2]];
            assert_eq!(camera_rgb_to_srgb_u8(cam, &cam2rgb), [255, 255, 255]);
        }
    }

    #[test]
    fn demosaics_sunset_cr3_without_highlight_ring_artifacts() {
        let p = Path::new("test_assets/1L3A0550.CR3");
        if !p.exists() {
            return;
        }
        let preview = decode_file_with_mode(p, DecodeMode::FastPreview).unwrap();
        let demosaiced = decode_file_with_mode(p, DecodeMode::RawDemosaic).unwrap();
        assert_eq!(
            (demosaiced.meta.natural_width, demosaiced.meta.natural_height),
            (preview.meta.natural_width, preview.meta.natural_height)
        );
        assert_eq!((demosaiced.meta.natural_width, demosaiced.meta.natural_height), (6960, 4640));

        // Sample unoccluded sun core (around x=49.5%, y=58.5% of the full frame) — verify it is pure neutral white.
        let w = demosaiced.meta.texture_width as usize;
        let h = demosaiced.meta.texture_height as usize;
        let cx = (w as f32 * 0.495) as usize;
        let cy = (h as f32 * 0.585) as usize;
        let mut sr = 0u64;
        let mut sg = 0u64;
        let mut sb = 0u64;
        let mut n = 0u64;
        for dy in -5i32..=5 {
            for dx in -5i32..=5 {
                let x = (cx as i32 + dx) as usize;
                let y = (cy as i32 + dy) as usize;
                let idx = (y * w + x) * 4;
                sb += u64::from(demosaiced.bgra[idx]);
                sg += u64::from(demosaiced.bgra[idx + 1]);
                sr += u64::from(demosaiced.bgra[idx + 2]);
                n += 1;
            }
        }
        let (mr, mg, mb) = (sr / n, sg / n, sb / n);
        assert_eq!(
            (mr, mg, mb),
            (255, 255, 255),
            "sun core should be neutral white (255,255,255), got ({mr},{mg},{mb})"
        );
    }

    #[test]
    fn avif_and_heic_magic_and_extensions_are_detected() {
        let avif_hdr = b"\x00\x00\x00\x18ftypavif\x00\x00\x00\x00mif1avif";
        let avis_hdr = b"\x00\x00\x00\x14ftypavis\x00\x00\x00\x00msf1";
        let heic_hdr = b"\x00\x00\x00\x18ftypheic\x00\x00\x00\x00mif1heic";
        let mif1_hdr = b"\x00\x00\x00\x18ftypmif1\x00\x00\x00\x00heix";

        assert!(is_avif_magic(avif_hdr));
        assert!(is_avif_magic(avis_hdr));
        assert!(!is_avif_magic(heic_hdr));

        assert!(is_heic_magic(heic_hdr));
        assert!(is_heic_magic(mif1_hdr));
        assert!(is_heic_extension(Path::new("photo.HEIC")));
        assert!(is_heic_extension(Path::new("photo.heif")));
        assert!(is_avif_extension(Path::new("photo.avif")));
        assert!(is_supported_extension(Path::new("photo.avif")));
        assert!(is_supported_extension(Path::new("photo.heic")));
        assert!(is_jxr_extension(Path::new("photo.jxr")));
    }

    #[test]
    fn invalid_avif_and_heic_payloads_return_errors_without_panicking() {
        let bad_avif = b"\x00\x00\x00\x10ftypavif\x00\x00\x00\x00";
        assert!(decode_bytes(bad_avif, bad_avif.len() as u64, Path::new("bad.avif")).is_err());
        let bad_heic = b"\x00\x00\x00\x10ftypheic\x00\x00\x00\x00";
        assert!(decode_bytes(bad_heic, bad_heic.len() as u64, Path::new("bad.heic")).is_err());
    }

    #[test]
    fn decodes_pnm_hdr_farbfeld_cur_and_psd_formats() {
        // 1. PNM (binary P6 PPM)
        let ppm = b"P6\n2 1\n255\n\xC8\x64\x32\x0A\x14\x1E";
        let dec_ppm = decode_bytes(ppm, ppm.len() as u64, Path::new("sample.ppm"))
            .expect("PPM should decode");
        assert_eq!(dec_ppm.meta.format_name, "PNM");
        assert_eq!((dec_ppm.meta.natural_width, dec_ppm.meta.natural_height), (2, 1));
        assert_eq!(&dec_ppm.bgra[0..4], &[0x32, 0x64, 0xC8, 255]);

        // 2. Radiance HDR with Reinhard tone-mapping (high linear radiance stays smooth, not wrapped)
        let mut hdr_bytes = Vec::new();
        {
            let enc = image::codecs::hdr::HdrEncoder::new(&mut hdr_bytes);
            enc.encode(
                &[
                    image::Rgb([0.0f32, 0.5, 1.0]),
                    image::Rgb([10.0f32, 10.0, 10.0]),
                ],
                2,
                1,
            )
            .unwrap();
        }
        let dec_hdr = decode_bytes(&hdr_bytes, hdr_bytes.len() as u64, Path::new("env.hdr"))
            .expect("HDR should decode");
        assert_eq!(dec_hdr.meta.format_name, "HDR");
        assert_eq!((dec_hdr.meta.natural_width, dec_hdr.meta.natural_height), (2, 1));
        // Second bright pixel (10.0 linear -> 10/11 = 0.909 -> sRGB ~244) must be bright & valid
        assert!(dec_hdr.bgra[4] > 230 && dec_hdr.bgra[5] > 230 && dec_hdr.bgra[6] > 230);

        // 3. Farbfeld (.ff — natively 16-bit RGBA)
        let mut ff_bytes = Vec::new();
        let img = image::RgbaImage::from_pixel(2, 2, image::Rgba([40, 180, 220, 255]));
        image::DynamicImage::ImageRgba16(image::DynamicImage::ImageRgba8(img.clone()).to_rgba16())
            .write_to(&mut Cursor::new(&mut ff_bytes), image::ImageFormat::Farbfeld)
            .unwrap();
        let dec_ff = decode_bytes(&ff_bytes, ff_bytes.len() as u64, Path::new("sample.ff"))
            .expect("Farbfeld should decode");
        assert_eq!(dec_ff.meta.format_name, "Farbfeld");
        assert_eq!(&dec_ff.bgra[0..4], &[220, 180, 40, 255]);

        // 4. Windows CUR (ICO container with type = 2)
        let mut cur_bytes = Vec::new();
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut Cursor::new(&mut cur_bytes), image::ImageFormat::Ico)
            .unwrap();
        cur_bytes[2] = 2;
        cur_bytes[3] = 0;
        let dec_cur = decode_bytes(&cur_bytes, cur_bytes.len() as u64, Path::new("arrow.cur"))
            .expect("CUR should decode");
        assert_eq!(dec_cur.meta.format_name, "CUR");
        assert_eq!((dec_cur.meta.natural_width, dec_cur.meta.natural_height), (2, 2));

        // 5. Supported extensions include new formats & RAW additions
        for ext in [
            "a.psd", "a.psb", "a.dds", "a.hdr", "a.ppm", "a.pgm", "a.pbm", "a.pam", "a.pnm",
            "a.ff", "a.cur", "a.apng", "a.rwl", "a.fff", "a.mef", "a.mos", "a.x3f",
        ] {
            assert!(is_supported_extension(Path::new(ext)), "expected {ext} to be supported");
        }
    }

    #[test]
    fn static_vs_animated_detection_and_fast_scrub_capabilities() {
        // Static PNG must report is_animated = false (zero redundant disk re-reads on switch).
        let img = image::RgbaImage::from_pixel(4, 4, image::Rgba([10, 20, 30, 255]));
        let mut png_bytes = Vec::new();
        image::DynamicImage::ImageRgba8(img.clone())
            .write_to(&mut Cursor::new(&mut png_bytes), image::ImageFormat::Png)
            .unwrap();
        let dec_png = decode_bytes(&png_bytes, png_bytes.len() as u64, Path::new("static.png"))
            .expect("static PNG should decode");
        assert!(!dec_png.meta.is_animated);
        assert!(!png_has_actl_chunk(&png_bytes));

        // Single-frame GIF must report is_animated = false; 2-frame GIF must report true.
        let mut gif1 = Vec::new();
        {
            let mut enc = image::codecs::gif::GifEncoder::new(&mut gif1);
            enc.encode_frame(image::Frame::new(img.clone())).unwrap();
        }
        let dec_gif1 = decode_bytes(&gif1, gif1.len() as u64, Path::new("one.gif"))
            .expect("1-frame GIF should decode");
        assert!(!dec_gif1.meta.is_animated);

        let mut gif2 = Vec::new();
        {
            let mut enc = image::codecs::gif::GifEncoder::new(&mut gif2);
            enc.encode_frame(image::Frame::new(img.clone())).unwrap();
            enc.encode_frame(image::Frame::new(img)).unwrap();
        }
        let dec_gif2 = decode_bytes(&gif2, gif2.len() as u64, Path::new("two.gif"))
            .expect("2-frame GIF should decode");
        assert!(dec_gif2.meta.is_animated);

        // Fast scrub preview detection
        assert!(has_fast_scrub_preview(Path::new("photo.cr3")));
        assert!(has_fast_scrub_preview(Path::new("photo.ARW")));
        assert!(has_fast_scrub_preview(Path::new("photo.nef")));
        assert!(!has_fast_scrub_preview(Path::new("photo.png")));
        assert!(!has_fast_scrub_preview(Path::new("photo.jxl")));
        #[cfg(windows)]
        assert!(has_fast_scrub_preview(Path::new("photo.jpg")));
    }

    #[test]
    fn extracts_mpf_and_tiff_raw_fast_previews_if_present() {
        let jpg = Path::new("test_assets/DSC05828.JPG");
        if jpg.exists() {
            let mpf = try_decode_jpeg_mpf_preview(jpg).expect("Sony JPEG should expose MPF preview");
            assert!(mpf.meta.is_progressive_preview);
            assert_eq!((mpf.meta.texture_width, mpf.meta.texture_height), (1616, 1080));
            assert_eq!(mpf.meta.base_orientation, ViewTransform::ROTATE_CCW);
        }
        let arw = Path::new("test_assets/DSC00910.ARW");
        if arw.exists() {
            let fast = try_decode_tiff_raw_fast_preview(arw)
                .expect("Sony ARW should decode via header-only TIFF preview fast path");
            assert!(!fast.meta.is_progressive_preview);
            assert_eq!((fast.meta.texture_width, fast.meta.texture_height), (1616, 1080));
            assert_eq!(fast.meta.base_orientation, ViewTransform::ROTATE_CCW);
            assert_eq!(fast.meta.date_label.as_deref(), Some("2026/05/31 18:36:14"));
        }
    }

    #[test]
    fn jxl_channel_selection_and_planar_conversion() {
        use jxl_oxide::ExtraChannelType;

        // RGB + Depth only -> Rgb (depth ignored, no alpha)
        let sel = jxl_select_channels(3, &[ExtraChannelType::Depth]).unwrap();
        assert_eq!(sel, (JxlChannelLayout::Rgb, None, None));

        // RGB + Depth + associated Alpha -> Rgba, picks index 4, associated = true
        let sel = jxl_select_channels(
            3,
            &[
                ExtraChannelType::Depth,
                ExtraChannelType::Alpha {
                    alpha_associated: true,
                },
            ],
        )
        .unwrap();
        assert_eq!(sel, (JxlChannelLayout::Rgba, None, Some((4, true))));

        // CMYK with Alpha before Black + SpotColour -> Cmyka, black=4, alpha=(3, false)
        let sel = jxl_select_channels(
            3,
            &[
                ExtraChannelType::Alpha {
                    alpha_associated: false,
                },
                ExtraChannelType::Black,
                ExtraChannelType::SpotColour {
                    red: 1.0,
                    green: 0.0,
                    blue: 0.0,
                    solidity: 1.0,
                },
            ],
        )
        .unwrap();
        assert_eq!(sel, (JxlChannelLayout::Cmyka, Some(4), Some((3, false))));

        // CMYK without alpha (4 channels total) must select Cmyk, NOT Rgba
        let sel = jxl_select_channels(3, &[ExtraChannelType::Black]).unwrap();
        assert_eq!(sel, (JxlChannelLayout::Cmyk, Some(3), None));

        // Planar conversion: odd size + multithreaded size (> 262_144) to exercise spare_capacity_mut slicing
        let r = vec![1.0f32, 0.5, 0.0];
        let g = vec![0.0f32, 0.25, 0.5];
        let b = vec![0.5f32, 0.0, 1.0];
        let a = vec![1.0f32, 0.5, 0.0];
        let (bgra, has_alpha) =
            jxl_planar_f32_to_bgra8(&[&r, &g, &b, &a], 3, JxlChannelLayout::Rgba);
        assert!(has_alpha);
        assert_eq!(bgra.len(), 12);
        assert_eq!(&bgra[0..4], &[128, 0, 255, 255]);
        assert_eq!(&bgra[4..8], &[0, 64, 128, 128]);
        assert_eq!(&bgra[8..12], &[255, 128, 0, 0]);

        let big_n = 262_145usize;
        let br = vec![0.25f32; big_n];
        let bg = vec![0.5f32; big_n];
        let bb = vec![0.75f32; big_n];
        let (big_bgra, big_alpha) =
            jxl_planar_f32_to_bgra8(&[&br, &bg, &bb], big_n, JxlChannelLayout::Rgb);
        assert!(!big_alpha);
        assert_eq!(big_bgra.len(), big_n * 4);
        assert_eq!(&big_bgra[big_bgra.len() - 4..], &[191, 128, 64, 255]);

        // Associated alpha must NOT be premultiplied twice in apply_icc_and_premultiply
        let mut premul = vec![0u8, 64, 128, 128];
        apply_icc_and_premultiply(&mut premul, None, true, true);
        assert_eq!(premul, vec![0, 64, 128, 128]);

        // Straight alpha IS premultiplied once
        let mut straight = vec![0u8, 128, 255, 128];
        apply_icc_and_premultiply(&mut straight, None, true, false);
        assert_eq!(straight, vec![0, 64, 128, 128]);
    }

    #[test]
    fn jxl_cmyk_treats_zero_as_full_ink() {
        // White (no ink), black (full K), cyan (full C only).
        let c = [1.0f32, 1.0, 0.0];
        let m = [1.0f32, 1.0, 1.0];
        let y = [1.0f32, 1.0, 1.0];
        let k = [1.0f32, 0.0, 1.0];
        let (bgra, has_alpha) =
            jxl_planar_f32_to_bgra8(&[&c, &m, &y, &k], 3, JxlChannelLayout::Cmyk);
        assert!(!has_alpha);
        assert_eq!(&bgra[0..4], &[255, 255, 255, 255]);
        assert_eq!(&bgra[4..8], &[0, 0, 0, 255]);
        assert_eq!(&bgra[8..12], &[255, 255, 0, 255]);
    }

    #[test]
    fn jxl_with_junk_after_the_image_still_opens() {
        for name in ["Eichhörnchen.jxl", "Tropical-Floral-Pattern-jxl.jxl"] {
            let path = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("test_assets")
                .join(name);
            let Ok(mut bytes) = fs::read(&path) else {
                continue;
            };
            let clean = open_jxl_image_checked(&bytes).expect("clean file opens");
            assert!(clean.is_loading_done());
            // Box length 3 is invalid (shorter than its own header).
            bytes.extend_from_slice(&[0, 0, 0, 3, b'j', b'u', b'n', b'k', 1, 2, 3, 4, 5]);
            let junk = open_jxl_image_checked(&bytes).expect("trailing junk is tolerated");
            assert!(junk.is_loading_done());
            assert_eq!((junk.width(), junk.height()), (clean.width(), clean.height()));
        }
    }

    #[test]
    fn jxl_animation_delay_computes_in_u128_without_overflow() {
        // u32::MAX * 1000 * u32::MAX overflows u64; must not panic and clamps to 60_000 ms.
        assert_eq!(jxl_frame_delay_ms(u32::MAX, 1, u32::MAX), 60_000);
        // 1_000_000_000 * 1000 * 100_000_000 = 10^20 > u64::MAX; result clamps to 60_000 ms.
        assert_eq!(
            jxl_frame_delay_ms(1_000_000_000, 2_000_000_000, 100_000_000),
            60_000
        );
        // Product overflows u64 (10^9 * 1000 * 10^8 = 10^20) yet final quotient is exact: 500 ms.
        assert_eq!(
            jxl_frame_delay_ms(100_000_000, 2_000_000_000, 10_000),
            500_000u32.clamp(16, 60_000)
        );
        // 1_000_000_000 * 1000 * 50_000_000 = 5e19 > u64::MAX; divided by 2e9 = 25e9 -> clamps to 60_000.
        // 4_000_000 * 1000 * 10_000_000 = 4e16 (fits u64), while 2_000_000_000 * 1000 * 10_000_000 = 2e19 > u64::MAX.
        assert_eq!(jxl_frame_delay_ms(1, 2, 1), 500);
        // Zero duration defaults to 100 ms; tiny duration clamps up to 16 ms.
        assert_eq!(jxl_frame_delay_ms(0, 1000, 1), 100);
        assert_eq!(jxl_frame_delay_ms(1, 1000, 1), 16);
        // 24000/1001 fps: 1 tick = ~41.7 ms -> 41 ms.
        assert_eq!(jxl_frame_delay_ms(1, 24_000, 1001), 41);
    }

    #[test]
    fn decode_animation_while_honors_cancellation() {
        let f1 = image::Frame::from_parts(
            image::RgbaImage::from_pixel(4, 4, image::Rgba([255, 0, 0, 255])),
            0,
            0,
            image::Delay::from_numer_denom_ms(50, 1),
        );
        let f2 = image::Frame::from_parts(
            image::RgbaImage::from_pixel(4, 4, image::Rgba([0, 255, 0, 255])),
            0,
            0,
            image::Delay::from_numer_denom_ms(50, 1),
        );
        let tmp = std::env::temp_dir().join(format!(
            "imgview_anim_cancel_test_{}.gif",
            std::process::id()
        ));
        {
            let file = fs::File::create(&tmp).unwrap();
            let mut enc = image::codecs::gif::GifEncoder::new(file);
            enc.encode_frame(f1).unwrap();
            enc.encode_frame(f2).unwrap();
        }
        let cancelled = decode_animation_while(&tmp, &|| false);
        assert!(cancelled.is_none(), "cancelled animation should return None");

        let checks = std::sync::atomic::AtomicUsize::new(0);
        let cancelled_mid = decode_animation_while(&tmp, &|| {
            // Allow entry check + frame 0, then cancel before frame 1.
            checks.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 2
        });
        assert!(
            cancelled_mid.is_none(),
            "mid-decode cancellation should return None"
        );

        let completed = decode_animation_while(&tmp, &|| true);
        let _ = fs::remove_file(&tmp);
        assert_eq!(completed.expect("uncancelled animation").frames.len(), 2);
    }

    #[test]
    fn capture_date_falls_back_to_digitized_and_reads_offset_time() {
        let make_tiff = |fields: &[(exif::Tag, &[u8])]| -> Vec<u8> {
            let mut writer = exif::experimental::Writer::new();
            let owned: Vec<exif::Field> = fields
                .iter()
                .map(|&(tag, bytes)| exif::Field {
                    tag,
                    ifd_num: exif::In::PRIMARY,
                    value: exif::Value::Ascii(vec![bytes.to_vec()]),
                })
                .collect();
            for f in &owned {
                writer.push_field(f);
            }
            let mut cur = Cursor::new(Vec::new());
            writer.write(&mut cur, false).unwrap();
            cur.into_inner()
        };

        // DateTimeOriginal missing -> falls back to DateTimeDigitized before DateTime, reading OffsetTimeDigitized.
        let tiff = make_tiff(&[
            (exif::Tag::DateTimeDigitized, b"2026:05:01 12:30:00"),
            (exif::Tag::OffsetTimeDigitized, b"+02:00"),
            (exif::Tag::DateTime, b"2026:06:01 00:00:00"),
        ]);
        let (date, offset, _) = read_capture_timestamp(Path::new("a.jpg"), Some(&tiff));
        assert_eq!(date.as_deref(), Some("2026/05/01 12:30:00"));
        assert_eq!(offset, Some(7200));

        // Zeroed DateTimeOriginal is skipped in favor of DateTimeDigitized + OffsetTimeOriginal.
        let tiff_zero = make_tiff(&[
            (exif::Tag::DateTimeOriginal, b"0000:00:00 00:00:00"),
            (exif::Tag::DateTimeDigitized, b"2025:11:09 18:45:10"),
            (exif::Tag::OffsetTimeOriginal, b"-05:00"),
        ]);
        let (date, offset, _) = read_capture_timestamp(Path::new("a.jpg"), Some(&tiff_zero));
        assert_eq!(date.as_deref(), Some("2025/11/09 18:45:10"));
        assert_eq!(offset, Some(-18000));

        // ISO-8601 date with T separator and inline offset.
        assert_eq!(
            normalize_exif_date("2026-05-01T12:30:00.250+02:00"),
            ("2026/05/01 12:30:00".to_string(), Some(7200))
        );
    }
}

use crate::core::canvas::ViewTransform;
use crate::core::thumbnails::{bake_orientation_in_small_bgra, DecodedThumbnail};
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use windows::Win32::Foundation::{GENERIC_READ, RPC_E_CHANGED_MODE};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppBGRA, IWICBitmapSource, IWICImagingFactory,
    IWICMetadataQueryReader, WICBitmapDitherTypeNone, WICBitmapInterpolationModeLinear,
    WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Variant::{VT_I2, VT_I4, VT_UI1, VT_UI2, VT_UI4};
use windows::core::{w, Interface, PCWSTR};

thread_local! {
    static COM_INIT_DONE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Ensures COM is initialized on the calling thread. Accepts `S_OK`, `S_FALSE`, and
/// `RPC_E_CHANGED_MODE` (when the thread already initialized STA, e.g. UI or test threads).
pub fn ensure_com_initialized() {
    COM_INIT_DONE.with(|done| {
        if done.get() {
            return;
        }
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr.is_ok() || hr == RPC_E_CHANGED_MODE {
            done.set(true);
        }
    });
}

fn create_wic_factory() -> windows::core::Result<IWICImagingFactory> {
    ensure_com_initialized();
    unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }
}

fn to_wide_null(path: &Path) -> Vec<u16> {
    path.as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn query_orientation_from_reader(reader: &IWICMetadataQueryReader) -> Option<u16> {
    let queries = [
        w!("/app1/ifd/{ushort=274}"),
        w!("/ifd/{ushort=274}"),
        w!("/xmp/tiff:Orientation"),
    ];
    for q in queries {
        let mut val = PROPVARIANT::default();
        if unsafe { reader.GetMetadataByName(q, &mut val) }.is_ok() {
            let orient = propvariant_to_u16(&val);
            if let Some(o) = orient
                && (1..=8).contains(&o)
            {
                return Some(o);
            }
        }
    }
    None
}

fn propvariant_to_u16(pv: &PROPVARIANT) -> Option<u16> {
    unsafe {
        let raw = &pv.Anonymous.Anonymous;
        let vt = raw.vt;
        if vt == VT_UI2 {
            Some(raw.Anonymous.uiVal)
        } else if vt == VT_UI1 {
            Some(u16::from(raw.Anonymous.bVal))
        } else if vt == VT_UI4 {
            Some(raw.Anonymous.ulVal as u16)
        } else if vt == VT_I2 {
            let v = raw.Anonymous.iVal;
            (v > 0).then_some(v as u16)
        } else if vt == VT_I4 {
            let v = raw.Anonymous.lVal;
            (v > 0).then_some(v as u16)
        } else {
            None
        }
    }
}

fn premultiply_bgra8_in_place(bgra: &mut [u8]) -> bool {
    let mut has_alpha = false;
    for px in bgra.chunks_exact_mut(4) {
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
}

/// Decodes a thumbnail using Windows Imaging Component (WIC), leveraging native 1/8 DCT scaling
/// for JPEGs and system codecs for PNG/WebP/BMP/TIFF/ICO/HEIC/HEIF/AVIF/JXR.
pub fn decode_wic_thumbnail(
    path: &Path,
    max_dim: u32,
    exif_orient_override: Option<u16>,
) -> Option<DecodedThumbnail> {
    if max_dim == 0 {
        return None;
    }
    let factory = create_wic_factory().ok()?;
    let wide = to_wide_null(path);

    unsafe {
        let decoder = factory
            .CreateDecoderFromFilename(
                PCWSTR(wide.as_ptr()),
                None,
                GENERIC_READ,
                WICDecodeMetadataCacheOnDemand,
            )
            .ok()?;
        let frame = decoder.GetFrame(0).ok()?;

        let mut w = 0u32;
        let mut h = 0u32;
        frame.GetSize(&mut w, &mut h).ok()?;
        if w == 0 || h == 0 {
            return None;
        }

        let orient_u16 = exif_orient_override.unwrap_or_else(|| {
            frame
                .GetMetadataQueryReader()
                .ok()
                .and_then(|r| query_orientation_from_reader(&r))
                .unwrap_or(1)
        });

        let scale = (f64::from(max_dim) / f64::from(w))
            .min(f64::from(max_dim) / f64::from(h))
            .min(1.0);
        let mid_w = ((f64::from(w) * scale).round() as u32).clamp(1, max_dim);
        let mid_h = ((f64::from(h) * scale).round() as u32).clamp(1, max_dim);

        let frame_src: IWICBitmapSource = frame.cast().ok()?;
        let src_to_convert: IWICBitmapSource = if mid_w < w || mid_h < h {
            let scaler = factory.CreateBitmapScaler().ok()?;
            scaler
                .Initialize(&frame_src, mid_w, mid_h, WICBitmapInterpolationModeLinear)
                .ok()?;
            scaler.cast().ok()?
        } else {
            frame_src
        };

        let converter = factory.CreateFormatConverter().ok()?;
        converter
            .Initialize(
                &src_to_convert,
                &GUID_WICPixelFormat32bppBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .ok()?;

        let stride = mid_w * 4;
        let mut small = vec![0u8; (stride as usize) * (mid_h as usize)];
        converter.CopyPixels(std::ptr::null(), stride, &mut small).ok()?;

        let has_alpha = premultiply_bgra8_in_place(&mut small);
        let (out_w, out_h, thumb_bgra) =
            bake_orientation_in_small_bgra(mid_w, mid_h, &small, ViewTransform::from_exif(orient_u16));

        Some(DecodedThumbnail {
            path: path.to_path_buf(),
            width: out_w,
            height: out_h,
            bgra: thumb_bgra,
            has_alpha,
        })
    }
}

pub struct WicFullImage {
    pub width: u32,
    pub height: u32,
    pub bgra_straight: Vec<u8>,
    pub has_alpha: bool,
    pub orientation: u16,
}

fn friendly_wic_error(path: &Path, err: &windows::core::Error) -> String {
    let is_heif_or_avif = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| {
            matches!(
                e.to_ascii_lowercase().as_str(),
                "heic" | "heif" | "hif" | "avif"
            )
        });
    if is_heif_or_avif {
        "Cannot decode HEIC/AVIF — install Microsoft HEIF / AV1 Video Extensions from Microsoft Store"
            .to_string()
    } else {
        format!("WIC decode failed for {}: {err}", path.display())
    }
}

/// Decodes a full-resolution image via Windows Imaging Component (used for HEIC/HEIF/AVIF/JXR
/// and as a fallback when built-in decoders cannot identify a format).
pub fn decode_wic_full(path: &Path) -> Result<WicFullImage, String> {
    let factory = create_wic_factory().map_err(|e| friendly_wic_error(path, &e))?;
    let wide = to_wide_null(path);

    unsafe {
        let decoder = factory
            .CreateDecoderFromFilename(
                PCWSTR(wide.as_ptr()),
                None,
                GENERIC_READ,
                WICDecodeMetadataCacheOnDemand,
            )
            .map_err(|e| friendly_wic_error(path, &e))?;
        let frame = decoder
            .GetFrame(0)
            .map_err(|e| friendly_wic_error(path, &e))?;

        let mut w = 0u32;
        let mut h = 0u32;
        frame
            .GetSize(&mut w, &mut h)
            .map_err(|e| friendly_wic_error(path, &e))?;
        if w == 0 || h == 0 {
            return Err("Image has zero dimensions".to_string());
        }

        let orientation = frame
            .GetMetadataQueryReader()
            .ok()
            .and_then(|r| query_orientation_from_reader(&r))
            .unwrap_or(1);

        let frame_src: IWICBitmapSource = frame
            .cast()
            .map_err(|e| friendly_wic_error(path, &e))?;
        let converter = factory
            .CreateFormatConverter()
            .map_err(|e| friendly_wic_error(path, &e))?;
        converter
            .Initialize(
                &frame_src,
                &GUID_WICPixelFormat32bppBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .map_err(|e| friendly_wic_error(path, &e))?;

        let stride = w.checked_mul(4).ok_or_else(|| "Image stride overflow".to_string())?;
        let total = (stride as usize)
            .checked_mul(h as usize)
            .ok_or_else(|| "Image buffer overflow".to_string())?;
        let mut bgra_straight = vec![0u8; total];
        converter
            .CopyPixels(std::ptr::null(), stride, &mut bgra_straight)
            .map_err(|e| friendly_wic_error(path, &e))?;

        let has_alpha = bgra_straight.chunks_exact(4).any(|px| px[3] != 255);

        Ok(WicFullImage {
            width: w,
            height: h,
            bgra_straight,
            has_alpha,
            orientation,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_wic_thumbnail_and_full_on_real_jpeg() {
        let p = Path::new("test_assets/DSC05828.JPG");
        if !p.exists() {
            return;
        }
        let thumb = decode_wic_thumbnail(p, 128, None).expect("WIC thumbnail should succeed");
        assert!(thumb.width > 0 && thumb.width <= 128);
        assert!(thumb.height > 0 && thumb.height <= 128);
        assert_eq!(thumb.bgra.len(), (thumb.width * thumb.height * 4) as usize);

        let full = decode_wic_full(p).expect("WIC full decode should succeed");
        assert!(full.width > 100 && full.height > 100);
        assert_eq!(full.bgra_straight.len(), (full.width * full.height * 4) as usize);
    }
}

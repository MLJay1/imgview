use crate::core::canvas::ViewTransform;
use crate::core::decode::{premultiply_bgra8_in_place, MAX_GPU_TEXTURE_DIM};
use crate::core::thumbnails::{bake_orientation_in_small_bgra, DecodedThumbnail};
use std::cell::RefCell;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use windows::Win32::Foundation::{GENERIC_READ, RPC_E_CHANGED_MODE};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat24bppBGR, GUID_WICPixelFormat32bppBGRA,
    IWICBitmapSource, IWICBitmapSourceTransform, IWICImagingFactory, IWICMetadataQueryReader,
    WICBitmapDitherTypeNone, WICBitmapInterpolationModeLinear, WICBitmapPaletteTypeCustom,
    WICBitmapTransformRotate0, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::Variant::{VT_I2, VT_I4, VT_LPWSTR, VT_UI1, VT_UI2, VT_UI4};
use windows::core::{w, Interface, PCWSTR};

struct ComThreadState {
    initialized: bool,
    owns_com: bool,
    factory: Option<IWICImagingFactory>,
}

impl Drop for ComThreadState {
    fn drop(&mut self) {
        // Release COM objects BEFORE CoUninitialize!
        self.factory = None;
        if self.owns_com {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

thread_local! {
    static COM_STATE: RefCell<ComThreadState> = const {
        RefCell::new(ComThreadState {
            initialized: false,
            owns_com: false,
            factory: None,
        })
    };
}

/// Ensures COM is initialized on the calling thread and balances `CoUninitialize` on thread exit.
/// Accepts `S_OK`, `S_FALSE`, and `RPC_E_CHANGED_MODE` (when the thread already initialized STA).
pub fn ensure_com_initialized() {
    COM_STATE.with(|cell| {
        let mut st = cell.borrow_mut();
        if st.initialized {
            return;
        }
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr.is_ok() {
            st.initialized = true;
            st.owns_com = true;
        } else if hr == RPC_E_CHANGED_MODE {
            st.initialized = true;
            st.owns_com = false;
        }
    });
}

fn get_wic_factory() -> windows::core::Result<IWICImagingFactory> {
    ensure_com_initialized();
    COM_STATE.with(|cell| {
        let mut st = cell.borrow_mut();
        if let Some(ref f) = st.factory {
            return Ok(f.clone());
        }
        let f: IWICImagingFactory =
            unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)? };
        st.factory = Some(f.clone());
        Ok(f)
    })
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
            u16::try_from(raw.Anonymous.ulVal).ok()
        } else if vt == VT_I2 {
            u16::try_from(raw.Anonymous.iVal).ok()
        } else if vt == VT_I4 {
            u16::try_from(raw.Anonymous.lVal).ok()
        } else if vt == VT_LPWSTR {
            let pw = raw.Anonymous.pwszVal;
            if pw.is_null() {
                None
            } else {
                pw.to_string().ok()?.trim().parse::<u16>().ok()
            }
        } else {
            None
        }
    }
}

/// Decodes a thumbnail using Windows Imaging Component (WIC), leveraging native 1/8 DCT scaling
/// via `IWICBitmapSourceTransform` for JPEGs and system codecs for PNG/WebP/BMP/TIFF/ICO/HEIC/AVIF/JXR.
pub fn decode_wic_thumbnail(
    path: &Path,
    max_dim: u32,
    exif_orient_override: Option<u16>,
) -> Option<DecodedThumbnail> {
    if max_dim == 0 {
        return None;
    }
    let factory = get_wic_factory().ok()?;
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

        // Fast path: if the codec supports native DCT scaling (e.g. JPEG 1/8 DCT), decode ONLY
        // the tiny DCT sub-block instead of decoding the full 24-60 MP image first!
        if (mid_w < w || mid_h < h)
            && let Ok(transform) = frame.cast::<IWICBitmapSourceTransform>()
        {
            let mut cw = mid_w;
            let mut ch = mid_h;
            if transform.GetClosestSize(&mut cw, &mut ch).is_ok()
                && cw > 0
                && ch > 0
                && cw < w
                && ch < h
            {
                let mut dst_fmt = GUID_WICPixelFormat32bppBGRA;
                if transform.GetClosestPixelFormat(&mut dst_fmt).is_ok()
                    && (dst_fmt == GUID_WICPixelFormat32bppBGRA
                        || dst_fmt == GUID_WICPixelFormat24bppBGR)
                {
                    let bpp = if dst_fmt == GUID_WICPixelFormat32bppBGRA {
                        4u32
                    } else {
                        3u32
                    };
                    if let Some(stride) = cw.checked_mul(bpp)
                        && let Some(total) = (stride as usize).checked_mul(ch as usize)
                    {
                        let mut raw = Vec::with_capacity(total);
                        let dst_slice = std::slice::from_raw_parts_mut(raw.as_mut_ptr(), total);
                        if transform
                            .CopyPixels(
                                std::ptr::null(),
                                cw,
                                ch,
                                &dst_fmt,
                                WICBitmapTransformRotate0,
                                stride,
                                dst_slice,
                            )
                            .is_ok()
                        {
                            raw.set_len(total);
                            let (tw, th, thumb_bgra) = if bpp == 4 {
                                crate::core::thumbnails::build_oriented_thumbnail(
                                    cw,
                                    ch,
                                    &raw,
                                    ViewTransform::from_exif(orient_u16),
                                    max_dim,
                                )
                            } else {
                                // Convert BGR24 -> BGRX32 then box-downscale tiny DCT frame.
                                let total32 = (cw as usize) * (ch as usize) * 4;
                                let mut bgra = Vec::with_capacity(total32);
                                let spare = bgra.spare_capacity_mut();
                                for (src, dst) in
                                    raw.chunks_exact(3).zip(spare.chunks_exact_mut(4))
                                {
                                    dst[0].write(src[0]);
                                    dst[1].write(src[1]);
                                    dst[2].write(src[2]);
                                    dst[3].write(255);
                                }
                                bgra.set_len(total32);
                                crate::core::thumbnails::build_oriented_thumbnail(
                                    cw,
                                    ch,
                                    &bgra,
                                    ViewTransform::from_exif(orient_u16),
                                    max_dim,
                                )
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
                }
            }
        }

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

        let stride = mid_w.checked_mul(4)?;
        let total = (stride as usize).checked_mul(mid_h as usize)?;
        let mut small = vec![0u8; total];
        converter
            .CopyPixels(std::ptr::null(), stride, &mut small)
            .ok()?;

        let has_alpha = premultiply_bgra8_in_place(&mut small);
        let (out_w, out_h, thumb_bgra) = bake_orientation_in_small_bgra(
            mid_w,
            mid_h,
            &small,
            ViewTransform::from_exif(orient_u16),
        );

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
    format!("WIC decode failed for {}: {err}", path.display())
}

/// Decodes a full-resolution image via Windows Imaging Component (used for JXR
/// and as a fallback when built-in decoders cannot identify a format).
pub fn decode_wic_full(path: &Path) -> Result<WicFullImage, String> {
    let factory = get_wic_factory().map_err(|e| friendly_wic_error(path, &e))?;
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

        // Scale down oversized frames inside WIC BEFORE allocating the full BGRA buffer!
        let (out_w, out_h, src_to_convert): (u32, u32, IWICBitmapSource) =
            if w > MAX_GPU_TEXTURE_DIM || h > MAX_GPU_TEXTURE_DIM {
                let scale = (f64::from(MAX_GPU_TEXTURE_DIM) / f64::from(w))
                    .min(f64::from(MAX_GPU_TEXTURE_DIM) / f64::from(h));
                let nw = ((f64::from(w) * scale).floor() as u32).clamp(1, MAX_GPU_TEXTURE_DIM);
                let nh = ((f64::from(h) * scale).floor() as u32).clamp(1, MAX_GPU_TEXTURE_DIM);
                let scaler = factory
                    .CreateBitmapScaler()
                    .map_err(|e| friendly_wic_error(path, &e))?;
                scaler
                    .Initialize(&frame_src, nw, nh, WICBitmapInterpolationModeLinear)
                    .map_err(|e| friendly_wic_error(path, &e))?;
                let scaled_src: IWICBitmapSource = scaler
                    .cast()
                    .map_err(|e| friendly_wic_error(path, &e))?;
                (nw, nh, scaled_src)
            } else {
                (w, h, frame_src)
            };

        let converter = factory
            .CreateFormatConverter()
            .map_err(|e| friendly_wic_error(path, &e))?;
        converter
            .Initialize(
                &src_to_convert,
                &GUID_WICPixelFormat32bppBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .map_err(|e| friendly_wic_error(path, &e))?;

        let stride = out_w
            .checked_mul(4)
            .ok_or_else(|| "Image stride overflow".to_string())?;
        let total = (stride as usize)
            .checked_mul(out_h as usize)
            .ok_or_else(|| "Image buffer overflow".to_string())?;
        let mut bgra_straight = vec![0u8; total];
        converter
            .CopyPixels(std::ptr::null(), stride, &mut bgra_straight)
            .map_err(|e| friendly_wic_error(path, &e))?;

        let has_alpha = bgra_straight.chunks_exact(4).any(|px| px[3] != 255);

        Ok(WicFullImage {
            width: out_w,
            height: out_h,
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

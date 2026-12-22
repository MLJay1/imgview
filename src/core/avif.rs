use rav1d::include::dav1d::data::Dav1dData;
use rav1d::include::dav1d::dav1d::{Dav1dContext, Dav1dSettings};
use rav1d::include::dav1d::headers::*;
use rav1d::include::dav1d::picture::Dav1dPicture;
use rav1d::src::lib::{
    dav1d_close, dav1d_data_create, dav1d_data_unref, dav1d_default_settings, dav1d_get_picture,
    dav1d_open, dav1d_picture_unref, dav1d_send_data,
};
use std::io::Cursor;
use std::mem::MaybeUninit;
use std::ptr::{self, NonNull};
use yuv::{YuvGrayImage, YuvPlanarImage, YuvRange, YuvStandardMatrix};

pub struct AvifDecoded {
    pub width: u32,
    pub height: u32,
    pub bgra_straight: Vec<u8>,
    pub has_alpha: bool,
}

struct Rav1dCtx {
    ctx: Option<Dav1dContext>,
    pic: Option<Dav1dPicture>,
}

impl Rav1dCtx {
    fn new(threads: usize) -> Result<Self, String> {
        unsafe {
            let mut settings = MaybeUninit::<Dav1dSettings>::uninit();
            dav1d_default_settings(NonNull::from(&mut settings).cast());
            let settings = settings.assume_init_mut();
            settings.n_threads = threads.clamp(1, 32) as _;
            settings.max_frame_delay = 1;
            settings.apply_grain = 1;

            let mut ctx = None;
            let res = dav1d_open(Some(NonNull::from(&mut ctx)), Some(NonNull::from(settings)));
            if res.0 != 0 {
                return Err(format!("rav1d open failed (code {})", res.0));
            }
            Ok(Self { ctx, pic: None })
        }
    }

    fn decode_item(&mut self, av1_data: &[u8]) -> Result<&Dav1dPicture, String> {
        let ctx = self.ctx.ok_or_else(|| "rav1d context closed".to_string())?;
        let pic = unsafe {
            let mut data = Dav1dData::default();
            let mut last_pic: Option<Dav1dPicture> = None;

            let send_res = (|| -> Result<(), String> {
                let buf = dav1d_data_create(Some(NonNull::from(&mut data)), av1_data.len());
                let Some(buf) = NonNull::new(buf) else {
                    return Err("AVIF decoder out of memory".to_string());
                };
                ptr::copy_nonoverlapping(av1_data.as_ptr(), buf.as_ptr(), av1_data.len());

                loop {
                    let res = dav1d_send_data(Some(ctx), Some(NonNull::from(&mut data)));
                    if res.0 == 0 {
                        return Ok(());
                    }
                    let mut pending = Dav1dPicture::default();
                    let drain_res = dav1d_get_picture(Some(ctx), Some(NonNull::from(&mut pending)));
                    if drain_res.0 != 0 {
                        dav1d_picture_unref(Some(NonNull::from(&mut pending)));
                        return Err(format!("AV1 send_data failed (code {})", res.0));
                    }
                    if let Some(mut prev) = last_pic.replace(pending) {
                        dav1d_picture_unref(Some(NonNull::from(&mut prev)));
                    }
                }
            })();

            dav1d_data_unref(Some(NonNull::from(&mut data)));
            if let Err(e) = send_res {
                if let Some(mut prev) = last_pic {
                    dav1d_picture_unref(Some(NonNull::from(&mut prev)));
                }
                return Err(e);
            }

            loop {
                let mut pic = Dav1dPicture::default();
                let res = dav1d_get_picture(Some(ctx), Some(NonNull::from(&mut pic)));
                if res.0 != 0 {
                    dav1d_picture_unref(Some(NonNull::from(&mut pic)));
                    if let Some(p) = last_pic {
                        break p;
                    }
                    return Err(format!("AV1 get_picture failed (code {})", res.0));
                }
                if let Some(mut prev) = last_pic.replace(pic) {
                    dav1d_picture_unref(Some(NonNull::from(&mut prev)));
                }
            }
        };

        if let Some(old) = &mut self.pic {
            unsafe { dav1d_picture_unref(Some(NonNull::from(old))) };
        }
        Ok(self.pic.insert(pic))
    }
}

impl Drop for Rav1dCtx {
    fn drop(&mut self) {
        if let Some(pic) = &mut self.pic {
            unsafe { dav1d_picture_unref(Some(NonNull::from(pic))) };
        }
        unsafe { dav1d_close(Some(NonNull::from(&mut self.ctx))) };
    }
}

fn pic_range(pic: &Dav1dPicture) -> YuvRange {
    let full = unsafe { pic.seq_hdr.is_some_and(|h| h.as_ref().color_range != 0) };
    if full {
        YuvRange::Full
    } else {
        YuvRange::Limited
    }
}

#[derive(Clone, Copy)]
enum MatrixKind {
    Identity,
    YCgCo,
    Standard(YuvStandardMatrix),
}

fn pic_matrix(pic: &Dav1dPicture) -> MatrixKind {
    let mtrx = unsafe { pic.seq_hdr.map(|h| h.as_ref().mtrx) };
    match mtrx {
        Some(DAV1D_MC_IDENTITY) => MatrixKind::Identity,
        Some(DAV1D_MC_SMPTE_YCGCO) => MatrixKind::YCgCo,
        Some(DAV1D_MC_BT709) => MatrixKind::Standard(YuvStandardMatrix::Bt709),
        Some(DAV1D_MC_FCC) => MatrixKind::Standard(YuvStandardMatrix::Fcc),
        Some(DAV1D_MC_SMPTE240) => MatrixKind::Standard(YuvStandardMatrix::Smpte240),
        Some(DAV1D_MC_BT2020_NCL | DAV1D_MC_BT2020_CL) => {
            MatrixKind::Standard(YuvStandardMatrix::Bt2020)
        }
        _ => MatrixKind::Standard(YuvStandardMatrix::Bt601),
    }
}

/// Extracts plane `plane_idx` as tightly-packed 8-bit rows (downshifting 10/12/16-bit samples cleanly).
fn extract_plane_u8(
    pic: &Dav1dPicture,
    plane_idx: usize,
) -> Result<(Vec<u8>, u32, u32, usize), String> {
    let ptr = pic.data[plane_idx].ok_or_else(|| "AVIF missing pixel plane".to_string())?;
    let (ss_hor, ss_ver) = match (plane_idx != 0, pic.p.layout) {
        (false, _) | (true, DAV1D_PIXEL_LAYOUT_I444) => (0u32, 0u32),
        (true, DAV1D_PIXEL_LAYOUT_I420) => (1, 1),
        (true, DAV1D_PIXEL_LAYOUT_I422) => (1, 0),
        (true, _) => return Err("AVIF unsupported pixel layout".to_string()),
    };
    let w = (pic.p.w as u32 + ss_hor) >> ss_hor;
    let h = (pic.p.h as u32 + ss_ver) >> ss_ver;
    let bpc = pic.p.bpc;
    let stride_bytes = pic.stride[usize::from(plane_idx != 0)];
    if stride_bytes <= 0 || w == 0 || h == 0 {
        return Err("AVIF invalid plane dimensions or stride".to_string());
    }
    let stride = stride_bytes as usize;

    if bpc <= 8 {
        let slice = unsafe {
            std::slice::from_raw_parts(ptr.as_ptr().cast::<u8>(), stride * (h as usize))
        };
        let mut packed = Vec::with_capacity((w as usize) * (h as usize));
        for row in 0..(h as usize) {
            let start = row * stride;
            packed.extend_from_slice(&slice[start..start + (w as usize)]);
        }
        Ok((packed, w, h, w as usize))
    } else {
        let shift = (bpc - 8).max(0) as u32;
        let max_val = (1u32 << bpc) - 1;
        let round = 1u32 << (shift.saturating_sub(1));
        let slice = unsafe {
            std::slice::from_raw_parts(ptr.as_ptr().cast::<u8>(), stride * (h as usize))
        };
        let mut packed = Vec::with_capacity((w as usize) * (h as usize));
        for row in 0..(h as usize) {
            let row_bytes = &slice[row * stride..row * stride + (w as usize) * 2];
            for px in row_bytes.chunks_exact(2) {
                let sample = u32::from(u16::from_ne_bytes([px[0], px[1]])).min(max_val);
                let v8 = ((sample + round) >> shift).min(255) as u8;
                packed.push(v8);
            }
        }
        Ok((packed, w, h, w as usize))
    }
}

#[inline]
fn limited_luma_to_full_u8(y: u8) -> u8 {
    let v = (i32::from(y) - 16) * 255 + 109;
    (v / 219).clamp(0, 255) as u8
}

/// Decodes an AVIF image into straight BGRA8 pixels using pure-Rust `avif-parse` + `rav1d` + `yuv`.
pub fn decode_avif_bytes(bytes: &[u8]) -> Result<AvifDecoded, String> {
    let mut avif = avif_parse::read_avif(&mut Cursor::new(bytes))
        .map_err(|e| format!("AVIF parse failed: {e}"))?;
    let threads = std::thread::available_parallelism()
        .map_or(4, |n| n.get())
        .min(16);
    let mut decoder = Rav1dCtx::new(threads)?;

    let primary_data = std::mem::take(&mut avif.primary_item);
    let pic = decoder.decode_item(&primary_data)?;
    drop(primary_data);

    let width = pic.p.w.max(0) as u32;
    let height = pic.p.h.max(0) as u32;
    if width == 0 || height == 0 {
        return Err("AVIF image has zero dimensions".to_string());
    }
    let layout = pic.p.layout;
    let range = pic_range(pic);
    let matrix = pic_matrix(pic);

    let bgra_len = (width as usize)
        .checked_mul(height as usize)
        .and_then(|p| p.checked_mul(4))
        .ok_or_else(|| "AVIF image dimensions overflow".to_string())?;
    let mut bgra = vec![255u8; bgra_len];
    let dst_stride = width * 4;

    if layout == DAV1D_PIXEL_LAYOUT_I400 {
        let (y_buf, _, _, y_stride) = extract_plane_u8(pic, 0)?;
        let gray = YuvGrayImage {
            y_plane: &y_buf,
            y_stride: y_stride as u32,
            width,
            height,
        };
        let std_mat = match matrix {
            MatrixKind::Standard(m) => m,
            _ => YuvStandardMatrix::Bt601,
        };
        yuv::yuv400_to_bgra(&gray, &mut bgra, dst_stride, range, std_mat)
            .map_err(|e| format!("AVIF mono conversion failed: {e:?}"))?;
    } else {
        let (y_buf, _, _, y_stride) = extract_plane_u8(pic, 0)?;
        let (u_buf, _, _, u_stride) = extract_plane_u8(pic, 1)?;
        let (v_buf, _, _, v_stride) = extract_plane_u8(pic, 2)?;
        let planar = YuvPlanarImage {
            y_plane: &y_buf,
            y_stride: y_stride as u32,
            u_plane: &u_buf,
            u_stride: u_stride as u32,
            v_plane: &v_buf,
            v_stride: v_stride as u32,
            width,
            height,
        };
        match (matrix, layout) {
            (MatrixKind::Identity, DAV1D_PIXEL_LAYOUT_I444) => {
                yuv::gbr_to_bgra(&planar, &mut bgra, dst_stride, range)
            }
            (MatrixKind::YCgCo, DAV1D_PIXEL_LAYOUT_I420) => {
                yuv::ycgco420_to_bgra(&planar, &mut bgra, dst_stride, range)
            }
            (MatrixKind::YCgCo, DAV1D_PIXEL_LAYOUT_I422) => {
                yuv::ycgco422_to_bgra(&planar, &mut bgra, dst_stride, range)
            }
            (MatrixKind::YCgCo, DAV1D_PIXEL_LAYOUT_I444) => {
                yuv::ycgco444_to_bgra(&planar, &mut bgra, dst_stride, range)
            }
            (MatrixKind::Standard(m), DAV1D_PIXEL_LAYOUT_I420) => {
                yuv::yuv420_to_bgra(&planar, &mut bgra, dst_stride, range, m)
            }
            (MatrixKind::Standard(m), DAV1D_PIXEL_LAYOUT_I422) => {
                yuv::yuv422_to_bgra(&planar, &mut bgra, dst_stride, range, m)
            }
            (MatrixKind::Standard(m), DAV1D_PIXEL_LAYOUT_I444) => {
                yuv::yuv444_to_bgra(&planar, &mut bgra, dst_stride, range, m)
            }
            _ => return Err("AVIF unsupported matrix/layout combination".to_string()),
        }
        .map_err(|e| format!("AVIF YUV->BGRA conversion failed: {e:?}"))?;
    }

    let mut has_alpha = false;
    if let Some(alpha_data) = avif.alpha_item.take() {
        let alpha_pic = decoder.decode_item(&alpha_data)?;
        let alpha_range = pic_range(alpha_pic);
        let (a_buf, aw, ah, _) = extract_plane_u8(alpha_pic, 0)?;
        if aw == width && ah == height {
            for (px, &a_raw) in bgra.chunks_exact_mut(4).zip(a_buf.iter()) {
                let a = if matches!(alpha_range, YuvRange::Limited) {
                    limited_luma_to_full_u8(a_raw)
                } else {
                    a_raw
                };
                if a != 255 {
                    has_alpha = true;
                }
                px[3] = a;
                if avif.premultiplied_alpha && a > 0 && a < 255 {
                    let a32 = u32::from(a);
                    px[0] = ((u32::from(px[0]) * 255 + a32 / 2) / a32).min(255) as u8;
                    px[1] = ((u32::from(px[1]) * 255 + a32 / 2) / a32).min(255) as u8;
                    px[2] = ((u32::from(px[2]) * 255 + a32 / 2) / a32).min(255) as u8;
                }
            }
        }
    }

    Ok(AvifDecoded {
        width,
        height,
        bgra_straight: bgra,
        has_alpha,
    })
}

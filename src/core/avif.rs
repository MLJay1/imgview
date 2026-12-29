use crate::core::canvas::ViewTransform;
use crate::core::cr3::next_isom_box;
use rav1d::include::dav1d::data::Dav1dData;
use rav1d::include::dav1d::dav1d::{Dav1dContext, Dav1dSettings};
use rav1d::include::dav1d::headers::*;
use rav1d::include::dav1d::picture::Dav1dPicture;
use rav1d::src::lib::{
    dav1d_close, dav1d_data_create, dav1d_data_unref, dav1d_default_settings, dav1d_get_picture,
    dav1d_open, dav1d_picture_unref, dav1d_send_data,
};
use std::borrow::Cow;
use std::io::Cursor;
use std::mem::MaybeUninit;
use std::ptr::{self, NonNull};
use yuv::{YuvGrayImage, YuvPlanarImage, YuvRange, YuvStandardMatrix};

pub struct AvifDecoded {
    pub width: u32,
    pub height: u32,
    pub bgra_straight: Vec<u8>,
    pub has_alpha: bool,
    pub icc_profile: Option<Vec<u8>>,
    pub orientation: ViewTransform,
}

#[derive(Default)]
struct AvifContainerMeta {
    icc_profile: Option<Vec<u8>>,
    /// Matrix coefficients and range; they take precedence over those in the image data.
    color: Option<(u16, YuvRange)>,
    orientation: ViewTransform,
}

/// Parses primary-item `colr` (ICC profile or colour description), `irot` (rotation), and `imir` (mirror) properties
/// from the AVIF ISOBMFF `meta -> pitm / iprp -> ipco + ipma` structure.
fn parse_avif_container_meta(bytes: &[u8]) -> AvifContainerMeta {
    let mut meta_payload = None;
    let mut pos = 0usize;
    while let Some(bx) = next_isom_box(bytes, pos, bytes.len()) {
        let payload = &bytes[bx.payload_start..bx.end];
        if &bx.typ == b"meta" && payload.len() >= 4 {
            // `meta` is a FullBox: 4-byte version+flags followed by child boxes.
            meta_payload = Some(&payload[4..]);
            break;
        }
        if bx.end <= pos {
            break;
        }
        pos = bx.end;
    }
    let Some(meta_children) = meta_payload else {
        return AvifContainerMeta::default();
    };

    let mut primary_id: Option<u32> = None;
    let mut iprp_payload: Option<&[u8]> = None;
    let mut mpos = 0usize;
    while let Some(bx) = next_isom_box(meta_children, mpos, meta_children.len()) {
        let payload = &meta_children[bx.payload_start..bx.end];
        if &bx.typ == b"pitm" && payload.len() >= 6 {
            let version = payload[0];
            primary_id = if version == 0 {
                Some(u32::from(u16::from_be_bytes([payload[4], payload[5]])))
            } else if payload.len() >= 8 {
                Some(u32::from_be_bytes([
                    payload[4],
                    payload[5],
                    payload[6],
                    payload[7],
                ]))
            } else {
                None
            };
        } else if &bx.typ == b"iprp" {
            iprp_payload = Some(payload);
        }
        if bx.end <= mpos {
            break;
        }
        mpos = bx.end;
    }

    let Some(iprp) = iprp_payload else {
        return AvifContainerMeta::default();
    };

    let mut properties: Vec<([u8; 4], &[u8])> = Vec::new();
    let mut primary_prop_indices: Vec<usize> = Vec::new();
    let mut ipos = 0usize;
    while let Some(bx) = next_isom_box(iprp, ipos, iprp.len()) {
        let p = &iprp[bx.payload_start..bx.end];
        if &bx.typ == b"ipco" {
            let mut cpos = 0usize;
            while let Some(prop) = next_isom_box(p, cpos, p.len()) {
                properties.push((prop.typ, &p[prop.payload_start..prop.end]));
                if prop.end <= cpos {
                    break;
                }
                cpos = prop.end;
            }
        } else if &bx.typ == b"ipma" && p.len() >= 8 {
            let version = p[0];
            let flags = u32::from_be_bytes([0, p[1], p[2], p[3]]);
            let entry_count = u32::from_be_bytes([p[4], p[5], p[6], p[7]]) as usize;
            let mut off = 8usize;
            let want_id = primary_id.unwrap_or(1);
            for _ in 0..entry_count {
                let item_id = if version < 1 {
                    if off + 2 > p.len() {
                        break;
                    }
                    let id = u32::from(u16::from_be_bytes([p[off], p[off + 1]]));
                    off += 2;
                    id
                } else {
                    if off + 4 > p.len() {
                        break;
                    }
                    let id = u32::from_be_bytes([p[off], p[off + 1], p[off + 2], p[off + 3]]);
                    off += 4;
                    id
                };
                if off >= p.len() {
                    break;
                }
                let assoc_count = p[off] as usize;
                off += 1;
                for _ in 0..assoc_count {
                    let prop_idx = if (flags & 1) != 0 {
                        if off + 2 > p.len() {
                            break;
                        }
                        let raw = u16::from_be_bytes([p[off], p[off + 1]]);
                        off += 2;
                        (raw & 0x7FFF) as usize
                    } else {
                        if off >= p.len() {
                            break;
                        }
                        let raw = p[off];
                        off += 1;
                        (raw & 0x7F) as usize
                    };
                    if item_id == want_id && prop_idx > 0 {
                        primary_prop_indices.push(prop_idx - 1);
                    }
                }
            }
        }
        if bx.end <= ipos {
            break;
        }
        ipos = bx.end;
    }

    let mut out = AvifContainerMeta::default();
    for idx in primary_prop_indices {
        let Some(&(typ, payload)) = properties.get(idx) else {
            continue;
        };
        match &typ {
            b"colr"
                if (payload.starts_with(b"prof") || payload.starts_with(b"rICC"))
                    && payload.len() > 4
                    && out.icc_profile.is_none() =>
            {
                out.icc_profile = Some(payload[4..].to_vec());
            }
            b"colr" if payload.starts_with(b"nclx") && payload.len() >= 11 && out.color.is_none() => {
                let full = payload[10] & 0x80 != 0;
                let range = if full { YuvRange::Full } else { YuvRange::Limited };
                out.color = Some((u16::from_be_bytes([payload[8], payload[9]]), range));
            }
            b"irot" if !payload.is_empty() => {
                // ISO/IEC 23008-12: angle * 90 degrees counter-clockwise.
                match payload[0] & 0x03 {
                    1 => out.orientation = out.orientation.then(ViewTransform::ROTATE_CCW),
                    2 => {
                        out.orientation = out
                            .orientation
                            .then(ViewTransform::ROTATE_CW)
                            .then(ViewTransform::ROTATE_CW);
                    }
                    3 => out.orientation = out.orientation.then(ViewTransform::ROTATE_CW),
                    _ => {}
                }
            }
            b"imir" if !payload.is_empty() => {
                // ISO/IEC 23008-12: axis == 0 -> top-to-bottom (FLIP_V), axis == 1 -> left-to-right (FLIP_H).
                match payload[0] & 0x01 {
                    0 => out.orientation = out.orientation.then(ViewTransform::FLIP_V),
                    1 => out.orientation = out.orientation.then(ViewTransform::FLIP_H),
                    _ => {}
                }
            }
            _ => {}
        }
    }
    out
}

/// Maximum decoded pixel count (256 Mi px = 16384 × 16384), matching the other decoders.
const MAX_AVIF_PIXELS: u64 = 256 * 1024 * 1024;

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
            settings.frame_size_limit = MAX_AVIF_PIXELS as u32;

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

fn pic_matrix(pic: &Dav1dPicture, described: Option<u16>) -> MatrixKind {
    let coded = || unsafe { pic.seq_hdr.map(|h| h.as_ref().mtrx) };
    match described.map(Into::into).filter(|&m| m != DAV1D_MC_UNKNOWN).or_else(coded) {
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

/// Extracts plane `plane_idx` as 8-bit rows — zero-copy borrowing directly from `Dav1dPicture`
/// for 8-bit images (eliminating 3 full-plane heap allocations & copies!), or packing/downshifting
/// 10/12/16-bit samples cleanly.
fn extract_plane_u8<'a>(
    pic: &'a Dav1dPicture,
    plane_idx: usize,
) -> Result<(Cow<'a, [u8]>, u32, u32, usize), String> {
    let ptr = pic.data[plane_idx].ok_or_else(|| "AVIF missing pixel plane".to_string())?;
    let (ss_hor, ss_ver) = match (plane_idx != 0, pic.p.layout) {
        (false, _) | (true, DAV1D_PIXEL_LAYOUT_I444) => (0u32, 0u32),
        (true, DAV1D_PIXEL_LAYOUT_I420) => (1, 1),
        (true, DAV1D_PIXEL_LAYOUT_I422) => (1, 0),
        (true, _) => return Err("AVIF unsupported pixel layout".to_string()),
    };
    if pic.p.w <= 0 || pic.p.h <= 0 {
        return Err("AVIF invalid plane dimensions".to_string());
    }
    let w = (pic.p.w as u32 + ss_hor) >> ss_hor;
    let h = (pic.p.h as u32 + ss_ver) >> ss_ver;
    let bpc = pic.p.bpc;
    let stride_bytes = pic.stride[usize::from(plane_idx != 0)];
    if stride_bytes <= 0 || w == 0 || h == 0 || !(8..=16).contains(&bpc) {
        return Err("AVIF invalid plane dimensions, bit depth, or stride".to_string());
    }
    let stride = stride_bytes as usize;
    let row_bytes = (w as usize)
        .checked_mul(if bpc <= 8 { 1 } else { 2 })
        .ok_or_else(|| "AVIF row size overflow".to_string())?;
    if stride < row_bytes {
        return Err("AVIF plane stride smaller than row width".to_string());
    }
    let total_src = stride
        .checked_mul(h as usize)
        .ok_or_else(|| "AVIF plane buffer overflow".to_string())?;

    let slice = unsafe { std::slice::from_raw_parts(ptr.as_ptr().cast::<u8>(), total_src) };
    if bpc <= 8 {
        // Zero-copy borrow with native dav1d stride!
        Ok((Cow::Borrowed(slice), w, h, stride))
    } else {
        let total_dst = (w as usize)
            .checked_mul(h as usize)
            .ok_or_else(|| "AVIF output buffer overflow".to_string())?;
        let shift = (bpc - 8) as u32;
        let max_val = (1u32 << bpc) - 1;
        let round = 1u32 << (shift.saturating_sub(1));
        let mut packed = Vec::with_capacity(total_dst);
        for row in 0..(h as usize) {
            let start = row * stride;
            let row_slice = &slice[start..start + row_bytes];
            for px in row_slice.chunks_exact(2) {
                let sample = u32::from(u16::from_ne_bytes([px[0], px[1]])).min(max_val);
                let v8 = ((sample + round) >> shift).min(255) as u8;
                packed.push(v8);
            }
        }
        Ok((Cow::Owned(packed), w, h, w as usize))
    }
}

#[inline]
fn limited_luma_to_full_u8(y: u8) -> u8 {
    let v = (i32::from(y) - 16) * 255 + 109;
    (v / 219).clamp(0, 255) as u8
}

/// Decodes an AVIF image into straight BGRA8 pixels using pure-Rust `avif-parse` + `rav1d` + `yuv`,
/// preserving container ICC profiles and `irot`/`imir` orientation transforms.
pub fn decode_avif_bytes(bytes: &[u8]) -> Result<AvifDecoded, String> {
    let container_meta = parse_avif_container_meta(bytes);
    let mut avif = avif_parse::read_avif(&mut Cursor::new(bytes))
        .map_err(|e| format!("AVIF parse failed: {e}"))?;
    if let Ok(meta) = avif.primary_item_metadata()
        && u64::from(meta.max_frame_width.get())
            .saturating_mul(u64::from(meta.max_frame_height.get()))
            > MAX_AVIF_PIXELS
    {
        return Err("AVIF dimensions exceed safe memory limit".to_string());
    }
    if let Ok(Some(meta)) = avif.alpha_item_metadata()
        && u64::from(meta.max_frame_width.get())
            .saturating_mul(u64::from(meta.max_frame_height.get()))
            > MAX_AVIF_PIXELS
    {
        return Err("AVIF alpha dimensions exceed safe memory limit".to_string());
    }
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
    if u64::from(width).saturating_mul(u64::from(height)) > MAX_AVIF_PIXELS {
        return Err("AVIF dimensions exceed safe memory limit".to_string());
    }
    let layout = pic.p.layout;
    let described = container_meta.color;
    let range = described.map_or_else(|| pic_range(pic), |(_, range)| range);
    let matrix = pic_matrix(pic, described.map(|(matrix, _)| matrix));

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
        let (a_buf, aw, ah, a_stride) = extract_plane_u8(alpha_pic, 0)?;
        if aw == width && ah == height {
            let row_px = width as usize;
            for y in 0..(height as usize) {
                let a_row = &a_buf[y * a_stride..y * a_stride + row_px];
                let dst_row = &mut bgra[y * row_px * 4..(y + 1) * row_px * 4];
                for (px, &a_raw) in dst_row.chunks_exact_mut(4).zip(a_row.iter()) {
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
    }

    Ok(AvifDecoded {
        width,
        height,
        bgra_straight: bgra,
        has_alpha,
        icc_profile: container_meta.icc_profile,
        orientation: container_meta.orientation,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_described_by_the_container_are_used() {
        let bx = |typ: &[u8], payload: &[u8]| {
            [&(payload.len() as u32 + 8).to_be_bytes(), typ, payload].concat()
        };
        let nclx = bx(b"colr", b"nclx\x00\x01\x00\x0d\x00\x01\x80");
        let icc = bx(b"colr", b"profICC");
        let properties = bx(b"ipco", &[icc, nclx].concat());
        // Item 1 has both properties.
        let owners = bx(b"ipma", &[0, 0, 0, 0, 0, 0, 0, 1, 0, 1, 2, 1, 2]);
        let iprp = bx(b"iprp", &[properties, owners].concat());
        let file = bx(b"meta", &[vec![0; 4], iprp].concat());
        let meta = parse_avif_container_meta(&file);
        assert_eq!(meta.icc_profile.as_deref(), Some(&b"ICC"[..]));
        assert!(matches!(meta.color, Some((1, YuvRange::Full))));
    }
}

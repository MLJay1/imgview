//! Pure-Rust Adobe Photoshop (`.psd` / `.psb`) merged-composite image decoder.
//!
//! Decodes the flattened compatibility composite stored in Section 5 of the Adobe
//! Photoshop File Formats Specification (Raw & PackBits RLE compression, 8-bit and
//! 16-bit depth, Grayscale, Indexed, RGB/RGBA, and CMYK), and extracts embedded
//! ICC profiles (Image Resource ID `0x040F` / 1039) and EXIF metadata (`0x0422` / 1058).

/// Decoded Photoshop composite image in straight BGRA8 layout.
pub struct PsdDecoded {
    pub width: u32,
    pub height: u32,
    pub bgra_straight: Vec<u8>,
    pub has_alpha: bool,
    pub icc_profile: Option<Vec<u8>>,
    pub exif_tiff: Option<Vec<u8>>,
}

/// Returns `true` if `bytes` begins with the Adobe Photoshop `"8BPS"` signature
/// (version 1 = PSD or version 2 = PSB).
pub fn is_psd_magic(bytes: &[u8]) -> bool {
    bytes.len() >= 26
        && &bytes[0..4] == b"8BPS"
        && matches!(u16::from_be_bytes([bytes[4], bytes[5]]), 1 | 2)
}

#[inline]
fn read_be_u16(bytes: &[u8], pos: &mut usize) -> Result<u16, String> {
    let end = pos
        .checked_add(2)
        .filter(|&e| e <= bytes.len())
        .ok_or_else(|| "Unexpected EOF in PSD header".to_string())?;
    let val = u16::from_be_bytes([bytes[*pos], bytes[*pos + 1]]);
    *pos = end;
    Ok(val)
}

#[inline]
fn read_be_u32(bytes: &[u8], pos: &mut usize) -> Result<u32, String> {
    let end = pos
        .checked_add(4)
        .filter(|&e| e <= bytes.len())
        .ok_or_else(|| "Unexpected EOF in PSD header".to_string())?;
    let val = u32::from_be_bytes([
        bytes[*pos],
        bytes[*pos + 1],
        bytes[*pos + 2],
        bytes[*pos + 3],
    ]);
    *pos = end;
    Ok(val)
}

#[inline]
fn read_be_u64(bytes: &[u8], pos: &mut usize) -> Result<u64, String> {
    let end = pos
        .checked_add(8)
        .filter(|&e| e <= bytes.len())
        .ok_or_else(|| "Unexpected EOF in PSB header".to_string())?;
    let val = u64::from_be_bytes([
        bytes[*pos],
        bytes[*pos + 1],
        bytes[*pos + 2],
        bytes[*pos + 3],
        bytes[*pos + 4],
        bytes[*pos + 5],
        bytes[*pos + 6],
        bytes[*pos + 7],
    ]);
    *pos = end;
    Ok(val)
}

fn decode_packbits_row(src: &[u8], dst: &mut [u8]) -> Result<(), String> {
    let mut si = 0usize;
    let mut di = 0usize;
    while di < dst.len() {
        if si >= src.len() {
            return Err("Truncated PSD PackBits scanline".to_string());
        }
        let header = src[si] as i8;
        si += 1;
        if header >= 0 {
            let count = (header as usize) + 1;
            if si + count > src.len() || di + count > dst.len() {
                return Err("Corrupt PSD PackBits literal run".to_string());
            }
            dst[di..di + count].copy_from_slice(&src[si..si + count]);
            si += count;
            di += count;
        } else if header != -128 {
            let count = (1 - i32::from(header)) as usize;
            if si >= src.len() || di + count > dst.len() {
                return Err("Corrupt PSD PackBits repeat run".to_string());
            }
            let val = src[si];
            si += 1;
            dst[di..di + count].fill(val);
            di += count;
        }
    }
    Ok(())
}

struct PsdResources {
    icc: Option<Vec<u8>>,
    exif: Option<Vec<u8>>,
    /// True if Photoshop saved explicit user alpha/selection/spot channel metadata (IDs 1006/1053/1077).
    has_saved_alpha_meta: bool,
}

/// Parses Image Resource Blocks (`8BIM`) to extract ICC profile (ID 1039), EXIF (ID 1058),
/// and whether Photoshop recorded saved selection/spot alpha channel metadata.
fn parse_image_resources(section: &[u8]) -> PsdResources {
    let mut out = PsdResources {
        icc: None,
        exif: None,
        has_saved_alpha_meta: false,
    };
    let mut pos = 0usize;
    while pos + 12 <= section.len() {
        if &section[pos..pos + 4] != b"8BIM" {
            break;
        }
        pos += 4;
        let id = u16::from_be_bytes([section[pos], section[pos + 1]]);
        pos += 2;
        if pos >= section.len() {
            break;
        }
        // Pascal string padded to even total length (1 + name_len rounded up to even).
        let name_len = section[pos] as usize;
        let pascal_len = (1 + name_len + 1) & !1;
        pos = match pos.checked_add(pascal_len) {
            Some(p) if p + 4 <= section.len() => p,
            _ => break,
        };
        let data_len = u32::from_be_bytes([
            section[pos],
            section[pos + 1],
            section[pos + 2],
            section[pos + 3],
        ]) as usize;
        pos += 4;
        let Some(data_end) = pos.checked_add(data_len).filter(|&e| e <= section.len()) else {
            break;
        };
        match id {
            1039 if out.icc.is_none() => out.icc = Some(section[pos..data_end].to_vec()),
            1058 if out.exif.is_none() => out.exif = Some(section[pos..data_end].to_vec()),
            1006 | 1053 | 1077 if data_len > 0 => out.has_saved_alpha_meta = true,
            _ => {}
        }
        pos = data_end + (data_len & 1);
    }
    out
}

/// Extracts Section 4's signed `layer_count` (`i16`). Per the PSD spec, a negative value means
/// the first extra channel in Section 5 is merged transparency matted against white.
fn parse_section4_layer_count(section4: &[u8], is_psb: bool) -> Option<i16> {
    let mut pos = 0usize;
    let layer_info_len = if is_psb {
        usize::try_from(read_be_u64(section4, &mut pos).ok()?).ok()?
    } else {
        read_be_u32(section4, &mut pos).ok()? as usize
    };
    if layer_info_len >= 2 {
        return Some(read_be_u16(section4, &mut pos).ok()? as i16);
    }
    // 16-bit/32-bit PSDs store layer records in `Lr16`/`Lr32` Additional Layer Info blocks
    // after the global layer mask section when the primary layer info length is 0.
    pos = pos.checked_add(layer_info_len)?;
    if pos + 4 > section4.len() {
        return None;
    }
    let global_mask_len = read_be_u32(section4, &mut pos).ok()? as usize;
    pos = pos.checked_add(global_mask_len)?;
    while pos + 12 <= section4.len() {
        let sig = &section4[pos..pos + 4];
        if sig != b"8BIM" && sig != b"8B64" {
            break;
        }
        let key = &section4[pos + 4..pos + 8];
        pos += 8;
        let is_len64 = is_psb
            && matches!(
                key,
                b"LMsk"
                    | b"Lr16"
                    | b"Lr32"
                    | b"Layr"
                    | b"Mt16"
                    | b"Mt32"
                    | b"Mtrn"
                    | b"Alph"
                    | b"FMsk"
                    | b"lnk2"
                    | b"FEid"
                    | b"FXid"
                    | b"PxSD"
                    | b"cinf"
                    | b"PxSc"
            );
        let data_len = if is_len64 {
            usize::try_from(read_be_u64(section4, &mut pos).ok()?).ok()?
        } else {
            read_be_u32(section4, &mut pos).ok()? as usize
        };
        let data_end = pos.checked_add(data_len).filter(|&e| e <= section4.len())?;
        if (key == b"Lr16" || key == b"Lr32") && data_len >= 2 {
            return Some(i16::from_be_bytes([section4[pos], section4[pos + 1]]));
        }
        // Additional layer info payloads are padded to an even (or 4-byte) boundary.
        pos = data_end + (data_len & 1);
    }
    None
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PsdAlphaMode {
    None,
    /// Merged composite alpha from Photoshop (`layer_count < 0`), matted against white.
    MergedWhiteMatted,
    /// Straight alpha from a layerless writer (empty Section 4, single extra channel, no saved-alpha resources).
    Straight,
}

#[inline]
fn unmatte_white_u8(v: u8, a: u8) -> u8 {
    if a == 255 {
        v
    } else if a == 0 {
        0
    } else {
        let bg = 255 - u32::from(a);
        let v32 = u32::from(v);
        if v32 <= bg {
            0
        } else {
            (((v32 - bg) * 255 + u32::from(a) / 2) / u32::from(a)).min(255) as u8
        }
    }
}

/// Interleaves planar channel bytes (stride `sample_stride` = 1 for 8-bit, 2 for 16-bit BE high byte)
/// directly into straight BGRA8, un-matting white-matted merged transparency when `alpha_mode` requires it.
fn interleave_psd_planes_to_bgra(
    planes: &[&[u8]],
    sample_stride: usize,
    pixel_count: usize,
    color_mode: u16,
    color_mode_data: &[u8],
    alpha_mode: PsdAlphaMode,
) -> Result<(Vec<u8>, bool), String> {
    let bgra_len = pixel_count
        .checked_mul(4)
        .ok_or_else(|| "PSD BGRA buffer overflow".to_string())?;
    let mut bgra = vec![255u8; bgra_len];
    let mut has_alpha = false;
    let unmatte = alpha_mode == PsdAlphaMode::MergedWhiteMatted;

    #[inline(always)]
    fn sample(plane: &[u8], i: usize, stride: usize) -> u8 {
        plane[i * stride]
    }

    match color_mode {
        1 => {
            let p0 = planes[0];
            let pa = (alpha_mode != PsdAlphaMode::None).then(|| planes[1]);
            for i in 0..pixel_count {
                let mut g = sample(p0, i, sample_stride);
                let a = pa.map_or(255, |p| sample(p, i, sample_stride));
                if a != 255 {
                    has_alpha = true;
                    if unmatte {
                        g = unmatte_white_u8(g, a);
                    }
                }
                let off = i * 4;
                bgra[off] = g;
                bgra[off + 1] = g;
                bgra[off + 2] = g;
                bgra[off + 3] = a;
            }
        }
        2 => {
            let p0 = planes[0];
            for i in 0..pixel_count {
                let idx = sample(p0, i, sample_stride) as usize;
                let off = i * 4;
                bgra[off] = color_mode_data[512 + idx];
                bgra[off + 1] = color_mode_data[256 + idx];
                bgra[off + 2] = color_mode_data[idx];
                bgra[off + 3] = 255;
            }
        }
        3 => {
            let (pr, pg, pb) = (planes[0], planes[1], planes[2]);
            let pa = (alpha_mode != PsdAlphaMode::None).then(|| planes[3]);
            for i in 0..pixel_count {
                let mut r = sample(pr, i, sample_stride);
                let mut g = sample(pg, i, sample_stride);
                let mut b = sample(pb, i, sample_stride);
                let a = pa.map_or(255, |p| sample(p, i, sample_stride));
                if a != 255 {
                    has_alpha = true;
                    if unmatte {
                        r = unmatte_white_u8(r, a);
                        g = unmatte_white_u8(g, a);
                        b = unmatte_white_u8(b, a);
                    }
                }
                let off = i * 4;
                bgra[off] = b;
                bgra[off + 1] = g;
                bgra[off + 2] = r;
                bgra[off + 3] = a;
            }
        }
        4 => {
            // CMYK (Photoshop stores inverted 0=100% ink, 255=0% ink)
            let (pc, pm, py, pk) = (planes[0], planes[1], planes[2], planes[3]);
            let pa = (alpha_mode != PsdAlphaMode::None).then(|| planes[4]);
            for i in 0..pixel_count {
                let c = u32::from(sample(pc, i, sample_stride));
                let m = u32::from(sample(pm, i, sample_stride));
                let y = u32::from(sample(py, i, sample_stride));
                let k = u32::from(sample(pk, i, sample_stride));
                let mut b = ((y * k + 127) / 255) as u8;
                let mut g = ((m * k + 127) / 255) as u8;
                let mut r = ((c * k + 127) / 255) as u8;
                let a = pa.map_or(255, |p| sample(p, i, sample_stride));
                if a != 255 {
                    has_alpha = true;
                    if unmatte {
                        r = unmatte_white_u8(r, a);
                        g = unmatte_white_u8(g, a);
                        b = unmatte_white_u8(b, a);
                    }
                }
                let off = i * 4;
                bgra[off] = b;
                bgra[off + 1] = g;
                bgra[off + 2] = r;
                bgra[off + 3] = a;
            }
        }
        _ => unreachable!(),
    }

    Ok((bgra, has_alpha))
}

/// Decodes a PSD/PSB merged composite image into straight BGRA8 pixels.
pub fn decode_psd_bytes(bytes: &[u8]) -> Result<PsdDecoded, String> {
    if !is_psd_magic(bytes) {
        return Err("Not a valid PSD/PSB file".to_string());
    }
    let mut pos = 4usize;
    let version = read_be_u16(bytes, &mut pos)?;
    let is_psb = version == 2;
    pos += 6; // reserved

    let channels = read_be_u16(bytes, &mut pos)? as usize;
    let height = read_be_u32(bytes, &mut pos)?;
    let width = read_be_u32(bytes, &mut pos)?;
    let depth = read_be_u16(bytes, &mut pos)?;
    let color_mode = read_be_u16(bytes, &mut pos)?;

    if width == 0 || height == 0 || channels == 0 {
        return Err("PSD has zero dimensions or channels".to_string());
    }
    // Cap absurd allocations (e.g. corrupt header claiming 300k × 300k).
    let pixel_count = (width as usize)
        .checked_mul(height as usize)
        .filter(|&p| p <= 256 * 1024 * 1024)
        .ok_or_else(|| "PSD dimensions exceed safe memory limit".to_string())?;
    if !matches!(depth, 8 | 16) {
        return Err(format!("Unsupported PSD bit depth ({depth}-bit)"));
    }

    // Section 2: Color Mode Data (palette for Indexed mode = 2)
    let color_mode_len = read_be_u32(bytes, &mut pos)? as usize;
    let color_mode_end = pos
        .checked_add(color_mode_len)
        .filter(|&e| e <= bytes.len())
        .ok_or_else(|| "Truncated PSD color mode section".to_string())?;
    let color_mode_data = &bytes[pos..color_mode_end];
    pos = color_mode_end;

    // Section 3: Image Resources (ICC profile, EXIF, saved alpha channel metadata)
    let resources_len = read_be_u32(bytes, &mut pos)? as usize;
    let resources_end = pos
        .checked_add(resources_len)
        .filter(|&e| e <= bytes.len())
        .ok_or_else(|| "Truncated PSD image resources section".to_string())?;
    let resources = parse_image_resources(&bytes[pos..resources_end]);
    pos = resources_end;

    // Section 4: Layer and Mask Information (read signed layer count, then skip)
    let layer_and_mask_len = if is_psb {
        usize::try_from(read_be_u64(bytes, &mut pos)?)
            .map_err(|_| "PSB layer section overflow".to_string())?
    } else {
        read_be_u32(bytes, &mut pos)? as usize
    };
    let layer_and_mask_end = pos
        .checked_add(layer_and_mask_len)
        .filter(|&e| e <= bytes.len())
        .ok_or_else(|| "Truncated PSD layer section".to_string())?;
    let layer_count = parse_section4_layer_count(&bytes[pos..layer_and_mask_end], is_psb);
    pos = layer_and_mask_end;

    // Section 5: Merged Composite Image Data
    let compression = read_be_u16(bytes, &mut pos)?;
    if !matches!(compression, 0 | 1) {
        return Err(format!(
            "Unsupported PSD composite compression ({compression}); re-save with Maximize Compatibility"
        ));
    }

    let base_channels = match color_mode {
        1 => 1, // Grayscale
        2 => 1, // Indexed
        3 => 3, // RGB
        4 => 4, // CMYK
        other => return Err(format!("Unsupported PSD color mode ({other})")),
    };
    if channels < base_channels {
        return Err(format!(
            "PSD color mode {color_mode} requires at least {base_channels} channels (got {channels})"
        ));
    }
    if color_mode == 2 && color_mode_data.len() < 768 {
        return Err("Indexed PSD missing 768-byte color palette".to_string());
    }

    // Negative layer count explicitly marks the first extra channel as white-matted merged
    // transparency. Positive layer count means opaque composite (extra channels are selections/spots).
    // With an empty Section 4, treat a single extra channel as straight alpha unless Photoshop
    // saved explicit alpha/spot channel resources (1006/1053/1077).
    let alpha_mode = if color_mode == 2 || channels <= base_channels {
        PsdAlphaMode::None
    } else {
        match layer_count {
            Some(lc) if lc < 0 => PsdAlphaMode::MergedWhiteMatted,
            Some(lc) if lc > 0 => PsdAlphaMode::None,
            None | Some(0) => {
                if channels == base_channels + 1 && !resources.has_saved_alpha_meta {
                    PsdAlphaMode::Straight
                } else {
                    PsdAlphaMode::None
                }
            }
            _ => PsdAlphaMode::None,
        }
    };
    let needed_channels = if alpha_mode == PsdAlphaMode::None {
        base_channels
    } else {
        base_channels + 1
    };

    let bytes_per_sample = (depth / 8) as usize;
    let row_bytes = (width as usize)
        .checked_mul(bytes_per_sample)
        .ok_or_else(|| "PSD row stride overflow".to_string())?;
    let plane_bytes = row_bytes
        .checked_mul(height as usize)
        .ok_or_else(|| "PSD plane size overflow".to_string())?;

    let (bgra, has_alpha) = match compression {
        0 => {
            // Raw uncompressed planar data: validate payload size upfront and interleave directly.
            let needed_bytes = needed_channels
                .checked_mul(plane_bytes)
                .ok_or_else(|| "PSD raw image size overflow".to_string())?;
            if pos.checked_add(needed_bytes).is_none_or(|e| e > bytes.len()) {
                return Err("Truncated PSD raw image data".to_string());
            }
            let raw_planes: Vec<&[u8]> = (0..needed_channels)
                .map(|ch| {
                    let start = pos + ch * plane_bytes;
                    &bytes[start..start + plane_bytes]
                })
                .collect();
            interleave_psd_planes_to_bgra(
                &raw_planes,
                bytes_per_sample,
                pixel_count,
                color_mode,
                color_mode_data,
                alpha_mode,
            )?
        }
        1 => {
            // PackBits RLE: validate byte-count table and payload bounds BEFORE allocating planes.
            let total_rows = channels
                .checked_mul(height as usize)
                .ok_or_else(|| "PSD RLE row count overflow".to_string())?;
            let count_entry_size = if is_psb { 4usize } else { 2usize };
            let table_bytes = total_rows
                .checked_mul(count_entry_size)
                .ok_or_else(|| "PSD RLE table overflow".to_string())?;
            let data_start = pos
                .checked_add(table_bytes)
                .filter(|&e| e <= bytes.len())
                .ok_or_else(|| "Truncated PSD RLE byte-count table".to_string())?;

            // Each PackBits run outputs at most 128 bytes from at least 2 input bytes.
            let min_row_rle_bytes = row_bytes.div_ceil(128) * 2;
            let needed_rows = needed_channels * (height as usize);
            let mut row_counts = Vec::with_capacity(needed_rows);
            let mut total_rle_bytes = 0usize;
            for ch in 0..needed_channels {
                for r in 0..(height as usize) {
                    let idx = ch * (height as usize) + r;
                    let off = pos + idx * count_entry_size;
                    let cnt = if is_psb {
                        u32::from_be_bytes([
                            bytes[off],
                            bytes[off + 1],
                            bytes[off + 2],
                            bytes[off + 3],
                        ]) as usize
                    } else {
                        u16::from_be_bytes([bytes[off], bytes[off + 1]]) as usize
                    };
                    if cnt < min_row_rle_bytes {
                        return Err("Truncated PSD RLE scanline byte count".to_string());
                    }
                    total_rle_bytes = total_rle_bytes
                        .checked_add(cnt)
                        .ok_or_else(|| "PSD RLE payload size overflow".to_string())?;
                    row_counts.push(cnt);
                }
            }
            if data_start
                .checked_add(total_rle_bytes)
                .is_none_or(|e| e > bytes.len())
            {
                return Err("Truncated PSD RLE row payload".to_string());
            }
            pos = data_start;

            let mut planes: Vec<Vec<u8>> = (0..needed_channels)
                .map(|_| vec![0u8; pixel_count])
                .collect();
            let mut scratch = if depth == 16 {
                vec![0u8; row_bytes]
            } else {
                Vec::new()
            };
            let w_usize = width as usize;
            for ch in 0..needed_channels {
                for r in 0..(height as usize) {
                    let cnt = row_counts[ch * (height as usize) + r];
                    let row_src = &bytes[pos..pos + cnt];
                    pos += cnt;
                    let dst_row = &mut planes[ch][r * w_usize..(r + 1) * w_usize];
                    if depth == 8 {
                        decode_packbits_row(row_src, dst_row)?;
                    } else {
                        decode_packbits_row(row_src, &mut scratch)?;
                        for (dst, pair) in dst_row.iter_mut().zip(scratch.chunks_exact(2)) {
                            *dst = pair[0];
                        }
                    }
                }
            }
            let plane_slices: Vec<&[u8]> = planes.iter().map(|p| p.as_slice()).collect();
            interleave_psd_planes_to_bgra(
                &plane_slices,
                1,
                pixel_count,
                color_mode,
                color_mode_data,
                alpha_mode,
            )?
        }
        _ => unreachable!(),
    };

    // CMYK pixels have already been converted to sRGB BGRA8 above; never hand a CMYK ICC profile
    // on to a BGRA8 RGB color transform.
    let icc_profile = if color_mode == 4 {
        None
    } else {
        resources.icc
    };

    Ok(PsdDecoded {
        width,
        height,
        bgra_straight: bgra,
        has_alpha,
        icc_profile,
        exif_tiff: resources.exif,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_minimal_psd(
        width: u32,
        height: u32,
        channels: u16,
        depth: u16,
        color_mode: u16,
        compression: u16,
        image_data: &[u8],
    ) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"8BPS");
        out.extend_from_slice(&1u16.to_be_bytes()); // version 1 (PSD)
        out.extend_from_slice(&[0u8; 6]); // reserved
        out.extend_from_slice(&channels.to_be_bytes());
        out.extend_from_slice(&height.to_be_bytes());
        out.extend_from_slice(&width.to_be_bytes());
        out.extend_from_slice(&depth.to_be_bytes());
        out.extend_from_slice(&color_mode.to_be_bytes());
        out.extend_from_slice(&0u32.to_be_bytes()); // color mode data len
        out.extend_from_slice(&0u32.to_be_bytes()); // image resources len
        out.extend_from_slice(&0u32.to_be_bytes()); // layer/mask len
        out.extend_from_slice(&compression.to_be_bytes());
        out.extend_from_slice(image_data);
        out
    }

    #[test]
    fn decodes_raw_rgba_psd() {
        // 2x1 RGBA: pixel0=(200, 100, 50, 255), pixel1=(10, 20, 30, 128)
        let data = [
            200, 10, // R
            100, 20, // G
            50, 30, // B
            255, 128, // A
        ];
        let psd = build_minimal_psd(2, 1, 4, 8, 3, 0, &data);
        assert!(is_psd_magic(&psd));
        let dec = decode_psd_bytes(&psd).expect("raw RGBA PSD should decode");
        assert_eq!((dec.width, dec.height), (2, 1));
        assert!(dec.has_alpha);
        assert_eq!(&dec.bgra_straight[0..4], &[50, 100, 200, 255]);
        assert_eq!(&dec.bgra_straight[4..8], &[30, 20, 10, 128]);
    }

    #[test]
    fn decodes_packbits_rle_rgb_psd() {
        // 4x1 RGB solid (220, 80, 40) encoded with PackBits repeat run (-3 = 4 copies)
        let mut data = Vec::new();
        // 3 channels * 1 row = 3 u16 row byte counts (each row = 2 bytes)
        data.extend_from_slice(&2u16.to_be_bytes());
        data.extend_from_slice(&2u16.to_be_bytes());
        data.extend_from_slice(&2u16.to_be_bytes());
        data.extend_from_slice(&[(-3i8) as u8, 220]); // R
        data.extend_from_slice(&[(-3i8) as u8, 80]); // G
        data.extend_from_slice(&[(-3i8) as u8, 40]); // B

        let psd = build_minimal_psd(4, 1, 3, 8, 3, 1, &data);
        let dec = decode_psd_bytes(&psd).expect("PackBits RGB PSD should decode");
        assert_eq!((dec.width, dec.height), (4, 1));
        assert!(!dec.has_alpha);
        for px in dec.bgra_straight.chunks_exact(4) {
            assert_eq!(px, &[40, 80, 220, 255]);
        }
    }

    fn build_psd_with_sections(
        width: u32,
        height: u32,
        channels: u16,
        depth: u16,
        color_mode: u16,
        resources: &[u8],
        section4: &[u8],
        compression: u16,
        image_data: &[u8],
    ) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"8BPS");
        out.extend_from_slice(&1u16.to_be_bytes());
        out.extend_from_slice(&[0u8; 6]);
        out.extend_from_slice(&channels.to_be_bytes());
        out.extend_from_slice(&height.to_be_bytes());
        out.extend_from_slice(&width.to_be_bytes());
        out.extend_from_slice(&depth.to_be_bytes());
        out.extend_from_slice(&color_mode.to_be_bytes());
        out.extend_from_slice(&0u32.to_be_bytes()); // color mode data len
        out.extend_from_slice(&(resources.len() as u32).to_be_bytes());
        out.extend_from_slice(resources);
        out.extend_from_slice(&(section4.len() as u32).to_be_bytes());
        out.extend_from_slice(section4);
        out.extend_from_slice(&compression.to_be_bytes());
        out.extend_from_slice(image_data);
        out
    }

    fn build_section4_with_layer_count(layer_count: i16) -> Vec<u8> {
        let mut s4 = Vec::new();
        s4.extend_from_slice(&2u32.to_be_bytes()); // layer_info_len = 2
        s4.extend_from_slice(&layer_count.to_be_bytes());
        s4
    }

    fn build_8bim_resource(id: u16, payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"8BIM");
        out.extend_from_slice(&id.to_be_bytes());
        out.extend_from_slice(&[0u8, 0u8]); // empty Pascal name padded to even
        out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        out.extend_from_slice(payload);
        if payload.len() % 2 != 0 {
            out.push(0);
        }
        out
    }

    #[test]
    fn rejects_truncated_and_invalid_compression_before_allocating() {
        // 40-byte file claiming 16384x16384 RGBA (would allocate >1 GiB if unchecked).
        let raw_trunc = build_minimal_psd(16_384, 16_384, 4, 8, 3, 0, &[]);
        assert_eq!(raw_trunc.len(), 40);
        assert!(decode_psd_bytes(&raw_trunc).is_err());

        let rle_trunc = build_minimal_psd(16_384, 16_384, 4, 8, 3, 1, &[]);
        assert!(decode_psd_bytes(&rle_trunc).is_err());

        let bad_comp = build_minimal_psd(16_384, 16_384, 4, 8, 3, 2, &[]);
        assert!(decode_psd_bytes(&bad_comp).is_err());
    }

    #[test]
    fn layer_count_controls_alpha_and_unmattes_white() {
        // Positive layer count (+1): 4th channel is a saved selection, composite is opaque.
        let s4_pos = build_section4_with_layer_count(1);
        let raw_data = [
            200, // R
            100, // G
            50,  // B
            0,   // saved selection = 0 (must NOT make pixel transparent)
        ];
        let psd_pos = build_psd_with_sections(1, 1, 4, 8, 3, &[], &s4_pos, 0, &raw_data);
        let dec_pos = decode_psd_bytes(&psd_pos).expect("positive layer count PSD should decode");
        assert!(!dec_pos.has_alpha);
        assert_eq!(&dec_pos.bgra_straight, &[50, 100, 200, 255]);

        // Negative layer count (-1): 4th channel is merged transparency matted against white.
        // Pixel 0: straight red (255, 0, 0) at a=128 -> matted over white = (255, 127, 127).
        // Pixel 1: straight black (0, 0, 0) at a=128 -> matted over white = (127, 127, 127).
        // Pixel 2: fully transparent (255, 255, 255) at a=0 -> unmatted (0, 0, 0, 0).
        let s4_neg = build_section4_with_layer_count(-1);
        let matted = [
            255, 127, 255, // R
            127, 127, 255, // G
            127, 127, 255, // B
            128, 128, 0,   // A
        ];
        let psd_neg = build_psd_with_sections(3, 1, 4, 8, 3, &[], &s4_neg, 0, &matted);
        let dec_neg = decode_psd_bytes(&psd_neg).expect("negative layer count PSD should decode");
        assert!(dec_neg.has_alpha);
        assert_eq!(&dec_neg.bgra_straight[0..4], &[0, 0, 255, 128]);
        assert_eq!(&dec_neg.bgra_straight[4..8], &[0, 0, 0, 128]);
        assert_eq!(&dec_neg.bgra_straight[8..12], &[0, 0, 0, 0]);

        // Empty Section 4 + saved alpha channel name resource (1006): treated as opaque.
        let res_alpha_name = build_8bim_resource(1006, b"\x07Alpha 1");
        let psd_saved = build_psd_with_sections(1, 1, 4, 8, 3, &res_alpha_name, &[], 0, &raw_data);
        let dec_saved = decode_psd_bytes(&psd_saved).expect("saved-alpha PSD should decode");
        assert!(!dec_saved.has_alpha);
        assert_eq!(&dec_saved.bgra_straight, &[50, 100, 200, 255]);
    }

    #[test]
    fn cmyk_psd_does_not_return_cmyk_icc_profile() {
        let fake_icc = build_8bim_resource(1039, b"CMYK_FAKE_ICC_PROFILE");
        let cmyk_px = [255u8, 255, 255, 255]; // white in Photoshop inverted CMYK
        let psd = build_psd_with_sections(1, 1, 4, 8, 4, &fake_icc, &[], 0, &cmyk_px);
        let dec = decode_psd_bytes(&psd).expect("CMYK PSD should decode");
        assert!(dec.icc_profile.is_none());
        assert_eq!(&dec.bgra_straight, &[255, 255, 255, 255]);
    }
}

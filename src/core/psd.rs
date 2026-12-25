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

/// Parses Image Resource Blocks (`8BIM`) to extract ICC profile (ID 1039) and EXIF (ID 1058).
fn parse_image_resources(section: &[u8]) -> (Option<Vec<u8>>, Option<Vec<u8>>) {
    let mut icc = None;
    let mut exif = None;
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
            1039 if icc.is_none() => icc = Some(section[pos..data_end].to_vec()),
            1058 if exif.is_none() => exif = Some(section[pos..data_end].to_vec()),
            _ => {}
        }
        pos = data_end + (data_len & 1);
    }
    (icc, exif)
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

    // Section 3: Image Resources (ICC profile, EXIF, etc.)
    let resources_len = read_be_u32(bytes, &mut pos)? as usize;
    let resources_end = pos
        .checked_add(resources_len)
        .filter(|&e| e <= bytes.len())
        .ok_or_else(|| "Truncated PSD image resources section".to_string())?;
    let (icc_profile, exif_tiff) = parse_image_resources(&bytes[pos..resources_end]);
    pos = resources_end;

    // Section 4: Layer and Mask Information (skip cleanly)
    let layer_info_len = if is_psb {
        usize::try_from(read_be_u64(bytes, &mut pos)?)
            .map_err(|_| "PSB layer section overflow".to_string())?
    } else {
        read_be_u32(bytes, &mut pos)? as usize
    };
    pos = pos
        .checked_add(layer_info_len)
        .filter(|&e| e <= bytes.len())
        .ok_or_else(|| "Truncated PSD layer section".to_string())?;

    // Section 5: Merged Composite Image Data
    let compression = read_be_u16(bytes, &mut pos)?;
    let bytes_per_sample = (depth / 8) as usize;
    let row_bytes = (width as usize)
        .checked_mul(bytes_per_sample)
        .ok_or_else(|| "PSD row stride overflow".to_string())?;
    let plane_bytes = row_bytes
        .checked_mul(height as usize)
        .ok_or_else(|| "PSD plane size overflow".to_string())?;

    // Only keep the channels needed to reconstruct BGRA (at most 5 for CMYK+Alpha).
    let needed_channels = match color_mode {
        1 => channels.min(2), // Grayscale (+ optional alpha)
        2 => 1,               // Indexed
        3 => channels.min(4), // RGB (+ optional alpha)
        4 => channels.min(5), // CMYK (+ optional alpha)
        other => return Err(format!("Unsupported PSD color mode ({other})")),
    };

    let mut planes: Vec<Vec<u8>> = (0..needed_channels)
        .map(|_| vec![0u8; pixel_count])
        .collect();

    match compression {
        0 => {
            // Raw uncompressed planar data
            for plane in &mut planes {
                let end = pos
                    .checked_add(plane_bytes)
                    .filter(|&e| e <= bytes.len())
                    .ok_or_else(|| "Truncated PSD raw image data".to_string())?;
                let src = &bytes[pos..end];
                if depth == 8 {
                    plane.copy_from_slice(src);
                } else {
                    for (dst, pair) in plane.iter_mut().zip(src.chunks_exact(2)) {
                        *dst = pair[0]; // High byte of big-endian u16
                    }
                }
                pos = end;
            }
        }
        1 => {
            // PackBits RLE: row byte-count table (channels * height entries) followed by RLE rows
            let total_rows = channels
                .checked_mul(height as usize)
                .ok_or_else(|| "PSD RLE row count overflow".to_string())?;
            let count_entry_size = if is_psb { 4usize } else { 2usize };
            let table_bytes = total_rows
                .checked_mul(count_entry_size)
                .ok_or_else(|| "PSD RLE table overflow".to_string())?;
            if pos.checked_add(table_bytes).is_none_or(|e| e > bytes.len()) {
                return Err("Truncated PSD RLE byte-count table".to_string());
            }

            let mut row_counts = Vec::with_capacity(needed_channels * (height as usize));
            let table_start = pos;
            for ch in 0..needed_channels {
                for r in 0..(height as usize) {
                    let idx = ch * (height as usize) + r;
                    let off = table_start + idx * count_entry_size;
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
                    row_counts.push(cnt);
                }
            }
            pos = table_start + table_bytes;

            let mut scratch = if depth == 16 {
                vec![0u8; row_bytes]
            } else {
                Vec::new()
            };
            let w_usize = width as usize;
            for ch in 0..needed_channels {
                for r in 0..(height as usize) {
                    let cnt = row_counts[ch * (height as usize) + r];
                    let end = pos
                        .checked_add(cnt)
                        .filter(|&e| e <= bytes.len())
                        .ok_or_else(|| "Truncated PSD RLE row payload".to_string())?;
                    let row_src = &bytes[pos..end];
                    pos = end;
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
        }
        other => {
            return Err(format!(
                "Unsupported PSD composite compression ({other}); re-save with Maximize Compatibility"
            ));
        }
    }

    let bgra_len = pixel_count
        .checked_mul(4)
        .ok_or_else(|| "PSD BGRA buffer overflow".to_string())?;
    let mut bgra = vec![255u8; bgra_len];
    let mut has_alpha = false;

    match color_mode {
        1 => {
            // Grayscale
            let has_a = planes.len() >= 2;
            for i in 0..pixel_count {
                let g = planes[0][i];
                let a = if has_a { planes[1][i] } else { 255 };
                if a != 255 {
                    has_alpha = true;
                }
                let off = i * 4;
                bgra[off] = g;
                bgra[off + 1] = g;
                bgra[off + 2] = g;
                bgra[off + 3] = a;
            }
        }
        2 => {
            // Indexed (768-byte planar R[256], G[256], B[256] palette)
            if color_mode_data.len() < 768 {
                return Err("Indexed PSD missing 768-byte color palette".to_string());
            }
            for (i, &p0) in planes[0].iter().enumerate() {
                let idx = p0 as usize;
                let off = i * 4;
                bgra[off] = color_mode_data[512 + idx];
                bgra[off + 1] = color_mode_data[256 + idx];
                bgra[off + 2] = color_mode_data[idx];
                bgra[off + 3] = 255;
            }
        }
        3 => {
            // RGB / RGBA
            if planes.len() < 3 {
                return Err("RGB PSD has fewer than 3 channels".to_string());
            }
            let has_a = planes.len() >= 4;
            for i in 0..pixel_count {
                let a = if has_a { planes[3][i] } else { 255 };
                if a != 255 {
                    has_alpha = true;
                }
                let off = i * 4;
                bgra[off] = planes[2][i];
                bgra[off + 1] = planes[1][i];
                bgra[off + 2] = planes[0][i];
                bgra[off + 3] = a;
            }
        }
        4 => {
            // CMYK (Photoshop stores inverted 0=100% ink, 255=0% ink)
            if planes.len() < 4 {
                return Err("CMYK PSD has fewer than 4 channels".to_string());
            }
            let has_a = planes.len() >= 5;
            for i in 0..pixel_count {
                let c = u32::from(planes[0][i]);
                let m = u32::from(planes[1][i]);
                let y = u32::from(planes[2][i]);
                let k = u32::from(planes[3][i]);
                let a = if has_a { planes[4][i] } else { 255 };
                if a != 255 {
                    has_alpha = true;
                }
                let off = i * 4;
                bgra[off] = ((y * k + 127) / 255) as u8;
                bgra[off + 1] = ((m * k + 127) / 255) as u8;
                bgra[off + 2] = ((c * k + 127) / 255) as u8;
                bgra[off + 3] = a;
            }
        }
        _ => unreachable!(),
    }

    Ok(PsdDecoded {
        width,
        height,
        bgra_straight: bgra,
        has_alpha,
        icc_profile,
        exif_tiff,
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
}

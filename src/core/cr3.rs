use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// Canon CR3 description UUID inside `moov`: `85c0b687-820f-11e0-8111-f4ce462b6a48`.
const CR3_DESC_UUID: [u8; 16] = [
    0x85, 0xc0, 0xb6, 0x87, 0x82, 0x0f, 0x11, 0xe0, 0x81, 0x11, 0xf4, 0xce, 0x46, 0x2b, 0x6a, 0x48,
];

/// Canon CR3 medium preview (`PRVW`) UUID at top level: `eaf42b5e-1c98-4b88-b9fb-b7dc406e4d16`.
const CR3_PRVW_UUID: [u8; 16] = [
    0xea, 0xf4, 0x2b, 0x5e, 0x1c, 0x98, 0x4b, 0x88, 0xb9, 0xfb, 0xb7, 0xdc, 0x40, 0x6e, 0x4d, 0x16,
];

/// `CCTP` / `CCDT` image type for the full-resolution embedded JPEG preview track.
const CR3_IMAGE_TYPE_PREVIEW_BIG: u64 = 2;

/// Maximum `moov` box size we are willing to buffer in memory (16 MiB).
const MAX_MOOV_BYTES: u64 = 16 * 1024 * 1024;
/// Maximum embedded JPEG payload size we will read (64 MiB).
const MAX_JPEG_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone, Copy)]
pub struct ByteRange {
    pub offset: u64,
    pub size: u64,
}

#[derive(Debug, Clone, Copy)]
pub struct Cr3PreviewInfo {
    pub range: ByteRange,
    pub width: u32,
    pub height: u32,
}

/// Lightweight index extracted from a Canon `.cr3` file's ISOBMFF header (`ftyp` + `moov` + `PRVW`
/// header only — never reads or memory-maps the multi-megabyte RAW sensor `mdat` payload!).
#[derive(Debug, Clone)]
pub struct Cr3HeaderIndex {
    pub file_size: u64,
    /// Raw TIFF bytes from `CMT1` (IFD0: Make, Model, Orientation, DateTime).
    pub cmt1: Option<Vec<u8>>,
    /// Raw TIFF bytes from `CMT2` (ExifIFD: Lens, FocalLength, Aperture, Shutter, ISO, EV, DateTimeOriginal).
    pub cmt2: Option<Vec<u8>>,
    /// Tiny embedded JPEG thumbnail from `moov/uuid(Cr3Desc)/THMB` (typically 160×120, ~10–17 KB).
    pub thmb_jpeg: Option<Vec<u8>>,
    /// Medium embedded JPEG preview from top-level `uuid(PRVW)` (typically 1620×1080, ~300 KB).
    pub prvw: Option<Cr3PreviewInfo>,
    /// Full-resolution embedded JPEG preview in `mdat` (e.g. 6960×4640, ~3–5 MB).
    pub preview_big: Option<Cr3PreviewInfo>,
}

impl Cr3HeaderIndex {
    /// Returns true if `prvw` exists and has the same aspect ratio as `preview_big`
    /// (avoiding Canon's letterboxed `PRVW` on non-3:2 crop modes like 16:9 or 1:1).
    pub fn has_matching_progressive_prvw(&self) -> bool {
        let (Some(prvw), Some(big)) = (self.prvw, self.preview_big) else {
            return false;
        };
        if prvw.width < 320 || prvw.height < 240 || big.width == 0 || big.height == 0 {
            return false;
        }
        // Only worthwhile when PreviewBig is substantially larger than PRVW (>= 2x pixels).
        let prvw_px = u64::from(prvw.width) * u64::from(prvw.height);
        let big_px = u64::from(big.width) * u64::from(big.height);
        if big_px < prvw_px.saturating_mul(2) {
            return false;
        }
        // Check aspect ratio within 1.5%: |prvw_w * big_h - big_w * prvw_h| / (big_w * prvw_h) <= 0.015
        let lhs = u64::from(prvw.width) * u64::from(big.height);
        let rhs = u64::from(big.width) * u64::from(prvw.height);
        lhs.abs_diff(rhs).saturating_mul(1000) <= rhs.saturating_mul(15)
    }
}

#[inline]
fn read_be_u16(b: &[u8], off: usize) -> Option<u16> {
    let s = b.get(off..off + 2)?;
    Some(u16::from_be_bytes([s[0], s[1]]))
}

#[inline]
fn read_be_u32(b: &[u8], off: usize) -> Option<u32> {
    let s = b.get(off..off + 4)?;
    Some(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}

#[inline]
fn read_be_u64(b: &[u8], off: usize) -> Option<u64> {
    let s = b.get(off..off + 8)?;
    Some(u64::from_be_bytes([
        s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7],
    ]))
}

#[derive(Debug, Clone, Copy)]
struct BoxSpan {
    typ: [u8; 4],
    payload_start: usize,
    end: usize,
}

fn next_box(buf: &[u8], pos: usize, limit: usize) -> Option<BoxSpan> {
    if pos + 8 > limit || limit > buf.len() {
        return None;
    }
    let size32 = read_be_u32(buf, pos)? as u64;
    let typ = [buf[pos + 4], buf[pos + 5], buf[pos + 6], buf[pos + 7]];
    let (hdr_len, total_len) = if size32 == 1 {
        let size64 = read_be_u64(buf, pos + 8)?;
        if size64 < 16 {
            return None;
        }
        (16usize, usize::try_from(size64).ok()?)
    } else if size32 == 0 {
        (8usize, limit - pos)
    } else {
        if size32 < 8 {
            return None;
        }
        (8usize, size32 as usize)
    };
    let end = pos.checked_add(total_len)?;
    if end > limit || pos + hdr_len > end {
        return None;
    }
    Some(BoxSpan {
        typ,
        payload_start: pos + hdr_len,
        end,
    })
}

fn read_box_header_from_file(
    file: &mut File,
    pos: u64,
    file_size: u64,
) -> Option<([u8; 4], u64, u64)> {
    if pos + 8 > file_size {
        return None;
    }
    file.seek(SeekFrom::Start(pos)).ok()?;
    let mut hdr = [0u8; 8];
    file.read_exact(&mut hdr).ok()?;
    let size32 = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as u64;
    let typ = [hdr[4], hdr[5], hdr[6], hdr[7]];
    let (hdr_len, total_len) = if size32 == 1 {
        if pos + 16 > file_size {
            return None;
        }
        let mut ext = [0u8; 8];
        file.read_exact(&mut ext).ok()?;
        let size64 = u64::from_be_bytes(ext);
        if size64 < 16 {
            return None;
        }
        (16u64, size64)
    } else if size32 == 0 {
        (8u64, file_size - pos)
    } else {
        if size32 < 8 {
            return None;
        }
        (8u64, size32)
    };
    let end = pos.checked_add(total_len)?;
    if end > file_size {
        return None;
    }
    Some((typ, pos + hdr_len, end))
}

fn parse_cctp_preview_trak(buf: &[u8]) -> Option<usize> {
    // CCTP payload: 4 bytes version/flags + 4 bytes unknown1 + 4 bytes lines = 12 bytes, then CCDT boxes.
    let mut pos = 12usize;
    while let Some(bx) = next_box(buf, pos, buf.len()) {
        if &bx.typ == b"CCDT" {
            let p = &buf[bx.payload_start..bx.end];
            if p.len() >= 16 {
                let image_type = read_be_u64(p, 0)?;
                let trak_index = read_be_u32(p, 12)?;
                if image_type == CR3_IMAGE_TYPE_PREVIEW_BIG && trak_index > 0 {
                    return Some((trak_index - 1) as usize);
                }
            }
        }
        pos = bx.end;
    }
    None
}

fn parse_thmb_jpeg(payload: &[u8]) -> Option<Vec<u8>> {
    // THMB payload: 4 bytes ver/flags, 2 bytes width, 2 bytes height, 4 bytes jpeg_size, 4 bytes reserved,
    // followed by JPEG SOI (0xFF 0xD8).
    if payload.len() >= 18 && payload[16] == 0xFF && payload[17] == 0xD8 {
        let jpeg_size = read_be_u32(payload, 8)? as usize;
        let end = 16usize.checked_add(jpeg_size)?.min(payload.len());
        if end > 18 {
            return Some(payload[16..end].to_vec());
        }
    }
    // Resilient fallback: scan first 40 bytes for JPEG SOI marker.
    let scan_end = payload.len().min(40);
    for i in 0..scan_end.saturating_sub(2) {
        if payload[i] == 0xFF && payload[i + 1] == 0xD8 && payload[i + 2] == 0xFF {
            return Some(payload[i..].to_vec());
        }
    }
    None
}

#[derive(Default)]
struct TrakSample0 {
    offset: Option<u64>,
    size: Option<u64>,
    width: u32,
    height: u32,
}

fn parse_trak_sample0(buf: &[u8]) -> TrakSample0 {
    let mut out = TrakSample0::default();
    let mut pos = 0usize;
    while let Some(bx) = next_box(buf, pos, buf.len()) {
        let p = &buf[bx.payload_start..bx.end];
        if &bx.typ == b"tkhd" && !p.is_empty() {
            let version = p[0];
            let dim_off = if version == 1 { 88 } else { 76 };
            if let (Some(w_fp), Some(h_fp)) = (read_be_u32(p, dim_off), read_be_u32(p, dim_off + 4)) {
                let w = w_fp >> 16;
                let h = h_fp >> 16;
                if w > 0 && h > 0 {
                    out.width = w;
                    out.height = h;
                }
            }
        } else if &bx.typ == b"mdia" {
            parse_mdia(p, &mut out);
        }
        pos = bx.end;
    }
    out
}

fn parse_mdia(buf: &[u8], out: &mut TrakSample0) {
    let mut pos = 0usize;
    while let Some(bx) = next_box(buf, pos, buf.len()) {
        if &bx.typ == b"minf" {
            parse_minf(&buf[bx.payload_start..bx.end], out);
        }
        pos = bx.end;
    }
}

fn parse_minf(buf: &[u8], out: &mut TrakSample0) {
    let mut pos = 0usize;
    while let Some(bx) = next_box(buf, pos, buf.len()) {
        if &bx.typ == b"stbl" {
            parse_stbl(&buf[bx.payload_start..bx.end], out);
        }
        pos = bx.end;
    }
}

fn parse_stbl(buf: &[u8], out: &mut TrakSample0) {
    let mut pos = 0usize;
    while let Some(bx) = next_box(buf, pos, buf.len()) {
        let p = &buf[bx.payload_start..bx.end];
        match &bx.typ {
            b"stsz" if p.len() >= 12 => {
                if let (Some(sample_size), Some(sample_count)) = (read_be_u32(p, 4), read_be_u32(p, 8)) {
                    if sample_size > 0 {
                        out.size = Some(u64::from(sample_size));
                    } else if sample_count > 0
                        && let Some(first_sz) = read_be_u32(p, 12)
                    {
                        out.size = Some(u64::from(first_sz));
                    }
                }
            }
            b"co64" if p.len() >= 16 => {
                if let Some(count) = read_be_u32(p, 4)
                    && count > 0
                    && let Some(off) = read_be_u64(p, 8)
                {
                    out.offset = Some(off);
                }
            }
            b"stco" if p.len() >= 12 && out.offset.is_none() => {
                if let Some(count) = read_be_u32(p, 4)
                    && count > 0
                    && let Some(off) = read_be_u32(p, 8)
                {
                    out.offset = Some(u64::from(off));
                }
            }
            b"stsd" if out.width == 0 && p.len() >= 44 => {
                // FullBox (4) + entry_count (4) + VisualSampleEntry:
                // size (4) + format (4) + reserved(6) + data_ref_idx(2) + pre_def/res(16) + width(2) + height(2)
                // => width at 8 + 32 = 40, height at 42
                if let (Some(w), Some(h)) = (read_be_u16(p, 40), read_be_u16(p, 42))
                    && w > 0
                    && h > 0
                {
                    out.width = u32::from(w);
                    out.height = u32::from(h);
                }
            }
            _ => {}
        }
        pos = bx.end;
    }
}

/// Parses a CR3 file's `moov` (and optionally top-level `PRVW` header) using minimal seeks/reads.
/// When `include_prvw` is `false`, stops immediately after `moov` (ideal for ~50 KB thumbnail reads!).
pub fn parse_cr3_header(path: &Path, include_prvw: bool) -> Option<Cr3HeaderIndex> {
    let mut file = File::open(path).ok()?;
    let file_size = file.metadata().ok()?.len();
    if file_size < 32 {
        return None;
    }

    // Verify `ftyp` box and `crx ` brand.
    let (ftyp_typ, ftyp_payload, ftyp_end) = read_box_header_from_file(&mut file, 0, file_size)?;
    if &ftyp_typ != b"ftyp" || ftyp_end > 512 {
        return None;
    }
    let ftyp_len = (ftyp_end - ftyp_payload) as usize;
    if ftyp_len < 8 {
        return None;
    }
    let mut ftyp_buf = vec![0u8; ftyp_len];
    file.seek(SeekFrom::Start(ftyp_payload)).ok()?;
    file.read_exact(&mut ftyp_buf).ok()?;
    let is_crx = &ftyp_buf[0..4] == b"crx "
        || ftyp_buf[8..].chunks_exact(4).any(|b| b == b"crx ");
    if !is_crx {
        return None;
    }

    let mut moov_buf: Option<Vec<u8>> = None;
    let mut prvw_info: Option<Cr3PreviewInfo> = None;

    let mut pos = ftyp_end;
    while pos + 8 <= file_size {
        let (typ, payload_start, box_end) = read_box_header_from_file(&mut file, pos, file_size)?;
        if &typ == b"moov" && moov_buf.is_none() {
            let payload_len = box_end - payload_start;
            if payload_len > MAX_MOOV_BYTES {
                return None;
            }
            let mut buf = vec![0u8; payload_len as usize];
            file.seek(SeekFrom::Start(payload_start)).ok()?;
            file.read_exact(&mut buf).ok()?;
            moov_buf = Some(buf);
            if !include_prvw {
                break;
            }
        } else if &typ == b"uuid" && include_prvw && prvw_info.is_none() && box_end - payload_start >= 48 {
            let mut uuid = [0u8; 16];
            file.seek(SeekFrom::Start(payload_start)).ok()?;
            file.read_exact(&mut uuid).ok()?;
            if uuid == CR3_PRVW_UUID {
                // Inside PRVW UUID box: 8-byte prefix (00..01), then `PRVW` sub-box (24-byte header + JPEG).
                let mut hdr = [0u8; 40];
                let to_read = ((box_end - (payload_start + 16)) as usize).min(hdr.len());
                if to_read >= 32 {
                    file.read_exact(&mut hdr[..to_read]).ok()?;
                    // Find `PRVW` fourcc inside hdr (standard offset is 8..16 -> typ at 12..16).
                    for rel in [8usize, 0, 4] {
                        if rel + 24 <= to_read && &hdr[rel + 4..rel + 8] == b"PRVW" {
                            let prvw_w = read_be_u16(&hdr, rel + 14).unwrap_or(0) as u32;
                            let prvw_h = read_be_u16(&hdr, rel + 16).unwrap_or(0) as u32;
                            let jpeg_size = read_be_u32(&hdr, rel + 20).unwrap_or(0) as u64;
                            let jpeg_off = payload_start + 16 + rel as u64 + 24;
                            if jpeg_size >= 64
                                && jpeg_size <= MAX_JPEG_BYTES
                                && jpeg_off + jpeg_size <= box_end
                            {
                                prvw_info = Some(Cr3PreviewInfo {
                                    range: ByteRange {
                                        offset: jpeg_off,
                                        size: jpeg_size,
                                    },
                                    width: prvw_w,
                                    height: prvw_h,
                                });
                                break;
                            }
                        }
                    }
                }
            }
        } else if &typ == b"mdat" {
            // In Canon CR3 files, `moov` and `uuid(PRVW)` always precede `mdat`.
            break;
        }
        if box_end <= pos {
            break;
        }
        pos = box_end;
    }

    let moov = moov_buf?;
    let mut cmt1 = None;
    let mut cmt2 = None;
    let mut thmb_jpeg = None;
    let mut preview_trak_idx: Option<usize> = None;
    let mut traks: Vec<TrakSample0> = Vec::new();

    let mut mpos = 0usize;
    while let Some(bx) = next_box(&moov, mpos, moov.len()) {
        let p = &moov[bx.payload_start..bx.end];
        if &bx.typ == b"uuid" && p.len() > 16 && p[0..16] == CR3_DESC_UUID {
            let desc = &p[16..];
            let mut dpos = 0usize;
            while let Some(sub) = next_box(desc, dpos, desc.len()) {
                let sp = &desc[sub.payload_start..sub.end];
                match &sub.typ {
                    b"CCTP" => {
                        preview_trak_idx = parse_cctp_preview_trak(sp);
                    }
                    b"CMT1" => {
                        cmt1 = Some(sp.to_vec());
                    }
                    b"CMT2" => {
                        cmt2 = Some(sp.to_vec());
                    }
                    b"THMB" => {
                        thmb_jpeg = parse_thmb_jpeg(sp);
                    }
                    _ => {}
                }
                dpos = sub.end;
            }
        } else if &bx.typ == b"trak" {
            traks.push(parse_trak_sample0(p));
        }
        mpos = bx.end;
    }

    let target_trak_idx = preview_trak_idx.unwrap_or(0);
    let preview_big = traks.get(target_trak_idx).and_then(|t| {
        let offset = t.offset?;
        let size = t.size?;
        if size >= 64 && size <= MAX_JPEG_BYTES && offset.checked_add(size)? <= file_size {
            Some(Cr3PreviewInfo {
                range: ByteRange { offset, size },
                width: t.width,
                height: t.height,
            })
        } else {
            None
        }
    });

    Some(Cr3HeaderIndex {
        file_size,
        cmt1,
        cmt2,
        thmb_jpeg,
        prvw: prvw_info,
        preview_big,
    })
}

/// Reads an exact byte slice from `path` at `range` without mapping or loading the rest of the file.
pub fn read_file_range(path: &Path, range: ByteRange) -> Option<Vec<u8>> {
    if range.size == 0 || range.size > MAX_JPEG_BYTES {
        return None;
    }
    let mut file = File::open(path).ok()?;
    file.seek(SeekFrom::Start(range.offset)).ok()?;
    let mut buf = vec![0u8; range.size as usize];
    file.read_exact(&mut buf).ok()?;
    Some(buf)
}

/// Fast orientation-only reader from a standalone TIFF IFD0 blob (`CMT1` or TIFF header).
pub fn read_tiff_ifd0_orientation(tiff: &[u8]) -> u16 {
    if tiff.len() < 8 {
        return 1;
    }
    let le = match &tiff[0..4] {
        [b'I', b'I', 0x2A, 0x00] => true,
        [b'M', b'M', 0x00, 0x2A] => false,
        _ => return 1,
    };
    let rd16 = |off: usize| -> u16 {
        let b = [tiff[off], tiff[off + 1]];
        if le { u16::from_le_bytes(b) } else { u16::from_be_bytes(b) }
    };
    let rd32 = |off: usize| -> u32 {
        let b = [tiff[off], tiff[off + 1], tiff[off + 2], tiff[off + 3]];
        if le { u32::from_le_bytes(b) } else { u32::from_be_bytes(b) }
    };
    let ifd0_off = rd32(4) as usize;
    if ifd0_off + 2 > tiff.len() {
        return 1;
    }
    let count = rd16(ifd0_off) as usize;
    let Some(end) = ifd0_off.checked_add(2).and_then(|v| v.checked_add(count.checked_mul(12)?)) else {
        return 1;
    };
    if end > tiff.len() {
        return 1;
    }
    for i in 0..count {
        let off = ifd0_off + 2 + i * 12;
        if rd16(off) == 0x0112 {
            let v = rd16(off + 8);
            if (1..=8).contains(&v) {
                return v;
            }
        }
    }
    1
}

/// Extracts an embedded JPEG thumbnail (IFD1 or IFD0 `0x0201`/`0x0202`) from TIFF-based RAW files
/// (ARW, CR2, NEF, DNG, PEF, SRW, etc.) using header-only file seeks (no full mmap or MakerNotes!).
pub fn extract_tiff_raw_thumbnail_jpeg(path: &Path) -> Option<(Vec<u8>, u16)> {
    let mut file = File::open(path).ok()?;
    let file_size = file.metadata().ok()?.len();
    if file_size < 64 {
        return None;
    }
    let mut hdr = [0u8; 8];
    file.read_exact(&mut hdr).ok()?;
    let le = match &hdr[0..4] {
        [b'I', b'I', 0x2A, 0x00] => true,
        [b'M', b'M', 0x00, 0x2A] => false,
        _ => return None,
    };
    let rd16 = |b: &[u8], off: usize| -> u16 {
        let a = [b[off], b[off + 1]];
        if le { u16::from_le_bytes(a) } else { u16::from_be_bytes(a) }
    };
    let rd32 = |b: &[u8], off: usize| -> u32 {
        let a = [b[off], b[off + 1], b[off + 2], b[off + 3]];
        if le { u32::from_le_bytes(a) } else { u32::from_be_bytes(a) }
    };

    let read_ifd = |f: &mut File, ifd_off: u64| -> Option<(Vec<[u8; 12]>, u64)> {
        if ifd_off == 0 || ifd_off + 2 > file_size {
            return None;
        }
        f.seek(SeekFrom::Start(ifd_off)).ok()?;
        let mut cbuf = [0u8; 2];
        f.read_exact(&mut cbuf).ok()?;
        let count = rd16(&cbuf, 0) as usize;
        if count == 0 || count > 256 {
            return None;
        }
        let body_len = count * 12 + 4;
        if ifd_off + 2 + body_len as u64 > file_size {
            return None;
        }
        let mut body = vec![0u8; body_len];
        f.read_exact(&mut body).ok()?;
        let mut entries = Vec::with_capacity(count);
        for i in 0..count {
            let mut e = [0u8; 12];
            e.copy_from_slice(&body[i * 12..(i + 1) * 12]);
            entries.push(e);
        }
        let next_ifd = u64::from(rd32(&body, count * 12));
        Some((entries, next_ifd))
    };

    let ifd0_off = u64::from(rd32(&hdr, 4));
    let (ifd0, ifd1_off) = read_ifd(&mut file, ifd0_off)?;

    let mut orient = 1u16;
    let mut ifd0_jpg_off = None;
    let mut ifd0_jpg_len = None;
    for e in &ifd0 {
        match rd16(e, 0) {
            0x0112 => {
                let v = rd16(e, 8);
                if (1..=8).contains(&v) {
                    orient = v;
                }
            }
            0x0201 => ifd0_jpg_off = Some(u64::from(rd32(e, 8))),
            0x0202 => ifd0_jpg_len = Some(u64::from(rd32(e, 8))),
            _ => {}
        }
    }

    // Prefer compact IFD1 thumbnail (typically 160x120, ~8-20 KB) over larger IFD0 preview.
    let mut candidates: Vec<(u64, u64)> = Vec::new();
    if ifd1_off > 0
        && let Some((ifd1, _)) = read_ifd(&mut file, ifd1_off)
    {
        let mut off1 = None;
        let mut len1 = None;
        for e in &ifd1 {
            match rd16(e, 0) {
                0x0201 => off1 = Some(u64::from(rd32(e, 8))),
                0x0202 => len1 = Some(u64::from(rd32(e, 8))),
                0x0112 if orient == 1 => {
                    let v = rd16(e, 8);
                    if (1..=8).contains(&v) {
                        orient = v;
                    }
                }
                _ => {}
            }
        }
        if let (Some(o), Some(l)) = (off1, len1)
            && l >= 512
            && l <= 2 * 1024 * 1024
            && o.checked_add(l).is_some_and(|e| e <= file_size)
        {
            candidates.push((o, l));
        }
    }
    if let (Some(o), Some(l)) = (ifd0_jpg_off, ifd0_jpg_len)
        && l >= 512
        && l <= 8 * 1024 * 1024
        && o.checked_add(l).is_some_and(|e| e <= file_size)
    {
        candidates.push((o, l));
    }

    for (off, len) in candidates {
        file.seek(SeekFrom::Start(off)).ok()?;
        let mut buf = vec![0u8; len as usize];
        if file.read_exact(&mut buf).is_ok()
            && buf.len() >= 3
            && buf[0] == 0xFF
            && buf[1] == 0xD8
            && buf[2] == 0xFF
        {
            return Some((buf, orient));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_real_cr3_header_and_previews() {
        let p = Path::new("test_assets/1L3A0076.CR3");
        if !p.exists() {
            return;
        }
        let idx = parse_cr3_header(p, true).expect("should parse CR3 header");
        assert!(idx.cmt1.is_some(), "CMT1 expected");
        assert!(idx.cmt2.is_some(), "CMT2 expected");
        let thmb = idx.thmb_jpeg.as_ref().expect("THMB expected");
        assert_eq!(&thmb[0..2], &[0xFF, 0xD8]);
        let prvw = idx.prvw.expect("PRVW expected");
        assert_eq!((prvw.width, prvw.height), (1620, 1080));
        let big = idx.preview_big.expect("PreviewBig expected");
        assert_eq!((big.width, big.height), (6960, 4640));
        assert!(idx.has_matching_progressive_prvw());
        let big_bytes = read_file_range(p, big.range).expect("read PreviewBig");
        assert_eq!(&big_bytes[0..3], &[0xFF, 0xD8, 0xFF]);
    }

    #[test]
    fn extracts_tiff_raw_thumbnail_from_real_arw() {
        let p = Path::new("test_assets/DSC00910.ARW");
        if !p.exists() {
            return;
        }
        let (jpg, orient) =
            extract_tiff_raw_thumbnail_jpeg(p).expect("should extract ARW TIFF thumbnail");
        assert_eq!(&jpg[0..3], &[0xFF, 0xD8, 0xFF]);
        assert!((1..=8).contains(&orient));
    }
}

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
pub struct IsomBoxSpan {
    pub typ: [u8; 4],
    pub payload_start: usize,
    pub end: usize,
}

pub fn next_isom_box(buf: &[u8], pos: usize, limit: usize) -> Option<IsomBoxSpan> {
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
    Some(IsomBoxSpan {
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
    while let Some(bx) = next_isom_box(buf, pos, buf.len()) {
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
    while let Some(bx) = next_isom_box(buf, pos, buf.len()) {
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
    while let Some(bx) = next_isom_box(buf, pos, buf.len()) {
        if &bx.typ == b"minf" {
            parse_minf(&buf[bx.payload_start..bx.end], out);
        }
        pos = bx.end;
    }
}

fn parse_minf(buf: &[u8], out: &mut TrakSample0) {
    let mut pos = 0usize;
    while let Some(bx) = next_isom_box(buf, pos, buf.len()) {
        if &bx.typ == b"stbl" {
            parse_stbl(&buf[bx.payload_start..bx.end], out);
        }
        pos = bx.end;
    }
}

fn parse_stbl(buf: &[u8], out: &mut TrakSample0) {
    let mut pos = 0usize;
    while let Some(bx) = next_isom_box(buf, pos, buf.len()) {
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
    while let Some(bx) = next_isom_box(&moov, mpos, moov.len()) {
        let p = &moov[bx.payload_start..bx.end];
        if &bx.typ == b"uuid" && p.len() > 16 && p[0..16] == CR3_DESC_UUID {
            let desc = &p[16..];
            let mut dpos = 0usize;
            while let Some(sub) = next_isom_box(desc, dpos, desc.len()) {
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

/// Detects classic TIFF byte order (`II\x2A\0` -> `Some(true)` LE, `MM\0\x2A` -> `Some(false)` BE).
#[inline]
pub fn tiff_byte_order(hdr: &[u8]) -> Option<bool> {
    if hdr.len() < 4 {
        return None;
    }
    match &hdr[0..4] {
        [b'I', b'I', 0x2A, 0x00] => Some(true),
        [b'M', b'M', 0x00, 0x2A] => Some(false),
        _ => None,
    }
}

#[inline]
pub fn read_tiff_u16(b: &[u8], off: usize, le: bool) -> u16 {
    let a = [b[off], b[off + 1]];
    if le { u16::from_le_bytes(a) } else { u16::from_be_bytes(a) }
}

#[inline]
pub fn read_tiff_u32(b: &[u8], off: usize, le: bool) -> u32 {
    let a = [b[off], b[off + 1], b[off + 2], b[off + 3]];
    if le { u32::from_le_bytes(a) } else { u32::from_be_bytes(a) }
}

#[inline]
fn read_tiff_i32(b: &[u8], off: usize, le: bool) -> i32 {
    let a = [b[off], b[off + 1], b[off + 2], b[off + 3]];
    if le { i32::from_le_bytes(a) } else { i32::from_be_bytes(a) }
}

/// Fast orientation-only reader from a standalone TIFF IFD0 blob (`CMT1` or TIFF header).
pub fn read_tiff_ifd0_orientation(tiff: &[u8]) -> u16 {
    if tiff.len() < 8 {
        return 1;
    }
    let Some(le) = tiff_byte_order(tiff) else {
        return 1;
    };
    let ifd0_off = read_tiff_u32(tiff, 4, le) as usize;
    if ifd0_off + 2 > tiff.len() {
        return 1;
    }
    let count = read_tiff_u16(tiff, ifd0_off, le) as usize;
    let Some(end) = ifd0_off
        .checked_add(2)
        .and_then(|v| v.checked_add(count.checked_mul(12)?))
    else {
        return 1;
    };
    if end > tiff.len() {
        return 1;
    }
    for i in 0..count {
        let off = ifd0_off + 2 + i * 12;
        if read_tiff_u16(tiff, off, le) == 0x0112 {
            let v = read_tiff_u16(tiff, off + 8, le);
            if (1..=8).contains(&v) {
                return v;
            }
        }
    }
    1
}

/// Seek-only TIFF IFD reader shared by thumbnail and preview extractors (zero full-file mmap).
struct TiffFileReader {
    file: File,
    file_size: u64,
    le: bool,
    ifd0_off: u64,
}

impl TiffFileReader {
    fn open(path: &Path) -> Option<Self> {
        let mut file = File::open(path).ok()?;
        let file_size = file.metadata().ok()?.len();
        if file_size < 64 {
            return None;
        }
        let mut hdr = [0u8; 8];
        file.read_exact(&mut hdr).ok()?;
        let le = tiff_byte_order(&hdr)?;
        let ifd0_off = u64::from(read_tiff_u32(&hdr, 4, le));
        Some(Self {
            file,
            file_size,
            le,
            ifd0_off,
        })
    }

    #[inline]
    fn rd16(&self, b: &[u8], off: usize) -> u16 {
        read_tiff_u16(b, off, self.le)
    }

    #[inline]
    fn rd32(&self, b: &[u8], off: usize) -> u32 {
        read_tiff_u32(b, off, self.le)
    }

    #[inline]
    fn rdi32(&self, b: &[u8], off: usize) -> i32 {
        read_tiff_i32(b, off, self.le)
    }

    fn read_ifd(&mut self, ifd_off: u64) -> Option<(Vec<[u8; 12]>, u64)> {
        if ifd_off == 0 || ifd_off + 2 > self.file_size {
            return None;
        }
        self.file.seek(SeekFrom::Start(ifd_off)).ok()?;
        let mut cbuf = [0u8; 2];
        self.file.read_exact(&mut cbuf).ok()?;
        let count = self.rd16(&cbuf, 0) as usize;
        if count == 0 || count > 256 {
            return None;
        }
        let body_len = count * 12 + 4;
        if ifd_off + 2 + body_len as u64 > self.file_size {
            return None;
        }
        let mut body = vec![0u8; body_len];
        self.file.read_exact(&mut body).ok()?;
        let mut entries = Vec::with_capacity(count);
        for i in 0..count {
            let mut e = [0u8; 12];
            e.copy_from_slice(&body[i * 12..(i + 1) * 12]);
            entries.push(e);
        }
        let next_ifd = u64::from(self.rd32(&body, count * 12));
        Some((entries, next_ifd))
    }

    fn read_ascii(&mut self, e: &[u8; 12]) -> Option<String> {
        let typ = self.rd16(e, 2);
        let cnt = self.rd32(e, 4) as usize;
        if typ != 2 || cnt == 0 || cnt > 256 {
            return None;
        }
        let bytes = if cnt <= 4 {
            e[8..8 + cnt].to_vec()
        } else {
            let off = u64::from(self.rd32(e, 8));
            if off.checked_add(cnt as u64)? > self.file_size {
                return None;
            }
            self.file.seek(SeekFrom::Start(off)).ok()?;
            let mut buf = vec![0u8; cnt];
            self.file.read_exact(&mut buf).ok()?;
            buf
        };
        let s = String::from_utf8_lossy(&bytes)
            .trim_end_matches('\0')
            .trim()
            .to_string();
        (!s.is_empty()).then_some(s)
    }

    fn read_urational(&mut self, e: &[u8; 12]) -> Option<(u32, u32)> {
        if self.rd16(e, 2) != 5 || self.rd32(e, 4) == 0 {
            return None;
        }
        let off = u64::from(self.rd32(e, 8));
        if off.checked_add(8)? > self.file_size {
            return None;
        }
        self.file.seek(SeekFrom::Start(off)).ok()?;
        let mut buf = [0u8; 8];
        self.file.read_exact(&mut buf).ok()?;
        Some((self.rd32(&buf, 0), self.rd32(&buf, 4)))
    }

    fn read_srational(&mut self, e: &[u8; 12]) -> Option<(i32, i32)> {
        if self.rd16(e, 2) != 10 || self.rd32(e, 4) == 0 {
            return None;
        }
        let off = u64::from(self.rd32(e, 8));
        if off.checked_add(8)? > self.file_size {
            return None;
        }
        self.file.seek(SeekFrom::Start(off)).ok()?;
        let mut buf = [0u8; 8];
        self.file.read_exact(&mut buf).ok()?;
        Some((self.rdi32(&buf, 0), self.rdi32(&buf, 4)))
    }

    /// Cheaply checks JPEG segment headers within `[off, off + len)` to accept only standard
    /// lossy DCT frames (SOF0/SOF1/SOF2) and reject lossless/sensor JPEG (SOF3, etc.) before
    /// reading the full payload.
    fn is_lossy_jpeg_candidate(&mut self, off: u64, len: u64) -> bool {
        let Some(cand_end) = off.checked_add(len).filter(|&e| len >= 4 && e <= self.file_size) else {
            return false;
        };
        if self.file.seek(SeekFrom::Start(off)).is_err() {
            return false;
        }
        let mut soi = [0u8; 2];
        if self.file.read_exact(&mut soi).is_err() || soi != [0xFF, 0xD8] {
            return false;
        }
        for _ in 0..128 {
            let Ok(cur) = self.file.stream_position() else {
                return false;
            };
            if cur >= cand_end {
                return false;
            }
            let Some((marker, payload_pos, payload_len)) = next_jpeg_segment(&mut self.file) else {
                return false;
            };
            let Some(seg_end) = payload_pos
                .checked_add(payload_len as u64)
                .filter(|&e| e <= cand_end)
            else {
                return false;
            };
            match marker {
                // Baseline / Extended / Progressive DCT (standard lossy JPEG previews).
                0xC0..=0xC2 => return true,
                // Lossless (SOF3/7/11/15), differential, or arithmetic SOF markers (e.g. CR2/DNG RAW).
                0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF => return false,
                _ => {
                    if self.file.seek(SeekFrom::Start(seg_end)).is_err() {
                        return false;
                    }
                }
            }
        }
        false
    }

    fn read_jpeg_candidate(&mut self, off: u64, len: u64) -> Option<Vec<u8>> {
        if !self.is_lossy_jpeg_candidate(off, len) {
            return None;
        }
        self.file.seek(SeekFrom::Start(off)).ok()?;
        let mut buf = vec![0u8; len as usize];
        self.file.read_exact(&mut buf).ok()?;
        Some(buf)
    }
}

/// Extracts an embedded JPEG thumbnail (IFD1 or IFD0 `0x0201`/`0x0202`) from TIFF-based RAW files
/// (ARW, CR2, NEF, DNG, PEF, SRW, etc.) using header-only file seeks (no full mmap or MakerNotes!).
pub fn extract_tiff_raw_thumbnail_jpeg(path: &Path) -> Option<(Vec<u8>, u16)> {
    let mut r = TiffFileReader::open(path)?;
    let (ifd0, ifd1_off) = r.read_ifd(r.ifd0_off)?;

    let mut orient = 1u16;
    let mut ifd0_jpg_off = None;
    let mut ifd0_jpg_len = None;
    for e in &ifd0 {
        match r.rd16(e, 0) {
            0x0112 => {
                let v = r.rd16(e, 8);
                if (1..=8).contains(&v) {
                    orient = v;
                }
            }
            0x0201 => ifd0_jpg_off = Some(u64::from(r.rd32(e, 8))),
            0x0202 => ifd0_jpg_len = Some(u64::from(r.rd32(e, 8))),
            _ => {}
        }
    }

    // Prefer compact IFD1 thumbnail (typically 160x120, ~8-20 KB) over larger IFD0 preview.
    let mut candidates: Vec<(u64, u64)> = Vec::new();
    if ifd1_off > 0
        && let Some((ifd1, _)) = r.read_ifd(ifd1_off)
    {
        let mut off1 = None;
        let mut len1 = None;
        for e in &ifd1 {
            match r.rd16(e, 0) {
                0x0201 => off1 = Some(u64::from(r.rd32(e, 8))),
                0x0202 => len1 = Some(u64::from(r.rd32(e, 8))),
                0x0112 if orient == 1 => {
                    let v = r.rd16(e, 8);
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
        {
            candidates.push((o, l));
        }
    }
    if let (Some(o), Some(l)) = (ifd0_jpg_off, ifd0_jpg_len)
        && l >= 512
        && l <= 8 * 1024 * 1024
    {
        candidates.push((o, l));
    }

    for (off, len) in candidates {
        if let Some(buf) = r.read_jpeg_candidate(off, len) {
            return Some((buf, orient));
        }
    }
    None
}

/// Header-only extracted full-size embedded JPEG preview + seek-only EXIF metadata from
/// TIFF-based RAW files (ARW, CR2, NEF, NRW, DNG, PEF, SRW, ORF, RW2, etc.).
pub struct TiffRawPreview {
    pub jpeg_bytes: Vec<u8>,
    pub file_size: u64,
    pub orientation: u16,
    pub make: Option<String>,
    pub model: Option<String>,
    pub lens: Option<String>,
    pub date_time: Option<String>,
    pub focal_length: Option<(u32, u32)>,
    pub fnumber: Option<(u32, u32)>,
    pub exposure_time: Option<(u32, u32)>,
    pub iso: Option<u32>,
    pub exposure_bias: Option<(i32, i32)>,
}

/// Extracts the largest embedded JPEG preview and basic camera EXIF tags from a TIFF-based RAW
/// file (Sony ARW, Canon CR2, Nikon NEF/NRW, DNG, PEF, SRW, etc.) using ONLY minimal file seeks
/// — zero full-file mmap, zero `rawler` `cameras.toml` init, zero MakerNotes decryption!
pub fn extract_tiff_raw_preview_jpeg(path: &Path) -> Option<TiffRawPreview> {
    let mut r = TiffFileReader::open(path)?;

    let mut orient = 1u16;
    let mut make = None;
    let mut model = None;
    let mut lens = None;
    let mut date_time = None;
    let mut date_orig = None;
    let mut focal_length = None;
    let mut fnumber = None;
    let mut exposure_time = None;
    let mut iso = None;
    let mut exposure_bias = None;
    let mut exif_ifd_off = 0u64;

    // Walk IFD chain (IFD0, IFD1, IFD2) + SubIFDs (0x014A) up to 16 IFDs total.
    let mut to_visit: Vec<u64> = vec![r.ifd0_off];
    let mut visited: Vec<u64> = Vec::with_capacity(16);
    let mut candidates: Vec<(u64, u64)> = Vec::new();

    while let Some(ifd_off) = to_visit.pop() {
        if ifd_off == 0 || visited.len() >= 16 || visited.contains(&ifd_off) {
            continue;
        }
        visited.push(ifd_off);
        let is_ifd0 = visited.len() == 1;
        let Some((entries, next_ifd)) = r.read_ifd(ifd_off) else {
            continue;
        };
        if next_ifd > 0 && visited.len() < 12 {
            to_visit.push(next_ifd);
        }

        let mut jpg_off = None;
        let mut jpg_len = None;
        let mut strip_off = None;
        let mut strip_len = None;
        let mut compression = 0u16;
        let mut photometric = 0u16;

        for e in &entries {
            match r.rd16(e, 0) {
                0x0103 => compression = r.rd16(e, 8),
                0x0106 => photometric = r.rd16(e, 8),
                0x0111 if r.rd32(e, 4) == 1 => strip_off = Some(u64::from(r.rd32(e, 8))),
                0x0117 if r.rd32(e, 4) == 1 => strip_len = Some(u64::from(r.rd32(e, 8))),
                0x0201 => jpg_off = Some(u64::from(r.rd32(e, 8))),
                0x0202 => jpg_len = Some(u64::from(r.rd32(e, 8))),
                0x0112 => {
                    let v = r.rd16(e, 8);
                    if (1..=8).contains(&v) && (is_ifd0 || orient == 1) {
                        orient = v;
                    }
                }
                0x010F if make.is_none() => make = r.read_ascii(e),
                0x0110 if model.is_none() => model = r.read_ascii(e),
                0x0132 if date_time.is_none() => date_time = r.read_ascii(e),
                0x8769 if exif_ifd_off == 0 => exif_ifd_off = u64::from(r.rd32(e, 8)),
                0x014A => {
                    // SubIFDs: 1 inline LONG/IFD or array of LONG/IFD offsets.
                    let cnt = r.rd32(e, 4) as usize;
                    if cnt == 1 {
                        let sub = u64::from(r.rd32(e, 8));
                        if sub > 0 {
                            to_visit.push(sub);
                        }
                    } else if cnt > 1 && cnt <= 8 {
                        let arr_off = u64::from(r.rd32(e, 8));
                        if arr_off
                            .checked_add((cnt * 4) as u64)
                            .is_some_and(|end| end <= r.file_size)
                            && r.file.seek(SeekFrom::Start(arr_off)).is_ok()
                        {
                            let mut abuf = vec![0u8; cnt * 4];
                            if r.file.read_exact(&mut abuf).is_ok() {
                                for i in 0..cnt {
                                    let sub = u64::from(r.rd32(&abuf, i * 4));
                                    if sub > 0 {
                                        to_visit.push(sub);
                                    }
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }

        // Skip CFA (32803) and LinearRaw (34892) sensor IFDs while keeping their metadata/SubIFDs.
        let is_raw_sensor_ifd = matches!(photometric, 32803 | 34892);
        if !is_raw_sensor_ifd {
            if let (Some(o), Some(l)) = (jpg_off, jpg_len)
                && l >= 16 * 1024
                && l <= MAX_JPEG_BYTES
                && o.checked_add(l).is_some_and(|end| end <= r.file_size)
            {
                candidates.push((o, l));
            }
            // Canon CR2 & some NEF/DNG store full-size JPEG preview as a single strip with Compression 6 or 7.
            if (compression == 6 || compression == 7)
                && let (Some(o), Some(l)) = (strip_off, strip_len)
                && l >= 32 * 1024
                && l <= MAX_JPEG_BYTES
                && o.checked_add(l).is_some_and(|end| end <= r.file_size)
            {
                candidates.push((o, l));
            }
        }
    }

    // Sort candidates largest-first so we always pick the full-res preview (e.g. 1616x1080 or 6000x4000)
    // instead of a tiny 160x120 thumbnail!
    candidates.sort_by(|a, b| b.1.cmp(&a.1));

    let jpeg_bytes = candidates
        .into_iter()
        .find_map(|(off, len)| r.read_jpeg_candidate(off, len))?;

    // Parse ExifIFD (0x8769) via seek-only reads (< 0.1 ms) for Info HUD & titlebar date.
    if exif_ifd_off > 0
        && let Some((exif_entries, _)) = r.read_ifd(exif_ifd_off)
    {
        for e in &exif_entries {
            match r.rd16(e, 0) {
                0x829A if exposure_time.is_none() => exposure_time = r.read_urational(e),
                0x829D if fnumber.is_none() => fnumber = r.read_urational(e),
                0x8827 if iso.is_none() => {
                    let typ = r.rd16(e, 2);
                    let v = if typ == 3 {
                        u32::from(r.rd16(e, 8))
                    } else if typ == 4 {
                        r.rd32(e, 8)
                    } else {
                        0
                    };
                    if v > 0 {
                        iso = Some(v);
                    }
                }
                0x9003 if date_orig.is_none() => date_orig = r.read_ascii(e),
                0x9204 if exposure_bias.is_none() => exposure_bias = r.read_srational(e),
                0x920A if focal_length.is_none() => focal_length = r.read_urational(e),
                0xA434 if lens.is_none() => lens = r.read_ascii(e),
                _ => {}
            }
        }
    }

    Some(TiffRawPreview {
        jpeg_bytes,
        file_size: r.file_size,
        orientation: orient,
        make,
        model,
        lens,
        date_time: date_orig.or(date_time),
        focal_length,
        fnumber,
        exposure_time,
        iso,
        exposure_bias,
    })
}

/// Reads the next JPEG marker segment `(marker, payload_pos, payload_len)` before SOS/EOI.
pub fn next_jpeg_segment(file: &mut File) -> Option<(u8, u64, usize)> {
    let mut byte = [0u8; 1];
    let mut len_buf = [0u8; 2];
    // Fill bytes and markers without content are rare; reading them one by one is slow.
    let mut bytes_left = 256;
    let mut next_byte = || {
        bytes_left -= 1;
        (bytes_left > 0 && file.read_exact(&mut byte).is_ok()).then_some(byte[0])
    };
    let marker = loop {
        if next_byte()? != 0xFF {
            return None;
        }
        let mut marker = 0xFF;
        while marker == 0xFF {
            marker = next_byte()?;
        }
        if marker == 0xDA || marker == 0xD9 {
            return None;
        }
        if !(0xD0..=0xD8).contains(&marker) && marker != 0x01 {
            break marker;
        }
    };
    file.read_exact(&mut len_buf).ok()?;
    let seg_len = u16::from_be_bytes(len_buf) as usize;
    if seg_len < 2 {
        return None;
    }
    let payload_pos = file.stream_position().ok()?;
    Some((marker, payload_pos, seg_len - 2))
}

/// Extracted CIPA DC-007 Multi-Picture Format (`APP2 "MPF\0"`) embedded HD preview JPEG
/// (typically 1616×1080 or 1620×1080, ~200–350 KB, decodes in ~5 ms instead of ~90 ms!).
pub struct JpegMpfPreview {
    pub jpeg_bytes: Vec<u8>,
    pub file_size: u64,
    pub orientation: u16,
}

/// Scans ONLY the JPEG `APPn` header segments (zero full-file read!) for a CIPA DC-007
/// `APP2 "MPF\0"` embedded HD preview image (standard in Sony, Canon, Nikon, Fuji, Olympus,
/// Panasonic, and modern smartphone camera JPEGs), plus `APP1 Exif` orientation.
pub fn extract_jpeg_mpf_preview(path: &Path) -> Option<JpegMpfPreview> {
    let mut file = File::open(path).ok()?;
    let file_size = file.metadata().ok()?.len();
    // Small JPEGs (< 1 MB) already decode in < 10 ms natively; no need for MPF.
    if file_size < 1_000_000 {
        return None;
    }

    let mut soi = [0u8; 2];
    file.read_exact(&mut soi).ok()?;
    if soi != [0xFF, 0xD8] {
        return None;
    }

    let mut orient = 1u16;
    let mut mpf_preview: Option<(u64, u64)> = None;

    for _ in 0..64 {
        let Some((marker, payload_pos, payload_len)) = next_jpeg_segment(&mut file) else {
            break;
        };

        if marker == 0xE1 && orient == 1 && payload_len >= 14 && payload_len <= 1024 * 1024 {
            let mut hdr = [0u8; 6];
            if file.read_exact(&mut hdr).is_ok() && &hdr == b"Exif\0\0" {
                let tiff_len = (payload_len - 6).min(65_536);
                let mut tiff = vec![0u8; tiff_len];
                if file.read_exact(&mut tiff).is_ok() {
                    orient = read_tiff_ifd0_orientation(&tiff);
                }
            }
            file.seek(SeekFrom::Start(payload_pos + payload_len as u64)).ok()?;
        } else if marker == 0xE2 && mpf_preview.is_none() && payload_len >= 40 && payload_len <= 65_536 {
            let mut payload = vec![0u8; payload_len];
            file.read_exact(&mut payload).ok()?;
            if payload.starts_with(b"MPF\0") {
                let mpf_base = payload_pos + 4;
                let tiff = &payload[4..];
                if tiff.len() >= 12
                    && let Some(le) = tiff_byte_order(tiff)
                {
                    let rd16 = |off: usize| -> Option<u16> {
                        (off + 2 <= tiff.len()).then(|| read_tiff_u16(tiff, off, le))
                    };
                    let rd32 = |off: usize| -> Option<u32> {
                        (off + 4 <= tiff.len()).then(|| read_tiff_u32(tiff, off, le))
                    };
                    if let Some(ifd_off) = rd32(4).map(|v| v as usize)
                        && let Some(count) = rd16(ifd_off).map(|v| v as usize)
                    {
                        let mut num_imgs = 0usize;
                        let mut entries_off = 0usize;
                        for i in 0..count.min(32) {
                            let eo = ifd_off + 2 + i * 12;
                            let Some(tag) = rd16(eo) else { break };
                            if tag == 0xB001 {
                                num_imgs = rd32(eo + 8).unwrap_or(0) as usize;
                            } else if tag == 0xB002 {
                                entries_off = rd32(eo + 8).unwrap_or(0) as usize;
                            }
                        }
                        if num_imgs >= 2 && entries_off > 0 {
                            let mut best: Option<(u64, u64)> = None;
                            // Skip entry 0 (primary full-res image); inspect embedded previews.
                            for idx in 1..num_imgs.min(16) {
                                let mo = entries_off + idx * 16;
                                let (Some(attr), Some(sz), Some(rel_off)) =
                                    (rd32(mo), rd32(mo + 4), rd32(mo + 8))
                                else {
                                    break;
                                };
                                let mp_type = attr & 0x00FF_FFFF;
                                // Prefer Large Thumbnail Class 2 (Full HD) / Class 1 (VGA).
                                let is_preview = mp_type == 0x010002 || mp_type == 0x010001;
                                let abs_off = mpf_base.saturating_add(u64::from(rel_off));
                                let size_u64 = u64::from(sz);
                                if is_preview
                                    && size_u64 >= 16 * 1024
                                    && size_u64 <= 4 * 1024 * 1024
                                    && abs_off
                                        .checked_add(size_u64)
                                        .is_some_and(|e| e <= file_size)
                                    && best.is_none_or(|(_, bsz)| size_u64 > bsz)
                                {
                                    best = Some((abs_off, size_u64));
                                }
                            }
                            mpf_preview = best;
                        }
                    }
                }
            }
        } else {
            file.seek(SeekFrom::Start(payload_pos + payload_len as u64)).ok()?;
        }

        if mpf_preview.is_some() && orient != 1 {
            break;
        }
    }

    let (off, len) = mpf_preview?;
    file.seek(SeekFrom::Start(off)).ok()?;
    let mut buf = vec![0u8; len as usize];
    file.read_exact(&mut buf).ok()?;
    if buf.len() >= 3 && buf[0] == 0xFF && buf[1] == 0xD8 && buf[2] == 0xFF {
        Some(JpegMpfPreview {
            jpeg_bytes: buf,
            file_size,
            orientation: orient,
        })
    } else {
        None
    }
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

    fn write_tiff_entry(buf: &mut Vec<u8>, tag: u16, typ: u16, count: u32, val: u32) {
        buf.extend_from_slice(&tag.to_le_bytes());
        buf.extend_from_slice(&typ.to_le_bytes());
        buf.extend_from_slice(&count.to_le_bytes());
        buf.extend_from_slice(&val.to_le_bytes());
    }

    fn make_fake_jpeg(sof_marker: u8, total_len: usize, tag_byte: u8) -> Vec<u8> {
        let mut j = Vec::with_capacity(total_len);
        j.extend_from_slice(&[0xFF, 0xD8]); // SOI
        j.extend_from_slice(&[0xFF, 0xC4, 0x00, 0x04, 0x00, 0x00]); // DHT
        j.extend_from_slice(&[0xFF, sof_marker, 0x00, 0x08, 0x08, 0x00, 0x10, 0x00, 0x10, tag_byte]);
        j.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x04, 0x00, 0x00]); // SOS
        j.resize(total_len.saturating_sub(2), tag_byte);
        j.extend_from_slice(&[0xFF, 0xD9]); // EOI
        j
    }

    #[test]
    fn tiff_preview_skips_cfa_linearraw_and_lossless_sof3_strips() {
        // Synthesize a little-endian TIFF with:
        // - IFD0: 36 KiB lossy SOF0 preview strip (should be selected) + SubIFDs -> [SubIFD1, SubIFD2, SubIFD3]
        // - SubIFD1: 64 KiB CFA (Photometric=32803) with SOF0 bytes (must be skipped)
        // - SubIFD2: 68 KiB LinearRaw (Photometric=34892) with SOF0 bytes (must be skipped)
        // - SubIFD3: 80 KiB CR2-style sensor strip (Compression=6, no CFA tag) with SOF3 lossless JPEG (must be rejected)
        let preview_jpg = make_fake_jpeg(0xC0, 36 * 1024, 0x11);
        let cfa_payload = make_fake_jpeg(0xC0, 64 * 1024, 0x22);
        let lin_payload = make_fake_jpeg(0xC0, 68 * 1024, 0x33);
        let sof3_payload = make_fake_jpeg(0xC3, 80 * 1024, 0x44);

        let mut tiff = Vec::new();
        // TIFF header: II, 42, IFD0 offset = 8
        tiff.extend_from_slice(b"II\x2A\x00");
        tiff.extend_from_slice(&8u32.to_le_bytes());

        // Reserve space for IFD0 (5 entries: 2 + 5*12 + 4 = 66 bytes), SubIFDs array (12 bytes),
        // SubIFD1 (4 entries: 54 bytes), SubIFD2 (4 entries: 54 bytes), SubIFD3 (3 entries: 42 bytes).
        let subifd_arr_off = 8u32 + 66;
        let subifd1_off = subifd_arr_off + 12;
        let subifd2_off = subifd1_off + 54;
        let subifd3_off = subifd2_off + 54;
        let data_start = subifd3_off + 42;

        let preview_off = data_start;
        let cfa_off = preview_off + preview_jpg.len() as u32;
        let lin_off = cfa_off + cfa_payload.len() as u32;
        let sof3_off = lin_off + lin_payload.len() as u32;

        // IFD0
        tiff.extend_from_slice(&5u16.to_le_bytes());
        write_tiff_entry(&mut tiff, 0x0103, 3, 1, 6); // Compression = 6 (JPEG)
        write_tiff_entry(&mut tiff, 0x0106, 3, 1, 6); // Photometric = YCbCr
        write_tiff_entry(&mut tiff, 0x0111, 4, 1, preview_off);
        write_tiff_entry(&mut tiff, 0x0117, 4, 1, preview_jpg.len() as u32);
        write_tiff_entry(&mut tiff, 0x014A, 4, 3, subifd_arr_off);
        tiff.extend_from_slice(&0u32.to_le_bytes());

        // SubIFDs array
        tiff.extend_from_slice(&subifd1_off.to_le_bytes());
        tiff.extend_from_slice(&subifd2_off.to_le_bytes());
        tiff.extend_from_slice(&subifd3_off.to_le_bytes());

        // SubIFD1 (CFA = 32803)
        tiff.extend_from_slice(&4u16.to_le_bytes());
        write_tiff_entry(&mut tiff, 0x0103, 3, 1, 7);
        write_tiff_entry(&mut tiff, 0x0106, 3, 1, 32803);
        write_tiff_entry(&mut tiff, 0x0111, 4, 1, cfa_off);
        write_tiff_entry(&mut tiff, 0x0117, 4, 1, cfa_payload.len() as u32);
        tiff.extend_from_slice(&0u32.to_le_bytes());

        // SubIFD2 (LinearRaw = 34892)
        tiff.extend_from_slice(&4u16.to_le_bytes());
        write_tiff_entry(&mut tiff, 0x0103, 3, 1, 7);
        write_tiff_entry(&mut tiff, 0x0106, 3, 1, 34892);
        write_tiff_entry(&mut tiff, 0x0111, 4, 1, lin_off);
        write_tiff_entry(&mut tiff, 0x0117, 4, 1, lin_payload.len() as u32);
        tiff.extend_from_slice(&0u32.to_le_bytes());

        // SubIFD3 (CR2-like lossless SOF3 strip with no Photometric tag)
        tiff.extend_from_slice(&3u16.to_le_bytes());
        write_tiff_entry(&mut tiff, 0x0103, 3, 1, 6);
        write_tiff_entry(&mut tiff, 0x0111, 4, 1, sof3_off);
        write_tiff_entry(&mut tiff, 0x0117, 4, 1, sof3_payload.len() as u32);
        tiff.extend_from_slice(&0u32.to_le_bytes());

        assert_eq!(tiff.len() as u32, data_start);
        tiff.extend_from_slice(&preview_jpg);
        tiff.extend_from_slice(&cfa_payload);
        tiff.extend_from_slice(&lin_payload);
        tiff.extend_from_slice(&sof3_payload);

        let tmp = std::env::temp_dir().join(format!(
            "imgview_cr2_sof3_test_{}.dng",
            std::process::id()
        ));
        std::fs::write(&tmp, &tiff).unwrap();
        let extracted = extract_tiff_raw_preview_jpeg(&tmp);
        let _ = std::fs::remove_file(&tmp);

        let preview = extracted.expect("should pick the valid SOF0 preview");
        assert_eq!(preview.jpeg_bytes.len(), preview_jpg.len());
        assert_eq!(preview.jpeg_bytes, preview_jpg);
    }
}

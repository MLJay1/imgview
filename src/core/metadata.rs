use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
#[cfg(windows)]
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Instant;
#[cfg(windows)]
use windows::Win32::Foundation::{CloseHandle, FILETIME, INVALID_HANDLE_VALUE};
#[cfg(windows)]
use windows::Win32::Storage::FileSystem::{
    CreateFileW, GetFileTime, MoveFileExW, ReplaceFileW, SetFileTime, FILE_ATTRIBUTE_NORMAL,
    FILE_GENERIC_READ, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_WRITE_ATTRIBUTES,
    MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, OPEN_EXISTING, REPLACE_FILE_FLAGS,
};
#[cfg(windows)]
use windows::Win32::UI::Shell::{SHChangeNotify, SHCNE_UPDATEITEM, SHCNF_PATHW};
#[cfg(windows)]
use windows::core::PCWSTR;

/// PickLabel values following the digiKam / XMP-digiKam standard.
pub const PICK_NONE: u8 = 0;
pub const PICK_REJECTED: u8 = 1;
pub const PICK_ACCEPTED: u8 = 3;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ImageRatingMeta {
    /// 0 = unrated, 1..=5 = stars.
    pub rating: u8,
    /// 0 = none, 1 = rejected, 3 = accepted (`XMP-digiKam:PickLabel`).
    pub pick_label: u8,
}

impl ImageRatingMeta {
    pub fn format_stars(self) -> Option<String> {
        let r = self.rating.min(5) as usize;
        if r == 0 {
            None
        } else {
            let mut s = String::with_capacity(15);
            for _ in 0..r {
                s.push('★');
            }
            for _ in r..5 {
                s.push('☆');
            }
            Some(s)
        }
    }

    pub fn format_flag(self) -> Option<&'static str> {
        match self.pick_label {
            PICK_ACCEPTED => Some("Accepted"),
            PICK_REJECTED => Some("Rejected"),
            _ => None,
        }
    }
}

#[inline]
pub fn rating_to_percent(rating: u8) -> u16 {
    match rating {
        0 => 0,
        1 => 1,
        2 => 25,
        3 => 50,
        4 => 75,
        _ => 99,
    }
}

#[inline]
pub fn percent_to_rating(pct: u16) -> u8 {
    match pct {
        0 => 0,
        1..=12 => 1,
        13..=37 => 2,
        38..=62 => 3,
        63..=87 => 4,
        _ => 5,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ContainerKind {
    Jpeg,
    Png,
    Webp,
    JxlBare,
    JxlContainer,
    Unsupported,
}

fn detect_container(bytes: &[u8]) -> ContainerKind {
    if bytes.len() >= 2 && bytes[0] == 0xFF && bytes[1] == 0xD8 {
        ContainerKind::Jpeg
    } else if bytes.len() >= 8 && &bytes[0..8] == b"\x89PNG\r\n\x1a\n" {
        ContainerKind::Png
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        ContainerKind::Webp
    } else if bytes.len() >= 2 && bytes[0] == 0xFF && bytes[1] == 0x0A {
        ContainerKind::JxlBare
    } else if bytes.len() >= 12
        && bytes[0..12] == [0x00, 0x00, 0x00, 0x0C, 0x4A, 0x58, 0x4C, 0x20, 0x0D, 0x0A, 0x87, 0x0A]
    {
        ContainerKind::JxlContainer
    } else {
        ContainerKind::Unsupported
    }
}

pub fn supports_embedded_metadata(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "jpg" | "jpeg" | "jpe" | "jfif" | "png" | "apng" | "webp" | "jxl"
    )
}

fn find_existing_sidecar(path: &Path) -> Option<PathBuf> {
    let stem_sidecar = path.with_extension("xmp");
    if stem_sidecar.is_file() {
        return Some(stem_sidecar);
    }
    let mut appended = path.as_os_str().to_os_string();
    appended.push(".xmp");
    let full_sidecar = PathBuf::from(appended);
    if full_sidecar.is_file() {
        return Some(full_sidecar);
    }
    None
}

fn target_sidecar_path(path: &Path) -> PathBuf {
    find_existing_sidecar(path).unwrap_or_else(|| path.with_extension("xmp"))
}

// ============================================================================
// XMP Parsing & Non-Destructive XML Patching
// ============================================================================

const NS_XMP: &str = r#"xmlns:xmp="http://ns.adobe.com/xap/1.0/""#;
const NS_MS_PHOTO: &str = r#"xmlns:MicrosoftPhoto="http://ns.microsoft.com/photo/1.0""#;
const NS_DIGIKAM: &str = r#"xmlns:digiKam="http://www.digikam.org/ns/1.0/""#;

fn extract_xml_value(xml: &str, name: &str) -> Option<String> {
    // 1. Check attribute form: `<ws>name="val"` or `<ws>name='val'`
    for quote in ['"', '\''] {
        let needle = format!("{name}={quote}");
        let mut search = 0usize;
        while let Some(rel) = xml[search..].find(&needle) {
            let pos = search + rel;
            let boundary_ok = pos == 0 || xml.as_bytes()[pos - 1].is_ascii_whitespace();
            if boundary_ok {
                let rest = &xml[pos + needle.len()..];
                if let Some(end) = rest.find(quote) {
                    return Some(rest[..end].trim().to_string());
                }
                break;
            }
            search = pos + needle.len();
        }
    }
    // 2. Check element form: `<name ...>val</name>` or `<name>val</name>`
    let open = format!("<{name}");
    let close = format!("</{name}>");
    let mut search = 0usize;
    while let Some(rel) = xml[search..].find(&open) {
        let start = search + rel;
        let after = &xml[start + open.len()..];
        let next_ch = after.chars().next();
        if matches!(next_ch, Some('>' | ' ' | '\t' | '\r' | '\n')) {
            if let Some(gt) = after.find('>') {
                let body = &after[gt + 1..];
                if let Some(end) = body.find(&close) {
                    return Some(body[..end].trim().to_string());
                }
            }
            break;
        }
        search = start + open.len();
    }
    None
}

pub fn parse_xmp_meta(xmp: &str) -> ImageRatingMeta {
    let mut meta = ImageRatingMeta::default();
    if let Some(r_str) = extract_xml_value(xmp, "xmp:Rating")
        && let Ok(v) = r_str.parse::<i32>()
    {
        meta.rating = v.clamp(0, 5) as u8;
    } else if let Some(p_str) = extract_xml_value(xmp, "MicrosoftPhoto:Rating")
        && let Ok(v) = p_str.parse::<u16>()
    {
        meta.rating = percent_to_rating(v);
    }

    if let Some(p_str) = extract_xml_value(xmp, "digiKam:PickLabel")
        && let Ok(v) = p_str.parse::<u8>()
    {
        meta.pick_label = match v {
            PICK_REJECTED => PICK_REJECTED,
            PICK_ACCEPTED => PICK_ACCEPTED,
            _ => PICK_NONE,
        };
    }
    meta
}

fn strip_xml_element(xml: &str, tag: &str) -> String {
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let mut out = xml.to_string();
    let mut search = 0usize;
    while let Some(rel) = out[search..].find(&open) {
        let start = search + rel;
        let after = &out[start + open.len()..];
        let next_ch = after.chars().next();
        if !matches!(next_ch, Some('>' | ' ' | '\t' | '\r' | '\n' | '/')) {
            search = start + open.len();
            continue;
        }
        if let Some(end_rel) = after.find(&close) {
            let end = start + open.len() + end_rel + close.len();
            out.replace_range(start..end, "");
            search = start;
        } else if let Some(gt) = after.find('>') {
            let end = start + open.len() + gt + 1;
            out.replace_range(start..end, "");
            search = start;
        } else {
            break;
        }
    }
    out
}

fn strip_xml_attr(tag_head: &str, attr: &str) -> String {
    let mut out = tag_head.to_string();
    loop {
        let mut found = None;
        for quote in ['"', '\''] {
            let needle = format!("{attr}={quote}");
            if let Some(pos) = out.find(&needle) {
                // Include one leading whitespace char if present so we don't accumulate spaces.
                let start = if pos > 0 && out.as_bytes()[pos - 1].is_ascii_whitespace() {
                    pos - 1
                } else {
                    pos
                };
                let val_start = pos + needle.len();
                if let Some(end_rel) = out[val_start..].find(quote) {
                    found = Some((start, val_start + end_rel + 1));
                    break;
                }
            }
        }
        if let Some((s, e)) = found {
            out.replace_range(s..e, "");
        } else {
            break;
        }
    }
    out
}

/// Non-destructively patches `xmp:Rating`, `MicrosoftPhoto:Rating`, and `digiKam:PickLabel`
/// inside an existing XMP packet while preserving all other namespaces and tags (Lightroom,
/// Camera Raw, EXIF, IPTC, keywords, etc.). Creates a clean standard XMP packet if none exists.
pub fn patch_xmp_packet(existing: Option<&str>, meta: ImageRatingMeta) -> String {
    let r = meta.rating.min(5);
    let pct = rating_to_percent(r);
    let pick = match meta.pick_label {
        PICK_REJECTED => PICK_REJECTED,
        PICK_ACCEPTED => PICK_ACCEPTED,
        _ => PICK_NONE,
    };

    if let Some(raw) = existing
        && raw.contains("<rdf:Description")
    {
        let mut xml = strip_xml_element(raw, "xmp:Rating");
        xml = strip_xml_element(&xml, "MicrosoftPhoto:Rating");
        xml = strip_xml_element(&xml, "digiKam:PickLabel");

        if let Some(desc_start) = xml.find("<rdf:Description")
            && let Some(gt_rel) = xml[desc_start..].find('>')
        {
            let desc_end = desc_start + gt_rel + 1;
            let raw_head = &xml[desc_start..desc_end];
            let self_closing = raw_head.ends_with("/>");
            let suffix_len = if self_closing { 2 } else { 1 };
            let head_body = &raw_head[..raw_head.len() - suffix_len];

            let mut cleaned = strip_xml_attr(head_body, "xmp:Rating");
            cleaned = strip_xml_attr(&cleaned, "MicrosoftPhoto:Rating");
            cleaned = strip_xml_attr(&cleaned, "digiKam:PickLabel");

            if !xml.contains("xmlns:xmp=") {
                cleaned.push(' ');
                cleaned.push_str(NS_XMP);
            }
            if !xml.contains("xmlns:MicrosoftPhoto=") {
                cleaned.push(' ');
                cleaned.push_str(NS_MS_PHOTO);
            }
            if !xml.contains("xmlns:digiKam=") {
                cleaned.push(' ');
                cleaned.push_str(NS_DIGIKAM);
            }

            cleaned.push_str(&format!(
                r#" xmp:Rating="{r}" MicrosoftPhoto:Rating="{pct}" digiKam:PickLabel="{pick}""#
            ));
            cleaned.push_str(if self_closing { "/>" } else { ">" });

            xml.replace_range(desc_start..desc_end, &cleaned);
            return xml;
        }
    }

    format!(
        "<?xpacket begin=\"\u{FEFF}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\n\
         <x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\n\
         \x20<rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\n\
         \x20\x20<rdf:Description rdf:about=\"\" {NS_XMP} {NS_MS_PHOTO} {NS_DIGIKAM} \
         xmp:Rating=\"{r}\" MicrosoftPhoto:Rating=\"{pct}\" digiKam:PickLabel=\"{pick}\"/>\n\
         \x20</rdf:RDF>\n\
         </x:xmpmeta>\n\
         <?xpacket end=\"w\"?>"
    )
}

// ============================================================================
// Zero-Offset-Shift EXIF TIFF IFD0 Reader & Patcher (preserves MakerNotes!)
// ============================================================================

const TAG_EXIF_RATING: u16 = 0x4746;
const TAG_EXIF_RATING_PERCENT: u16 = 0x4749;
const TIFF_TYPE_SHORT: u16 = 3;

#[inline]
fn read_u16_e(buf: &[u8], off: usize, le: bool) -> u16 {
    let b = [buf[off], buf[off + 1]];
    if le {
        u16::from_le_bytes(b)
    } else {
        u16::from_be_bytes(b)
    }
}

#[inline]
fn read_u32_e(buf: &[u8], off: usize, le: bool) -> u32 {
    let b = [buf[off], buf[off + 1], buf[off + 2], buf[off + 3]];
    if le {
        u32::from_le_bytes(b)
    } else {
        u32::from_be_bytes(b)
    }
}

#[inline]
fn write_u16_e(buf: &mut [u8], off: usize, val: u16, le: bool) {
    let b = if le {
        val.to_le_bytes()
    } else {
        val.to_be_bytes()
    };
    buf[off..off + 2].copy_from_slice(&b);
}

#[inline]
fn write_u32_e(buf: &mut [u8], off: usize, val: u32, le: bool) {
    let b = if le {
        val.to_le_bytes()
    } else {
        val.to_be_bytes()
    };
    buf[off..off + 4].copy_from_slice(&b);
}

fn make_short_ifd_entry(tag: u16, val: u16, le: bool) -> [u8; 12] {
    let mut entry = [0u8; 12];
    write_u16_e(&mut entry, 0, tag, le);
    write_u16_e(&mut entry, 2, TIFF_TYPE_SHORT, le);
    write_u32_e(&mut entry, 4, 1, le);
    write_u16_e(&mut entry, 8, val, le);
    entry
}

pub fn read_exif_rating(tiff: &[u8]) -> Option<u8> {
    if tiff.len() < 8 {
        return None;
    }
    let le = match &tiff[0..4] {
        [b'I', b'I', 0x2A, 0x00] => true,
        [b'M', b'M', 0x00, 0x2A] => false,
        _ => return None,
    };
    let ifd0_off = read_u32_e(tiff, 4, le) as usize;
    if ifd0_off + 2 > tiff.len() {
        return None;
    }
    let count = read_u16_e(tiff, ifd0_off, le) as usize;
    let entries_end = ifd0_off.checked_add(2)?.checked_add(count.checked_mul(12)?)?;
    if entries_end > tiff.len() {
        return None;
    }

    let mut rating: Option<u8> = None;
    let mut percent: Option<u16> = None;
    for i in 0..count {
        let off = ifd0_off + 2 + i * 12;
        let tag = read_u16_e(tiff, off, le);
        let typ = read_u16_e(tiff, off + 2, le);
        let cnt = read_u32_e(tiff, off + 4, le);
        if cnt != 1 {
            continue;
        }
        let val_u16 = match typ {
            3 | 8 => Some(read_u16_e(tiff, off + 8, le)),
            4 | 9 => Some(read_u32_e(tiff, off + 8, le) as u16),
            _ => None,
        };
        if let Some(v) = val_u16 {
            if tag == TAG_EXIF_RATING {
                rating = Some((v as u8).min(5));
            } else if tag == TAG_EXIF_RATING_PERCENT {
                percent = Some(v);
            }
        }
    }
    rating.or_else(|| percent.map(percent_to_rating))
}

/// Patches `EXIF:Rating` (`0x4746`) and `EXIF:RatingPercent` (`0x4749`) into an EXIF TIFF blob
/// WITHOUT shifting any existing byte offsets, preserving ExifIFD, GPSIFD, MakerNotes, and IFD1!
pub fn patch_exif_tiff(existing: Option<&[u8]>, rating: u8) -> Vec<u8> {
    let r_val = u16::from(rating.min(5));
    let pct_val = rating_to_percent(rating);

    if let Some(src) = existing
        && src.len() >= 8
    {
        let le_opt = match &src[0..4] {
            [b'I', b'I', 0x2A, 0x00] => Some(true),
            [b'M', b'M', 0x00, 0x2A] => Some(false),
            _ => None,
        };
        if let Some(le) = le_opt {
            let ifd0_off = read_u32_e(src, 4, le) as usize;
            if ifd0_off + 2 <= src.len() {
                let count = read_u16_e(src, ifd0_off, le) as usize;
                if let Some(entries_end) = ifd0_off
                    .checked_add(2)
                    .and_then(|v| v.checked_add(count.saturating_mul(12)))
                    && entries_end + 4 <= src.len()
                {
                    let mut rating_off = None;
                    let mut pct_off = None;
                    let mut entries: Vec<(u16, [u8; 12])> = Vec::with_capacity(count + 2);
                    for i in 0..count {
                        let off = ifd0_off + 2 + i * 12;
                        let tag = read_u16_e(src, off, le);
                        let typ = read_u16_e(src, off + 2, le);
                        let cnt = read_u32_e(src, off + 4, le);
                        if tag == TAG_EXIF_RATING && typ == TIFF_TYPE_SHORT && cnt == 1 {
                            rating_off = Some(off);
                        } else if tag == TAG_EXIF_RATING_PERCENT
                            && typ == TIFF_TYPE_SHORT
                            && cnt == 1
                        {
                            pct_off = Some(off);
                        }
                        if tag != TAG_EXIF_RATING && tag != TAG_EXIF_RATING_PERCENT {
                            let mut raw = [0u8; 12];
                            raw.copy_from_slice(&src[off..off + 12]);
                            entries.push((tag, raw));
                        }
                    }

                    // Fast path: both SHORT entries already exist -> overwrite inline in place!
                    if let (Some(ro), Some(po)) = (rating_off, pct_off) {
                        let mut out = src.to_vec();
                        write_u16_e(&mut out, ro + 8, r_val, le);
                        write_u16_e(&mut out, po + 8, pct_val, le);
                        return out;
                    }

                    // Append a brand-new IFD0 at the end of the TIFF buffer so ZERO existing offsets move!
                    let next_ifd_off = read_u32_e(src, entries_end, le);
                    entries.push((TAG_EXIF_RATING, make_short_ifd_entry(TAG_EXIF_RATING, r_val, le)));
                    entries.push((
                        TAG_EXIF_RATING_PERCENT,
                        make_short_ifd_entry(TAG_EXIF_RATING_PERCENT, pct_val, le),
                    ));
                    entries.sort_by_key(|(tag, _)| *tag);

                    let mut out = Vec::with_capacity(src.len() + 2 + entries.len() * 12 + 6);
                    out.extend_from_slice(src);
                    if out.len() % 2 != 0 {
                        out.push(0);
                    }
                    let new_ifd0_off = out.len() as u32;
                    write_u32_e(&mut out, 4, new_ifd0_off, le);

                    let count_bytes = if le {
                        (entries.len() as u16).to_le_bytes()
                    } else {
                        (entries.len() as u16).to_be_bytes()
                    };
                    out.extend_from_slice(&count_bytes);
                    for (_, raw) in entries {
                        out.extend_from_slice(&raw);
                    }
                    let next_bytes = if le {
                        next_ifd_off.to_le_bytes()
                    } else {
                        next_ifd_off.to_be_bytes()
                    };
                    out.extend_from_slice(&next_bytes);
                    return out;
                }
            }
        }
    }

    // Minimal valid little-endian TIFF header + IFD0 with Rating & RatingPercent (38 bytes)
    let mut out = Vec::with_capacity(38);
    out.extend_from_slice(&[b'I', b'I', 0x2A, 0x00]);
    out.extend_from_slice(&8u32.to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&make_short_ifd_entry(TAG_EXIF_RATING, r_val, true));
    out.extend_from_slice(&make_short_ifd_entry(TAG_EXIF_RATING_PERCENT, pct_val, true));
    out.extend_from_slice(&0u32.to_le_bytes());
    out
}

// ============================================================================
// Container Readers & Lossless Writers (JPEG, PNG, WebP, JPEG XL)
// ============================================================================

const JPEG_EXIF_PREFIX: &[u8] = b"Exif\0\0";
const JPEG_XMP_PREFIX: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";

fn read_jpeg_exif_xmp(bytes: &[u8]) -> (Option<Vec<u8>>, Option<String>) {
    let mut exif = None;
    let mut xmp = None;
    let mut pos = 2usize;
    while pos + 4 <= bytes.len() {
        if bytes[pos] != 0xFF {
            break;
        }
        while pos < bytes.len() && bytes[pos] == 0xFF {
            pos += 1;
        }
        if pos >= bytes.len() {
            break;
        }
        let marker = bytes[pos];
        pos += 1;
        if marker == 0xDA || marker == 0xD9 {
            break;
        }
        if (0xD0..=0xD8).contains(&marker) || marker == 0x01 {
            continue;
        }
        if pos + 2 > bytes.len() {
            break;
        }
        let seg_len = u16::from_be_bytes([bytes[pos], bytes[pos + 1]]) as usize;
        if seg_len < 2 || pos + seg_len > bytes.len() {
            break;
        }
        let payload = &bytes[pos + 2..pos + seg_len];
        if marker == 0xE1 {
            if exif.is_none() && payload.starts_with(JPEG_EXIF_PREFIX) {
                exif = Some(payload[JPEG_EXIF_PREFIX.len()..].to_vec());
            } else if xmp.is_none()
                && payload.starts_with(JPEG_XMP_PREFIX)
                && let Ok(s) = std::str::from_utf8(&payload[JPEG_XMP_PREFIX.len()..])
            {
                xmp = Some(s.to_string());
            }
        }
        pos += seg_len;
    }
    (exif, xmp)
}

fn write_jpeg_metadata(bytes: &[u8], meta: ImageRatingMeta) -> Result<Vec<u8>, String> {
    if bytes.len() < 4 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return Err("Invalid JPEG header".into());
    }
    let (old_exif, old_xmp) = read_jpeg_exif_xmp(bytes);
    let new_tiff = patch_exif_tiff(old_exif.as_deref(), meta.rating);
    let new_xmp = patch_xmp_packet(old_xmp.as_deref(), meta);

    let new_exif_payload_len = JPEG_EXIF_PREFIX.len() + new_tiff.len();
    let use_new_exif = new_exif_payload_len + 2 <= 65_535;
    let new_xmp_payload_len = JPEG_XMP_PREFIX.len() + new_xmp.len();
    if new_xmp_payload_len + 2 > 65_535 {
        return Err("XMP packet exceeds JPEG APP1 64 KiB segment limit".into());
    }

    let mut out = Vec::with_capacity(bytes.len() + 2048);
    out.extend_from_slice(&[0xFF, 0xD8]);

    let mut pos = 2usize;
    let mut inserted = false;

    let emit_app1 = |dst: &mut Vec<u8>, prefix: &[u8], data: &[u8]| {
        let len = (2 + prefix.len() + data.len()) as u16;
        dst.extend_from_slice(&[0xFF, 0xE1]);
        dst.extend_from_slice(&len.to_be_bytes());
        dst.extend_from_slice(prefix);
        dst.extend_from_slice(data);
    };

    while pos < bytes.len() {
        let seg_start = pos;
        if bytes[pos] != 0xFF {
            // Unexpected trailing bytes; copy remainder verbatim.
            if !inserted {
                if use_new_exif {
                    emit_app1(&mut out, JPEG_EXIF_PREFIX, &new_tiff);
                }
                emit_app1(&mut out, JPEG_XMP_PREFIX, new_xmp.as_bytes());
            }
            out.extend_from_slice(&bytes[pos..]);
            break;
        }
        while pos < bytes.len() && bytes[pos] == 0xFF {
            pos += 1;
        }
        if pos >= bytes.len() {
            out.extend_from_slice(&bytes[seg_start..]);
            break;
        }
        let marker = bytes[pos];
        pos += 1;
        if marker == 0xDA || marker == 0xD9 {
            if !inserted {
                if use_new_exif {
                    emit_app1(&mut out, JPEG_EXIF_PREFIX, &new_tiff);
                }
                emit_app1(&mut out, JPEG_XMP_PREFIX, new_xmp.as_bytes());
            }
            out.extend_from_slice(&bytes[seg_start..]);
            break;
        }
        if (0xD0..=0xD8).contains(&marker) || marker == 0x01 {
            out.extend_from_slice(&bytes[seg_start..pos]);
            continue;
        }
        if pos + 2 > bytes.len() {
            return Err("Truncated JPEG segment".into());
        }
        let seg_len = u16::from_be_bytes([bytes[pos], bytes[pos + 1]]) as usize;
        if seg_len < 2 || pos + seg_len > bytes.len() {
            return Err("Corrupt JPEG segment length".into());
        }
        let seg_end = pos + seg_len;
        let payload = &bytes[pos + 2..seg_end];

        // Keep APP0 (JFIF) first, then immediately emit our updated APP1 Exif + XMP.
        if marker == 0xE0 {
            out.extend_from_slice(&bytes[seg_start..seg_end]);
            if !inserted {
                if use_new_exif {
                    emit_app1(&mut out, JPEG_EXIF_PREFIX, &new_tiff);
                }
                emit_app1(&mut out, JPEG_XMP_PREFIX, new_xmp.as_bytes());
                inserted = true;
            }
        } else if marker == 0xE1 && payload.starts_with(JPEG_EXIF_PREFIX) {
            if !use_new_exif {
                out.extend_from_slice(&bytes[seg_start..seg_end]);
            }
        } else if marker == 0xE1 && payload.starts_with(JPEG_XMP_PREFIX) {
            // Replaced by our newly emitted APP1 XMP segment.
        } else {
            if !inserted {
                if use_new_exif {
                    emit_app1(&mut out, JPEG_EXIF_PREFIX, &new_tiff);
                }
                emit_app1(&mut out, JPEG_XMP_PREFIX, new_xmp.as_bytes());
                inserted = true;
            }
            out.extend_from_slice(&bytes[seg_start..seg_end]);
        }
        pos = seg_end;
    }

    Ok(out)
}

const PNG_XMP_KEYWORD: &[u8] = b"XML:com.adobe.xmp";

fn png_is_xmp_itxt(data: &[u8]) -> Option<String> {
    if !data.starts_with(PNG_XMP_KEYWORD) || data.len() < PNG_XMP_KEYWORD.len() + 5 {
        return None;
    }
    if data[PNG_XMP_KEYWORD.len()] != 0 {
        return None;
    }
    let comp_flag = data[PNG_XMP_KEYWORD.len() + 1];
    if comp_flag != 0 {
        return None;
    }
    // Skip compression method (1 byte), language tag (\0), translated keyword (\0)
    let mut i = PNG_XMP_KEYWORD.len() + 3;
    while i < data.len() && data[i] != 0 {
        i += 1;
    }
    i += 1;
    while i < data.len() && data[i] != 0 {
        i += 1;
    }
    i += 1;
    if i > data.len() {
        return None;
    }
    std::str::from_utf8(&data[i..]).ok().map(str::to_string)
}

fn push_png_chunk(out: &mut Vec<u8>, chunk_type: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(chunk_type);
    out.extend_from_slice(data);
    let mut hasher = crc32fast::Hasher::new();
    hasher.update(chunk_type);
    hasher.update(data);
    out.extend_from_slice(&hasher.finalize().to_be_bytes());
}

fn read_png_exif_xmp(bytes: &[u8]) -> (Option<Vec<u8>>, Option<String>) {
    let mut exif = None;
    let mut xmp = None;
    let mut pos = 8usize;
    while pos + 12 <= bytes.len() {
        let len = u32::from_be_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]])
            as usize;
        let ctype = &bytes[pos + 4..pos + 8];
        let Some(data_end) = pos.checked_add(8).and_then(|v| v.checked_add(len)) else {
            break;
        };
        let Some(chunk_end) = data_end.checked_add(4) else {
            break;
        };
        if chunk_end > bytes.len() {
            break;
        }
        let data = &bytes[pos + 8..data_end];
        if ctype == b"eXIf" && exif.is_none() {
            exif = Some(data.to_vec());
        } else if ctype == b"iTXt"
            && xmp.is_none()
            && let Some(s) = png_is_xmp_itxt(data)
        {
            xmp = Some(s);
        } else if ctype == b"IEND" {
            break;
        }
        pos = chunk_end;
    }
    (exif, xmp)
}

fn write_png_metadata(bytes: &[u8], meta: ImageRatingMeta) -> Result<Vec<u8>, String> {
    if bytes.len() < 8 || &bytes[0..8] != b"\x89PNG\r\n\x1a\n" {
        return Err("Invalid PNG signature".into());
    }
    let (old_exif, old_xmp) = read_png_exif_xmp(bytes);
    let new_tiff = patch_exif_tiff(old_exif.as_deref(), meta.rating);
    let new_xmp = patch_xmp_packet(old_xmp.as_deref(), meta);

    let mut itxt_data = Vec::with_capacity(PNG_XMP_KEYWORD.len() + 5 + new_xmp.len());
    itxt_data.extend_from_slice(PNG_XMP_KEYWORD);
    itxt_data.extend_from_slice(&[0, 0, 0, 0, 0]);
    itxt_data.extend_from_slice(new_xmp.as_bytes());

    let mut out = Vec::with_capacity(bytes.len() + new_tiff.len() + itxt_data.len() + 64);
    out.extend_from_slice(&bytes[0..8]);

    let mut pos = 8usize;
    let mut inserted = false;
    while pos + 12 <= bytes.len() {
        let len = u32::from_be_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]])
            as usize;
        let ctype = &bytes[pos + 4..pos + 8];
        let Some(chunk_end) = pos
            .checked_add(12)
            .and_then(|v| v.checked_add(len))
        else {
            return Err("Corrupt PNG chunk length".into());
        };
        if chunk_end > bytes.len() {
            return Err("Truncated PNG chunk".into());
        }
        let data = &bytes[pos + 8..pos + 8 + len];
        if ctype == b"eXIf" || (ctype == b"iTXt" && png_is_xmp_itxt(data).is_some()) {
            // Skip old EXIF/XMP; re-emitted cleanly right before the first IDAT chunk.
        } else if (ctype == b"IDAT" || ctype == b"IEND") && !inserted {
            push_png_chunk(&mut out, b"eXIf", &new_tiff);
            push_png_chunk(&mut out, b"iTXt", &itxt_data);
            inserted = true;
            out.extend_from_slice(&bytes[pos..chunk_end]);
            if ctype == b"IEND" {
                break;
            }
        } else if ctype == b"IEND" {
            out.extend_from_slice(&bytes[pos..chunk_end]);
            break;
        } else {
            out.extend_from_slice(&bytes[pos..chunk_end]);
        }
        pos = chunk_end;
    }
    if !inserted {
        return Err("PNG missing IEND chunk".into());
    }
    Ok(out)
}

fn read_webp_exif_xmp(bytes: &[u8]) -> (Option<Vec<u8>>, Option<String>) {
    let mut exif = None;
    let mut xmp = None;
    let mut pos = 12usize;
    while pos + 8 <= bytes.len() {
        let fourcc = &bytes[pos..pos + 4];
        let len = u32::from_le_bytes([bytes[pos + 4], bytes[pos + 5], bytes[pos + 6], bytes[pos + 7]])
            as usize;
        let Some(data_end) = pos.checked_add(8).and_then(|v| v.checked_add(len)) else {
            break;
        };
        if data_end > bytes.len() {
            break;
        }
        let data = &bytes[pos + 8..data_end];
        if fourcc == b"EXIF" && exif.is_none() {
            let tiff = data.strip_prefix(JPEG_EXIF_PREFIX).unwrap_or(data);
            exif = Some(tiff.to_vec());
        } else if fourcc == b"XMP "
            && xmp.is_none()
            && let Ok(s) = std::str::from_utf8(data)
        {
            xmp = Some(s.to_string());
        }
        pos = data_end + (len & 1);
    }
    (exif, xmp)
}

fn webp_canvas_size_from_bitstream(fourcc: &[u8], data: &[u8]) -> Option<(u32, u32, bool)> {
    if fourcc == b"VP8 " && data.len() >= 10 && data[3] == 0x9D && data[4] == 0x01 && data[5] == 0x2A
    {
        let w = u32::from(u16::from_le_bytes([data[6], data[7]]) & 0x3FFF);
        let h = u32::from(u16::from_le_bytes([data[8], data[9]]) & 0x3FFF);
        return Some((w, h, false));
    }
    if fourcc == b"VP8L" && data.len() >= 5 && data[0] == 0x2F {
        let bits = u32::from_le_bytes([data[1], data[2], data[3], data[4]]);
        let w = (bits & 0x3FFF) + 1;
        let h = ((bits >> 14) & 0x3FFF) + 1;
        let has_alpha = ((bits >> 28) & 1) != 0;
        return Some((w, h, has_alpha));
    }
    None
}

fn push_riff_chunk(out: &mut Vec<u8>, fourcc: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(fourcc);
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(data);
    if data.len() & 1 == 1 {
        out.push(0);
    }
}

fn write_webp_metadata(bytes: &[u8], meta: ImageRatingMeta) -> Result<Vec<u8>, String> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
        return Err("Invalid WebP header".into());
    }
    let (old_exif, old_xmp) = read_webp_exif_xmp(bytes);
    let new_tiff = patch_exif_tiff(old_exif.as_deref(), meta.rating);
    let new_xmp = patch_xmp_packet(old_xmp.as_deref(), meta);

    let mut chunks: Vec<([u8; 4], Vec<u8>)> = Vec::new();
    let mut pos = 12usize;
    let mut has_vp8x = false;
    let mut detected_dims = None;

    while pos + 8 <= bytes.len() {
        let mut fourcc = [0u8; 4];
        fourcc.copy_from_slice(&bytes[pos..pos + 4]);
        let len = u32::from_le_bytes([bytes[pos + 4], bytes[pos + 5], bytes[pos + 6], bytes[pos + 7]])
            as usize;
        let Some(data_end) = pos.checked_add(8).and_then(|v| v.checked_add(len)) else {
            return Err("Corrupt WebP chunk length".into());
        };
        if data_end > bytes.len() {
            return Err("Truncated WebP chunk".into());
        }
        let data = &bytes[pos + 8..data_end];
        if &fourcc == b"VP8X" {
            has_vp8x = true;
            let mut vp8x = data.to_vec();
            if !vp8x.is_empty() {
                vp8x[0] |= 0x08 | 0x04; // EXIF (bit 3) + XMP (bit 2)
            }
            chunks.push((fourcc, vp8x));
        } else if &fourcc == b"EXIF" || &fourcc == b"XMP " {
            // Re-appended cleanly at the end.
        } else {
            if detected_dims.is_none() {
                detected_dims = webp_canvas_size_from_bitstream(&fourcc, data);
            }
            chunks.push((fourcc, data.to_vec()));
        }
        pos = data_end + (len & 1);
    }

    if !has_vp8x {
        let (w, h, has_alpha) = detected_dims
            .ok_or_else(|| "Could not determine WebP canvas dimensions for VP8X header".to_string())?;
        let mut vp8x = [0u8; 10];
        vp8x[0] = 0x08 | 0x04 | if has_alpha { 0x10 } else { 0 };
        let wm1 = w.saturating_sub(1);
        let hm1 = h.saturating_sub(1);
        vp8x[4..7].copy_from_slice(&wm1.to_le_bytes()[0..3]);
        vp8x[7..10].copy_from_slice(&hm1.to_le_bytes()[0..3]);
        chunks.insert(0, (*b"VP8X", vp8x.to_vec()));
    }

    let mut body = Vec::with_capacity(bytes.len() + new_tiff.len() + new_xmp.len() + 64);
    body.extend_from_slice(b"WEBP");
    for (fourcc, data) in &chunks {
        push_riff_chunk(&mut body, fourcc, data);
    }
    push_riff_chunk(&mut body, b"EXIF", &new_tiff);
    push_riff_chunk(&mut body, b"XMP ", new_xmp.as_bytes());

    let mut out = Vec::with_capacity(8 + body.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&body);
    Ok(out)
}

// --- JPEG XL (ISO/IEC 18181-2 ISOBMFF container & bare codestream lossless wrapping) ---

const JXL_SIG_BOX: [u8; 12] = [
    0x00, 0x00, 0x00, 0x0C, 0x4A, 0x58, 0x4C, 0x20, 0x0D, 0x0A, 0x87, 0x0A,
];
const JXL_FTYP_BOX: [u8; 20] = [
    0x00, 0x00, 0x00, 0x14, // size = 20
    b'f', b't', b'y', b'p', // type = "ftyp"
    b'j', b'x', b'l', b' ', // major_brand = "jxl "
    0x00, 0x00, 0x00, 0x00, // minor_version = 0
    b'j', b'x', b'l', b' ', // compatible_brand = "jxl "
];

struct IsomBox<'a> {
    box_type: [u8; 4],
    payload: &'a [u8],
}

fn parse_isom_boxes(bytes: &[u8]) -> Result<Vec<IsomBox<'_>>, String> {
    let mut boxes = Vec::new();
    let mut pos = 0usize;
    while pos + 8 <= bytes.len() {
        let size32 = u32::from_be_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]])
            as u64;
        let mut box_type = [0u8; 4];
        box_type.copy_from_slice(&bytes[pos + 4..pos + 8]);
        let (header_len, total_len) = if size32 == 1 {
            if pos + 16 > bytes.len() {
                return Err("Truncated 64-bit ISOBMFF box header".into());
            }
            let size64 = u64::from_be_bytes([
                bytes[pos + 8],
                bytes[pos + 9],
                bytes[pos + 10],
                bytes[pos + 11],
                bytes[pos + 12],
                bytes[pos + 13],
                bytes[pos + 14],
                bytes[pos + 15],
            ]);
            if size64 < 16 {
                return Err("Invalid 64-bit ISOBMFF box size".into());
            }
            (16usize, size64 as usize)
        } else if size32 == 0 {
            (8usize, bytes.len() - pos)
        } else {
            if size32 < 8 {
                return Err("Invalid ISOBMFF box size".into());
            }
            (8usize, size32 as usize)
        };
        let end = pos
            .checked_add(total_len)
            .ok_or_else(|| "ISOBMFF box size overflow".to_string())?;
        if end > bytes.len() {
            return Err("Truncated ISOBMFF box payload".into());
        }
        boxes.push(IsomBox {
            box_type,
            payload: &bytes[pos + header_len..end],
        });
        pos = end;
    }
    Ok(boxes)
}

fn push_isom_box(out: &mut Vec<u8>, box_type: &[u8; 4], payload: &[u8]) {
    let total32 = payload.len() as u64 + 8;
    if total32 <= u32::MAX as u64 {
        out.extend_from_slice(&(total32 as u32).to_be_bytes());
        out.extend_from_slice(box_type);
    } else {
        let total64 = payload.len() as u64 + 16;
        out.extend_from_slice(&1u32.to_be_bytes());
        out.extend_from_slice(box_type);
        out.extend_from_slice(&total64.to_be_bytes());
    }
    out.extend_from_slice(payload);
}

fn decompress_brotli(compressed: &[u8]) -> Option<Vec<u8>> {
    let mut decomp = brotli_decompressor::Decompressor::new(compressed, 4096);
    let mut out = Vec::new();
    decomp.read_to_end(&mut out).ok()?;
    Some(out)
}

fn extract_jxl_exif_from_payload(payload: &[u8]) -> Option<Vec<u8>> {
    if payload.len() < 4 {
        return None;
    }
    let tiff_off = u32::from_be_bytes([payload[0], payload[1], payload[2], payload[3]]) as usize;
    let start = 4usize.checked_add(tiff_off)?;
    if start < payload.len() {
        Some(payload[start..].to_vec())
    } else {
        None
    }
}

fn read_jxl_exif_xmp(bytes: &[u8]) -> (Option<Vec<u8>>, Option<String>) {
    let Ok(boxes) = parse_isom_boxes(bytes) else {
        return (None, None);
    };
    let mut exif = None;
    let mut xmp = None;
    for bx in boxes {
        if &bx.box_type == b"Exif" && exif.is_none() {
            exif = extract_jxl_exif_from_payload(bx.payload);
        } else if &bx.box_type == b"xml "
            && xmp.is_none()
            && let Ok(s) = std::str::from_utf8(bx.payload)
        {
            xmp = Some(s.to_string());
        } else if &bx.box_type == b"brob" && bx.payload.len() > 4 {
            let real_type = &bx.payload[0..4];
            if real_type == b"Exif"
                && exif.is_none()
                && let Some(raw) = decompress_brotli(&bx.payload[4..])
            {
                exif = extract_jxl_exif_from_payload(&raw);
            } else if real_type == b"xml "
                && xmp.is_none()
                && let Some(raw) = decompress_brotli(&bx.payload[4..])
                && let Ok(s) = std::str::from_utf8(&raw)
            {
                xmp = Some(s.to_string());
            }
        }
    }
    (exif, xmp)
}

fn write_jxl_metadata(bytes: &[u8], kind: ContainerKind, meta: ImageRatingMeta) -> Result<Vec<u8>, String> {
    match kind {
        ContainerKind::JxlBare => {
            // Losslessly wrap the bare JXL codestream into a standard ISOBMFF JXL container.
            let new_tiff = patch_exif_tiff(None, meta.rating);
            let new_xmp = patch_xmp_packet(None, meta);

            let mut exif_box_payload = Vec::with_capacity(4 + new_tiff.len());
            exif_box_payload.extend_from_slice(&0u32.to_be_bytes());
            exif_box_payload.extend_from_slice(&new_tiff);

            let mut out = Vec::with_capacity(bytes.len() + new_tiff.len() + new_xmp.len() + 128);
            out.extend_from_slice(&JXL_SIG_BOX);
            out.extend_from_slice(&JXL_FTYP_BOX);
            push_isom_box(&mut out, b"jxlc", bytes);
            push_isom_box(&mut out, b"Exif", &exif_box_payload);
            push_isom_box(&mut out, b"xml ", new_xmp.as_bytes());
            Ok(out)
        }
        ContainerKind::JxlContainer => {
            let (old_exif, old_xmp) = read_jxl_exif_xmp(bytes);
            let new_tiff = patch_exif_tiff(old_exif.as_deref(), meta.rating);
            let new_xmp = patch_xmp_packet(old_xmp.as_deref(), meta);

            let mut exif_box_payload = Vec::with_capacity(4 + new_tiff.len());
            exif_box_payload.extend_from_slice(&0u32.to_be_bytes());
            exif_box_payload.extend_from_slice(&new_tiff);

            let boxes = parse_isom_boxes(bytes)?;
            let mut out = Vec::with_capacity(bytes.len() + new_tiff.len() + new_xmp.len() + 128);
            for bx in boxes {
                let is_replaced_meta = &bx.box_type == b"Exif"
                    || &bx.box_type == b"xml "
                    || (&bx.box_type == b"brob"
                        && bx.payload.len() >= 4
                        && (&bx.payload[0..4] == b"Exif" || &bx.payload[0..4] == b"xml "));
                if !is_replaced_meta {
                    // Always write explicit box length so any previous `size == 0` EOF box stays valid!
                    push_isom_box(&mut out, &bx.box_type, bx.payload);
                }
            }
            push_isom_box(&mut out, b"Exif", &exif_box_payload);
            push_isom_box(&mut out, b"xml ", new_xmp.as_bytes());
            Ok(out)
        }
        _ => Err("Not a JPEG XL file".into()),
    }
}

// ============================================================================
// Public Read / Crash-Safe Atomic Write API
// ============================================================================

/// Fast header-only / chunk-seeking container metadata reader so rating lookups across
/// 300+ files never load 15–50 MB of compressed image pixels into RAM.
fn read_exact_opt<R: Read>(r: &mut R, buf: &mut [u8]) -> bool {
    r.read_exact(buf).is_ok()
}

fn read_jpeg_exif_xmp_stream<R: Read + Seek>(r: &mut R) -> (Option<Vec<u8>>, Option<String>) {
    let mut exif = None;
    let mut xmp = None;
    if r.seek(SeekFrom::Start(2)).is_err() {
        return (None, None);
    }
    let mut byte = [0u8; 1];
    let mut len_buf = [0u8; 2];
    loop {
        if !read_exact_opt(r, &mut byte) || byte[0] != 0xFF {
            break;
        }
        while byte[0] == 0xFF {
            if !read_exact_opt(r, &mut byte) {
                return (exif, xmp);
            }
        }
        let marker = byte[0];
        if marker == 0xDA || marker == 0xD9 {
            break;
        }
        if (0xD0..=0xD8).contains(&marker) || marker == 0x01 {
            continue;
        }
        if !read_exact_opt(r, &mut len_buf) {
            break;
        }
        let seg_len = u16::from_be_bytes(len_buf) as usize;
        if seg_len < 2 {
            break;
        }
        let payload_len = seg_len - 2;
        if marker == 0xE1 && (exif.is_none() || xmp.is_none()) {
            let mut payload = vec![0u8; payload_len];
            if !read_exact_opt(r, &mut payload) {
                break;
            }
            if exif.is_none() && payload.starts_with(JPEG_EXIF_PREFIX) {
                exif = Some(payload[JPEG_EXIF_PREFIX.len()..].to_vec());
            } else if xmp.is_none()
                && payload.starts_with(JPEG_XMP_PREFIX)
                && let Ok(s) = std::str::from_utf8(&payload[JPEG_XMP_PREFIX.len()..])
            {
                xmp = Some(s.to_string());
            }
            if exif.is_some() && xmp.is_some() {
                break;
            }
        } else if r.seek(SeekFrom::Current(payload_len as i64)).is_err() {
            break;
        }
    }
    (exif, xmp)
}

fn read_png_exif_xmp_stream<R: Read + Seek>(r: &mut R) -> (Option<Vec<u8>>, Option<String>) {
    let mut exif = None;
    let mut xmp = None;
    if r.seek(SeekFrom::Start(8)).is_err() {
        return (None, None);
    }
    let mut hdr = [0u8; 8];
    while read_exact_opt(r, &mut hdr) {
        let len = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as u64;
        let ctype = &hdr[4..8];
        if ctype == b"IEND" {
            break;
        }
        if ctype == b"eXIf" && exif.is_none() && len <= 4 * 1024 * 1024 {
            let mut data = vec![0u8; len as usize];
            if !read_exact_opt(r, &mut data) {
                break;
            }
            exif = Some(data);
            if r.seek(SeekFrom::Current(4)).is_err() {
                break;
            }
        } else if ctype == b"iTXt" && xmp.is_none() && len <= 4 * 1024 * 1024 {
            let mut data = vec![0u8; len as usize];
            if !read_exact_opt(r, &mut data) {
                break;
            }
            if let Some(s) = png_is_xmp_itxt(&data) {
                xmp = Some(s);
            }
            if r.seek(SeekFrom::Current(4)).is_err() {
                break;
            }
        } else if r.seek(SeekFrom::Current(len as i64 + 4)).is_err() {
            break;
        }
        if exif.is_some() && xmp.is_some() {
            break;
        }
    }
    (exif, xmp)
}

fn read_webp_exif_xmp_stream<R: Read + Seek>(r: &mut R) -> (Option<Vec<u8>>, Option<String>) {
    let mut exif = None;
    let mut xmp = None;
    if r.seek(SeekFrom::Start(12)).is_err() {
        return (None, None);
    }
    let mut hdr = [0u8; 8];
    while read_exact_opt(r, &mut hdr) {
        let fourcc = &hdr[0..4];
        let len = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]) as u64;
        let pad = len & 1;
        if fourcc == b"EXIF" && exif.is_none() && len <= 4 * 1024 * 1024 {
            let mut data = vec![0u8; len as usize];
            if !read_exact_opt(r, &mut data) {
                break;
            }
            let tiff = data.strip_prefix(JPEG_EXIF_PREFIX).unwrap_or(&data);
            exif = Some(tiff.to_vec());
            if pad > 0 && r.seek(SeekFrom::Current(1)).is_err() {
                break;
            }
        } else if fourcc == b"XMP " && xmp.is_none() && len <= 4 * 1024 * 1024 {
            let mut data = vec![0u8; len as usize];
            if !read_exact_opt(r, &mut data) {
                break;
            }
            if let Ok(s) = std::str::from_utf8(&data) {
                xmp = Some(s.to_string());
            }
            if pad > 0 && r.seek(SeekFrom::Current(1)).is_err() {
                break;
            }
        } else if r.seek(SeekFrom::Current((len + pad) as i64)).is_err() {
            break;
        }
        if exif.is_some() && xmp.is_some() {
            break;
        }
    }
    (exif, xmp)
}

fn read_jxl_exif_xmp_stream<R: Read + Seek>(r: &mut R) -> (Option<Vec<u8>>, Option<String>) {
    let mut exif = None;
    let mut xmp = None;
    let Ok(file_len) = r.seek(SeekFrom::End(0)) else {
        return (None, None);
    };
    if r.seek(SeekFrom::Start(0)).is_err() {
        return (None, None);
    }
    let mut pos = 0u64;
    let mut hdr = [0u8; 8];
    while pos + 8 <= file_len {
        if !read_exact_opt(r, &mut hdr) {
            break;
        }
        let size32 = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as u64;
        let box_type = &hdr[4..8];
        let (header_len, total_len) = if size32 == 1 {
            let mut ext = [0u8; 8];
            if !read_exact_opt(r, &mut ext) {
                break;
            }
            let size64 = u64::from_be_bytes(ext);
            if size64 < 16 {
                break;
            }
            (16u64, size64)
        } else if size32 == 0 {
            (8u64, file_len - pos)
        } else {
            if size32 < 8 {
                break;
            }
            (8u64, size32)
        };
        let payload_len = total_len - header_len;
        let next_pos = match pos.checked_add(total_len) {
            Some(v) if v <= file_len => v,
            _ => break,
        };
        let want_box = (box_type == b"Exif" && exif.is_none())
            || (box_type == b"xml " && xmp.is_none())
            || (box_type == b"brob" && (exif.is_none() || xmp.is_none()));
        if want_box && payload_len <= 4 * 1024 * 1024 {
            let mut payload = vec![0u8; payload_len as usize];
            if !read_exact_opt(r, &mut payload) {
                break;
            }
            if box_type == b"Exif" && exif.is_none() {
                exif = extract_jxl_exif_from_payload(&payload);
            } else if box_type == b"xml "
                && xmp.is_none()
                && let Ok(s) = std::str::from_utf8(&payload)
            {
                xmp = Some(s.to_string());
            } else if box_type == b"brob" && payload.len() > 4 {
                let real_type = &payload[0..4];
                if real_type == b"Exif"
                    && exif.is_none()
                    && let Some(raw) = decompress_brotli(&payload[4..])
                {
                    exif = extract_jxl_exif_from_payload(&raw);
                } else if real_type == b"xml "
                    && xmp.is_none()
                    && let Some(raw) = decompress_brotli(&payload[4..])
                    && let Ok(s) = std::str::from_utf8(&raw)
                {
                    xmp = Some(s.to_string());
                }
            }
        } else if r.seek(SeekFrom::Start(next_pos)).is_err() {
            break;
        }
        pos = next_pos;
        if exif.is_some() && xmp.is_some() {
            break;
        }
    }
    (exif, xmp)
}

/// Reads existing star rating (`0–5`) and digiKam PickLabel (`0/1/3`) from embedded metadata
/// (with `.xmp` sidecar fallback if one already exists alongside RAW/bare-JXL files).
/// Uses header-only / chunk-seeking I/O so multi-megabyte pixel payloads are never read.
pub fn read_image_metadata(path: &Path) -> ImageRatingMeta {
    // Prefer embedded metadata for supported containers via streaming header reads.
    if supports_embedded_metadata(path)
        && let Ok(mut file) = fs::File::open(path)
    {
        let mut magic = [0u8; 12];
        let n = file.read(&mut magic).unwrap_or(0);
        let (exif, xmp) = match detect_container(&magic[..n]) {
            ContainerKind::Jpeg => read_jpeg_exif_xmp_stream(&mut file),
            ContainerKind::Png => read_png_exif_xmp_stream(&mut file),
            ContainerKind::Webp => read_webp_exif_xmp_stream(&mut file),
            ContainerKind::JxlContainer => read_jxl_exif_xmp_stream(&mut file),
            _ => (None, None),
        };
        let mut meta = xmp
            .as_deref()
            .map(parse_xmp_meta)
            .unwrap_or_default();
        if meta.rating == 0
            && let Some(ref tiff) = exif
            && let Some(r) = read_exif_rating(tiff)
        {
            meta.rating = r;
        }
        if meta != ImageRatingMeta::default() {
            return meta;
        }
    }

    if let Some(sidecar) = find_existing_sidecar(path)
        && let Ok(raw) = fs::read_to_string(sidecar)
    {
        return parse_xmp_meta(&raw);
    }

    ImageRatingMeta::default()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteOutcome {
    WrittenEmbedded,
    WrittenSidecar(PathBuf),
    SkippedSidecarsDisabled,
}

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[cfg(windows)]
fn to_wide_null(path: &Path) -> Vec<u16> {
    path.as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

#[cfg(windows)]
fn read_file_times(path: &Path) -> Option<(FILETIME, FILETIME, FILETIME)> {
    let wide = to_wide_null(path);
    unsafe {
        let handle = CreateFileW(
            PCWSTR(wide.as_ptr()),
            FILE_GENERIC_READ.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
        .ok()?;
        if handle == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut c = FILETIME::default();
        let mut a = FILETIME::default();
        let mut w = FILETIME::default();
        let ok = GetFileTime(handle, Some(&mut c), Some(&mut a), Some(&mut w)).is_ok();
        let _ = CloseHandle(handle);
        if ok { Some((c, a, w)) } else { None }
    }
}

#[cfg(windows)]
fn restore_file_times(path: &Path, times: (FILETIME, FILETIME, FILETIME)) {
    let wide = to_wide_null(path);
    unsafe {
        if let Ok(handle) = CreateFileW(
            PCWSTR(wide.as_ptr()),
            FILE_WRITE_ATTRIBUTES.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        ) && handle != INVALID_HANDLE_VALUE
        {
            let _ = SetFileTime(handle, Some(&times.0), Some(&times.1), Some(&times.2));
            let _ = CloseHandle(handle);
        }
    }
}

#[cfg(windows)]
fn notify_shell_item_updated(path: &Path) {
    let wide = to_wide_null(path);
    unsafe {
        SHChangeNotify(
            SHCNE_UPDATEITEM,
            SHCNF_PATHW,
            Some(wide.as_ptr() as *const _),
            None,
        );
    }
}

/// Crash-safe Windows atomic file write:
/// 1. Write full bytes to a temp sibling file in the same directory
/// 2. `sync_all()` (`FlushFileBuffers`)
/// 3. `ReplaceFileW` (preserving ACLs/streams) or `MoveFileExW` for brand-new files, with retry
/// 4. Optionally restore original `LastWriteTime` (`mtime`)
/// 5. `SHChangeNotify(SHCNE_UPDATEITEM)` so Explorer immediately refreshes stars
#[cfg(windows)]
pub fn atomic_write_file(
    target: &Path,
    new_bytes: &[u8],
    preserve_mtime: bool,
) -> Result<(), String> {
    let parent = target
        .parent()
        .ok_or_else(|| "Target file has no parent directory".to_string())?;
    let file_name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_string());
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let tmp_path = parent.join(format!(".{file_name}.imgview.tmp.{pid}.{seq}"));

    let existed = target.exists();
    let saved_times = if existed && preserve_mtime {
        read_file_times(target)
    } else {
        None
    };

    {
        let mut f = fs::File::create(&tmp_path)
            .map_err(|e| format!("Failed to create temp file: {e}"))?;
        if let Err(e) = f.write_all(new_bytes).and_then(|()| f.sync_all()) {
            let _ = fs::remove_file(&tmp_path);
            return Err(format!("Failed to flush temp file: {e}"));
        }
    }

    let target_w = to_wide_null(target);
    let tmp_w = to_wide_null(&tmp_path);

    let mut last_err = String::new();
    let mut replaced = false;
    for attempt in 0..5 {
        let res = unsafe {
            if existed {
                ReplaceFileW(
                    PCWSTR(target_w.as_ptr()),
                    PCWSTR(tmp_w.as_ptr()),
                    PCWSTR::null(),
                    REPLACE_FILE_FLAGS(0),
                    None,
                    None,
                )
            } else {
                MoveFileExW(
                    PCWSTR(tmp_w.as_ptr()),
                    PCWSTR(target_w.as_ptr()),
                    MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
                )
            }
        };
        match res {
            Ok(()) => {
                replaced = true;
                break;
            }
            Err(e) => {
                last_err = format!("Atomic replace failed: {e}");
                if attempt < 4 {
                    std::thread::sleep(std::time::Duration::from_millis(25 * (attempt + 1)));
                }
            }
        }
    }

    if !replaced {
        let _ = fs::remove_file(&tmp_path);
        return Err(last_err);
    }

    if let Some(times) = saved_times {
        restore_file_times(target, times);
    }
    notify_shell_item_updated(target);
    Ok(())
}

/// Crash-safe POSIX atomic file write:
/// 1. Capture existing mtime & permissions (if target exists)
/// 2. Write full bytes to a sibling temp file & `sync_all()`
/// 3. Restore original permissions and optional `mtime` via `set_modified()`
/// 4. Atomically `fs::rename()` over target and best-effort fsync parent dir
#[cfg(not(windows))]
pub fn atomic_write_file(
    target: &Path,
    new_bytes: &[u8],
    preserve_mtime: bool,
) -> Result<(), String> {
    let parent = target
        .parent()
        .ok_or_else(|| "Target file has no parent directory".to_string())?;
    let parent_dir = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    let file_name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_string());
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let tmp_path = parent_dir.join(format!(".{file_name}.imgview.tmp.{pid}.{seq}"));

    let existing_meta = fs::metadata(target).ok();
    let saved_mtime = if preserve_mtime {
        existing_meta.as_ref().and_then(|m| m.modified().ok())
    } else {
        None
    };
    let saved_perms = existing_meta.as_ref().map(|m| m.permissions());

    {
        let mut f = fs::File::create(&tmp_path)
            .map_err(|e| format!("Failed to create temp file: {e}"))?;
        if let Err(e) = f.write_all(new_bytes).and_then(|()| f.sync_all()) {
            let _ = fs::remove_file(&tmp_path);
            return Err(format!("Failed to flush temp file: {e}"));
        }
        if let Some(perms) = saved_perms {
            let _ = f.set_permissions(perms);
        }
        if let Some(mtime) = saved_mtime {
            let _ = f.set_modified(mtime);
        }
    }

    if let Err(e) = fs::rename(&tmp_path, target) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("Atomic replace failed: {e}"));
    }

    if let Ok(dir) = fs::File::open(parent_dir) {
        let _ = dir.sync_all();
    }
    Ok(())
}

/// Writes star rating & accept/reject flag cleanly to disk.
pub fn write_image_metadata(
    path: &Path,
    meta: ImageRatingMeta,
    enable_sidecars: bool,
    preserve_mtime: bool,
) -> Result<WriteOutcome, String> {
    if supports_embedded_metadata(path) {
        let bytes = fs::read(path).map_err(|e| format!("Failed to read file for metadata: {e}"))?;
        let kind = detect_container(&bytes);
        let updated = match kind {
            ContainerKind::Jpeg => write_jpeg_metadata(&bytes, meta)?,
            ContainerKind::Png => write_png_metadata(&bytes, meta)?,
            ContainerKind::Webp => write_webp_metadata(&bytes, meta)?,
            ContainerKind::JxlBare | ContainerKind::JxlContainer => {
                write_jxl_metadata(&bytes, kind, meta)?
            }
            ContainerKind::Unsupported => {
                return write_sidecar_or_skip(path, meta, enable_sidecars, preserve_mtime);
            }
        };
        atomic_write_file(path, &updated, preserve_mtime)?;
        return Ok(WriteOutcome::WrittenEmbedded);
    }

    write_sidecar_or_skip(path, meta, enable_sidecars, preserve_mtime)
}

fn write_sidecar_or_skip(
    path: &Path,
    meta: ImageRatingMeta,
    enable_sidecars: bool,
    preserve_mtime: bool,
) -> Result<WriteOutcome, String> {
    if !enable_sidecars {
        return Ok(WriteOutcome::SkippedSidecarsDisabled);
    }
    let sidecar_path = target_sidecar_path(path);
    let existing = fs::read_to_string(&sidecar_path).ok();
    let xmp = patch_xmp_packet(existing.as_deref(), meta);
    atomic_write_file(&sidecar_path, xmp.as_bytes(), preserve_mtime)?;
    Ok(WriteOutcome::WrittenSidecar(sidecar_path))
}

// ============================================================================
// Async Non-Blocking Coalescing Metadata Writer Queue
// ============================================================================

#[derive(Debug, Clone)]
pub enum MetadataEvent {
    Read {
        path: PathBuf,
        meta: ImageRatingMeta,
    },
    Written {
        outcome: Result<WriteOutcome, String>,
    },
}

struct WriteJob {
    meta: ImageRatingMeta,
    enable_sidecars: bool,
    preserve_mtime: bool,
}

struct WorkerInner {
    write_order: VecDeque<PathBuf>,
    write_jobs: HashMap<PathBuf, WriteJob>,
    read_queue: VecDeque<PathBuf>,
    queued_reads: HashSet<PathBuf>,
    shutdown: bool,
}

/// Shared map updated whenever `imgview` atomically writes metadata to image files,
/// allowing `FolderWatcher` to ignore self-triggered `ReplaceFileW` / `rename` notifications
/// even during rapid multi-file rating bursts.
pub type RecentSelfWrite = Arc<Mutex<HashMap<String, Instant>>>;

pub fn record_self_write(recent: &RecentSelfWrite, file_name: &str) {
    if let Ok(mut map) = recent.lock() {
        let now = Instant::now();
        map.retain(|_, ts| now.saturating_duration_since(*ts) < std::time::Duration::from_secs(3));
        #[cfg(windows)]
        let key = file_name.to_ascii_lowercase();
        #[cfg(not(windows))]
        let key = file_name.to_string();
        map.insert(key, now);
    }
}

pub fn is_recent_self_write(
    recent: &RecentSelfWrite,
    file_name: &str,
    window: std::time::Duration,
) -> bool {
    let Ok(map) = recent.lock() else {
        return false;
    };
    #[cfg(windows)]
    let key = file_name.to_ascii_lowercase();
    #[cfg(not(windows))]
    let key = file_name;
    map.get(&key)
        .is_some_and(|ts| ts.elapsed() < window)
}

/// Dedicated serial background metadata worker:
/// - Coalesces rapid writes to the same file so UI never blocks and writes never race
/// - Serializes async metadata reads behind pending writes so reads never return stale values
pub struct MetadataWorker {
    inner: Arc<(Mutex<WorkerInner>, Condvar)>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl MetadataWorker {
    pub fn new<F>(on_event: F) -> Self
    where
        F: Fn(MetadataEvent) + Send + 'static,
    {
        let inner = Arc::new((
            Mutex::new(WorkerInner {
                write_order: VecDeque::new(),
                write_jobs: HashMap::new(),
                read_queue: VecDeque::new(),
                queued_reads: HashSet::new(),
                shutdown: false,
            }),
            Condvar::new(),
        ));
        let inner_bg = Arc::clone(&inner);
        let join = std::thread::Builder::new()
            .name("imgview-meta-worker".into())
            .spawn(move || {
                loop {
                    enum Task {
                        Write(PathBuf, WriteJob),
                        Read(PathBuf),
                    }
                    let task = {
                        let (lock, cv) = &*inner_bg;
                        let mut guard = lock.lock().unwrap();
                        loop {
                            // Always drain pending writes before reads (and before shutdown!).
                            if let Some(path) = guard.write_order.pop_front()
                                && let Some(job) = guard.write_jobs.remove(&path)
                            {
                                break Some(Task::Write(path, job));
                            }
                            if guard.shutdown {
                                break None;
                            }
                            if let Some(path) = guard.read_queue.pop_front() {
                                guard.queued_reads.remove(&path);
                                break Some(Task::Read(path));
                            }
                            guard = cv.wait(guard).unwrap();
                        }
                    };
                    let Some(task) = task else {
                        break;
                    };
                    match task {
                        Task::Write(path, job) => {
                            let outcome = write_image_metadata(
                                &path,
                                job.meta,
                                job.enable_sidecars,
                                job.preserve_mtime,
                            );
                            on_event(MetadataEvent::Written { outcome });
                        }
                        Task::Read(path) => {
                            let meta = read_image_metadata(&path);
                            on_event(MetadataEvent::Read { path, meta });
                        }
                    }
                }
            })
            .ok();

        Self { inner, join }
    }

    /// Queues a high-priority read (active image) at the front of the read queue.
    pub fn request_read(&self, path: PathBuf) {
        let (lock, cv) = &*self.inner;
        let mut guard = lock.lock().unwrap();
        if guard.queued_reads.contains(&path) {
            guard.read_queue.retain(|p| p != &path);
        } else {
            guard.queued_reads.insert(path.clone());
        }
        guard.read_queue.push_front(path);
        while guard.read_queue.len() > 512 {
            if let Some(dropped) = guard.read_queue.pop_back() {
                guard.queued_reads.remove(&dropped);
            }
        }
        cv.notify_one();
    }

    /// Queues background reads for visible gallery cards or filter scans (deduplicated, bounded).
    pub fn request_read_batch(&self, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            return;
        }
        let (lock, cv) = &*self.inner;
        let mut guard = lock.lock().unwrap();
        let mut added = false;
        for p in paths {
            if guard.read_queue.len() >= 512 {
                break;
            }
            if guard.queued_reads.insert(p.clone()) {
                guard.read_queue.push_back(p);
                added = true;
            }
        }
        if added {
            cv.notify_one();
        }
    }

    pub fn enqueue_write(
        &self,
        path: PathBuf,
        meta: ImageRatingMeta,
        enable_sidecars: bool,
        preserve_mtime: bool,
    ) {
        let (lock, cv) = &*self.inner;
        let mut guard = lock.lock().unwrap();
        if !guard.write_jobs.contains_key(&path) {
            guard.write_order.push_back(path.clone());
        }
        guard.write_jobs.insert(
            path,
            WriteJob {
                meta,
                enable_sidecars,
                preserve_mtime,
            },
        );
        cv.notify_one();
    }
}

impl Drop for MetadataWorker {
    fn drop(&mut self) {
        {
            let (lock, cv) = &*self.inner;
            let mut guard = lock.lock().unwrap();
            guard.shutdown = true;
            guard.read_queue.clear();
            cv.notify_all();
        }
        // Drain pending writes cleanly before process exit so the last rating is never lost!
        if let Some(h) = self.join.take() {
            let _ = h.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::decode::decode_file;
    use image::{ImageFormat, Rgba, RgbaImage};

    fn temp_test_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "imgview_meta_test_{name}_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn xmp_patch_preserves_lightroom_and_custom_tags() {
        let existing = r#"<?xpacket begin="" id="W5M0MpCehiHzreSzNTczkc9d"?>
<x:xmpmeta xmlns:x="adobe:ns:meta/">
 <rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
  <rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" crs:Exposure2012="+0.50" xmp:Rating="2">
   <dc:subject><rdf:Bag><rdf:li>wildlife</rdf:li></rdf:Bag></dc:subject>
  </rdf:Description>
 </rdf:RDF>
</x:xmpmeta>
<?xpacket end="w"?>"#;

        let patched = patch_xmp_packet(
            Some(existing),
            ImageRatingMeta {
                rating: 4,
                pick_label: PICK_ACCEPTED,
            },
        );
        assert!(patched.contains(r#"crs:Exposure2012="+0.50""#));
        assert!(patched.contains("<rdf:li>wildlife</rdf:li>"));
        assert!(!patched.contains(r#"xmp:Rating="2""#));
        let parsed = parse_xmp_meta(&patched);
        assert_eq!(
            parsed,
            ImageRatingMeta {
                rating: 4,
                pick_label: PICK_ACCEPTED
            }
        );

        // Regression test: prefix-colliding element/attribute names must NOT shadow real xmp:Rating!
        let tricky = r#"<rdf:Description custom:xmp:Rating="1" xmp:Rating="5">
            <xmp:RatingCustom>2</xmp:RatingCustom>
            <xmp:Rating>3</xmp:Rating>
        </rdf:Description>"#;
        assert_eq!(parse_xmp_meta(tricky).rating, 5);
        let cleaned = strip_xml_element(tricky, "xmp:Rating");
        assert!(cleaned.contains("<xmp:RatingCustom>2</xmp:RatingCustom>"));
        assert!(!cleaned.contains("<xmp:Rating>3</xmp:Rating>"));
    }

    #[test]
    fn exif_tiff_patch_keeps_existing_bytes_at_exact_offsets() {
        // Build a little-endian TIFF with Make tag pointing to offset 26 ("Canon\0")
        let mut tiff = Vec::new();
        tiff.extend_from_slice(&[b'I', b'I', 0x2A, 0x00]);
        tiff.extend_from_slice(&8u32.to_le_bytes()); // IFD0 at 8
        tiff.extend_from_slice(&1u16.to_le_bytes()); // 1 entry
        // Tag 0x010F (Make), ASCII (2), count 6, offset 26
        tiff.extend_from_slice(&0x010Fu16.to_le_bytes());
        tiff.extend_from_slice(&2u16.to_le_bytes());
        tiff.extend_from_slice(&6u32.to_le_bytes());
        tiff.extend_from_slice(&26u32.to_le_bytes());
        tiff.extend_from_slice(&0u32.to_le_bytes()); // next IFD
        tiff.extend_from_slice(b"Canon\0");
        assert_eq!(tiff.len(), 32);

        let patched = patch_exif_tiff(Some(&tiff), 5);
        // Original payload at offset 26..32 must NOT move!
        assert_eq!(&patched[26..32], b"Canon\0");
        assert_eq!(read_exif_rating(&patched), Some(5));

        // Second patch should overwrite inline without growing!
        let patched2 = patch_exif_tiff(Some(&patched), 2);
        assert_eq!(patched2.len(), patched.len());
        assert_eq!(read_exif_rating(&patched2), Some(2));
    }

    #[test]
    fn lossless_roundtrip_for_jpeg_png_webp_and_mtime_preservation() {
        let dir = temp_test_dir("formats");
        let mut img = RgbaImage::new(32, 24);
        for (x, y, px) in img.enumerate_pixels_mut() {
            *px = Rgba([(x * 7) as u8, (y * 9) as u8, 180, if x < 16 { 255 } else { 128 }]);
        }

        let cases = [
            ("sample.jpg", ImageFormat::Jpeg),
            ("sample.png", ImageFormat::Png),
            ("sample.webp", ImageFormat::WebP),
        ];

        for (fname, fmt) in cases {
            let p = dir.join(fname);
            if fmt == ImageFormat::Jpeg {
                image::DynamicImage::ImageRgba8(img.clone())
                    .to_rgb8()
                    .save_with_format(&p, fmt)
                    .unwrap();
            } else {
                img.save_with_format(&p, fmt).unwrap();
            }

            let before = decode_file(&p).unwrap();
            let before_mtime = fs::metadata(&p).unwrap().modified().unwrap();
            std::thread::sleep(std::time::Duration::from_millis(30));

            let wanted = ImageRatingMeta {
                rating: 4,
                pick_label: PICK_ACCEPTED,
            };
            let outcome = write_image_metadata(&p, wanted, false, true).unwrap();
            assert_eq!(outcome, WriteOutcome::WrittenEmbedded);
            assert_eq!(read_image_metadata(&p), wanted);

            let after_mtime = fs::metadata(&p).unwrap().modified().unwrap();
            assert_eq!(before_mtime, after_mtime, "mtime changed for {fname}!");

            let after = decode_file(&p).unwrap();
            assert_eq!(
                before.bgra, after.bgra,
                "pixels changed after writing metadata to {fname}!"
            );

            // Clearing back to 0 must also stay lossless
            let cleared = ImageRatingMeta {
                rating: 0,
                pick_label: PICK_NONE,
            };
            write_image_metadata(&p, cleared, false, true).unwrap();
            assert_eq!(read_image_metadata(&p), cleared);
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn lossless_roundtrip_on_real_test_assets_jxl_jpg_and_raw_sidecar_policy() {
        let assets = Path::new("test_assets");
        if !assets.is_dir() {
            return;
        }
        let dir = temp_test_dir("real_assets");

        // Test bare JXL, container JXL, and camera JPG copies
        for name in [
            "DSC05828.JPG",
            "Eichhörnchen.jxl",
            "Tropical-Floral-Pattern-jxl.jxl",
        ] {
            let src = assets.join(name);
            if !src.is_file() {
                continue;
            }
            let dst = dir.join(name);
            fs::copy(&src, &dst).unwrap();

            let before = decode_file(&dst).unwrap();
            let wanted = ImageRatingMeta {
                rating: 5,
                pick_label: PICK_REJECTED,
            };
            let outcome = write_image_metadata(&dst, wanted, false, true).unwrap();
            assert_eq!(outcome, WriteOutcome::WrittenEmbedded);
            assert_eq!(read_image_metadata(&dst), wanted);

            let after = decode_file(&dst).unwrap();
            assert_eq!(
                before.bgra, after.bgra,
                "decoded pixels differed after metadata write on {name}"
            );
        }

        // Test RAW sidecar policy: skipped when off, written when on
        let raw_src = assets.join("1L3A0089.CR3");
        if raw_src.is_file() {
            let raw_dst = dir.join("1L3A0089.CR3");
            fs::copy(&raw_src, &raw_dst).unwrap();
            let wanted = ImageRatingMeta {
                rating: 3,
                pick_label: PICK_ACCEPTED,
            };
            assert_eq!(
                write_image_metadata(&raw_dst, wanted, false, true).unwrap(),
                WriteOutcome::SkippedSidecarsDisabled
            );
            assert!(!raw_dst.with_extension("xmp").exists());

            let out = write_image_metadata(&raw_dst, wanted, true, true).unwrap();
            assert!(matches!(out, WriteOutcome::WrittenSidecar(_)));
            assert_eq!(read_image_metadata(&raw_dst), wanted);
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    #[ignore]
    fn generate_exiftool_verify_samples() {
        let out_dir = PathBuf::from(
            r"C:\Users\Johann\.gemini\antigravity\brain\fae035e5-82b9-4660-bf6d-588e8e9015dc\scratch\exiftool_verify",
        );
        let _ = fs::remove_dir_all(&out_dir);
        fs::create_dir_all(&out_dir).unwrap();

        let assets = Path::new("test_assets");
        let meta = ImageRatingMeta {
            rating: 4,
            pick_label: PICK_ACCEPTED,
        };
        for name in [
            "DSC05828.JPG",
            "Eichhörnchen.jxl",
            "Tropical-Floral-Pattern-jxl.jxl",
        ] {
            let src = assets.join(name);
            if src.is_file() {
                let dst = out_dir.join(name);
                fs::copy(&src, &dst).unwrap();
                write_image_metadata(&dst, meta, false, true).unwrap();
            }
        }
        // Synthetic PNG and WebP
        let img = RgbaImage::from_pixel(16, 16, Rgba([20, 140, 220, 255]));
        let png_p = out_dir.join("sample.png");
        img.save_with_format(&png_p, ImageFormat::Png).unwrap();
        write_image_metadata(&png_p, meta, false, true).unwrap();

        let webp_p = out_dir.join("sample.webp");
        img.save_with_format(&webp_p, ImageFormat::WebP).unwrap();
        write_image_metadata(&webp_p, meta, false, true).unwrap();

        // CR3 sidecar sample
        let cr3_src = assets.join("1L3A0089.CR3");
        if cr3_src.is_file() {
            let cr3_dst = out_dir.join("1L3A0089.CR3");
            fs::copy(&cr3_src, &cr3_dst).unwrap();
            write_image_metadata(
                &cr3_dst,
                ImageRatingMeta {
                    rating: 5,
                    pick_label: PICK_REJECTED,
                },
                true,
                true,
            )
            .unwrap();
        }
    }
}

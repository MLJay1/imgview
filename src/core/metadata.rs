use crate::core::cr3::{read_tiff_u16 as read_u16_e, read_tiff_u32 as read_u32_e};
use crate::core::canvas::ViewTransform;
use crate::core::decode::contain_decoder_panic;
use crate::core::tags::{
    label_in, read_tags, tags_in, write_label, write_tags, ColorLabel, KeepRule, TagSet,
};
use crate::core::turns::write_turn;
use crate::core::video::{is_media, is_video};
use crate::core::xmp::{declaration, tag_len, Rdf, UNREADABLE_XMP};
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
use windows::Win32::Foundation::{
    CloseHandle, FILETIME, HANDLE, INVALID_HANDLE_VALUE, STILL_ACTIVE,
};
#[cfg(windows)]
use windows::Win32::Storage::FileSystem::{
    CreateFileW, GetFileTime, MoveFileExW, SetFileTime, FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_READ,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, MOVEFILE_REPLACE_EXISTING,
    MOVEFILE_WRITE_THROUGH, OPEN_EXISTING,
};
#[cfg(windows)]
use windows::Win32::UI::Shell::{SHChangeNotify, SHCNE_UPDATEITEM, SHCNF_PATHW};
#[cfg(windows)]
use windows::core::PCWSTR;

/// PickLabel values following the digiKam / XMP-digiKam standard.
pub const PICK_NONE: u8 = 0;
pub const PICK_REJECTED: u8 = 1;
/// digiKam's "pending". Treated like no flag, but kept until the flag itself is edited.
const PICK_PENDING: u8 = 2;
pub const PICK_ACCEPTED: u8 = 3;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImageRatingMeta {
    /// 0 = unrated, 1..=5 = stars.
    pub rating: u8,
    /// 0 = none, 1 = rejected, 3 = accepted (`XMP-digiKam:PickLabel`).
    pub pick_label: u8,
    pub color: ColorLabel,
    pub tags: TagSet,
}

/// A change to an image's metadata, applied to whatever the file holds when it is written. Fields
/// and tags that weren't edited are therefore never overwritten with an outdated value.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MetaEdit {
    pub rating: Option<u8>,
    pub pick_label: Option<u8>,
    pub color: Option<ColorLabel>,
    pub add_tags: Vec<String>,
    pub remove_tags: Vec<String>,
}

/// How to take back an edit. Files changed together share the `id`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoStep {
    pub id: u64,
    pub edit: MetaEdit,
}

impl MetaEdit {
    /// The edit that turns `from` into `to`.
    pub fn between(from: &ImageRatingMeta, to: &ImageRatingMeta) -> Self {
        let missing_in = |have: &TagSet, all: &TagSet| -> Vec<String> {
            all.iter().filter(|t| !have.contains(t)).cloned().collect()
        };
        Self {
            rating: (from.rating != to.rating).then_some(to.rating),
            pick_label: (from.pick_label != to.pick_label).then_some(to.pick_label),
            color: (from.color != to.color).then(|| to.color.clone()),
            add_tags: missing_in(&from.tags, &to.tags),
            remove_tags: missing_in(&to.tags, &from.tags),
        }
    }

    pub fn apply(&self, meta: &ImageRatingMeta) -> ImageRatingMeta {
        ImageRatingMeta {
            rating: self.rating.unwrap_or(meta.rating),
            pick_label: self.pick_label.unwrap_or(meta.pick_label),
            color: self.color.clone().unwrap_or_else(|| meta.color.clone()),
            tags: if self.add_tags.is_empty() && self.remove_tags.is_empty() {
                meta.tags.clone()
            } else {
                meta.tags.edited(&self.add_tags, &self.remove_tags)
            },
        }
    }

    /// Combines two edits that follow each other.
    fn then(mut self, next: Self) -> Self {
        fn same(a: &str, b: &str) -> bool {
            a.to_lowercase() == b.to_lowercase()
        }
        // Removals are applied before additions, so only the older additions can clash.
        let (add, remove) = (next.add_tags, next.remove_tags);
        self.add_tags.retain(|t| !remove.iter().chain(&add).any(|o| same(o, t)));
        self.remove_tags.retain(|t| !remove.iter().any(|o| same(o, t)));
        self.add_tags.extend(add);
        self.remove_tags.extend(remove);
        Self {
            rating: next.rating.or(self.rating),
            pick_label: next.pick_label.or(self.pick_label),
            color: next.color.or(self.color),
            ..self
        }
    }
}

impl ImageRatingMeta {
    pub fn format_stars(&self) -> Option<String> {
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

    pub fn format_flag(&self) -> Option<&'static str> {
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
pub(super) enum ContainerKind {
    Jpeg,
    Png,
    Webp,
    JxlBare,
    JxlContainer,
    Unsupported,
}

pub(super) fn detect_container(bytes: &[u8]) -> ContainerKind {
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
    if !is_video(path) && stem_sidecar.is_file() {
        return Some(stem_sidecar);
    }
    Some(full_sidecar_path(path)).filter(|p| p.is_file())
}

/// `CLIP.MP4.xmp`, which belongs to nothing but `CLIP.MP4`.
fn full_sidecar_path(path: &Path) -> PathBuf {
    let mut appended = path.as_os_str().to_os_string();
    appended.push(".xmp");
    PathBuf::from(appended)
}

fn target_sidecar_path(path: &Path) -> PathBuf {
    // Phones store a short video under the name of the photo it was taken with, and `NAME.xmp`
    // is the photo's.
    let new = || if is_video(path) { full_sidecar_path(path) } else { path.with_extension("xmp") };
    find_existing_sidecar(path).unwrap_or_else(new)
}

// ============================================================================
// XMP Parsing & Non-Destructive XML Patching
// ============================================================================

const RATING_FIELDS: [&str; 3] = ["xmp:Rating", "MicrosoftPhoto:Rating", "digiKam:PickLabel"];

/// What an XMP packet says, or nothing if it is broken.
fn parse_xmp_meta(xmp: &str) -> ImageRatingMeta {
    Rdf::scan(xmp).map(|rdf| meta_in(&rdf)).unwrap_or_default()
}

fn meta_in(rdf: &Rdf) -> ImageRatingMeta {
    let mut meta = ImageRatingMeta::default();
    let [adobe, microsoft, digikam] = RATING_FIELDS.map(|name| rdf.value(name));
    if let Some(v) = adobe.and_then(|v| v.parse::<i32>().ok()) {
        meta.rating = v.clamp(0, 5) as u8;
        // The XMP spec (and Adobe Bridge) store "rejected" as Rating = -1.
        if v == -1 {
            meta.pick_label = PICK_REJECTED;
        }
    } else if let Some(v) = microsoft.and_then(|v| v.parse::<u16>().ok()) {
        meta.rating = percent_to_rating(v);
    }
    if let Some(v) = digikam.and_then(|v| v.parse::<u8>().ok()) {
        meta.pick_label = match v {
            PICK_REJECTED | PICK_PENDING | PICK_ACCEPTED => v,
            _ => PICK_NONE,
        };
    }
    meta.color = label_in(rdf);
    meta.tags = tags_in(Some(rdf), Vec::new());
    meta
}

fn has_explicit_rating(xmp: &str) -> bool {
    xmp.contains("Rating") && Rdf::scan(xmp).is_some_and(|rdf| is_rated_in(&rdf))
}

fn is_rated_in(rdf: &Rdf) -> bool {
    RATING_FIELDS[..2].iter().any(|name| rdf.value(name).is_some())
}

/// True only when `existing` is an `<rdf:RDF>` (or prefixed `:RDF`) container with zero child
/// elements or non-whitespace text inside it.
fn is_empty_rdf_container(existing: &str) -> bool {
    let Some(rdf_pos) = existing.find(":RDF") else {
        return false;
    };
    let Some(open_lt) = existing[..rdf_pos].rfind('<') else {
        return false;
    };
    let Some(open_len) = tag_len(&existing[open_lt..]) else {
        return false;
    };
    let open_tag = &existing[open_lt..open_lt + open_len];
    if open_tag.ends_with("/>") {
        return true;
    }
    let body = &existing[open_lt + open_len..];
    let Some(close_rel) = body.find("</") else {
        return false;
    };
    let close_rest = &body[close_rel + 2..];
    let Some(close_gt) = close_rest.find('>') else {
        return false;
    };
    if !close_rest[..close_gt].trim().ends_with(":RDF") {
        return false;
    }
    // Any `<` or non-whitespace inside `<rdf:RDF>…</rdf:RDF>` means real RDF content exists.
    body[..close_rel].trim().is_empty()
}

/// A new packet only takes the place of one that is genuinely empty (whitespace/BOM/NULs or an
/// empty `<rdf:RDF/>`). Anything else must be patched in place or left untouched so keywords,
/// develop settings, and custom namespaces are never destroyed.
fn is_empty_xmp(existing: &str) -> bool {
    existing
        .trim_matches(|c: char| c.is_whitespace() || c == '\0' || c == '\u{FEFF}')
        .is_empty()
        || is_empty_rdf_container(existing)
}

fn fresh_xmp_packet(r: u8, pct: u16, pick: u8) -> String {
    let [xmp, microsoft, digikam] = RATING_FIELDS.map(declaration);
    format!(
        "<?xpacket begin=\"\u{FEFF}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\n\
         <x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\n\
         \x20<rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\n\
         \x20\x20<rdf:Description rdf:about=\"\" {xmp} {microsoft} {digikam} \
         xmp:Rating=\"{r}\" MicrosoftPhoto:Rating=\"{pct}\" digiKam:PickLabel=\"{pick}\"/>\n\
         \x20</rdf:RDF>\n\
         </x:xmpmeta>\n\
         <?xpacket end=\"w\"?>"
    )
}

/// Brings an XMP packet to `meta`, touching only the fields that differ from it.
fn try_patch_xmp_packet(existing: Option<&str>, meta: &ImageRatingMeta) -> Result<String, String> {
    let unchanged = existing.filter(|raw| {
        Rdf::scan(raw).is_some_and(|rdf| {
            let old = meta_in(&rdf);
            is_rated_in(&rdf) && (old.rating, old.pick_label) == (meta.rating, meta.pick_label)
        })
    });
    let xml = match unchanged {
        Some(raw) => raw.to_string(),
        None => patch_xmp_rating(existing, meta)?,
    };
    write_tags(&write_label(&xml, &meta.color)?, &meta.tags)
}

/// Non-destructively patches `xmp:Rating`, `MicrosoftPhoto:Rating`, and `digiKam:PickLabel`
/// inside an existing XMP packet while preserving all other namespaces and tags (Lightroom,
/// Camera Raw, EXIF, IPTC, keywords, etc.). Refuses to overwrite unreadable or unrecognized
/// non-empty XMP packets.
fn patch_xmp_rating(existing: Option<&str>, meta: &ImageRatingMeta) -> Result<String, String> {
    let r = meta.rating.min(5);
    let pct = rating_to_percent(r);
    let pick = match meta.pick_label {
        PICK_REJECTED | PICK_PENDING | PICK_ACCEPTED => meta.pick_label,
        _ => PICK_NONE,
    };

    let Some(raw) = existing else {
        return Ok(fresh_xmp_packet(r, pct, pick));
    };

    let rdf = Rdf::scan(raw).ok_or(UNREADABLE_XMP)?;
    if !rdf.has_description() {
        return if is_empty_xmp(raw) { Ok(fresh_xmp_packet(r, pct, pick)) } else { Err(UNREADABLE_XMP.into()) };
    }
    // Writers such as ExifTool emit one `rdf:Description` per namespace, so a stale value may sit
    // on any of them, not only on the first one that gets the new values.
    let bare = rdf.without(&RATING_FIELDS)?;
    let values = [r.to_string(), pct.to_string(), pick.to_string()];
    let new: Vec<_> = RATING_FIELDS.into_iter().zip(values).collect();
    Rdf::scan(&bare).ok_or(UNREADABLE_XMP)?.with_attributes(&new)
}

#[cfg(test)]
pub fn patch_xmp_packet(existing: Option<&str>, meta: ImageRatingMeta) -> String {
    try_patch_xmp_packet(existing, &meta).expect("test XMP packet should be patchable")
}

// ============================================================================
// Zero-Offset-Shift EXIF TIFF IFD0 Reader & Patcher (preserves MakerNotes!)
// ============================================================================

const TAG_EXIF_ORIENTATION: u16 = 0x0112;
const TAG_EXIF_RATING: u16 = 0x4746;
const TAG_EXIF_RATING_PERCENT: u16 = 0x4749;
const TAG_EXIF_XP_KEYWORDS: u16 = 0x9C9E;
const TIFF_TYPE_SHORT: u16 = 3;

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

/// Position and byte length of the keywords Windows Explorer stores in IFD0 as `XPKeywords`:
/// `;`-separated UTF-16LE text.
fn find_xp_keywords(tiff: &[u8]) -> Option<(usize, usize, usize)> {
    let le = match tiff.get(..4)? {
        [b'I', b'I', 0x2A, 0x00] => true,
        [b'M', b'M', 0x00, 0x2A] => false,
        _ => return None,
    };
    let ifd0 = read_u32_e(tiff.get(..8)?, 4, le) as usize;
    let count = usize::from(read_u16_e(tiff.get(ifd0..ifd0.checked_add(2)?)?, 0, le));
    let entry = (0..count).map(|i| ifd0 + 2 + i * 12).find_map(|off| {
        let raw = tiff.get(off..off + 12)?;
        (read_u16_e(raw, 0, le) == TAG_EXIF_XP_KEYWORDS && read_u16_e(raw, 2, le) == 1)
            .then_some(off)
    })?;
    let len = read_u32_e(tiff, entry + 4, le) as usize;
    let start = if len <= 4 { entry + 8 } else { read_u32_e(tiff, entry + 8, le) as usize };
    tiff.get(start..start.checked_add(len)?)?;
    Some((entry, start, len))
}

fn read_xp_keywords(tiff: &[u8]) -> Vec<String> {
    let Some((_, start, len)) = find_xp_keywords(tiff) else {
        return Vec::new();
    };
    let units: Vec<u16> =
        tiff[start..start + len].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    String::from_utf16_lossy(&units)
        .trim_end_matches('\0')
        .split(';')
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .collect()
}

/// The EXIF block for `meta`: rating fields updated, and tags that are gone also taken out of
/// Explorer's own list, which it would otherwise keep showing.
fn patch_exif(existing: Option<&[u8]>, meta: &ImageRatingMeta, with_orientation: bool) -> Vec<u8> {
    let mut tiff = match existing {
        // Tag and label edits need no new directory for a rating that hasn't changed.
        Some(old) if read_exif_rating(old).unwrap_or(0) == meta.rating => old.to_vec(),
        _ => patch_exif_tiff(existing, meta.rating),
    };
    drop_xp_keywords(&mut tiff, &meta.tags);
    if with_orientation && let Some(turnable) = with_ifd0_values(&tiff, &[(TAG_EXIF_ORIENTATION, 1)]) {
        tiff = turnable;
    }
    tiff
}

fn drop_xp_keywords(tiff: &mut [u8], tags: &TagSet) {
    let Some((entry, start, len)) = find_xp_keywords(tiff) else {
        return;
    };
    let keep = KeepRule::new(tags);
    let mut words = read_xp_keywords(tiff);
    let before = words.len();
    words.retain(|w| keep.keeps(w));
    if words.len() == before {
        return;
    }
    let text: Vec<u8> = words
        .join(";")
        .encode_utf16()
        .chain(std::iter::once(0))
        .flat_map(u16::to_le_bytes)
        .collect();
    // Shorter than before, so it fits where the old text was.
    if text.len() > len {
        return;
    }
    let le = tiff.starts_with(b"II");
    tiff[start..start + len].fill(0);
    write_u32_e(tiff, entry + 4, text.len() as u32, le);
    if text.len() <= 4 {
        tiff[entry + 8..entry + 12].fill(0);
        tiff[entry + 8..entry + 8 + text.len()].copy_from_slice(&text);
    } else {
        tiff[start..start + text.len()].copy_from_slice(&text);
    }
}

/// Appends a copy of IFD0 that has these values, so that no existing offset moves. `None` if the
/// block is damaged.
fn with_ifd0_values(src: &[u8], values: &[(u16, u16)]) -> Option<Vec<u8>> {
    let le = match src.get(..4)? {
        [b'I', b'I', 0x2A, 0x00] => true,
        [b'M', b'M', 0x00, 0x2A] => false,
        _ => return None,
    };
    let ifd0 = read_u32_e(src.get(..8)?, 4, le) as usize;
    let count = usize::from(read_u16_e(src.get(ifd0..ifd0.checked_add(2)?)?, 0, le));
    let entries_end = ifd0 + 2 + count * 12;
    let next_ifd = read_u32_e(src.get(entries_end..entries_end.checked_add(4)?)?, 0, le);
    let mut entries: Vec<(u16, [u8; 12])> = src[ifd0 + 2..entries_end]
        .chunks_exact(12)
        .filter_map(|raw| Some((read_u16_e(raw, 0, le), raw.try_into().ok()?)))
        .filter(|(tag, _)| values.iter().all(|(new, _)| new != tag))
        .collect();
    entries.extend(values.iter().map(|&(tag, value)| (tag, make_short_ifd_entry(tag, value, le))));
    entries.sort_by_key(|(tag, _)| *tag);

    let mut out = Vec::with_capacity(src.len() + entries.len() * 12 + 7);
    out.extend_from_slice(src);
    if out.len() % 2 != 0 {
        out.push(0);
    }
    let new_ifd0 = out.len() as u32;
    write_u32_e(&mut out, 4, new_ifd0, le);
    let count = entries.len() as u16;
    out.extend_from_slice(&if le { count.to_le_bytes() } else { count.to_be_bytes() });
    out.extend(entries.iter().flat_map(|(_, raw)| raw));
    out.extend_from_slice(&if le { next_ifd.to_le_bytes() } else { next_ifd.to_be_bytes() });
    Some(out)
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
                    }

                    // Fast path: both SHORT entries already exist -> overwrite inline in place!
                    if let (Some(ro), Some(po)) = (rating_off, pct_off) {
                        let mut out = src.to_vec();
                        write_u16_e(&mut out, ro + 8, r_val, le);
                        write_u16_e(&mut out, po + 8, pct_val, le);
                        return out;
                    }

                    let values = [(TAG_EXIF_RATING, r_val), (TAG_EXIF_RATING_PERCENT, pct_val)];
                    if let Some(out) = with_ifd0_values(src, &values) {
                        return out;
                    }
                }
            }
        }
        // Damaged or unfamiliar EXIF: keep it byte for byte (the rating still goes to XMP)
        // instead of replacing the camera's metadata with a two-tag stub.
        return src.to_vec();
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

fn write_jpeg_metadata(bytes: &[u8], meta: &ImageRatingMeta, with_orientation: bool) -> Result<Vec<u8>, String> {
    if bytes.len() < 4 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return Err("Invalid JPEG header".into());
    }
    let (old_exif, old_xmp) = read_jpeg_exif_xmp(bytes);
    let new_tiff = patch_exif(old_exif.as_deref(), meta, with_orientation);
    let new_xmp = try_patch_xmp_packet(old_xmp.as_deref(), meta)?;

    // No room left in the 64 KiB segment for a new IFD0: at least keep the existing tags in step.
    let new_tiff = if JPEG_EXIF_PREFIX.len() + new_tiff.len() + 2 > 65_535 {
        let mut tiff = patch_exif_rating_inline(old_exif.unwrap_or_default(), meta.rating);
        drop_xp_keywords(&mut tiff, &meta.tags);
        tiff
    } else {
        new_tiff
    };
    let new_xmp_payload_len = JPEG_XMP_PREFIX.len() + new_xmp.len();
    if new_xmp_payload_len + 2 > 65_535 {
        return Err("XMP packet exceeds JPEG APP1 64 KiB segment limit".into());
    }

    let mut out = Vec::with_capacity(bytes.len() + 2048);
    out.extend_from_slice(&[0xFF, 0xD8]);

    let mut pos = 2usize;
    let mut inserted = false;
    let (mut exif_replaced, mut xmp_replaced) = (false, false);
    // Range of the MPF TIFF block in `out`, and how many bytes were dropped behind it.
    let mut mpf_range: Option<std::ops::Range<usize>> = None;
    let mut removed_after_mpf = 0usize;

    let emit_app1 = |dst: &mut Vec<u8>, prefix: &[u8], data: &[u8]| {
        let len = (2 + prefix.len() + data.len()) as u16;
        dst.extend_from_slice(&[0xFF, 0xE1]);
        dst.extend_from_slice(&len.to_be_bytes());
        dst.extend_from_slice(prefix);
        dst.extend_from_slice(data);
    };
    let emit_once = |dst: &mut Vec<u8>, inserted: &mut bool| {
        if !*inserted {
            emit_app1(dst, JPEG_EXIF_PREFIX, &new_tiff);
            emit_app1(dst, JPEG_XMP_PREFIX, new_xmp.as_bytes());
            *inserted = true;
        }
    };

    while pos < bytes.len() {
        let seg_start = pos;
        if bytes[pos] != 0xFF {
            // Unexpected trailing bytes; copy remainder verbatim.
            emit_once(&mut out, &mut inserted);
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
            emit_once(&mut out, &mut inserted);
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

        let is_old_exif =
            marker == 0xE1 && !exif_replaced && payload.starts_with(JPEG_EXIF_PREFIX);
        let is_xmp = marker == 0xE1 && payload.starts_with(JPEG_XMP_PREFIX);
        let is_old_xmp =
            is_xmp && !xmp_replaced && std::str::from_utf8(&payload[JPEG_XMP_PREFIX.len()..]).is_ok();
        if is_xmp && old_xmp.is_none() {
            return Err(UNREADABLE_XMP.into());
        }
        if is_old_exif || is_old_xmp {
            // Replaced by our newly emitted APP1 segments. Further segments are kept: some cameras
            // continue oversized EXIF there.
            exif_replaced |= is_old_exif;
            xmp_replaced |= is_old_xmp;
            if mpf_range.is_some() {
                removed_after_mpf += seg_end - seg_start;
            }
        } else if marker == 0xE0 {
            // Keep APP0 (JFIF) first, then immediately emit our updated APP1 Exif + XMP.
            out.extend_from_slice(&bytes[seg_start..seg_end]);
            emit_once(&mut out, &mut inserted);
        } else {
            emit_once(&mut out, &mut inserted);
            out.extend_from_slice(&bytes[seg_start..seg_end]);
            if marker == 0xE2 && mpf_range.is_none() && payload.starts_with(b"MPF\0") {
                mpf_range = Some(out.len() - payload.len() + 4..out.len());
            }
        }
        pos = seg_end;
    }

    if let Some(range) = mpf_range
        && removed_after_mpf > 0
    {
        shift_mpf_offsets(&mut out[range], removed_after_mpf as u32);
    }
    Ok(out)
}

/// Overwrites whichever of `EXIF:Rating` / `EXIF:RatingPercent` IFD0 already has, without growing.
fn patch_exif_rating_inline(mut tiff: Vec<u8>, rating: u8) -> Vec<u8> {
    let le = tiff.starts_with(b"II");
    let ifd0 = if tiff.len() >= 8 { read_u32_e(&tiff, 4, le) as usize } else { return tiff };
    if ifd0.checked_add(2).is_none_or(|e| e > tiff.len()) {
        return tiff;
    }
    for i in 0..read_u16_e(&tiff, ifd0, le) as usize {
        let off = ifd0 + 2 + i * 12;
        if off + 12 > tiff.len() {
            break;
        }
        let value = match read_u16_e(&tiff, off, le) {
            TAG_EXIF_RATING => u16::from(rating.min(5)),
            TAG_EXIF_RATING_PERCENT => rating_to_percent(rating),
            _ => continue,
        };
        if read_u32_e(&tiff, off + 4, le) != 1 {
            continue;
        }
        match read_u16_e(&tiff, off + 2, le) {
            TIFF_TYPE_SHORT | 8 => write_u16_e(&mut tiff, off + 8, value, le),
            4 | 9 => write_u32_e(&mut tiff, off + 8, u32::from(value), le),
            _ => {}
        }
    }
    tiff
}

/// MPF (CIPA DC-007) stores the position of embedded previews relative to its own header, so they
/// have to follow when a segment between the two disappears.
fn shift_mpf_offsets(tiff: &mut [u8], removed: u32) {
    let le = tiff.starts_with(b"II");
    if tiff.len() < 8 {
        return;
    }
    let ifd = read_u32_e(tiff, 4, le) as usize;
    if ifd.checked_add(2).is_none_or(|e| e > tiff.len()) {
        return;
    }
    for i in 0..read_u16_e(tiff, ifd, le) as usize {
        let off = ifd + 2 + i * 12;
        if off + 12 > tiff.len() {
            return;
        }
        if read_u16_e(tiff, off, le) != 0xB002 {
            continue;
        }
        let entries = read_u32_e(tiff, off + 4, le) as usize / 16;
        let base = read_u32_e(tiff, off + 8, le) as usize;
        for n in 0..entries {
            let Some(at) = base.checked_add(n * 16 + 8).filter(|a| a + 4 <= tiff.len()) else {
                return;
            };
            // The primary image has offset 0 by definition.
            let old = read_u32_e(tiff, at, le);
            if old >= removed {
                write_u32_e(tiff, at, old - removed, le);
            }
        }
    }
}

const PNG_XMP_KEYWORD: &[u8] = b"XML:com.adobe.xmp";

fn png_is_xmp_keyword(data: &[u8]) -> bool {
    data.starts_with(PNG_XMP_KEYWORD) && data.get(PNG_XMP_KEYWORD.len()) == Some(&0)
}

fn png_is_xmp_itxt(data: &[u8]) -> Option<String> {
    if !png_is_xmp_keyword(data) || data.len() < PNG_XMP_KEYWORD.len() + 5 {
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

fn write_png_metadata(bytes: &[u8], meta: &ImageRatingMeta, with_orientation: bool) -> Result<Vec<u8>, String> {
    if bytes.len() < 8 || &bytes[0..8] != b"\x89PNG\r\n\x1a\n" {
        return Err("Invalid PNG signature".into());
    }
    let (old_exif, old_xmp) = read_png_exif_xmp(bytes);
    let new_tiff = patch_exif(old_exif.as_deref(), meta, with_orientation);
    let new_xmp = try_patch_xmp_packet(old_xmp.as_deref(), meta)?;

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
        let is_xmp = ctype == b"iTXt" && png_is_xmp_keyword(data);
        if is_xmp && png_is_xmp_itxt(data).is_none() {
            // Compressed or non-UTF-8: a second packet next to it would contradict it.
            return Err(UNREADABLE_XMP.into());
        }
        if ctype == b"eXIf" || is_xmp {
            // Skip old EXIF/XMP; re-emitted cleanly before the first image/frame chunk.
        } else if (ctype == b"fcTL" || ctype == b"IDAT" || ctype == b"IEND") && !inserted {
            push_png_chunk(&mut out, b"eXIf", &new_tiff);
            push_png_chunk(&mut out, b"iTXt", &itxt_data);
            inserted = true;
            if ctype == b"IEND" {
                // Keep anything appended after IEND (some tools store their own data there).
                out.extend_from_slice(&bytes[pos..]);
                break;
            }
            out.extend_from_slice(&bytes[pos..chunk_end]);
        } else if ctype == b"IEND" {
            out.extend_from_slice(&bytes[pos..]);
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

fn write_webp_metadata(bytes: &[u8], meta: &ImageRatingMeta, with_orientation: bool) -> Result<Vec<u8>, String> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
        return Err("Invalid WebP header".into());
    }
    let (old_exif, old_xmp) = read_webp_exif_xmp(bytes);
    let new_tiff = patch_exif(old_exif.as_deref(), meta, with_orientation);
    let new_xmp = try_patch_xmp_packet(old_xmp.as_deref(), meta)?;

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
            if &fourcc == b"XMP " && old_xmp.is_none() {
                return Err(UNREADABLE_XMP.into());
            }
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
        let has_iccp = chunks.iter().any(|(c, _)| c == b"ICCP");
        let has_alph_chunk = chunks.iter().any(|(c, _)| c == b"ALPH");
        let has_anim = chunks.iter().any(|(c, _)| c == b"ANIM");
        vp8x[0] = 0x08
            | 0x04
            | if has_alpha || has_alph_chunk { 0x10 } else { 0 }
            | if has_iccp { 0x20 } else { 0 }
            | if has_anim { 0x02 } else { 0 };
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

    let body_len = u32::try_from(body.len())
        .map_err(|_| "WebP container exceeds 4 GiB RIFF limit".to_string())?;
    let mut out = Vec::with_capacity(8 + body.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&body_len.to_le_bytes());
    out.extend_from_slice(&body);
    // A few stray bytes at the end, too short for another chunk.
    out.extend_from_slice(bytes.get(pos..).unwrap_or_default());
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
            (16usize, usize::try_from(size64).map_err(|_| "ISOBMFF box size overflow")?)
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
    if pos < bytes.len() {
        return Err("Stray bytes after the last ISOBMFF box".into());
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
    // Metadata boxes are tiny; the cap stops a crafted file from expanding into gigabytes.
    const MAX_METADATA_BYTES: u64 = 64 * 1024 * 1024;
    let decomp = brotli_decompressor::Decompressor::new(compressed, 4096);
    let mut out = Vec::new();
    decomp.take(MAX_METADATA_BYTES + 1).read_to_end(&mut out).ok()?;
    (out.len() as u64 <= MAX_METADATA_BYTES).then_some(out)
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

/// `xml ` boxes may hold any XML document; only XMP packets are ours to read and replace.
fn is_xmp_packet(xml: &str) -> bool {
    xml.contains("<x:xmpmeta") || xml.contains("<rdf:RDF") || xml.contains("<rdf:Description")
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
            && is_xmp_packet(s)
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
                && is_xmp_packet(s)
            {
                xmp = Some(s.to_string());
            }
        }
    }
    (exif, xmp)
}

fn write_jxl_metadata(
    bytes: &[u8],
    kind: ContainerKind,
    meta: &ImageRatingMeta,
) -> Result<Vec<u8>, String> {
    match kind {
        ContainerKind::JxlBare => {
            // Losslessly wrap the bare JXL codestream into a standard ISOBMFF JXL container.
            let new_tiff = patch_exif(None, meta, false);
            let new_xmp = try_patch_xmp_packet(None, meta)?;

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
            let new_tiff = patch_exif(old_exif.as_deref(), meta, false);
            let new_xmp = try_patch_xmp_packet(old_xmp.as_deref(), meta)?;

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
                if is_replaced_meta {
                    let is_xmp = &bx.box_type == b"xml "
                        || (&bx.box_type == b"brob" && bx.payload.starts_with(b"xml "));
                    if is_xmp {
                        let raw = if &bx.box_type == b"brob" {
                            decompress_brotli(&bx.payload[4..])
                        } else {
                            Some(bx.payload.to_vec())
                        };
                        match raw.as_deref().map(std::str::from_utf8) {
                            Some(Ok(xml)) if is_xmp_packet(xml) => {}
                            Some(Ok(_)) => push_isom_box(&mut out, &bx.box_type, bx.payload),
                            _ => return Err(UNREADABLE_XMP.into()),
                        }
                    }
                    if !is_xmp && old_exif.is_none() && bx.payload.len() > 4 {
                        return Err("Existing EXIF metadata is unreadable; left the file unchanged".into());
                    }
                } else {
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
                && is_xmp_packet(s)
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
                    && is_xmp_packet(s)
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
///
/// An error means "unknown", which must never be mistaken for "unrated".
pub fn read_image_metadata(path: &Path) -> std::io::Result<ImageRatingMeta> {
    read_metadata_and_exif(path).map(|(meta, _)| meta)
}

/// Also returns the embedded EXIF block of the formats whose header is read anyway.
pub fn read_metadata_and_exif(path: &Path) -> std::io::Result<(ImageRatingMeta, Option<Vec<u8>>)> {
    // Prefer embedded metadata for supported containers via streaming header reads.
    if supports_embedded_metadata(path) {
        let mut file = fs::File::open(path)?;
        let mut magic = [0u8; 12];
        let n = file.read(&mut magic)?;
        let (exif, xmp) = match detect_container(&magic[..n]) {
            ContainerKind::Jpeg => read_jpeg_exif_xmp_stream(&mut file),
            ContainerKind::Png => read_png_exif_xmp_stream(&mut file),
            ContainerKind::Webp => read_webp_exif_xmp_stream(&mut file),
            ContainerKind::JxlContainer => read_jxl_exif_xmp_stream(&mut file),
            _ => (None, None),
        };
        return Ok((with_sidecar_fallback(path, exif.as_deref(), xmp.as_deref())?, exif));
    }
    Ok((read_sidecar(path)?, None))
}

fn read_sidecar(path: &Path) -> std::io::Result<ImageRatingMeta> {
    match find_existing_sidecar(path).map(fs::read) {
        // Unknown is not the same as unrated, for example when a RAW is hidden behind its JPEG.
        Some(Ok(raw)) => std::str::from_utf8(&raw)
            .ok()
            .and_then(Rdf::scan)
            .map(|rdf| meta_in(&rdf))
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidData, UNREADABLE_XMP)),
        Some(Err(e)) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(ImageRatingMeta::default()),
    }
}

/// What the EXIF and XMP blocks embedded in an image say.
fn embedded_meta(exif: Option<&[u8]>, xmp: Option<&str>) -> ImageRatingMeta {
    let mut meta = xmp.map(parse_xmp_meta).unwrap_or_default();
    let Some(tiff) = exif else { return meta };
    // An explicit `xmp:Rating="0"` or `MicrosoftPhoto:Rating="0"` means "cleared": do not
    // resurrect an older rating from EXIF.
    if meta.rating == 0
        && !xmp.is_some_and(has_explicit_rating)
        && let Some(r) = read_exif_rating(tiff)
    {
        meta.rating = r;
    }
    // Explorer shows the keywords from both places, and so do we.
    let words = read_xp_keywords(tiff);
    if !words.is_empty() {
        meta.tags = read_tags(xmp, words);
    }
    meta
}

/// Embedded metadata, completed from an existing sidecar as long as nothing has been rated in the
/// image itself (every edit stores a rating, and a sidecar may belong to a RAW sibling).
fn with_sidecar_fallback(
    path: &Path,
    exif: Option<&[u8]>,
    xmp: Option<&str>,
) -> std::io::Result<ImageRatingMeta> {
    let mut meta = embedded_meta(exif, xmp);
    if (meta.rating, meta.pick_label) != (0, PICK_NONE) || xmp.is_some_and(has_explicit_rating) {
        return Ok(meta);
    }
    let side = read_sidecar(path)?;
    meta.rating = side.rating;
    meta.pick_label = side.pick_label;
    if meta.color.is_none() {
        meta.color = side.color;
    }
    if meta.tags.is_empty() {
        meta.tags = side.tags;
    }
    Ok(meta)
}

fn read_metadata_contained(path: &Path) -> Option<ImageRatingMeta> {
    contain_decoder_panic(None, || read_image_metadata(path).ok())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteOutcome {
    WrittenEmbedded,
    WrittenSidecar(PathBuf),
    SkippedSidecarsDisabled,
}

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Follows a symlinked photo to the real file so the atomic replace updates the original
/// instead of turning the link into a detached copy.
fn resolve_symlink(path: &Path) -> PathBuf {
    match fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() => {
            fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
        }
        _ => path.to_path_buf(),
    }
}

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
fn notify_shell_item_updated(path: &Path) {
    let clean = crate::core::folder::strip_verbatim_prefix(path);
    let wide = to_wide_null(Path::new(&clean));
    unsafe {
        SHChangeNotify(
            SHCNE_UPDATEITEM,
            SHCNF_PATHW,
            Some(wide.as_ptr() as *const _),
            None,
        );
    }
}

/// Size and modification time, used to notice that another program changed a file meanwhile.
type FileStamp = (u64, std::time::SystemTime);

/// `None` if the file does not exist (or can't be examined).
pub(super) fn file_stamp(path: &Path) -> Option<FileStamp> {
    let m = fs::metadata(path).ok()?;
    Some((m.len(), m.modified().ok()?))
}

const CHANGED_MEANWHILE: &str = "The file was changed, moved or deleted by another program";

/// Gives the replacement file everything of the original that is not its content: alternate data
/// streams, attributes, permissions and times.
#[cfg(windows)]
fn create_replacement(target: &Path, tmp: &Path) -> std::io::Result<fs::File> {
    use std::os::windows::fs::MetadataExt;
    use windows::Win32::Foundation::{LocalFree, HLOCAL};
    use windows::Win32::Security::Authorization::{
        GetNamedSecurityInfoW, SetNamedSecurityInfoW, SE_FILE_OBJECT,
    };
    use windows::Win32::Security::{
        GetSecurityDescriptorControl, ACL, DACL_SECURITY_INFORMATION,
        PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, SE_DACL_PROTECTED,
        UNPROTECTED_DACL_SECURITY_INFORMATION,
    };
    use windows::Win32::Storage::FileSystem::{
        FindClose, FindFirstStreamW, FindNextStreamW, FindStreamInfoStandard, SetFileAttributesW,
        FILE_ATTRIBUTE_COMPRESSED, FILE_ATTRIBUTE_ENCRYPTED, FILE_ATTRIBUTE_HIDDEN,
        FILE_ATTRIBUTE_NOT_CONTENT_INDEXED, FILE_ATTRIBUTE_SYSTEM, FILE_FLAGS_AND_ATTRIBUTES,
        WIN32_FIND_STREAM_DATA,
    };

    let (target_w, tmp_w) = (to_wide_null(target), to_wide_null(tmp));
    let (target_p, tmp_p) = (PCWSTR(target_w.as_ptr()), PCWSTR(tmp_w.as_ptr()));
    let attributes = fs::metadata(target)?.file_attributes();
    let mut alt_streams: Vec<String> = Vec::new();
    let mut streams_incomplete = false;
    unsafe {
        let mut data = WIN32_FIND_STREAM_DATA::default();
        let out = std::ptr::from_mut(&mut data).cast();
        // Fails on drives without ADS support, where there are no alternate streams to keep.
        if let Ok(find) = FindFirstStreamW(target_p, FindStreamInfoStandard, out, None) {
            loop {
                let len = data
                    .cStreamName
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(data.cStreamName.len());
                let name = String::from_utf16_lossy(&data.cStreamName[..len]);
                // Skip the main file content stream (`::$DATA`).
                if !name.eq_ignore_ascii_case("::$DATA") {
                    if name.starts_with(':') {
                        alt_streams.push(name);
                    } else {
                        streams_incomplete = true;
                    }
                }
                if FindNextStreamW(find, out).is_err() {
                    break;
                }
            }
            let _ = FindClose(find);
        }
    }
    let needs_full_copy = streams_incomplete
        || attributes & (FILE_ATTRIBUTE_ENCRYPTED.0 | FILE_ATTRIBUTE_COMPRESSED.0) != 0;
    let file = if needs_full_copy {
        // Rare (EFS encrypted or NTFS compressed). A real copy keeps those flags; content is
        // overwritten immediately afterwards.
        fs::copy(target, tmp)?;
        fs::OpenOptions::new().write(true).open(tmp)?
    } else {
        let file = fs::OpenOptions::new().write(true).create_new(true).open(tmp)?;
        let keep = attributes
            & (FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM | FILE_ATTRIBUTE_NOT_CONTENT_INDEXED).0;
        if keep != 0 {
            unsafe { SetFileAttributesW(tmp_p, FILE_FLAGS_AND_ATTRIBUTES(keep)) }?;
        }
        // Copy only tiny alternate data streams (such as `:Zone.Identifier`) instead of
        // duplicating the multi-megabyte main image stream twice on disk.
        for stream_suffix in &alt_streams {
            let mut src_stream = target.as_os_str().to_os_string();
            src_stream.push(stream_suffix);
            let mut dst_stream = tmp.as_os_str().to_os_string();
            dst_stream.push(stream_suffix);
            let mut src_f = fs::File::open(PathBuf::from(src_stream))?;
            let mut dst_f = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(PathBuf::from(dst_stream))?;
            std::io::copy(&mut src_f, &mut dst_f)?;
            dst_f.sync_all()?;
        }
        file
    };
    unsafe {
        // Best effort, like the times: network drives often don't allow it.
        let mut dacl: *mut ACL = std::ptr::null_mut();
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        if GetNamedSecurityInfoW(
            target_p,
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            None,
            None,
            Some(&mut dacl),
            None,
            &mut descriptor,
        )
        .is_ok()
        {
            let (mut control, mut revision) = (0u16, 0u32);
            let _ = GetSecurityDescriptorControl(descriptor, &mut control, &mut revision);
            let inherit = if control & SE_DACL_PROTECTED.0 != 0 {
                PROTECTED_DACL_SECURITY_INFORMATION
            } else {
                UNPROTECTED_DACL_SECURITY_INFORMATION
            };
            if !dacl.is_null() {
                let _ = SetNamedSecurityInfoW(
                    tmp_p,
                    SE_FILE_OBJECT,
                    DACL_SECURITY_INFORMATION | inherit,
                    None,
                    None,
                    Some(dacl),
                    None,
                );
            }
            let _ = LocalFree(Some(HLOCAL(descriptor.0)));
        }
    }
    Ok(file)
}

/// Replaces the content of `target` so that a crash or power cut at any moment leaves either the
/// complete old or the complete new file under its name:
/// 1. Write everything to a temp file in the same directory and flush it to the disk
/// 2. Rename it over the original, which NTFS does in a single step. (`ReplaceFileW` does not: it
///    moves the original away first, and a crash right then leaves no file under that name.)
/// 3. `SHChangeNotify(SHCNE_UPDATEITEM)` so Explorer immediately refreshes stars
///
/// `before` is the state of `target` when its content was read (`None`: it did not exist). If that
/// has changed, nothing is written and the error is `CHANGED_MEANWHILE`.
#[cfg(windows)]
pub(super) fn atomic_write_file(
    target: &Path,
    new_bytes: &[u8],
    preserve_mtime: bool,
    before: Option<FileStamp>,
) -> Result<(), String> {
    let resolved = resolve_symlink(target);
    let target = resolved.as_path();
    let parent = target
        .parent()
        .ok_or_else(|| "Target file has no parent directory".to_string())?;
    let file_name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_string());
    if file_stamp(target) != before {
        return Err(CHANGED_MEANWHILE.into());
    }
    if before.is_some() && fs::metadata(target).is_ok_and(|m| m.permissions().readonly()) {
        return Err("File is read-only".to_string());
    }
    let pid = std::process::id();
    let tmp_path = loop {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = parent.join(format!(".{file_name}{TMP_MARKER}{pid}.{seq}"));
        // Never reuse a leftover of a crashed run that happened to have the same process id.
        if !path.exists() {
            break path;
        }
    };

    let write_tmp = || -> std::io::Result<()> {
        let mut f = if before.is_some() {
            create_replacement(target, &tmp_path)?
        } else {
            fs::OpenOptions::new().write(true).create_new(true).open(&tmp_path)?
        };
        f.write_all(new_bytes)?;
        f.set_len(new_bytes.len() as u64)?;
        if let Some((created, _, modified)) = read_file_times(target) {
            let modified = preserve_mtime.then_some(&modified as *const _);
            let handle = HANDLE(std::os::windows::io::AsRawHandle::as_raw_handle(&f));
            unsafe {
                let _ = SetFileTime(handle, Some(&created), None, modified);
            }
        }
        f.sync_all()?;
        if f.metadata()?.len() != new_bytes.len() as u64 {
            return Err(std::io::Error::other("incomplete"));
        }
        Ok(())
    };
    if let Err(e) = write_tmp() {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("Failed to write temp file: {e}"));
    }

    let target_w = to_wide_null(target);
    let tmp_w = to_wide_null(&tmp_path);
    let mut last_err = String::new();
    for attempt in 0..5 {
        if attempt > 0 {
            std::thread::sleep(std::time::Duration::from_millis(25 * attempt));
        }
        if file_stamp(target) != before {
            last_err = CHANGED_MEANWHILE.into();
            break;
        }
        // A new file must not overwrite one that appears at the last moment.
        let flags = if before.is_some() {
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH
        } else {
            MOVEFILE_WRITE_THROUGH
        };
        match unsafe { MoveFileExW(PCWSTR(tmp_w.as_ptr()), PCWSTR(target_w.as_ptr()), flags) } {
            Ok(()) => {
                notify_shell_item_updated(target);
                return Ok(());
            }
            Err(e) => last_err = format!("The file is in use or protected: {}", e.message()),
        }
    }
    let _ = fs::remove_file(&tmp_path);
    Err(last_err)
}

/// Part of the names of temp files, followed by process id and a number.
pub const TMP_MARKER: &str = ".imgview.tmp.";

/// Removes temp files that a crashed or killed imgview left behind. They never hold the only copy
/// of anything: the original stays in place until the finished temp file replaces it. To be sure,
/// a file is only removed while a non-empty original exists next to it.
#[cfg(windows)]
pub fn remove_stale_temp_files(files: Vec<PathBuf>) {
    use windows::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };
    let is_running_imgview = |pid: u32| unsafe {
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let out = windows::core::PWSTR(buf.as_mut_ptr());
        let named = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, out, &mut len).is_ok();
        // An ended process can still be opened while another program holds on to it.
        let mut exit_code = 0;
        let ended = GetExitCodeProcess(process, &mut exit_code).is_ok()
            && exit_code != STILL_ACTIVE.0 as u32;
        let _ = CloseHandle(process);
        if ended {
            return false;
        }
        // The id may belong to an unrelated program by now.
        !named || String::from_utf16_lossy(&buf[..len as usize]).to_lowercase().contains("imgview")
    };
    for tmp in files {
        let Some(name) = tmp.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Some((original, id)) = name.strip_prefix('.').and_then(|n| n.rsplit_once(TMP_MARKER))
        else {
            continue;
        };
        let Some((Ok(pid), Ok(_))) =
            id.split_once('.').map(|(p, s)| (p.parse::<u32>(), s.parse::<u64>()))
        else {
            continue;
        };
        // Another computer may be writing to a shared folder right now.
        let old_enough = fs::metadata(&tmp)
            .and_then(|m| m.modified())
            .is_ok_and(|t| t.elapsed().is_ok_and(|age| age.as_secs() >= 60));
        let original_exists =
            fs::metadata(tmp.with_file_name(original)).is_ok_and(|m| m.is_file() && m.len() > 0);
        if old_enough && original_exists && !is_running_imgview(pid) {
            let _ = fs::remove_file(&tmp);
        }
    }
}

/// Crash-safe POSIX atomic file write:
/// 1. Capture existing mtime & permissions (if target exists)
/// 2. Write full bytes to a sibling temp file & `sync_all()`
/// 3. Restore extended attributes, original permissions and optional `mtime` via `set_modified()`
/// 4. Atomically `fs::rename()` over target and best-effort fsync parent dir
#[cfg(not(windows))]
pub(super) fn atomic_write_file(
    target: &Path,
    new_bytes: &[u8],
    preserve_mtime: bool,
    before: Option<FileStamp>,
) -> Result<(), String> {
    let resolved = resolve_symlink(target);
    let target = resolved.as_path();
    if file_stamp(target) != before {
        return Err(CHANGED_MEANWHILE.into());
    }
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
    let tmp_path = parent_dir.join(format!(".{file_name}{TMP_MARKER}{pid}.{seq}"));

    let existing_meta = fs::metadata(target).ok();
    // `rename` only needs a writable directory, so write protection must be honoured explicitly.
    if existing_meta.as_ref().is_some_and(|m| m.permissions().readonly()) {
        return Err("File is read-only".to_string());
    }
    let saved_mtime = if preserve_mtime {
        existing_meta.as_ref().and_then(|m| m.modified().ok())
    } else {
        None
    };
    let saved_perms = existing_meta.as_ref().map(|m| m.permissions());

    {
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)
            .map_err(|e| format!("Failed to create temp file: {e}"))?;
        if let Err(e) = f.write_all(new_bytes).and_then(|()| f.sync_all()) {
            let _ = fs::remove_file(&tmp_path);
            return Err(format!("Failed to flush temp file: {e}"));
        }
        #[cfg(target_os = "linux")]
        if existing_meta.is_some()
            && let Err(e) = crate::core::xattr::copy_user_xattrs(target, &tmp_path)
        {
            let _ = fs::remove_file(&tmp_path);
            return Err(format!("Extended attributes could not be kept: {e}"));
        }
        if let Some(perms) = saved_perms {
            let _ = f.set_permissions(perms);
        }
        if let Some(mtime) = saved_mtime {
            let _ = f.set_modified(mtime);
        }
    }

    if file_stamp(target) != before {
        let _ = fs::remove_file(&tmp_path);
        return Err(CHANGED_MEANWHILE.into());
    }
    let replaced = if before.is_none() {
        crate::core::rename::rename_no_replace(&tmp_path, target)
    } else {
        fs::rename(&tmp_path, target)
    };
    if let Err(e) = replaced {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("Atomic replace failed: {e}"));
    }

    if let Ok(dir) = fs::File::open(parent_dir) {
        let _ = dir.sync_all();
    }
    Ok(())
}

/// Everything in an image file except the metadata that a rating edit rewrites, which is the first
/// block of each kind. `None` if the file can't be taken apart.
pub(super) fn untouched_parts(kind: ContainerKind, bytes: &[u8]) -> Option<Vec<&[u8]>> {
    let mut parts = Vec::new();
    let mut pos;
    let (mut exif_seen, mut xmp_seen) = (false, false);
    fn is_first(seen: &mut bool, is_it: bool) -> bool {
        is_it && !std::mem::replace(seen, true)
    }
    match kind {
        ContainerKind::Jpeg => {
            pos = 2;
            loop {
                let marker = *bytes.get(pos + 1)?;
                if bytes[pos] != 0xFF {
                    break;
                }
                if marker == 0xFF {
                    pos += 1;
                    continue;
                }
                if marker == 0xDA || marker == 0xD9 {
                    break;
                }
                if (0xD0..=0xD8).contains(&marker) || marker == 0x01 {
                    parts.push(&bytes[pos..pos + 2]);
                    pos += 2;
                    continue;
                }
                let len = u16::from_be_bytes([*bytes.get(pos + 2)?, *bytes.get(pos + 3)?]);
                let end = pos + 2 + usize::from(len);
                let segment = bytes.get(pos..end).filter(|s| s.len() >= 4)?;
                let payload = &segment[4..];
                let rewritten = match marker {
                    0xE1 => {
                        let xmp = payload.strip_prefix(JPEG_XMP_PREFIX);
                        is_first(&mut xmp_seen, xmp.is_some_and(|x| std::str::from_utf8(x).is_ok()))
                            || is_first(&mut exif_seen, payload.starts_with(JPEG_EXIF_PREFIX))
                    }
                    // Holds file positions that move along.
                    0xE2 => payload.starts_with(b"MPF\0"),
                    _ => false,
                };
                if !rewritten {
                    parts.push(segment);
                }
                pos = end;
            }
        }
        ContainerKind::Png => {
            pos = 8;
            while let Some(head) = bytes.get(pos..pos + 8) {
                let len = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as usize;
                let chunk = bytes.get(pos..pos.checked_add(len)?.checked_add(12)?)?;
                let is_xmp = &head[4..] == b"iTXt" && png_is_xmp_keyword(&chunk[8..]);
                let is_exif = &head[4..] == b"eXIf";
                if !is_first(&mut exif_seen, is_exif) && !is_first(&mut xmp_seen, is_xmp) {
                    parts.push(chunk);
                }
                pos += chunk.len();
                if &head[4..] == b"IEND" {
                    break;
                }
            }
        }
        ContainerKind::Webp => {
            pos = 12;
            while let Some(head) = bytes.get(pos..pos + 8) {
                let len = u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as usize;
                let chunk = bytes.get(pos..pos.checked_add(len)?.checked_add(8)?)?;
                let (is_exif, is_xmp) = (&head[..4] == b"EXIF", &head[..4] == b"XMP ");
                if &head[..4] != b"VP8X"
                    && !is_first(&mut exif_seen, is_exif)
                    && !is_first(&mut xmp_seen, is_xmp)
                {
                    parts.push(chunk);
                }
                pos += chunk.len() + (len & 1);
            }
        }
        ContainerKind::JxlBare => return Some(vec![bytes]),
        ContainerKind::JxlContainer => {
            for b in parse_isom_boxes(bytes).ok()? {
                let is_exif = &b.box_type == b"Exif"
                    || (&b.box_type == b"brob" && b.payload.starts_with(b"Exif"));
                let is_xmp = (&b.box_type == b"xml "
                    && std::str::from_utf8(b.payload).is_ok_and(is_xmp_packet))
                    || (&b.box_type == b"brob"
                        && b.payload.starts_with(b"xml ")
                        && decompress_brotli(&b.payload[4..])
                            .as_deref()
                            .and_then(|raw| std::str::from_utf8(raw).ok())
                            .is_some_and(is_xmp_packet));
                if !is_first(&mut exif_seen, is_exif) && !is_first(&mut xmp_seen, is_xmp) {
                    parts.push(b.payload);
                }
            }
            return Some(parts);
        }
        ContainerKind::Unsupported => return None,
    }
    parts.push(bytes.get(pos..).unwrap_or_default());
    Some(parts)
}

pub(super) fn read_exif_xmp(kind: ContainerKind, bytes: &[u8]) -> (Option<Vec<u8>>, Option<String>) {
    match kind {
        ContainerKind::Jpeg => read_jpeg_exif_xmp(bytes),
        ContainerKind::Png => read_png_exif_xmp(bytes),
        ContainerKind::Webp => read_webp_exif_xmp(bytes),
        ContainerKind::JxlContainer => read_jxl_exif_xmp(bytes),
        ContainerKind::JxlBare | ContainerKind::Unsupported => (None, None),
    }
}

/// Last line of defence against bugs in the code that rebuilds image files: the original is only
/// replaced if the new file still contains the same image data and holds the wanted metadata.
fn check_rewritten(
    kind: ContainerKind,
    old: &[u8],
    new: &[u8],
    meta: &ImageRatingMeta,
) -> Result<(), String> {
    let new_kind = detect_container(new);
    let same_image = match (untouched_parts(kind, old), untouched_parts(new_kind, new)) {
        // A bare codestream was wrapped into a container: signature, file type, codestream.
        (Some(a), Some(b)) if kind == ContainerKind::JxlBare => b.len() == 3 && a[0] == b[2],
        (Some(a), Some(b)) => kind == new_kind && a == b,
        _ => false,
    };
    let old_exif_len = read_exif_xmp(kind, old).0.map_or(0, |e| e.len());
    let (exif, xmp) = read_exif_xmp(new_kind, new);
    if same_image
        && xmp.is_some()
        && exif.as_ref().is_some_and(|e| e.len() >= old_exif_len)
        && embedded_meta(exif.as_deref(), xmp.as_deref()) == *meta
    {
        Ok(())
    } else {
        Err("Unexpected file layout; left the file unchanged".into())
    }
}

fn rewrite_metadata(
    kind: ContainerKind,
    bytes: &[u8],
    meta: &ImageRatingMeta,
    with_orientation: bool,
) -> Result<Vec<u8>, String> {
    let updated = match kind {
        ContainerKind::Jpeg => write_jpeg_metadata(bytes, meta, with_orientation)?,
        ContainerKind::Png => write_png_metadata(bytes, meta, with_orientation)?,
        ContainerKind::Webp => write_webp_metadata(bytes, meta, with_orientation)?,
        _ => write_jxl_metadata(bytes, kind, meta)?,
    };
    check_rewritten(kind, bytes, &updated, meta)?;
    Ok(updated)
}

/// `bytes`, an image that isn't saved yet, with `meta` in it.
pub fn embed_metadata(bytes: &[u8], meta: &ImageRatingMeta) -> Result<Vec<u8>, String> {
    match detect_container(bytes) {
        ContainerKind::Unsupported => Err("This format can't hold ratings and tags".into()),
        kind => rewrite_metadata(kind, bytes, meta, false),
    }
}

/// `bytes`, the content of `path`, with an EXIF orientation that says "as stored". Ratings and tags
/// stay as they are for `path`; as with every edit, those from a sidecar are taken over.
pub(super) fn add_orientation(path: &Path, kind: ContainerKind, bytes: &[u8]) -> Result<Vec<u8>, String> {
    let (exif, xmp) = read_exif_xmp(kind, bytes);
    let meta = with_sidecar_fallback(path, exif.as_deref(), xmp.as_deref())
        .map_err(|e| format!("Cannot read existing XMP sidecar: {e}"))?;
    rewrite_metadata(kind, bytes, &meta, true)
}

/// Whether two versions of an image have the same ratings and tags.
pub(super) fn same_metadata(kind: ContainerKind, a: &[u8], b: &[u8]) -> bool {
    let meta = |bytes| {
        let (exif, xmp) = read_exif_xmp(kind, bytes);
        embedded_meta(exif.as_deref(), xmp.as_deref())
    };
    meta(a) == meta(b)
}

/// Applies `edit` to the metadata the file holds right now.
pub fn write_image_metadata(
    path: &Path,
    edit: &MetaEdit,
    enable_sidecars: bool,
    preserve_mtime: bool,
) -> Result<WriteOutcome, String> {
    let mut result = Err(CHANGED_MEANWHILE.to_string());
    for _ in 0..3 {
        result = try_write_image_metadata(path, edit, enable_sidecars, preserve_mtime);
        // Start over from what the other program has written.
        if !result.as_ref().is_err_and(|e| e == CHANGED_MEANWHILE) || !path.exists() {
            break;
        }
    }
    result
}

fn try_write_image_metadata(
    path: &Path,
    edit: &MetaEdit,
    enable_sidecars: bool,
    preserve_mtime: bool,
) -> Result<WriteOutcome, String> {
    let before = file_stamp(path);
    if before.is_none() {
        // Without this a sidecar would be created for an image that is gone.
        return Err("The image no longer exists".into());
    }
    if supports_embedded_metadata(path) {
        let bytes = fs::read(path).map_err(|e| format!("Failed to read file for metadata: {e}"))?;
        let kind = detect_container(&bytes);
        if kind == ContainerKind::Unsupported {
            return write_sidecar_or_skip(path, edit, enable_sidecars, preserve_mtime);
        }
        let (exif, xmp) = read_exif_xmp(kind, &bytes);
        let stored = with_sidecar_fallback(path, exif.as_deref(), xmp.as_deref())
            .map_err(|e| format!("Cannot read existing XMP sidecar: {e}"))?;
        let meta = &edit.apply(&stored);
        let updated = rewrite_metadata(kind, &bytes, meta, false)?;
        atomic_write_file(path, &updated, preserve_mtime, before)?;
        return Ok(WriteOutcome::WrittenEmbedded);
    }

    write_sidecar_or_skip(path, edit, enable_sidecars, preserve_mtime)
}

fn write_sidecar_or_skip(
    path: &Path,
    edit: &MetaEdit,
    enable_sidecars: bool,
    preserve_mtime: bool,
) -> Result<WriteOutcome, String> {
    if !enable_sidecars {
        return Ok(WriteOutcome::SkippedSidecarsDisabled);
    }
    let sidecar_path = target_sidecar_path(path);
    let before = file_stamp(&sidecar_path);
    let existing = match fs::read_to_string(&sidecar_path) {
        Ok(text) => Some(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        // Unreadable or non-UTF-8 sidecar: it may hold RAW develop settings, never overwrite it.
        Err(e) => return Err(format!("Cannot read existing XMP sidecar: {e}")),
    };
    let meta = edit.apply(&existing.as_deref().map(parse_xmp_meta).unwrap_or_default());
    let xmp = try_patch_xmp_packet(existing.as_deref(), &meta)?;
    if parse_xmp_meta(&xmp) != meta {
        return Err(UNREADABLE_XMP.into());
    }
    atomic_write_file(&sidecar_path, xmp.as_bytes(), preserve_mtime, before)?;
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
    /// The file could not be read right now (e.g. locked or inaccessible). Callers must NEVER
    /// treat it as unrated, nor keep waiting on it forever.
    ReadFailed {
        #[cfg_attr(not(windows), allow(dead_code))]
        path: PathBuf,
    },
    Written {
        path: PathBuf,
        outcome: Result<WriteOutcome, String>,
    },
    /// Answer to `MetadataWorker::enqueue_turn`.
    Turned {
        path: PathBuf,
        turn: ViewTransform,
        result: Result<(), String>,
    },
}

/// Rating of `path` from `cache`, reading the file's header right now if it isn't cached yet.
///
/// Edits toggle, so they must start from what the file really holds: treating a not-yet-loaded
/// image as unrated would do the opposite of what is asked. For the same reason `None` (the file
/// can't be read right now) must stop the edit.
pub fn cached_or_read_rating(
    cache: &mut HashMap<PathBuf, ImageRatingMeta>,
    path: &Path,
) -> Option<ImageRatingMeta> {
    if let Some(meta) = cache.get(path) {
        return Some(meta.clone());
    }
    let meta = read_metadata_contained(path)?;
    cache.insert(path.to_path_buf(), meta.clone());
    Some(meta)
}

/// Queued reads beyond this are dropped; callers ask again for whatever is still missing.
const MAX_QUEUED_READS: usize = 4096;

struct WriteJob {
    edit: Option<MetaEdit>,
    /// How the image has to be turned further.
    turn: ViewTransform,
    enable_sidecars: bool,
    preserve_mtime: bool,
}

struct WorkerInner {
    write_order: VecDeque<PathBuf>,
    /// Changes to many files at once, written when nothing else is waiting.
    write_later: VecDeque<PathBuf>,
    write_jobs: HashMap<PathBuf, WriteJob>,
    read_queue: VecDeque<PathBuf>,
    queued_reads: HashSet<PathBuf>,
    /// Path currently being written on the worker thread, if any.
    writing_path: Option<PathBuf>,
    shutdown: bool,
}

/// Shared map updated whenever `imgview` atomically writes metadata to image files,
/// allowing `FolderWatcher` to ignore self-triggered `rename` notifications
/// even during rapid multi-file rating bursts.
pub type RecentSelfWrite = Arc<Mutex<HashMap<String, Instant>>>;

pub fn record_self_write(recent: &RecentSelfWrite, file_name: &str) {
    if let Ok(mut map) = recent.lock() {
        let now = Instant::now();
        map.retain(|_, ts| now.saturating_duration_since(*ts) < std::time::Duration::from_secs(3));
        #[cfg(windows)]
        let key = file_name.to_lowercase();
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
    let key = file_name.to_lowercase();
    #[cfg(not(windows))]
    let key = file_name.to_string();
    map.get(&key)
        .is_some_and(|ts| ts.elapsed() < window)
}

/// Shared `FolderWatcher` filter for both Windows and Linux: ignores our own temp files and
/// recent metadata self-writes, and reports externally touched images and `.xmp` sidecars.
pub fn should_report_watch_file(file_name: &str, recent_self_write: &RecentSelfWrite) -> bool {
    let lower = file_name.to_lowercase();
    if lower.contains(TMP_MARKER)
        || is_recent_self_write(
            recent_self_write,
            file_name,
            std::time::Duration::from_secs(2),
        )
    {
        return false;
    }
    lower.ends_with(".xmp") || is_media(Path::new(file_name))
}

/// Dedicated serial background metadata worker:
/// - Coalesces rapid writes to the same file so UI never blocks and writes never race
/// - Serializes async metadata reads behind pending writes so reads never return stale values
impl WorkerInner {
    /// `false` if something was waiting for this file already, and the edit was added to it.
    fn add_edit(&mut self, path: PathBuf, edit: MetaEdit, enable_sidecars: bool, preserve_mtime: bool) -> bool {
        let (edit, turn, is_new) = match self.write_jobs.remove(&path) {
            Some(WriteJob { edit: Some(waiting), turn, .. }) => (waiting.then(edit), turn, false),
            Some(WriteJob { edit: None, turn, .. }) => (edit, turn, false),
            None => (edit, ViewTransform::IDENTITY, true),
        };
        let job = WriteJob { edit: Some(edit), turn, enable_sidecars, preserve_mtime };
        self.write_jobs.insert(path, job);
        is_new
    }
}

pub struct MetadataWorker {
    inner: Arc<(Mutex<WorkerInner>, Condvar)>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl MetadataWorker {
    /// `recent_self_write` is stamped right around every write, so folder watchers can tell our
    /// own writes from external edits even when a long queue delays them.
    pub fn new<F>(recent_self_write: RecentSelfWrite, on_event: F) -> Self
    where
        F: Fn(MetadataEvent) + Send + 'static,
    {
        let inner = Arc::new((
            Mutex::new(WorkerInner {
                write_order: VecDeque::new(),
                write_later: VecDeque::new(),
                write_jobs: HashMap::new(),
                read_queue: VecDeque::new(),
                queued_reads: HashSet::new(),
                writing_path: None,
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
                                guard.writing_path = Some(path.clone());
                                break Some(Task::Write(path, job));
                            }
                            if !guard.shutdown
                                && let Some(path) = guard.read_queue.pop_front()
                            {
                                guard.queued_reads.remove(&path);
                                break Some(Task::Read(path));
                            }
                            if let Some(path) = guard.write_later.pop_front() {
                                let Some(job) = guard.write_jobs.remove(&path) else { continue };
                                guard.writing_path = Some(path.clone());
                                break Some(Task::Write(path, job));
                            }
                            if guard.shutdown {
                                break None;
                            }
                            guard = cv.wait(guard).unwrap();
                        }
                    };
                    let Some(task) = task else {
                        break;
                    };
                    match task {
                        Task::Write(path, job) => {
                            let file_name =
                                path.file_name().map(|n| n.to_string_lossy().into_owned());
                            let expected_sidecar = (!supports_embedded_metadata(&path)
                                && job.enable_sidecars)
                                .then(|| {
                                    target_sidecar_path(&path)
                                        .file_name()
                                        .map(|n| n.to_string_lossy().into_owned())
                                })
                                .flatten();
                            if let Some(ref name) = file_name {
                                record_self_write(&recent_self_write, name);
                            }
                            if let Some(ref sname) = expected_sidecar {
                                record_self_write(&recent_self_write, sname);
                            }
                            // The file is only touched by the final atomic replace, so a panic
                            // while building the new bytes leaves the original intact.
                            const PANICKED: &str = "Unexpected metadata layout; file left unchanged";
                            let outcome = job.edit.as_ref().map(|edit| {
                                contain_decoder_panic(Err(PANICKED.to_string()), || {
                                    write_image_metadata(
                                        &path,
                                        edit,
                                        job.enable_sidecars,
                                        job.preserve_mtime,
                                    )
                                })
                            });
                            let turned = (!job.turn.is_identity()).then(|| {
                                contain_decoder_panic(Err(PANICKED.to_string()), || {
                                    write_turn(&path, job.turn)
                                })
                            });
                            if let Some(ref name) = file_name {
                                record_self_write(&recent_self_write, name);
                            }
                            if let Some(Ok(WriteOutcome::WrittenSidecar(ref sp))) = outcome
                                && let Some(sname) = sp.file_name()
                            {
                                record_self_write(&recent_self_write, &sname.to_string_lossy());
                            } else if let Some(ref sname) = expected_sidecar {
                                record_self_write(&recent_self_write, sname);
                            }
                            inner_bg.0.lock().unwrap().writing_path = None;
                            if let Some(outcome) = outcome {
                                on_event(MetadataEvent::Written { path: path.clone(), outcome });
                            }
                            if let Some(result) = turned {
                                on_event(MetadataEvent::Turned { path, turn: job.turn, result });
                            }
                        }
                        Task::Read(path) => match read_metadata_contained(&path) {
                            Some(meta) => on_event(MetadataEvent::Read { path, meta }),
                            None => on_event(MetadataEvent::ReadFailed { path }),
                        },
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
        while guard.read_queue.len() > MAX_QUEUED_READS {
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
            if guard.read_queue.len() >= MAX_QUEUED_READS {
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

    /// Whether ratings are still being saved. Files must not be moved until they are: the write
    /// would fail, or leave a stray sidecar behind. A `Written` event follows every write.
    pub fn has_pending_writes(&self) -> bool {
        let guard = self.inner.0.lock().unwrap();
        guard.writing_path.is_some() || !guard.write_jobs.is_empty()
    }

    /// Whether a write for `path` is currently queued or in progress.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn has_pending_write_for(&self, path: &Path) -> bool {
        let guard = self.inner.0.lock().unwrap();
        guard.write_jobs.contains_key(path) || guard.writing_path.as_deref() == Some(path)
    }

    /// Number of metadata reads currently waiting in the queue.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn pending_read_count(&self) -> usize {
        self.inner.0.lock().unwrap().read_queue.len()
    }

    /// Waits until all ratings are on the disk, for at most `timeout`.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn wait_for_writes(&self, timeout: std::time::Duration) -> bool {
        let start = Instant::now();
        while self.has_pending_writes() {
            if start.elapsed() >= timeout {
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        true
    }

    pub fn enqueue_write(
        &self,
        path: PathBuf,
        edit: MetaEdit,
        enable_sidecars: bool,
        preserve_mtime: bool,
    ) {
        let (lock, cv) = &*self.inner;
        let mut guard = lock.lock().unwrap();
        if guard.add_edit(path.clone(), edit, enable_sidecars, preserve_mtime) {
            guard.write_order.push_back(path);
        }
        cv.notify_one();
    }

    /// The same for many files. Reading and single edits go first, so that the app stays usable.
    pub fn enqueue_writes_later(
        &self,
        edits: impl Iterator<Item = (PathBuf, MetaEdit)>,
        enable_sidecars: bool,
        preserve_mtime: bool,
    ) {
        let (lock, cv) = &*self.inner;
        let mut guard = lock.lock().unwrap();
        for (path, edit) in edits {
            if guard.add_edit(path.clone(), edit, enable_sidecars, preserve_mtime) {
                guard.write_later.push_back(path);
            }
        }
        cv.notify_one();
    }

    /// Turns the image in the file further. Follows after a rating that is still waiting.
    pub fn enqueue_turn(&self, path: PathBuf, turn: ViewTransform) {
        let (lock, cv) = &*self.inner;
        let mut guard = lock.lock().unwrap();
        if let Some(waiting) = guard.write_jobs.get_mut(&path) {
            waiting.turn = waiting.turn.then(turn);
            return;
        }
        guard.write_order.push_back(path.clone());
        let job = WriteJob { edit: None, turn, enable_sidecars: false, preserve_mtime: false };
        guard.write_jobs.insert(path, job);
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

    #[test]
    fn pending_writes_are_reported_until_the_last_one_is_on_disk() {
        let dir = temp_test_dir("pending");
        let (tx, rx) = std::sync::mpsc::channel();
        let worker = MetadataWorker::new(RecentSelfWrite::default(), move |ev| {
            let _ = tx.send(ev);
        });
        assert!(!worker.has_pending_writes());
        let meta = ImageRatingMeta { rating: 3, ..Default::default() };
        for i in 0..5 {
            let path = dir.join(format!("{i}.jpg"));
            image::RgbImage::new(8, 8).save(&path).unwrap();
            worker.enqueue_write(path, set(&meta), false, false);
        }
        assert!(worker.has_pending_writes());
        for _ in 0..5 {
            assert!(matches!(
                rx.recv_timeout(std::time::Duration::from_secs(20)),
                Ok(MetadataEvent::Written { outcome: Ok(WriteOutcome::WrittenEmbedded), .. })
            ));
        }
        assert!(!worker.has_pending_writes());
        for i in 0..5 {
            assert_eq!(read_image_metadata(&dir.join(format!("{i}.jpg"))).unwrap().rating, 3);
        }
        let _ = fs::remove_dir_all(&dir);
    }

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

        let wanted = ImageRatingMeta {
            rating: 4,
            pick_label: PICK_ACCEPTED,
            tags: TagSet::new(["wildlife".to_string()]),
            ..Default::default()
        };
        let patched = patch_xmp_packet(Some(existing), wanted.clone());
        assert!(patched.contains(r#"crs:Exposure2012="+0.50""#));
        assert!(patched.contains("wildlife"));
        assert!(!patched.contains(r#"xmp:Rating="2""#));
        assert_eq!(parse_xmp_meta(&patched), wanted);

        // Regression test: prefix-colliding element/attribute names must NOT shadow real xmp:Rating!
        let tricky = r#"<rdf:RDF><rdf:Description custom:xmp:Rating="1" xmp:Rating="5">
            <xmp:RatingCustom>2</xmp:RatingCustom>
            <xmp:Rating>3</xmp:Rating>
        </rdf:Description></rdf:RDF>"#;
        assert_eq!(parse_xmp_meta(tricky).rating, 5);
        let cleaned = patch_xmp_packet(Some(tricky), wanted);
        assert!(cleaned.contains("<xmp:RatingCustom>2</xmp:RatingCustom>"));
        assert!(!cleaned.contains("<xmp:Rating>3</xmp:Rating>"));
    }

    #[test]
    fn xmp_patch_declares_prefixes_in_scope_with_one_description_per_namespace() {
        // Layout written by ExifTool: every namespace gets its own rdf:Description.
        let existing = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
 <rdf:Description rdf:about="" xmlns:dc="http://purl.org/dc/elements/1.1/" dc:source="a > b"><dc:title>T</dc:title></rdf:Description>
 <rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="2"><xmp:Rating/><xmp:Label>Red</xmp:Label><xmp:Rating>2</xmp:Rating></rdf:Description>
</rdf:RDF></x:xmpmeta>"#;
        let patched = patch_xmp_packet(
            Some(existing),
            ImageRatingMeta { rating: 4, color: ColorLabel::Red, ..Default::default() },
        );
        let start = patched.find("<rdf:Description").unwrap();
        let head = &patched[start..start + tag_len(&patched[start..]).unwrap()];
        assert!(RATING_FIELDS.iter().all(|name| head.contains(&declaration(name))));
        assert!(head.contains(r#"dc:source="a > b""#));
        assert!(head.contains(r#"xmp:Rating="4""#));
        assert_eq!(patched.matches("xmp:Rating").count(), 1, "stale ratings must be gone");
        assert!(patched.contains("<xmp:Label>Red</xmp:Label>"));
        assert!(patched.contains("<dc:title>T</dc:title>"));
    }

    #[test]
    fn edits_start_from_the_rating_on_disk() {
        let dir = temp_test_dir("disk_rating");
        let path = dir.join("a.jpg");
        image::RgbImage::from_pixel(8, 8, image::Rgb([9, 9, 9]))
            .save_with_format(&path, ImageFormat::Jpeg)
            .unwrap();
        let rated = ImageRatingMeta { rating: 4, pick_label: PICK_NONE, ..Default::default() };
        write_image_metadata(&path, &set(&rated), false, false).unwrap();
        let mut cache = HashMap::new();
        assert_eq!(cached_or_read_rating(&mut cache, &path), Some(rated.clone()));
        assert_eq!(cache.get(&path), Some(&rated));
        let _ = fs::remove_dir_all(&dir);
    }

    fn small_jpeg(path: &Path) -> Vec<u8> {
        image::RgbImage::from_pixel(8, 8, image::Rgb([9, 9, 9]))
            .save_with_format(path, ImageFormat::Jpeg)
            .unwrap();
        fs::read(path).unwrap()
    }

    fn four() -> ImageRatingMeta {
        ImageRatingMeta { rating: 4, ..Default::default() }
    }

    /// Edit that writes every field of `meta`.
    fn set(meta: &ImageRatingMeta) -> MetaEdit {
        MetaEdit {
            rating: Some(meta.rating),
            pick_label: Some(meta.pick_label),
            color: Some(meta.color.clone()),
            add_tags: meta.tags.as_slice().to_vec(),
            remove_tags: Vec::new(),
        }
    }

    #[test]
    fn damaged_output_never_replaces_an_image() {
        let dir = temp_test_dir("verify");
        for format in [ImageFormat::Jpeg, ImageFormat::Png, ImageFormat::WebP] {
            let path = dir.join("a.img");
            image::RgbImage::from_fn(40, 30, |x, y| image::Rgb([x as u8 * 6, y as u8 * 8, 77]))
                .save_with_format(&path, format)
                .unwrap();
            let old = fs::read(&path).unwrap();
            let kind = detect_container(&old);
            let new = match kind {
                ContainerKind::Jpeg => write_jpeg_metadata(&old, &four(), false),
                ContainerKind::Png => write_png_metadata(&old, &four(), false),
                _ => write_webp_metadata(&old, &four(), false),
            }
            .unwrap();
            check_rewritten(kind, &old, &new, &four()).unwrap();
            let wrong = ImageRatingMeta { rating: 3, ..four() };
            assert!(check_rewritten(kind, &old, &new, &wrong).is_err());
            assert!(check_rewritten(kind, &old, &old, &four()).is_err());
            assert!(check_rewritten(kind, &old, &[], &four()).is_err());
            assert!(check_rewritten(kind, &old, &new[..new.len() - 2], &four()).is_err());
            let half = new.len() / 2;
            assert!(check_rewritten(kind, &old, &new[..half], &four()).is_err());
            // Every flipped byte of the image data is noticed.
            let data = untouched_parts(kind, &old).unwrap().into_iter().max_by_key(|p| p.len());
            let data = data.unwrap();
            let at = new.windows(data.len()).position(|w| w == data).unwrap();
            for i in (at..at + data.len()).step_by(7) {
                let mut bad = new.clone();
                bad[i] ^= 1;
                assert!(check_rewritten(kind, &old, &bad, &four()).is_err(), "{format:?} {i}");
            }
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_changed_or_removed_meanwhile_is_left_alone() {
        let dir = temp_test_dir("meanwhile");
        let path = dir.join("a.jpg");
        small_jpeg(&path);
        let before = file_stamp(&path);
        fs::write(&path, b"edited by someone else").unwrap();
        assert_eq!(atomic_write_file(&path, b"x", false, before), Err(CHANGED_MEANWHILE.into()));
        assert_eq!(fs::read(&path).unwrap(), b"edited by someone else");
        fs::remove_file(&path).unwrap();
        assert_eq!(atomic_write_file(&path, b"x", false, before), Err(CHANGED_MEANWHILE.into()));
        assert!(write_image_metadata(&path, &set(&four()), true, false).is_err());
        assert!(write_image_metadata(&dir.join("gone.cr3"), &set(&four()), true, false).is_err());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0, "no file comes back, nothing is left");

        // A new sidecar never replaces one that appeared in the meantime.
        fs::write(dir.join("n.xmp"), b"new").unwrap();
        assert!(atomic_write_file(&dir.join("n.xmp"), b"x", false, None).is_err());
        assert_eq!(fs::read(dir.join("n.xmp")).unwrap(), b"new");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sidecars_of_unknown_layout_are_not_overwritten() {
        let dir = temp_test_dir("unknown_xmp");
        let raw = dir.join("a.cr3");
        let xmp = dir.join("a.xmp");
        fs::write(&raw, b"raw").unwrap();
        for text in [
            r#"<x:xmpmeta><r:RDF><r:Description crs:Exposure="1"/></r:RDF></x:xmpmeta>"#,
            r#"<x:xmpmeta><rdf:RDF><dc:Image dc:title="Typed Node"/></rdf:RDF></x:xmpmeta>"#,
            r#"<x:xmpmeta><rdf:RDF><rdf:Description rdf:about="" crs:Exposure="1""#,
            "my notes",
        ] {
            fs::write(&xmp, text).unwrap();
            assert!(write_image_metadata(&raw, &set(&four()), true, false).is_err(), "must refuse: {text}");
            assert_eq!(fs::read_to_string(&xmp).unwrap(), text);
        }
        for text in [
            "",
            " \n",
            "<x:xmpmeta><rdf:RDF></rdf:RDF></x:xmpmeta>",
            "<x:xmpmeta><rdf:RDF/></x:xmpmeta>",
        ] {
            fs::write(&xmp, text).unwrap();
            write_image_metadata(&raw, &set(&four()), true, false).unwrap();
            assert_eq!(read_image_metadata(&raw).unwrap(), four());
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn self_closing_xmp_elements_and_ms_photo_zero_and_png_custom_itxt() {
        // Space before `/>` in a self-closing element must not swallow the following rating element.
        let xml = r#"<rdf:RDF><rdf:Description><xmp:Rating /><xmp:Rating>4</xmp:Rating></rdf:Description></rdf:RDF>"#;
        assert_eq!(parse_xmp_meta(xml).rating, 4);

        // Explicit `MicrosoftPhoto:Rating="0"` in XMP prevents resurrecting an older EXIF rating.
        let dir = temp_test_dir("ms_zero");
        let jpg_path = dir.join("cleared_in_explorer.jpg");
        let base = small_jpeg(&jpg_path);
        let exif = [JPEG_EXIF_PREFIX, &patch_exif_tiff(None, 5)].concat();
        let xmp_str = r#"<x:xmpmeta><rdf:RDF><rdf:Description MicrosoftPhoto:Rating="0"/></rdf:RDF></x:xmpmeta>"#;
        let xmp = [JPEG_XMP_PREFIX, xmp_str.as_bytes()].concat();
        let mut custom_jpg = vec![0xFF, 0xD8];
        for payload in [&exif[..], &xmp[..]] {
            custom_jpg.extend_from_slice(&[0xFF, 0xE1]);
            custom_jpg.extend_from_slice(&((payload.len() + 2) as u16).to_be_bytes());
            custom_jpg.extend_from_slice(payload);
        }
        custom_jpg.extend_from_slice(&base[2..]);
        fs::write(&jpg_path, &custom_jpg).unwrap();
        assert_eq!(read_image_metadata(&jpg_path).unwrap().rating, 0);

        // PNG with a custom `iTXt` chunk whose keyword starts with `XML:com.adobe.xmp.custom`
        // must be preserved verbatim (not rejected as unreadable XMP), and `fcTL` stays before `IDAT`.
        let png_path = dir.join("custom_itxt.png");
        RgbaImage::from_pixel(4, 4, Rgba([10, 20, 30, 255])).save(&png_path).unwrap();
        let orig_png = fs::read(&png_path).unwrap();
        let mut crafted = orig_png[..8].to_vec();
        let mut pos = 8usize;
        let mut inserted_custom = false;
        while pos + 12 <= orig_png.len() {
            let len = u32::from_be_bytes([
                orig_png[pos],
                orig_png[pos + 1],
                orig_png[pos + 2],
                orig_png[pos + 3],
            ]) as usize;
            let ctype = &orig_png[pos + 4..pos + 8];
            let chunk_end = pos + 12 + len;
            if ctype == b"IDAT" && !inserted_custom {
                let mut custom_itxt = b"XML:com.adobe.xmp.custom".to_vec();
                custom_itxt.extend_from_slice(&[0, 0, 0, 0, 0]);
                custom_itxt.extend_from_slice(b"keep-me");
                push_png_chunk(&mut crafted, b"iTXt", &custom_itxt);
                push_png_chunk(&mut crafted, b"fcTL", &[0u8; 26]);
                inserted_custom = true;
            }
            crafted.extend_from_slice(&orig_png[pos..chunk_end]);
            pos = chunk_end;
        }
        let patched = write_png_metadata(&crafted, &four(), false).unwrap();
        check_rewritten(ContainerKind::Png, &crafted, &patched, &four()).unwrap();
        assert!(patched.windows(7).any(|w| w == b"keep-me"));
        let fctl_pos = patched.windows(4).position(|w| w == b"fcTL").unwrap();
        let idat_pos = patched.windows(4).position(|w| w == b"IDAT").unwrap();
        let exif_pos = patched.windows(4).position(|w| w == b"eXIf").unwrap();
        assert!(exif_pos < fctl_pos && fctl_pos < idat_pos);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn metadata_worker_reports_read_failures() {
        let dir = temp_test_dir("read_fail");
        let missing = dir.join("missing.jpg");
        let (tx, rx) = std::sync::mpsc::channel();
        let worker = MetadataWorker::new(RecentSelfWrite::default(), move |ev| {
            let _ = tx.send(ev);
        });
        worker.request_read(missing.clone());
        match rx.recv_timeout(std::time::Duration::from_secs(5)) {
            Ok(MetadataEvent::ReadFailed { path }) => assert_eq!(path, missing),
            other => panic!("expected ReadFailed, got {other:?}"),
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn locked_files_are_not_mistaken_for_unrated() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = temp_test_dir("locked");
        let path = dir.join("a.jpg");
        small_jpeg(&path);
        write_image_metadata(&path, &set(&four()), false, false).unwrap();
        let bytes = fs::read(&path).unwrap();
        let mut cache = HashMap::new();
        let lock = fs::OpenOptions::new().read(true).share_mode(0).open(&path).unwrap();
        assert_eq!(cached_or_read_rating(&mut cache, &path), None);
        assert!(cache.is_empty());
        assert!(write_image_metadata(&path, &set(&ImageRatingMeta::default()), false, false).is_err());
        drop(lock);
        // Readable, but not replaceable.
        let lock = fs::OpenOptions::new().read(true).share_mode(1).open(&path).unwrap();
        assert!(write_image_metadata(&path, &set(&ImageRatingMeta::default()), false, false).is_err());
        drop(lock);
        let set_read_only = |on| {
            let mut p = fs::metadata(&path).unwrap().permissions();
            p.set_readonly(on);
            fs::set_permissions(&path, p).unwrap();
        };
        set_read_only(true);
        assert!(write_image_metadata(&path, &set(&ImageRatingMeta::default()), false, false).is_err());
        set_read_only(false);
        assert_eq!(fs::read(&path).unwrap(), bytes);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1, "no temp file stays behind");
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn saving_keeps_streams_attributes_and_times() {
        use std::os::windows::fs::MetadataExt;
        let dir = temp_test_dir("extras");
        for with_stream in [false, true] {
            let path = dir.join(format!("{with_stream}.jpg"));
            small_jpeg(&path);
            let stream = PathBuf::from(format!("{}:note", path.display()));
            if with_stream {
                fs::write(&stream, b"[ZoneTransfer]").unwrap();
            }
            let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1 << 30);
            let times = std::os::windows::fs::FileTimesExt::set_created(
                fs::FileTimes::new().set_modified(old),
                old,
            );
            fs::OpenOptions::new().write(true).open(&path).unwrap().set_times(times).unwrap();
            unsafe {
                windows::Win32::Storage::FileSystem::SetFileAttributesW(
                    PCWSTR(to_wide_null(&path).as_ptr()),
                    windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_HIDDEN,
                )
                .unwrap();
            }
            for preserve in [true, false] {
                write_image_metadata(&path, &set(&four()), false, preserve).unwrap();
                let m = fs::metadata(&path).unwrap();
                assert_eq!(m.created().unwrap(), old);
                assert_eq!(m.modified().unwrap() == old, preserve);
                assert_ne!(m.file_attributes() & 2, 0, "still hidden");
                if with_stream {
                    assert_eq!(fs::read(&stream).unwrap(), b"[ZoneTransfer]");
                }
                assert_eq!(read_image_metadata(&path).unwrap(), four());
            }
        }
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn only_our_own_old_temp_files_are_removed() {
        let dir = temp_test_dir("stale");
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        let put = |name: &str, content: &[u8], time| {
            fs::write(dir.join(name), content).unwrap();
            let f = fs::OpenOptions::new().write(true).open(dir.join(name)).unwrap();
            f.set_modified(time).unwrap();
        };
        let now = std::time::SystemTime::now();
        put("a.jpg", b"photo", old);
        put("empty.jpg", b"", old);
        let gone = 4_294_967_292u32; // Never a valid process id.
        let own = std::process::id();
        put(&format!(".a.jpg.imgview.tmp.{gone}.1"), b"x", old);
        let keep = [
            format!(".a.jpg.imgview.tmp.{gone}.2"), // Too new.
            format!(".a.jpg.imgview.tmp.{own}.3"),  // Being written.
            format!(".b.jpg.imgview.tmp.{gone}.4"), // No original.
            format!(".empty.jpg.imgview.tmp.{gone}.5"),
            ".a.jpg.imgview.tmp.backup".to_string(),
            format!("a.jpg.imgview.tmp.{gone}.6"),
        ];
        for (i, name) in keep.iter().enumerate() {
            put(name, b"x", if i == 0 { now } else { old });
        }
        remove_stale_temp_files(
            fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path()).collect(),
        );
        for name in &keep {
            assert!(dir.join(name).exists(), "{name}");
        }
        assert_eq!(fs::read_dir(&dir).unwrap().count(), keep.len() + 2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn jpeg_rewrite_keeps_mpf_preview_and_extra_exif_segments() {
        let seg = |marker: u8, payload: &[u8]| {
            let mut s = vec![0xFF, marker];
            s.extend_from_slice(&((payload.len() + 2) as u16).to_be_bytes());
            s.extend_from_slice(payload);
            s
        };
        let xmp = [JPEG_XMP_PREFIX, patch_xmp_packet(None, ImageRatingMeta::default()).as_bytes()]
            .concat();
        // One-entry IFD (0xB002) at 8, two 16-byte MP entries at 26.
        let mut mpf = b"MPF\0II*\0".to_vec();
        mpf.extend_from_slice(&8u32.to_le_bytes());
        mpf.extend_from_slice(&1u16.to_le_bytes());
        mpf.extend_from_slice(&0xB002u16.to_le_bytes());
        mpf.extend_from_slice(&7u16.to_le_bytes());
        mpf.extend_from_slice(&32u32.to_le_bytes());
        mpf.extend_from_slice(&26u32.to_le_bytes());
        mpf.extend_from_slice(&0u32.to_le_bytes());
        mpf.extend_from_slice(&[0; 32]);
        let mut jpg = vec![0xFF, 0xD8];
        jpg.extend(seg(0xE1, &[JPEG_EXIF_PREFIX, &patch_exif_tiff(None, 1)].concat()));
        jpg.extend(seg(0xE1, &[JPEG_EXIF_PREFIX, b"continued"].concat()));
        let mpf_header = jpg.len() + 4 + 4;
        jpg.extend(seg(0xE2, &mpf));
        jpg.extend(seg(0xE1, &xmp));
        jpg.extend_from_slice(&[0xFF, 0xD9]);
        let preview_at = jpg.len();
        jpg.extend_from_slice(b"PREVIEW");
        let entry = mpf_header + 26 + 16 + 8;
        jpg[entry..entry + 4].copy_from_slice(&((preview_at - mpf_header) as u32).to_le_bytes());

        let out = write_jpeg_metadata(&jpg, &ImageRatingMeta { rating: 3, pick_label: PICK_NONE, ..Default::default() }, false)
            .unwrap();
        let find = |needle: &[u8]| out.windows(needle.len()).position(|w| w == needle);
        let header = find(b"MPF\0").unwrap() + 4;
        let rel = read_u32_e(&out, header + 26 + 16 + 8, true) as usize;
        assert_eq!(&out[header + rel..header + rel + 7], b"PREVIEW");
        assert!(find(b"continued").is_some());
        let (_, new_xmp) = read_jpeg_exif_xmp(&out);
        assert_eq!(parse_xmp_meta(&new_xmp.unwrap()).rating, 3);
    }

    #[test]
    fn further_metadata_blocks_are_never_dropped() {
        let dir = temp_test_dir("second_block");
        let path = dir.join("a.jpg");
        let xmp = |n: u8| {
            format!("<rdf:RDF><rdf:Description xmp:Rating=\"{n}\" crs:Exposure=\"{n}\"/></rdf:RDF>").into_bytes()
        };
        let bytes = small_jpeg(&path);
        let mut jpg = bytes[..2].to_vec();
        for part in [xmp(1), xmp(2), vec![0xFF, 0xFE]] {
            jpg.extend_from_slice(&[0xFF, 0xE1]);
            jpg.extend_from_slice(&((2 + JPEG_XMP_PREFIX.len() + part.len()) as u16).to_be_bytes());
            jpg.extend_from_slice(JPEG_XMP_PREFIX);
            jpg.extend_from_slice(&part);
        }
        jpg.extend_from_slice(&bytes[2..]);
        fs::write(&path, &jpg).unwrap();
        assert_eq!(read_image_metadata(&path).unwrap().rating, 1);
        write_image_metadata(&path, &set(&four()), false, false).unwrap();
        assert_eq!(read_image_metadata(&path).unwrap(), four());
        let out = fs::read(&path).unwrap();
        let has = |needle: &[u8]| out.windows(needle.len()).any(|w| w == needle);
        assert!(has(b"crs:Exposure=\"1\"") && has(&xmp(2)) && !has(&xmp(1)));

        // The other formats allow only one; which of them counts is anyone's guess.
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        for n in [1, 2] {
            push_png_chunk(&mut png, b"iTXt", &[PNG_XMP_KEYWORD, &[0; 5], &xmp(n)].concat());
        }
        push_png_chunk(&mut png, b"IDAT", &[]);
        push_png_chunk(&mut png, b"IEND", &[]);
        assert!(rewrite_metadata(ContainerKind::Png, &png, &four(), false).is_err());

        // Neither is a sidecar that can't be read taken for "unrated".
        let raw = dir.join("b.cr3");
        fs::write(&raw, b"raw").unwrap();
        let utf16: Vec<u8> = String::from_utf8(xmp(5)).unwrap().encode_utf16().flat_map(u16::to_le_bytes).collect();
        fs::write(dir.join("b.xmp"), [&[0xFF, 0xFE], &utf16[..]].concat()).unwrap();
        assert!(read_image_metadata(&raw).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn foreign_xml_and_compressed_xmp_are_left_alone() {
        let mut jxl = JXL_SIG_BOX.to_vec();
        jxl.extend_from_slice(&JXL_FTYP_BOX);
        push_isom_box(&mut jxl, b"xml ", b"<project>notes</project>");
        push_isom_box(&mut jxl, b"jxlc", &[0xFF, 0x0A]);
        let meta = ImageRatingMeta { rating: 2, pick_label: PICK_NONE, ..Default::default() };
        let out = write_jxl_metadata(&jxl, ContainerKind::JxlContainer, &meta).unwrap();
        assert!(out.windows(24).any(|w| w == b"<project>notes</project>"));
        assert_eq!(parse_xmp_meta(&read_jxl_exif_xmp(&out).1.unwrap()).rating, 2);

        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        let compressed = [PNG_XMP_KEYWORD, &[0, 1, 0, 0, 0, 0x78, 0x9C]].concat();
        push_png_chunk(&mut png, b"iTXt", &compressed);
        push_png_chunk(&mut png, b"IEND", &[]);
        assert!(write_png_metadata(&png, &meta, false).is_err());
    }

    #[test]
    fn unparseable_metadata_is_never_replaced() {
        let odd_exif = b"not a tiff header at all".to_vec();
        assert_eq!(patch_exif_tiff(Some(&odd_exif), 5), odd_exif);

        // JPEG whose XMP packet is not UTF-8 must be refused, not overwritten.
        let mut jpg = vec![0xFF, 0xD8, 0xFF, 0xE1];
        let mut payload = JPEG_XMP_PREFIX.to_vec();
        payload.extend_from_slice(b"<x>\xFF\xFE</x>");
        jpg.extend_from_slice(&((payload.len() + 2) as u16).to_be_bytes());
        jpg.extend_from_slice(&payload);
        jpg.extend_from_slice(&[0xFF, 0xD9]);
        assert!(write_jpeg_metadata(&jpg, &ImageRatingMeta::default(), false).is_err());

        let dir = temp_test_dir("bad_sidecar");
        let raw = dir.join("a.cr3");
        let sidecar = dir.join("a.xmp");
        fs::write(&raw, b"raw").unwrap();
        fs::write(&sidecar, [0xFF, 0xFE, b'<', 0]).unwrap();
        let meta = ImageRatingMeta { rating: 3, pick_label: PICK_NONE, ..Default::default() };
        assert!(write_image_metadata(&raw, &set(&meta), true, false).is_err());
        assert_eq!(fs::read(&sidecar).unwrap(), [0xFF, 0xFE, b'<', 0]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn png_trailing_data_survives_and_cleared_rating_beats_raw_sidecar() {
        let dir = temp_test_dir("png_trailer");
        let png = dir.join("a.png");
        RgbaImage::from_pixel(4, 4, Rgba([1, 2, 3, 255])).save(&png).unwrap();
        let mut bytes = fs::read(&png).unwrap();
        bytes.extend_from_slice(b"APPENDED-DATA");
        fs::write(&png, &bytes).unwrap();
        fs::write(dir.join("a.xmp"), r#"<rdf:Description xmp:Rating="5"/>"#).unwrap();

        write_image_metadata(&png, &set(&ImageRatingMeta::default()), false, false).unwrap();
        assert!(fs::read(&png).unwrap().ends_with(b"APPENDED-DATA"));
        assert_eq!(read_image_metadata(&png).unwrap(), ImageRatingMeta::default());
        let _ = fs::remove_dir_all(&dir);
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
                ..Default::default()
            };
            let outcome = write_image_metadata(&p, &set(&wanted), false, true).unwrap();
            assert_eq!(outcome, WriteOutcome::WrittenEmbedded);
            assert_eq!(read_image_metadata(&p).unwrap(), wanted);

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
                ..Default::default()
            };
            write_image_metadata(&p, &set(&cleared), false, true).unwrap();
            assert_eq!(read_image_metadata(&p).unwrap(), cleared);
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
                ..Default::default()
            };
            let outcome = write_image_metadata(&dst, &set(&wanted), false, true).unwrap();
            assert_eq!(outcome, WriteOutcome::WrittenEmbedded);
            assert_eq!(read_image_metadata(&dst).unwrap(), wanted);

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
                ..Default::default()
            };
            assert_eq!(
                write_image_metadata(&raw_dst, &set(&wanted), false, true).unwrap(),
                WriteOutcome::SkippedSidecarsDisabled
            );
            assert!(!raw_dst.with_extension("xmp").exists());

            let out = write_image_metadata(&raw_dst, &set(&wanted), true, true).unwrap();
            assert!(matches!(out, WriteOutcome::WrittenSidecar(_)));
            assert_eq!(read_image_metadata(&raw_dst).unwrap(), wanted);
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
            ..Default::default()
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
                write_image_metadata(&dst, &set(&meta), false, true).unwrap();
            }
        }
        // Synthetic PNG and WebP
        let img = RgbaImage::from_pixel(16, 16, Rgba([20, 140, 220, 255]));
        let png_p = out_dir.join("sample.png");
        img.save_with_format(&png_p, ImageFormat::Png).unwrap();
        write_image_metadata(&png_p, &set(&meta), false, true).unwrap();

        let webp_p = out_dir.join("sample.webp");
        img.save_with_format(&webp_p, ImageFormat::WebP).unwrap();
        write_image_metadata(&webp_p, &set(&meta), false, true).unwrap();

        // CR3 sidecar sample
        let cr3_src = assets.join("1L3A0089.CR3");
        if cr3_src.is_file() {
            let cr3_dst = out_dir.join("1L3A0089.CR3");
            fs::copy(&cr3_src, &cr3_dst).unwrap();
            write_image_metadata(
                &cr3_dst,
                &set(&ImageRatingMeta {
                    rating: 5,
                    pick_label: PICK_REJECTED,
                    ..Default::default()
                }),
                true,
                true,
            )
            .unwrap();
        }
    }

    #[test]
    fn edits_combine_and_touch_only_their_fields() {
        let tags = |t: &[&str]| TagSet::new(t.iter().map(|t| t.to_string()));
        let a = ImageRatingMeta { rating: 2, tags: tags(&["A", "B"]), ..Default::default() };
        let b = ImageRatingMeta { rating: 2, color: ColorLabel::Red, tags: tags(&["B", "C"]), ..Default::default() };
        let c = ImageRatingMeta { rating: 5, tags: tags(&["a", "B"]), ..Default::default() };
        let (ab, bc) = (MetaEdit::between(&a, &b), MetaEdit::between(&b, &c));
        assert_eq!((ab.rating, ab.pick_label), (None, None));
        assert_eq!(ab.apply(&a), b);
        // Another program has changed other fields in the meantime.
        let meanwhile = ImageRatingMeta { rating: 4, pick_label: PICK_ACCEPTED, tags: tags(&["A", "X"]), ..Default::default() };
        let merged = ab.apply(&meanwhile);
        assert_eq!((merged.rating, merged.pick_label), (4, PICK_ACCEPTED));
        assert_eq!(merged.tags, tags(&["C", "X"]));
        assert_eq!(ab.clone().then(bc.clone()).apply(&a), bc.apply(&ab.apply(&a)));
        assert_eq!(ab.then(bc).add_tags, ["a"]);
    }

    #[test]
    fn tags_and_labels_round_trip_in_every_container() {
        let dir = temp_test_dir("tags");
        let edit = MetaEdit {
            color: Some(ColorLabel::Green),
            add_tags: vec!["Places/Österreich".into(), "Owl".into()],
            ..Default::default()
        };
        for name in ["a.jpg", "a.png", "a.webp", "b.tif"] {
            let path = dir.join(name);
            image::DynamicImage::new_rgb8(8, 8).save(&path).unwrap();
            let pixels = decode_file(&path).unwrap();
            let before = fs::read(&path).unwrap();
            write_image_metadata(&path, &edit, true, false).unwrap();
            let meta = read_image_metadata(&path).unwrap();
            assert_eq!((meta.rating, meta.color.clone()), (0, ColorLabel::Green), "{name}");
            assert_eq!(meta.tags.as_slice(), ["Owl", "Places/Österreich"]);
            assert!(decode_file(&path).unwrap().bgra == pixels.bgra);
            if name.ends_with("tif") {
                assert_eq!(fs::read(&path).unwrap(), before, "tags of TIFF files go into a sidecar");
            }
            // Stars leave tags alone, and the other way round.
            write_image_metadata(&path, &MetaEdit { rating: Some(3), ..Default::default() }, true, false).unwrap();
            let gone = MetaEdit { remove_tags: vec!["owl".into()], ..Default::default() };
            write_image_metadata(&path, &gone, true, false).unwrap();
            let meta = read_image_metadata(&path).unwrap();
            assert_eq!((meta.rating, meta.tags.as_slice()), (3, &["Places/Österreich".to_string()][..]));
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn pending_flag_survives_a_star_edit() {
        let xmp = r#"<rdf:RDF xmlns:rdf="r"><rdf:Description xmp:Rating="2" digiKam:PickLabel="2"/></rdf:RDF>"#;
        let meta = parse_xmp_meta(xmp);
        assert_eq!(meta.format_flag(), None);
        let out = patch_xmp_packet(Some(xmp), ImageRatingMeta { rating: 5, ..meta });
        assert!(out.contains(r#"digiKam:PickLabel="2""#) && out.contains(r#"xmp:Rating="5""#));
    }

    #[test]
    fn explorer_keywords_are_read_and_removed_in_place() {
        // One IFD0 entry `XPKeywords` = "Old;Owl", with a value elsewhere in the file.
        let text: Vec<u8> =
            "Old;Owl\0".encode_utf16().flat_map(u16::to_le_bytes).collect();
        let mut tiff = b"II\x2a\0\x08\0\0\0\x01\0".to_vec();
        tiff.extend([0x9E, 0x9C, 1, 0, text.len() as u8, 0, 0, 0, 26, 0, 0, 0, 0, 0, 0, 0]);
        tiff.extend(&text);
        tiff.extend(b"rest");
        assert_eq!(read_xp_keywords(&tiff), ["Old", "Owl"]);
        assert_eq!(embedded_meta(Some(&tiff), None).tags.as_slice(), ["Old", "Owl"]);
        let keep = |t: &[&str]| ImageRatingMeta {
            tags: TagSet::new(t.iter().map(|t| t.to_string())),
            ..Default::default()
        };
        assert_eq!(patch_exif(Some(&tiff), &keep(&["Old", "Animals/Owl"]), false), tiff);
        let one = patch_exif(Some(&tiff), &keep(&["Animals/Owl"]), false);
        assert_eq!(read_xp_keywords(&one), ["Owl"]);
        assert!(one.len() == tiff.len() && one.ends_with(b"rest"));
        assert!(read_xp_keywords(&patch_exif(Some(&tiff), &keep(&[]), false)).is_empty());
    }
}

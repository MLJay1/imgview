//! Dates of images as text such as `2026/05/01 12:30:00`: reading the date taken for sorting, and
//! the date headings in the grids.

use crate::core::catalog::short_hash;
use crate::core::config::DateHeadings;
use crate::core::decode::{contain_decoder_panic, read_capture_info};
use crate::core::metadata::read_metadata_and_exif;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const READ_THREADS: usize = 4;
/// More files than this take long enough to show the list by file date first.
const QUICK_READS: usize = 48;
const MAX_REMEMBERED: usize = 100_000;

/// Day per image as `20260501`, by `short_hash` of the path.
pub type Days = HashMap<u64, u32>;

/// Date taken of the files read so far, by path, size and file date. Rescanning a folder after
/// every change would be slow without it.
static DATES_TAKEN: Mutex<Option<HashMap<u64, String>>> = Mutex::new(None);

pub fn is_date(text: &str) -> bool {
    let b = text.as_bytes();
    b.len() >= 10
        && b[..10].iter().enumerate().all(|(i, c)| match i {
            4 | 7 => *c == b'/',
            _ => c.is_ascii_digit(),
        })
        && !text.starts_with("0000")
}

/// Parses an EXIF/ISO-8601 UTC offset such as `"+02:00"`, `"-05:30"`, `"+0000"`, or `"Z"`,
/// returning the offset from UTC in seconds.
pub fn parse_utc_offset(raw: &str) -> Option<i32> {
    let s = raw.trim().trim_matches('"').trim();
    if s.eq_ignore_ascii_case("z") {
        return Some(0);
    }
    let (sign, rest) = match s.as_bytes().first()? {
        b'+' => (1i32, &s[1..]),
        b'-' => (-1i32, &s[1..]),
        _ => return None,
    };
    let (h, m) = if let Some((h, m)) = rest.split_once(':') {
        (h, m)
    } else if rest.len() == 4 {
        (&rest[..2], &rest[2..])
    } else {
        return None;
    };
    if h.len() != 2
        || m.len() != 2
        || !h.bytes().all(|b| b.is_ascii_digit())
        || !m.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let hours: i32 = h.parse().ok()?;
    let mins: i32 = m.parse().ok()?;
    if hours > 23 || mins > 59 {
        return None;
    }
    Some(sign * (hours * 3_600 + mins * 60))
}

/// Converts a civil date/time (`YYYY/MM/DD HH:MM:SS` or `YYYY/MM/DD`) to seconds since 1970-01-01
/// without applying any timezone offset. Inverse of `civil_time`.
#[cfg_attr(not(test), allow(dead_code))]
pub fn parse_civil_seconds(date: &str) -> Option<i64> {
    if !is_date(date) {
        return None;
    }
    let year: i64 = date.get(0..4)?.parse().ok()?;
    let month: i64 = date.get(5..7)?.parse().ok()?;
    let day: i64 = date.get(8..10)?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let (hour, minute, second) = if date.len() >= 19 {
        let h: i64 = date.get(11..13)?.parse().ok()?;
        let m: i64 = date.get(14..16)?.parse().ok()?;
        let s: i64 = date.get(17..19)?.parse().ok()?;
        if h > 23 || m > 59 || s > 60 {
            return None;
        }
        (h, m, s.min(59))
    } else {
        (0, 0, 0)
    };
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + hour * 3_600 + minute * 60 + second)
}

/// Converts a capture date (`YYYY/MM/DD HH:MM:SS`) and optional EXIF UTC offset (`OffsetTimeOriginal`)
/// into exact UTC seconds since 1970-01-01, falling back to the local timezone offset when absent.
#[cfg_attr(not(test), allow(dead_code))]
pub fn capture_utc_seconds(date: &str, offset_secs: Option<i32>) -> Option<i64> {
    let civil = parse_civil_seconds(date)?;
    let offset = match offset_secs {
        Some(secs) => i64::from(secs),
        None => local_offset(u64::try_from(civil).unwrap_or(0)),
    };
    Some(civil - offset)
}

/// `20260501` for `2026/05/01 12:30:00`, or 0.
pub fn day_number(date: &str) -> u32 {
    let digits = || Some(format!("{}{}{}", date.get(..4)?, date.get(5..7)?, date.get(8..10)?));
    digits().and_then(|d| d.parse().ok()).unwrap_or(0)
}

pub fn file_date(nanos: u128) -> String {
    let time = UNIX_EPOCH + Duration::from_nanos(u64::try_from(nanos).unwrap_or(0));
    local_time(time).unwrap_or_default()
}

/// How far the local clock is ahead of UTC at a time (seconds since 1970), in seconds.
#[cfg(windows)]
pub fn local_offset(at: u64) -> i64 {
    use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows::Win32::System::Time::{
        FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTime,
    };
    const EPOCH_1601: u64 = 11_644_473_600;
    let convert = || {
        let ticks = at.checked_add(EPOCH_1601)?.checked_mul(10_000_000)?;
        let utc = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
        let (mut time, mut local, mut out) = (SYSTEMTIME::default(), SYSTEMTIME::default(), FILETIME::default());
        // SAFETY: all of them outlive the calls.
        unsafe {
            FileTimeToSystemTime(&utc, &mut time).ok()?;
            SystemTimeToTzSpecificLocalTime(None, &time, &mut local).ok()?;
            SystemTimeToFileTime(&local, &mut out).ok()?;
        }
        let out = u64::from(out.dwHighDateTime) << 32 | u64::from(out.dwLowDateTime);
        Some((out as i64 - ticks as i64) / 10_000_000)
    };
    convert().unwrap_or(0)
}

#[cfg(not(windows))]
pub fn local_offset(at: u64) -> i64 {
    let Ok(at) = libc::time_t::try_from(at) else { return 0 };
    // SAFETY: a zeroed `tm` is valid, and both outlive the call.
    unsafe {
        let mut time: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&at, &mut time).is_null() { 0 } else { i64::from(time.tm_gmtoff) }
    }
}

/// `2026/05/01 12:30:00`, on the clock of this computer like the times that cameras write.
pub fn local_time(time: SystemTime) -> Option<String> {
    let seconds = time.duration_since(UNIX_EPOCH).ok()?.as_secs();
    Some(civil_time(i64::try_from(seconds).ok()? + local_offset(seconds)))
}

/// Seconds since 1970 as a date, without regard to time zones.
pub fn civil_time(seconds: i64) -> String {
    let (days, rest) = (seconds.div_euclid(86_400), seconds.rem_euclid(86_400));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    let (hour, minute, second) = (rest / 3_600, rest % 3_600 / 60, rest % 60);
    format!("{year:04}/{month:02}/{day:02} {hour:02}:{minute:02}:{second:02}")
}

pub(crate) fn month_name(month: u32) -> Option<&'static str> {
    const MONTHS: [&str; 12] = [
        "January", "February", "March", "April", "May", "June", "July", "August", "September",
        "October", "November", "December",
    ];
    MONTHS.get((month as usize).wrapping_sub(1)).copied()
}

/// "14 August 2025" for `2025/08/14`, "August 2025" for `2025/08`, "2025" for `2025`.
pub fn date_text(date: &str) -> String {
    let mut parts = date.split('/');
    let year = parts.next().unwrap_or_default();
    match (parts.next(), parts.next()) {
        (None, _) => year.to_string(),
        (Some(month), day) => {
            let name = month.parse().ok().and_then(month_name).unwrap_or(month);
            match day {
                Some(day) => format!("{} {name} {year}", day.trim_start_matches('0')),
                None => format!("{name} {year}"),
            }
        }
    }
}

/// The last part of a date: "2025", "August" or "14".
pub fn date_label(date: &str) -> String {
    let mut parts = date.split('/').skip(1);
    match (parts.next(), parts.next()) {
        (None, _) => date.to_string(),
        (Some(month), None) => month.parse().ok().and_then(month_name).unwrap_or(month).to_string(),
        (_, Some(day)) => day.trim_start_matches('0').to_string(),
    }
}

/// Images from `start` on, up to the next section, are of this day or month.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Section {
    pub start: usize,
    /// `20260501`, `20260500` for a whole month, 0 if unknown.
    pub date: u32,
}

impl Section {
    pub fn title(self) -> String {
        let (year, month, day) = (self.date / 10_000, self.date / 100 % 100, self.date % 100);
        match (self.date, day) {
            (0, _) => "No date".to_string(),
            (_, 0) => date_text(&format!("{year}/{month:02}")),
            _ => date_text(&format!("{year}/{month:02}/{day:02}")),
        }
    }
}

/// Headings for images that are sorted by date.
pub fn sections(days: impl Iterator<Item = u32>, by: DateHeadings) -> Vec<Section> {
    let mut out: Vec<Section> = Vec::new();
    for (start, day) in days.enumerate() {
        let date = match by {
            DateHeadings::Off => return out,
            DateHeadings::Day => day,
            DateHeadings::Month => day / 100 * 100,
        };
        if out.last().is_none_or(|last| last.date != date) {
            out.push(Section { start, date });
        }
    }
    out
}

/// Date taken of every file, or the file date if there is none. If many have to be opened,
/// `meanwhile` first gets what is known without that. Blocking.
pub fn dates_taken(paths: &[PathBuf], meanwhile: impl FnOnce(&[String])) -> Vec<String> {
    let files: Vec<(u64, u128)> = paths
        .iter()
        .map(|path| {
            let meta = std::fs::metadata(path).ok();
            let modified = meta.as_ref().and_then(|m| m.modified().ok());
            let nanos = modified
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_nanos());
            (short_hash((path, meta.map_or(0, |m| m.len()), nanos)), nanos)
        })
        .collect();
    let mut dates: Vec<String> = files.iter().map(|(_, nanos)| file_date(*nanos)).collect();
    let mut missing = Vec::new();
    {
        let known = DATES_TAKEN.lock().unwrap_or_else(|e| e.into_inner());
        for (i, (key, _)) in files.iter().enumerate() {
            match known.as_ref().and_then(|k| k.get(key)) {
                Some(date) => dates[i].clone_from(date),
                None => missing.push(i),
            }
        }
    }
    if missing.is_empty() {
        return dates;
    }
    if missing.len() > QUICK_READS {
        meanwhile(&dates);
    }
    let next = AtomicUsize::new(0);
    let read = || {
        let mut found = Vec::new();
        while let Some(&i) = missing.get(next.fetch_add(1, Ordering::Relaxed)) {
            let path = &paths[i];
            // Not remembered if the file can't be read now, for example because it is locked.
            let taken = contain_decoder_panic(None, || {
                let (_, exif) = read_metadata_and_exif(path).ok()?;
                Some(read_capture_info(path, exif.as_deref()).0.filter(|d| is_date(d)))
            });
            if let Some(taken) = taken {
                found.push((i, taken));
            }
        }
        found
    };
    let found: Vec<(usize, Option<String>)> = std::thread::scope(|scope| {
        let threads: Vec<_> =
            (0..READ_THREADS.min(missing.len())).map(|_| scope.spawn(read)).collect();
        threads.into_iter().flat_map(|t| t.join().unwrap_or_default()).collect()
    });
    let mut known = DATES_TAKEN.lock().unwrap_or_else(|e| e.into_inner());
    let known = known.get_or_insert_default();
    if known.len() > MAX_REMEMBERED {
        known.clear();
    }
    for (i, taken) in found {
        if let Some(taken) = taken {
            dates[i] = taken;
        }
        known.insert(files[i].0, dates[i].clone());
    }
    dates
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_become_headings_by_day_or_month() {
        let days = ["2026/05/01 08:00:00", "2026/05/01", "2026/04/30", "", "2025/12/31"]
            .map(day_number);
        assert_eq!(days, [20260501, 20260501, 20260430, 0, 20251231]);
        let titles = |by| -> Vec<(usize, String)> {
            sections(days.into_iter(), by).iter().map(|s| (s.start, s.title())).collect()
        };
        let expected = [(0, "1 May 2026"), (2, "30 April 2026"), (3, "No date"), (4, "31 December 2025")];
        assert_eq!(titles(DateHeadings::Day), expected.map(|(i, t)| (i, t.to_string())));
        assert_eq!(titles(DateHeadings::Month)[1], (2, "April 2026".to_string()));
        assert!(titles(DateHeadings::Off).is_empty());
        assert!(is_date("2026/05/01 08:00:00") && !is_date("0000/00/00") && !is_date("2026-05-01"));
    }

    #[test]
    fn utc_offset_and_civil_seconds_round_trip() {
        assert_eq!(parse_utc_offset("+02:00"), Some(7200));
        assert_eq!(parse_utc_offset("-05:30"), Some(-19800));
        assert_eq!(parse_utc_offset("+0000"), Some(0));
        assert_eq!(parse_utc_offset("Z"), Some(0));
        assert_eq!(parse_utc_offset("   :  "), None);
        assert_eq!(parse_utc_offset("+25:00"), None);

        let secs = parse_civil_seconds("2026/05/01 12:30:00").unwrap();
        assert_eq!(civil_time(secs), "2026/05/01 12:30:00");
        assert_eq!(
            capture_utc_seconds("2026/05/01 12:30:00", Some(7200))
                .map(civil_time)
                .as_deref(),
            Some("2026/05/01 10:30:00")
        );
        assert_eq!(
            capture_utc_seconds("2026/05/01 01:00:00", Some(7200))
                .map(civil_time)
                .as_deref(),
            Some("2026/04/30 23:00:00")
        );
    }
}

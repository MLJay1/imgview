use crate::core::decode::is_supported_extension;
use crate::core::metadata::{
    is_recent_self_write, remove_stale_temp_files, RecentSelfWrite, TMP_MARKER,
};
use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::fs;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_NOTIFY_ENUM_DIR, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, ReadDirectoryChangesW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OVERLAPPED,
    FILE_LIST_DIRECTORY, FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE,
    FILE_NOTIFY_CHANGE_SIZE, FILE_NOTIFY_INFORMATION, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Threading::{
    CreateEventW, ResetEvent, SetEvent, WaitForMultipleObjects, INFINITE,
};
use windows::Win32::UI::Shell::StrCmpLogicalW;
use windows::core::PCWSTR;

/// Scans `dir` for supported image/RAW files and sorts them with Windows' native
/// `StrCmpLogicalW` (matching Windows Explorer and RustyFiles natural sort order).
///
/// Pre-encodes UTF-16 sort keys once per entry so sorting large folders avoids O(N log N) allocations.
pub fn scan_folder_natural(dir: &Path) -> Vec<PathBuf> {
    let Ok(read_dir) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut entries: Vec<(PathBuf, Vec<u16>)> = Vec::new();
    let mut leftovers = Vec::new();
    for entry in read_dir.flatten() {
        let path = entry.path();
        if !is_supported_extension(&path) {
            if entry.file_name().to_string_lossy().contains(TMP_MARKER) {
                leftovers.push(path);
            }
            continue;
        }
        // `file_type()` uses data already returned by FindFirstFile/FindNextFile (zero extra stat!).
        if let Ok(ft) = entry.file_type()
            && ft.is_dir()
        {
            continue;
        }
        let mut wide: Vec<u16> = entry.file_name().encode_wide().collect();
        wide.push(0);
        entries.push((path, wide));
    }

    if !leftovers.is_empty() {
        std::thread::spawn(move || remove_stale_temp_files(leftovers));
    }

    entries.sort_by(|a, b| {
        let cmp = unsafe { StrCmpLogicalW(PCWSTR(a.1.as_ptr()), PCWSTR(b.1.as_ptr())) };
        match cmp {
            x if x < 0 => Ordering::Less,
            x if x > 0 => Ordering::Greater,
            _ => Ordering::Equal,
        }
    });

    entries.into_iter().map(|(p, _)| p).collect()
}

/// Report changes once the folder has been quiet this long (an editor saving a file causes a
/// burst of events), but never hold them back longer than `MAX_CHANGE_DELAY`.
const CHANGE_QUIET_MS: u32 = 120;
const MAX_CHANGE_DELAY: Duration = Duration::from_millis(1000);
/// Least time between two reports, so a program that keeps writing to the folder does not keep
/// the viewer busy with rescans and reloads. The first change is still reported at once.
const MIN_REPORT_GAP: Duration = Duration::from_millis(2000);

/// Non-blocking directory watcher using `ReadDirectoryChangesW` with a clean shutdown event.
/// `on_change` receives every image file that was added, removed, renamed or rewritten.
pub struct FolderWatcher {
    stop_flag: Arc<AtomicBool>,
    stop_event_raw: isize,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl FolderWatcher {
    pub fn start<F>(dir: PathBuf, recent_self_write: RecentSelfWrite, on_change: F) -> Option<Self>
    where
        F: Fn(Vec<PathBuf>) + Send + 'static,
    {
        let stop_event = unsafe { CreateEventW(None, true, false, None).ok()? };
        let stop_event_raw = stop_event.0 as isize;
        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_flag_bg = Arc::clone(&stop_flag);

        let handle = match std::thread::Builder::new()
            .name("imgview-folder-watch".into())
            .spawn(move || {
                watch_loop(
                    &dir,
                    stop_event_raw,
                    &stop_flag_bg,
                    &recent_self_write,
                    on_change,
                );
            }) {
            Ok(h) => h,
            Err(_) => {
                unsafe {
                    let _ = CloseHandle(stop_event);
                }
                return None;
            }
        };

        Some(Self {
            stop_flag,
            stop_event_raw,
            handle: Some(handle),
        })
    }
}

impl Drop for FolderWatcher {
    fn drop(&mut self) {
        self.stop_flag.store(true, AtomicOrdering::Release);
        unsafe {
            let ev = HANDLE(self.stop_event_raw as *mut std::ffi::c_void);
            let _ = SetEvent(ev);
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        unsafe {
            let ev = HANDLE(self.stop_event_raw as *mut std::ffi::c_void);
            let _ = CloseHandle(ev);
        }
    }
}

/// Adds the names of externally changed image files to `changed`. Returns true if the UI has to
/// be told, which includes a buffer overflow, where individual names are lost.
fn collect_changes(
    bytes: &[u8],
    recent_self_write: &RecentSelfWrite,
    changed: &mut BTreeSet<String>,
) -> bool {
    if bytes.is_empty() {
        return true;
    }

    let mut relevant = false;
    let mut offset = 0usize;
    let name_field_off = std::mem::offset_of!(FILE_NOTIFY_INFORMATION, FileName);
    let align = std::mem::align_of::<FILE_NOTIFY_INFORMATION>();
    while offset + name_field_off <= bytes.len() {
        let info = unsafe {
            std::ptr::read_unaligned(
                bytes.as_ptr().add(offset) as *const FILE_NOTIFY_INFORMATION,
            )
        };
        let name_byte_len = info.FileNameLength as usize;
        let name_off = offset + name_field_off;
        if name_off + name_byte_len <= bytes.len() && name_byte_len.is_multiple_of(2) {
            let name_bytes = &bytes[name_off..name_off + name_byte_len];
            let u16_vec: Vec<u16> = name_bytes
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect();
            let file_name = String::from_utf16_lossy(&u16_vec);
            let lower = file_name.to_lowercase();
            let is_temp = lower.contains(TMP_MARKER);
            let is_xmp = lower.ends_with(".xmp");
            let is_self = is_recent_self_write(
                recent_self_write,
                &file_name,
                Duration::from_millis(2000),
            );
            if !is_temp && !is_self && (is_xmp || is_supported_extension(Path::new(&file_name))) {
                changed.insert(file_name);
                relevant = true;
            }
        }
        if info.NextEntryOffset == 0 {
            break;
        }
        let next = offset.saturating_add(info.NextEntryOffset as usize);
        if next <= offset || !next.is_multiple_of(align) {
            break;
        }
        offset = next;
    }
    relevant
}

fn watch_loop<F>(
    dir: &Path,
    stop_event_raw: isize,
    stop_flag: &AtomicBool,
    recent_self_write: &RecentSelfWrite,
    on_change: F,
) where
    F: Fn(Vec<PathBuf>),
{
    let wide_dir: Vec<u16> = dir.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let dir_handle = unsafe {
        CreateFileW(
            PCWSTR(wide_dir.as_ptr()),
            FILE_LIST_DIRECTORY.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
            None,
        )
    };
    let Ok(dir_handle) = dir_handle else {
        return;
    };
    if dir_handle == INVALID_HANDLE_VALUE {
        return;
    }

    let Ok(io_event) = (unsafe { CreateEventW(None, true, false, None) }) else {
        unsafe {
            let _ = CloseHandle(dir_handle);
        }
        return;
    };
    let stop_event = HANDLE(stop_event_raw as *mut std::ffi::c_void);
    // DWORD-aligned (4-byte) buffer required by ReadDirectoryChangesW.
    let mut buffer = vec![0u32; 4096];
    let mut changed: BTreeSet<String> = BTreeSet::new();
    let mut pending_since: Option<Instant> = None;
    let mut last_report: Option<Instant> = None;
    let gap_left = |last: Option<Instant>| {
        last.map_or(Duration::ZERO, |t| MIN_REPORT_GAP.saturating_sub(t.elapsed()))
    };
    let flush = |changed: &mut BTreeSet<String>, pending_since: &mut Option<Instant>| {
        *pending_since = None;
        on_change(std::mem::take(changed).iter().map(|n| dir.join(n)).collect());
    };

    while !stop_flag.load(AtomicOrdering::Acquire) {
        unsafe {
            let _ = ResetEvent(io_event);
        }
        let mut overlapped = OVERLAPPED {
            hEvent: io_event,
            ..Default::default()
        };
        let buf_bytes_len = (buffer.len() * std::mem::size_of::<u32>()) as u32;
        let issued = unsafe {
            ReadDirectoryChangesW(
                dir_handle,
                buffer.as_mut_ptr() as *mut _,
                buf_bytes_len,
                false,
                FILE_NOTIFY_CHANGE_FILE_NAME
                    | FILE_NOTIFY_CHANGE_LAST_WRITE
                    | FILE_NOTIFY_CHANGE_SIZE,
                None,
                Some(&mut overlapped),
                None,
            )
        };
        if issued.is_err() {
            break;
        }

        let handles = [io_event, stop_event];
        let wait_res = loop {
            let timeout = if pending_since.is_some() {
                // +1: rounding down would wake just before the gap is over.
                CHANGE_QUIET_MS.max(gap_left(last_report).as_millis() as u32 + 1)
            } else {
                INFINITE
            };
            let res = unsafe { WaitForMultipleObjects(&handles, false, timeout) };
            if res != WAIT_TIMEOUT {
                break res;
            }
            flush(&mut changed, &mut pending_since);
            last_report = Some(Instant::now());
        };
        if wait_res == WAIT_OBJECT_0 {
            let mut bytes_transferred = 0u32;
            let ok = unsafe {
                GetOverlappedResult(dir_handle, &overlapped, &mut bytes_transferred, false)
            };
            // Network shares report a buffer overflow as an error; treat it like the empty result
            // local drives give, which means "something changed, rescan".
            let overflowed =
                matches!(&ok, Err(e) if e.code() == ERROR_NOTIFY_ENUM_DIR.to_hresult());
            if overflowed {
                bytes_transferred = 0;
            }
            if (ok.is_ok() || overflowed) && !stop_flag.load(AtomicOrdering::Acquire) {
                let raw_bytes = unsafe {
                    std::slice::from_raw_parts(
                        buffer.as_ptr() as *const u8,
                        buffer.len() * std::mem::size_of::<u32>(),
                    )
                };
                let valid_len = (bytes_transferred as usize).min(raw_bytes.len());
                if collect_changes(&raw_bytes[..valid_len], recent_self_write, &mut changed) {
                    pending_since.get_or_insert_with(Instant::now);
                }
                if pending_since.is_some_and(|t| t.elapsed() >= MAX_CHANGE_DELAY)
                    && gap_left(last_report).is_zero()
                {
                    flush(&mut changed, &mut pending_since);
                    last_report = Some(Instant::now());
                }
            }
        } else {
            unsafe {
                let _ = CancelIoEx(dir_handle, Some(&overlapped));
                // Wait for cancelled IRP to complete before dropping `overlapped` and `buffer`!
                let mut ignored = 0u32;
                let _ = GetOverlappedResult(dir_handle, &overlapped, &mut ignored, true);
            }
            break;
        }
    }

    unsafe {
        let _ = CloseHandle(io_event);
        let _ = CloseHandle(dir_handle);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watcher_reports_rewritten_images_but_not_our_own_writes() {
        use crate::core::metadata::record_self_write;
        let dir = std::env::temp_dir().join(format!("imgview_watch_test_{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let (edited, own) = (dir.join("edited.jpg"), dir.join("own.jpg"));
        fs::write(&edited, b"1").unwrap();
        fs::write(&own, b"1").unwrap();

        let recent = RecentSelfWrite::default();
        let (tx, rx) = std::sync::mpsc::channel();
        let watcher = FolderWatcher::start(dir.clone(), Arc::clone(&recent), move |paths| {
            let _ = tx.send(paths);
        })
        .unwrap();
        std::thread::sleep(Duration::from_millis(300)); // let the watch get armed
        record_self_write(&recent, "own.jpg");
        fs::write(&own, b"22").unwrap();
        fs::write(&edited, b"22").unwrap();

        let paths = rx.recv_timeout(Duration::from_secs(10)).expect("in-place edit is reported");
        assert_eq!(paths, vec![edited]);
        // External `.xmp` sidecar edits are reported too, while our own `.xmp` writes are ignored.
        let (ext_xmp, own_xmp) = (dir.join("raw.xmp"), dir.join("own.xmp"));
        record_self_write(&recent, "own.xmp");
        fs::write(&own_xmp, b"<x/>").unwrap();
        fs::write(&ext_xmp, b"<x/>").unwrap();
        let xmp_paths = rx.recv_timeout(Duration::from_secs(10)).expect("external xmp edit is reported");
        assert_eq!(xmp_paths, vec![ext_xmp]);
        drop(watcher);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn constant_writes_are_reported_at_a_limited_rate() {
        let dir = std::env::temp_dir().join(format!("imgview_watch_rate_{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("busy.jpg");
        fs::write(&file, b"1").unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let watcher = FolderWatcher::start(dir.clone(), RecentSelfWrite::default(), move |_| {
            let _ = tx.send(Instant::now());
        })
        .unwrap();
        std::thread::sleep(Duration::from_millis(300)); // let the watch get armed
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(4500) {
            fs::write(&file, b"22").unwrap();
            std::thread::sleep(Duration::from_millis(200));
        }
        let last_write = Instant::now();
        std::thread::sleep(Duration::from_millis(2500));
        drop(watcher);
        let reports: Vec<Instant> = rx.try_iter().collect();
        assert!((2..=4).contains(&reports.len()), "{} reports", reports.len());
        assert!(reports[0] - start < Duration::from_millis(1500), "first change is prompt");
        assert!(reports.windows(2).all(|w| w[1] - w[0] >= Duration::from_millis(1950)));
        assert!(*reports.last().unwrap() > last_write, "the final state is always reported");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn scans_real_test_assets_in_natural_order() {
        let dir = Path::new("test_assets");
        if !dir.exists() {
            return;
        }
        let items = scan_folder_natural(dir);
        assert!(items.len() >= 8, "expected all 8 test_assets including CR3/ARW/JPG/JXL");
        // Verify CR3, ARW, JPG, and Unicode JXL are all discovered
        assert!(items.iter().any(|p| p.to_string_lossy().contains("1L3A0076.CR3")));
        assert!(items.iter().any(|p| p.to_string_lossy().contains("DSC00910.ARW")));
        assert!(items.iter().any(|p| p.to_string_lossy().contains("Eichhörnchen.jxl")));
    }
}

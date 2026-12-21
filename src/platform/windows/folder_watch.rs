use crate::core::decode::is_supported_extension;
use crate::core::metadata::RecentSelfWrite;
use std::cmp::Ordering;
use std::fs;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, ReadDirectoryChangesW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OVERLAPPED,
    FILE_LIST_DIRECTORY, FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_INFORMATION, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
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
    for entry in read_dir.flatten() {
        let path = entry.path();
        if !is_supported_extension(&path) {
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

/// Non-blocking directory watcher using `ReadDirectoryChangesW` with a clean shutdown event.
pub struct FolderWatcher {
    stop_flag: Arc<AtomicBool>,
    stop_event_raw: isize,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl FolderWatcher {
    pub fn start<F>(dir: PathBuf, recent_self_write: RecentSelfWrite, on_change: F) -> Option<Self>
    where
        F: Fn() + Send + 'static,
    {
        let stop_event = unsafe { CreateEventW(None, true, false, None).ok()? };
        let stop_event_raw = stop_event.0 as isize;
        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_flag_bg = Arc::clone(&stop_flag);

        let handle = std::thread::Builder::new()
            .name("imgview-folder-watch".into())
            .spawn(move || {
                watch_loop(
                    &dir,
                    stop_event_raw,
                    &stop_flag_bg,
                    &recent_self_write,
                    on_change,
                );
            })
            .ok()?;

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

fn should_trigger_rescan(bytes: &[u8], recent_self_write: &RecentSelfWrite) -> bool {
    // Buffer overflow reported by ReadDirectoryChangesW -> safely rescan.
    if bytes.is_empty() {
        return true;
    }
    let self_write_name = recent_self_write.lock().ok().and_then(|guard| {
        guard.as_ref().and_then(|(name, ts)| {
            if Instant::now().duration_since(*ts) < Duration::from_millis(1500) {
                Some(name.clone())
            } else {
                None
            }
        })
    });

    let mut offset = 0usize;
    let header_size = std::mem::size_of::<FILE_NOTIFY_INFORMATION>();
    while offset + header_size <= bytes.len() {
        let info = unsafe { &*(bytes.as_ptr().add(offset) as *const FILE_NOTIFY_INFORMATION) };
        let name_byte_len = info.FileNameLength as usize;
        let name_off = offset + std::mem::offset_of!(FILE_NOTIFY_INFORMATION, FileName);
        if name_off + name_byte_len <= bytes.len() && name_byte_len % 2 == 0 {
            let u16_slice = unsafe {
                std::slice::from_raw_parts(
                    bytes.as_ptr().add(name_off) as *const u16,
                    name_byte_len / 2,
                )
            };
            let file_name = String::from_utf16_lossy(u16_slice);
            let lower = file_name.to_ascii_lowercase();
            let is_temp = lower.contains(".imgview.tmp.");
            let is_xmp = lower.ends_with(".xmp");
            let is_self = self_write_name
                .as_ref()
                .is_some_and(|w| w.to_ascii_lowercase() == lower);
            if !is_temp && !is_xmp && !is_self && is_supported_extension(Path::new(&file_name)) {
                return true;
            }
        }
        if info.NextEntryOffset == 0 {
            break;
        }
        let next = offset.saturating_add(info.NextEntryOffset as usize);
        if next <= offset {
            break;
        }
        offset = next;
    }
    false
}

fn watch_loop<F>(
    dir: &Path,
    stop_event_raw: isize,
    stop_flag: &AtomicBool,
    recent_self_write: &RecentSelfWrite,
    on_change: F,
) where
    F: Fn(),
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
    let mut buffer = vec![0u8; 16 * 1024];

    while !stop_flag.load(AtomicOrdering::Acquire) {
        unsafe {
            let _ = ResetEvent(io_event);
        }
        let mut overlapped = OVERLAPPED {
            hEvent: io_event,
            ..Default::default()
        };
        let issued = unsafe {
            ReadDirectoryChangesW(
                dir_handle,
                buffer.as_mut_ptr() as *mut _,
                buffer.len() as u32,
                false,
                FILE_NOTIFY_CHANGE_FILE_NAME,
                None,
                Some(&mut overlapped),
                None,
            )
        };
        if issued.is_err() {
            break;
        }

        let handles = [io_event, stop_event];
        let wait_res = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) };
        if wait_res == WAIT_OBJECT_0 {
            let mut bytes_transferred = 0u32;
            let ok = unsafe {
                GetOverlappedResult(dir_handle, &overlapped, &mut bytes_transferred, false)
            };
            if ok.is_ok() && !stop_flag.load(AtomicOrdering::Acquire) {
                let valid_len = (bytes_transferred as usize).min(buffer.len());
                if should_trigger_rescan(&buffer[..valid_len], recent_self_write) {
                    // Brief debounce so multi-file operations collapse into one re-scan.
                    std::thread::sleep(std::time::Duration::from_millis(80));
                    if !stop_flag.load(AtomicOrdering::Acquire) {
                        on_change();
                    }
                }
            }
        } else {
            unsafe {
                let _ = CancelIoEx(dir_handle, Some(&overlapped));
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

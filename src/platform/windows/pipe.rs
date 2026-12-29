use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_IO_PENDING, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, GENERIC_WRITE, HANDLE,
    INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_OVERLAPPED,
    FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_SHARE_NONE, OPEN_EXISTING, PIPE_ACCESS_INBOUND,
    SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeServerProcessId,
    WaitNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows::Win32::System::Threading::{
    CreateEventW, ResetEvent, SetEvent, WaitForMultipleObjects, INFINITE,
};
use windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow;
use windows::core::PCWSTR;

/// Builds a per-user Named Pipe path so multiple users / sessions on the same machine never collide.
fn pipe_name_wide() -> Vec<u16> {
    let user = std::env::var("USERNAME").unwrap_or_else(|_| "user".to_string());
    let domain = std::env::var("USERDOMAIN").unwrap_or_default();
    let mut hasher = crc32fast::Hasher::new();
    hasher.update(domain.as_bytes());
    hasher.update(b"\\");
    hasher.update(user.as_bytes());
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        hasher.update(local.as_bytes());
    }
    let hash = hasher.finalize();
    let sanitized: String = user
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(24)
        .collect();
    let name = format!(r"\\.\pipe\imgview-single-instance-v1-{sanitized}-{hash:08x}");
    name.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Attempts to hand off `path` (or a focus ping when `None`) to an already-running single-instance
/// `imgview` window. Returns `true` if handed off cleanly (caller should exit immediately).
pub fn try_send_to_existing_instance(path: Option<&Path>) -> bool {
    let pipe_w = pipe_name_wide();
    let abs_path = path.map(|p| std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf()));

    unsafe {
        // Retry briefly if another instance is simultaneously handing off a file (`ERROR_PIPE_BUSY`).
        let mut handle = INVALID_HANDLE_VALUE;
        for _ in 0..5 {
            match CreateFileW(
                PCWSTR(pipe_w.as_ptr()),
                GENERIC_WRITE.0,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                // Never let whoever owns the pipe act with this user's rights.
                FILE_ATTRIBUTE_NORMAL | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                None,
            ) {
                Ok(h) if h != INVALID_HANDLE_VALUE => {
                    handle = h;
                    break;
                }
                Err(e) if e.code() == ERROR_PIPE_BUSY.to_hresult() => {
                    let _ = WaitNamedPipeW(PCWSTR(pipe_w.as_ptr()), 250);
                }
                _ => return false,
            }
        }
        if handle == INVALID_HANDLE_VALUE {
            return false;
        }

        // Allow the existing instance to bring itself to the foreground on Windows 10/11.
        let mut owner = 0u32;
        if GetNamedPipeServerProcessId(handle, &mut owner).is_ok() {
            let _ = AllowSetForegroundWindow(owner);
        }

        // Transmit exact UTF-16LE bytes (preserves arbitrary Windows paths, spaces, and surrogates).
        let bytes: Vec<u8> = match abs_path {
            Some(ref p) => p
                .as_os_str()
                .encode_wide()
                .flat_map(u16::to_le_bytes)
                .collect(),
            None => Vec::new(),
        };

        let mut ok = true;
        let mut offset = 0usize;
        while offset < bytes.len() {
            let mut written = 0u32;
            if WriteFile(handle, Some(&bytes[offset..]), Some(&mut written), None).is_err()
                || written == 0
            {
                ok = false;
                break;
            }
            offset += written as usize;
        }
        let _ = CloseHandle(handle);
        ok
    }
}

/// Lightweight background Named Pipe listener used only when `config.single_instance == true`.
/// Uses overlapped I/O + an explicit stop event so `Drop` never deadlocks on shutdown.
pub struct SingleInstanceServer {
    shutdown: Arc<AtomicBool>,
    stop_event_raw: isize,
    join: Option<std::thread::JoinHandle<()>>,
}

impl SingleInstanceServer {
    pub fn start<F>(on_open: F) -> Self
    where
        F: Fn(Option<PathBuf>) + Send + 'static,
    {
        let shutdown = Arc::new(AtomicBool::new(false));
        let stop_event = unsafe { CreateEventW(None, true, false, None).ok() };
        let stop_event_raw = stop_event.map_or(0isize, |h| h.0 as isize);
        let shutdown_bg = Arc::clone(&shutdown);
        let pipe_w = pipe_name_wide();

        let join = if stop_event_raw != 0 {
            std::thread::Builder::new()
                .name("imgview-single-instance".into())
                .spawn(move || unsafe {
                    let stop_ev = HANDLE(stop_event_raw as *mut std::ffi::c_void);
                    let Ok(io_ev) = CreateEventW(None, true, false, None) else {
                        return;
                    };

                    while !shutdown_bg.load(Ordering::Acquire) {
                        let pipe = CreateNamedPipeW(
                            PCWSTR(pipe_w.as_ptr()),
                            // Exactly one window may listen, or opens would land in a random one.
                            PIPE_ACCESS_INBOUND
                                | FILE_FLAG_OVERLAPPED
                                | FILE_FLAG_FIRST_PIPE_INSTANCE,
                            PIPE_TYPE_BYTE
                                | PIPE_READMODE_BYTE
                                | PIPE_WAIT
                                | PIPE_REJECT_REMOTE_CLIENTS,
                            1,
                            4096,
                            4096,
                            0,
                            None,
                        );
                        if pipe == INVALID_HANDLE_VALUE {
                            let handles = [stop_ev];
                            let _ = WaitForMultipleObjects(&handles, false, 1000);
                            continue;
                        }

                        let _ = ResetEvent(io_ev);
                        let mut ov = OVERLAPPED {
                            hEvent: io_ev,
                            ..Default::default()
                        };
                        let connected = match ConnectNamedPipe(pipe, Some(&mut ov)) {
                            Ok(()) => true,
                            Err(err) if err.code() == ERROR_PIPE_CONNECTED.to_hresult() => true,
                            Err(err) if err.code() == ERROR_IO_PENDING.to_hresult() => {
                                let handles = [io_ev, stop_ev];
                                let w = WaitForMultipleObjects(&handles, false, INFINITE);
                                if w == WAIT_OBJECT_0 {
                                    let mut ignored = 0u32;
                                    GetOverlappedResult(pipe, &ov, &mut ignored, false).is_ok()
                                } else {
                                    let _ = CancelIoEx(pipe, Some(&ov));
                                    let mut ignored = 0u32;
                                    let _ = GetOverlappedResult(pipe, &ov, &mut ignored, true);
                                    false
                                }
                            }
                            Err(_) => false,
                        };

                        if shutdown_bg.load(Ordering::Acquire) {
                            let _ = DisconnectNamedPipe(pipe);
                            let _ = CloseHandle(pipe);
                            break;
                        }

                        if connected {
                            let mut buf = Vec::new();
                            let mut chunk = [0u8; 4096];
                            // For the whole message, or a slow sender would block everyone else.
                            let deadline = Instant::now() + Duration::from_secs(2);
                            loop {
                                let _ = ResetEvent(io_ev);
                                let mut read_ov = OVERLAPPED {
                                    hEvent: io_ev,
                                    ..Default::default()
                                };
                                let mut read = 0u32;
                                let ok = match ReadFile(
                                    pipe,
                                    Some(&mut chunk),
                                    Some(&mut read),
                                    Some(&mut read_ov),
                                ) {
                                    Ok(()) => true,
                                    Err(err) if err.code() == ERROR_IO_PENDING.to_hresult() => {
                                        let handles = [io_ev, stop_ev];
                                        let left = deadline.saturating_duration_since(Instant::now());
                                        let w = WaitForMultipleObjects(&handles, false, left.as_millis() as u32);
                                        if w == WAIT_OBJECT_0 {
                                            GetOverlappedResult(pipe, &read_ov, &mut read, false)
                                                .is_ok()
                                        } else {
                                            let _ = CancelIoEx(pipe, Some(&read_ov));
                                            let mut ignored = 0u32;
                                            let _ = GetOverlappedResult(
                                                pipe,
                                                &read_ov,
                                                &mut ignored,
                                                true,
                                            );
                                            false
                                        }
                                    }
                                    Err(_) => false,
                                };
                                if !ok || read == 0 {
                                    break;
                                }
                                buf.extend_from_slice(&chunk[..read as usize]);
                                if buf.len() >= 64 * 1024 {
                                    break;
                                }
                            }
                            let _ = DisconnectNamedPipe(pipe);
                            let _ = CloseHandle(pipe);

                            if buf.is_empty() {
                                on_open(None);
                            } else if buf.len().is_multiple_of(2) {
                                let wide: Vec<u16> = buf
                                    .chunks_exact(2)
                                    .map(|c| u16::from_le_bytes([c[0], c[1]]))
                                    .collect();
                                let os = OsString::from_wide(&wide);
                                if os.is_empty() {
                                    on_open(None);
                                } else {
                                    on_open(Some(PathBuf::from(os)));
                                }
                            } else if let Ok(text) = String::from_utf8(buf) {
                                if text.is_empty() {
                                    on_open(None);
                                } else {
                                    on_open(Some(PathBuf::from(text)));
                                }
                            }
                        } else {
                            let _ = CloseHandle(pipe);
                        }
                    }

                    let _ = CloseHandle(io_ev);
                })
                .ok()
        } else {
            None
        };

        Self {
            shutdown,
            stop_event_raw,
            join,
        }
    }
}

impl Drop for SingleInstanceServer {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        if self.stop_event_raw != 0 {
            unsafe {
                let ev = HANDLE(self.stop_event_raw as *mut std::ffi::c_void);
                let _ = SetEvent(ev);
            }
        }
        if let Some(h) = self.join.take() {
            let _ = h.join();
        }
        if self.stop_event_raw != 0 {
            unsafe {
                let ev = HANDLE(self.stop_event_raw as *mut std::ffi::c_void);
                let _ = CloseHandle(ev);
            }
        }
    }
}

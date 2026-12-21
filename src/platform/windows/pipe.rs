use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use windows::Win32::Foundation::{CloseHandle, ERROR_PIPE_CONNECTED, GENERIC_WRITE, INVALID_HANDLE_VALUE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_NONE, OPEN_EXISTING,
    PIPE_ACCESS_INBOUND,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE, PIPE_TYPE_BYTE,
    PIPE_WAIT,
};
use windows::core::w;

const PIPE_NAME: windows::core::PCWSTR = w!(r"\\.\pipe\imgview-single-instance-v1");

/// Attempts to hand off `path` (or a focus ping when `None`) to an already-running single-instance
/// `imgview` window. Returns `true` if handed off cleanly (caller should exit immediately).
pub fn try_send_to_existing_instance(path: Option<&Path>) -> bool {
    unsafe {
        let Ok(handle) = CreateFileW(
            PIPE_NAME,
            GENERIC_WRITE.0,
            FILE_SHARE_NONE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        ) else {
            return false;
        };
        if handle == INVALID_HANDLE_VALUE {
            return false;
        }
        let payload = path
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        let bytes = payload.as_bytes();
        let mut written = 0u32;
        let ok = if bytes.is_empty() {
            true
        } else {
            WriteFile(handle, Some(bytes), Some(&mut written), None).is_ok()
        };
        let _ = CloseHandle(handle);
        ok
    }
}

/// Lightweight background Named Pipe listener used only when `config.single_instance == true`.
pub struct SingleInstanceServer {
    shutdown: Arc<AtomicBool>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl SingleInstanceServer {
    pub fn start<F>(on_open: F) -> Self
    where
        F: Fn(Option<PathBuf>) + Send + 'static,
    {
        let shutdown = Arc::new(AtomicBool::new(false));
        let shutdown_bg = Arc::clone(&shutdown);
        let join = std::thread::Builder::new()
            .name("imgview-single-instance".into())
            .spawn(move || unsafe {
                while !shutdown_bg.load(Ordering::Acquire) {
                    let pipe = CreateNamedPipeW(
                        PIPE_NAME,
                        PIPE_ACCESS_INBOUND,
                        PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                        4,
                        4096,
                        4096,
                        0,
                        None,
                    );
                    if pipe == INVALID_HANDLE_VALUE {
                        std::thread::sleep(std::time::Duration::from_millis(200));
                        continue;
                    }

                    let connected = match ConnectNamedPipe(pipe, None) {
                        Ok(()) => true,
                        Err(err) => err.code() == ERROR_PIPE_CONNECTED.to_hresult(),
                    };
                    if shutdown_bg.load(Ordering::Acquire) {
                        let _ = DisconnectNamedPipe(pipe);
                        let _ = CloseHandle(pipe);
                        break;
                    }
                    if connected {
                        let mut buf = Vec::new();
                        let mut chunk = [0u8; 4096];
                        loop {
                            let mut read = 0u32;
                            if ReadFile(pipe, Some(&mut chunk), Some(&mut read), None).is_err()
                                || read == 0
                            {
                                break;
                            }
                            buf.extend_from_slice(&chunk[..read as usize]);
                            if buf.len() >= 32 * 1024 {
                                break;
                            }
                        }
                        let _ = DisconnectNamedPipe(pipe);
                        let _ = CloseHandle(pipe);

                        if let Ok(text) = String::from_utf8(buf) {
                            let trimmed = text.trim();
                            if trimmed.is_empty() {
                                on_open(None);
                            } else {
                                on_open(Some(PathBuf::from(trimmed)));
                            }
                        }
                    } else {
                        let _ = CloseHandle(pipe);
                    }
                }
            })
            .ok();

        Self { shutdown, join }
    }
}

impl Drop for SingleInstanceServer {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        // Unblock ConnectNamedPipe immediately by opening a dummy connection.
        let _ = try_send_to_existing_instance(None);
        if let Some(h) = self.join.take() {
            let _ = h.join();
        }
    }
}

use std::fs;
use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

fn socket_path() -> PathBuf {
    if let Some(runtime_dir) = std::env::var_os("XDG_RUNTIME_DIR")
        && !runtime_dir.is_empty()
    {
        return PathBuf::from(runtime_dir).join("imgview-single-instance-v1.sock");
    }
    let uid = unsafe { libc::geteuid() };
    PathBuf::from(format!("/tmp/imgview-single-instance-v1-{uid}.sock"))
}

/// Attempts to hand off `path` (or a focus ping when `None`) to an already-running single-instance
/// `imgview` window. Returns `true` if handed off cleanly (caller should exit immediately).
pub fn try_send_to_existing_instance(path: Option<&Path>) -> bool {
    let sock = socket_path();
    let Ok(mut stream) = UnixStream::connect(&sock) else {
        return false;
    };
    let payload = path
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    if payload.is_empty() {
        return true;
    }
    stream.write_all(payload.as_bytes()).is_ok()
}

/// Lightweight background Unix Domain Socket listener used only when `config.single_instance == true`.
pub struct SingleInstanceServer {
    sock_path: PathBuf,
    shutdown: Arc<AtomicBool>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl SingleInstanceServer {
    pub fn start<F>(on_open: F) -> Self
    where
        F: Fn(Option<PathBuf>) + Send + 'static,
    {
        let sock_path = socket_path();
        if sock_path.exists() {
            // Only remove stale socket if no live instance is listening.
            if UnixStream::connect(&sock_path).is_err() {
                let _ = fs::remove_file(&sock_path);
            }
        }

        let shutdown = Arc::new(AtomicBool::new(false));
        let shutdown_bg = Arc::clone(&shutdown);
        let sock_bg = sock_path.clone();

        let join = std::thread::Builder::new()
            .name("imgview-single-instance".into())
            .spawn(move || {
                let Ok(listener) = UnixListener::bind(&sock_bg) else {
                    return;
                };
                for conn in listener.incoming() {
                    if shutdown_bg.load(Ordering::Acquire) {
                        break;
                    }
                    let Ok(mut stream) = conn else {
                        continue;
                    };
                    let mut buf = Vec::new();
                    let _ = Read::by_ref(&mut stream).take(32 * 1024).read_to_end(&mut buf);
                    if let Ok(text) = String::from_utf8(buf) {
                        let trimmed = text.trim();
                        if trimmed.is_empty() {
                            on_open(None);
                        } else {
                            on_open(Some(PathBuf::from(trimmed)));
                        }
                    }
                }
            })
            .ok();

        Self {
            sock_path,
            shutdown,
            join,
        }
    }
}

impl Drop for SingleInstanceServer {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        // Unblock `listener.incoming()` immediately by connecting once.
        let _ = UnixStream::connect(&self.sock_path);
        if let Some(h) = self.join.take() {
            let _ = h.join();
        }
        let _ = fs::remove_file(&self.sock_path);
    }
}

use std::ffi::OsStr;
use std::fs;
use std::io::{Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

fn socket_path() -> PathBuf {
    if let Some(runtime_dir) = std::env::var_os("XDG_RUNTIME_DIR")
        && !runtime_dir.is_empty()
    {
        return PathBuf::from(runtime_dir).join("imgview-single-instance-v1.sock");
    }
    let uid = unsafe { libc::geteuid() };
    let dir = PathBuf::from(format!("/tmp/imgview-runtime-{uid}"));
    let _ = fs::create_dir_all(&dir);
    let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
    dir.join("single-instance-v1.sock")
}

/// Attempts to hand off `path` (or a focus ping when `None`) to an already-running single-instance
/// `imgview` window. Returns `true` if handed off cleanly (caller should exit immediately).
pub fn try_send_to_existing_instance(path: Option<&Path>) -> bool {
    let sock = socket_path();
    let Ok(mut stream) = UnixStream::connect(&sock) else {
        return false;
    };
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    let abs_path = path.map(|p| std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf()));
    let Some(p) = abs_path else {
        return true;
    };
    let bytes = p.as_os_str().as_bytes();
    if bytes.is_empty() {
        return true;
    }
    stream.write_all(bytes).is_ok()
}

/// Lightweight background Unix Domain Socket listener used only when `config.single_instance == true`.
pub struct SingleInstanceServer {
    sock_path: PathBuf,
    bound: Arc<AtomicBool>,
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

        let bound = Arc::new(AtomicBool::new(false));
        let bound_bg = Arc::clone(&bound);
        let shutdown = Arc::new(AtomicBool::new(false));
        let shutdown_bg = Arc::clone(&shutdown);
        let sock_bg = sock_path.clone();

        let join = std::thread::Builder::new()
            .name("imgview-single-instance".into())
            .spawn(move || {
                let Ok(listener) = UnixListener::bind(&sock_bg) else {
                    return;
                };
                let _ = fs::set_permissions(&sock_bg, fs::Permissions::from_mode(0o600));
                bound_bg.store(true, Ordering::Release);

                for conn in listener.incoming() {
                    if shutdown_bg.load(Ordering::Acquire) {
                        break;
                    }
                    let Ok(mut stream) = conn else {
                        continue;
                    };
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                    let mut buf = Vec::new();
                    let _ = Read::by_ref(&mut stream).take(64 * 1024).read_to_end(&mut buf);
                    if buf.is_empty() {
                        on_open(None);
                    } else {
                        on_open(Some(PathBuf::from(OsStr::from_bytes(&buf))));
                    }
                }
            })
            .ok();

        Self {
            sock_path,
            bound,
            shutdown,
            join,
        }
    }
}

impl Drop for SingleInstanceServer {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        if self.bound.load(Ordering::Acquire) {
            // Unblock `listener.incoming()` immediately by connecting once.
            let _ = UnixStream::connect(&self.sock_path);
        }
        if let Some(h) = self.join.take() {
            let _ = h.join();
        }
        // Only remove the socket file if THIS instance actually bound it!
        if self.bound.load(Ordering::Acquire) {
            let _ = fs::remove_file(&self.sock_path);
        }
    }
}

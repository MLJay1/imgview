use std::ffi::OsStr;
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::io::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn socket_path() -> Option<PathBuf> {
    if let Some(runtime_dir) = std::env::var_os("XDG_RUNTIME_DIR")
        && !runtime_dir.is_empty()
    {
        return Some(PathBuf::from(runtime_dir).join("imgview-single-instance-v1.sock"));
    }
    let uid = unsafe { libc::geteuid() };
    let dir = PathBuf::from(format!("/tmp/imgview-runtime-{uid}"));
    let _ = fs::DirBuilder::new().mode(0o700).create(&dir);
    let meta = fs::symlink_metadata(&dir).ok()?;
    if !meta.file_type().is_dir() || meta.uid() != uid || (meta.mode() & 0o077) != 0 {
        return None;
    }
    Some(dir.join("single-instance-v1.sock"))
}

fn peer_matches_uid(stream: &UnixStream, expected_uid: libc::uid_t) -> bool {
    let mut cred = libc::ucred {
        pid: 0,
        uid: u32::MAX,
        gid: u32::MAX,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut cred as *mut libc::ucred).cast::<libc::c_void>(),
            &mut len,
        )
    };
    rc == 0 && len as usize == std::mem::size_of::<libc::ucred>() && cred.uid == expected_uid
}

/// Reads up to 64 KiB from `stream` under a total wall-clock deadline of 2 seconds.
/// Returns `None` on timeout or I/O error so partial/stalled reads are discarded.
fn read_client_message(stream: &mut UnixStream) -> Option<Vec<u8>> {
    const MAX_BYTES: usize = 64 * 1024;
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let remaining = deadline.checked_duration_since(Instant::now())?;
        if remaining.is_zero() {
            return None;
        }
        let _ = stream.set_read_timeout(Some(remaining));
        let cap = (MAX_BYTES - buf.len()).min(chunk.len());
        if cap == 0 {
            return Some(buf);
        }
        match stream.read(&mut chunk[..cap]) {
            Ok(0) => return Some(buf),
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(_) => return None,
        }
    }
}

/// Attempts to hand off `path` (or a focus ping when `None`) to an already-running single-instance
/// `imgview` window. Returns `true` if handed off cleanly (caller should exit immediately).
pub fn try_send_to_existing_instance(path: Option<&Path>) -> bool {
    let Some(sock) = socket_path() else {
        return false;
    };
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
    /// Set only when THIS instance actually bound the socket and owns cleanup.
    sock_path: Option<PathBuf>,
    shutdown: Arc<AtomicBool>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl SingleInstanceServer {
    fn disabled() -> Self {
        Self {
            sock_path: None,
            shutdown: Arc::new(AtomicBool::new(false)),
            join: None,
        }
    }

    pub fn start<F>(on_open: F) -> Self
    where
        F: Fn(Option<PathBuf>) + Send + 'static,
    {
        let Some(sock_path) = socket_path() else {
            return Self::disabled();
        };

        let listener = match UnixListener::bind(&sock_path) {
            Ok(l) => l,
            Err(e) if e.kind() == ErrorKind::AddrInUse => {
                // Only remove a stale socket if nothing is listening on it and it is a real socket.
                match UnixStream::connect(&sock_path) {
                    Ok(_) => return Self::disabled(),
                    Err(ce) if ce.kind() == ErrorKind::ConnectionRefused => {
                        let is_sock = fs::symlink_metadata(&sock_path)
                            .is_ok_and(|m| m.file_type().is_socket());
                        if !is_sock || fs::remove_file(&sock_path).is_err() {
                            return Self::disabled();
                        }
                        match UnixListener::bind(&sock_path) {
                            Ok(l) => l,
                            Err(_) => return Self::disabled(),
                        }
                    }
                    Err(_) => return Self::disabled(),
                }
            }
            Err(_) => return Self::disabled(),
        };
        let _ = fs::set_permissions(&sock_path, fs::Permissions::from_mode(0o600));

        let expected_uid = unsafe { libc::geteuid() };
        let shutdown = Arc::new(AtomicBool::new(false));
        let shutdown_bg = Arc::clone(&shutdown);

        let Ok(join) = std::thread::Builder::new()
            .name("imgview-single-instance".into())
            .spawn(move || {
                for conn in listener.incoming() {
                    if shutdown_bg.load(Ordering::Acquire) {
                        break;
                    }
                    let Ok(mut stream) = conn else {
                        continue;
                    };
                    if !peer_matches_uid(&stream, expected_uid) {
                        continue;
                    }
                    let Some(buf) = read_client_message(&mut stream) else {
                        continue;
                    };
                    if shutdown_bg.load(Ordering::Acquire) {
                        break;
                    }
                    if buf.is_empty() {
                        on_open(None);
                    } else {
                        on_open(Some(PathBuf::from(OsStr::from_bytes(&buf))));
                    }
                }
            })
        else {
            let _ = fs::remove_file(&sock_path);
            return Self::disabled();
        };

        Self {
            sock_path: Some(sock_path),
            shutdown,
            join: Some(join),
        }
    }
}

impl Drop for SingleInstanceServer {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        if let Some(ref sock_path) = self.sock_path {
            // Listener was bound synchronously in `start()`, so connecting always unblocks `accept()`.
            let _ = UnixStream::connect(sock_path);
        }
        if let Some(h) = self.join.take() {
            let _ = h.join();
        }
        if let Some(ref sock_path) = self.sock_path {
            let _ = fs::remove_file(sock_path);
        }
    }
}

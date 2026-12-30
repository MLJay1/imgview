use crate::core::canvas::{bake_transform_and_unpremultiply, ViewTransform};
use crate::core::folder_ops::{copy_folder, FolderTask};
use crate::core::overview::{transfer_files, FileOp, FileOpKind, Moves};
use crate::platform::linux::reveal::percent_encode_file_uri;
use arboard::{Clipboard, ImageData};
use std::borrow::Cow;
use std::path::PathBuf;
use std::process::{Command, Stdio};

/// Runs a batch operation on a background thread, so that copying many files or moving them to
/// another drive never blocks the window. `on_done` gets the first problem, if there was any, and where files
/// were moved to.
pub fn run_file_op<F>(op: FileOp, on_done: F) -> std::thread::JoinHandle<()>
where
    F: FnOnce(FileOp, Result<(), String>, Moves) + Send + 'static,
{
    std::thread::spawn(move || {
        let mut moved = Moves::new();
        if let Some(result) = op.job().map(|job| job()) {
            on_done(op, result, moved);
            return;
        }
        let mut files = op.paths.clone();
        files.extend(op.sidecars());
        let result = match &op.kind {
            FileOpKind::Move(dest) => summarize(transfer_files(&files, dest, false, &mut moved)),
            FileOpKind::Copy(dest) => summarize(transfer_files(&files, dest, true, &mut moved)),
            FileOpKind::Folder(FolderTask::Copy { from, to }) => copy_folder(from, to),
            FileOpKind::Folder(FolderTask::Recycle(folder)) => {
                trash::delete(folder).map_err(|e| format!("Trash operation failed: {e}"))
            }
            FileOpKind::Rename(_) | FileOpKind::Export(_) | FileOpKind::Import(_) | FileOpKind::Folder(_) => Ok(()),
            FileOpKind::Recycle => {
                // One missing file would make the whole batch fail.
                files.retain(|f| f.symlink_metadata().is_ok());
                trash::delete_all(&files).map_err(|e| format!("Trash operation failed: {e}"))
            }
        };
        on_done(op, result, moved);
    })
}

fn summarize(errors: Vec<String>) -> Result<(), String> {
    match errors.as_slice() {
        [] => Ok(()),
        [one] => Err(one.clone()),
        [first, rest @ ..] => Err(format!("{first} (and {} more failed)", rest.len())),
    }
}

/// Opens the desktop file manager's native File Properties dialog via D-Bus on a background thread.
pub fn show_file_properties<F>(path: PathBuf, on_done: F)
where
    F: FnOnce(Result<(), String>) + Send + 'static,
{
    let _ = std::thread::Builder::new()
        .name("imgview-props".into())
        .spawn(move || {
            if !path.exists() {
                on_done(Err("File no longer exists on disk".into()));
                return;
            }
            let uri = percent_encode_file_uri(&path);
            let dbus_arg = format!("['{}']", uri.replace('\'', "%27"));
            let ok = Command::new("gdbus")
                .args([
                    "call",
                    "--session",
                    "--timeout",
                    "3",
                    "--dest",
                    "org.freedesktop.FileManager1",
                    "--object-path",
                    "/org/freedesktop/FileManager1",
                    "--method",
                    "org.freedesktop.FileManager1.ShowItemProperties",
                    &dbus_arg,
                    "",
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success());

            if ok {
                on_done(Ok(()));
            } else {
                on_done(Err(
                    "File Manager does not support Properties dialog via D-Bus (press I for Info HUD)"
                        .into(),
                ));
            }
        });
}

// `org.freedesktop.portal.OpenURI.OpenURI` rejects `file://` URIs and `gdbus call` cannot pass
// Unix FDs (`h`) to `OpenFile`, so use PyGObject (`Gio.UnixFDList`) when available and keep the
// D-Bus connection alive until the portal emits `Request.Response`.
const PORTAL_OPEN_WITH_PY: &str = "\
import os, sys\n\
try:\n\
    from gi.repository import Gio, GLib\n\
except Exception:\n\
    sys.exit(2)\n\
fd = None\n\
try:\n\
    fd = os.open(sys.argv[1], os.O_RDONLY | os.O_CLOEXEC)\n\
    bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)\n\
    token = f'imgview_{os.getpid()}'\n\
    sender = bus.get_unique_name().lstrip(':').replace('.', '_')\n\
    req_path = f'/org/freedesktop/portal/desktop/request/{sender}/{token}'\n\
    loop = GLib.MainLoop()\n\
    done = [False]\n\
    def on_resp(*_a):\n\
        done[0] = True\n\
        loop.quit()\n\
    bus.signal_subscribe(\n\
        'org.freedesktop.portal.Desktop',\n\
        'org.freedesktop.portal.Request',\n\
        'Response',\n\
        req_path,\n\
        None,\n\
        Gio.DBusSignalFlags.NONE,\n\
        on_resp,\n\
    )\n\
    fd_list = Gio.UnixFDList.new()\n\
    idx = fd_list.append(fd)\n\
    params = GLib.Variant('(sha{sv})', ('', idx, {\n\
        'ask': GLib.Variant('b', True),\n\
        'handle_token': GLib.Variant('s', token),\n\
    }))\n\
    res, _ = bus.call_with_unix_fd_list_sync(\n\
        'org.freedesktop.portal.Desktop',\n\
        '/org/freedesktop/portal/desktop',\n\
        'org.freedesktop.portal.OpenURI',\n\
        'OpenFile',\n\
        params,\n\
        GLib.VariantType.new('(o)'),\n\
        Gio.DBusCallFlags.NONE,\n\
        5000,\n\
        fd_list,\n\
        None,\n\
    )\n\
    actual = res.unpack()[0]\n\
    if actual != req_path:\n\
        bus.signal_subscribe(\n\
            'org.freedesktop.portal.Desktop',\n\
            'org.freedesktop.portal.Request',\n\
            'Response',\n\
            actual,\n\
            None,\n\
            Gio.DBusSignalFlags.NONE,\n\
            on_resp,\n\
        )\n\
    if not done[0]:\n\
        GLib.timeout_add_seconds(300, loop.quit)\n\
        loop.run()\n\
except Exception:\n\
    sys.exit(3)\n\
finally:\n\
    if fd is not None:\n\
        os.close(fd)\n\
";

/// Opens `path` in the program that is set for this kind of file.
pub fn open_with_default_app(path: PathBuf, on_error: impl FnOnce(String) + Send + 'static) {
    std::thread::spawn(move || {
        if !path.exists() {
            return on_error("File no longer exists on disk".into());
        }
        let mut open = Command::new("xdg-open");
        open.arg(&path).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        if !open.status().is_ok_and(|s| s.success()) {
            on_error("This video could not be opened".into());
        }
    });
}

/// Opens a desktop "Open with…" app chooser on a background thread:
/// 1. Tries `org.freedesktop.portal.OpenURI.OpenFile` (`ask=true`) via PyGObject (`Gio`).
/// 2. If Python/PyGObject is unavailable, falls back to picking an application binary with `rfd`.
/// Never falls back to `gio open` / `xdg-open`, which would silently reopen `imgview`.
pub fn open_with_dialog<F>(path: PathBuf, on_done: F)
where
    F: FnOnce(Result<(), String>) + Send + 'static,
{
    let _ = std::thread::Builder::new()
        .name("imgview-open-with".into())
        .spawn(move || {
            if !path.exists() {
                on_done(Err("File no longer exists on disk".into()));
                return;
            }
            let py_status = Command::new("python3")
                // -I: never import modules from the current folder, which may hold downloads.
                .args(["-I", "-c", PORTAL_OPEN_WITH_PY])
                .arg(&path)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();

            match py_status {
                Ok(s) if s.success() => {
                    on_done(Ok(()));
                    return;
                }
                Ok(s) if s.code() == Some(3) => {
                    on_done(Err("Open with… requires xdg-desktop-portal".into()));
                    return;
                }
                _ => {}
            }

            // Fallback when python3 / PyGObject is not installed: let the user pick an executable.
            let Some(app) = rfd::FileDialog::new()
                .set_title("Open With — Select Application")
                .set_directory("/usr/bin")
                .pick_file()
            else {
                on_done(Ok(()));
                return;
            };
            match Command::new(&app)
                .arg(&path)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            {
                Ok(mut child) => {
                    on_done(Ok(()));
                    let _ = child.wait();
                }
                Err(e) => on_done(Err(format!("Failed to launch {}: {e}", app.display()))),
            }
        });
}

/// Persistent clipboard handle kept alive in window state so X11/Wayland clipboard
/// ownership remains active while `imgview` is running.
pub struct LinuxClipboard {
    clipboard: Option<Clipboard>,
}

impl Default for LinuxClipboard {
    fn default() -> Self {
        Self::new()
    }
}

impl LinuxClipboard {
    pub fn new() -> Self {
        Self {
            clipboard: Clipboard::new().ok(),
        }
    }

    fn ensure(&mut self) -> Option<&mut Clipboard> {
        if self.clipboard.is_none() {
            self.clipboard = Clipboard::new().ok();
        }
        self.clipboard.as_mut()
    }

    pub fn read_text(&mut self) -> Option<String> {
        let cb = self.ensure()?;
        let text = cb.get_text().ok()?;
        let clean: String = text
            .chars()
            .filter(|&c| !c.is_control() && c != '\x7f')
            .take(1024)
            .collect();
        (!clean.is_empty()).then_some(clean)
    }

    /// Copies one path per line.
    pub fn copy_paths(&mut self, paths: &[PathBuf]) -> bool {
        let Some(cb) = self.ensure() else {
            return false;
        };
        let lines: Vec<Cow<'_, str>> = paths.iter().map(|p| p.to_string_lossy()).collect();
        cb.set_text(lines.join("\n")).is_ok()
    }

    pub fn copy_image(
        &mut self,
        width: u32,
        height: u32,
        bgra: &[u8],
        has_alpha: bool,
        transform: ViewTransform,
    ) -> bool {
        let (out_w, out_h, mut pixels) =
            bake_transform_and_unpremultiply(width, height, bgra, has_alpha, transform);
        if out_w == 0 || out_h == 0 || pixels.is_empty() {
            return false;
        }
        // arboard expects straight RGBA8.
        for px in pixels.chunks_exact_mut(4) {
            px.swap(0, 2);
        }
        let Some(cb) = self.ensure() else {
            return false;
        };
        let img = ImageData {
            width: out_w as usize,
            height: out_h as usize,
            bytes: Cow::Owned(pixels),
        };
        cb.set_image(img).is_ok()
    }
}

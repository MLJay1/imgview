use crate::core::canvas::{bake_transform_and_unpremultiply, ViewTransform};
use crate::platform::linux::reveal::percent_encode_file_uri;
use arboard::{Clipboard, ImageData};
use std::borrow::Cow;
use std::path::Path;
use std::process::Command;

/// Moves `path` (and optional existing `.xmp` sidecar) to the FreeDesktop Trash.
pub fn move_to_recycle_bin(path: &Path, sidecar: Option<&Path>) -> Result<bool, String> {
    if !path.exists() {
        return Err("File no longer exists on disk".into());
    }
    let mut targets = vec![path];
    if let Some(sc) = sidecar
        && sc.is_file()
    {
        targets.push(sc);
    }
    trash::delete_all(&targets).map_err(|e| format!("Trash operation failed: {e}"))?;
    Ok(true)
}

/// Opens the desktop file manager's native File Properties dialog via D-Bus.
pub fn show_file_properties(path: &Path) -> Result<(), String> {
    if !path.exists() {
        return Err("File no longer exists on disk".into());
    }
    let uri = percent_encode_file_uri(path);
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
        .output()
        .is_ok_and(|out| out.status.success());

    if ok {
        Ok(())
    } else {
        Err("File Manager does not support Properties dialog via D-Bus (press I for Info HUD)"
            .into())
    }
}

/// Opens a desktop "Open with…" chooser (via xdg-desktop-portal `OpenURI` with `ask=true`,
/// falling back to `xdg-open`).
pub fn open_with_dialog(path: &Path) -> Result<(), String> {
    if !path.exists() {
        return Err("File no longer exists on disk".into());
    }
    if Command::new("gio")
        .args(["open", "--"])
        .arg(path)
        .spawn()
        .is_ok()
    {
        return Ok(());
    }
    if Command::new("xdg-open").arg(path).spawn().is_ok() {
        return Ok(());
    }
    Err("Failed to launch external application chooser".into())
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

    pub fn copy_path(&mut self, path: &Path) -> bool {
        let Some(cb) = self.ensure() else {
            return false;
        };
        cb.set_text(path.to_string_lossy().into_owned()).is_ok()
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

use crate::core::config::FileManagerPreference;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::process::Command;

pub fn percent_encode_file_uri(path: &Path) -> String {
    let resolved = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let raw = resolved.as_os_str().as_bytes();
    let mut out = String::with_capacity(raw.len() + 16);
    out.push_str("file://");
    for &b in raw {
        let safe = b.is_ascii_alphanumeric()
            || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~' | b':' | b'@');
        if safe {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Reveals and selects `path` in the desktop file manager via `org.freedesktop.FileManager1.ShowItems`,
/// falling back to `xdg-open <parent_dir>` if D-Bus / FileManager1 is unavailable.
pub fn reveal_in_file_manager(
    path: &Path,
    _pref: FileManagerPreference,
    _rustyfiles_path: &str,
) -> Result<&'static str, String> {
    if !path.exists() {
        return Err("File no longer exists on disk".into());
    }

    let uri = percent_encode_file_uri(path);
    let dbus_arg = format!("['{}']", uri.replace('\'', "%27"));
    let gdbus_ok = Command::new("gdbus")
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
            "org.freedesktop.FileManager1.ShowItems",
            &dbus_arg,
            "",
        ])
        .output()
        .is_ok_and(|out| out.status.success());

    if gdbus_ok {
        return Ok("File Manager");
    }

    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    Command::new("xdg-open")
        .arg(parent)
        .spawn()
        .map_err(|e| format!("Failed to open file manager: {e}"))?;
    Ok("File Manager")
}

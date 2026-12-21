use crate::core::config::FileManagerPreference;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::Command;
use windows::Win32::UI::Shell::{ILCreateFromPathW, ILFree, SHOpenFolderAndSelectItems};
use windows::core::PCWSTR;

fn clean_windows_path(path: &Path) -> String {
    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let s = resolved.to_string_lossy();
    if let Some(stripped) = s.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{stripped}")
    } else if let Some(stripped) = s.strip_prefix(r"\\?\") {
        stripped.to_string()
    } else {
        s.into_owned()
    }
}

fn launch_rustyfiles(exe_path: &str, target_path: &Path) -> Result<&'static str, String> {
    if exe_path.trim().is_empty() || !Path::new(exe_path).is_file() {
        return Err("RustyFiles executable not found (configure path in Settings)".into());
    }
    let clean = clean_windows_path(target_path);
    Command::new(exe_path)
        .raw_arg(format!("/select,\"{clean}\""))
        .spawn()
        .map_err(|e| format!("Failed to launch RustyFiles: {e}"))?;
    Ok("RustyFiles")
}

fn reveal_windows_explorer(target_path: &Path) -> Result<&'static str, String> {
    let clean = clean_windows_path(target_path);
    let wide: Vec<u16> = std::ffi::OsStr::new(&clean)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let pidl = ILCreateFromPathW(PCWSTR(wide.as_ptr()));
        if pidl.is_null() {
            return Err("Could not resolve file path for Windows Explorer".into());
        }
        // Per Win32 docs: with apidl = None (cidl = 0), pidlfolder is the full ITEMIDLIST of
        // the file to select; Explorer reuses an open folder window if present and selects it.
        let res = SHOpenFolderAndSelectItems(pidl, None, 0);
        ILFree(Some(pidl as *const _));
        res.map_err(|e| format!("Windows Explorer reveal failed: {e}"))?;
    }
    Ok("Windows Explorer")
}

/// Reveals and selects `path` in RustyFiles or Windows Explorer according to user preference.
pub fn reveal_in_file_manager(
    path: &Path,
    pref: FileManagerPreference,
    rustyfiles_path: &str,
) -> Result<&'static str, String> {
    if !path.exists() {
        return Err("File no longer exists on disk".into());
    }
    match pref {
        FileManagerPreference::RustyFiles => launch_rustyfiles(rustyfiles_path, path),
        FileManagerPreference::WindowsExplorer => reveal_windows_explorer(path),
        FileManagerPreference::Auto => {
            if !rustyfiles_path.trim().is_empty() && Path::new(rustyfiles_path).is_file() {
                launch_rustyfiles(rustyfiles_path, path)
            } else {
                reveal_windows_explorer(path)
            }
        }
    }
}

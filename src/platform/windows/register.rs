use crate::core::decode::{RAW_EXTENSIONS, STANDARD_EXTENSIONS};
use std::path::Path;
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW,
    RegSetValueExW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_SET_VALUE,
    KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ, REG_VALUE_TYPE,
};
use windows::Win32::UI::Shell::{SHChangeNotify, ShellExecuteW, SHCNE_ASSOCCHANGED, SHCNF_IDLIST};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{w, PCWSTR};

/// Returns every dot-prefixed image and camera RAW extension supported by `imgview`.
pub fn registered_extensions() -> Vec<String> {
    STANDARD_EXTENSIONS
        .iter()
        .chain(RAW_EXTENSIONS.iter())
        .map(|ext| format!(".{ext}"))
        .collect()
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn set_hkcu_sz(subkey: &str, value_name: Option<&str>, data: &str) -> Result<(), String> {
    let subkey_w = to_wide_null(subkey);
    let val_w = value_name.map(to_wide_null);
    let data_w = to_wide_null(data);
    let data_bytes: &[u8] = unsafe {
        std::slice::from_raw_parts(
            data_w.as_ptr() as *const u8,
            data_w.len() * std::mem::size_of::<u16>(),
        )
    };

    unsafe {
        let mut hkey = HKEY::default();
        let status = RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey_w.as_ptr()),
            Some(0),
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut hkey,
            None,
        );
        if status.is_err() {
            return Err(format!("Failed to open registry key HKCU\\{subkey}: {status:?}"));
        }
        let name_ptr = val_w
            .as_ref()
            .map_or(PCWSTR::null(), |v| PCWSTR(v.as_ptr()));
        let set_status = RegSetValueExW(hkey, name_ptr, Some(0), REG_SZ, Some(data_bytes));
        let _ = RegCloseKey(hkey);
        if set_status.is_err() {
            return Err(format!("Failed to set registry value in HKCU\\{subkey}: {set_status:?}"));
        }
    }
    Ok(())
}

fn clean_exe_path(exe: &Path) -> String {
    let s = exe.to_string_lossy();
    if let Some(stripped) = s.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{stripped}")
    } else if let Some(stripped) = s.strip_prefix(r"\\?\") {
        stripped.to_string()
    } else {
        s.into_owned()
    }
}

/// Registers the currently running `imgview.exe` in per-user `HKCU` (`RegisteredApplications`,
/// `Capabilities\FileAssociations`, `ProgID`, and `Open With` `Applications\imgview.exe`).
/// Requires zero administrator privileges and makes `imgview` appear cleanly in Windows 11
/// **Settings -> Apps -> Default apps** and **Open With**.
pub fn register_default_app() -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| format!("Failed to locate imgview.exe: {e}"))?;
    let exe_str = clean_exe_path(&exe);
    let open_cmd = format!("\"{exe_str}\" \"%1\"");
    let icon_val = format!("\"{exe_str}\",0");

    // 1. Open With registration (`Applications\imgview.exe`)
    set_hkcu_sz(
        r"Software\Classes\Applications\imgview.exe",
        Some("FriendlyAppName"),
        "imgview",
    )?;
    set_hkcu_sz(
        r"Software\Classes\Applications\imgview.exe\DefaultIcon",
        None,
        &icon_val,
    )?;
    set_hkcu_sz(
        r"Software\Classes\Applications\imgview.exe\shell\open\command",
        None,
        &open_cmd,
    )?;
    let extensions = registered_extensions();
    for ext in &extensions {
        set_hkcu_sz(
            r"Software\Classes\Applications\imgview.exe\SupportedTypes",
            Some(ext),
            "",
        )?;
    }

    // 2. ProgID (`ImgView.Image`)
    set_hkcu_sz(r"Software\Classes\ImgView.Image", None, "imgview Image")?;
    set_hkcu_sz(r"Software\Classes\ImgView.Image\DefaultIcon", None, &icon_val)?;
    set_hkcu_sz(
        r"Software\Classes\ImgView.Image\shell\open\command",
        None,
        &open_cmd,
    )?;

    // 3. Windows 11 Default Apps Capabilities + RegisteredApplications
    set_hkcu_sz(
        r"Software\imgview\Capabilities",
        Some("ApplicationName"),
        "imgview",
    )?;
    set_hkcu_sz(
        r"Software\imgview\Capabilities",
        Some("ApplicationDescription"),
        "Ultra-fast, lightweight Windows 11 image viewer with JPEG XL and RAW support",
    )?;
    set_hkcu_sz(
        r"Software\imgview\Capabilities",
        Some("ApplicationIcon"),
        &icon_val,
    )?;
    for ext in &extensions {
        set_hkcu_sz(
            r"Software\imgview\Capabilities\FileAssociations",
            Some(ext),
            "ImgView.Image",
        )?;
        // Also advertise ProgID under each extension's OpenWithProgids
        set_hkcu_sz(
            &format!(r"Software\Classes\{ext}\OpenWithProgids"),
            Some("ImgView.Image"),
            "",
        )?;
    }
    set_hkcu_sz(
        r"Software\RegisteredApplications",
        Some("imgview"),
        r"Software\imgview\Capabilities",
    )?;

    // 4. App Paths registration (enables `Win+R -> imgview` and Windows Search command lookup)
    set_hkcu_sz(
        r"Software\Microsoft\Windows\CurrentVersion\App Paths\imgview.exe",
        None,
        &exe_str,
    )?;
    if let Some(parent) = exe.parent() {
        let parent_str = clean_exe_path(parent);
        set_hkcu_sz(
            r"Software\Microsoft\Windows\CurrentVersion\App Paths\imgview.exe",
            Some("Path"),
            &parent_str,
        )?;
    }

    unsafe {
        SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None);
    }
    Ok(())
}

/// Removes all per-user `imgview` file-association registration entries from `HKCU`.
pub fn unregister_default_app() -> Result<(), String> {
    unsafe {
        for key in [
            r"Software\imgview",
            r"Software\Classes\ImgView.Image",
            r"Software\Classes\Applications\imgview.exe",
            r"Software\Microsoft\Windows\CurrentVersion\App Paths\imgview.exe",
        ] {
            let w = to_wide_null(key);
            let _ = RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(w.as_ptr()));
        }

        let reg_apps = to_wide_null(r"Software\RegisteredApplications");
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(reg_apps.as_ptr()),
            Some(0),
            KEY_SET_VALUE,
            &mut hkey,
        )
        .is_ok()
        {
            let _ = RegDeleteValueW(hkey, w!("imgview"));
            let _ = RegCloseKey(hkey);
        }

        for ext in registered_extensions() {
            let sub = to_wide_null(&format!(r"Software\Classes\{ext}\OpenWithProgids"));
            let mut ehkey = HKEY::default();
            if RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(sub.as_ptr()),
                Some(0),
                KEY_SET_VALUE,
                &mut ehkey,
            )
            .is_ok()
            {
                let _ = RegDeleteValueW(ehkey, w!("ImgView.Image"));
                let _ = RegCloseKey(ehkey);
            }
        }

        SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None);
    }
    Ok(())
}

fn is_windows_11_or_later() -> bool {
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            w!(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion"),
            Some(0),
            KEY_READ,
            &mut hkey,
        )
        .is_err()
        {
            return false;
        }
        let mut buf = [0u16; 32];
        let mut byte_len = (buf.len() * std::mem::size_of::<u16>()) as u32;
        let mut val_type = REG_VALUE_TYPE::default();
        let ok = RegQueryValueExW(
            hkey,
            w!("CurrentBuildNumber"),
            None,
            Some(&mut val_type),
            Some(buf.as_mut_ptr() as *mut u8),
            Some(&mut byte_len),
        )
        .is_ok();
        let _ = RegCloseKey(hkey);
        if !ok || val_type != REG_SZ {
            return false;
        }
        let wlen = (byte_len as usize / std::mem::size_of::<u16>()).min(buf.len());
        let s = String::from_utf16_lossy(&buf[..wlen]);
        s.trim_end_matches('\0')
            .trim()
            .parse::<u32>()
            .is_ok_and(|build| build >= 22000)
    }
}

/// Opens Windows **Settings -> Apps -> Default apps** (directly to `imgview` on Windows 11,
/// and to the Default Apps page on Windows 10).
pub fn open_windows_default_apps_settings() {
    unsafe {
        if is_windows_11_or_later() {
            let uri = w!("ms-settings:defaultapps?registeredAppUser=imgview");
            let res = ShellExecuteW(
                None,
                w!("open"),
                uri,
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            );
            if (res.0 as isize) > 32 {
                return;
            }
        }
        let _ = ShellExecuteW(
            None,
            w!("open"),
            w!("ms-settings:defaultapps"),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registered_extensions_include_common_jxl_and_raw() {
        let exts = registered_extensions();
        for expected in [
            ".jpg", ".png", ".webp", ".jxl", ".avif", ".heic", ".psd", ".hdr", ".dds", ".ppm",
            ".cur", ".apng", ".cr3", ".arw", ".rwl",
        ] {
            assert!(
                exts.iter().any(|e| e == expected),
                "missing expected extension {expected}"
            );
        }
    }
}

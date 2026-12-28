use crate::core::config::AppConfig;
use crate::core::decode::{RAW_EXTENSIONS, STANDARD_EXTENSIONS};
pub use crate::core::ui::{
    build_canvas_menu_entries, build_hamburger_menu_entries, build_overview_menu_entries,
    ContextMenuFlags, HamburgerMenuFlags, MenuCommand, MenuEntry, OverviewMenuFlags,
};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::{GlobalFree, HANDLE, HWND};
use windows::Win32::System::Com::{
    CoCreateInstance, CoTaskMemFree, CLSCTX_INPROC_SERVER,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    FileOpenDialog, FileSaveDialog, IFileOpenDialog, IFileSaveDialog, IShellItem,
    SHCreateItemFromParsingName, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_OVERWRITEPROMPT,
    FOS_PICKFOLDERS, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, SetForegroundWindow, TrackPopupMenuEx, MF_CHECKED,
    MF_GRAYED, MF_SEPARATOR, MF_STRING, TPM_LEFTALIGN, TPM_RETURNCMD, TPM_RIGHTALIGN, TPM_TOPALIGN,
};
use windows::core::{w, PCWSTR};

const CF_UNICODETEXT_ID: u32 = 13;

/// Displays a native Win32 popup menu built from platform-agnostic `MenuEntry` items.
/// Must be invoked OUTSIDE any `RefCell<WindowState>` borrow.
fn show_win32_popup_menu(
    hwnd: HWND,
    screen_x: i32,
    screen_y: i32,
    right_align: bool,
    entries: &[MenuEntry],
) -> Option<MenuCommand> {
    unsafe {
        let hmenu = CreatePopupMenu().ok()?;
        let mut commands: Vec<MenuCommand> = Vec::with_capacity(entries.len());

        for entry in entries {
            match entry {
                MenuEntry::Separator => {
                    let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());
                }
                MenuEntry::Item {
                    label,
                    shortcut,
                    command,
                    checked,
                    enabled,
                } => {
                    commands.push(*command);
                    let id = commands.len();
                    let mut fl = MF_STRING;
                    if *checked {
                        fl |= MF_CHECKED;
                    }
                    if !*enabled {
                        fl |= MF_GRAYED;
                    }
                    let text = if shortcut.is_empty() {
                        label.clone()
                    } else {
                        format!("{label}\t{shortcut}")
                    };
                    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
                    let _ = AppendMenuW(hmenu, fl, id, PCWSTR(wide.as_ptr()));
                }
            }
        }

        let _ = SetForegroundWindow(hwnd);
        let align = if right_align {
            TPM_RIGHTALIGN
        } else {
            TPM_LEFTALIGN
        };
        let cmd = TrackPopupMenuEx(
            hmenu,
            (align | TPM_TOPALIGN | TPM_RETURNCMD).0,
            screen_x,
            screen_y,
            hwnd,
            None,
        );
        let _ = DestroyMenu(hmenu);
        (cmd.0 as usize).checked_sub(1).and_then(|idx| commands.get(idx).copied())
    }
}

pub fn show_canvas_context_menu(
    hwnd: HWND,
    screen_x: i32,
    screen_y: i32,
    config: &AppConfig,
    flags: &ContextMenuFlags,
) -> Option<MenuCommand> {
    show_win32_popup_menu(
        hwnd,
        screen_x,
        screen_y,
        false,
        &build_canvas_menu_entries(config, flags),
    )
}

pub fn show_overview_context_menu(
    hwnd: HWND,
    screen_x: i32,
    screen_y: i32,
    config: &AppConfig,
    flags: &OverviewMenuFlags,
) -> Option<MenuCommand> {
    show_win32_popup_menu(
        hwnd,
        screen_x,
        screen_y,
        false,
        &build_overview_menu_entries(config, flags),
    )
}

pub fn show_hamburger_menu(
    hwnd: HWND,
    screen_x: i32,
    screen_y: i32,
    config: &AppConfig,
    flags: &HamburgerMenuFlags,
) -> Option<MenuCommand> {
    show_win32_popup_menu(
        hwnd,
        screen_x,
        screen_y,
        true,
        &build_hamburger_menu_entries(config, flags),
    )
}

pub fn copy_path_to_clipboard(hwnd: HWND, path: &Path) -> bool {
    copy_paths_to_clipboard(hwnd, std::slice::from_ref(&path.to_path_buf()))
}

/// Copies one path per line.
pub fn copy_paths_to_clipboard(hwnd: HWND, paths: &[PathBuf]) -> bool {
    let mut wide: Vec<u16> = Vec::new();
    for (i, path) in paths.iter().enumerate() {
        if i > 0 {
            wide.extend([13, 10]);
        }
        wide.extend(path.as_os_str().encode_wide());
    }
    wide.push(0);
    let byte_len = wide.len() * std::mem::size_of::<u16>();
    unsafe {
        if OpenClipboard(Some(hwnd)).is_err() {
            return false;
        }
        let _ = EmptyClipboard();
        let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, byte_len) else {
            let _ = CloseClipboard();
            return false;
        };
        let ptr = GlobalLock(hmem) as *mut u16;
        let ok = if !ptr.is_null() {
            std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
            let _ = GlobalUnlock(hmem);
            let res = SetClipboardData(CF_UNICODETEXT_ID, Some(HANDLE(hmem.0))).is_ok();
            if !res {
                let _ = GlobalFree(Some(hmem));
            }
            res
        } else {
            let _ = GlobalFree(Some(hmem));
            false
        };
        let _ = CloseClipboard();
        ok
    }
}

pub fn open_image_dialog(owner: HWND) -> Option<PathBuf> {
    let all_spec: Vec<u16> = STANDARD_EXTENSIONS
        .iter()
        .chain(RAW_EXTENSIONS.iter())
        .map(|e| format!("*.{e}"))
        .collect::<Vec<_>>()
        .join(";")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let raw_spec: Vec<u16> = RAW_EXTENSIONS
        .iter()
        .map(|e| format!("*.{e}"))
        .collect::<Vec<_>>()
        .join(";")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();

    unsafe {
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let filter = [
            COMDLG_FILTERSPEC {
                pszName: w!("All Supported Images & RAW"),
                pszSpec: PCWSTR(all_spec.as_ptr()),
            },
            COMDLG_FILTERSPEC {
                pszName: w!("Camera RAW Files"),
                pszSpec: PCWSTR(raw_spec.as_ptr()),
            },
            COMDLG_FILTERSPEC {
                pszName: w!("All Files (*.*)"),
                pszSpec: w!("*.*"),
            },
        ];
        let _ = dialog.SetFileTypes(&filter);
        let opts = dialog.GetOptions().ok()?;
        let _ = dialog.SetOptions(opts | FOS_FILEMUSTEXIST | FOS_FORCEFILESYSTEM);
        dialog.Show(Some(owner)).ok()?;
        let item = dialog.GetResult().ok()?;
        let pwstr = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let s = pwstr.to_string().ok();
        CoTaskMemFree(Some(pwstr.0 as *const _));
        s.map(PathBuf::from)
    }
}

/// Lets the user choose a destination folder, starting at `start`.
pub fn pick_folder_dialog(owner: HWND, title: &str, start: Option<&Path>) -> Option<PathBuf> {
    let title: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let opts = dialog.GetOptions().ok()?;
        let _ = dialog.SetOptions(opts | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM);
        let _ = dialog.SetTitle(PCWSTR(title.as_ptr()));
        if let Some(start) = start {
            let wide: Vec<u16> =
                start.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
            if let Ok(item) =
                SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(wide.as_ptr()), None)
            {
                let _ = dialog.SetFolder(&item);
            }
        }
        dialog.Show(Some(owner)).ok()?;
        let item = dialog.GetResult().ok()?;
        let pwstr = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let s = pwstr.to_string().ok();
        CoTaskMemFree(Some(pwstr.0 as *const _));
        s.map(PathBuf::from)
    }
}

pub fn pick_executable_dialog(owner: HWND) -> Option<PathBuf> {
    unsafe {
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let filter = [COMDLG_FILTERSPEC {
            pszName: w!("Executables (*.exe)"),
            pszSpec: w!("*.exe"),
        }];
        let _ = dialog.SetFileTypes(&filter);
        let opts = dialog.GetOptions().ok()?;
        let _ = dialog.SetOptions(opts | FOS_FILEMUSTEXIST | FOS_FORCEFILESYSTEM);
        dialog.Show(Some(owner)).ok()?;
        let item = dialog.GetResult().ok()?;
        let pwstr = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let s = pwstr.to_string().ok();
        CoTaskMemFree(Some(pwstr.0 as *const _));
        s.map(PathBuf::from)
    }
}

pub fn export_config_dialog(owner: HWND) -> Option<PathBuf> {
    unsafe {
        let dialog: IFileSaveDialog =
            CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let filter = [COMDLG_FILTERSPEC {
            pszName: w!("imgview Settings (*.json)"),
            pszSpec: w!("*.json"),
        }];
        let _ = dialog.SetFileTypes(&filter);
        let _ = dialog.SetDefaultExtension(w!("json"));
        let _ = dialog.SetFileName(w!("imgview-config.json"));
        let opts = dialog.GetOptions().ok()?;
        let _ = dialog.SetOptions(opts | FOS_FORCEFILESYSTEM | FOS_OVERWRITEPROMPT);
        dialog.Show(Some(owner)).ok()?;
        let item = dialog.GetResult().ok()?;
        let pwstr = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let s = pwstr.to_string().ok();
        CoTaskMemFree(Some(pwstr.0 as *const _));
        s.map(PathBuf::from)
    }
}

pub fn import_config_dialog(owner: HWND) -> Option<PathBuf> {
    unsafe {
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let filter = [COMDLG_FILTERSPEC {
            pszName: w!("imgview Settings (*.json)"),
            pszSpec: w!("*.json"),
        }];
        let _ = dialog.SetFileTypes(&filter);
        let opts = dialog.GetOptions().ok()?;
        let _ = dialog.SetOptions(opts | FOS_FILEMUSTEXIST | FOS_FORCEFILESYSTEM);
        dialog.Show(Some(owner)).ok()?;
        let item = dialog.GetResult().ok()?;
        let pwstr = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let s = pwstr.to_string().ok();
        CoTaskMemFree(Some(pwstr.0 as *const _));
        s.map(PathBuf::from)
    }
}

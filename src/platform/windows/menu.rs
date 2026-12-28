use crate::core::config::{Action, AppConfig};
use crate::core::decode::{RAW_EXTENSIONS, STANDARD_EXTENSIONS};
pub use crate::core::ui::{ContextMenuFlags, MenuCommand, OverviewMenuFlags};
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

const ID_NEXT: usize = 1001;
const ID_PREV: usize = 1002;
const ID_FIT: usize = 1003;
const ID_ZOOM_100: usize = 1004;
const ID_ROT_CCW: usize = 1005;
const ID_ROT_CW: usize = 1006;
const ID_FLIP_H: usize = 1007;
const ID_FLIP_V: usize = 1008;
const ID_RAW_DEMOSAIC: usize = 1009;
const ID_GALLERY: usize = 1010;
const ID_TOOLBAR: usize = 1011;
const ID_CHECKER: usize = 1012;
const ID_REVEAL: usize = 1013;
const ID_COPY_PATH: usize = 1014;
const ID_OPEN: usize = 1015;
const ID_SETTINGS: usize = 1016;
const ID_EXPORT: usize = 1017;
const ID_IMPORT: usize = 1018;
const ID_CLOSE: usize = 1019;
const ID_ACCEPT: usize = 1020;
const ID_REJECT: usize = 1021;
const ID_CLEAR_RATING: usize = 1022;
const ID_UNDO_META: usize = 1023;
const ID_FULLSCREEN: usize = 1024;
const ID_ALWAYS_ON_TOP: usize = 1025;
const ID_INFO_HUD: usize = 1026;
const ID_SLIDESHOW: usize = 1027;
const ID_FILTER_MENU: usize = 1028;
const ID_COPY_IMAGE: usize = 1029;
const ID_DELETE_RECYCLE: usize = 1030;
const ID_PROPERTIES: usize = 1031;
const ID_OPEN_WITH: usize = 1032;
const ID_SEARCH: usize = 1033;
const ID_CLEAR_FILTERS: usize = 1034;
const ID_SORT_MENU: usize = 1035;
const ID_OVERVIEW: usize = 1036;
const ID_MOVE_TO: usize = 1037;
const ID_OVERVIEW_OPEN: usize = 1038;
const ID_OVERVIEW_SELECT_ALL: usize = 1039;
const ID_OVERVIEW_COPY_TO: usize = 1040;

fn fmt_menu_label(config: &AppConfig, text: &str, action: Option<Action>) -> Vec<u16> {
    let full = match action.and_then(|a| config.keybinds.get(&a)) {
        Some(chord) => format!("{text}\t{}", chord.display()),
        None => text.to_string(),
    };
    full.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Displays the native Windows 11 RMB context menu at screen coordinates `(screen_x, screen_y)`.
/// Must be invoked OUTSIDE any `RefCell<WindowState>` borrow.
pub fn show_canvas_context_menu(
    hwnd: HWND,
    screen_x: i32,
    screen_y: i32,
    config: &AppConfig,
    flags: &ContextMenuFlags,
) -> Option<MenuCommand> {
    unsafe {
        let hmenu = CreatePopupMenu().ok()?;

        let add = |id: usize, text: &str, action: Option<Action>, checked: bool, enabled: bool| {
            let mut fl = MF_STRING;
            if checked {
                fl |= MF_CHECKED;
            }
            if !enabled {
                fl |= MF_GRAYED;
            }
            let wide = fmt_menu_label(config, text, action);
            let _ = AppendMenuW(hmenu, fl, id, PCWSTR(wide.as_ptr()));
        };
        let sep = || {
            let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());
        };

        add(ID_NEXT, "Next Image", Some(Action::NextImage), false, flags.can_next);
        add(ID_PREV, "Previous Image", Some(Action::PrevImage), false, flags.can_prev);
        sep();
        add(ID_FIT, "Fit to Window", Some(Action::ZoomFit), flags.fit_mode, flags.has_image);
        add(ID_ZOOM_100, "Actual Size (100%)", Some(Action::Zoom100), false, flags.has_image);
        add(ID_FULLSCREEN, "Fullscreen", Some(Action::ToggleFullscreen), flags.fullscreen, true);
        add(ID_ALWAYS_ON_TOP, "Always on Top", Some(Action::ToggleAlwaysOnTop), flags.always_on_top, true);
        add(ID_INFO_HUD, "EXIF & Histogram HUD", Some(Action::ToggleInfoHud), flags.info_hud_visible, true);
        add(ID_SLIDESHOW, "Slideshow", Some(Action::ToggleSlideshow), flags.slideshow_active, flags.has_image);
        sep();
        add(ID_ROT_CCW, "Rotate Left 90°", Some(Action::RotateCcw), false, flags.has_image);
        add(ID_ROT_CW, "Rotate Right 90°", Some(Action::RotateCw), false, flags.has_image);
        add(ID_FLIP_H, "Flip Horizontal", Some(Action::FlipHorizontal), false, flags.has_image);
        add(ID_FLIP_V, "Flip Vertical", Some(Action::FlipVertical), false, flags.has_image);
        sep();
        add(
            ID_RAW_DEMOSAIC,
            "Direct RAW Demosaic",
            Some(Action::ToggleRawDemosaic),
            flags.raw_demosaiced,
            flags.is_raw,
        );
        add(ID_GALLERY, "Show Gallery Strip", Some(Action::ToggleGallery), flags.gallery_visible, true);
        add(ID_OVERVIEW, "Folder Overview", Some(Action::ToggleOverview), false, true);
        add(ID_SEARCH, "Search Files…", Some(Action::ToggleSearch), false, true);
        add(ID_FILTER_MENU, "Filter Gallery…", Some(Action::ToggleFilterMenu), false, true);
        add(ID_CLEAR_FILTERS, "Clear Filters", Some(Action::ClearFilters), false, true);
        let sort_label = format!("Sort: {}…", config.sort_order().label());
        add(ID_SORT_MENU, &sort_label, Some(Action::ToggleSortMenu), false, true);
        add(ID_TOOLBAR, "Show Top Toolbar", Some(Action::ToggleToolbar), flags.toolbar_visible, true);
        add(
            ID_CHECKER,
            "Transparency Checkerboard",
            Some(Action::ToggleCheckerboard),
            flags.checkerboard,
            true,
        );
        sep();
        add(
            ID_ACCEPT,
            "Accept (Pick)",
            Some(Action::ToggleAccept),
            flags.pick_label == 3,
            flags.has_image,
        );
        add(
            ID_REJECT,
            "Reject",
            Some(Action::ToggleReject),
            flags.pick_label == 1,
            flags.has_image,
        );
        add(
            ID_CLEAR_RATING,
            "Clear Star Rating",
            Some(Action::ClearRating),
            false,
            flags.has_image && flags.rating > 0,
        );
        add(
            ID_UNDO_META,
            "Undo Rating / Flag",
            Some(Action::UndoMetadata),
            false,
            flags.has_image && flags.can_undo_meta,
        );
        sep();
        add(ID_COPY_IMAGE, "Copy Image", Some(Action::CopyImage), false, flags.has_image);
        add(ID_COPY_PATH, "Copy File Path", Some(Action::CopyPath), false, flags.has_image);
        add(ID_OPEN_WITH, "Open with…", None, false, flags.has_image);
        add(ID_REVEAL, "Reveal in File Manager", Some(Action::RevealInExplorer), false, flags.has_image);
        add(ID_PROPERTIES, "Properties…", Some(Action::FileProperties), false, flags.has_image);
        add(ID_MOVE_TO, "Move to Folder…", Some(Action::MoveToFolder), false, flags.has_image);
        add(ID_DELETE_RECYCLE, "Move to Recycle Bin", Some(Action::DeleteToRecycleBin), false, flags.has_image);
        sep();
        add(ID_SETTINGS, "Settings…", Some(Action::OpenSettings), false, true);

        let _ = SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenuEx(
            hmenu,
            (TPM_LEFTALIGN | TPM_TOPALIGN | TPM_RETURNCMD).0,
            screen_x,
            screen_y,
            hwnd,
            None,
        );
        let _ = DestroyMenu(hmenu);
        decode_menu_cmd(cmd.0 as usize)
    }
}

/// Right-click menu of the folder overview; everything in it applies to the whole selection.
/// Must be invoked OUTSIDE any `RefCell<WindowState>` borrow.
pub fn show_overview_context_menu(
    hwnd: HWND,
    screen_x: i32,
    screen_y: i32,
    config: &AppConfig,
    flags: &OverviewMenuFlags,
) -> Option<MenuCommand> {
    unsafe {
        let hmenu = CreatePopupMenu().ok()?;
        let any = flags.selected > 0;
        let one = flags.selected == 1;
        let add = |id: usize, text: &str, action: Option<Action>, checked: bool, enabled: bool| {
            let mut fl = MF_STRING;
            if checked {
                fl |= MF_CHECKED;
            }
            if !enabled {
                fl |= MF_GRAYED;
            }
            let wide = fmt_menu_label(config, text, action);
            let _ = AppendMenuW(hmenu, fl, id, PCWSTR(wide.as_ptr()));
        };
        let sep = || {
            let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());
        };

        add(ID_OVERVIEW_OPEN, "Open\tEnter", None, false, one);
        add(ID_OVERVIEW_SELECT_ALL, "Select All\tCtrl+A", None, false, true);
        sep();
        add(ID_MOVE_TO, "Move to Folder…", Some(Action::MoveToFolder), false, any);
        add(ID_OVERVIEW_COPY_TO, "Copy to Folder…", None, false, any);
        add(ID_DELETE_RECYCLE, "Move to Recycle Bin", Some(Action::DeleteToRecycleBin), false, any);
        sep();
        let pick = flags.pick_label;
        add(ID_ACCEPT, "Accept (Pick)", Some(Action::ToggleAccept), pick == Some(3), any);
        add(ID_REJECT, "Reject", Some(Action::ToggleReject), pick == Some(1), any);
        add(ID_CLEAR_RATING, "Clear Star Rating", Some(Action::ClearRating), false, any);
        add(ID_UNDO_META, "Undo Rating / Flag", Some(Action::UndoMetadata), false, flags.can_undo);
        sep();
        let copy_label = if flags.selected > 1 { "Copy File Paths" } else { "Copy File Path" };
        add(ID_COPY_PATH, copy_label, Some(Action::CopyPath), false, any);
        add(ID_REVEAL, "Reveal in File Manager", Some(Action::RevealInExplorer), false, one);
        add(ID_PROPERTIES, "Properties…", Some(Action::FileProperties), false, one);

        let _ = SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenuEx(
            hmenu,
            (TPM_LEFTALIGN | TPM_TOPALIGN | TPM_RETURNCMD).0,
            screen_x,
            screen_y,
            hwnd,
            None,
        );
        let _ = DestroyMenu(hmenu);
        decode_menu_cmd(cmd.0 as usize)
    }
}

/// Displays the Hamburger (`☰`) dropdown menu anchored below the top-right menu button.
pub fn show_hamburger_menu(
    hwnd: HWND,
    screen_x: i32,
    screen_y: i32,
    config: &AppConfig,
    gallery_visible: bool,
    toolbar_visible: bool,
    fullscreen: bool,
    always_on_top: bool,
    info_hud_visible: bool,
    slideshow_active: bool,
    overview_open: bool,
) -> Option<MenuCommand> {
    unsafe {
        let hmenu = CreatePopupMenu().ok()?;
        let add = |id: usize, text: &str, action: Option<Action>, checked: bool| {
            let mut fl = MF_STRING;
            if checked {
                fl |= MF_CHECKED;
            }
            let wide = fmt_menu_label(config, text, action);
            let _ = AppendMenuW(hmenu, fl, id, PCWSTR(wide.as_ptr()));
        };
        let sep = || {
            let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());
        };

        add(ID_OPEN, "Open File…", Some(Action::OpenFile), false);
        sep();
        add(ID_OVERVIEW, "Folder Overview", Some(Action::ToggleOverview), overview_open);
        if !overview_open {
            add(ID_GALLERY, "Show Gallery Strip", Some(Action::ToggleGallery), gallery_visible);
        }
        add(ID_SEARCH, "Search Files…", Some(Action::ToggleSearch), false);
        add(ID_FILTER_MENU, "Filter Gallery…", Some(Action::ToggleFilterMenu), false);
        add(ID_CLEAR_FILTERS, "Clear Filters", Some(Action::ClearFilters), false);
        let sort_label = format!("Sort: {}…", config.sort_order().label());
        add(ID_SORT_MENU, &sort_label, Some(Action::ToggleSortMenu), false);
        add(ID_TOOLBAR, "Show Top Toolbar", Some(Action::ToggleToolbar), toolbar_visible);
        if !overview_open {
            add(ID_INFO_HUD, "EXIF & Histogram HUD", Some(Action::ToggleInfoHud), info_hud_visible);
        }
        add(ID_FULLSCREEN, "Fullscreen", Some(Action::ToggleFullscreen), fullscreen);
        add(ID_ALWAYS_ON_TOP, "Always on Top", Some(Action::ToggleAlwaysOnTop), always_on_top);
        if !overview_open {
            add(ID_SLIDESHOW, "Slideshow", Some(Action::ToggleSlideshow), slideshow_active);
        }
        sep();
        add(ID_SETTINGS, "Settings & Keybinds…", Some(Action::OpenSettings), false);
        add(ID_EXPORT, "Export Settings…", None, false);
        add(ID_IMPORT, "Import Settings…", None, false);
        sep();
        add(ID_CLOSE, "Close Window", Some(Action::CloseWindow), false);

        let _ = SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenuEx(
            hmenu,
            (TPM_RIGHTALIGN | TPM_TOPALIGN | TPM_RETURNCMD).0,
            screen_x,
            screen_y,
            hwnd,
            None,
        );
        let _ = DestroyMenu(hmenu);
        decode_menu_cmd(cmd.0 as usize)
    }
}

fn decode_menu_cmd(id: usize) -> Option<MenuCommand> {
    match id {
        ID_NEXT => Some(MenuCommand::Action(Action::NextImage)),
        ID_PREV => Some(MenuCommand::Action(Action::PrevImage)),
        ID_FIT => Some(MenuCommand::Action(Action::ZoomFit)),
        ID_ZOOM_100 => Some(MenuCommand::Action(Action::Zoom100)),
        ID_ROT_CCW => Some(MenuCommand::Action(Action::RotateCcw)),
        ID_ROT_CW => Some(MenuCommand::Action(Action::RotateCw)),
        ID_FLIP_H => Some(MenuCommand::Action(Action::FlipHorizontal)),
        ID_FLIP_V => Some(MenuCommand::Action(Action::FlipVertical)),
        ID_RAW_DEMOSAIC => Some(MenuCommand::Action(Action::ToggleRawDemosaic)),
        ID_GALLERY => Some(MenuCommand::Action(Action::ToggleGallery)),
        ID_TOOLBAR => Some(MenuCommand::Action(Action::ToggleToolbar)),
        ID_CHECKER => Some(MenuCommand::Action(Action::ToggleCheckerboard)),
        ID_OPEN_WITH => Some(MenuCommand::OpenWith),
        ID_REVEAL => Some(MenuCommand::Action(Action::RevealInExplorer)),
        ID_COPY_PATH => Some(MenuCommand::CopyPath),
        ID_OPEN => Some(MenuCommand::Action(Action::OpenFile)),
        ID_SETTINGS => Some(MenuCommand::Action(Action::OpenSettings)),
        ID_EXPORT => Some(MenuCommand::ExportConfig),
        ID_IMPORT => Some(MenuCommand::ImportConfig),
        ID_CLOSE => Some(MenuCommand::Action(Action::CloseWindow)),
        ID_ACCEPT => Some(MenuCommand::Action(Action::ToggleAccept)),
        ID_REJECT => Some(MenuCommand::Action(Action::ToggleReject)),
        ID_CLEAR_RATING => Some(MenuCommand::Action(Action::ClearRating)),
        ID_UNDO_META => Some(MenuCommand::Action(Action::UndoMetadata)),
        ID_FULLSCREEN => Some(MenuCommand::Action(Action::ToggleFullscreen)),
        ID_ALWAYS_ON_TOP => Some(MenuCommand::Action(Action::ToggleAlwaysOnTop)),
        ID_INFO_HUD => Some(MenuCommand::Action(Action::ToggleInfoHud)),
        ID_SLIDESHOW => Some(MenuCommand::Action(Action::ToggleSlideshow)),
        ID_FILTER_MENU => Some(MenuCommand::Action(Action::ToggleFilterMenu)),
        ID_CLEAR_FILTERS => Some(MenuCommand::Action(Action::ClearFilters)),
        ID_SEARCH => Some(MenuCommand::Action(Action::ToggleSearch)),
        ID_SORT_MENU => Some(MenuCommand::Action(Action::ToggleSortMenu)),
        ID_COPY_IMAGE => Some(MenuCommand::Action(Action::CopyImage)),
        ID_DELETE_RECYCLE => Some(MenuCommand::Action(Action::DeleteToRecycleBin)),
        ID_PROPERTIES => Some(MenuCommand::Action(Action::FileProperties)),
        ID_OVERVIEW => Some(MenuCommand::Action(Action::ToggleOverview)),
        ID_MOVE_TO => Some(MenuCommand::Action(Action::MoveToFolder)),
        ID_OVERVIEW_OPEN => Some(MenuCommand::OverviewOpen),
        ID_OVERVIEW_SELECT_ALL => Some(MenuCommand::OverviewSelectAll),
        ID_OVERVIEW_COPY_TO => Some(MenuCommand::OverviewCopyTo),
        _ => None,
    }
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

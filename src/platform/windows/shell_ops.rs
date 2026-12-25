use crate::core::canvas::{bake_transform_and_unpremultiply, ViewTransform};
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND};
use windows::Win32::Graphics::Gdi::{BITMAPINFOHEADER, BI_RGB};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, RegisterClipboardFormatW,
    SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::UI::Shell::{
    SHFileOperationW, SHObjectProperties, SHOpenWithDialog, FOF_ALLOWUNDO, FOF_NOCONFIRMATION,
    FOF_WANTNUKEWARNING, FO_DELETE, OAIF_ALLOW_REGISTRATION, OAIF_EXEC, OPENASINFO,
    SHFILEOPSTRUCTW, SHOP_FILEPATH,
};
use windows::core::{w, PCWSTR};

const CF_DIB_ID: u32 = 8;
const CF_UNICODETEXT_ID: u32 = 13;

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

/// Moves `path` (and optional existing `.xmp` sidecar) to the Windows Recycle Bin.
/// Returns `Ok(true)` if recycled, `Ok(false)` if cancelled by the user.
pub fn move_to_recycle_bin(
    hwnd: HWND,
    path: &Path,
    sidecar: Option<&Path>,
) -> Result<bool, String> {
    if !path.exists() {
        return Err("File no longer exists on disk".into());
    }
    let mut wide_list: Vec<u16> = Vec::new();
    let main_clean = clean_windows_path(path);
    wide_list.extend(std::ffi::OsStr::new(&main_clean).encode_wide());
    wide_list.push(0);

    if let Some(sc) = sidecar
        && sc.is_file()
    {
        let sc_clean = clean_windows_path(sc);
        wide_list.extend(std::ffi::OsStr::new(&sc_clean).encode_wide());
        wide_list.push(0);
    }
    // Double-null terminator required by SHFileOperationW!
    wide_list.push(0);

    let mut op = SHFILEOPSTRUCTW {
        hwnd,
        wFunc: FO_DELETE,
        pFrom: PCWSTR(wide_list.as_ptr()),
        pTo: PCWSTR::null(),
        fFlags: (FOF_ALLOWUNDO.0 | FOF_NOCONFIRMATION.0 | FOF_WANTNUKEWARNING.0) as u16,
        fAnyOperationsAborted: false.into(),
        hNameMappings: std::ptr::null_mut(),
        lpszProgressTitle: PCWSTR::null(),
    };

    let ret = unsafe { SHFileOperationW(&mut op) };
    if op.fAnyOperationsAborted.as_bool() {
        return Ok(false);
    }
    if ret != 0 {
        return Err(format!("Recycle Bin operation failed (code {ret})"));
    }
    Ok(true)
}

/// Opens the native Windows File Properties dialog (Details / Metadata) for `path`.
pub fn show_file_properties(hwnd: HWND, path: &Path) -> Result<(), String> {
    if !path.exists() {
        return Err("File no longer exists on disk".into());
    }
    let clean = clean_windows_path(path);
    let wide: Vec<u16> = std::ffi::OsStr::new(&clean)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let ok = unsafe {
        SHObjectProperties(
            Some(hwnd),
            SHOP_FILEPATH,
            PCWSTR(wide.as_ptr()),
            PCWSTR::null(),
        )
    };
    if ok.as_bool() {
        Ok(())
    } else {
        Err("Failed to open Windows File Properties".into())
    }
}

/// Opens the native Windows "Open with" app chooser dialog for `path`.
pub fn open_with_dialog(hwnd: HWND, path: &Path) -> Result<(), String> {
    if !path.exists() {
        return Err("File no longer exists on disk".into());
    }
    let clean = clean_windows_path(path);
    let wide: Vec<u16> = std::ffi::OsStr::new(&clean)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let info = OPENASINFO {
        pcszFile: PCWSTR(wide.as_ptr()),
        pcszClass: PCWSTR::null(),
        oaifInFlags: OAIF_ALLOW_REGISTRATION | OAIF_EXEC,
    };
    match unsafe { SHOpenWithDialog(Some(hwnd), &info) } {
        Ok(()) => Ok(()),
        // HRESULT_FROM_WIN32(ERROR_CANCELLED) == 0x800704C7 — user cancelling is not an error.
        Err(err) if err.code().0 == 0x800704C7u32 as i32 => Ok(()),
        Err(err) => Err(format!("Open With dialog failed: {err}")),
    }
}

/// Reads plain UTF-16 text from the Windows clipboard (for Ctrl+V paste in the search bar).
pub fn read_text_from_clipboard(hwnd: HWND) -> Option<String> {
    unsafe {
        if OpenClipboard(Some(hwnd)).is_err() {
            return None;
        }
        let result = (|| -> Option<String> {
            let handle = GetClipboardData(CF_UNICODETEXT_ID).ok()?;
            let hmem = HGLOBAL(handle.0);
            let ptr = GlobalLock(hmem) as *const u16;
            if ptr.is_null() {
                return None;
            }
            let mut len = 0usize;
            while len < 1024 && *ptr.add(len) != 0 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(ptr, len);
            let text = String::from_utf16_lossy(slice);
            let _ = GlobalUnlock(hmem);
            Some(text)
        })();
        let _ = CloseClipboard();
        result
    }
}

/// Copies the currently displayed upright image as a standard 32-bit bottom-up `CF_DIB`
/// to the Windows clipboard for maximum compatibility across apps.
pub fn copy_image_to_clipboard(
    hwnd: HWND,
    width: u32,
    height: u32,
    bgra: &[u8],
    has_alpha: bool,
    transform: ViewTransform,
) -> bool {
    let (out_w, out_h, pixels) =
        bake_transform_and_unpremultiply(width, height, bgra, has_alpha, transform);
    if out_w == 0 || out_h == 0 || pixels.is_empty() {
        return false;
    }

    let hdr_size = std::mem::size_of::<BITMAPINFOHEADER>();
    let row_bytes = (out_w as usize) * 4;
    let total_bytes = hdr_size + pixels.len();

    let hdr = BITMAPINFOHEADER {
        biSize: hdr_size as u32,
        biWidth: out_w as i32,
        biHeight: out_h as i32, // positive = bottom-up DIB
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB.0,
        biSizeImage: pixels.len() as u32,
        biXPelsPerMeter: 0,
        biYPelsPerMeter: 0,
        biClrUsed: 0,
        biClrImportant: 0,
    };

    unsafe {
        if OpenClipboard(Some(hwnd)).is_err() {
            return false;
        }
        let _ = EmptyClipboard();

        let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, total_bytes) else {
            let _ = CloseClipboard();
            return false;
        };
        let ptr = GlobalLock(hmem) as *mut u8;
        if ptr.is_null() {
            let _ = GlobalFree(Some(hmem));
            let _ = CloseClipboard();
            return false;
        }
        std::ptr::copy_nonoverlapping(&hdr as *const BITMAPINFOHEADER as *const u8, ptr, hdr_size);
        let dst_pixels = ptr.add(hdr_size);
        // Write rows bottom-to-top so standard Win32 CF_DIB consumers render upright.
        for dst_y in 0..(out_h as usize) {
            let src_y = (out_h as usize) - 1 - dst_y;
            std::ptr::copy_nonoverlapping(
                pixels.as_ptr().add(src_y * row_bytes),
                dst_pixels.add(dst_y * row_bytes),
                row_bytes,
            );
        }
        let _ = GlobalUnlock(hmem);
        let ok = SetClipboardData(CF_DIB_ID, Some(HANDLE(hmem.0))).is_ok();
        if !ok {
            let _ = GlobalFree(Some(hmem));
        }

        // Also publish a "PNG" clipboard format when transparent so modern apps preserve alpha.
        if ok && has_alpha {
            let cf_png = RegisterClipboardFormatW(w!("PNG"));
            if cf_png != 0 {
                let mut rgba = pixels;
                for px in rgba.chunks_exact_mut(4) {
                    px.swap(0, 2);
                }
                if let Some(img) = image::RgbaImage::from_raw(out_w, out_h, rgba) {
                    let mut png_bytes = Vec::new();
                    if img
                        .write_to(
                            &mut std::io::Cursor::new(&mut png_bytes),
                            image::ImageFormat::Png,
                        )
                        .is_ok()
                        && let Ok(png_hmem) = GlobalAlloc(GMEM_MOVEABLE, png_bytes.len())
                    {
                        let png_ptr = GlobalLock(png_hmem) as *mut u8;
                        if !png_ptr.is_null() {
                            std::ptr::copy_nonoverlapping(
                                png_bytes.as_ptr(),
                                png_ptr,
                                png_bytes.len(),
                            );
                            let _ = GlobalUnlock(png_hmem);
                            if SetClipboardData(cf_png, Some(HANDLE(png_hmem.0))).is_err() {
                                let _ = GlobalFree(Some(png_hmem));
                            }
                        } else {
                            let _ = GlobalFree(Some(HGLOBAL(png_hmem.0)));
                        }
                    }
                }
            }
        }

        let _ = CloseClipboard();
        ok
    }
}

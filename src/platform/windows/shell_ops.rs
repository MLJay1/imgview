use crate::core::canvas::ViewTransform;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use windows::Win32::Foundation::{HANDLE, HWND};
use windows::Win32::Graphics::Gdi::{BITMAPINFOHEADER, BI_RGB};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::UI::Shell::{
    SHFileOperationW, SHObjectProperties, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_WANTNUKEWARNING,
    FO_DELETE, SHFILEOPSTRUCTW, SHOP_FILEPATH,
};
use windows::core::PCWSTR;

const CF_DIB_ID: u32 = 8;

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

/// Pure-Rust helper that bakes a D4 orientation/flip transform into a BGRA8 buffer
/// and un-premultiplies straight alpha when `has_alpha` is true.
pub fn bake_transform_and_unpremultiply(
    width: u32,
    height: u32,
    bgra: &[u8],
    has_alpha: bool,
    transform: ViewTransform,
) -> (u32, u32, Vec<u8>) {
    if width == 0 || height == 0 {
        return (0, 0, Vec::new());
    }
    let (out_w, out_h) = transform.effective_dimensions(width, height);
    let mut out = if transform.is_identity() {
        bgra.to_vec()
    } else {
        let mut rotated = vec![0u8; (out_w as usize) * (out_h as usize) * 4];
        let cx_in = (width as f32 - 1.0) * 0.5;
        let cy_in = (height as f32 - 1.0) * 0.5;
        let cx_out = (out_w as f32 - 1.0) * 0.5;
        let cy_out = (out_h as f32 - 1.0) * 0.5;
        let w = width as usize;
        let ow = out_w as usize;
        for sy in 0..height {
            let ry = sy as f32 - cy_in;
            for sx in 0..width {
                let rx = sx as f32 - cx_in;
                let nx = rx * f32::from(transform.m11) + ry * f32::from(transform.m21) + cx_out;
                let ny = rx * f32::from(transform.m12) + ry * f32::from(transform.m22) + cy_out;
                let dx = (nx.round() as i32).clamp(0, out_w as i32 - 1) as usize;
                let dy = (ny.round() as i32).clamp(0, out_h as i32 - 1) as usize;
                let src_off = ((sy as usize) * w + (sx as usize)) * 4;
                let dst_off = (dy * ow + dx) * 4;
                rotated[dst_off..dst_off + 4].copy_from_slice(&bgra[src_off..src_off + 4]);
            }
        }
        rotated
    };

    if has_alpha {
        for px in out.chunks_exact_mut(4) {
            let a = px[3] as u32;
            if a > 0 && a < 255 {
                px[0] = ((px[0] as u32 * 255 + a / 2) / a).min(255) as u8;
                px[1] = ((px[1] as u32 * 255 + a / 2) / a).min(255) as u8;
                px[2] = ((px[2] as u32 * 255 + a / 2) / a).min(255) as u8;
            }
        }
    }

    (out_w, out_h, out)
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
        let _ = CloseClipboard();
        ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bake_transform_rotates_cw_and_unpremultiplies_alpha() {
        // 2x1 image: left = semi-transparent red (premul R=100, A=128), right = opaque blue
        let bgra = vec![
            0, 0, 100, 128, // (0,0)
            255, 0, 0, 255, // (1,0)
        ];
        let (ow, oh, out) =
            bake_transform_and_unpremultiply(2, 1, &bgra, true, ViewTransform::ROTATE_CW);
        assert_eq!((ow, oh), (1, 2));
        // (0,0) rotated 90° CW -> (0,0) top; unpremul R ≈ 199..200
        assert!(out[2] >= 198 && out[2] <= 201, "expected unpremul R~199, got {}", out[2]);
        assert_eq!(out[3], 128);
        // (1,0) rotated 90° CW -> (0,1) bottom; opaque blue
        assert_eq!(&out[4..8], &[255, 0, 0, 255]);
    }
}

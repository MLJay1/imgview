//! Thumbnails that Windows makes, for videos.

use crate::core::thumbnails::DecodedThumbnail;
use crate::platform::windows::wic::ensure_com_initialized;
use std::path::Path;
use windows::core::HSTRING;
use windows::Win32::Foundation::SIZE;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, DeleteDC, DeleteObject, GetDIBits, GetObjectW, BITMAP, BITMAPINFO,
    BITMAPINFOHEADER, DIB_RGB_COLORS, HBITMAP,
};
use windows::Win32::UI::Shell::{IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_THUMBNAILONLY};

/// Blocking: Windows may have to open the video first. `None` if it can't show it.
pub fn load(path: &Path, max_dim: u32) -> Option<DecodedThumbnail> {
    ensure_com_initialized();
    let absolute = std::path::absolute(path).ok()?;
    let name = HSTRING::from(crate::core::folder::strip_verbatim_prefix(&absolute));
    let side = i32::try_from(max_dim).ok()?;
    // SAFETY: the string is NUL-terminated and outlives the call. The bitmap is ours to delete.
    unsafe {
        let item: IShellItemImageFactory = SHCreateItemFromParsingName(&name, None).ok()?;
        let bitmap = item.GetImage(SIZE { cx: side, cy: side }, SIIGBF_THUMBNAILONLY).ok()?;
        let pixels = read_pixels(bitmap);
        let _ = DeleteObject(bitmap.into());
        let (width, height, bgra) = pixels?;
        Some(DecodedThumbnail { path: path.to_path_buf(), width, height, bgra, has_alpha: false })
    }
}

/// # Safety
/// `bitmap` must be a valid bitmap that isn't selected into a device context.
unsafe fn read_pixels(bitmap: HBITMAP) -> Option<(u32, u32, Vec<u8>)> {
    let mut info = BITMAP::default();
    let size = size_of::<BITMAP>() as i32;
    // SAFETY: `info` is writable and `size` bytes long.
    if unsafe { GetObjectW(bitmap.into(), size, Some((&raw mut info).cast())) } == 0 {
        return None;
    }
    let (width, height) = (info.bmWidth, info.bmHeight.abs());
    if !(1..=4096).contains(&width) || !(1..=4096).contains(&height) {
        return None;
    }
    let mut bgra = vec![0u8; width as usize * height as usize * 4];
    let mut header = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            // Negative: the top row first.
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            ..Default::default()
        },
        ..Default::default()
    };
    // SAFETY: the buffer has room for `height` rows of 32-bit pixels, as the header says.
    let rows = unsafe {
        let dc = CreateCompatibleDC(None);
        let out = Some(bgra.as_mut_ptr().cast());
        let rows = GetDIBits(dc, bitmap, 0, height as u32, out, &mut header, DIB_RGB_COLORS);
        let _ = DeleteDC(dc);
        rows
    };
    // Unused here, and 0 in some bitmaps.
    bgra.chunks_exact_mut(4).for_each(|pixel| pixel[3] = 255);
    (rows == height).then_some((width as u32, height as u32, bgra))
}

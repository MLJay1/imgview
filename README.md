# imgview

A Windows image viewer written in Rust using Win32, Direct2D, and Direct3D 11. Built for browsing folders, viewing standard/JXL/RAW images, and culling photos with star ratings and accept/reject flags.

## Features

- Standard formats: JPEG, PNG, WebP, GIF, BMP, TIFF, ICO, TGA, QOI
- JPEG XL (`.jxl`) via `jxl-oxide`
- HEIC/HEIF, AVIF, and JPEG XR via Windows Imaging Component (WIC)
- Camera RAW formats (CR2, CR3, NEF, ARW, DNG, RAF, ORF, RW2, PEF, SRW, and others): loads the embedded JPEG preview by default, with optional direct demosaicing (`D`)
- Star ratings (1–5) and accept/reject flags (`XMP:Rating`, `MicrosoftPhoto:Rating`, `digiKam:PickLabel`)
- Gallery thumbnail strip with rating/flag filtering, EXIF + histogram overlay (`I`), and basic slideshow
- Per-user Windows file association registration (no admin rights required)
- Configurable keybinds, titlebar fields, and behavior in Settings (`Ctrl+,`), stored in `%APPDATA%\imgview\config.json`

## Install

### Download (recommended)

1. Download `imgview.exe` from the [Releases](https://github.com/MLJay1/imgview/releases) page.
2. Put it wherever you want and run it directly (it is a single standalone executable).
3. Optional — register it in Windows **Open With** and **Settings -> Apps -> Default apps**:
   ```powershell
   .\imgview.exe --register
   ```
   To remove the registry entries later:
   ```powershell
   .\imgview.exe --unregister
   ```

### Build from source

Requires the Rust toolchain (`x86_64-pc-windows-msvc` or `aarch64-pc-windows-msvc`) and Visual Studio C++ Build Tools.

```powershell
git clone https://github.com/MLJay1/imgview.git
cd imgview
cargo build --release
```

The binary is output to `target\release\imgview.exe`.

To install to `%LOCALAPPDATA%\imgview\imgview.exe` and register file associations automatically:

```powershell
.\scripts\install.ps1
```

## Basic Controls

All shortcuts can be changed in Settings (`Ctrl+,`). Right-click the canvas for the full menu.

| Action | Default |
| --- | --- |
| Next / Previous image | `Right` / `Left` |
| Skip 10 images | `PageDown` / `PageUp` |
| Fit to window / 100% zoom | `F` / `Z` (or `Ctrl+0`) |
| Zoom in / out | Mouse wheel, `+` / `-` |
| Rotate / Flip (view only) | `Q` / `E`, `H` / `V` |
| Rate 1–5 stars / Clear | `1`–`5` / `0` |
| Accept / Reject flag | `A` / `R` |
| Undo metadata edit | `Ctrl+Z` |
| Toggle RAW direct demosaic | `D` |
| Toggle gallery strip / filter | `G` / `Ctrl+F` |
| Toggle EXIF & histogram HUD | `I` |
| Fullscreen | `F11` (or double-click) |
| Move to Recycle Bin | `Delete` |
| Settings | `Ctrl+,` |

## Limitations

- **Windows only.** Built directly on Win32, Direct2D, Direct3D 11, and WIC. Tested on Windows 11; Windows 10 should work but is not actively tested.
- **Unsigned binary.** Windows SmartScreen will show a warning on downloaded builds.
- **WIC codecs required for HEIC/AVIF/JXR.** Opening `.heic`, `.heif`, `.avif`, or `.jxr` files requires the corresponding Windows codec extensions (e.g. HEIF / AV1 Video Extensions from the Microsoft Store).
- **Embedded metadata writes are limited to JPEG, PNG, WebP, and JXL.** Rating or flagging RAW files and other formats requires enabling XMP sidecar files in Settings (disabled by default).
- **Basic RAW demosaicing.** RAW files open their embedded JPEG preview by default. Direct demosaicing (`D`) uses `rawler` and is intended for quick inspection, not as a replacement for a RAW developer.
- **8-bit sRGB output only.** Embedded ICC profiles are converted to sRGB. No HDR or wide-gamut display output.
- **View-only transforms.** Rotation and flipping do not modify the file on disk. There are no image editing tools.
- **Animation support.** Animated GIF and WebP are supported; APNG and animated JXL are not.
- **Large images.** Images wider or taller than 16,384 px are downscaled to fit D3D11 texture limits.

## License

Licensed under the [GNU General Public License v3.0](LICENSE).

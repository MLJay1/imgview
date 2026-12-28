# imgview

A fast, lightweight image viewer for **Windows** and **Linux** written in Rust. Built for browsing folders, viewing standard/JXL/AVIF/HEIC/RAW images, and culling photos with star ratings and accept/reject flags.

- **Windows backend:** Native Win32, Direct2D, Direct3D 11, and WIC fallback.
- **Linux backend:** `winit` (Wayland & X11) + `wgpu` (**Vulkan** primary, **OpenGL** automatic fallback) + `glyphon` text rendering + XDG Desktop Portal file dialogs.

## Features

- Standard formats: JPEG, PNG/APNG, WebP, GIF, BMP, TIFF, ICO/CUR, TGA, QOI, PNM/PPM/PGM/PBM/PAM, Radiance HDR (`.hdr`), DDS (`.dds`), Farbfeld (`.ff`), and Adobe Photoshop (`.psd`/`.psb` merged composite)
- JPEG XL (`.jxl`, including animated JXL) via `jxl-oxide`
- AVIF (`.avif`, with ICC profile and rotation/mirror transform support) out of the box on **both Windows and Linux** via pure-Rust `avif-parse` + `rav1d` + `yuv` (release builds enable `--features avif-asm` for AVX2/AVX-512 speed)
- HEIC/HEIF (`.heic`, `.heif`, `.hif`) out of the box on **both Windows and Linux** via pure-Rust `heic-rs`
- JPEG XR (`.jxr`) via Windows Imaging Component (WIC) on Windows
- Camera RAW formats (CR2, CR3, CRW, NEF, NRW, ARW, SRF, SR2, DNG, RAF, ORF, ORI, RW2, RWL, PEF, SRW, 3FR, FFF, ERF, KDC, K25, DCR, MRW, MDC, IIQ, MEF, MOS, X3F, ARI): loads the embedded JPEG preview by default, with optional direct demosaicing (`D`)
- Star ratings (1–5) and accept/reject flags (`XMP:Rating`, `MicrosoftPhoto:Rating`, `digiKam:PickLabel`)
- Folder overview (`Shift+G`): the whole folder as a grid of thumbnails, with the same filters, search, and sorting. Select many images to rate, flag, move, copy, or delete them together
- Gallery thumbnail strip with rating/flag filtering, EXIF + histogram overlay (`I`), and basic slideshow
- Sort by name, date modified, or size, in either direction
- Images edited or replaced by another program refresh on their own
- Per-user file association registration (no admin / `sudo` required)
- Configurable keybinds, toolbar buttons, titlebar fields, and behavior in Settings (`Ctrl+,`), stored in:
  - Windows: `%APPDATA%\imgview\config.json`
  - Linux: `$XDG_CONFIG_HOME/imgview/config.json` (default `~/.config/imgview/config.json`)

## Install

### Download (recommended)

**Windows:**
1. Download `imgview.exe` from the [Releases](https://github.com/MLJay1/imgview/releases) page.
2. Put it wherever you want and run it directly (standalone executable).
3. Optional — register it in Windows **Open With** and **Settings -> Apps -> Default apps**:
   ```powershell
   .\imgview.exe --register
   ```
   To remove the registry entries later:
   ```powershell
   .\imgview.exe --unregister
   ```

**Linux (`x86_64`, glibc 2.35+):**
1. Download `imgview-linux-x86_64.tar.gz` from the [Releases](https://github.com/MLJay1/imgview/releases) page and extract it:
   ```bash
   tar -xzf imgview-linux-x86_64.tar.gz
   cd imgview-linux-x86_64
   ```
2. Run the included installer (installs to `~/.local/bin/imgview` and registers `~/.local/share/applications/imgview.desktop`):
   ```bash
   ./scripts/install.sh
   ```
   Or register/unregister the binary manually without moving it:
   ```bash
   ./imgview --register
   ./imgview --unregister
   ```

### Build from source

Requires the Rust toolchain (and optionally `nasm` if you want to enable `--features avif-asm` for assembly-accelerated AVIF decoding).

```bash
git clone https://github.com/MLJay1/imgview.git
cd imgview
cargo build --release
# Optional faster AVIF decoding (requires nasm on PATH):
cargo build --release --features avif-asm
```

On Windows, run `.\scripts\install.ps1` to install to `%LOCALAPPDATA%\imgview\imgview.exe` and register associations. On Linux, run `./scripts/install.sh` to install to `~/.local/bin/imgview` and register the `.desktop` entry.

## Basic Controls

All shortcuts can be changed in Settings (`Ctrl+,`). Right-click the canvas for the full menu.

| Action | Default |
| --- | --- |
| Next / Previous image | `Right` / `Left`, or the mouse's forward / back buttons |
| Skip 10 images | `PageDown` / `PageUp` |
| Sort dropdown / Reverse the order | `O` / `Shift+O` |
| Fit to window / 100% zoom | `F` / `Z` (or `Ctrl+0`) |
| Zoom in / out | Mouse wheel, `+` / `-` |
| Rotate / Flip (view only) | `Q` / `E`, `H` / `V` |
| Rate 1–5 stars / Clear | `1`–`5` / `0` (number row or numpad) |
| Accept / Reject flag | `A` / `R` |
| Undo metadata edit | `Ctrl+Z` |
| Toggle RAW direct demosaic | `D` |
| Toggle gallery strip / search / filter | `G` / `Ctrl+F` / `Ctrl+Shift+F` |
| Toggle folder overview | `Shift+G` |
| Select in the overview | Click, `Ctrl`/`Shift`+click, `Space`, `Ctrl+A` for all shown images |
| Move image or selection to a folder | `M` |
| Toggle EXIF & histogram HUD | `I` |
| Fullscreen | `F11` (or double-click) |
| Move to Recycle Bin / Trash (asks first for several images, or if the drive has no Recycle Bin) | `Delete` |
| Settings | `Ctrl+,` |

## Limitations

- **Unsigned Windows binary.** Windows SmartScreen will show a warning on downloaded builds.
- **JPEG XR (`.jxr`) is Windows-only** (decoded via WIC).
- **Linux clipboard & window position on Wayland.** Wayland compositors restrict apps from positioning windows globally and drop clipboard contents when the owning app exits (unless a clipboard manager is running).
- **Linux file dialogs** use XDG Desktop Portal over D-Bus (provided by `xdg-desktop-portal-gtk`, `xdg-desktop-portal-gnome`, or `xdg-desktop-portal-kde`).
- **Embedded metadata writes are limited to JPEG, PNG, WebP, and JXL.** Rating or flagging RAW, AVIF, HEIC, and other formats requires enabling XMP sidecar files in Settings (disabled by default).
- **Basic RAW demosaicing.** RAW files open their embedded JPEG preview by default. Direct demosaicing (`D`) uses `rawler` and is intended for quick inspection, not as a replacement for a RAW developer.
- **8-bit sRGB output only.** Embedded ICC profiles are converted to sRGB. No HDR or wide-gamut display output.
- **View-only transforms.** Rotation and flipping do not modify the file on disk. There are no image editing tools.
- **Animation support.** Animated GIF, WebP, APNG (`.png`/`.apng`), and animated JPEG XL (`.jxl`) are supported; animated AVIF sequences are not.
- **Large images.** Images wider or taller than 16,384 px (or the GPU's `max_texture_dimension_2d` on older OpenGL drivers) are downscaled to fit texture limits.

## License

Licensed under the [GNU General Public License v3.0](LICENSE).

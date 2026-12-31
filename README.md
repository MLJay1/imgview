# imgview

[![CI](https://github.com/MLJay1/imgview/actions/workflows/ci.yml/badge.svg)](https://github.com/MLJay1/imgview/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/MLJay1/imgview)](https://github.com/MLJay1/imgview/releases)
[![License: GPL v3](https://img.shields.io/badge/license-GPLv3-blue.svg)](LICENSE)

A fast, lightweight image viewer and photo library for **Windows** and **Linux**, written in Rust. It opens JPEG, JXL, AVIF, HEIC, and camera RAW files right away, steps through folders without waiting, and helps you cull, tag, and organize photos. Ratings and tags are stored in the photos themselves, where other programs find them.

[Features](#features) · [Library](#folder-overview-and-library) · [Your files are safe](#your-files-are-safe) · [Install](#install) · [Controls](#basic-controls) · [Limitations](#limitations) · [Development](#development)

- **Windows backend:** Native Win32, Direct2D, Direct3D 11, and WIC fallback.
- **Linux backend:** `winit` (Wayland & X11) + `wgpu` (**Vulkan** primary, **OpenGL** automatic fallback) + `glyphon` text rendering + XDG Desktop Portal file dialogs.

## Features

### Formats

- Standard formats: JPEG, PNG/APNG, WebP, GIF, BMP, TIFF, ICO/CUR, TGA, QOI, PNM/PPM/PGM/PBM/PAM, Radiance HDR (`.hdr`), DDS (`.dds`), Farbfeld (`.ff`), and Adobe Photoshop (`.psd`/`.psb` merged composite)
- JPEG XL (`.jxl`) via `jxl-oxide`
- AVIF (`.avif`, with ICC profile and rotation/mirror transform support) out of the box on **both Windows and Linux** via pure-Rust `avif-parse` + `rav1d` + `yuv` (release builds enable `--features avif-asm` for AVX2/AVX-512 speed)
- HEIC/HEIF (`.heic`, `.heif`, `.hif`) out of the box on **both Windows and Linux** via pure-Rust `heic-rs`
- JPEG XR (`.jxr`) via Windows Imaging Component (WIC) on Windows
- Camera RAW formats (CR2, CR3, CRW, NEF, NRW, ARW, SRF, SR2, DNG, RAF, ORF, ORI, RW2, RWL, PEF, SRW, 3FR, FFF, ERF, KDC, K25, DCR, MRW, MDC, IIQ, MEF, MOS, X3F, ARI): loads the embedded JPEG preview by default, with optional direct demosaicing (`D`)
- Animated GIF, WebP, APNG, and JPEG XL

### Culling and organizing

- Star ratings (1–5) and accept/reject flags (`XMP:Rating`, `MicrosoftPhoto:Rating`, `digiKam:PickLabel`)
- Tags (`T`), nested if you like (`Places/Austria`), and color labels, stored in the images in the fields that Windows Explorer, digiKam, Lightroom, and darktable read (`dc:subject`, `lr:hierarchicalSubject`, `digiKam:TagsList`, `MicrosoftPhoto:LastKeywordXMP`, `xmp:Label`). Find them with `#tag` in the search or under *Browse*
- Folder overview (`G`): the folder of the current image as a grid of thumbnails, with the same filters, search, and sorting. Select many images to rate, flag, tag, rename, export, move, copy, or delete them together
- Library (`Ctrl+L`): the same grid for all the folders you add to it and everything below them. *Browse* (`Ctrl+B`) narrows it down to tags, dates, cameras, lenses, ISO, aperture, shutter speed, and focal length
- Albums that collect photos from any folder without moving or copying them, and saved searches
- Light table (`C`): two to four images side by side that zoom and move together, to pick the sharpest one
- Combine RAW+JPEG pairs into one image (from the `☰` menu), so that ratings and file operations apply to both files
- Stack bursts in the library (from the `☰` menu): one image for a series of photos that were taken right after each other and look alike
- Videos next to the photos in the library (and in the folder overview, if you like), with thumbnail and length; they open in your video player
- Batch rename (`F2`) by capture date, camera, or number with a preview; undo with `Ctrl+Z`
- Find identical files and similar images (from the `☰` or context menu)
- Import from a memory card (from the `☰` menu or sidebar) into dated folders, without the photos you already have
- Export (`Ctrl+E`) as JPEG or PNG, in a smaller size if wanted, with custom filename templates (`{Orig}`, `{YYYY}`, `{Seq:04}`, `{Camera}`, `{Folder}`, …) and camera data and tags but without the GPS position

### Viewing and settings

- Gallery thumbnail strip with rating/flag filtering, EXIF + histogram overlay (`I`), and basic slideshow
- Sort by name, date taken, date modified, size, or rating, in either direction, with date headings in the grids
- Images edited or replaced by another program refresh on their own
- Per-user file association registration (no admin / `sudo` required)
- Dark, black, gray, and light themes, or one that matches the background; 13 backgrounds and 9 accents, or your own colors
- Settings (`Ctrl+,`) for shortcuts, toolbar buttons, context menu entries, title bar fields, file names below thumbnails, the view to start with, and more, stored in:
  - Windows: `%APPDATA%\imgview\config.json`
  - Linux: `$XDG_CONFIG_HOME/imgview/config.json` (default `~/.config/imgview/config.json`)

### Folder overview and library

Both have a button in the toolbar, next to each other: the overview shows the folder of the current image, the library everything you added to it. Clicking the button of the open one returns to the image. If you only need one of them, hide the other under *Settings → General*; its shortcut then opens the one that is left. There you can also choose to start with the overview (of the folder you had open last) or the library instead of an image.

To set up the library, press `Ctrl+L` or start imgview with `--library`, then add your photo folders in the sidebar. The files stay where they are, and ratings, labels, and tags are always stored in the images (or their XMP sidecars), never only in the library. To remove a folder or just one of its subfolders, point at it and click the ✕, or right-click it; its files aren't touched, and *Undo* in the message (or `Ctrl+Z`) brings it back. Whether the ✕ is always shown, only when you point at the folder, or never, is up to you (*Settings → General*). Adding a folder whose parent is in the library already doesn't list it twice: if you had removed it, it comes back in its place, otherwise it is selected. Subfolders without photos are listed as well, so you can see folders you have prepared; they are left out while *Browse* narrows the library down. To see everything except some folders, right-click them and choose *Exclude*: they stay in the sidebar, and the bar above the photos says *Not in …* until you click it there. A double-click expands or collapses a folder, and *All photos* shows everything again. A right-click on a folder shows it in the file manager or copies its path, creates a folder in it, renames, moves, or copies it, or puts it into the Recycle Bin; albums, saved searches, and removed subfolders follow it. Names and paths that are too long are shortened with `…`; *Settings → General* has a choice between the middle, the start, the end, or a little of each folder, and pointing at one shows all of it. If another program has changed a photo since the library last looked at it, moving or deleting it is refused until you have seen the current version.

`Esc` goes one step back: from an image to the view you opened it in, or from a view to the image you came from. *Settings → General* has other choices.

If you rename or move a folder inside the library with another program, imgview notices, even if it wasn't running: albums, saved searches, and the subfolders you removed follow it. It recognizes the folder by the names, sizes, and dates of its photos; if it isn't clear where they went, nothing is changed. If one of the folders you added yourself is somewhere else now, or on a drive with another letter, it is shown as *not available*: right-click it and choose *Locate Folder…*.

### Finding photos

The sidebar says *where* the photos are, everything else is chosen above them. *Browse* in the toolbar lists all tags, color labels, dates, and camera data (model, lens, ISO, aperture, shutter speed, and focal length) with the number of photos. Choose as many as you like: several tags add up, and a date or lens narrows them down further. The focal length is the one written on the lens, not the 35 mm equivalent. If a folder or album is chosen, *Browse* only lists what is in it and says so in its title. In a folder overview, it only has the tags and labels of that folder. The bar above the photos always shows the folder and what they are narrowed down to, including the stars, flags, labels, and file types from the filter menu. Click an entry there to take it back, or *Clear all*.

To see everything *but* something, point at it in *Browse* and click *not*, or hold `Alt` and click it. The same works for stars, flags, labels, and file types in the filter menu, and for the folders of the sidebar. What is excluded is crossed out, the bar above the photos says *Not …* in red, and another click takes it back. An exclusion always wins: *Berlin* and *not Family* leaves out a photo with both tags, and *2025* and *not August* shows the rest of that year. Files that can't be read are left out as well, because nobody knows whether they fit; *Browse* says how many. *Settings → Shortcuts* has other clicks instead of `Alt`+click, such as the middle mouse button, in case your desktop uses that one itself.

*Untagged* at the top of the tags shows photos without any. With two or more tags chosen, *Any of these* next to the heading switches to *All of these*. In the search field, a `-` before a word or `#tag` leaves out what matches.

*Edit* next to the tags in *Browse* is for tidying them up: mark one to rename or delete it, or several to merge them into one. Tags below a marked one are included. This changes the photos themselves, in the library all photos that have the tag and not only the ones shown, so imgview first says how many files it will change and which ones it can't. You can keep working while it writes. Saved searches follow a new name. *Undo* in the message or `Ctrl+Z` takes it all back, until you close imgview.

While a grid is sorted by date, there is a heading for every day. *Settings → Thumbnails* changes that to every month or none. Photos without a date taken count by their file date.

### Importing from a memory card

To import photos from a memory card, choose *Import from Memory Card…* in the `☰` menu or click *Import…* at the bottom of the sidebar. imgview finds cards by their `DCIM` folder; you can also choose any other folder. The photos are copied into subfolders named by the capture date, `2026/2026-05-01` unless you change the pattern: the ▾ next to it has a list of common ones, and the one you used last is kept for the next import. RAW, JPEG, and XMP files of a picture stay together. Photos the library already has are left out, even if they were renamed or rated since; this is decided by what is in the files, not by their names. Every copy is read back and compared before it counts as imported, nothing in the library is replaced, and the card is only read, never changed. If something couldn't be imported, a list tells you what. Videos are imported as well, wherever the camera keeps them on the card, unless you have turned videos off in the settings; then imgview tells you how many are left on the card. Photos you have deleted from the library count as new. Phones that Windows shows without a drive letter can't be read.

### Bursts

Bursts can be shown as one image: turn on *Stack Bursts* in the main menu. Photos are stacked if the same camera took them within a second of each other *and* they look alike; in doubt they stay apart. The mark on the stack shows how many photos it has. Click it (or choose *Show All Photos of the Burst* in the context menu) to see all of them, and again to close the stack, which then shows the one you rated best. Ratings, labels, and tags only go to the photo that is shown. Moving, copying, exporting, renaming, and deleting include the whole closed stack, and deleting asks first. A stack never contains photos that the current filter leaves out. Exposure brackets look like bursts and are stacked as well.

### Videos

Videos are listed in the library, with their length; *Settings → General → Videos* also shows them in the folder overview, or hides them everywhere. A double-click or `Enter` opens them in your video player. You can move, copy, rename, and delete them, sort them by date, and put them into albums like photos. imgview never writes to a video: ratings, labels, and tags go into a sidecar such as `CLIP.MP4.xmp`, which has to be turned on in the settings. Stepping through images skips videos. The thumbnails come from the system; on Linux, only videos that your file manager has already made a thumbnail for have one.

### Albums and saved searches

Below the folders, the sidebar has your albums and saved searches. *Add to Album…* in the context menu (or dragging onto an album) puts the current image or the selection into an album, or takes it out again; type a new name to create one. An album is only a list: the photos stay in their folders, which don't have to be part of the library, and deleting an album keeps them. Renaming or moving photos in imgview keeps them in their albums. They also follow folders that are renamed or moved inside the library. Other photos that another program has moved, or that are on a drive that isn't connected, are counted as *not found* until they are back or you right-click the album to forget them. Pressing `Del` in an album asks whether to remove the photo from the album or to delete the file. The **+** next to *Saved searches* stores the current folder or album with everything it is narrowed down to; opening it later shows what matches then.

Albums and saved searches can't be created again from the photos. They are stored in `albums.json` next to the settings and are included when you export settings (*Settings → Backup & reset → Export…*). Importing a backup adds its albums and saved searches to what you already have instead of replacing them.

### Cache

To open quickly, the library keeps an index and thumbnails of images that are slow to decode (up to 512 MB) in `%LOCALAPPDATA%\imgview` on Windows and `$XDG_CACHE_HOME/imgview` (default `~/.cache/imgview`) on Linux. Both can be deleted at any time and are created again. Viewing single images never uses them.

## Your files are safe

- **Metadata.** A rating or tag is written to a copy, the copy is checked, and only then does it take the place of the original. Everything else in the file stays as it was. If a file is locked, or its metadata has a structure imgview doesn't know, it is left alone and you are told.
- **Rotations** are stored without touching the pixels: only the note that says which side is up changes (EXIF orientation), and the result is compared with the original before it is saved.
- **RAW files and videos** are never written to. Their ratings and tags go into XMP sidecars.
- **Moving, copying, renaming, importing.** Nothing is ever replaced because of a name clash. RAW, JPEG, and XMP files of a picture stay together. When moving to another drive, the copy is compared with the original before the original is removed. *Undo* in the message after a move, or `Ctrl+Z` while nothing else has been edited, puts everything back where it was.
- **Deleting** goes to the Recycle Bin or trash, and imgview asks first for more than one image. If a drive has no Recycle Bin, it asks before anything is deleted for good.
- **Other programs.** The library refuses to move or delete a photo that has changed since you last saw it.

As with any program that handles your photos: keep backups.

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

On Windows, run `.\scripts\install.ps1` to build and install to `%LOCALAPPDATA%\imgview\imgview.exe` and register associations. It uses a build setting that opens photos 0–3% slower but rebuilds in seconds after a change instead of minutes; add `-Release` for the full optimization of the published version. On Linux, run `./scripts/install.sh` after `cargo build --release` to install to `~/.local/bin/imgview` and register the `.desktop` entry.

## Basic Controls

All shortcuts can be changed or assigned in Settings (`Ctrl+,`). Right-click for a menu; *Settings → Toolbar & menus* decides what is in it. Actions without a default key are in the toolbar, context menu, or `☰` menu.

| Action | Default |
| --- | --- |
| Next / Previous image | `Right` / `Left`, or the mouse's forward / back buttons |
| Skip 10 images | `PageDown` / `PageUp` |
| Next / Previous library folder (or Settings category) | `Ctrl+Tab` / `Ctrl+Shift+Tab` |
| Fit to window / 100% zoom | `F` / `Z` (or `Ctrl+0`) |
| Zoom in / out | Mouse wheel, `+` / `-` |
| Rotate left / right | `Q` / `E` |
| Save rotated and flipped images | `Ctrl+S` |
| Rate 1–5 stars (press the same star again to clear) | `1`–`5` (number row or numpad) |
| Accept / Reject flag | `A` / `R` |
| Temporarily show hidden rejected photos | `Shift+R` |
| Edit tags and label | `T` |
| Red / Yellow / Green / Blue label | `6` / `7` / `8` / `9` |
| Undo the last rating, label, tag, change of tags in *Browse*, rename, or move | `Ctrl+Z` |
| Toggle RAW direct demosaic | `D` |
| Toggle folder overview / library | `G` / `Ctrl+L` |
| Toggle gallery strip / search | `Shift+G` / `Ctrl+F` |
| Toggle folders / properties panel / hide or show panels | `Ctrl+Shift+L` / `Ctrl+P` / `Tab` |
| One step back | `Esc` |
| Browse tags, dates, and cameras (dockable side panel in grids) | `Ctrl+B` |
| Exclude a tag, date, filter, or folder | `Alt`+click |
| Compare side by side (the selection, or this and the next image) | `C` |
| In the comparison: other image / next frame / close | `Left`, `Right` / `Tab` or click / `Esc` |
| Select in the overview / library | Click, drag a selection box from empty space, `Ctrl`/`Shift`+click or drag, `Space`, `Ctrl+A` for all shown images |
| Move or copy the selection to a folder of the library | Drag it onto the folder in the sidebar; hold `Ctrl` to copy |
| Reveal in file manager | `L` |
| Move image or selection to a folder | `M` |
| Rename / Export image or selection | `F2` / `Ctrl+E` |
| Toggle EXIF & histogram HUD | `I` |
| Fullscreen | `F11` (or double-click) |
| Show or hide the toolbar (for a single image in fullscreen, it starts hidden) | `Shift+T` |
| Move to Recycle Bin / Trash (asks first for several images, or if the drive has no Recycle Bin) | `Delete` |
| Settings | `Ctrl+,` |
| Flip, clear stars, purple label, sort, filter, albums, pairs, bursts, import, duplicates, slideshow, checkerboard, always on top | — *(in menus / toolbar; bindable in Settings)* |

## Limitations

- **Unsigned Windows binary.** Windows SmartScreen will show a warning on downloaded builds.
- **JPEG XR (`.jxr`) is Windows-only** (decoded via WIC).
- **Linux clipboard & window position on Wayland.** Wayland compositors restrict apps from positioning windows globally and drop clipboard contents when the owning app exits (unless a clipboard manager is running).
- **Linux file dialogs** use XDG Desktop Portal over D-Bus (provided by `xdg-desktop-portal-gtk`, `xdg-desktop-portal-gnome`, or `xdg-desktop-portal-kde`).
- **Embedded metadata writes are limited to JPEG, PNG, WebP, and JXL.** Rating, flagging, labeling, or tagging RAW, AVIF, HEIC, and other formats requires enabling XMP sidecar files in Settings (disabled by default).
- **Basic RAW demosaicing.** RAW files open their embedded JPEG preview by default. Direct demosaicing (`D`) uses `rawler` and is intended for quick inspection, not as a replacement for a RAW developer.
- **8-bit sRGB output only.** Embedded ICC profiles are converted to sRGB. No HDR or wide-gamut display output.
- **Rotations can only be saved in JPEG, PNG, and WebP files.** Until you press `Ctrl+S`, a rotation only exists on the screen, which the `*` in the title shows; imgview asks before closing (*Settings → Ratings & files*). Other formats turn on the screen only. In a RAW+JPEG pair, only the file that is shown is turned. There are no other editing tools.
- **RAW export** uses the embedded JPEG preview unless direct demosaicing is on for that image.
- **Animated AVIF** sequences don't play.
- **Videos** open in your video player; imgview doesn't play them itself.
- **Less tested on Linux.** Development happens on Windows. The Linux version is built and tested automatically, but has seen far less real use, so [reports](https://github.com/MLJay1/imgview/issues) are welcome.
- **Large images.** Images wider or taller than 16,384 px (or the GPU's `max_texture_dimension_2d` on older OpenGL drivers) are downscaled to fit texture limits.

## Development

Logic, layout, and metadata handling are shared in `src/core`; `src/platform/windows` and `src/platform/linux` only draw and talk to the system. [AGENTS.md](AGENTS.md) has the rules for changes, for people as well as for AI tools.

```bash
cargo check --all-targets --locked
cargo test --locked
```

## License

Licensed under the [GNU General Public License v3.0](LICENSE).

# AGENTS.md — Engineering Guidelines for `imgview`

## 1. Speed & Snappiness Are Always Top Priority
`imgview` exists to feel instantaneous. Every change must protect the two core hot paths:
- **Standard double-click open (cold launch → first rendered frame):**
  - Never add blocking I/O, database opens, directory walks, thread-pool spin-ups, or heavy allocations before the initial image decodes and presents.
  - Keep `start_early_decode` running immediately at the start of `main()` in parallel with window/GPU initialization.
  - Any optional or heavyweight feature (folder overview, future catalogue/library index, histogram readback, search/filter metadata scans, settings modal) **must be lazily initialized only when opened/invoked** and dropped or kept idle when not in use.
- **Scrubbing a folder (Prev/Next navigation & rapid key repeat):**
  - Frame-to-frame navigation must stay in the low single-digit millisecond range.
  - Do not allocate per-frame heap buffers unnecessarily, do not run synchronous disk/metadata reads on the UI thread during scrubbing, and keep idle CPU usage at 0%.
  - Measure or reason carefully about startup time, scrubbing latency, RAM/VRAM budgets, and background thread count whenever adding new features.

## 2. Do Not Write Unnecessary Duplicate Code
`imgview` ships on both Windows (`src/platform/windows/`) and Linux (`src/platform/linux/`). Do **not** maintain two parallel copies of the same business logic, state transitions, or UI definitions:
- **Put shared logic in `src/core/` first:**
  - `src/core/app.rs` (`AppCore`, `OverviewCore`): shared viewer state, camera transitions, per-folder cache resets, metadata/rating edits & undo, `MetadataEvent` handling, external file-change processing, file-op removal bookkeeping, keybind conflict resolution, and settings mutations.
  - `src/core/ui.rs`: shared UI layouts, hit-testing, toolbar/gallery/filter/sort/settings geometry, tooltips, and menu entry builders (`build_*_menu_entries`).
  - `src/core/folder.rs`, `src/core/metadata.rs`, `src/core/overview.rs`, `src/core/cache.rs`, `src/core/decode.rs`, `src/core/thumbnails.rs`: all format decoding, caching, filtering, sorting, metadata reading/writing, and batch transfer rules.
- **Keep platform backends thin:** `src/platform/windows/` and `src/platform/linux/` should only contain OS-specific windowing, native dialogs, shell integration, clipboard, file watchers, and GPU drawing (`D2DRenderer` / `WgpuRenderer`).
- Whenever you fix a bug or add a feature in a window handler or menu, check whether it belongs in `AppCore` or `core::ui` so both platforms stay in lockstep automatically.

## 3. Non-Destructive Data Safety
Photos are irreplaceable user data:
- **Atomic metadata writes only:** Never modify an image or `.xmp` sidecar in place without writing to a temporary file, verifying image payload integrity and unchanged external mtime/size, preserving NTFS streams/attributes/timestamps when configured, and replacing atomically.
- **Never destroy unknown metadata:** If an XMP packet or file structure is unrecognized, or a file is locked/unreadable, refuse the write safely rather than guessing defaults or overwriting.
- **Safe file operations:** Never silently overwrite on name conflicts (auto-rename while keeping RAW+JPEG+XMP groups together), verify cross-drive copies before removing originals, never silently permanently delete when a drive lacks a Recycle Bin/Trash, and drain pending rating writes before moving/copying/closing.

## 4. Verification Before Finishing
Always verify **both** targets compile with zero errors and zero warnings, and run the test suite:
- Windows check: `cargo check --all-targets --locked`
- Linux cross-check: `cargo check --target x86_64-unknown-linux-gnu --all-targets --locked`
- Tests: `cargo test --locked` (on Windows, ensure MSVC `vcvars64.bat` is loaded if `link.exe` is not on `PATH`).

## 5. Local Planning Notes
- If `CATALOG_PLAN.local.md` is present in the repository root (gitignored, local-only), consult it for the agreed architectural plan before implementing photography catalogue, library indexing, or image tagging features. Do not commit `*.local.md` files.

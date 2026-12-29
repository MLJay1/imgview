# imgview

Rust image viewer. Shared code in `src/core`, thin backends in `src/platform/{windows,linux}`.

## Speed: the reason this app exists
- Before the first image is shown: no added disk access, threads or large allocations.
  Create optional features when they are opened.
- Stepping through images: no disk access on the UI thread. It takes about 2 ms; keep it there.
- Idle means 0% CPU: no polling.

## One implementation
- Logic, layout and hit-testing go in `core`; backends only do OS calls and drawing.
  Two copies drift apart.
- Describe new panels as shapes (`core/paint.rs`), so both renderers draw them.

## Photos can't be replaced
- Write metadata to a temp file, verify it, then swap it in. If a file is locked or its
  metadata isn't understood, refuse.
- Never overwrite on a name clash. Keep RAW, JPEG and XMP together. Verify copies before
  deleting originals. Never delete permanently without asking.
- Start every move and delete through `start_file_op`: it waits for unsaved ratings
  and checks for files changed by other programs.
- Identify files by full path, not name. Cameras reuse names, and the library shows
  many folders.
- Several windows can be open. When saving settings, don't undo another window's
  library folders.

## Checks: the cheapest that can fail
- While working: `cargo check` and the tests of the module (`cargo test --locked core::library`).
- Once at the end, if code changed: `cargo check --all-targets --locked`, the same with
  `--target x86_64-unknown-linux-gnu`, and `cargo test --locked`. No warnings.
- Docs or text only: no checks.
- Release build and real app: once, at the end, only for changes to startup, windows, input
  or file operations that tests can't cover.
- Speed comparison: only if startup, stepping, decoding or drawing changed.
- Screenshots: only for visual changes, one per changed screen.
- Bug fixes and data-safety code get a test. Don't test trivial code, and don't repeat a
  check that passed if nothing changed since.
- Never open windows, take focus, or use the clipboard or Recycle Bin on the user's
  desktop. Use tests or a hidden desktop.
- Say what wasn't tested. Linux is only compiled here, never run.

## Changing this file
- Add a rule only if it prevents a mistake that happened or saves measurable time.
  Give the reason, and delete rules that no longer apply.

Library or tagging work: read `CATALOG_PLAN.local.md` first, if present.

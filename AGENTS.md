# imgview

Rust image viewer. Shared code in `src/core`, thin backends in `src/platform/{windows,linux}`.
Plans, and reasons behind finished work: `PLAN.local.md`, if present. Read the parts your task touches.

## Speed: the reason this app exists
- Before the first image is shown: no added disk access, threads or large allocations.
- Stepping through images takes about 2 ms: no disk access on the UI thread.
- Idle means 0% CPU: no polling.

## One implementation, because two copies drift apart
- Logic, layout and hit-testing go in `core`; backends only do OS calls and drawing.
- Describe panels as shapes (`core/paint.rs`), so both renderers draw them.

## Photos can't be replaced
- Write metadata to a temp file, verify it, then swap it in. If a file is locked or its
  metadata isn't understood, refuse.
- Never overwrite on a name clash. Keep RAW, JPEG and XMP together. Verify copies before
  deleting originals. Never delete permanently without asking.
- Start every move and delete through `start_file_op`: it waits for unsaved ratings
  and checks for files changed by other programs.
- Identify files by full path: cameras reuse names, and the library shows many folders.
- Several windows can be open: saving settings must not undo another window's changes.

## Checks
- While working: `cargo check -q`, nothing else.
- Once, when everything asked for is done, both at the same time: `cargo test -q --locked` and
  `cargo check -q --all-targets --locked --target x86_64-unknown-linux-gnu`. No warnings.
  Together they compile all code, so no other check is needed. Repeat only what failed.
- Docs or text only: no checks.
- No release build (over 2 minutes), app run, screenshot or speed measurement, unless the user
  asks or a mistake that tests can't show would lose photos or slow down startup or stepping.
  Then one run at the end. Otherwise say what the user should try.
- Bug fixes and data-safety code get a test, if possible inside an existing one. Nothing else
  needs one.
- Never open windows, take focus, or use the clipboard or Recycle Bin on the user's desktop:
  it interrupts their work. If the app has to run, use a hidden desktop, without the `L` key,
  which reaches their file manager even from there.
- Say what wasn't tested. Linux is only compiled here, never run.

## Plan and workspace
- Keep `PLAN.local.md` current when work finishes: remove completed plans, update the order,
  add non-obvious reasons to the reference, and list what wasn't tried in the running app.
  Stale plans cause duplicate or conflicting work across sessions.
- Keep the workspace tidy: delete temporary scripts, test outputs, and stray notes before
  finishing, and never commit `*.local.md`.

## Commits
- Commit finished work to `main` without asking, one topic per commit. No branches: one person
  works here. Other sessions may be working too, so leave out changes you didn't make.
- Push and publish versions only when asked. `v1.2.3-beta.1` becomes a pre-release,
  `v1.2.3` the version recommended to everyone.

## Changing this file
Every agent reads it every time. A rule needs a reason and must prevent a mistake that happened
or save measurable time. Delete those that don't.

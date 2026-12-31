//! Dragging the selected images onto a folder or album of the sidebar. A drop starts the same file
//! operation as the dialog, so RAW, JPEG and XMP files stay together and nothing is overwritten.

use crate::core::app::AppCore;
use crate::core::config::PanelId;
use crate::core::fit::{fit, text_width};
use crate::core::overview::{plural, FileOp, FileOpKind};
use crate::core::paint::{Ink, Panel, TextStyle};
use crate::core::popup::PopupOutcome;
use crate::core::ui::{format_file_size, DipRect};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

/// How often `drag_tick` wants to be called while images are being dragged.
pub const TICK: Duration = Duration::from_millis(50);
/// The mouse may move this far during a click.
const CLICK_RANGE: f32 = 6.0;
/// A closed folder opens after resting on it for this long.
const OPEN_AFTER: Duration = Duration::from_millis(700);
const MAX_TEXT_W: f32 = 300.0;

/// The left button is down on an image of the grid.
#[derive(Debug)]
pub struct PhotoDrag {
    from: (f32, f32),
    at: (f32, f32),
    path: PathBuf,
    /// The image was selected already, so the click only counts if nothing is dragged. `true`:
    /// with Ctrl.
    click: Option<bool>,
    cargo: Option<Cargo>,
}

#[derive(Debug)]
struct Cargo {
    op: FileOp,
    size: Arc<OnceLock<Size>>,
    size_shown: bool,
    copy: bool,
    resting: Option<(PathBuf, Instant)>,
}

#[derive(Debug)]
struct Size {
    bytes: u64,
    sidecars: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DropTarget {
    Folder(PathBuf),
    /// On a drive that isn't connected.
    Offline(PathBuf),
    Album(String),
}

#[derive(Debug, PartialEq, Eq)]
pub enum DragStep {
    /// It may still be a click.
    Nothing,
    /// Pass the selected files to `start_drag`, or call `cancel_drag`.
    Begin,
    Redraw,
}

/// Reads the size of everything that goes along. Not on the thread of the window: there may be
/// thousands of files, or a slow drive.
fn measure(op: &FileOp) -> Size {
    let sidecars = op.sidecars();
    let files = op.paths.iter().chain(&sidecars);
    let bytes = files.filter_map(|p| std::fs::metadata(p).ok()).map(|m| m.len()).sum();
    Size { bytes, sidecars: sidecars.len() }
}

fn name_of(folder: &Path) -> String {
    folder.file_name().unwrap_or(folder.as_os_str()).to_string_lossy().into_owned()
}

impl AppCore {
    /// The left button went down on an image. `on_check`: on its check mark.
    pub fn press_image(&mut self, index: usize, on_check: bool, ctrl: bool, shift: bool, at: (f32, f32)) {
        self.drag = None;
        let items = &self.folder_index.items;
        let (Some(ov), Some(path)) = (self.overview.as_mut(), items.get(index)) else { return };
        let waits = ov.ui.is_selected(path) && !on_check && !shift;
        if !waits {
            ov.ui.click(items, index, ctrl || on_check, shift);
        }
        if !on_check {
            let (path, click) = (path.clone(), waits.then_some(ctrl));
            self.drag = Some(PhotoDrag { from: at, at, path, click, cargo: None });
        }
    }

    /// Whether images are being dragged, and not only clicked.
    pub fn is_dragging_images(&self) -> bool {
        self.drag.as_ref().is_some_and(|d| d.cargo.is_some())
    }

    pub fn drag_moved(&mut self, client_w_dip: f32, client_h_dip: f32, at: (f32, f32)) -> DragStep {
        let has_targets = self.panel_rect(PanelId::Folders, client_w_dip, client_h_dip).is_some();
        let Some(drag) = &mut self.drag else { return DragStep::Nothing };
        drag.at = at;
        if drag.cargo.is_some() {
            return DragStep::Redraw;
        }
        let far = (at.0 - drag.from.0).hypot(at.1 - drag.from.1) > CLICK_RANGE;
        if far && has_targets { DragStep::Begin } else { DragStep::Nothing }
    }

    pub fn start_drag(&mut self, paths: Vec<PathBuf>) {
        let op = self.file_op(FileOpKind::Move(PathBuf::new()), paths);
        let size = Arc::new(OnceLock::new());
        let (measured, result) = (op.clone(), Arc::clone(&size));
        std::thread::spawn(move || result.set(measure(&measured)));
        if let Some(library) = &mut self.library {
            library.forget_hover();
        }
        if let Some(ov) = &mut self.overview {
            ov.ui.hovered = None;
        }
        if let Some(drag) = &mut self.drag {
            drag.click = None;
            drag.cargo = Some(Cargo { op, size, size_shown: false, copy: false, resting: None });
        }
    }

    /// `true` if there was anything to cancel.
    pub fn cancel_drag(&mut self) -> bool {
        self.drag.take().is_some()
    }

    /// Call every `TICK` while images are being dragged; `true` to redraw. `copy`: Ctrl is down.
    pub fn drag_tick(&mut self, client_w_dip: f32, client_h_dip: f32, copy: bool) -> bool {
        let Some(at) = self.drag.as_ref().filter(|d| d.cargo.is_some()).map(|d| d.at) else {
            return false;
        };
        if self.panel_rect(PanelId::Folders, client_w_dip, client_h_dip).is_none() {
            return self.cancel_drag();
        }
        let mut changed = self.scroll_sidebar_at_edge(client_w_dip, client_h_dip, at);
        let closed = match self.drop_target(client_w_dip, client_h_dip) {
            Some((_, DropTarget::Folder(folder))) => Some(folder).filter(|f| self.is_closed_folder(f)),
            _ => None,
        };
        let Some(cargo) = self.drag.as_mut().and_then(|d| d.cargo.as_mut()) else { return changed };
        changed |= std::mem::replace(&mut cargo.copy, copy) != copy;
        changed |= !cargo.size_shown && cargo.size.get().is_some();
        cargo.size_shown = cargo.size.get().is_some();
        if cargo.resting.as_ref().map(|(folder, _)| folder) != closed.as_ref() {
            cargo.resting = closed.map(|folder| (folder, Instant::now()));
        }
        if let Some((folder, _)) = cargo.resting.take_if(|(_, since)| since.elapsed() >= OPEN_AFTER) {
            self.open_folder_in_sidebar(folder);
            changed = true;
        }
        changed
    }

    /// Row of the sidebar the images would be dropped on.
    pub(crate) fn drop_target(&self, client_w_dip: f32, client_h_dip: f32) -> Option<(usize, DropTarget)> {
        let drag = self.drag.as_ref().filter(|d| d.cargo.is_some())?;
        self.drop_target_at(client_w_dip, client_h_dip, drag.at)
    }

    /// The left button was released. `copy`: Ctrl is down.
    #[must_use]
    pub fn drop_images(&mut self, client_w_dip: f32, client_h_dip: f32, copy: bool) -> PopupOutcome {
        let target = self.drop_target(client_w_dip, client_h_dip);
        let Some(drag) = self.drag.take() else { return PopupOutcome::Redraw };
        let Some(Cargo { mut op, .. }) = drag.cargo else {
            let items = &self.folder_index.items;
            if let (Some(ctrl), Some(ov)) = (drag.click, self.overview.as_mut())
                && let Some(index) = items.iter().position(|p| *p == drag.path)
            {
                ov.ui.click(items, index, ctrl, false);
            }
            self.sync_properties();
            return PopupOutcome::Redraw;
        };
        match target {
            Some((_, DropTarget::Folder(folder))) => {
                if copy {
                    op.kind = FileOpKind::Copy(PathBuf::new());
                }
                match self.with_destination(op, folder) {
                    Ok(op) => PopupOutcome::FileOp(op),
                    Err(message) => PopupOutcome::Toast(message.into()),
                }
            }
            Some((_, DropTarget::Album(album))) => {
                let added = self.albums.add(&album, &op.paths);
                self.albums_changed();
                PopupOutcome::Toast(match added {
                    Ok(n) => format!("Added {} to {album}", plural(n)),
                    Err(error) => error,
                })
            }
            Some((_, DropTarget::Offline(folder))) => {
                PopupOutcome::Toast(format!("{} is not available", name_of(&folder)))
            }
            None => PopupOutcome::Redraw,
        }
    }

    /// What is being dragged and what dropping it does, next to the mouse.
    pub(crate) fn drag_panel(&self, client_w_dip: f32, client_h_dip: f32) -> Option<Panel> {
        const H: f32 = 48.0;
        let drag = self.drag.as_ref()?;
        let cargo = drag.cargo.as_ref()?;
        let target = self.drop_target(client_w_dip, client_h_dip).map(|(_, target)| target);
        let is_there = |folder: &Path| cargo.op.paths.iter().all(|p| p.parent() == Some(folder));
        let (does, ink) = match &target {
            None => ("Drop on a folder (Ctrl: copy) or album".to_string(), Ink::Muted),
            Some(DropTarget::Offline(folder)) => (format!("{} is not available", name_of(folder)), Ink::Red),
            Some(DropTarget::Album(album)) => (format!("Add to album {album}"), Ink::Text),
            Some(DropTarget::Folder(folder)) if cargo.copy => (format!("Copy to {}", name_of(folder)), Ink::Text),
            Some(DropTarget::Folder(folder)) if is_there(folder) => {
                (format!("Already in {}", name_of(folder)), Ink::Muted)
            }
            Some(DropTarget::Folder(folder)) => (format!("Move to {}", name_of(folder)), Ink::Text),
        };
        let mut what = cargo.op.describe_files();
        if let Some(size) = cargo.size.get() {
            // Only files are moved or copied together with their sidecars.
            if size.sidecars > 0 && !matches!(target, Some(DropTarget::Album(_))) {
                what += &format!(" + {} XMP", size.sidecars);
            }
            what += &format!("  •  {}", format_file_size(size.bytes));
        }
        let does = fit(&does, TextStyle::Small, MAX_TEXT_W, self.config.long_names);
        let text_w = text_width(&what, TextStyle::Title).max(text_width(&does, TextStyle::Small));
        let w = text_w.min(MAX_TEXT_W) + 26.0;
        // Beside the pointer, or on its other side where there is no room.
        let (x, y) = drag.at;
        let left = if x + 16.0 + w <= client_w_dip { x + 16.0 } else { x - 8.0 - w };
        let top = if y + 18.0 + H <= client_h_dip { y + 18.0 } else { y - 8.0 - H };
        let card = DipRect::new(left.max(0.0), top.max(0.0), w, H);
        let mut p = Panel::new(card);
        let line = |top: f32, h: f32| DipRect::new(card.left + 12.0, card.top + top, w - 20.0, h);
        p.text(line(5.0, 20.0), what, TextStyle::Title, Ink::Text);
        p.text(line(25.0, 18.0), does, TextStyle::Small, ink);
        Some(p)
    }
}

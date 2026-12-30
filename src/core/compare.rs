//! The light table: two to four images side by side that zoom and move together, to pick the
//! sharpest one of a series. Ratings and tags go to the framed image. Images are only decoded and
//! kept while it is open.

use crate::core::app::AppCore;
use crate::core::cache::CacheKey;
use crate::core::canvas::{CanvasCamera, ImageView, ViewTransform, ViewportRect};
use crate::core::config::Action;
use crate::core::decode::{decode_file_with_mode, DecodeMode, DecodedImage};
use crate::core::metadata::{MetadataWorker, PICK_ACCEPTED, PICK_REJECTED};
use crate::core::overview::RatingEdit;
use crate::core::paint::{Ink, Panel, Shape, TextStyle};
use crate::core::popup::{TaskMessage, TaskSender};
use crate::core::ui::DipRect;
use crate::core::video::is_video;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub const MAX_COMPARED: usize = 4;
pub const LABEL_H: f32 = 26.0;
const GAP: f32 = 4.0;
const DECODERS: usize = 2;

/// Size of the window, and physical pixels per DIP.
#[derive(Debug, Clone, Copy)]
pub struct WindowSize {
    pub w_dip: f32,
    pub h_dip: f32,
    pub scale: f32,
}

#[derive(Debug)]
enum PaneImage {
    Loading,
    Ready {
        size: (u32, u32),
        orientation: ViewTransform,
        has_alpha: bool,
        /// Until the renderer has copied them to the graphics card.
        pixels: Option<Arc<DecodedImage>>,
    },
    Failed(String),
}

#[derive(Debug)]
struct Pane {
    path: PathBuf,
    image: PaneImage,
}

type Job = (PathBuf, DecodeMode);

/// Images waiting to be decoded, and the number of threads doing that.
#[derive(Debug, Default)]
struct Queue {
    jobs: VecDeque<Job>,
    threads: usize,
}

#[derive(Debug)]
pub struct CompareState {
    panes: Vec<Pane>,
    focus: usize,
    /// 1 shows the whole image. The same for all images, whatever their size.
    zoom: f64,
    /// What is in the middle of each pane, as a fraction of the image; 0 is its centre.
    center: (f64, f64),
    pub dragging: bool,
    queue: Arc<Mutex<Queue>>,
    /// The images were freed because the window is hidden.
    unloaded: bool,
}

impl Drop for CompareState {
    fn drop(&mut self) {
        self.queue.lock().unwrap_or_else(|e| e.into_inner()).jobs.clear();
    }
}

/// What the window has to do after input.
#[derive(Debug, PartialEq, Eq)]
pub enum CompareOutcome {
    Nothing,
    Redraw,
    /// Redraw now, and in full quality once the movement ends.
    Moved,
    /// The light table is gone; show what was there before.
    Closed,
    /// Do what this action always does; edits go to the framed image.
    Normal,
}

/// One image for the renderer to draw.
pub struct PaneFrame<'a> {
    pub path: &'a Path,
    pub view: ImageView,
    /// Set once per image, for the renderer to keep.
    pub pixels: Option<&'a DecodedImage>,
}

/// Where the panes are, label included.
fn layout(count: usize, size: WindowSize) -> Vec<DipRect> {
    let wide = size.w_dip >= size.h_dip;
    let columns = match count {
        4 => 2,
        n if wide => n,
        _ => 1,
    };
    let rows = count.div_ceil(columns.max(1));
    let w = (size.w_dip - GAP * (columns as f32 - 1.0)) / columns as f32;
    let h = (size.h_dip - GAP * (rows as f32 - 1.0)) / rows as f32;
    (0..count)
        .map(|i| {
            let (col, row) = ((i % columns) as f32, (i / columns) as f32);
            DipRect::new(col * (w + GAP), row * (h + GAP), w.max(1.0), h.max(1.0))
        })
        .collect()
}

/// The part of a pane that shows the image, in physical pixels.
fn image_area(pane: DipRect, scale: f32) -> ViewportRect {
    ViewportRect {
        x: (pane.left * scale).round(),
        y: (pane.top * scale).round(),
        width: (pane.width() * scale).round().max(1.0),
        height: ((pane.height() - LABEL_H) * scale).round().max(1.0),
    }
}

impl CompareState {
    pub fn focused_path(&self) -> &Path {
        &self.panes[self.focus].path
    }

    pub fn count(&self) -> usize {
        self.panes.len()
    }

    pub fn focus_next(&mut self) {
        self.focus = (self.focus + 1) % self.panes.len();
    }

    /// Call after drawing: the renderer has its own copy now.
    pub fn release_pixels(&mut self) {
        for pane in &mut self.panes {
            if let PaneImage::Ready { pixels, .. } = &mut pane.image {
                *pixels = None;
            }
        }
    }

    fn camera(&self, (w, h): (u32, u32), area: ViewportRect) -> CanvasCamera {
        CanvasCamera {
            center_x: self.center.0 * f64::from(w),
            center_y: self.center.1 * f64::from(h),
            zoom: CanvasCamera::fit_zoom(w, h, area) * self.zoom,
            fit_mode: false,
        }
    }

    /// Takes over a camera that was moved in a pane showing an image of this size.
    fn follow(&mut self, camera: &CanvasCamera, (w, h): (u32, u32), area: ViewportRect) {
        let fit = CanvasCamera::fit_zoom(w, h, area);
        self.zoom = (camera.zoom / fit).max((1.0 / fit).min(1.0));
        let part = |center: f64, size: u32| (center / f64::from(size.max(1))).clamp(-0.5, 0.5);
        self.center = if self.zoom <= 1.0 {
            (0.0, 0.0)
        } else {
            (part(camera.center_x, w), part(camera.center_y, h))
        };
    }
}

impl AppCore {
    /// Whether something else is drawn in place of the current image.
    pub fn is_image_covered(&self) -> bool {
        self.overview.is_some() || self.compare.is_some()
    }

    /// Whether edits go to the selection in the overview instead of a single image.
    pub fn edits_selection(&self) -> bool {
        self.overview.is_some() && self.compare.is_none()
    }

    /// The single image that edits go to.
    pub fn edited_path(&self) -> Option<PathBuf> {
        match &self.compare {
            Some(compare) => Some(compare.focused_path().to_path_buf()),
            None => self.current_path.clone(),
        }
    }

    /// Opens the light table with the images selected in the overview, or the current and the
    /// next one.
    pub fn open_compare(&mut self, meta_worker: &MetadataWorker) -> Result<(), &'static str> {
        let selected = self
            .overview
            .as_ref()
            .map(|ov| ov.ui.selected_paths(&self.folder_index.items))
            .unwrap_or_default();
        if selected.iter().any(|p| is_video(p)) {
            return Err("Videos can't be compared");
        }
        let (paths, focus) = match selected.len() {
            0 | 1 => {
                let first = match self.overview {
                    Some(_) => self.overview_focused_path(),
                    None => self.current_path.clone(),
                };
                let items: Vec<&PathBuf> = self.folder_index.items.iter().filter(|p| !is_video(p)).collect();
                let at = first.as_ref().and_then(|p| items.iter().position(|i| *i == p));
                let (Some(first), Some(at)) = (first, at) else {
                    return Err("There is nothing to compare");
                };
                let Some(second) = items.get(at + 1).or(items.get(at.wrapping_sub(1))) else {
                    return Err("There is nothing to compare");
                };
                (vec![first, (*second).clone()], 1)
            }
            2..=MAX_COMPARED => (selected, 0),
            _ => return Err("Select two to four images to compare"),
        };
        self.close_menus();
        self.close_popups();
        self.compare = Some(Box::new(CompareState {
            panes: paths.into_iter().map(|path| Pane { path, image: PaneImage::Loading }).collect(),
            focus,
            zoom: 1.0,
            center: (0.0, 0.0),
            dragging: false,
            queue: Arc::default(),
            unloaded: false,
        }));
        self.load_compared();
        self.read_compared_metadata(meta_worker);
        Ok(())
    }

    fn read_compared_metadata(&self, meta_worker: &MetadataWorker) {
        for pane in self.compare.iter().flat_map(|c| &c.panes) {
            self.request_metadata_if_needed(meta_worker, &pane.path);
        }
    }

    /// Decodes everything again after the graphics card has lost it.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn reload_compared(&mut self) {
        if let Some(compare) = self.compare.as_mut() {
            for pane in &mut compare.panes {
                pane.image = PaneImage::Loading;
            }
            self.load_compared();
        }
    }

    /// Frees the images while the window is hidden. The renderer drops its copies itself.
    pub fn unload_compared(&mut self) {
        if let Some(compare) = self.compare.as_mut() {
            compare.queue.lock().unwrap_or_else(|e| e.into_inner()).jobs.clear();
            for pane in &mut compare.panes {
                pane.image = PaneImage::Loading;
            }
            compare.unloaded = true;
        }
    }

    /// Loads what `unload_compared` freed, now that the window is visible again.
    pub fn restore_compared(&mut self) {
        if self.compare.as_mut().is_some_and(|c| std::mem::take(&mut c.unloaded)) {
            self.load_compared();
        }
    }

    /// Loads images again that another program has rewritten.
    pub(crate) fn reload_compared_files(&mut self, changed: &[PathBuf]) {
        let mut any = false;
        for pane in self.compare.iter_mut().flat_map(|c| &mut c.panes) {
            if changed.contains(&pane.path) {
                pane.image = PaneImage::Loading;
                any = true;
            }
        }
        if any {
            self.load_compared();
        }
    }

    /// Starts decoding whatever isn't there yet; images that are no longer wanted are skipped.
    fn load_compared(&mut self) {
        let Some(compare) = self.compare.as_ref() else { return };
        let jobs: VecDeque<Job> = compare
            .panes
            .iter()
            .filter(|p| matches!(p.image, PaneImage::Loading))
            .map(|p| (p.path.clone(), self.decode_mode_for(&p.path)))
            .collect();
        let queue = Arc::clone(&compare.queue);
        let Some(send) = self.tasks.clone() else { return };
        let mut remaining = VecDeque::new();
        for (path, mode) in jobs {
            match self.ram_cache.get(&CacheKey::new(path.clone(), mode)) {
                Some(image) if !image.meta.is_progressive_preview => {
                    self.compared_image_ready(&path, Ok(image));
                }
                _ => remaining.push_back((path, mode)),
            }
        }
        let start = {
            let mut q = queue.lock().unwrap_or_else(|e| e.into_inner());
            q.jobs = remaining;
            let start = q.jobs.len().min(DECODERS).saturating_sub(q.threads);
            q.threads += start;
            start
        };
        for _ in 0..start {
            let (queue, send) = (Arc::clone(&queue), TaskSender::clone(&send));
            std::thread::spawn(move || loop {
                let job = {
                    let mut q = queue.lock().unwrap_or_else(|e| e.into_inner());
                    let job = q.jobs.pop_front();
                    if job.is_none() {
                        q.threads -= 1;
                    }
                    job
                };
                let Some((path, mode)) = job else { return };
                let result = decode_file_with_mode(&path, mode).map(Arc::new);
                send(TaskMessage::ComparedImage { path, result });
            });
        }
    }

    pub(crate) fn compared_image_ready(
        &mut self,
        path: &Path,
        result: Result<Arc<DecodedImage>, String>,
    ) {
        for pane in self.compare.iter_mut().flat_map(|c| &mut c.panes) {
            if pane.path == path && matches!(pane.image, PaneImage::Loading) {
                pane.image = match &result {
                    Ok(image) => PaneImage::Ready {
                        size: (image.meta.texture_width, image.meta.texture_height),
                        orientation: image.meta.base_orientation,
                        has_alpha: image.meta.has_alpha,
                        pixels: Some(Arc::clone(image)),
                    },
                    Err(e) => PaneImage::Failed(e.clone()),
                };
            }
        }
    }

    /// The image file has been turned.
    pub(crate) fn turn_compared(&mut self, path: &Path, turn: ViewTransform) {
        for pane in self.compare.iter_mut().flat_map(|c| &mut c.panes) {
            if pane.path == path && let PaneImage::Ready { orientation, .. } = &mut pane.image {
                *orientation = orientation.then(turn);
            }
        }
    }

    /// Size and orientation as shown, if the image is loaded.
    fn shown_size(&self, pane: &Pane) -> Option<((u32, u32), ViewTransform)> {
        let PaneImage::Ready { size, orientation, .. } = &pane.image else { return None };
        let turned = self.user_transforms.get(&pane.path).copied().unwrap_or_default();
        let transform = orientation.then(turned);
        Some((transform.effective_dimensions(size.0, size.1), transform))
    }

    pub fn compare_frames(&self, size: WindowSize) -> Option<Vec<PaneFrame<'_>>> {
        let compare = self.compare.as_ref()?;
        let areas = layout(compare.panes.len(), size);
        let frames = compare.panes.iter().zip(areas).filter_map(|(pane, rect)| {
            let viewport = image_area(rect, size.scale);
            let (shown, transform) = self.shown_size(pane)?;
            let PaneImage::Ready { size, has_alpha, pixels, .. } = &pane.image else { return None };
            Some(PaneFrame {
                path: &pane.path,
                view: ImageView {
                    viewport,
                    camera: compare.camera(shown, viewport),
                    transform,
                    size: *size,
                    has_alpha: *has_alpha,
                },
                pixels: pixels.as_deref(),
            })
        });
        Some(frames.collect())
    }

    /// The names and ratings below the images, and the frame around the chosen one.
    pub(crate) fn compare_panel(&self, w_dip: f32, h_dip: f32) -> Option<Panel> {
        let compare = self.compare.as_ref()?;
        let size = WindowSize { w_dip, h_dip, scale: 1.0 };
        let mut p = Panel {
            card: DipRect::new(0.0, 0.0, w_dip, h_dip),
            shapes: Vec::with_capacity(compare.panes.len() * 8),
        };
        for (i, (pane, rect)) in
            compare.panes.iter().zip(layout(compare.panes.len(), size)).enumerate()
        {
            let focused = i == compare.focus;
            let bar = DipRect::new(rect.left, rect.bottom - LABEL_H, rect.width(), LABEL_H);
            p.boxed(bar, 0.0, Some(if focused { Ink::Accent } else { Ink::Card }), None);
            let status = match &pane.image {
                PaneImage::Loading => Some("Loading…"),
                PaneImage::Failed(e) => Some(e.as_str()),
                PaneImage::Ready { .. } => None,
            };
            if let Some(status) = status {
                let middle = (rect.top + bar.top) * 0.5;
                let line = DipRect::new(rect.left + 8.0, middle - 10.0, rect.width() - 16.0, 20.0);
                p.text(line, status, TextStyle::SmallCenter, Ink::Muted);
            }

            let meta = self.rating_cache.get(&pane.path);
            let (mut left, cy) = (bar.left + 10.0, bar.top + LABEL_H * 0.5);
            let flag = match meta.map(|m| m.pick_label) {
                Some(PICK_ACCEPTED) => Some(Ink::Green),
                Some(PICK_REJECTED) => Some(Ink::Red),
                _ => None,
            };
            let label = meta.and_then(|m| m.color.rgb()).map(Ink::Rgb);
            for ink in [flag, label].into_iter().flatten() {
                p.dot(left + 4.0, cy, 4.0, ink, true);
                left += 14.0;
            }
            let stars = "★".repeat(meta.map_or(0, |m| usize::from(m.rating)));
            let stars_w = stars.chars().count() as f32 * 13.0;
            let stars_rect = DipRect::new(bar.right - 8.0 - stars_w, bar.top, stars_w, LABEL_H);
            let name = DipRect::new(left, bar.top, (stars_rect.left - left - 6.0).max(1.0), LABEL_H);
            let ink = if focused { Ink::Text } else { Ink::Muted };
            p.text(name, self.folder_index.card_name(&pane.path), TextStyle::Small, ink);
            if stars_w > 0.0 {
                p.text(stars_rect, stars, TextStyle::Small, Ink::Gold);
            }
            if focused {
                let frame =
                    DipRect::new(rect.left + 1.0, rect.top + 1.0, rect.width() - 2.0, rect.height() - 2.0);
                p.shapes.push(Shape::Box {
                    rect: frame,
                    radius: 0.0,
                    fill: None,
                    stroke: Some((Ink::AccentBorder, 2.0)),
                });
            }
        }
        Some(p)
    }

    /// Handles an action while the light table is open.
    pub fn compare_action(
        &mut self,
        meta_worker: &MetadataWorker,
        action: Action,
        size: WindowSize,
    ) -> CompareOutcome {
        match action {
            Action::Compare | Action::ToggleOverview => {
                self.compare = None;
                self.close_popups();
                CompareOutcome::Closed
            }
            Action::NextImage | Action::PrevImage => {
                self.swap_compared(meta_worker, action == Action::NextImage)
            }
            Action::ZoomIn => self.compare_zoom(size, None, |_| 1.25),
            Action::ZoomOut => self.compare_zoom(size, None, |_| 0.8),
            Action::Zoom100 => self.compare_zoom(size, None, |zoom| 1.0 / zoom),
            Action::ZoomFit => {
                if let Some(compare) = self.compare.as_mut() {
                    (compare.zoom, compare.center) = (1.0, (0.0, 0.0));
                }
                CompareOutcome::Moved
            }
            Action::EditTags
            | Action::UndoMetadata
            | Action::SaveRotations
            | Action::ToggleFullscreen
            | Action::ToggleAlwaysOnTop
            | Action::CloseWindow => CompareOutcome::Normal,
            _ if RatingEdit::from_action(action).is_some() => CompareOutcome::Normal,
            _ => CompareOutcome::Nothing,
        }
    }

    /// Replaces the framed image by its neighbour in the folder that isn't on the table yet.
    fn swap_compared(&mut self, meta_worker: &MetadataWorker, forward: bool) -> CompareOutcome {
        let Some(compare) = self.compare.as_mut() else { return CompareOutcome::Nothing };
        let items = &self.folder_index.items;
        let len = items.len();
        // An image that has been filtered out meanwhile has no neighbours; start at the first.
        let at = items.iter().position(|p| p == compare.focused_path());
        let next = (1..=len).find_map(|step| {
            let index = match at {
                None => step - 1,
                Some(at) if forward => at + step,
                Some(at) => (at + len).checked_sub(step)?,
            };
            let wraps = at.is_some_and(|at| if forward { index >= len } else { step > at });
            if wraps && !self.config.gallery_overflow {
                return None;
            }
            let path = &items[index % len];
            compare.panes.iter().all(|pane| pane.path != *path).then(|| path.clone())
        });
        let Some(path) = next else { return CompareOutcome::Nothing };
        let focus = compare.focus;
        compare.panes[focus] = Pane { path, image: PaneImage::Loading };
        self.load_compared();
        self.read_compared_metadata(meta_worker);
        self.refresh_tag_picker();
        CompareOutcome::Redraw
    }

    /// Zooms all images by what `factor` returns for the current scale, keeping the spot at `at`
    /// (in DIPs), or else the centre, in place.
    pub fn compare_zoom(
        &mut self,
        size: WindowSize,
        at: Option<(f32, f32)>,
        factor: impl Fn(f64) -> f64,
    ) -> CompareOutcome {
        let Some(compare) = self.compare.as_ref() else { return CompareOutcome::Nothing };
        let areas = layout(compare.panes.len(), size);
        let hovered = at.and_then(|(x, y)| areas.iter().position(|r| r.contains(x, y)));
        // An image that isn't loaded can't tell how far to move.
        let ready = [hovered.unwrap_or(compare.focus), compare.focus]
            .into_iter()
            .chain(0..compare.panes.len())
            .find_map(|i| self.shown_size(&compare.panes[i]).map(|(shown, _)| (i, shown)));
        let Some((i, shown)) = ready else { return CompareOutcome::Nothing };
        let area = image_area(areas[i], size.scale);
        let mut camera = compare.camera(shown, area);
        let (x, y) = match at {
            Some((x, y)) if hovered == Some(i) => {
                (f64::from(x * size.scale), f64::from(y * size.scale))
            }
            _ => area.center(),
        };
        camera.zoom_at_cursor(x, y, factor(camera.zoom), area);
        if let Some(compare) = self.compare.as_mut() {
            compare.follow(&camera, shown, area);
        }
        CompareOutcome::Moved
    }

    /// Moves all images by a distance in physical pixels.
    pub fn compare_pan(&mut self, size: WindowSize, dx_px: f64, dy_px: f64) -> CompareOutcome {
        let Some(compare) = self.compare.as_ref() else { return CompareOutcome::Nothing };
        let Some((shown, _)) = self.shown_size(&compare.panes[compare.focus]) else {
            return CompareOutcome::Nothing;
        };
        let area = image_area(layout(compare.panes.len(), size)[compare.focus], size.scale);
        let mut camera = compare.camera(shown, area);
        camera.pan_by(dx_px, dy_px);
        if let Some(compare) = self.compare.as_mut() {
            compare.follow(&camera, shown, area);
        }
        CompareOutcome::Moved
    }

    /// Frames the image at a spot, in DIPs, and gets ready to move it.
    pub fn compare_press(&mut self, size: WindowSize, x: f32, y: f32) -> CompareOutcome {
        let Some(compare) = self.compare.as_mut() else { return CompareOutcome::Nothing };
        let areas = layout(compare.panes.len(), size);
        if let Some(i) = areas.iter().position(|r| r.contains(x, y)) {
            compare.focus = i;
        }
        compare.dragging = true;
        CompareOutcome::Redraw
    }

    /// Switches between the whole image and actual size at the spot of a double-click.
    pub fn compare_double_click(&mut self, size: WindowSize, x: f32, y: f32) -> CompareOutcome {
        self.compare_press(size, x, y);
        let Some(compare) = self.compare.as_mut() else { return CompareOutcome::Nothing };
        compare.dragging = false;
        if (compare.zoom - 1.0).abs() > 1e-6 {
            (compare.zoom, compare.center) = (1.0, (0.0, 0.0));
            CompareOutcome::Moved
        } else {
            self.compare_zoom(size, Some((x, y)), |zoom| 1.0 / zoom)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::config::AppConfig;
    use crate::core::metadata::RecentSelfWrite;

    const SIZE: WindowSize = WindowSize { w_dip: 1000.0, h_dip: 626.0, scale: 2.0 };

    fn core(count: usize) -> (AppCore, MetadataWorker) {
        let recent = RecentSelfWrite::default();
        let worker = MetadataWorker::new(recent.clone(), |_| {});
        let mut core = AppCore::new(AppConfig::default(), recent, None, false);
        core.tasks = Some(Arc::new(|_| {}));
        let items: Vec<PathBuf> = (0..count).map(|i| PathBuf::from(format!("no/{i}.jpg"))).collect();
        core.current_path = items.first().cloned();
        core.folder_index.set_items(PathBuf::from("no"), items, None);
        (core, worker)
    }

    fn loaded(core: &mut AppCore, sizes: &[(u32, u32)]) {
        let panes = &mut core.compare.as_mut().unwrap().panes;
        for (pane, &size) in panes.iter_mut().zip(sizes) {
            pane.image = PaneImage::Ready {
                size,
                orientation: ViewTransform::IDENTITY,
                has_alpha: false,
                pixels: None,
            };
        }
    }

    #[test]
    fn images_of_different_size_show_the_same_part() {
        let (mut core, worker) = core(3);
        core.open_compare(&worker).unwrap();
        loaded(&mut core, &[(4000, 3000), (2000, 1500)]);
        let zoom = |core: &AppCore| {
            core.compare_frames(SIZE).unwrap().iter().map(|f| f.view.camera.zoom).collect::<Vec<_>>()
        };
        let fit = zoom(&core);
        assert!((fit[1] / fit[0] - 2.0).abs() < 1e-9);

        // Actual size goes by the framed image, which is the second one.
        core.compare_action(&worker, Action::Zoom100, SIZE);
        let full = zoom(&core);
        assert!((full[1] - 1.0).abs() < 1e-9 && (full[0] - 0.5).abs() < 1e-9);

        core.compare_pan(SIZE, -200.0, 0.0);
        let frames = core.compare_frames(SIZE).unwrap();
        let part = |i: usize| frames[i].view.camera.center_x / f64::from(frames[i].view.size.0);
        assert!((part(0) - 0.1).abs() < 1e-9 && (part(1) - 0.1).abs() < 1e-9);
        drop(frames);

        core.compare_action(&worker, Action::ZoomFit, SIZE);
        assert_eq!(zoom(&core), fit);
    }

    #[test]
    fn changed_and_freed_images_are_loaded_again() {
        let (mut core, worker) = core(2);
        core.open_compare(&worker).unwrap();
        let sizes = [(4000, 3000), (4000, 3000)];
        let shown = |core: &AppCore| core.compare_frames(SIZE).unwrap().len();
        loaded(&mut core, &sizes);
        core.process_changed_files(&worker, &[PathBuf::from("no/1.jpg")]);
        assert_eq!(shown(&core), 1);

        loaded(&mut core, &sizes);
        core.unload_compared();
        assert_eq!(shown(&core), 0);
        core.restore_compared();
        assert!(!core.compare.as_ref().unwrap().unloaded);
        loaded(&mut core, &sizes);
        core.restore_compared();
        assert_eq!(shown(&core), 2, "nothing was freed");
    }

    #[test]
    fn zooming_keeps_the_spot_under_the_cursor_in_place() {
        let (mut core, worker) = core(2);
        core.open_compare(&worker).unwrap();
        loaded(&mut core, &[(4000, 3000), (4000, 3000)]);
        let spot = |core: &AppCore| {
            let frame = &core.compare_frames(SIZE).unwrap()[0].view;
            frame.camera.screen_to_world(600.0, 500.0, frame.viewport)
        };
        let before = spot(&core);
        core.compare_zoom(SIZE, Some((300.0, 250.0)), |_| 3.0);
        let after = spot(&core);
        assert!((before.0 - after.0).abs() < 1e-6 && (before.1 - after.1).abs() < 1e-6);
        // Nothing to see beyond the whole image.
        core.compare_zoom(SIZE, None, |_| 0.01);
        assert_eq!(core.compare.as_ref().unwrap().zoom, 1.0);
    }

    #[test]
    fn stepping_replaces_the_framed_image_and_never_shows_one_twice() {
        let (mut core, worker) = core(4);
        core.config.gallery_overflow = true;
        core.open_compare(&worker).unwrap();
        let shown = |core: &AppCore| {
            core.compare.as_ref().unwrap().panes.iter()
                .map(|p| p.path.file_stem().unwrap().to_str().unwrap().to_string())
                .collect::<String>()
        };
        assert_eq!(shown(&core), "01");
        let mut seen = Vec::new();
        for _ in 0..4 {
            core.compare_action(&worker, Action::NextImage, SIZE);
            seen.push(shown(&core));
        }
        assert_eq!(seen, ["02", "03", "01", "02"]);
        core.compare_action(&worker, Action::PrevImage, SIZE);
        core.compare_action(&worker, Action::PrevImage, SIZE);
        assert_eq!(shown(&core), "03");

        core.config.gallery_overflow = false;
        core.compare_action(&worker, Action::NextImage, SIZE);
        assert_eq!(shown(&core), "03");
        // With the first image framed the edits go there, and closing gives them back.
        core.compare.as_mut().unwrap().focus_next();
        assert_eq!(core.edited_path(), core.folder_index.items.first().cloned());
        assert_eq!(
            core.compare_action(&worker, Action::Rate3, SIZE),
            CompareOutcome::Normal
        );
        assert_eq!(core.compare_action(&worker, Action::Compare, SIZE), CompareOutcome::Closed);
        assert!(core.compare.is_none());
    }

    #[test]
    fn panes_fill_the_window_without_overlapping() {
        for count in 2..=MAX_COMPARED {
            for size in [SIZE, WindowSize { w_dip: 400.0, h_dip: 900.0, scale: 1.0 }] {
                let areas = layout(count, size);
                assert_eq!(areas.len(), count);
                for (i, a) in areas.iter().enumerate() {
                    assert!(a.right <= size.w_dip + 0.01 && a.bottom <= size.h_dip + 0.01);
                    for b in &areas[..i] {
                        assert!(a.left >= b.right || a.top >= b.bottom);
                    }
                }
            }
        }
    }
}

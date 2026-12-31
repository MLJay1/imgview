//! Auto-hiding rejected photos per view, with a 3-second grace period (one-shot timer, no
//! polling), temporary "Show Rejected" override, undo toast, empty-state "Show" button, and
//! whole-folder confirmation counts.

use crate::core::albums::path_key;
use crate::core::app::AppCore;
use crate::core::config::BackgroundView;
use crate::core::metadata::{ImageRatingMeta, MetadataWorker, PICK_NONE, PICK_REJECTED};
use crate::core::paint::{Ink, Panel, TextStyle};
use crate::core::toast::ToastState;
use crate::core::ui::{DipRect, TOOLBAR_HEIGHT_DIP};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Grace period before a newly rejected photo disappears.
pub const REJECTED_HIDE_GRACE: Duration = Duration::from_secs(3);

const SHOW_BTN_W: f32 = 88.0;
const SHOW_BTN_H: f32 = 30.0;

#[derive(Debug, Default)]
pub struct RejectedHideState {
    /// Temporary "Show Rejected" override for the current view/folder. Never persisted.
    pub show_temp: bool,
    /// Photos rejected while viewing. `None` while still on screen, `Some(deadline)` once left.
    viewing_pending: HashMap<PathBuf, Option<Instant>>,
    /// Photos rejected while in a grid (Overview or Library).
    grid_pending: HashSet<PathBuf>,
    /// Shared deadline for `grid_pending`, reset on any rating change.
    grid_deadline: Option<Instant>,
    /// Photos rejected while Compare mode is open.
    compare_rejected: HashSet<PathBuf>,
    /// Hover state of the empty-state "Show" button.
    pub empty_show_hovered: bool,
}

impl RejectedHideState {
    /// Clears grace timers and temporary "Show Rejected" override when view or folder changes.
    pub fn reset_for_view_change(&mut self) {
        self.show_temp = false;
        self.viewing_pending.clear();
        self.grid_pending.clear();
        self.grid_deadline = None;
        self.compare_rejected.clear();
        self.empty_show_hovered = false;
    }

    /// Clears only pending grace timers (used when auto-hide is toggled off or `show_temp` flips).
    pub fn clear_pending(&mut self) {
        self.viewing_pending.clear();
        self.grid_pending.clear();
        self.grid_deadline = None;
        self.compare_rejected.clear();
    }

    pub fn has_grid_pending(&self) -> bool {
        !self.grid_pending.is_empty()
    }

    /// Paths kept visible during the 3-second grace period (or while still on screen).
    pub fn keep_visible_paths(&self) -> HashSet<PathBuf> {
        let mut out = HashSet::with_capacity(self.viewing_pending.len() + self.grid_pending.len());
        out.extend(self.viewing_pending.keys().cloned());
        out.extend(self.grid_pending.iter().cloned());
        out
    }

    /// Earliest upcoming deadline, or `None` when nothing is waiting or Compare mode is open.
    pub fn next_deadline(&self, compare_open: bool) -> Option<Instant> {
        if compare_open {
            return None;
        }
        let viewing_min = self.viewing_pending.values().flatten().copied().min();
        match (viewing_min, self.grid_deadline) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// Updates viewing grace timers when the viewed image changes to `path`.
    /// Returns `true` if any pending deadline was started or canceled.
    pub fn on_view_path(&mut self, path: &Path, now: Instant) -> bool {
        if self.viewing_pending.is_empty() {
            return false;
        }
        let key = path_key(path);
        let mut changed = false;
        for (p, deadline) in &mut self.viewing_pending {
            if path_key(p) == key {
                if deadline.is_some() {
                    *deadline = None;
                    changed = true;
                }
            } else if deadline.is_none() {
                *deadline = Some(now + REJECTED_HIDE_GRACE);
                changed = true;
            }
        }
        changed
    }

    /// Records rating changes for grace-period tracking.
    pub fn record_edit(
        &mut self,
        paths: &[PathBuf],
        ratings: &HashMap<PathBuf, ImageRatingMeta>,
        in_compare: bool,
        in_grid: bool,
        hide_active: bool,
        now: Instant,
    ) {
        if in_compare {
            for p in paths {
                if ratings.get(p).is_some_and(|m| m.pick_label == PICK_REJECTED) {
                    if hide_active {
                        self.compare_rejected.insert(p.clone());
                    }
                } else {
                    self.compare_rejected.remove(p);
                }
            }
            return;
        }
        if in_grid {
            let mut any_rejected = false;
            for p in paths {
                if ratings.get(p).is_some_and(|m| m.pick_label == PICK_REJECTED) {
                    if hide_active {
                        self.grid_pending.insert(p.clone());
                        any_rejected = true;
                    }
                } else {
                    self.grid_pending.remove(p);
                }
            }
            if !self.grid_pending.is_empty() && (any_rejected || hide_active) {
                self.grid_deadline = Some(now + REJECTED_HIDE_GRACE);
            } else if self.grid_pending.is_empty() {
                self.grid_deadline = None;
            }
            return;
        }
        for p in paths {
            if ratings.get(p).is_some_and(|m| m.pick_label == PICK_REJECTED) {
                if hide_active {
                    self.viewing_pending.entry(p.clone()).or_insert(None);
                }
            } else {
                self.viewing_pending.remove(p);
            }
        }
    }

    /// Removes deleted/moved paths from pending tracking.
    pub fn remove_paths(&mut self, removed: &HashSet<PathBuf>) {
        if removed.is_empty() {
            return;
        }
        self.viewing_pending.retain(|p, _| !removed.contains(p));
        self.grid_pending.retain(|p| !removed.contains(p));
        self.compare_rejected.retain(|p| !removed.contains(p));
        if self.grid_pending.is_empty() {
            self.grid_deadline = None;
        }
    }

    /// Hands back photos rejected during Compare mode once it closes.
    pub fn take_compare_rejected(&mut self) -> Vec<PathBuf> {
        self.compare_rejected.drain().collect()
    }
}

pub fn hidden_rejected_phrase(count: usize) -> String {
    if count == 1 {
        "1 hidden rejected photo".to_string()
    } else {
        format!("{count} hidden rejected photos")
    }
}

pub fn hidden_rejected_toast_text(count: usize) -> String {
    if count == 1 {
        "1 rejected photo hidden".to_string()
    } else {
        format!("{count} rejected photos hidden")
    }
}

pub fn all_rejected_text(count: usize) -> String {
    if count == 1 {
        "1 photo is rejected".to_string()
    } else {
        format!("All {count} photos are rejected")
    }
}

impl AppCore {
    /// The underlying content view (`Viewing`, `Overview`, or `Library`), ignoring Compare overlay.
    pub fn content_view(&self) -> BackgroundView {
        if self.library.is_some() {
            BackgroundView::Library
        } else if self.overview.is_some() {
            BackgroundView::Overview
        } else {
            BackgroundView::Viewing
        }
    }

    /// Whether auto-hide of rejected photos is actively hiding items right now.
    pub fn is_hiding_rejected(&self) -> bool {
        self.compare.is_none()
            && !self.rejected_hide.show_temp
            && !self.folder_index.filter.rejected
            && self.config.hide_rejected_in(self.content_view())
    }

    /// Whether the "Show Rejected" action/menu entry is currently meaningful to enable.
    pub fn can_toggle_show_rejected(&self) -> bool {
        self.config.hide_rejected_in(self.content_view())
            || self.rejected_hide.show_temp
            || self.folder_index.hidden_rejected > 0
    }

    /// Whether the context bar pill for hidden/shown rejected photos should be shown.
    pub fn rejected_bar_label(&self) -> Option<String> {
        if !self.config.hide_rejected_in(self.content_view()) || self.folder_index.filter.rejected {
            return None;
        }
        if !self.rejected_hide.show_temp && self.folder_index.hidden_rejected > 0 {
            Some(format!("{} rejected hidden", self.folder_index.hidden_rejected))
        } else if self.rejected_hide.show_temp && self.folder_index.visible_rejected > 0 {
            Some(format!("Showing {} rejected", self.folder_index.visible_rejected))
        } else {
            None
        }
    }

    /// Whether rejected cards in the grid should be dimmed right now.
    pub fn should_dim_all_rejected_in_grid(&self) -> bool {
        self.config.gallery_rejected_dim
            || self.rejected_hide.show_temp
            || self.rejected_hide.has_grid_pending()
    }

    /// Copies the current auto-hide settings and grace set onto `folder_index`.
    pub fn sync_rejected_hide_to_index(&mut self) {
        let active = self.is_hiding_rejected();
        self.folder_index.hide_rejected = active;
        self.folder_index.keep_rejected = if active {
            self.rejected_hide.keep_visible_paths()
        } else {
            HashSet::new()
        };
    }

    /// Toggles the temporary "Show Rejected" override for the current view/folder.
    /// Returns a status toast message, or `None` if toggling isn't applicable.
    pub fn toggle_show_rejected(&mut self) -> Option<&'static str> {
        if !self.can_toggle_show_rejected() {
            return None;
        }
        self.rejected_hide.show_temp = !self.rejected_hide.show_temp;
        if self.rejected_hide.show_temp {
            self.rejected_hide.clear_pending();
        }
        self.rejected_hide.empty_show_hovered = false;
        self.resort_shown();
        Some(if self.rejected_hide.show_temp {
            "Showing rejected photos"
        } else {
            "Hiding rejected photos"
        })
    }

    /// Called when one of the `hide_rejected_*` settings is toggled live in Settings.
    pub fn rejected_hide_setting_changed(&mut self) {
        self.rejected_hide.clear_pending();
        self.rejected_hide.show_temp = false;
        self.rejected_hide.empty_show_hovered = false;
        self.sync_rejected_hide_to_index();
    }

    /// Earliest deadline for the one-shot hide-rejected timer.
    pub fn next_rejected_hide_deadline(&self) -> Option<Instant> {
        self.rejected_hide.next_deadline(self.compare.is_some())
    }

    /// Records rating changes for grace-period tracking (call after `rating_cache` is updated).
    pub(crate) fn note_rejected_rating_edit(&mut self, changed: &[PathBuf], now: Instant) {
        let in_compare = self.compare.is_some();
        let in_grid = !in_compare && self.overview.is_some();
        let hide_active = !self.rejected_hide.show_temp
            && !self.folder_index.filter.rejected
            && self.config.hide_rejected_in(self.content_view());
        self.rejected_hide.record_edit(
            changed,
            &self.rating_cache,
            in_compare,
            in_grid,
            hide_active,
            now,
        );
        self.sync_rejected_hide_to_index();
    }

    /// Updates viewing grace timers when the viewed image changes from `prev` to `next`.
    /// Returns `true` if the visible list should be rebuilt (e.g. leaving an already-rejected photo).
    pub fn on_viewed_path_changed(
        &mut self,
        prev: Option<&Path>,
        next: &Path,
        now: Instant,
    ) -> bool {
        if self.overview.is_some() || !self.is_hiding_rejected() {
            return false;
        }
        let timer_changed = self.rejected_hide.on_view_path(next, now);
        let left_already_rejected = prev.is_some_and(|p| {
            path_key(p) != path_key(next)
                && !self.rejected_hide.viewing_pending.contains_key(p)
                && self
                    .rating_cache
                    .get(p)
                    .is_some_and(|m| m.pick_label == PICK_REJECTED)
        });
        if timer_changed || left_already_rejected {
            self.sync_rejected_hide_to_index();
        }
        left_already_rejected
    }

    /// Called when Compare mode closes so photos rejected during comparison are handled cleanly.
    pub fn compare_closed_rejected_hide(&mut self, now: Instant) {
        let rejected = self.rejected_hide.take_compare_rejected();
        if !self.is_hiding_rejected() {
            return;
        }
        let still_rejected: Vec<PathBuf> = rejected
            .into_iter()
            .filter(|p| {
                self.rating_cache
                    .get(p)
                    .is_some_and(|m| m.pick_label == PICK_REJECTED)
            })
            .collect();
        if !still_rejected.is_empty() {
            if self.overview.is_some() {
                for p in still_rejected {
                    self.rejected_hide.grid_pending.insert(p);
                }
                self.rejected_hide.grid_deadline = Some(now + REJECTED_HIDE_GRACE);
            } else {
                let current_key = self.current_path.as_deref().map(path_key);
                for p in still_rejected {
                    let deadline = if current_key.as_deref() == Some(path_key(&p).as_str()) {
                        None
                    } else {
                        Some(now + REJECTED_HIDE_GRACE)
                    };
                    self.rejected_hide.viewing_pending.insert(p, deadline);
                }
            }
        }
        self.resort_shown();
    }

    /// Checks whether any grace-period deadlines have expired, hides those photos, prunes grid
    /// selection, and shows an Undo toast. Returns `true` if the visible list changed.
    pub fn poll_rejected_hide(&mut self, now: Instant) -> bool {
        if self.compare.is_some() {
            return false;
        }
        let mut expired: Vec<PathBuf> = Vec::new();
        let current_key = self.current_path.as_deref().map(path_key);
        let in_viewing = self.overview.is_none();

        let viewing_keys: Vec<PathBuf> = self
            .rejected_hide
            .viewing_pending
            .iter()
            .filter(|(_, d)| d.is_some_and(|deadline| now >= deadline))
            .map(|(p, _)| p.clone())
            .collect();
        for p in viewing_keys {
            if in_viewing && current_key.as_deref() == Some(path_key(&p).as_str()) {
                // Keep the image on screen visible and cancel its timer.
                self.rejected_hide.viewing_pending.insert(p, None);
                continue;
            }
            self.rejected_hide.viewing_pending.remove(&p);
            expired.push(p);
        }

        if self
            .rejected_hide
            .grid_deadline
            .is_some_and(|deadline| now >= deadline)
        {
            self.rejected_hide.grid_deadline = None;
            expired.extend(self.rejected_hide.grid_pending.drain());
        }

        if expired.is_empty() {
            return false;
        }

        // Only hide/toast photos that are still rejected and auto-hide is still active.
        let mut to_hide: Vec<PathBuf> = Vec::new();
        if self.is_hiding_rejected() {
            for p in expired {
                if self
                    .rating_cache
                    .get(&p)
                    .is_some_and(|m| m.pick_label == PICK_REJECTED)
                {
                    to_hide.push(p);
                }
            }
        }
        self.sync_rejected_hide_to_index();
        if to_hide.is_empty() {
            return false;
        }

        let active = self.current_path.clone();
        self.folder_index
            .rebuild_filtered_items(&self.rating_cache, active.as_deref());
        if let Some(ov) = self.overview.as_mut() {
            ov.ui.sync_items(
                &self.folder_index.items,
                &self.folder_index.filter,
                &self.folder_index.search_query,
                ov.ratings_left > 0,
            );
        }

        let hidden_partners: HashSet<&PathBuf> = self.folder_index.pairs.values().collect();
        let display_count = to_hide
            .iter()
            .filter(|p| !hidden_partners.contains(p))
            .count()
            .max(1);
        self.toast = Some(ToastState::for_hidden_rejected(
            hidden_rejected_toast_text(display_count),
            to_hide,
        ));
        true
    }

    /// Reverts the `Rejected` flag for photos from the "N rejected photo(s) hidden" Undo toast.
    pub fn undo_hidden_rejected(
        &mut self,
        meta_worker: &MetadataWorker,
        paths: Vec<PathBuf>,
        file_op_busy: bool,
    ) -> String {
        if self.edits_blocked(file_op_busy) {
            return "Another file operation is still running".to_string();
        }
        self.toast = None;
        let mut restored = 0usize;
        let mut seen: HashSet<PathBuf> = HashSet::new();
        for path in paths {
            if !seen.insert(path.clone()) {
                continue;
            }
            self.rejected_hide.viewing_pending.remove(&path);
            self.rejected_hide.grid_pending.remove(&path);
            self.rejected_hide.compare_rejected.remove(&path);
            let Some(meta) = self.rating_cache.get(&path).cloned() else {
                continue;
            };
            if meta.pick_label != PICK_REJECTED {
                continue;
            }
            let top_unrejects = self
                .undo_stacks
                .get(&path)
                .and_then(|s| s.last())
                .is_some_and(|step| step.edit.apply(&meta).pick_label != PICK_REJECTED);
            if top_unrejects {
                for file in self.edited_together(&path) {
                    if self.undo_edit(meta_worker, &file).is_some() {
                        if let Some(ov) = self.overview.as_mut() {
                            ov.forget_edit(&file);
                        }
                    }
                    seen.insert(file);
                }
            } else {
                let next = ImageRatingMeta { pick_label: PICK_NONE, ..meta.clone() };
                let changed = self.commit_edit(meta_worker, &path, &meta, &next);
                seen.extend(changed);
            }
            restored += 1;
        }
        if self.rejected_hide.grid_pending.is_empty() {
            self.rejected_hide.grid_deadline = None;
        }
        self.refresh_tag_lists();
        self.resort_shown();
        if restored == 1 {
            "Restored 1 rejected photo".to_string()
        } else if restored > 1 {
            format!("Restored {restored} rejected photos")
        } else {
            "No rejected photos to restore".to_string()
        }
    }

    /// Count of rejected photos when EVERY item in the current view/folder is hidden as rejected.
    pub fn all_rejected_count(&self) -> Option<usize> {
        (self.folder_index.items.is_empty()
            && self.folder_index.hidden_rejected > 0
            && !self.is_list_narrowed())
        .then_some(self.folder_index.hidden_rejected)
    }

    fn empty_show_rejected_rect(&self, client_w_dip: f32, client_h_dip: f32) -> Option<DipRect> {
        self.all_rejected_count()?;
        if self.compare.is_some() || self.settings.open || self.is_popup_open() {
            return None;
        }
        let area = if self.overview.is_some() {
            self.overview_grid(client_w_dip, client_h_dip).area
        } else {
            let top = if self.is_toolbar_shown() { TOOLBAR_HEIGHT_DIP } else { 0.0 };
            let bot = (client_h_dip - self.bottom_bar_h_dip()).max(top + 1.0);
            DipRect::new(0.0, top, client_w_dip, bot - top)
        };
        let cx = (area.left + area.right) * 0.5;
        let cy = (area.top + area.bottom) * 0.5;
        Some(DipRect::new(cx - SHOW_BTN_W * 0.5, cy + 24.0, SHOW_BTN_W, SHOW_BTN_H))
    }

    /// Shared `Panel` for the empty-state "Show" button (and message in Viewing mode).
    pub(crate) fn empty_show_rejected_panel(
        &self,
        client_w_dip: f32,
        client_h_dip: f32,
    ) -> Option<Panel> {
        let count = self.all_rejected_count()?;
        let btn = self.empty_show_rejected_rect(client_w_dip, client_h_dip)?;
        let mut p = Panel {
            card: DipRect::new(btn.left - 160.0, btn.top - 64.0, 320.0 + SHOW_BTN_W, 110.0),
            shapes: Vec::with_capacity(4),
        };
        if self.overview.is_none() {
            let text_rect = DipRect::new(btn.left - 140.0, btn.top - 48.0, SHOW_BTN_W + 280.0, 28.0);
            p.text(text_rect, all_rejected_text(count), TextStyle::Title, Ink::Canvas);
            // Center the message horizontally.
            if let Some(crate::core::paint::Shape::Text { style, .. }) = p.shapes.last_mut() {
                *style = TextStyle::BodyCenter;
            }
        }
        let fill = if self.rejected_hide.empty_show_hovered { Ink::Hover } else { Ink::Pill };
        let stroke = if self.rejected_hide.empty_show_hovered { Ink::AccentBorder } else { Ink::Border };
        p.boxed(btn, 6.0, Some(fill), Some((stroke, 1.0)));
        p.text(btn, "Show", TextStyle::BodyCenter, Ink::Text);
        Some(p)
    }

    pub(crate) fn empty_show_rejected_hover(
        &mut self,
        client_w_dip: f32,
        client_h_dip: f32,
        x: f32,
        y: f32,
    ) -> bool {
        let over = self
            .empty_show_rejected_rect(client_w_dip, client_h_dip)
            .is_some_and(|r| r.contains(x, y));
        std::mem::replace(&mut self.rejected_hide.empty_show_hovered, over) != over
    }

    /// Click handler for the empty-state "Show" button. Returns `true` if handled.
    pub fn empty_show_rejected_click(
        &mut self,
        client_w_dip: f32,
        client_h_dip: f32,
        x: f32,
        y: f32,
    ) -> bool {
        if self
            .empty_show_rejected_rect(client_w_dip, client_h_dip)
            .is_some_and(|r| r.contains(x, y))
        {
            self.toggle_show_rejected();
            return true;
        }
        false
    }

    /// Count of hidden rejected photos inside `folder` (and its subfolders) when
    /// `hide_rejected_library` is active (`!show_temp && !filter.rejected`).
    pub fn hidden_rejected_in_folder(&self, folder: &Path) -> usize {
        if !self.config.hide_rejected_library
            || self.rejected_hide.show_temp
            || self.folder_index.filter.rejected
        {
            return 0;
        }
        let folder_key = PathBuf::from(path_key(folder));
        let hidden_partners: HashSet<String> = self
            .folder_index
            .pairs
            .values()
            .map(|p| path_key(p))
            .collect();
        let mut rejected_keys: HashSet<String> = HashSet::new();
        if let Some(lib) = &self.library {
            for p in &lib.rejected_paths {
                let key = path_key(p);
                if Path::new(&key).starts_with(&folder_key)
                    && !hidden_partners.contains(&key)
                {
                    // Prefer live rating_cache if this photo was edited/read in this session.
                    if let Some(live) = self.rating_cache.get(p) {
                        if live.pick_label == PICK_REJECTED {
                            rejected_keys.insert(key);
                        }
                    } else {
                        rejected_keys.insert(key);
                    }
                }
            }
        }
        for (p, meta) in &self.rating_cache {
            if meta.pick_label == PICK_REJECTED {
                let key = path_key(p);
                if Path::new(&key).starts_with(&folder_key)
                    && !hidden_partners.contains(&key)
                {
                    rejected_keys.insert(key);
                }
            }
        }
        rejected_keys.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::config::AppConfig;
    use crate::core::folder::FilterOption;
    use crate::core::metadata::{MetadataWorker, RecentSelfWrite};
    use crate::core::overview::{OverviewState, RatingEdit};
    use crate::core::popup::PopupOutcome;
    use crate::core::thumbnails::ThumbnailScheduler;

    fn rejected() -> ImageRatingMeta {
        ImageRatingMeta { pick_label: PICK_REJECTED, ..Default::default() }
    }

    fn accepted() -> ImageRatingMeta {
        ImageRatingMeta { pick_label: PICK_ACCEPTED, ..Default::default() }
    }

    const PICK_ACCEPTED: u8 = crate::core::metadata::PICK_ACCEPTED;

    fn make_core(config: AppConfig, files: &[&str]) -> (AppCore, MetadataWorker) {
        let recent = RecentSelfWrite::default();
        let worker = MetadataWorker::new(recent.clone(), |_| {});
        let mut core = AppCore::new(config, recent, None, false);
        let paths: Vec<PathBuf> = files.iter().map(PathBuf::from).collect();
        core.folder_index.set_items(PathBuf::from("dir"), paths, None);
        core.sync_rejected_hide_to_index();
        (core, worker)
    }

    fn open_grid(core: &mut AppCore) {
        core.overview = Some(Box::new(crate::core::app::OverviewCore {
            ui: OverviewState::default(),
            thumbs: ThumbnailScheduler::new(128, || {}),
            thumb_dim: 128,
            undo: Vec::new(),
            ratings_left: 0,
            rebuild_due: false,
        }));
        core.grid_opening();
    }

    fn names(core: &AppCore) -> Vec<String> {
        core.folder_index
            .items
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn unread_files_stay_visible_when_hide_rejected_is_on() {
        let config = AppConfig { hide_rejected_overview: true, ..Default::default() };
        let (mut core, _) = make_core(config, &["a.jpg", "b.jpg", "c.jpg"]);
        open_grid(&mut core);
        // Only b.jpg is known and rejected; a.jpg and c.jpg are unread.
        core.rating_cache.insert("b.jpg".into(), rejected());
        core.resort_shown();
        assert_eq!(names(&core), ["a.jpg", "c.jpg"]);
        assert_eq!(core.folder_index.hidden_rejected, 1);
        assert_eq!(core.folder_index.total(), 2);
        // Reading a.jpg as accepted keeps it visible.
        core.rating_cache.insert("a.jpg".into(), accepted());
        core.resort_shown();
        assert_eq!(names(&core), ["a.jpg", "c.jpg"]);
    }

    #[test]
    fn viewing_grace_timer_keeps_current_cancels_on_return_and_undo_restores() {
        let dir = std::env::temp_dir().join(format!("imgview_hide_rej_view_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let files: Vec<PathBuf> = ["a.jpg", "b.jpg", "c.jpg"].iter().map(|n| dir.join(n)).collect();
        for f in &files {
            image::RgbImage::new(4, 4).save(f).unwrap();
        }
        let config = AppConfig { hide_rejected_viewing: true, ..Default::default() };
        let recent = RecentSelfWrite::default();
        let worker = MetadataWorker::new(recent.clone(), |_| {});
        let mut core = AppCore::new(config, recent, Some(files[0].clone()), false);
        core.folder_index.set_items(dir.clone(), files.clone(), Some(&files[0]));
        core.rating_cache.insert(files[0].clone(), ImageRatingMeta::default());
        core.rating_cache.insert(files[1].clone(), ImageRatingMeta::default());
        core.rating_cache.insert(files[2].clone(), ImageRatingMeta::default());
        core.sync_rejected_hide_to_index();

        let t0 = Instant::now();
        // Reject current photo a.jpg -> stays visible, no deadline yet.
        core.apply_single_rating_edit(&worker, RatingEdit::Flag(PICK_REJECTED), false);
        core.resort_shown();
        assert_eq!(core.folder_index.items.len(), 3);
        assert_eq!(core.next_rejected_hide_deadline(), None);

        // Leave to b.jpg -> starts 3s timer.
        core.current_path = Some(files[1].clone());
        core.on_viewed_path_changed(Some(&files[0]), &files[1], t0);
        let d1 = core.next_rejected_hide_deadline().unwrap();
        assert_eq!(d1, t0 + REJECTED_HIDE_GRACE);

        // Return to a.jpg before deadline -> cancels timer.
        let t1 = t0 + Duration::from_secs(1);
        core.current_path = Some(files[0].clone());
        core.on_viewed_path_changed(Some(&files[1]), &files[0], t1);
        assert_eq!(core.next_rejected_hide_deadline(), None);

        // Leave again to b.jpg -> starts a fresh 3s timer.
        let t2 = t0 + Duration::from_secs(2);
        core.current_path = Some(files[1].clone());
        core.on_viewed_path_changed(Some(&files[0]), &files[1], t2);
        assert_eq!(core.next_rejected_hide_deadline(), Some(t2 + REJECTED_HIDE_GRACE));

        // Before deadline: still visible.
        assert!(!core.poll_rejected_hide(t2 + Duration::from_secs(2)));
        assert_eq!(core.folder_index.items.len(), 3);

        // At deadline: hidden and undo toast shown.
        assert!(core.poll_rejected_hide(t2 + REJECTED_HIDE_GRACE));
        assert_eq!(core.folder_index.items, vec![files[1].clone(), files[2].clone()]);
        assert_eq!(core.folder_index.hidden_rejected, 1);
        assert_eq!(core.folder_index.total(), 2);
        assert!(core.has_undo_toast());

        // Clicking Undo reverts the flag and brings a.jpg back.
        let outcome = core.undo_from_toast();
        let Some(PopupOutcome::UndoHiddenRejected(paths)) = outcome else {
            panic!("expected UndoHiddenRejected, got {outcome:?}");
        };
        core.undo_hidden_rejected(&worker, paths, false);
        assert_eq!(core.folder_index.items.len(), 3);
        assert_eq!(core.folder_index.hidden_rejected, 0);
        assert_eq!(core.rating_cache[&files[0]].pick_label, PICK_NONE);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn grid_grace_resets_on_rating_hides_together_and_prunes_selection() {
        let dir = std::env::temp_dir().join(format!("imgview_hide_rej_grid_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let files: Vec<PathBuf> = ["a.jpg", "b.jpg", "c.jpg"].iter().map(|n| dir.join(n)).collect();
        for f in &files {
            image::RgbImage::new(4, 4).save(f).unwrap();
        }
        let config = AppConfig { hide_rejected_overview: true, ..Default::default() };
        let recent = RecentSelfWrite::default();
        let worker = MetadataWorker::new(recent.clone(), |_| {});
        let mut core = AppCore::new(config, recent, None, false);
        core.folder_index.set_items(dir.clone(), files.clone(), None);
        for f in &files {
            core.rating_cache.insert(f.clone(), ImageRatingMeta::default());
        }
        open_grid(&mut core);

        let t0 = Instant::now();
        core.overview.as_mut().unwrap().ui.select_only(&files, 0);
        core.rate_overview_selection(&worker, RatingEdit::Flag(PICK_REJECTED), false);
        core.note_rejected_rating_edit(&[files[0].clone()], t0);
        assert!(core.should_dim_all_rejected_in_grid());
        assert_eq!(core.folder_index.items.len(), 3, "still visible during grace");

        // Another rating 1s later resets the shared deadline.
        let t1 = t0 + Duration::from_secs(1);
        core.overview.as_mut().unwrap().ui.select_only(&files, 1);
        core.rate_overview_selection(&worker, RatingEdit::Flag(PICK_REJECTED), false);
        core.note_rejected_rating_edit(&[files[1].clone()], t1);
        assert_eq!(core.next_rejected_hide_deadline(), Some(t1 + REJECTED_HIDE_GRACE));

        // Original deadline does not hide yet.
        assert!(!core.poll_rejected_hide(t0 + REJECTED_HIDE_GRACE));
        assert_eq!(core.folder_index.items.len(), 3);

        // New deadline hides both at once and prunes selection.
        assert!(core.poll_rejected_hide(t1 + REJECTED_HIDE_GRACE));
        assert_eq!(core.folder_index.items, vec![files[2].clone()]);
        assert_eq!(core.overview.as_ref().unwrap().ui.selected_count(), 0);
        assert_eq!(core.folder_index.hidden_rejected, 2);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn show_temp_and_rejected_filter_reveal_and_reset_on_view_change() {
        let config = AppConfig { hide_rejected_overview: true, ..Default::default() };
        let (mut core, _) = make_core(config, &["a.jpg", "b.jpg"]);
        core.rating_cache.insert("a.jpg".into(), rejected());
        core.rating_cache.insert("b.jpg".into(), accepted());
        open_grid(&mut core);
        assert_eq!(names(&core), ["b.jpg"]);
        assert_eq!(core.rejected_bar_label().as_deref(), Some("1 rejected hidden"));

        // Temporary Show Rejected.
        assert_eq!(core.toggle_show_rejected(), Some("Showing rejected photos"));
        assert_eq!(names(&core), ["a.jpg", "b.jpg"]);
        assert_eq!(core.rejected_bar_label().as_deref(), Some("Showing 1 rejected"));

        // View change resets show_temp.
        core.grid_closed();
        assert!(!core.rejected_hide.show_temp);

        // Rejected filter shows rejected photos even when auto-hide is on.
        open_grid(&mut core);
        assert_eq!(names(&core), ["b.jpg"]);
        core.folder_index.filter.toggle(FilterOption::Rejected);
        core.resort_shown();
        assert_eq!(names(&core), ["a.jpg"]);
        assert_eq!(core.rejected_bar_label(), None);
    }

    #[test]
    fn pairs_count_as_one_and_bursts_only_vanish_when_all_rejected() {
        let config = AppConfig {
            hide_rejected_library: true,
            stack_pairs: true,
            ..Default::default()
        };
        let (mut core, _) = make_core(
            config,
            &["p.jpg", "p.cr3", "b1.jpg", "b2.jpg", "b3.jpg", "c1.jpg", "c2.jpg"],
        );
        open_grid(&mut core);
        // Set up library stub so content_view() is Library.
        let mut core_with_bursts = crate::core::bursts::tests::grid();
        core_with_bursts.config.hide_rejected_overview = true;
        // a1..a4 are burst 0, b1..b2 are burst 1, c is single.
        for p in ["a1", "a2"] {
            core_with_bursts.rating_cache.insert(p.into(), rejected());
        }
        for p in ["b1", "b2"] {
            core_with_bursts.rating_cache.insert(p.into(), rejected());
        }
        core_with_bursts.resort_shown();
        // Burst 0 still has a3, a4 -> visible as 1 stack; burst 1 is completely rejected -> gone!
        assert_eq!(names(&core_with_bursts), ["a3", "c"]);
        assert_eq!(core_with_bursts.folder_index.hidden_rejected, 4);
        assert_eq!(core_with_bursts.folder_index.total(), 2);

        // RAW+JPEG pair hides as 1 image by shown file's flag.
        core.config.hide_rejected_overview = true;
        core.rating_cache.insert("p.jpg".into(), rejected());
        core.rating_cache.insert("p.cr3".into(), rejected());
        core.resort_shown();
        assert_eq!(core.folder_index.hidden_rejected, 1);
        assert!(!core.folder_index.items.contains(&PathBuf::from("p.jpg")));
        assert!(!core.folder_index.items.contains(&PathBuf::from("p.cr3")));
    }

    #[test]
    fn compare_mode_delays_hiding_until_closed() {
        let dir = std::env::temp_dir().join(format!("imgview_hide_rej_cmp_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let files: Vec<PathBuf> = ["a.jpg", "b.jpg", "c.jpg"].iter().map(|n| dir.join(n)).collect();
        for f in &files {
            image::RgbImage::new(4, 4).save(f).unwrap();
        }
        let config = AppConfig { hide_rejected_overview: true, ..Default::default() };
        let recent = RecentSelfWrite::default();
        let worker = MetadataWorker::new(recent.clone(), |_| {});
        let mut core = AppCore::new(config, recent, None, false);
        core.tasks = Some(std::sync::Arc::new(|_| {}));
        core.folder_index.set_items(dir.clone(), files.clone(), None);
        for f in &files {
            core.rating_cache.insert(f.clone(), ImageRatingMeta::default());
        }
        open_grid(&mut core);
        core.overview.as_mut().unwrap().ui.select_only(&files, 0);
        core.open_compare(&worker).unwrap();
        let t0 = Instant::now();
        core.apply_single_rating_edit(&worker, RatingEdit::Flag(PICK_REJECTED), false);
        core.note_rejected_rating_edit(&[files[1].clone()], t0);
        // While Compare is open, nothing is hidden and no deadline runs.
        assert!(!core.is_hiding_rejected());
        assert_eq!(core.next_rejected_hide_deadline(), None);
        assert!(!core.poll_rejected_hide(t0 + Duration::from_secs(10)));

        // Closing Compare moves it into the grid grace timer.
        core.compare = None;
        core.compare_closed_rejected_hide(t0);
        assert_eq!(core.next_rejected_hide_deadline(), Some(t0 + REJECTED_HIDE_GRACE));
        assert!(core.poll_rejected_hide(t0 + REJECTED_HIDE_GRACE));
        assert!(!core.folder_index.items.contains(&files[1]));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn folder_confirmations_include_hidden_rejected_count() {
        let config = AppConfig { hide_rejected_library: true, ..Default::default() };
        let (mut core, _) = make_core(config, &[]);
        core.rating_cache.insert(PathBuf::from("/lib/trip/a.jpg"), rejected());
        core.rating_cache.insert(PathBuf::from("/lib/trip/sub/b.jpg"), rejected());
        core.rating_cache.insert(PathBuf::from("/lib/other/c.jpg"), rejected());
        assert_eq!(core.hidden_rejected_in_folder(Path::new("/lib/trip")), 2);

        core.ask_to_delete_folder(PathBuf::from("/lib/trip"));
        let popup = format!("{:?}", core.album_popup_panel(1000.0));
        assert!(popup.contains("2 hidden rejected photos"), "{popup}");

        core.album_popup = None;
        let task = crate::core::folder_ops::FolderTask::Move {
            from: PathBuf::from("/lib/trip"),
            to: PathBuf::from("/lib/moved"),
        };
        core.ask_to_transfer_folder(task, 2);
        let popup = format!("{:?}", core.album_popup_panel(1000.0));
        assert!(popup.contains("2 hidden rejected photos") && popup.contains("moved"), "{popup}");

        core.album_popup = None;
        let task = crate::core::folder_ops::FolderTask::Copy {
            from: PathBuf::from("/lib/trip"),
            to: PathBuf::from("/lib/copied"),
        };
        core.ask_to_transfer_folder(task, 1);
        let popup = format!("{:?}", core.album_popup_panel(1000.0));
        assert!(popup.contains("1 hidden rejected photo") && popup.contains("copied"), "{popup}");
    }
}

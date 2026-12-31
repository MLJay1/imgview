use crate::core::album_popup::FileOpStart;
use crate::core::app::{
    AppCore, OverviewCore, OverviewRatingOutcome, OverviewUndoOutcome, SearchKeyOutcome,
    SingleRatingOutcome, UndoSingleOutcome, OVERVIEW_REBUILD_DELAY_MS, PREFETCH_AHEAD, PREFETCH_PROMOTE_DELAY_MS,
    HOVER_LOAD_DELAY_MS, RAPID_SCRUB_WINDOW_MS, SETTLE_HQ_DELAY_MS, TITLEBAR_THROTTLE_MS,
    TOOLTIP_DELAY_MS,
};
use crate::core::cache::{CacheKey, DecodeEvent, DecodeScheduler, PrefetchCandidate};
use crate::core::canvas::{ViewTransform, ViewportRect};
use crate::core::catalog::Selection;
use crate::core::compare::{CompareOutcome, WindowSize};
use crate::core::config::{
    Action, AppConfig, DoubleClickAction, ExcludeClick, KeyChord, PanelId, ShowVideos, SortOrder,
    StartView, TrackpadZoomModifier, WheelBehavior,
};
use crate::core::decode::{
    decode_animation_while, decode_file_progressive, has_fast_scrub_preview,
    is_raw_extension, DecodedAnimation, DecodeMode, DecodedImage, ImageMeta,
};
use crate::core::dates::Days;
use crate::core::drag::{self, DragStep};
use crate::core::folder::{first_image_in_folder as first_image_in_folder_core, sort_scanned};
use crate::core::histogram::compute_histogram;
use crate::core::metadata::{MetadataEvent, MetadataWorker, RecentSelfWrite};
use crate::core::overview::{
    CursorMove, FileOp, FileOpKind, Moves, OverviewBar, OverviewButton, OverviewGrid, OverviewHit,
    OverviewState, RatingEdit,
};
use crate::core::library::{LibraryMessage, SidebarOutcome, ViewChange};
use crate::core::menu::{MenuCommand, MenuEntry};
use crate::core::panels::{CursorKind, PanelMouseOutcome, PanelReleaseOutcome, UiFocus};
use crate::core::popup::{PopupOutcome, TaskMessage};
use crate::core::toast::ToastState;
use crate::core::video::is_video;
use crate::core::rename::RenameJob;
use crate::core::settings::SettingsHit;
use crate::core::thumbnails::{
    recommended_thumb_max_dim, thumbnail_from_decoded,
    ThumbnailScheduler,
};
use crate::core::ui::{
    directional_scrub_thumb_indices, hit_test_sort_menu, overview_tooltip,
    prioritize_thumbnail_indices, toolbar_tooltip, GalleryDragState, GalleryState,
    SearchBarState, SortMenuLayout, TextKey, ToolbarIcon, ToolbarLayout, TooltipState,
    GALLERY_HEIGHT_DIP, TOOLBAR_HEIGHT_DIP,
};
use crate::platform::linux::folder_watch::{scan_folder_natural, FolderWatcher};
use crate::platform::linux::menu::{
    export_config_dialog, import_config_dialog, layout_popup_menu, open_image_dialog,
    pick_folder_dialog, PopupMenu, POPUP_ITEM_H_DIP,
};
use crate::platform::linux::pipe::SingleInstanceServer;
use crate::platform::linux::register::{register_default_app_async, unregister_default_app_async};
use crate::platform::linux::renderer::{RenderFrameParams, RenderOutcome, WgpuRenderer};
use crate::platform::linux::reveal::reveal_in_file_manager;
use crate::platform::linux::shell_ops::{
    open_with_default_app, open_with_dialog, run_file_op, show_file_properties, LinuxClipboard,
};
use std::collections::HashSet;
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition};
use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{KeyCode, ModifiersState, PhysicalKey};
use winit::window::{CursorIcon, Fullscreen, Icon, Window, WindowAttributes, WindowId, WindowLevel};

const DOUBLE_CLICK_MS: u64 = 400;

pub enum AppUserEvent {
    Decode(DecodeEvent),
    FolderScanned {
        folder: PathBuf,
        items: Vec<PathBuf>,
        days: Days,
        scan_gen: u64,
    },
    FolderDirty(Vec<PathBuf>),
    Library(LibraryMessage),
    Task(TaskMessage),
    ThumbsReady,
    OverviewThumbsReady,
    FileOpDone(FileOp, Result<(), String>, Moves),
    Metadata(MetadataEvent),
    ExternalOpen(Option<PathBuf>),
    AnimReady {
        generation: u64,
        anim: DecodedAnimation,
    },
    Toast(String),
}

/// Zero-bridge-thread handoff for the initial CLI image decoded in parallel with window creation.
pub struct EarlyDecodeHandle {
    pub path: PathBuf,
    state: Arc<Mutex<EarlyDelivery>>,
}

enum EarlyDelivery {
    Pending,
    Progressive(Arc<DecodedImage>),
    Finished(Result<Arc<DecodedImage>, String>),
    Bound {
        proxy: EventLoopProxy<AppUserEvent>,
        generation: u64,
    },
}

/// Spawns Priority-0 progressive decoding on line 1 of `main()` before Wayland/X11/wgpu init.
pub fn start_early_decode(path: PathBuf) -> EarlyDecodeHandle {
    let state = Arc::new(Mutex::new(EarlyDelivery::Pending));
    let state_bg = Arc::clone(&state);
    let path_bg = path.clone();

    std::thread::spawn(move || {
        let state_prog = Arc::clone(&state_bg);
        let path_prog = path_bg.clone();
        let result_opt = decode_file_progressive(
            &path_bg,
            DecodeMode::FastPreview,
            move |prvw| {
                let prvw_arc = Arc::new(prvw);
                let mut guard = state_prog.lock().unwrap();
                match &*guard {
                    EarlyDelivery::Bound { proxy, generation } => {
                        let p = proxy.clone();
                        let gen_id = *generation;
                        drop(guard);
                        let _ = p.send_event(AppUserEvent::Decode(DecodeEvent {
                            key: CacheKey::new(path_prog, DecodeMode::FastPreview),
                            generation: gen_id,
                            is_target: true,
                            is_progressive: true,
                            result: Ok(prvw_arc),
                        }));
                    }
                    EarlyDelivery::Pending => {
                        *guard = EarlyDelivery::Progressive(prvw_arc);
                    }
                    _ => {}
                }
            },
            || true,
        );
        let Some(res) = result_opt else {
            return;
        };
        let result = res.map(Arc::new);
        let mut guard = state_bg.lock().unwrap();
        match &*guard {
            EarlyDelivery::Bound { proxy, generation } => {
                let p = proxy.clone();
                let gen_id = *generation;
                drop(guard);
                let _ = p.send_event(AppUserEvent::Decode(DecodeEvent {
                    key: CacheKey::new(path_bg, DecodeMode::FastPreview),
                    generation: gen_id,
                    is_target: true,
                    is_progressive: false,
                    result,
                }));
            }
            _ => {
                *guard = EarlyDelivery::Finished(result);
            }
        }
    });

    EarlyDecodeHandle { path, state }
}

fn load_window_icon() -> Option<Icon> {
    let ico_bytes = include_bytes!("../../../assets/imgview.ico");
    let img = image::load_from_memory_with_format(ico_bytes, image::ImageFormat::Ico).ok()?;
    let rgba = img.into_rgba8();
    let (w, h) = rgba.dimensions();
    Icon::from_rgba(rgba.into_raw(), w, h).ok()
}

/// First image of `dir` in the user's sort order (for opening a folder instead of a file).
pub fn first_image_in_folder(dir: &Path, config: &AppConfig) -> Option<PathBuf> {
    first_image_in_folder_core(dir, config.sort_order(), scan_folder_natural)
}

fn spawn_folder_scan(
    proxy: EventLoopProxy<AppUserEvent>,
    folder: PathBuf,
    (order, videos): (SortOrder, bool),
    scan_gen: u64,
) {
    std::thread::spawn(move || {
        sort_scanned(scan_folder_natural(&folder, videos), order, |items, days| {
            let folder = folder.clone();
            let _ = proxy.send_event(AppUserEvent::FolderScanned { folder, items, days, scan_gen });
        });
    });
}

fn spawn_anim_decode(
    proxy: EventLoopProxy<AppUserEvent>,
    current_generation: Arc<AtomicU64>,
    path: PathBuf,
    generation: u64,
) {
    std::thread::Builder::new()
        .name("imgview-anim-decode".into())
        .spawn(move || {
            let wanted = || current_generation.load(Ordering::Acquire) == generation;
            if let Some(anim) = decode_animation_while(&path, &wanted) {
                let _ = proxy.send_event(AppUserEvent::AnimReady { generation, anim });
            }
        })
        .ok();
}

struct LinuxState {
    window: Arc<Window>,
    proxy: EventLoopProxy<AppUserEvent>,
    renderer: WgpuRenderer,
    clipboard: LinuxClipboard,
    scheduler: DecodeScheduler,
    thumb_scheduler: ThumbnailScheduler,
    meta_worker: MetadataWorker,
    single_instance_server: Option<SingleInstanceServer>,
    folder_watcher: Option<FolderWatcher>,
    core: AppCore,
    popup_menu: Option<PopupMenu>,
    wheel_nav_accum: f32,
    modifiers: ModifiersState,
    last_mouse_px: (f64, f64),
    last_left_click: Option<(Instant, (f64, f64))>,
    scale_factor: f32,

    // Deadline-driven timers (0% CPU when idle!)
    timer_hq_settle: Option<Instant>,
    timer_toast_expire: Option<Instant>,
    timer_tooltip_show: Option<Instant>,
    timer_anim_frame: Option<Instant>,
    timer_slideshow: Option<Instant>,
    timer_prefetch_promote: Option<Instant>,
    timer_hover_load: Option<Instant>,
    timer_drag: Option<Instant>,
    timer_filter_rebuild: Option<Instant>,
    timer_hide_rejected: Option<Instant>,
    occluded: bool,
    should_close: bool,

    /// Set while a file operation runs. Joined on exit, so that no file is left half copied.
    file_op_thread: Option<std::thread::JoinHandle<()>>,
    /// The user has closed the window, but a file operation isn't done yet.
    closing: bool,
    cursor: CursorKind,
}

impl Deref for LinuxState {
    type Target = AppCore;
    fn deref(&self) -> &Self::Target {
        &self.core
    }
}

impl DerefMut for LinuxState {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.core
    }
}

impl LinuxState {
    fn viewport_px(&self) -> ViewportRect {
        let mut vp = self
            .renderer
            .canvas_viewport_px(self.is_toolbar_shown(), self.has_gallery_strip());
        if self.overview.is_none() && self.compare.is_none() {
            let (cw_dip, ch_dip) = self.renderer.client_size_dip();
            let layout = self.core.panel_layout(cw_dip, ch_dip);
            if !layout.panels.is_empty() {
                let scale = self.scale_factor.max(0.5);
                let left_inset = layout.left_edge * scale;
                let right_inset = (cw_dip - layout.right_edge).max(0.0) * scale;
                vp.x += left_inset;
                vp.width = (vp.width - left_inset - right_inset).max(1.0);
            }
        }
        vp
    }

    fn px_to_dip(&self, x_px: f64, y_px: f64) -> (f32, f32) {
        let s = self.scale_factor.max(0.5);
        ((x_px as f32) / s, (y_px as f32) / s)
    }

    fn sync_single_instance_server(&mut self) {
        if self.config.single_instance && self.single_instance_server.is_none() {
            let p = self.proxy.clone();
            self.single_instance_server = Some(SingleInstanceServer::start(move |path| {
                let _ = p.send_event(AppUserEvent::ExternalOpen(path));
            }));
        } else if !self.config.single_instance {
            self.single_instance_server = None;
        }
    }

    fn toolbar_layout(&self) -> ToolbarLayout {
        let (cw_dip, _) = self.renderer.client_size_dip();
        self.core.toolbar_layout(cw_dip)
    }

    fn request_redraw(&self) {
        self.window.request_redraw();
    }

    fn show_toast(&mut self, msg: impl Into<String>) {
        if !self.config.show_toasts {
            return;
        }
        self.show_warning(msg);
    }

    /// Always shown, even when regular confirmation toasts are turned off.
    fn show_warning(&mut self, msg: impl Into<String>) {
        self.set_toast(ToastState::show(msg));
    }

    fn set_toast(&mut self, toast: ToastState) {
        self.timer_toast_expire = Some(Instant::now() + toast.timer());
        self.toast = Some(toast);
        self.request_redraw();
    }

    fn clear_tooltip(&mut self) {
        let had_active = self.active_tooltip.is_some();
        self.pending_tooltip = None;
        self.active_tooltip = None;
        self.timer_tooltip_show = None;
        if had_active {
            self.request_redraw();
        }
    }

    fn update_hover_tooltip(&mut self, next: Option<TooltipState>) {
        if let Some(ref tip) = next {
            let same = self
                .active_tooltip
                .as_ref()
                .is_some_and(|a| a.text == tip.text)
                || self
                    .pending_tooltip
                    .as_ref()
                    .is_some_and(|p| p.text == tip.text);
            if same {
                return;
            }
            self.active_tooltip = None;
            self.pending_tooltip = Some(tip.clone());
            self.timer_tooltip_show = Some(Instant::now() + Duration::from_millis(TOOLTIP_DELAY_MS));
        } else {
            self.clear_tooltip();
        }
    }

    fn update_title(&mut self, force: bool) {
        if force || self.last_titlebar_update.elapsed() >= Duration::from_millis(TITLEBAR_THROTTLE_MS)
        {
            self.window.set_title(&self.format_current_title());
            self.last_titlebar_update = Instant::now();
            self.titlebar_dirty = false;
        } else {
            self.titlebar_dirty = true;
        }
    }

    fn schedule_hq_settle(&mut self) {
        self.interactive_motion = true;
        self.timer_hq_settle = Some(Instant::now() + Duration::from_millis(SETTLE_HQ_DELAY_MS));
    }

    fn refit_if_needed(&mut self) {
        let vp = self.viewport_px();
        self.core.refit_if_needed(vp);
    }

    fn stop_anim_timer(&mut self) {
        self.timer_anim_frame = None;
        self.active_anim = None;
        self.anim_frame_idx = 0;
        self.anim_paused = false;
    }

    fn pause_playback_timers(&mut self) {
        self.timer_anim_frame = None;
        self.timer_slideshow = None;
    }

    fn resume_playback_timers(&mut self) {
        if self.occluded {
            return;
        }
        let now = Instant::now();
        if self.timer_anim_frame.is_none()
            && !self.is_image_covered()
            && let Some(ref anim) = self.active_anim
            && !self.anim_paused
            && !anim.frames.is_empty()
        {
            let delay = anim
                .frames
                .get(self.anim_frame_idx)
                .map_or(16, |f| f.delay_ms.max(16)) as u64;
            self.timer_anim_frame = Some(now + Duration::from_millis(delay));
        }
        if self.timer_slideshow.is_none() && self.slideshow_active && !self.slideshow_paused {
            let ms = self.config.slideshow_interval_ms.max(500) as u64;
            self.timer_slideshow = Some(now + Duration::from_millis(ms));
        }
    }

    fn ensure_histogram_if_hud_open(&mut self) {
        if !self.info_hud_visible {
            return;
        }
        let Some(ref path) = self.current_path else {
            self.cached_histogram = None;
            return;
        };
        if self
            .cached_histogram
            .as_ref()
            .is_some_and(|(p, _)| p == path)
        {
            return;
        }
        let key = self.renderer.current_key().cloned();
        if let Some(hist) = self.core.lookup_histogram(key.as_ref()) {
            let path = path.clone();
            self.cached_histogram = Some((path, hist));
            return;
        }
        if let Some((w, h, bgra)) = self.renderer.read_current_image_bgra() {
            let hist = compute_histogram(&bgra, w, h);
            let path = path.clone();
            self.cached_histogram = Some((path, hist.clone()));
            if let Some(key) = key {
                self.core.remember_histogram(key, hist);
            }
        }
    }

    fn request_visible_thumbnails(&self) {
        if let Some(ov) = &self.overview {
            self.request_overview_thumbnails(ov);
            return;
        }
        let count = self.folder_index.items.len();
        if count == 0 {
            return;
        }
        let ordered = if self.is_gallery_shown() {
            let (cw_dip, ch_dip) = self.renderer.client_size_dip();
            let visible = self.gallery_state.visible_items(count, cw_dip, ch_dip);
            let (Some(first), Some(last)) = (visible.first(), visible.last()) else {
                return;
            };
            prioritize_thumbnail_indices(
                count,
                first.index,
                last.index + 1,
                self.folder_index.current_index,
            )
        } else if let Some(cur) = self.folder_index.current_index {
            directional_scrub_thumb_indices(
                count,
                cur,
                self.last_nav_dir,
                self.config.gallery_overflow,
            )
        } else {
            return;
        };
        if self.is_gallery_shown() {
            let unread: Vec<PathBuf> = ordered
                .iter()
                .take(36)
                .filter_map(|&i| self.folder_index.items.get(i))
                .filter(|p| {
                    !self.rating_cache.contains_key(*p) && !self.unreadable_ratings.contains(*p)
                })
                .cloned()
                .collect();
            self.meta_worker.request_read_batch(unread);
        }
        let missing: Vec<PathBuf> = ordered
            .into_iter()
            .filter_map(|i| self.folder_index.items.get(i))
            .filter(|p| !self.renderer.has_thumbnail(p))
            .cloned()
            .collect();
        if !missing.is_empty() {
            self.thumb_scheduler.request_visible(missing);
        }
    }

    fn sync_gallery_to_active(&mut self) {
        if self.overview.is_some() {
            self.sync_overview();
            return;
        }
        let (cw_dip, _) = self.renderer.client_size_dip();
        let count = self.folder_index.items.len();
        if let Some(cur) = self.folder_index.current_index {
            if self.last_synced_gallery_index != Some(cur) {
                if self.last_synced_gallery_index.is_none() {
                    self.gallery_state.center_on(cur, count, cw_dip);
                } else {
                    self.gallery_state.ensure_visible(cur, count, cw_dip);
                }
                self.last_synced_gallery_index = Some(cur);
            }
        } else {
            self.gallery_state.clamp_scroll(count, cw_dip);
            self.last_synced_gallery_index = None;
        }
        self.request_visible_thumbnails();
    }

    fn prefetch_missing_folder_metadata(&self) {
        self.core.prefetch_missing_folder_metadata(&self.meta_worker);
    }

    fn sync_rejected_hide_timer(&mut self) {
        self.timer_hide_rejected = self.core.next_rejected_hide_deadline();
    }

    fn sync_toast_timer(&mut self) {
        self.timer_toast_expire = self.toast.as_ref().map(|t| Instant::now() + t.timer());
    }

    fn prefetch_viewing_ratings_if_needed(&self) {
        if !self.loading_initial
            && self.overview.is_none()
            && self.config.hide_rejected_viewing
            && self.core.is_hiding_rejected()
        {
            self.prefetch_missing_folder_metadata();
        }
    }

    fn rebuild_gallery_filter_and_search(&mut self) {
        self.core.sync_rejected_hide_to_index();
        if self.folder_index.wants_ratings()
            || (!self.loading_initial && self.core.list_follows_metadata())
        {
            self.prefetch_missing_folder_metadata();
        }
        let was_shown = self.is_gallery_shown();
        let active = self.current_path.clone();
        let c = &mut self.core;
        c.folder_index
            .rebuild_filtered_items(&c.rating_cache, active.as_deref());
        if was_shown != self.is_gallery_shown() {
            self.refit_if_needed();
        }
        self.last_synced_gallery_index = None;
        self.sync_gallery_to_active();
        self.sync_rejected_hide_timer();
        self.update_title(true);
        self.request_redraw();
    }

    /// Starts a background scan of `folder`; results of any older scan are then ignored.
    fn start_folder_scan(&mut self, folder: PathBuf) {
        self.folder_scan_gen = self.folder_scan_gen.wrapping_add(1);
        self.folder_scan_in_flight = true;
        self.folder_scan_pending = false;
        spawn_folder_scan(
            self.proxy.clone(),
            folder,
            (self.config.sort_order(), self.config.videos == ShowVideos::Everywhere),
            self.folder_scan_gen,
        );
    }

    fn sort_menu_layout(&self) -> SortMenuLayout {
        let (client_w_dip, client_h_dip) = self.renderer.client_size_dip();
        self.core.sort_menu_layout(client_w_dip, client_h_dip)
    }

    fn handle_sort_menu_click(&mut self, x_dip: f32, y_dip: f32) {
        let layout = self.sort_menu_layout();
        if let Some(hit) = hit_test_sort_menu(&layout, x_dip, y_dip) {
            if !hit.is_selected(self.config.sort_order()) {
                self.change_sort_order(|c| hit.apply(c));
            }
        } else if !layout.card_rect.contains(x_dip, y_dip) {
            self.sort_menu.close();
            self.request_redraw();
        }
    }

    fn change_sort_order(&mut self, change: impl FnOnce(&mut AppConfig)) {
        self.core.set_sort_order(change);
        if !self.resort_library()
            && let Some(folder) = self.folder_index.folder.clone()
        {
            self.start_folder_scan(folder);
        }
        // The open dropdown already shows the new order.
        if self.sort_menu.open {
            self.request_redraw();
        } else {
            self.show_toast(format!("Sorted by {}", self.config.sort_order().label()));
        }
    }

    /// Drops everything cached for files that another program rewrote, and reloads the image on
    /// screen if it is one of them. Returns whether the folder listing needs rescanning.
    fn reload_changed_files(&mut self, changed: &[PathBuf]) -> bool {
        let fx = self.core.process_changed_files(&self.meta_worker, changed);
        for path in &fx.evict_paths {
            if self.current_path.as_ref() != Some(path) || fx.reload_current.is_some() {
                self.renderer.evict_path(path);
            }
        }
        if let Some(path) = fx.reload_current {
            self.stop_anim_timer();
            self.open_path(path, true);
        } else if fx.redraw {
            self.request_redraw();
        }
        fx.need_folder_rescan
    }

    fn ensure_folder_loaded(&mut self, path: &Path) {
        let Some(parent) = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .or_else(|| std::env::current_dir().ok())
        else {
            return;
        };
        if self.core.activate_in_library(path) {
            self.sync_gallery_to_active();
            return;
        }
        if self.folder_index.folder.as_ref() == Some(&parent) {
            self.folder_index.set_active_path(path);
            self.sync_gallery_to_active();
            return;
        }
        self.load_folder(parent);
    }

    fn load_folder(&mut self, folder: PathBuf) {
        self.core.clear_per_folder_state(&self.meta_worker);
        self.renderer.clear_thumbnails();
        self.folder_index.clear(folder.clone());
        self.start_folder_scan(folder.clone());

        let proxy = self.proxy.clone();
        self.folder_watcher = FolderWatcher::start(
            folder,
            Arc::clone(&self.recent_self_write),
            move |changed| {
                let _ = proxy.send_event(AppUserEvent::FolderDirty(changed));
            },
        );
    }

    fn request_metadata_if_needed(&self, path: &Path) {
        self.core.request_metadata_if_needed(&self.meta_worker, path);
    }

    fn schedule_neighbor_prefetch(&mut self, promote_next_to_vram: bool, rapid_scrub: bool) {
        let lookahead = if rapid_scrub { 8 } else { PREFETCH_AHEAD };
        let neighbors = self.folder_index.prefetch_neighbors_directional(
            lookahead,
            self.last_nav_dir,
            self.config.gallery_overflow,
        );
        let mut candidates = Vec::with_capacity(neighbors.len());
        for (idx, p) in neighbors.iter().enumerate() {
            let mode = self.decode_mode_for(p);
            let key = CacheKey::new(p.clone(), mode);
            if promote_next_to_vram
                && idx == 0
                && !self.renderer.has_vram_cached(&key)
                && self.ram_cache.contains_full(&key)
            {
                if let Some(cached) = self.ram_cache.take(&key) {
                    self.renderer
                        .upload_and_cache(key.clone(), &cached.meta, &cached.bgra, false);
                }
            }
            let want_compact = self.core.preloads_preview(p, mode, idx, rapid_scrub);
            candidates.push(PrefetchCandidate {
                in_vram: self.renderer.has_vram_cached(&key),
                key,
                want_compact,
            });
        }
        let (reqs, mut keep) = self.ram_cache.plan_prefetch(candidates);
        if promote_next_to_vram {
            keep.extend(self.current_path.clone());
            keep.extend(self.hover_load.as_ref().map(|key| key.path.clone()));
            self.ram_cache.retain_neighbors(&keep);
        }
        if !reqs.is_empty() {
            self.scheduler.schedule_prefetch(reqs, self.decode_generation);
        }
    }

    /// Loads what the mouse is on in the strip, if it stays there for a moment.
    fn hovered_image_changed(&mut self) {
        self.core.forget_hovered();
        self.timer_hover_load = self
            .gallery_state
            .hovered_index
            .map(|_| Instant::now() + Duration::from_millis(HOVER_LOAD_DELAY_MS));
    }

    fn open_path(&mut self, path: PathBuf, preserve_camera_for_same_path: bool) {
        self.core.mark_viewer_stepping();
        let same_path = self.current_path.as_deref() == Some(path.as_path());
        if !same_path {
            self.stop_anim_timer();
            self.cached_histogram = None;
        }
        let rapid_scrub = self.core.note_step() && !same_path;

        self.decode_generation = self.decode_generation.wrapping_add(1);
        self.scheduler.set_generation(self.decode_generation);
        let prev_path = self.current_path.clone();
        self.current_path = Some(path.clone());
        self.status_hint = None;
        self.demosaicing_current = false;
        self.ensure_folder_loaded(&path);
        if self
            .core
            .on_viewed_path_changed(prev_path.as_deref(), &path, Instant::now())
        {
            self.rebuild_gallery_filter_and_search();
        } else {
            self.sync_rejected_hide_timer();
        }
        self.request_metadata_if_needed(&path);
        self.refresh_tag_picker();
        if !preserve_camera_for_same_path {
            self.schedule_hq_settle();
        }

        let prev_effective_w = if preserve_camera_for_same_path && same_path {
            self.effective_texture_size().map(|(w, _)| w)
        } else {
            None
        };
        let mode = self.decode_mode_for(&path);
        let key = CacheKey::new(path.clone(), mode);

        if let Some(meta) = self.renderer.activate_vram_cached(&key) {
            let is_animated = meta.is_animated;
            self.current_meta = Some(meta);
            self.loading_initial = false;
            self.prefetch_viewing_ratings_if_needed();
            self.apply_camera_after_switch(prev_effective_w);
            self.ensure_histogram_if_hud_open();
            self.schedule_neighbor_prefetch(false, rapid_scrub);
            self.timer_prefetch_promote =
                Some(Instant::now() + Duration::from_millis(PREFETCH_PROMOTE_DELAY_MS));
            if is_animated && self.active_anim.is_none() {
                spawn_anim_decode(
                    self.proxy.clone(),
                    self.scheduler.generation_handle(),
                    path,
                    self.decode_generation,
                );
            }
            self.update_title(true);
            self.request_redraw();
            return;
        }

        if let Some(decoded) = self.ram_cache.take(&key) {
            let is_prog = decoded.meta.is_progressive_preview;
            let is_animated = decoded.meta.is_animated;
            self.loading_initial = false;
            self.prefetch_viewing_ratings_if_needed();
            let (uw, uh) = if is_prog {
                let dims = self.renderer.upload_progressive_frame(
                    decoded.meta.texture_width,
                    decoded.meta.texture_height,
                    &decoded.bgra,
                );
                if !rapid_scrub {
                    self.scheduler
                        .request_target_full(key.clone(), self.decode_generation);
                }
                dims
            } else {
                let dims = self
                    .renderer
                    .upload_and_cache(key.clone(), &decoded.meta, &decoded.bgra, true);
                if !self.renderer.has_thumbnail(&path) {
                    let thumb = thumbnail_from_decoded(&path, &decoded, self.thumb_scheduler.max_dim());
                    self.renderer.upload_thumbnail(&thumb);
                }
                dims
            };
            let mut meta = decoded.meta.clone();
            meta.texture_width = uw;
            meta.texture_height = uh;
            self.current_meta = Some(meta);
            if self.info_hud_visible {
                let hist = compute_histogram(
                    &decoded.bgra,
                    decoded.meta.texture_width,
                    decoded.meta.texture_height,
                );
                self.cached_histogram = Some((path.clone(), hist.clone()));
                if !is_prog {
                    self.core.remember_histogram(key, hist);
                }
            }
            self.apply_camera_after_switch(prev_effective_w);
            self.schedule_neighbor_prefetch(false, rapid_scrub);
            self.timer_prefetch_promote =
                Some(Instant::now() + Duration::from_millis(PREFETCH_PROMOTE_DELAY_MS));
            if is_animated {
                spawn_anim_decode(
                    self.proxy.clone(),
                    self.scheduler.generation_handle(),
                    path,
                    self.decode_generation,
                );
            }
            self.update_title(true);
            self.request_redraw();
            return;
        }

        self.scheduler.clear_prefetch();
        if mode == DecodeMode::RawDemosaic {
            self.demosaicing_current = true;
            self.show_toast("Demosaicing RAW…");
        }
        if rapid_scrub && mode == DecodeMode::FastPreview {
            let showed_thumb = self.renderer.activate_thumbnail_as_preview(&path);
            if let Some((tw, th, has_alpha)) = showed_thumb {
                self.loading_initial = false;
                self.current_meta = Some(ImageMeta::thumbnail_preview(&path, tw, th, has_alpha));
                self.apply_camera_after_switch(None);
            }
            if has_fast_scrub_preview(&path) {
                self.scheduler
                    .request_target_compact(key, self.decode_generation);
            } else if showed_thumb.is_none() {
                self.scheduler.request_target(key, self.decode_generation);
            }
        } else {
            self.scheduler.request_target(key, self.decode_generation);
        }
        self.timer_prefetch_promote =
            Some(Instant::now() + Duration::from_millis(PREFETCH_PROMOTE_DELAY_MS));
        self.update_title(true);
        self.request_redraw();
    }

    fn apply_camera_after_switch(&mut self, prev_effective_w: Option<u32>) {
        let vp = self.viewport_px();
        self.core.apply_camera_after_switch(prev_effective_w, vp);
    }

    fn handle_decode_event(&mut self, event: DecodeEvent) {
        let wanted_key = self.current_cache_key();
        let is_current_wanted = wanted_key.as_ref() == Some(&event.key);
        if event.is_progressive && event.result.is_err() {
            self.ram_cache.note_no_compact(event.key.path);
            // Plan again with full decodes, unless the image on screen is still loading.
            if wanted_key.is_some() && self.renderer.current_key() == wanted_key.as_ref() {
                let rapid = self.last_open_time.elapsed()
                    < Duration::from_millis(RAPID_SCRUB_WINDOW_MS);
                self.schedule_neighbor_prefetch(false, rapid);
            }
            return;
        }
        if let Ok(ref decoded) = event.result {
            self.ram_cache.note_decoded(&event.key, decoded);
        }
        if !is_current_wanted {
            if let Ok(decoded) = event.result {
                let pinned = self.current_cache_key();
                self.ram_cache.insert(event.key, decoded, pinned.as_ref());
            }
            return;
        }
        if !event.is_target && event.result.is_err() {
            return;
        }
        // The full image is already on screen: a compact prefetch or duplicate decode finishing
        // late must not replace it with a low-resolution preview.
        if self.renderer.current_key() == Some(&event.key) {
            return;
        }

        match event.result {
            Ok(decoded) => {
                let same_displayed_prog = self
                    .current_meta
                    .as_ref()
                    .is_some_and(|m| m.is_progressive_preview);
                let prev_effective_w = if same_displayed_prog || event.key.mode == DecodeMode::RawDemosaic {
                    self.effective_texture_size().map(|(w, _)| w)
                } else {
                    None
                };
                let is_prog = event.is_progressive || decoded.meta.is_progressive_preview;
                self.loading_initial = false;
                self.prefetch_viewing_ratings_if_needed();
                self.status_hint = None;

                let (uw, uh) = if is_prog {
                    let dims = self.renderer.upload_progressive_frame(
                        decoded.meta.texture_width,
                        decoded.meta.texture_height,
                        &decoded.bgra,
                    );
                    self.schedule_neighbor_prefetch(false, true);
                    dims
                } else {
                    self.demosaicing_current = false;
                    let dims = self.renderer.upload_and_cache(
                        event.key.clone(),
                        &decoded.meta,
                        &decoded.bgra,
                        true,
                    );
                    if !self.renderer.has_thumbnail(&event.key.path) {
                        let thumb = thumbnail_from_decoded(
                            &event.key.path,
                            &decoded,
                            self.thumb_scheduler.max_dim(),
                        );
                        self.renderer.upload_thumbnail(&thumb);
                    }
                    self.schedule_neighbor_prefetch(false, false);
                    if decoded.meta.is_animated && self.active_anim.is_none() {
                        spawn_anim_decode(
                            self.proxy.clone(),
                            self.scheduler.generation_handle(),
                            event.key.path.clone(),
                            self.decode_generation,
                        );
                    }
                    dims
                };
                let mut meta = decoded.meta.clone();
                meta.texture_width = uw;
                meta.texture_height = uh;
                self.current_meta = Some(meta);
                if self.info_hud_visible {
                    let hist = compute_histogram(
                        &decoded.bgra,
                        decoded.meta.texture_width,
                        decoded.meta.texture_height,
                    );
                    self.cached_histogram = Some((event.key.path.clone(), hist.clone()));
                    if !is_prog {
                        self.core.remember_histogram(event.key, hist);
                    }
                }
                self.apply_camera_after_switch(prev_effective_w);
                self.update_title(true);
                self.request_redraw();
            }
            Err(err) => {
                self.demosaicing_current = false;
                self.loading_initial = false;
                self.renderer.clear_image();
                self.current_meta = None;
                self.status_hint = Some(err);
                self.update_title(true);
                self.request_redraw();
            }
        }
    }

    fn apply_metadata_edit(&mut self, edit: RatingEdit) {
        let busy = self.file_op_thread.is_some();
        match self
            .core
            .apply_single_rating_edit(&self.meta_worker, edit, busy)
        {
            SingleRatingOutcome::NoChange => {}
            SingleRatingOutcome::Toast(msg) => self.show_toast(msg),
            SingleRatingOutcome::Warning(msg) => self.show_warning(msg),
            SingleRatingOutcome::Applied {
                toast,
                rebuild_filter,
                auto_advance,
            } => {
                if rebuild_filter {
                    self.rebuild_gallery_filter_and_search();
                } else {
                    self.sync_rejected_hide_timer();
                }
                self.show_toast(toast.text);
                self.update_title(true);
                if auto_advance {
                    self.handle_action(Action::NextImage);
                }
                self.request_redraw();
            }
        }
    }

    fn apply_popup_outcome(&mut self, outcome: PopupOutcome) {
        match outcome {
            PopupOutcome::Redraw => self.request_redraw(),
            PopupOutcome::Edit(edit) if self.edits_selection() => {
                self.rate_overview_selection(edit)
            }
            PopupOutcome::Edit(edit) => self.apply_metadata_edit(edit),
            PopupOutcome::RebuildFilter => self.rebuild_gallery_filter_and_search(),
            PopupOutcome::PickFolder(op) => {
                self.request_redraw();
                self.pick_folder_for(op);
            }
            PopupOutcome::AskFolder(title, start) => {
                if let Some(folder) = pick_folder_dialog(title, start.as_deref()) {
                    let outcome = self.core.folder_chosen(folder);
                    self.apply_popup_outcome(outcome);
                }
                self.request_redraw();
            }
            PopupOutcome::FileOp(op) => {
                self.request_redraw();
                self.start_file_op(op);
            }
            PopupOutcome::RebuildAndToast(message) => {
                self.rebuild_gallery_filter_and_search();
                self.show_toast(message);
                self.update_title(true);
            }
            PopupOutcome::Toast(message) => self.show_toast(message),
            PopupOutcome::Reveal(path) => self.reveal(path),
            PopupOutcome::CopyPath(path) => {
                let ok = self.clipboard.copy_paths(std::slice::from_ref(&path));
                self.show_toast(if ok { "Path copied" } else { "Clipboard copy failed" });
            }
            PopupOutcome::UndoToast(message) => self.set_toast(ToastState::with_undo(message)),
            PopupOutcome::ChangeTags => {
                let busy = self.file_op_thread.is_some();
                let message = self.core.change_tags(&self.meta_worker, busy);
                self.rebuild_gallery_filter_and_search();
                self.show_toast(message);
                self.update_title(true);
            }
            PopupOutcome::UndoHiddenRejected(paths) => {
                let busy = self.file_op_thread.is_some();
                let message = self.core.undo_hidden_rejected(&self.meta_worker, paths, busy);
                self.rebuild_gallery_filter_and_search();
                self.show_toast(message);
                self.update_title(true);
            }
            PopupOutcome::SaveTurnsAndClose => {
                let busy = self.file_op_thread.is_some();
                let (done, message) = self.core.save_turns_and_close(&self.meta_worker, busy);
                self.should_close = done;
                self.show_toast(message);
            }
            PopupOutcome::Close => self.should_close = true,
        }
    }

    /// Key press while a popup, the Properties tag input, or the search bar has the focus.
    fn handle_text_key(&mut self, key: &TextKey, code: KeyCode) {
        if self.core.is_popup_open() {
            let outcome = self.core.popup_key(key);
            self.apply_popup_outcome(outcome);
            return;
        }
        if self.core.has_properties_text_focus() {
            let outcome = self.core.properties_text_key(key);
            self.apply_popup_outcome(outcome);
            return;
        }
        match self.core.search_bar_key(key) {
            SearchKeyOutcome::Redraw => self.request_redraw(),
            SearchKeyOutcome::RebuildFilter => self.rebuild_gallery_filter_and_search(),
            SearchKeyOutcome::Open(path) => self.open_path(path, false),
            SearchKeyOutcome::Step(action) => self.handle_action(action),
            SearchKeyOutcome::ToResults => {
                self.handle_overview_key(code);
            }
        }
    }

    /// The editing key `code` stands for in a text field; `None` for characters and shortcuts.
    fn text_key(&mut self, code: KeyCode) -> Option<TextKey> {
        let ctrl = self.modifiers.control_key();
        let only_ctrl = ctrl && !self.modifiers.shift_key() && !self.modifiers.alt_key();
        Some(match code {
            KeyCode::Backspace => TextKey::Backspace { word: ctrl },
            KeyCode::Enter | KeyCode::NumpadEnter => TextKey::Enter,
            KeyCode::Escape => TextKey::Escape,
            KeyCode::End => TextKey::End,
            KeyCode::Home => TextKey::Home,
            KeyCode::ArrowLeft => TextKey::Left,
            KeyCode::ArrowUp => TextKey::Up,
            KeyCode::ArrowRight => TextKey::Right,
            KeyCode::ArrowDown => TextKey::Down,
            KeyCode::Delete => TextKey::Delete,
            KeyCode::KeyA if only_ctrl => TextKey::SelectAll,
            KeyCode::KeyV if only_ctrl => TextKey::Insert(self.clipboard.read_text()?),
            _ => return None,
        })
    }

    fn undo_current_metadata(&mut self) {
        let busy = self.file_op_thread.is_some();
        match self.core.undo_single_rating(&self.meta_worker, busy) {
            UndoSingleOutcome::NoChange => {
                if !busy && self.pending_file_op.is_none() && self.current_path.is_some() {
                    self.show_toast("Nothing to undo");
                }
            }
            UndoSingleOutcome::Undone {
                toast,
                rebuild_filter,
            } => {
                if rebuild_filter {
                    self.rebuild_gallery_filter_and_search();
                } else {
                    self.sync_rejected_hide_timer();
                }
                self.show_toast(toast.text);
                self.update_title(true);
                self.request_redraw();
            }
        }
    }

    fn mutate_user_transform(&mut self, f: impl FnOnce(&mut ViewTransform)) {
        let Some(path) = self.current_path.clone() else {
            return;
        };
        let entry = self
            .user_transforms
            .entry(path)
            .or_insert(ViewTransform::IDENTITY);
        f(entry);
        self.refit_if_needed();
        self.update_title(true);
        self.request_redraw();
    }

    fn handle_toolbar_click(&mut self, icon: ToolbarIcon, btn_right_dip: f32) {
        match icon {
            ToolbarIcon::Prev => self.handle_action(Action::PrevImage),
            ToolbarIcon::Next => self.handle_action(Action::NextImage),
            ToolbarIcon::RotateCcw => self.handle_action(Action::RotateCcw),
            ToolbarIcon::RotateCw => self.handle_action(Action::RotateCw),
            ToolbarIcon::FlipH => self.handle_action(Action::FlipHorizontal),
            ToolbarIcon::FlipV => self.handle_action(Action::FlipVertical),
            ToolbarIcon::Fit => self.handle_action(Action::ZoomFit),
            ToolbarIcon::Zoom100 => self.handle_action(Action::Zoom100),
            ToolbarIcon::Checkerboard => self.handle_action(Action::ToggleCheckerboard),
            ToolbarIcon::RawDemosaic => self.handle_action(Action::ToggleRawDemosaic),
            ToolbarIcon::Gallery => self.handle_action(Action::ToggleGallery),
            ToolbarIcon::Browse => self.handle_action(Action::ToggleBrowse),
            ToolbarIcon::Filter => self.handle_action(Action::ToggleFilterMenu),
            ToolbarIcon::Sort => self.handle_action(Action::ToggleSortMenu),
            ToolbarIcon::Overview => self.handle_action(Action::ToggleOverview),
            ToolbarIcon::Library => self.handle_action(Action::ToggleLibrary),
            ToolbarIcon::Reveal => self.handle_action(Action::RevealInExplorer),
            ToolbarIcon::OpenFile => self.handle_action(Action::OpenFile),
            ToolbarIcon::Menu => {
                let entries = self.core.main_menu();
                self.show_menu(entries, btn_right_dip - 260.0, TOOLBAR_HEIGHT_DIP + 2.0);
            }
        }
    }

    fn show_menu(&mut self, entries: Vec<MenuEntry>, x_dip: f32, y_dip: f32) {
        let (w, h) = self.renderer.client_size_dip();
        self.popup_menu = Some(layout_popup_menu(entries, x_dip, y_dip, w, h));
        self.clear_tooltip();
        self.request_redraw();
    }

    fn handle_menu_command(&mut self, cmd: MenuCommand) {
        match cmd {
            MenuCommand::Action(action) => self.handle_action(action),
            MenuCommand::OpenWith => {
                if let Some(p) = self.current_path.clone() {
                    let proxy = self.proxy.clone();
                    open_with_dialog(p, move |res| {
                        if let Err(e) = res {
                            let _ = proxy.send_event(AppUserEvent::Toast(e));
                        }
                    });
                }
            }
            MenuCommand::OpenSelected => self.open_overview_selection(),
            MenuCommand::SelectAll => self.overview_select_all(),
            MenuCommand::CopyTo => self.pick_transfer_folder(true),
            MenuCommand::Library(command) => {
                let outcome = self.core.library_command(command);
                self.apply_popup_outcome(outcome);
            }
        }
    }

    fn export_config(&mut self) {
        if let Some(p) = export_config_dialog() {
            match self.core.export_backup_to_path(&p) {
                Ok(msg) => self.show_toast(msg),
                Err(e) => self.show_toast(format!("Export failed: {e}")),
            }
        }
    }

    fn import_config(&mut self) {
        if let Some(p) = import_config_dialog() {
            match self.core.import_backup_from_path(&p) {
                Ok((rescan, msg)) => {
                    self.rebuild_gallery_filter_and_search();
                    if rescan
                        && let Some(folder) = self.folder_index.folder.clone()
                    {
                        self.start_folder_scan(folder);
                    }
                    self.sync_single_instance_server();
                    self.save_config();
                    if self.slideshow_active && !self.slideshow_paused && !self.occluded {
                        let ms = self.config.slideshow_interval_ms.max(500) as u64;
                        self.timer_slideshow =
                            Some(Instant::now() + Duration::from_millis(ms));
                    }
                    self.refit_if_needed();
                    self.sync_gallery_to_active();
                    self.relayout_overview();
                    self.show_toast(msg);
                    self.update_title(true);
                    self.request_redraw();
                }
                Err(e) => self.show_toast(format!("Import failed: {e}")),
            }
        }
    }

    fn handle_settings_click(&mut self, x_dip: f32, y_dip: f32) {
        let (cw_dip, ch_dip) = self.renderer.client_size_dip();
        let out = self.core.settings_press(cw_dip, ch_dip, x_dip, y_dip);
        if out.sync_single_instance {
            self.sync_single_instance_server();
        }
        if out.reschedule_prefetch {
            self.schedule_neighbor_prefetch(false, false);
        }
        if out.update_slideshow_timer
            && self.slideshow_active
            && !self.slideshow_paused
            && !self.occluded
        {
            let ms = self.config.slideshow_interval_ms.max(500) as u64;
            self.timer_slideshow = Some(Instant::now() + Duration::from_millis(ms));
        }
        if out.refit {
            self.refit_if_needed();
        }
        if out.sync_gallery {
            self.sync_gallery_to_active();
        }
        if out.rebuild_filter {
            self.rebuild_gallery_filter_and_search();
        }
        if out.rescan_folder
            && let Some(folder) = self.folder_index.folder.clone()
        {
            self.start_folder_scan(folder);
        }
        if out.relayout_overview {
            self.relayout_overview();
        }
        if let Some(msg) = out.toast {
            self.show_toast(msg);
        }
        if out.update_title {
            self.update_title(true);
        }
        if let Some(platform) = out.platform_hit {
            match platform {
                SettingsHit::RegisterDefaultApp => {
                    let proxy = self.proxy.clone();
                    register_default_app_async(move |res| {
                        let msg = match res {
                            Ok(()) => "Registered imgview.desktop".to_string(),
                            Err(e) => e,
                        };
                        let _ = proxy.send_event(AppUserEvent::Toast(msg));
                    });
                }
                SettingsHit::UnregisterDefaultApp => {
                    let proxy = self.proxy.clone();
                    unregister_default_app_async(move |res| {
                        let msg = match res {
                            Ok(()) => "Removed imgview.desktop".to_string(),
                            Err(e) => e,
                        };
                        let _ = proxy.send_event(AppUserEvent::Toast(msg));
                    });
                }
                SettingsHit::ExportConfig => self.export_config(),
                SettingsHit::ImportConfig => self.import_config(),
                _ => {}
            }
        }
        self.request_redraw();
    }

    fn handle_action(&mut self, action: Action) {
        if self.compare.is_some() {
            let size = self.window_size();
            let outcome = self.core.compare_action(&self.meta_worker, action, size);
            if self.apply_compare_outcome(outcome) {
                return;
            }
        }
        if action == Action::UndoMetadata
            && let Some(outcome) = self.core.undo_from_toast()
        {
            self.apply_popup_outcome(outcome);
            return;
        }
        if action == Action::UndoMetadata
            && let Some(op) = self.core.undo_file_op()
        {
            self.start_file_op(op);
            return;
        }
        if action == Action::UndoMetadata
            && let Some(outcome) = self.core.undo_tags()
        {
            self.apply_popup_outcome(outcome);
            return;
        }
        if self.edits_selection() && self.handle_overview_action(action) {
            return;
        }
        match action {
            Action::ToggleOverview | Action::ToggleLibrary => self.change_view(action),
            Action::ToggleFoldersPanel => {
                self.core.toggle_panel(PanelId::Folders);
                self.relayout_overview();
            }
            Action::TogglePropertiesPanel => {
                self.core.toggle_panel(PanelId::Properties);
                if self.overview.is_some() {
                    self.relayout_overview();
                } else {
                    self.refit_if_needed();
                    self.request_redraw();
                }
            }
            Action::ToggleAllPanels => {
                if self.core.toggle_all_panels() {
                    if self.overview.is_some() {
                        self.relayout_overview();
                    } else {
                        self.refit_if_needed();
                        self.request_redraw();
                    }
                }
            }
            Action::NextFolder | Action::PrevFolder => {
                if self
                    .core
                    .cycle_library_folder(action == Action::NextFolder, self.key_auto_repeat)
                {
                    self.update_title(true);
                    self.request_redraw();
                }
            }
            Action::Compare => self.open_compare(),
            Action::FindIdentical | Action::FindSimilar => {
                if self.overview.is_none() {
                    self.open_overview();
                }
                let message = self.core.find_duplicates(action == Action::FindSimilar);
                self.show_toast(message);
            }
            Action::SelectExtraCopies => {
                self.core.select_extra_copies();
                self.request_redraw();
            }
            Action::RenameFiles => {
                if let Err(message) = self.core.open_rename() {
                    self.show_toast(message);
                }
                self.request_redraw();
            }
            Action::Export => {
                if let Err(message) = self.core.open_export() {
                    self.show_toast(message);
                }
                self.request_redraw();
            }
            Action::ImportPhotos => self.open_import(),
            Action::TogglePairs => {
                let message = self.core.toggle_pairs();
                self.rebuild_gallery_filter_and_search();
                self.show_toast(message);
                self.update_title(true);
            }
            Action::ToggleBursts => {
                let message = self.core.toggle_bursts();
                self.rebuild_gallery_filter_and_search();
                self.show_toast(message);
            }
            Action::ToggleShowRejected => {
                if let Some(message) = self.core.toggle_show_rejected() {
                    self.rebuild_gallery_filter_and_search();
                    self.show_toast(message);
                }
            }
            Action::ToggleStack => self.toggle_stack(None),
            Action::MoveToFolder => self.pick_transfer_folder(false),
            Action::NextImage => {
                self.last_nav_dir = 1;
                let overflow = self.config.gallery_overflow;
                if let Some(p) = self.folder_index.step(1, overflow) {
                    self.open_path(p, false);
                }
            }
            Action::PrevImage => {
                self.last_nav_dir = -1;
                let overflow = self.config.gallery_overflow;
                if let Some(p) = self.folder_index.step(-1, overflow) {
                    self.open_path(p, false);
                }
            }
            Action::FirstImage => {
                self.last_nav_dir = 1;
                if let Some(p) = self.folder_index.jump_to(0) {
                    self.open_path(p, false);
                }
            }
            Action::LastImage => {
                self.last_nav_dir = -1;
                let last = self.folder_index.items.len().saturating_sub(1);
                if let Some(p) = self.folder_index.jump_to(last) {
                    self.open_path(p, false);
                }
            }
            Action::StepForwardBatch => {
                self.last_nav_dir = 1;
                let overflow = self.config.gallery_overflow;
                if let Some(p) = self.folder_index.step(10, overflow) {
                    self.open_path(p, false);
                }
            }
            Action::StepBackBatch => {
                self.last_nav_dir = -1;
                let overflow = self.config.gallery_overflow;
                if let Some(p) = self.folder_index.step(-10, overflow) {
                    self.open_path(p, false);
                }
            }
            Action::ZoomFit => {
                self.camera.fit_mode = true;
                self.refit_if_needed();
                self.update_title(true);
                self.request_redraw();
            }
            Action::Zoom100 => {
                self.camera.set_100_percent();
                self.update_title(true);
                self.request_redraw();
            }
            Action::ZoomIn => {
                let vp = self.viewport_px();
                let (cx, cy) = vp.center();
                self.camera.zoom_at_cursor(cx, cy, 1.25, vp);
                self.schedule_hq_settle();
                self.update_title(false);
                self.request_redraw();
            }
            Action::ZoomOut => {
                let vp = self.viewport_px();
                let (cx, cy) = vp.center();
                self.camera.zoom_at_cursor(cx, cy, 0.8, vp);
                self.schedule_hq_settle();
                self.update_title(false);
                self.request_redraw();
            }
            Action::RotateCcw => self.mutate_user_transform(|t| t.rotate_ccw()),
            Action::RotateCw => self.mutate_user_transform(|t| t.rotate_cw()),
            Action::FlipHorizontal => self.mutate_user_transform(|t| t.toggle_flip_h()),
            Action::FlipVertical => self.mutate_user_transform(|t| t.toggle_flip_v()),
            Action::Rate1
            | Action::Rate2
            | Action::Rate3
            | Action::Rate4
            | Action::Rate5
            | Action::ClearRating
            | Action::ToggleAccept
            | Action::ToggleReject
            | Action::LabelRed
            | Action::LabelYellow
            | Action::LabelGreen
            | Action::LabelBlue
            | Action::LabelPurple => {
                if let Some(edit) = RatingEdit::from_action(action) {
                    self.apply_metadata_edit(edit);
                }
            }
            Action::EditTags => {
                if let Some(message) = self.core.toggle_tag_editor(&self.meta_worker) {
                    self.show_toast(message);
                }
                self.request_redraw();
            }
            Action::AddToAlbum => {
                if let Some(message) = self.core.toggle_album_picker() {
                    self.show_toast(message);
                }
                self.request_redraw();
            }
            Action::UndoMetadata => self.undo_current_metadata(),
            Action::ToggleRawDemosaic => {
                let Some(path) = self.current_path.clone() else {
                    return;
                };
                if !is_raw_extension(&path) {
                    return;
                }
                if !self.raw_demosaic_toggled.remove(&path) {
                    self.raw_demosaic_toggled.insert(path.clone());
                }
                self.open_path(path, true);
            }
            Action::ToggleGallery => {
                if self.fullscreen {
                    self.fullscreen_gallery_override = !self.fullscreen_gallery_override;
                } else {
                    self.config.gallery_visible = !self.config.gallery_visible;
                    self.save_config();
                }
                self.refit_if_needed();
                self.sync_gallery_to_active();
                self.request_redraw();
            }
            Action::ToggleToolbar => {
                self.core.toggle_toolbar();
                self.refit_if_needed();
                self.relayout_overview();
                self.request_redraw();
            }
            Action::ToggleSearch => {
                self.filter_menu.open = false;
                self.filter_menu.hovered_hit = None;
                self.sort_menu.close();
                let was_shown = self.is_gallery_shown();
                if self.search_bar.open && self.search_bar.focused && self.search_bar.query.is_empty()
                {
                    self.search_bar.close_and_clear();
                    self.folder_index.search_query.clear();
                    self.rebuild_gallery_filter_and_search();
                } else {
                    self.search_bar.open_and_focus();
                    if was_shown != self.is_gallery_shown() {
                        self.refit_if_needed();
                    }
                    self.sync_gallery_to_active();
                    self.request_redraw();
                }
            }
            Action::ToggleBrowse => {
                self.core.toggle_browse(&self.meta_worker);
                if self.overview.is_some() {
                    self.relayout_overview();
                } else {
                    self.request_redraw();
                }
            }
            Action::ToggleFilterMenu => {
                self.filter_menu.open = !self.filter_menu.open;
                self.filter_menu.hovered_hit = None;
                if self.filter_menu.open {
                    self.sort_menu.close();
                    self.search_bar.focused = false;
                    self.search_bar.select_all = false;
                    self.prefetch_missing_folder_metadata();
                }
                self.request_redraw();
            }
            Action::ToggleSortMenu => {
                let open = !self.sort_menu.open;
                self.sort_menu.close();
                self.sort_menu.open = open;
                if open {
                    self.filter_menu.open = false;
                    self.filter_menu.hovered_hit = None;
                    self.search_bar.focused = false;
                    self.search_bar.select_all = false;
                }
                self.request_redraw();
            }
            Action::ReverseSort => {
                self.change_sort_order(|c| c.sort_descending = !c.sort_descending)
            }
            Action::ClearFilters => {
                let had_any = self.core.clear_filters();
                self.rebuild_gallery_filter_and_search();
                if had_any {
                    self.show_toast("Cleared all filters");
                }
            }
            Action::ToggleCheckerboard => {
                self.config.checkerboard_transparency = !self.config.checkerboard_transparency;
                self.save_config();
                self.request_redraw();
            }
            Action::ToggleFullscreen => {
                self.core.toggle_fullscreen();
                if self.fullscreen {
                    self.window.set_fullscreen(Some(Fullscreen::Borderless(None)));
                } else {
                    self.window.set_fullscreen(None);
                }
                self.refit_if_needed();
                self.relayout_overview();
                self.request_redraw();
            }
            Action::ToggleAlwaysOnTop => {
                self.always_on_top = !self.always_on_top;
                self.window.set_window_level(if self.always_on_top {
                    WindowLevel::AlwaysOnTop
                } else {
                    WindowLevel::Normal
                });
                self.show_toast(if self.always_on_top {
                    "Always on Top enabled"
                } else {
                    "Always on Top disabled"
                });
            }
            Action::ToggleInfoHud => {
                self.info_hud_visible = !self.info_hud_visible;
                if self.info_hud_visible {
                    self.ensure_histogram_if_hud_open();
                } else {
                    self.cached_histogram = None;
                }
                self.request_redraw();
            }
            Action::ToggleSlideshow => {
                self.slideshow_active = !self.slideshow_active;
                self.slideshow_paused = false;
                if self.slideshow_active {
                    let ms = self.config.slideshow_interval_ms.max(500) as u64;
                    if !self.occluded {
                        self.timer_slideshow = Some(Instant::now() + Duration::from_millis(ms));
                    }
                    self.show_toast(format!("Slideshow started ({:.1}s)", ms as f64 / 1000.0));
                } else {
                    self.timer_slideshow = None;
                    self.show_toast("Slideshow stopped");
                }
            }
            Action::TogglePlayPause => {
                if self.active_anim.is_some() {
                    self.anim_paused = !self.anim_paused;
                    if self.anim_paused {
                        self.timer_anim_frame = None;
                    } else if !self.occluded {
                        self.timer_anim_frame = Some(Instant::now() + Duration::from_millis(16));
                    }
                    self.show_toast(if self.anim_paused { "Animation paused" } else { "Animation playing" });
                } else if self.slideshow_active {
                    self.slideshow_paused = !self.slideshow_paused;
                    if self.slideshow_paused {
                        self.timer_slideshow = None;
                        self.show_toast("Slideshow paused");
                    } else {
                        if !self.occluded {
                            self.timer_slideshow = Some(
                                Instant::now()
                                    + Duration::from_millis(self.config.slideshow_interval_ms.max(500) as u64),
                            );
                        }
                        self.show_toast("Slideshow resumed");
                    }
                } else {
                    self.handle_action(Action::NextImage);
                }
            }
            Action::CopyImage => {
                if let (Some(meta), Some((w, h, bgra))) = (
                    self.current_meta.as_ref(),
                    self.renderer.read_current_image_bgra(),
                ) {
                    let ok = self.clipboard.copy_image(
                        w,
                        h,
                        &bgra,
                        meta.has_alpha,
                        self.combined_transform(),
                    );
                    self.show_toast(if ok { "Image copied" } else { "Clipboard copy failed" });
                }
            }
            Action::CopyPath => {
                if let Some(p) = self.current_path.clone() {
                    let ok = self.clipboard.copy_paths(std::slice::from_ref(&p));
                    self.show_toast(if ok { "Path copied" } else { "Clipboard copy failed" });
                }
            }
            Action::DeleteToRecycleBin => {
                if self.current_path.is_some()
                    && let Some(paths) = self.file_op_targets()
                {
                    self.start_file_op(self.file_op(FileOpKind::Recycle, paths));
                }
            }
            Action::FileProperties => {
                if let Some(p) = self.current_path.clone() {
                    self.show_properties_of(p);
                }
            }
            Action::RevealInExplorer => {
                if let Some(p) = self.current_path.clone() {
                    self.reveal(p);
                }
            }
            Action::OpenFile => {
                if let Some(p) = open_image_dialog() {
                    self.close_overview(None);
                    self.open_path(p, false);
                }
            }
            Action::OpenSettings => {
                self.core.toggle_settings();
                let opening = self.settings.open;
                if opening {
                    self.dragging = false;
                    self.gallery_drag = None;
                    self.gallery_state.scrollbar_dragging = false;
                    self.popup_menu = None;
                    self.hovered_toolbar = None;
                    self.gallery_state.hovered_index = None;
                    self.gallery_state.scrollbar_hovered = false;
                }
                self.clear_tooltip();
                self.request_redraw();
            }
            Action::CloseWindow => {
                self.should_close = true;
            }
            Action::SaveRotations => {
                let busy = self.file_op_thread.is_some();
                let message = self.core.save_turns(&self.meta_worker, busy);
                self.show_toast(message);
            }
        }
    }

    fn show_properties_of(&self, path: PathBuf) {
        let proxy = self.proxy.clone();
        show_file_properties(path, move |res| {
            if let Err(e) = res {
                let _ = proxy.send_event(AppUserEvent::Toast(e));
            }
        });
    }

    fn reveal(&self, path: PathBuf) {
        let proxy = self.proxy.clone();
        reveal_in_file_manager(
            path,
            self.config.file_manager,
            self.config.rustyfiles_path.clone(),
            move |res| {
                let msg = match res {
                    Ok(name) => format!("Revealed in {name}"),
                    Err(e) => e,
                };
                let _ = proxy.send_event(AppUserEvent::Toast(msg));
            },
        );
    }

    fn process_timers(&mut self) -> Option<Instant> {
        let now = Instant::now();

        if self.timer_hq_settle.is_some_and(|t| now >= t) {
            self.timer_hq_settle = None;
            self.interactive_motion = false;
            self.request_redraw();
        }
        if self.timer_toast_expire.is_some_and(|t| now >= t) {
            self.timer_toast_expire = None;
            self.toast = None;
            self.request_redraw();
        }
        if self.timer_tooltip_show.is_some_and(|t| now >= t) {
            self.timer_tooltip_show = None;
            if let Some(tip) = self.pending_tooltip.take() {
                self.active_tooltip = Some(tip);
                self.request_redraw();
            }
        }
        if self.timer_hover_load.is_some_and(|t| now >= t) {
            self.timer_hover_load = None;
            if let Some(key) = self.core.hovered_to_load()
                && !self.renderer.has_vram_cached(&key)
            {
                self.scheduler.load_ahead(key, self.decode_generation);
            }
        }
        if self.timer_drag.is_some_and(|t| now >= t) {
            let (w, h) = self.renderer.client_size_dip();
            let mut redraw = self.core.drag_tick(w, h, self.modifiers.control_key());
            if self.core.marquee_tick(w, h) {
                self.request_visible_thumbnails();
                redraw = true;
            }
            if redraw {
                self.request_redraw();
            }
            self.timer_drag = (self.core.is_dragging_images() || self.core.is_marquee_selecting())
                .then(|| now + drag::TICK);
        }
        if self.timer_prefetch_promote.is_some_and(|t| now >= t) {
            self.timer_prefetch_promote = None;
            if self
                .current_meta
                .as_ref()
                .is_some_and(|m| m.is_progressive_preview)
                && let Some(key) = self.current_cache_key()
            {
                self.scheduler
                    .request_target_full(key, self.decode_generation);
            }
            self.schedule_neighbor_prefetch(true, false);
            if self.core.settle_viewer_properties() {
                self.request_redraw();
            }
        }
        if self.timer_hide_rejected.is_some_and(|t| now >= t) {
            self.timer_hide_rejected = None;
            let changed = self.core.poll_rejected_hide(now);
            self.sync_rejected_hide_timer();
            if changed {
                self.sync_toast_timer();
                self.last_synced_gallery_index = None;
                self.sync_gallery_to_active();
                self.update_title(true);
                self.request_redraw();
            }
        }
        if self.timer_filter_rebuild.is_some_and(|t| now >= t) {
            self.timer_filter_rebuild = None;
            if let Some(ov) = self.overview.as_mut() {
                ov.rebuild_due = false;
                self.request_redraw();
            }
            if self.overview.is_some()
                || self.folder_index.wants_ratings()
                || (!self.loading_initial && self.core.list_follows_metadata())
            {
                self.prefetch_missing_folder_metadata();
            }
            if self.core.list_follows_metadata() {
                self.rebuild_gallery_filter_and_search();
            }
        }
        if self.timer_slideshow.is_some_and(|t| now >= t) {
            if self.slideshow_active && !self.slideshow_paused && !self.occluded {
                if !self.settings.open && self.folder_index.items.len() > 1 {
                    if let Some(next_path) = self.folder_index.step(1, true) {
                        self.last_nav_dir = 1;
                        self.open_path(next_path, false);
                    }
                }
                self.timer_slideshow = Some(
                    now + Duration::from_millis(self.config.slideshow_interval_ms.max(500) as u64),
                );
            } else {
                self.timer_slideshow = None;
            }
        }
        if self.timer_anim_frame.is_some_and(|t| now >= t) {
            let next_info = if !self.occluded
                && !self.core.is_image_covered()
                && !self.core.anim_paused
                && let Some(ref anim) = self.core.active_anim
                && !anim.frames.is_empty()
            {
                let next_idx = (self.core.anim_frame_idx + 1) % anim.frames.len();
                let frame = &anim.frames[next_idx];
                let (uw, uh) = self
                    .renderer
                    .upload_ephemeral_frame(anim.width, anim.height, &frame.bgra);
                Some((next_idx, frame.delay_ms.max(16) as u64, frame.has_alpha, uw, uh))
            } else {
                None
            };
            if let Some((next_idx, delay, has_alpha, uw, uh)) = next_info {
                self.anim_frame_idx = next_idx;
                if let Some(ref mut meta) = self.current_meta {
                    meta.has_alpha = has_alpha;
                    meta.texture_width = uw;
                    meta.texture_height = uh;
                }
                self.timer_anim_frame = Some(now + Duration::from_millis(delay));
                self.request_redraw();
            } else {
                self.timer_anim_frame = None;
            }
        }
        if self.titlebar_dirty {
            self.update_title(false);
        }

        [
            self.timer_hq_settle,
            self.timer_toast_expire,
            self.timer_tooltip_show,
            self.timer_anim_frame,
            self.timer_slideshow,
            self.timer_prefetch_promote,
            self.timer_hover_load,
            self.timer_drag,
            self.timer_filter_rebuild,
            self.timer_hide_rejected,
        ]
        .into_iter()
        .flatten()
        .min()
    }

    fn save_window_geometry(&mut self) {
        let max = self.window.is_maximized();
        let (mut x, mut y) = (self.config.window_x, self.config.window_y);
        let (mut w, mut h) = (self.config.window_width, self.config.window_height);
        if !max && !self.fullscreen {
            let size = self.window.inner_size();
            let s = self.scale_factor.max(0.5);
            if size.width > 100 && size.height > 100 {
                w = (size.width as f32 / s).round() as u32;
                h = (size.height as f32 / s).round() as u32;
            }
            if let Ok(pos) = self.window.outer_position() {
                x = Some(pos.x);
                y = Some(pos.y);
            }
        }
        self.core.save_config_with_geometry(x, y, w, h, max);
    }
}

/// Folder overview (`Action::ToggleOverview`). All of its state is created on opening and dropped
/// on closing, so it costs normal viewing nothing.
impl LinuxState {
    fn overview_grid(&self) -> OverviewGrid {
        let (w, h) = self.renderer.client_size_dip();
        self.core.overview_grid(w, h)
    }

    fn overview_bar(&self, selected: usize) -> OverviewBar {
        let (w, h) = self.renderer.client_size_dip();
        self.core.overview_bar(w, h, selected)
    }

    fn start_overview_thumbs(&self, dim: u32) -> ThumbnailScheduler {
        let proxy = self.proxy.clone();
        ThumbnailScheduler::with_decoder(dim, self.overview_thumb_decoder(), move || {
            let _ = proxy.send_event(AppUserEvent::OverviewThumbsReady);
        })
    }

    fn open_overview(&mut self) {
        if self.folder_index.folder.is_none() && self.library.is_none() {
            self.show_toast("Open an image first to see its folder");
            return;
        }
        if self.slideshow_active {
            self.handle_action(Action::ToggleSlideshow);
        }
        self.clear_tooltip();
        self.core.close_popups();
        self.core.grid_opening();
        self.dragging = false;
        self.timer_anim_frame = None;
        self.gallery_drag = None;
        self.gallery_state.scrollbar_dragging = false;
        self.gallery_state.scrollbar_hovered = false;
        self.gallery_state.hovered_index = None;
        let grid = self.overview_grid();
        let thumb_dim = grid.thumb_dim(self.scale_factor * 96.0);
        self.overview = Some(Box::new(OverviewCore {
            ui: OverviewState::open_at(
                &self.folder_index.items,
                self.folder_index.current_index,
                &grid,
            ),
            thumbs: self.start_overview_thumbs(thumb_dim),
            thumb_dim,
            undo: Vec::new(),
            ratings_left: 0,
            rebuild_due: false,
        }));
        self.sync_overview();
        self.sync_rejected_hide_timer();
        self.prefetch_missing_folder_metadata();
        self.request_redraw();
        self.update_title(true);
    }

    fn window_size(&self) -> WindowSize {
        let (w_dip, h_dip) = self.renderer.client_size_dip();
        WindowSize { w_dip, h_dip, scale: self.scale_factor.max(0.5) }
    }

    fn open_compare(&mut self) {
        if self.slideshow_active {
            self.handle_action(Action::ToggleSlideshow);
        }
        if let Err(message) = self.core.open_compare(&self.meta_worker) {
            self.show_toast(message);
            return;
        }
        self.clear_tooltip();
        self.dragging = false;
        self.gallery_drag = None;
        self.request_redraw();
        self.update_title(true);
    }

    /// `false` if the action should be handled as usual.
    fn apply_compare_outcome(&mut self, outcome: CompareOutcome) -> bool {
        match outcome {
            CompareOutcome::Normal => return false,
            CompareOutcome::Nothing => return true,
            CompareOutcome::Redraw => {}
            CompareOutcome::Moved => self.schedule_hq_settle(),
            CompareOutcome::Closed => {
                self.core.compare_closed_rejected_hide(Instant::now());
                self.sync_rejected_hide_timer();
                self.refit_if_needed();
                self.resume_playback_timers();
                self.last_synced_gallery_index = None;
                self.sync_gallery_to_active();
                self.update_title(true);
            }
        }
        self.request_redraw();
        true
    }

    /// Input for the light table, which gets everything that isn't meant for a popup above it.
    /// `false` if `event` is something else.
    fn compare_input(&mut self, event: &WindowEvent) -> bool {
        if self.compare.is_none() || self.core.is_popup_open() {
            return false;
        }
        let size = self.window_size();
        let (px, py) = self.last_mouse_px;
        let (x, y) = self.px_to_dip(px, py);
        let zoom = |lines: f64| move |_: f64| 1.15_f64.powf(lines);
        let outcome = match event {
            WindowEvent::MouseInput { state: ElementState::Pressed, button: MouseButton::Left, .. } => {
                let now = Instant::now();
                let double = self.last_left_click.take().is_some_and(|(t, (lx, ly))| {
                    now.duration_since(t) < Duration::from_millis(DOUBLE_CLICK_MS)
                        && (px - lx).abs() < 6.0
                        && (py - ly).abs() < 6.0
                });
                if double {
                    self.core.compare_double_click(size, x, y)
                } else {
                    self.last_left_click = Some((now, (px, py)));
                    self.core.compare_press(size, x, y)
                }
            }
            WindowEvent::MouseInput { .. } | WindowEvent::Focused(false) => {
                if let Some(compare) = self.compare.as_mut() {
                    compare.dragging = false;
                }
                // Losing the focus means more than that.
                return matches!(event, WindowEvent::MouseInput { .. });
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.last_mouse_px = (position.x, position.y);
                if !self.compare.as_ref().is_some_and(|c| c.dragging) {
                    return true;
                }
                self.core.compare_pan(size, position.x - px, position.y - py)
            }
            WindowEvent::MouseWheel { delta: MouseScrollDelta::LineDelta(_, lines), .. } => {
                self.core.compare_zoom(size, Some((x, y)), zoom(f64::from(*lines)))
            }
            WindowEvent::MouseWheel { delta: MouseScrollDelta::PixelDelta(by), .. } => {
                let zoom_key = match self.config.trackpad_zoom_modifier {
                    TrackpadZoomModifier::Ctrl => self.modifiers.control_key(),
                    TrackpadZoomModifier::Alt => self.modifiers.alt_key(),
                    TrackpadZoomModifier::Shift => self.modifiers.shift_key(),
                };
                if self.config.trackpad_pan && !zoom_key {
                    self.core.compare_pan(size, by.x, by.y)
                } else {
                    let lines = by.y / (32.0 * f64::from(size.scale));
                    self.core.compare_zoom(size, Some((x, y)), zoom(lines))
                }
            }
            WindowEvent::PinchGesture { delta, .. } if delta.is_finite() => {
                let factor = (1.0 + delta).clamp(0.25, 4.0);
                self.core.compare_zoom(size, Some((x, y)), |_| factor)
            }
            WindowEvent::KeyboardInput { event, .. } => {
                let PhysicalKey::Code(code) = event.physical_key else { return true };
                if event.state != ElementState::Pressed {
                    return true;
                }
                let action = match code {
                    KeyCode::Escape if self.fullscreen => Some(Action::ToggleFullscreen),
                    KeyCode::Escape => Some(Action::Compare),
                    KeyCode::Tab => {
                        if let Some(compare) = self.compare.as_mut() {
                            compare.focus_next();
                        }
                        self.request_redraw();
                        return true;
                    }
                    _ => keycode_to_keychord(code, self.modifiers)
                        .and_then(|chord| self.config.action_for_chord(&chord)),
                };
                if let Some(action) = action {
                    self.handle_action(action);
                }
                return true;
            }
            _ => return false,
        };
        self.apply_compare_outcome(outcome);
        true
    }

    /// Returns to normal viewing, showing `open` if given.
    fn close_overview(&mut self, open: Option<PathBuf>) {
        self.core.compare = None;
        // Until an image is picked in a grid again.
        self.core.grid_is_home &= open.is_some();
        if self.overview.take().is_none() {
            return;
        }
        self.core.grid_closed();
        self.sync_rejected_hide_timer();
        self.renderer.clear_overview_thumbnails();
        self.core.close_popups();
        self.clear_tooltip();
        self.refit_if_needed();
        self.last_synced_gallery_index = None;
        // The viewed image may have been moved away, leaving nothing on screen.
        let open = open
            .filter(|p| self.current_path.as_ref() != Some(p))
            .or_else(|| match self.current_path {
                None => self.folder_index.items.first().cloned(),
                Some(_) => None,
            });
        if let Some(path) = open {
            self.open_path(path, false);
        } else {
            // Leaves the library if the image isn't part of it.
            if self.folder_index.folder.is_none()
                && let Some(current) = self.current_path.clone()
            {
                self.ensure_folder_loaded(&current);
            }
            self.sync_gallery_to_active();
            self.resume_playback_timers();
        }
        self.request_redraw();
        self.update_title(true);
    }

    /// Switches between the image, the overview of its folder and the library.
    fn change_view(&mut self, action: Action) {
        let busy = self.file_op_thread.is_some() || self.pending_file_op.is_some();
        match self.core.view_change(action, busy) {
            ViewChange::OpenGrid => self.open_overview(),
            ViewChange::CloseGrid => self.close_overview(None),
            ViewChange::OpenLibrary(selection) => self.open_library(selection),
            ViewChange::LeaveLibrary => {
                self.core.leave_library();
                self.close_overview(None);
            }
            ViewChange::FolderOf(image) => {
                self.core.leave_library();
                if self.overview.is_some() {
                    self.close_overview(Some(image));
                } else {
                    self.ensure_folder_loaded(&image);
                }
                self.open_overview();
            }
            ViewChange::Refused(message) => self.show_toast(message),
        }
    }

    /// Opens the import, for which the library has to be open, or stops the one that is running.
    fn open_import(&mut self) {
        if let Some(message) = self.core.cancel_import() {
            self.show_warning(message);
            return;
        }
        if !self.config.grid_views.has_library() {
            self.show_warning("Photos are imported into the library, which is turned off in Settings");
            return;
        }
        if self.library.is_none() {
            self.change_view(Action::ToggleLibrary);
        }
        if self.library.is_some() {
            self.core.open_import();
            self.request_redraw();
        }
    }

    fn open_library(&mut self, selection: Selection) {
        if self.overview.take().is_some() {
            self.renderer.clear_overview_thumbnails();
        }
        self.folder_watcher = None;
        let proxy = self.proxy.clone();
        self.core.open_library(&self.meta_worker, selection, move |message| {
            let _ = proxy.send_event(AppUserEvent::Library(message));
        });
        self.open_overview();
    }

    fn handle_library_message(&mut self, message: LibraryMessage) {
        let fx = self.core.handle_library_message(&self.meta_worker, message);
        if !fx.changed_files.is_empty() {
            self.reload_changed_files(&fx.changed_files);
        }
        if let Some(message) = fx.toast {
            self.show_toast(message);
        }
        if fx.items_changed {
            self.last_synced_gallery_index = None;
            self.sync_gallery_to_active();
            if self.overview.is_none() {
                self.schedule_neighbor_prefetch(false, false);
            }
            self.update_title(true);
            self.request_redraw();
        } else if fx.redraw && self.overview.is_some() {
            self.request_redraw();
        }
    }

    fn update_cursor(&mut self, x_dip: f32, y_dip: f32) {
        let (cw, ch) = self.renderer.client_size_dip();
        let next = self.core.cursor_at(cw, ch, x_dip, y_dip);
        if next != self.cursor {
            self.cursor = next;
            let icon = match next {
                CursorKind::Default => CursorIcon::Default,
                CursorKind::ResizeEw => CursorIcon::EwResize,
                CursorKind::Grab => CursorIcon::Grab,
                CursorKind::Grabbing => CursorIcon::Grabbing,
            };
            self.window.set_cursor(icon);
        }
    }

    fn apply_sidebar_outcome(&mut self, outcome: SidebarOutcome) -> bool {
        match outcome {
            SidebarOutcome::Outside => return false,
            SidebarOutcome::Redraw => self.request_redraw(),
            SidebarOutcome::RebuildFilter => self.rebuild_gallery_filter_and_search(),
            SidebarOutcome::PickFolder => {
                let start = self.last_transfer_dir.clone();
                if let Some(folder) =
                    pick_folder_dialog("Add a folder to the library", start.as_deref())
                {
                    let message = self.core.add_library_folder(folder);
                    self.show_toast(message);
                }
            }
            SidebarOutcome::Import => self.open_import(),
            SidebarOutcome::Toast(message) => self.show_toast(message),
            SidebarOutcome::UndoToast(message) => self.set_toast(ToastState::with_undo(message)),
        }
        true
    }

    /// `true` if the click was meant for the sidebar of the library or a docked panel.
    fn sidebar_mouse_down(&mut self, x_dip: f32, y_dip: f32) -> bool {
        let (cw_dip, ch_dip) = self.renderer.client_size_dip();
        let over_panel = self.core.panel_layout(cw_dip, ch_dip).panels.iter().any(|p| {
            p.resize_edge.contains(x_dip, y_dip) || p.rect.contains(x_dip, y_dip)
        });
        let mut double = false;
        if over_panel {
            double = self.take_double_click();
            if !double {
                self.last_left_click = Some((Instant::now(), self.last_mouse_px));
            }
        }
        match self.core.panel_mouse_down(cw_dip, ch_dip, x_dip, y_dip, double) {
            PanelMouseOutcome::CaptureMouse => {
                self.update_cursor(x_dip, y_dip);
                self.request_redraw();
                return true;
            }
            PanelMouseOutcome::Handled => {
                self.relayout_overview();
                self.update_cursor(x_dip, y_dip);
                return true;
            }
            PanelMouseOutcome::Outside => {}
        }
        let outcome = self.core.sidebar_click(cw_dip, ch_dip, x_dip, y_dip, double);
        if self.apply_sidebar_outcome(outcome) {
            return true;
        }
        if let Some(outcome) = self.core.browse_docked_click(cw_dip, ch_dip, x_dip, y_dip) {
            self.apply_popup_outcome(outcome);
            return true;
        }
        let alt = self.modifiers.alt_key();
        if let Some(outcome) = self.core.properties_click(cw_dip, ch_dip, x_dip, y_dip, alt) {
            self.apply_popup_outcome(outcome);
            return true;
        }
        false
    }

    /// Call after the list of shown images changed.
    fn sync_overview(&mut self) {
        let (w, h) = self.renderer.client_size_dip();
        self.core.sync_overview_items(w, h);
        self.relayout_overview();
    }

    /// Call after the window, toolbar or card size changed.
    fn relayout_overview(&mut self) {
        if self.overview.is_none() {
            return;
        }
        let grid = self.overview_grid();
        let dim = grid.thumb_dim(self.scale_factor * 96.0);
        if let Some(ov) = self.overview.as_mut() {
            ov.ui.relayout(&grid);
            if ov.thumb_dim != dim {
                ov.thumbs.set_max_dim(dim);
                ov.thumb_dim = dim;
            }
        }
        self.request_visible_thumbnails();
        self.request_redraw();
    }

    fn request_overview_thumbnails(&self, ov: &OverviewCore) {
        let grid = self.overview_grid();
        let items = &self.folder_index.items;
        let wanted = grid
            .load_order(ov.ui.scroll_y_dip)
            .into_iter()
            .filter_map(|i| items.get(i))
            .filter(|p| !self.renderer.has_overview_thumbnail(p, ov.thumb_dim))
            .cloned()
            .collect();
        ov.thumbs.request_visible(wanted);
        let unrated = grid
            .visible_range(ov.ui.scroll_y_dip)
            .filter_map(|i| items.get(i))
            .filter(|p| {
                !self.rating_cache.contains_key(*p) && !self.unreadable_ratings.contains(*p)
            })
            .cloned()
            .collect();
        self.meta_worker.request_read_batch(unrated);
    }

    fn receive_overview_thumbs(&mut self) {
        let Some(ov) = self.core.overview.as_ref() else {
            return;
        };
        let batch = ov.thumbs.drain_ready_with_dim();
        let visible = self.overview_grid().visible_range(ov.ui.scroll_y_dip);
        let shown = self.core.folder_index.items.get(visible).unwrap_or_default();
        self.renderer.touch_overview_thumbnails(shown);
        let mut redraw = false;
        for (thumb, decoded_dim) in &batch {
            self.renderer.upload_overview_thumbnail(thumb, *decoded_dim);
            redraw |= shown.contains(&thumb.path);
        }
        if redraw {
            self.request_redraw();
        }
    }

    /// The selection, or `None` (after telling the user why) if there is nothing to act on.
    fn overview_targets(&mut self) -> Option<Vec<PathBuf>> {
        if self.folder_index.needs_metadata() {
            if self.unread_ratings() > 0 {
                self.show_toast("Still reading ratings, try again in a moment");
                return None;
            }
            self.rebuild_gallery_filter_and_search();
        }
        self.file_op_targets()
    }

    /// The files of the current image or the selection, or `None` after telling the user why not.
    fn file_op_targets(&mut self) -> Option<Vec<PathBuf>> {
        match self.core.file_op_targets() {
            Ok(paths) => Some(paths),
            Err(msg) => {
                self.show_toast(msg);
                None
            }
        }
    }

    fn open_overview_selection(&mut self) {
        if let Some(path) = self.overview_focused_path() {
            if is_video(&path) {
                let proxy = self.proxy.clone();
                open_with_default_app(path, move |error| {
                    let _ = proxy.send_event(AppUserEvent::Toast(error));
                });
                return;
            }
            if let (Some(prev), Some(next)) =
                (self.folder_index.current_index, self.folder_index.find_index(&path))
            {
                self.last_nav_dir = if next < prev { -1 } else { 1 };
            }
            self.core.grid_is_home = true;
            self.close_overview(Some(path));
        }
    }

    fn overview_select_all(&mut self) {
        let c = &mut self.core;
        if let Some(ov) = c.overview.as_mut() {
            ov.ui.select_all(
                &c.folder_index.items,
                &c.folder_index.filter,
                &c.folder_index.search_query,
                ov.ratings_left > 0,
            );
            c.sync_properties();
            self.request_redraw();
        }
    }

    fn move_overview_cursor(&mut self, step: CursorMove, ctrl: bool, shift: bool) {
        let grid = self.overview_grid();
        let c = &mut self.core;
        if let Some(ov) = c.overview.as_mut() {
            ov.ui.move_cursor(&c.folder_index.items, &grid, step, ctrl, shift);
        }
        c.sync_properties();
        self.request_visible_thumbnails();
        self.request_redraw();
    }

    fn change_overview_card_size(&mut self, delta: i8) {
        if self.core.change_overview_card_size(delta) {
            self.relayout_overview();
        }
    }

    /// Handles what `action` does differently while the overview is open. Returns `false` if it
    /// does the same as always.
    fn handle_overview_action(&mut self, action: Action) -> bool {
        if let Some(edit) = RatingEdit::from_action(action) {
            self.rate_overview_selection(edit);
            return true;
        }
        if action.runs_directly_in_overview() {
            return false;
        }
        let step = match action {
            Action::NextImage => CursorMove::Right,
            Action::PrevImage => CursorMove::Left,
            Action::FirstImage => CursorMove::First,
            Action::LastImage => CursorMove::Last,
            Action::StepBackBatch => CursorMove::PageUp,
            Action::StepForwardBatch => CursorMove::PageDown,
            Action::ZoomIn => {
                self.change_overview_card_size(1);
                return true;
            }
            Action::ZoomOut => {
                self.change_overview_card_size(-1);
                return true;
            }
            Action::UndoMetadata => {
                self.undo_overview_rating();
                return true;
            }
            Action::DeleteToRecycleBin => {
                if let Some(paths) = self.overview_targets() {
                    self.start_file_op(self.file_op(FileOpKind::Recycle, paths));
                }
                return true;
            }
            Action::CopyPath => {
                if let Some(paths) = self.overview_targets() {
                    let message = if !self.clipboard.copy_paths(&paths) {
                        "Clipboard copy failed".to_string()
                    } else if paths.len() == 1 {
                        "Path copied".to_string()
                    } else {
                        format!("{} paths copied", paths.len())
                    };
                    self.show_toast(message);
                }
                return true;
            }
            Action::FileProperties => {
                if let Some(path) = self.overview_focused_path() {
                    self.show_properties_of(path);
                }
                return true;
            }
            Action::RevealInExplorer => {
                if let Some(path) = self.overview_focused_path() {
                    self.reveal(path);
                }
                return true;
            }
            // Everything else is about the single image, which is not on screen.
            _ => return true,
        };
        self.move_overview_cursor(step, false, false);
        true
    }

    /// Fixed keys of the grid. They need the state of Shift and Ctrl, unlike bindable actions.
    /// Returns whether `code` is one of them.
    fn handle_overview_key(&mut self, code: KeyCode) -> bool {
        let (ctrl, shift) = (self.modifiers.control_key(), self.modifiers.shift_key());
        if self.modifiers.alt_key() {
            return false;
        }
        if self.core.panels.focus == UiFocus::Panel(PanelId::Folders) {
            let key = match code {
                KeyCode::ArrowLeft => Some(TextKey::Left),
                KeyCode::ArrowUp => Some(TextKey::Up),
                KeyCode::ArrowRight => Some(TextKey::Right),
                KeyCode::ArrowDown => Some(TextKey::Down),
                KeyCode::End => Some(TextKey::End),
                KeyCode::Home => Some(TextKey::Home),
                KeyCode::Enter | KeyCode::NumpadEnter => Some(TextKey::Enter),
                KeyCode::Escape => Some(TextKey::Escape),
                _ => None,
            };
            if let Some(key) = key {
                let (cw, ch) = self.renderer.client_size_dip();
                let outcome = self.core.sidebar_key(&key, cw, ch);
                self.apply_sidebar_outcome(outcome);
                return true;
            }
        }
        if self.core.panels.focus == UiFocus::Panel(PanelId::Browse) {
            let key = match code {
                KeyCode::ArrowUp => Some(TextKey::Up),
                KeyCode::ArrowDown => Some(TextKey::Down),
                KeyCode::End => Some(TextKey::End),
                KeyCode::Home => Some(TextKey::Home),
                KeyCode::Enter | KeyCode::NumpadEnter => Some(TextKey::Enter),
                KeyCode::Delete => Some(TextKey::Delete),
                KeyCode::Minus => Some(TextKey::Insert("-".into())),
                KeyCode::Escape => Some(TextKey::Escape),
                _ => None,
            };
            if let Some(key) = key {
                let (cw, ch) = self.renderer.client_size_dip();
                let outcome = self.core.browse_docked_key(&key, cw, ch);
                self.apply_popup_outcome(outcome);
                return true;
            }
        }
        if self.core.panels.focus == UiFocus::Panel(PanelId::Properties) {
            let key = match code {
                KeyCode::ArrowUp => Some(TextKey::Up),
                KeyCode::ArrowDown => Some(TextKey::Down),
                KeyCode::End => Some(TextKey::End),
                KeyCode::Home => Some(TextKey::Home),
                KeyCode::Escape => Some(TextKey::Escape),
                _ => None,
            };
            if let Some(key) = key {
                let (cw, ch) = self.renderer.client_size_dip();
                if self.core.properties_key(&key, cw, ch) {
                    self.request_redraw();
                }
                return true;
            }
        }
        let step = match code {
            KeyCode::ArrowLeft => CursorMove::Left,
            KeyCode::ArrowUp => CursorMove::Up,
            KeyCode::ArrowRight => CursorMove::Right,
            KeyCode::ArrowDown => CursorMove::Down,
            KeyCode::PageUp => CursorMove::PageUp,
            KeyCode::PageDown => CursorMove::PageDown,
            KeyCode::End => CursorMove::Last,
            KeyCode::Home => CursorMove::First,
            KeyCode::Enter | KeyCode::NumpadEnter => {
                self.open_overview_selection();
                return true;
            }
            KeyCode::Space => {
                let c = &mut self.core;
                if let Some(ov) = c.overview.as_mut()
                    && let Some(cursor) = ov.ui.cursor()
                {
                    ov.ui.toggle(&c.folder_index.items, cursor);
                    c.sync_properties();
                    self.request_redraw();
                }
                return true;
            }
            KeyCode::KeyA if ctrl && !shift => {
                self.overview_select_all();
                return true;
            }
            KeyCode::Escape => {
                if let Some(ov) = self.overview.as_mut()
                    && ov.ui.selected_count() > 0
                {
                    ov.ui.clear_selection();
                    self.core.sync_properties();
                    self.request_redraw();
                } else if self.core.escape_closes_grid() {
                    self.close_overview(None);
                } else if self.fullscreen {
                    self.handle_action(Action::ToggleFullscreen);
                }
                return true;
            }
            _ => return false,
        };
        self.move_overview_cursor(step, ctrl, shift);
        true
    }

    fn overview_hit(&self, x_dip: f32, y_dip: f32) -> Option<OverviewHit> {
        let (client_w_dip, client_h_dip) = self.renderer.client_size_dip();
        self.core.overview_hit(client_w_dip, client_h_dip, x_dip, y_dip)
    }

    /// Whether this click is the second one of a double-click.
    fn take_double_click(&mut self) -> bool {
        let at = self.last_mouse_px;
        self.last_left_click.take().is_some_and(|(t, (x, y))| {
            t.elapsed() < Duration::from_millis(DOUBLE_CLICK_MS)
                && (at.0 - x).abs() < 6.0
                && (at.1 - y).abs() < 6.0
        })
    }

    fn overview_mouse_down(&mut self, x_dip: f32, y_dip: f32) {
        let (ctrl, shift) = (self.modifiers.control_key(), self.modifiers.shift_key());
        let double = self.take_double_click();
        let hit = self.overview_hit(x_dip, y_dip);
        let grid = self.overview_grid();
        let c = &mut self.core;
        let Some(ov) = c.overview.as_mut() else {
            return;
        };
        let items = &c.folder_index.items;
        match hit {
            Some(OverviewHit::Card { index, on_check: false }) if double && !ctrl && !shift => {
                ov.ui.select_only(items, index);
                self.open_overview_selection();
                return;
            }
            Some(OverviewHit::Card { index, on_check }) => {
                c.press_image(index, on_check, ctrl, shift, (x_dip, y_dip));
                c.sync_properties();
                if !on_check && !ctrl && !shift {
                    self.last_left_click = Some((Instant::now(), self.last_mouse_px));
                }
            }
            Some(OverviewHit::Stack(index)) => self.toggle_stack(Some(index)),
            Some(OverviewHit::Scrollbar) => {
                ov.ui.grab_scrollbar(&grid, y_dip);
                self.request_visible_thumbnails();
            }
            Some(OverviewHit::Button(button)) => self.press_overview_button(button),
            None if grid.area.contains(x_dip, y_dip) => {
                ov.ui.begin_marquee(&grid, x_dip, y_dip, ctrl, shift);
                c.sync_properties();
            }
            None => {}
        }
        self.request_redraw();
    }

    /// The mouse was moved with the button down on an image.
    fn drag_images(&mut self, x_dip: f32, y_dip: f32) {
        let (client_w_dip, client_h_dip) = self.renderer.client_size_dip();
        match self.core.drag_moved(client_w_dip, client_h_dip, (x_dip, y_dip)) {
            DragStep::Nothing => return,
            DragStep::Redraw => {}
            DragStep::Begin => match self.overview_targets() {
                Some(paths) => {
                    self.core.start_drag(paths);
                    self.timer_drag = Some(Instant::now() + drag::TICK);
                }
                None => {
                    self.core.cancel_drag();
                }
            },
        }
        self.request_redraw();
    }

    /// Updates what the mouse is over and returns its tooltip.
    fn hover_overview(&mut self, x_dip: f32, y_dip: f32) -> Option<TooltipState> {
        self.overview.as_ref()?;
        let (cw_dip, ch_dip) = self.renderer.client_size_dip();
        let over_popup = self.core.is_over_popup(cw_dip, ch_dip, x_dip, y_dip);
        let hit = if over_popup { None } else { self.overview_hit(x_dip, y_dip) };
        let grid = self.overview_grid();
        let ov = self.overview.as_mut()?;
        let (scroll, selected) = (ov.ui.scroll_y_dip, ov.ui.selected_count());
        if ov.ui.hovered != hit {
            ov.ui.hovered = hit;
            self.request_redraw();
        }
        let (text, rect, top) = match hit? {
            OverviewHit::Card { index, .. } => {
                let name = self.folder_index.items.get(index)?.file_name()?;
                let card = grid.card(index, scroll).card_rect;
                (name.to_string_lossy().into_owned(), card, card.top.max(grid.area.top))
            }
            OverviewHit::Button(button) => {
                let bar = self.overview_bar(selected);
                let rect = bar.buttons.iter().find(|b| b.button == button)?.rect;
                (overview_tooltip(button, &self.config), rect, rect.top)
            }
            OverviewHit::Scrollbar | OverviewHit::Stack(_) => return None,
        };
        Some(TooltipState {
            text,
            anchor_x_dip: (rect.left + rect.right) * 0.5,
            anchor_y_dip: top,
            below: false,
        })
    }

    fn overview_wheel(&mut self, delta_dip: f32) {
        if self.modifiers.control_key() {
            // Resizes the cards, one step per notch.
            if self.wheel_nav_accum * delta_dip < 0.0 {
                self.wheel_nav_accum = 0.0;
            }
            self.wheel_nav_accum += delta_dip / 120.0;
            if self.wheel_nav_accum.abs() >= 0.99 {
                self.change_overview_card_size(if self.wheel_nav_accum > 0.0 { 1 } else { -1 });
                self.wheel_nav_accum = 0.0;
            }
            return;
        }
        let grid = self.overview_grid();
        if let Some(ov) = self.overview.as_mut() {
            ov.ui.scroll_by(-delta_dip, &grid);
        }
        self.request_visible_thumbnails();
        self.request_redraw();
    }

    /// Opens or closes the stack of a card, or of the current photo.
    fn toggle_stack(&mut self, index: Option<usize>) {
        match self.core.toggle_stack(index) {
            Ok(()) => self.rebuild_gallery_filter_and_search(),
            Err(message) => self.show_toast(message),
        }
    }

    fn press_overview_button(&mut self, button: OverviewButton) {
        match button {
            OverviewButton::SelectAll => {
                let all = self.folder_index.items.len();
                if let Some(ov) = self.overview.as_mut()
                    && ov.ui.selected_count() == all
                {
                    ov.ui.clear_selection();
                    self.request_redraw();
                } else {
                    self.overview_select_all();
                }
            }
            OverviewButton::MoveTo => self.pick_transfer_folder(false),
            OverviewButton::CopyTo => self.pick_transfer_folder(true),
            OverviewButton::Recycle => self.handle_action(Action::DeleteToRecycleBin),
            OverviewButton::SmallerCards => self.handle_action(Action::ZoomOut),
            OverviewButton::LargerCards => self.handle_action(Action::ZoomIn),
        }
    }

    fn show_overview_menu(&mut self, x_dip: f32, y_dip: f32) {
        let hit = self.overview_hit(x_dip, y_dip);
        if let Some(OverviewHit::Card { index, .. } | OverviewHit::Stack(index)) = hit {
            let c = &mut self.core;
            if let Some(ov) = c.overview.as_mut()
                && c.folder_index
                    .items
                    .get(index)
                    .is_some_and(|p| !ov.ui.is_selected(p))
            {
                // Right-clicking outside the selection acts on that image, as in Explorer.
                ov.ui.select_only(&c.folder_index.items, index);
            }
        }
        let entries = self.core.context_menu();
        self.show_menu(entries, x_dip, y_dip);
    }

    fn rate_overview_selection(&mut self, edit: RatingEdit) {
        let busy = self.file_op_thread.is_some();
        if self.folder_index.needs_metadata() && self.unread_ratings() == 0 {
            self.rebuild_gallery_filter_and_search();
        }
        match self
            .core
            .rate_overview_selection(&self.meta_worker, edit, busy)
        {
            OverviewRatingOutcome::NoChange => {}
            OverviewRatingOutcome::Toast(msg) => self.show_toast(msg),
            OverviewRatingOutcome::Warning(msg) => self.show_warning(msg),
            OverviewRatingOutcome::Applied {
                message,
                rebuild_filter,
            } => {
                self.show_toast(message);
                if rebuild_filter {
                    self.rebuild_gallery_filter_and_search();
                } else {
                    self.sync_rejected_hide_timer();
                }
                self.request_redraw();
            }
        }
    }

    fn undo_overview_rating(&mut self) {
        let busy = self.file_op_thread.is_some();
        match self.core.undo_overview_rating(&self.meta_worker, busy) {
            OverviewUndoOutcome::NoChange => {}
            OverviewUndoOutcome::Undone {
                message,
                rebuild_filter,
            } => {
                self.show_toast(message);
                if rebuild_filter {
                    self.rebuild_gallery_filter_and_search();
                } else {
                    self.sync_rejected_hide_timer();
                }
                self.request_redraw();
            }
        }
    }
}

/// Batch file operations, on the overview's selection or the viewed image.
impl LinuxState {
    fn pick_transfer_folder(&mut self, copy: bool) {
        let paths = if self.overview.is_some() {
            self.overview_targets()
        } else if self.current_path.is_some() {
            self.file_op_targets()
        } else {
            None
        };
        let Some(paths) = paths else {
            return;
        };
        let make_kind = if copy { FileOpKind::Copy } else { FileOpKind::Move };
        self.pick_folder_for(self.file_op(make_kind(PathBuf::new()), paths));
    }

    /// Asks for the destination of `op` and starts it.
    fn pick_folder_for(&mut self, op: FileOp) {
        let start = self.destination_to_offer(&op);
        let Some(dest) = pick_folder_dialog(&op.picker_title(), start.as_deref()) else {
            return;
        };
        match self.core.with_destination(op, dest) {
            Ok(op) => self.start_file_op(op),
            Err(message) => self.show_toast(message),
        }
    }

    /// Starts `op` now, or as soon as pending rating changes are saved into the files.
    fn start_file_op(&mut self, op: FileOp) {
        let (running, unsaved) = (self.file_op_thread.is_some(), self.meta_worker.has_pending_writes());
        let start = self.core.begin_file_op(op, running, unsaved);
        self.apply_file_op_start(start);
    }

    fn apply_file_op_start(&mut self, start: FileOpStart) {
        let op = match start {
            FileOpStart::Run(op) => op,
            FileOpStart::Waits(message) => return self.show_toast(message),
            FileOpStart::Refused(message) => return self.show_warning(message),
            FileOpStart::Asking => return self.request_redraw(),
        };
        let proxy = self.proxy.clone();
        self.file_op_thread = Some(run_file_op(op, move |op, result, moved| {
            let _ = proxy.send_event(AppUserEvent::FileOpDone(op, result, moved));
        }));
    }

    fn is_file_op_active(&self) -> bool {
        self.file_op_thread.is_some() || self.pending_file_op.is_some()
    }

    /// Returns whether the app can close now. A file operation is finished first, with the
    /// window hidden, so that everything that depends on its result is updated as well.
    fn request_close(&mut self) -> bool {
        self.should_close = false;
        if self.core.asks_before_closing() {
            self.window.set_minimized(false);
            self.request_redraw();
            return false;
        }
        self.save_window_geometry();
        self.core.cancel_background_jobs();
        if !self.is_file_op_active() {
            return true;
        }
        self.closing = true;
        self.stop_anim_timer();
        self.window.set_visible(false);
        false
    }

    /// Forgets the files that are gone.
    fn finish_file_op(&mut self, op: &FileOp, result: Result<(), String>, moved: &Moves) {
        self.file_op_thread = None;
        if let FileOpKind::Rename(job) = &op.kind {
            self.finish_rename(job, result.err());
            return;
        }
        if let FileOpKind::Export(job) = &op.kind {
            let message = self.core.finish_export(op, job);
            match result {
                Err(e) => self.show_warning(e),
                Ok(()) => self.show_toast(message),
            }
            return;
        }
        if let FileOpKind::Import(job) = &op.kind {
            if let Some(message) = self.core.finish_import(job, result.err()) {
                self.show_warning(message);
            }
            self.request_redraw();
            return;
        }
        if let FileOpKind::Folder(task) = &op.kind {
            let done = self.core.finish_folder_task(task, result.is_ok());
            match (result, done.message) {
                (Err(e), _) => self.show_warning(e),
                (Ok(()), Some(message)) => self.show_toast(message),
                (Ok(()), None) => {}
            }
            if done.moved.is_empty() {
                self.show_without(&done.removed);
            } else {
                self.show_under_new_names(&done.moved);
            }
            return;
        }
        let removed = match op.kind {
            FileOpKind::Rename(_) | FileOpKind::Export(_) | FileOpKind::Import(_) | FileOpKind::Folder(_) => return,
            FileOpKind::Copy(_) => HashSet::new(),
            FileOpKind::Move(_) | FileOpKind::Recycle => op.removed_paths(),
        };
        let album_warning = self.core.albums_after_file_op(&op.kind, &removed, moved);
        self.core.library_files_moved(&removed);
        match (&op.kind, result) {
            (_, Err(e)) => self.show_warning(e),
            (FileOpKind::Copy(_), Ok(())) => self.show_toast(op.describe(op.paths.len())),
            (_, Ok(())) => {
                if self.config.show_toasts {
                    self.set_toast(self.core.file_op_toast(op, removed.len()));
                }
            }
        }
        if let Some(warning) = album_warning {
            self.show_warning(warning);
        }
        self.show_without(&removed);
    }

    /// Drops images that are gone.
    fn show_without(&mut self, removed: &HashSet<PathBuf>) {
        if removed.is_empty() {
            self.request_redraw();
            return;
        }
        for path in removed {
            self.renderer.evict_path(path);
        }
        // It ran in the background, so another folder may be open by now; its list then
        // does not contain these paths and stays as it is.
        let (current_removed, next) = self.core.apply_file_op_removals(removed);
        if current_removed {
            self.stop_anim_timer();
            self.cached_histogram = None;
            match next {
                Some(next) => {
                    self.open_path(next, false);
                }
                None => self.show_no_image(),
            }
        }
        self.last_synced_gallery_index = None;
        self.sync_gallery_to_active();
        self.update_title(true);
        self.request_redraw();
    }

    fn finish_rename(&mut self, job: &RenameJob, error: Option<String>) {
        self.renaming = false;
        let (touched, message) = self.core.finish_rename(job);
        if let Some(e) = error {
            self.show_warning(e);
        } else if let Some(message) = message {
            self.show_toast(message);
        }
        self.show_under_new_names(&touched);
    }

    /// `touched` are the old and the new names.
    fn show_under_new_names(&mut self, touched: &[PathBuf]) {
        for path in touched {
            self.renderer.evict_path(path);
        }
        if let Some(folder) = self.folder_index.folder.clone() {
            self.start_folder_scan(folder);
        }
        if self.overview.is_none()
            && let Some(current) = self.current_path.clone().filter(|p| touched.contains(p))
        {
            self.stop_anim_timer();
            self.open_path(current, true);
        }
        self.last_synced_gallery_index = None;
        self.sync_gallery_to_active();
        self.update_title(true);
        self.request_redraw();
    }

    fn show_no_image(&mut self) {
        self.decode_generation = self.decode_generation.wrapping_add(1);
        self.scheduler.set_generation(self.decode_generation);
        self.scheduler.clear_prefetch();
        self.timer_prefetch_promote = None;
        self.demosaicing_current = false;
        self.loading_initial = false;
        self.current_path = None;
        self.current_meta = None;
        self.renderer.clear_image();
        self.status_hint = Some(
            if self.folder_index.all_items.is_empty() {
                "No images remaining in folder"
            } else {
                "No images match current filter"
            }
            .to_string(),
        );
        self.update_title(true);
        self.request_redraw();
    }
}

struct LinuxApp {
    config: Option<AppConfig>,
    early_decode: Option<EarlyDecodeHandle>,
    start_view: StartView,
    proxy: EventLoopProxy<AppUserEvent>,
    state: Option<LinuxState>,
}

impl ApplicationHandler<AppUserEvent> for LinuxApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.state.is_some() {
            return;
        }
        let config = self.config.take().unwrap_or_default();
        let mut attrs = WindowAttributes::default()
            .with_title("imgview")
            .with_inner_size(LogicalSize::new(
                config.window_width.max(400) as f64,
                config.window_height.max(300) as f64,
            ))
            .with_maximized(config.window_maximized);
        if let (Some(x), Some(y)) = (config.window_x, config.window_y) {
            attrs = attrs.with_position(PhysicalPosition::new(x, y));
        }
        if let Some(icon) = load_window_icon() {
            attrs = attrs.with_window_icon(Some(icon));
        }
        let Ok(window) = event_loop.create_window(attrs) else {
            eprintln!("imgview error: failed to create window");
            event_loop.exit();
            return;
        };
        let window = Arc::new(window);
        let scale_factor = window.scale_factor() as f32;

        let renderer = match WgpuRenderer::new(
            Arc::clone(&window),
            event_loop,
            &config,
            self.start_view.background_view(),
        ) {
            Ok(r) => r,
            Err(e) => {
                eprintln!("imgview error: {e}");
                event_loop.exit();
                return;
            }
        };

        let proxy_sched = self.proxy.clone();
        let scheduler = DecodeScheduler::new(move |event| {
            let _ = proxy_sched.send_event(AppUserEvent::Decode(event));
        });
        scheduler.set_generation(1);

        let proxy_thumb = self.proxy.clone();
        let thumb_scheduler =
            ThumbnailScheduler::new(recommended_thumb_max_dim(scale_factor * 96.0), move || {
                let _ = proxy_thumb.send_event(AppUserEvent::ThumbsReady);
            });

        let proxy_meta = self.proxy.clone();
        let recent_self_write = RecentSelfWrite::default();
        let meta_worker = MetadataWorker::new(Arc::clone(&recent_self_write), move |event| {
            let _ = proxy_meta.send_event(AppUserEvent::Metadata(event));
        });

        let single_instance_server = if config.single_instance {
            let p = self.proxy.clone();
            Some(SingleInstanceServer::start(move |path| {
                let _ = p.send_event(AppUserEvent::ExternalOpen(path));
            }))
        } else {
            None
        };

        let mut st = LinuxState {
            window,
            proxy: self.proxy.clone(),
            renderer,
            clipboard: LinuxClipboard::new(),
            scheduler,
            thumb_scheduler,
            meta_worker,
            single_instance_server,
            folder_watcher: None,
            core: AppCore::new(config, recent_self_write, None, false),
            popup_menu: None,
            wheel_nav_accum: 0.0,
            modifiers: ModifiersState::empty(),
            last_mouse_px: (0.0, 0.0),
            last_left_click: None,
            scale_factor,
            timer_hq_settle: None,
            timer_toast_expire: None,
            timer_tooltip_show: None,
            timer_anim_frame: None,
            timer_slideshow: None,
            timer_prefetch_promote: None,
            timer_hover_load: None,
            timer_drag: None,
            timer_filter_rebuild: None,
            timer_hide_rejected: None,
            occluded: false,
            should_close: false,
            file_op_thread: None,
            closing: false,
            cursor: CursorKind::Default,
        };

        let proxy_tasks = self.proxy.clone();
        st.core.tasks = Some(Arc::new(move |message| {
            let _ = proxy_tasks.send_event(AppUserEvent::Task(message));
        }));

        if let Some(early) = self.early_decode.take() {
            let path = early.path.clone();
            st.current_path = Some(path.clone());
            st.loading_initial = true;
            st.ensure_folder_loaded(&path);
            st.request_metadata_if_needed(&path);

            // The early decode bypasses `open_path`, so publish its generation here.
            st.scheduler.set_generation(st.decode_generation);
            let ready = {
                let mut guard = early.state.lock().unwrap();
                std::mem::replace(
                    &mut *guard,
                    EarlyDelivery::Bound {
                        proxy: self.proxy.clone(),
                        generation: st.decode_generation,
                    },
                )
            };
            match ready {
                EarlyDelivery::Finished(result) => {
                    st.handle_decode_event(DecodeEvent {
                        key: CacheKey::new(path, DecodeMode::FastPreview),
                        generation: st.decode_generation,
                        is_target: true,
                        is_progressive: false,
                        result,
                    });
                }
                EarlyDelivery::Progressive(prvw) => {
                    st.handle_decode_event(DecodeEvent {
                        key: CacheKey::new(path, DecodeMode::FastPreview),
                        generation: st.decode_generation,
                        is_target: true,
                        is_progressive: true,
                        result: Ok(prvw),
                    });
                }
                _ => {}
            }
            st.update_title(true);
        }
        match self.start_view {
            StartView::Image => {}
            StartView::Library => st.open_library(Selection::default()),
            StartView::Overview => {
                if st.current_path.is_none()
                    && let Some(folder) = st.config.last_folder.clone().filter(|f| f.is_dir())
                {
                    st.load_folder(folder);
                }
                if st.folder_index.folder.is_some() {
                    st.open_overview();
                }
            }
        }

        if st.core.config.keybinds_migrated {
            st.core.config.keybinds_migrated = false;
            st.core.save_config();
            st.show_toast("Shortcuts updated to simpler defaults — see Settings → Mouse & keys");
        }

        st.request_redraw();
        self.state = Some(st);
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: AppUserEvent) {
        let Some(st) = self.state.as_mut() else {
            return;
        };
        match event {
            AppUserEvent::Decode(ev) => st.handle_decode_event(ev),
            AppUserEvent::FolderScanned {
                folder,
                items,
                days,
                scan_gen,
            } => {
                st.folder_scan_in_flight = false;
                let is_latest = scan_gen == st.folder_scan_gen;
                if st.folder_scan_pending
                    && let Some(dir) = st.folder_index.folder.clone()
                {
                    st.start_folder_scan(dir);
                }
                if is_latest && !st.renaming && st.folder_index.folder.as_deref() == Some(folder.as_path()) {
                    let was_gallery_shown = st.is_gallery_shown();
                    let active = st.current_path.clone();
                    let c = &mut st.core;
                    c.sync_rejected_hide_to_index();
                    let filter = c.folder_index.filter.clone();
                    c.folder_index.set_items_with_filter(
                        folder,
                        (items, days),
                        filter,
                        &c.rating_cache,
                        active.as_deref(),
                    );
                    if st.overview.is_some()
                        || st.folder_index.wants_ratings()
                        || (!st.loading_initial && st.core.list_follows_metadata())
                    {
                        st.prefetch_missing_folder_metadata();
                    }
                    if was_gallery_shown != st.is_gallery_shown() {
                        st.refit_if_needed();
                    }
                    st.last_synced_gallery_index = None;
                    st.sync_gallery_to_active();
                    st.schedule_neighbor_prefetch(false, false);
                    st.update_title(true);
                    st.request_redraw();
                }
            }
            AppUserEvent::Task(message) => {
                let outcome = st.core.handle_task(message);
                st.apply_popup_outcome(outcome);
            }
            AppUserEvent::Library(message) => st.handle_library_message(message),
            AppUserEvent::FolderDirty(changed) => {
                // After a rename the folder is listed again anyway.
                if !st.renaming && st.reload_changed_files(&changed) {
                    if st.folder_scan_in_flight {
                        st.folder_scan_pending = true;
                    } else if let Some(folder) = st.folder_index.folder.clone() {
                        st.start_folder_scan(folder);
                    }
                }
            }
            AppUserEvent::ThumbsReady => {
                let batch = st.thumb_scheduler.drain_ready();
                let mut uploaded = false;
                for t in batch {
                    st.renderer.upload_thumbnail(&t);
                    uploaded = true;
                }
                if uploaded && st.is_gallery_shown() {
                    st.request_redraw();
                }
            }
            AppUserEvent::OverviewThumbsReady => st.receive_overview_thumbs(),
            AppUserEvent::FileOpDone(op, result, moved) => st.finish_file_op(&op, result, &moved),
            AppUserEvent::Metadata(ev) => {
                let fx = st.core.handle_metadata_event(&st.meta_worker, ev);
                if fx.schedule_overview_rebuild {
                    st.timer_filter_rebuild.get_or_insert_with(|| {
                        Instant::now() + Duration::from_millis(OVERVIEW_REBUILD_DELAY_MS)
                    });
                } else if fx.schedule_strip_rebuild {
                    st.timer_filter_rebuild
                        .get_or_insert_with(|| Instant::now() + Duration::from_millis(50));
                }
                if fx.rebuild_filter_now {
                    st.rebuild_gallery_filter_and_search();
                }
                if let Some((path, turn)) = fx.turned {
                    st.renderer.turn_path(&path, turn);
                    st.request_visible_thumbnails();
                }
                if fx.close && st.request_close() {
                    event_loop.exit();
                    return;
                }
                if fx.redraw {
                    st.request_redraw();
                }
                if fx.update_title {
                    st.update_title(true);
                }
                if let Some(msg) = fx.toast {
                    st.show_toast(msg);
                }
                if let Some(msg) = fx.undo_toast {
                    st.set_toast(ToastState::with_undo(msg));
                }
                if let Some(msg) = fx.warning {
                    st.show_warning(msg);
                }
                if let Some(pending) = fx.start_pending_file_op {
                    let (running, unsaved) =
                        (st.file_op_thread.is_some(), st.meta_worker.has_pending_writes());
                    let start = st.core.resume_file_op(pending, running, unsaved);
                    st.apply_file_op_start(start);
                }
            }
            AppUserEvent::ExternalOpen(path_opt) => {
                if std::mem::take(&mut st.closing) {
                    st.window.set_visible(true);
                }
                st.window.focus_window();
                if let Some(p) = path_opt {
                    st.close_overview(None);
                    st.open_path(p, false);
                }
            }
            AppUserEvent::AnimReady { generation, anim } => {
                if generation == st.decode_generation
                    && st.current_path.as_ref() == Some(&anim.path)
                    && anim.frames.len() > 1
                {
                    st.anim_frame_idx = 0;
                    st.anim_paused = false;
                    let delay = anim.frames[0].delay_ms.max(16) as u64;
                    st.active_anim = Some(anim);
                    if !st.occluded && !st.is_image_covered() {
                        st.timer_anim_frame = Some(Instant::now() + Duration::from_millis(delay));
                    }
                    st.request_redraw();
                }
            }
            AppUserEvent::Toast(msg) => st.show_toast(msg),
        }
        if st.closing && !st.is_file_op_active() {
            event_loop.exit();
        }
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        _window_id: WindowId,
        event: WindowEvent,
    ) {
        let Some(st) = self.state.as_mut() else {
            return;
        };

        if st.compare_input(&event) {
            if st.should_close && st.request_close() {
                event_loop.exit();
            }
            return;
        }
        match event {
            WindowEvent::CloseRequested => {
                if st.request_close() {
                    event_loop.exit();
                }
            }
            WindowEvent::Resized(size) => {
                if size.width == 0 || size.height == 0 {
                    st.pause_playback_timers();
                    st.scheduler.clear_prefetch();
                    st.ram_cache.clear();
                    st.core.unload_compared();
                    st.renderer.trim_for_minimize();
                    return;
                }
                st.renderer.resize(size.width, size.height);
                st.core.restore_compared();
                st.resume_playback_timers();
                st.refit_if_needed();
                st.last_synced_gallery_index = None;
                st.sync_gallery_to_active();
                if st.settings.open {
                    let (cw_dip, ch_dip) = st.renderer.client_size_dip();
                    st.core.settings_scroll_by(cw_dip, ch_dip, 0.0);
                }
                st.request_redraw();
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                let old_dim = st.thumb_scheduler.max_dim();
                st.scale_factor = scale_factor as f32;
                st.renderer.set_scale_factor(st.scale_factor);
                let new_dim = recommended_thumb_max_dim(st.scale_factor * 96.0);
                st.thumb_scheduler.set_max_dim(new_dim);
                if new_dim > old_dim {
                    st.renderer.clear_thumbnails();
                    st.request_visible_thumbnails();
                }
                st.refit_if_needed();
                st.relayout_overview();
                st.request_redraw();
            }
            WindowEvent::Occluded(true) => {
                st.occluded = true;
                st.pause_playback_timers();
                st.scheduler.clear_prefetch();
                st.ram_cache.clear();
                st.core.unload_compared();
                st.renderer.trim_for_minimize();
            }
            WindowEvent::Occluded(false) => {
                st.occluded = false;
                st.core.restore_compared();
                st.resume_playback_timers();
                // `trim_for_minimize` dropped the gallery thumbnails; fetch them again.
                st.request_visible_thumbnails();
                st.schedule_neighbor_prefetch(false, false);
                st.request_redraw();
            }
            WindowEvent::Focused(true) => st.core.check_library_for_changes(),
            WindowEvent::Focused(false) => {
                st.core.flush_deferred_library_query();
                st.dragging = false;
                st.core.cancel_drag();
                st.core.finish_marquee();
                st.timer_drag = None;
                st.gallery_drag = None;
                st.gallery_state.scrollbar_dragging = false;
                st.core.settings_cancel_drag();
                if st.core.cancel_panel_drag() {
                    st.relayout_overview();
                }
                st.cursor = CursorKind::Default;
                st.window.set_cursor(CursorIcon::Default);
                st.popup_menu = None;
                st.hovered_toolbar = None;
                st.gallery_state.hovered_index = None;
                st.gallery_state.scrollbar_hovered = false;
                if let Some(ov) = st.overview.as_mut() {
                    ov.ui.scrollbar_grab = None;
                    ov.ui.hovered = None;
                }
                st.modifiers = ModifiersState::empty();
                st.clear_tooltip();
                st.request_redraw();
            }
            WindowEvent::CursorLeft { .. } => {
                let mut changed = false;
                if st.hovered_toolbar.take().is_some() {
                    changed = true;
                }
                if st.gallery_state.hovered_index.take().is_some() {
                    st.hovered_image_changed();
                    changed = true;
                }
                if st.gallery_state.scrollbar_hovered {
                    st.gallery_state.scrollbar_hovered = false;
                    changed = true;
                }
                if let Some(ov) = st.overview.as_mut() {
                    changed |= ov.ui.hovered.take().is_some();
                }
                if st.core.panels.close_hovered.take().is_some() {
                    changed = true;
                }
                st.clear_tooltip();
                if changed {
                    st.request_redraw();
                }
            }
            WindowEvent::ModifiersChanged(mods) => {
                st.modifiers = mods.state();
            }
            WindowEvent::DroppedFile(path) => {
                if !st.settings.open {
                    let abs = std::path::absolute(&path).unwrap_or(path);
                    let target = if abs.is_dir() {
                        first_image_in_folder(&abs, &st.config).unwrap_or(abs)
                    } else {
                        abs
                    };
                    st.close_overview(None);
                    st.open_path(target, false);
                }
            }
            WindowEvent::KeyboardInput { event, .. } => {
                if event.state != ElementState::Pressed {
                    st.core.flush_deferred_library_query();
                    return;
                }
                let PhysicalKey::Code(code) = event.physical_key else {
                    return;
                };
                if st.popup_menu.is_some() {
                    // Other keys must not change what is behind the open menu.
                    if code == KeyCode::Escape {
                        st.popup_menu = None;
                        st.request_redraw();
                    }
                    return;
                }
                if st.core.is_dragging_panel() {
                    // Other keys must not change what is being dragged.
                    if code == KeyCode::Escape {
                        st.core.cancel_panel_drag();
                        st.relayout_overview();
                        st.cursor = CursorKind::Default;
                        st.window.set_cursor(CursorIcon::Default);
                        st.request_redraw();
                    }
                    return;
                }
                if st.core.is_dragging_images() {
                    // Other keys must not change what is being dragged.
                    if code == KeyCode::Escape {
                        st.core.cancel_drag();
                        st.request_redraw();
                    }
                    return;
                }
                if st.core.is_marquee_selecting() {
                    if code == KeyCode::Escape {
                        st.core.cancel_marquee();
                        st.timer_drag = None;
                        st.request_redraw();
                    }
                    return;
                }
                if let Some(target_action) = st.settings.capturing_action {
                    if code == KeyCode::Escape {
                        st.settings.capturing_action = None;
                    } else if code == KeyCode::Delete
                        && !st.modifiers.control_key()
                        && !st.modifiers.shift_key()
                        && !st.modifiers.alt_key()
                    {
                        let toast = st.core.clear_captured_keybind(target_action);
                        st.show_toast(toast);
                    } else if let Some(new_chord) = keycode_to_keychord(code, st.modifiers) {
                        let toast = st.core.apply_keybind_capture(target_action, new_chord);
                        st.show_toast(toast);
                    }
                    st.request_redraw();
                    return;
                }
                if st.settings.open {
                    if code == KeyCode::Escape {
                        if st.core.settings_key(&TextKey::Escape) {
                            st.request_redraw();
                        } else {
                            st.core.toggle_settings();
                            st.clear_tooltip();
                            st.request_redraw();
                        }
                    } else if let Some(chord) = keycode_to_keychord(code, st.modifiers)
                        && let Some(
                            action @ (Action::OpenSettings
                            | Action::CloseWindow
                            | Action::ToggleSearch
                            | Action::NextFolder
                            | Action::PrevFolder),
                        ) = st.config.action_for_chord(&chord)
                    {
                        match action {
                            Action::ToggleSearch => {
                                st.core.focus_settings_search();
                                st.request_redraw();
                            }
                            Action::NextFolder | Action::PrevFolder => {
                                st.core.cycle_settings_tab(action == Action::NextFolder);
                                st.request_redraw();
                            }
                            _ => st.handle_action(action),
                        }
                    } else if let Some(key) = st.text_key(code) {
                        if st.core.settings_key(&key) {
                            st.request_redraw();
                        }
                    } else if !st.modifiers.control_key()
                        && !st.modifiers.alt_key()
                        && let Some(text) = event.text.as_deref()
                        && st.core.settings_key(&TextKey::Insert(text.to_string()))
                    {
                        st.request_redraw();
                    }
                    return;
                }
                if st.sort_menu.open && code == KeyCode::Escape {
                    st.sort_menu.close();
                    st.request_redraw();
                    return;
                }
                if st.filter_menu.open && code == KeyCode::Escape {
                    st.filter_menu.open = false;
                    st.filter_menu.hovered_hit = None;
                    st.request_redraw();
                    return;
                }
                if st.core.is_popup_open()
                    || (st.search_bar.open && st.search_bar.focused)
                    || st.core.has_properties_text_focus()
                {
                    if let Some(key) = st.text_key(code) {
                        st.handle_text_key(&key, code);
                    } else if let Some(chord) = keycode_to_keychord(code, st.modifiers)
                        && let Some(action) = st.config.action_for_chord(&chord)
                        && (chord.ctrl || chord.alt || chord.key.starts_with('F') && chord.key.len() > 1)
                        && match action {
                            Action::CloseWindow => true,
                            Action::UndoMetadata => {
                                st.tag_picker.open
                                    || st.browse.open
                                    || st.core.has_properties_text_focus()
                            }
                            Action::EditTags => st.tag_picker.open,
                            Action::TogglePropertiesPanel => st.core.has_properties_text_focus(),
                            Action::ToggleBrowse => st.browse.open || !st.core.is_popup_open(),
                            Action::ToggleSearch
                            | Action::ToggleFilterMenu
                            | Action::ToggleSortMenu
                            | Action::ClearFilters => !st.core.is_popup_open(),
                            _ => false,
                        }
                    {
                        st.handle_action(action);
                    } else if !st.modifiers.control_key()
                        && !st.modifiers.alt_key()
                        && let Some(text) = event.text.as_deref()
                    {
                        st.handle_text_key(&TextKey::Insert(text.to_string()), code);
                    }
                    return;
                }
                if code == KeyCode::Escape && st.search_bar.open {
                    st.search_bar.close_and_clear();
                    st.folder_index.search_query.clear();
                    st.rebuild_gallery_filter_and_search();
                    return;
                }
                if st.overview.is_some() && st.handle_overview_key(code) {
                    return;
                }
                if code == KeyCode::Escape && st.fullscreen {
                    st.handle_action(Action::ToggleFullscreen);
                    return;
                }
                if code == KeyCode::Escape && st.slideshow_active {
                    st.handle_action(Action::ToggleSlideshow);
                    return;
                }
                if code == KeyCode::Escape && st.core.escape_opens_grid() {
                    st.open_overview();
                    return;
                }
                if let Some(chord) = keycode_to_keychord(code, st.modifiers)
                    && let Some(action) = st.config.action_for_chord(&chord)
                {
                    st.key_auto_repeat = event.repeat;
                    st.handle_action(action);
                    st.key_auto_repeat = false;
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                let (x_dip, y_dip) = st.px_to_dip(position.x, position.y);
                let (dx, dy) = (position.x - st.last_mouse_px.0, position.y - st.last_mouse_px.1);
                st.last_mouse_px = (position.x, position.y);

                if let Some(ref mut menu) = st.popup_menu {
                    let prev = menu.hovered_index;
                    menu.hovered_index = menu.hit_test(x_dip, y_dip);
                    if menu.hovered_index != prev {
                        st.request_redraw();
                    }
                    return;
                }

                if st.settings.open {
                    let (cw_dip, ch_dip) = st.renderer.client_size_dip();
                    if st.core.settings_mouse_move(cw_dip, ch_dip, x_dip, y_dip) {
                        st.request_redraw();
                    }
                    return;
                }

                if st.core.is_dragging_panel() {
                    let (cw_dip, ch_dip) = st.renderer.client_size_dip();
                    if st.core.panel_mouse_move(cw_dip, ch_dip, x_dip, y_dip) {
                        if st.overview.is_some() {
                            st.relayout_overview();
                        } else {
                            st.refit_if_needed();
                            st.request_redraw();
                        }
                    }
                    st.update_cursor(x_dip, y_dip);
                    return;
                }

                if st.core.drag.is_some() {
                    st.drag_images(x_dip, y_dip);
                    return;
                }

                if st.core.is_marquee_selecting() {
                    let (cw_dip, ch_dip) = st.renderer.client_size_dip();
                    let (redraw, needs_scroll) =
                        st.core.update_marquee(cw_dip, ch_dip, x_dip, y_dip);
                    if needs_scroll && st.timer_drag.is_none() {
                        st.timer_drag = Some(Instant::now() + drag::TICK);
                    }
                    if redraw {
                        st.request_redraw();
                    }
                    return;
                }

                if st.dragging {
                    st.camera.pan_by(dx, dy);
                    st.schedule_hq_settle();
                    st.request_redraw();
                    return;
                }

                if st.gallery_drag.is_some() {
                    let (cw_dip, ch_dip) = st.renderer.client_size_dip();
                    let count = st.folder_index.items.len();
                    let c = &mut st.core;
                    let mut refresh = false;
                    if let Some(ref mut drag) = c.gallery_drag {
                        match drag {
                            GalleryDragState::Scrollbar { grab_offset_dip } => {
                                if let Some((track, thumb)) =
                                    c.gallery_state.scrollbar_rects(count, cw_dip, ch_dip)
                                {
                                    c.gallery_state.scroll_from_thumb_x(
                                        x_dip - *grab_offset_dip,
                                        track,
                                        thumb.width(),
                                        count,
                                        cw_dip,
                                    );
                                    refresh = true;
                                }
                            }
                            GalleryDragState::Strip {
                                start_x_dip,
                                start_scroll_x,
                                moved,
                                ..
                            } => {
                                let delta = x_dip - *start_x_dip;
                                if delta.abs() > 4.0 || *moved {
                                    c.gallery_state.scroll_x_dip = (*start_scroll_x - delta)
                                        .clamp(0.0, GalleryState::max_scroll(count, cw_dip));
                                    *moved = true;
                                    refresh = true;
                                }
                            }
                        }
                    }
                    if refresh {
                        st.request_visible_thumbnails();
                        st.request_redraw();
                    }
                    return;
                }

                if st.overview.as_ref().is_some_and(|ov| ov.ui.scrollbar_grab.is_some()) {
                    let grid = st.overview_grid();
                    if let Some(ov) = st.overview.as_mut() {
                        ov.ui.drag_scrollbar(&grid, y_dip);
                    }
                    st.request_visible_thumbnails();
                    st.request_redraw();
                    return;
                }

                // Hover states & tooltips
                let (cw_dip, ch_dip) = st.renderer.client_size_dip();
                if st.core.hover_popups(cw_dip, ch_dip, x_dip, y_dip)
                    | st.core.sidebar_hover(cw_dip, ch_dip, x_dip, y_dip)
                    | st.core.panel_mouse_move(cw_dip, ch_dip, x_dip, y_dip)
                {
                    st.request_redraw();
                }
                st.update_cursor(x_dip, y_dip);

                let overview_tip = st.hover_overview(x_dip, y_dip);
                if st.is_toolbar_shown() && y_dip <= TOOLBAR_HEIGHT_DIP {
                    let tb = st.toolbar_layout();
                    let hit = tb
                        .buttons
                        .iter()
                        .find(|b| b.rect.contains(x_dip, y_dip))
                        .map(|b| (b.icon, b.rect));
                    let next_icon = hit.map(|(i, _)| i);
                    if next_icon != st.hovered_toolbar {
                        st.hovered_toolbar = next_icon;
                        st.request_redraw();
                    }
                    if let Some((icon, rect)) = hit {
                        st.update_hover_tooltip(Some(TooltipState {
                            text: toolbar_tooltip(icon, &st.config),
                            anchor_x_dip: (rect.left + rect.right) * 0.5,
                            anchor_y_dip: rect.bottom,
                            below: true,
                        }));
                    } else {
                        st.clear_tooltip();
                    }
                    return;
                }
                if st.hovered_toolbar.take().is_some() {
                    st.request_redraw();
                }

                if st.is_gallery_shown() {
                    let (cw_dip, ch_dip) = st.renderer.client_size_dip();
                    let prev_hov = st.gallery_state.hovered_index;
                    st.gallery_state.hovered_index = st.gallery_state.hit_test(
                        x_dip,
                        y_dip,
                        st.folder_index.items.len(),
                        cw_dip,
                        ch_dip,
                    );
                    if st.gallery_state.hovered_index != prev_hov {
                        st.hovered_image_changed();
                        st.request_redraw();
                    }
                    let sb_hov = st
                        .gallery_state
                        .scrollbar_at(y_dip, st.folder_index.items.len(), cw_dip, ch_dip)
                        .is_some();
                    if sb_hov != st.gallery_state.scrollbar_hovered {
                        st.gallery_state.scrollbar_hovered = sb_hov;
                        st.request_redraw();
                    }
                }
                let tip = overview_tip
                    .or_else(|| st.core.shortened_tip(cw_dip, ch_dip, x_dip, y_dip));
                st.update_hover_tooltip(tip);
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let (x_dip, y_dip) = st.px_to_dip(st.last_mouse_px.0, st.last_mouse_px.1);
                let (cw_dip, ch_dip) = st.renderer.client_size_dip();

                if state == ElementState::Pressed
                    && let Some(menu) = st.popup_menu.take()
                {
                    if let Some(idx) = menu.hit_test(x_dip, y_dip)
                        && let Some(cmd) = menu.command_at(idx)
                    {
                        st.handle_menu_command(cmd);
                    }
                    st.request_redraw();
                    return;
                }

                match (button, state) {
                    (MouseButton::Back | MouseButton::Forward, ElementState::Released) => {
                        if !st.settings.open
                            && !st.dragging
                            && st.gallery_drag.is_none()
                            && st.overview.is_none()
                            && !st.core.is_menu_open()
                        {
                            st.handle_action(if button == MouseButton::Back {
                                Action::PrevImage
                            } else {
                                Action::NextImage
                            });
                        }
                    }
                    (MouseButton::Right, ElementState::Released) => {
                        if st.settings.open
                            || st.dragging
                            || st.gallery_drag.is_some()
                            || st.core.drag.is_some()
                        {
                            return;
                        }
                        if st.overview.is_some() {
                            let in_toolbar =
                                st.is_toolbar_shown() && y_dip <= TOOLBAR_HEIGHT_DIP;
                            let over_popup =
                                st.core.is_over_popup(cw_dip, ch_dip, x_dip, y_dip);
                            let over_sidebar =
                                st.core.is_over_sidebar(cw_dip, ch_dip, x_dip, y_dip);
                            if over_sidebar && !in_toolbar && !over_popup {
                                let entries = st.core.sidebar_menu(cw_dip, ch_dip, x_dip, y_dip);
                                if !entries.is_empty() {
                                    st.show_menu(entries, x_dip, y_dip);
                                }
                            } else if !in_toolbar && !over_popup {
                                st.show_overview_menu(x_dip, y_dip);
                            }
                            return;
                        }
                        if st.core.is_over_popup(cw_dip, ch_dip, x_dip, y_dip) {
                            return;
                        }
                        let entries = st.core.context_menu();
                        st.show_menu(entries, x_dip, y_dip);
                    }
                    (MouseButton::Middle, ElementState::Pressed) => {
                        if st.config.exclude_click == ExcludeClick::Middle
                            && st.core.exclude_at(cw_dip, ch_dip, x_dip, y_dip)
                        {
                            st.rebuild_gallery_filter_and_search();
                            st.request_redraw();
                        }
                    }
                    (MouseButton::Left, ElementState::Pressed) => {
                        st.clear_tooltip();
                        if let Some(outcome) = st.core.toast_click(cw_dip, ch_dip, x_dip, y_dip) {
                            st.apply_popup_outcome(outcome);
                            return;
                        }
                        let (alt, ctrl, shift) =
                            (st.modifiers.alt_key(), st.modifiers.control_key(), st.modifiers.shift_key());
                        if st.core.is_exclude_click(alt, ctrl, shift)
                            && st.core.exclude_at(cw_dip, ch_dip, x_dip, y_dip)
                        {
                            st.rebuild_gallery_filter_and_search();
                            st.request_redraw();
                            return;
                        }
                        if st.settings.open {
                            st.handle_settings_click(x_dip, y_dip);
                            return;
                        }
                        if st.sort_menu.open {
                            st.handle_sort_menu_click(x_dip, y_dip);
                            return;
                        }
                        if st.core.is_popup_open() {
                            let outcome = st.core.popup_click(cw_dip, ch_dip, x_dip, y_dip);
                            st.apply_popup_outcome(outcome);
                            return;
                        }
                        if st.filter_menu.open {
                            let changed = st.core.filter_menu_click(cw_dip, ch_dip, x_dip, y_dip);
                            if changed {
                                st.rebuild_gallery_filter_and_search();
                            }
                            st.request_redraw();
                            return;
                        }
                        if st.search_bar.open {
                            let sb = st.core.search_bar_layout(cw_dip, ch_dip);
                            if sb.bar_rect.contains(x_dip, y_dip) {
                                if sb.close_rect.contains(x_dip, y_dip) {
                                    st.search_bar.close_and_clear();
                                    st.folder_index.search_query.clear();
                                    st.rebuild_gallery_filter_and_search();
                                } else {
                                    st.search_bar.focused = true;
                                    st.search_bar.select_all = false;
                                    st.search_bar.cursor = st.search_bar.query.chars().count();
                                    st.request_redraw();
                                }
                                return;
                            } else if st.search_bar.focused {
                                st.search_bar.focused = false;
                                st.search_bar.select_all = false;
                                st.request_redraw();
                            }
                        }
                        if st.is_toolbar_shown() && y_dip <= TOOLBAR_HEIGHT_DIP {
                            let tb = st.toolbar_layout();
                            if let Some(btn) = tb
                                .buttons
                                .iter()
                                .find(|b| b.enabled && b.rect.contains(x_dip, y_dip))
                            {
                                st.handle_toolbar_click(btn.icon, btn.rect.right);
                            }
                            return;
                        }
                        if st.core.empty_show_rejected_click(cw_dip, ch_dip, x_dip, y_dip) {
                            st.rebuild_gallery_filter_and_search();
                            return;
                        }
                        if st.overview.is_some() {
                            if st.sidebar_mouse_down(x_dip, y_dip) {
                                return;
                            }
                            st.overview_mouse_down(x_dip, y_dip);
                            return;
                        }
                        if st.core.panel_layout(cw_dip, ch_dip).panels.iter().any(|p| {
                            p.rect.contains(x_dip, y_dip) || p.resize_edge.contains(x_dip, y_dip)
                        }) {
                            let double = st.take_double_click();
                            if !double {
                                st.last_left_click = Some((Instant::now(), st.last_mouse_px));
                            }
                            match st.core.panel_mouse_down(cw_dip, ch_dip, x_dip, y_dip, double) {
                                PanelMouseOutcome::CaptureMouse => {
                                    st.update_cursor(x_dip, y_dip);
                                    st.request_redraw();
                                    return;
                                }
                                PanelMouseOutcome::Handled => {
                                    st.refit_if_needed();
                                    st.update_cursor(x_dip, y_dip);
                                    st.request_redraw();
                                    return;
                                }
                                PanelMouseOutcome::Outside => {}
                            }
                            let alt = st.modifiers.alt_key();
                            if let Some(outcome) =
                                st.core.properties_click(cw_dip, ch_dip, x_dip, y_dip, alt)
                            {
                                st.apply_popup_outcome(outcome);
                                return;
                            }
                        }
                        if st.is_gallery_shown() && y_dip >= (ch_dip - GALLERY_HEIGHT_DIP).max(0.0) {
                            let count = st.folder_index.items.len();
                            if let Some((track, thumb)) =
                                st.gallery_state.scrollbar_at(y_dip, count, cw_dip, ch_dip)
                            {
                                let grab = if x_dip >= thumb.left && x_dip <= thumb.right {
                                    x_dip - thumb.left
                                } else {
                                    let off = thumb.width() * 0.5;
                                    st.gallery_state.scroll_from_thumb_x(
                                        x_dip - off,
                                        track,
                                        thumb.width(),
                                        count,
                                        cw_dip,
                                    );
                                    st.request_visible_thumbnails();
                                    st.request_redraw();
                                    off
                                };
                                st.gallery_state.scrollbar_dragging = true;
                                st.gallery_drag =
                                    Some(GalleryDragState::Scrollbar { grab_offset_dip: grab });
                                return;
                            }
                            let clicked_idx =
                                st.gallery_state.hit_test(x_dip, y_dip, count, cw_dip, ch_dip);
                            st.gallery_drag = Some(GalleryDragState::Strip {
                                start_x_dip: x_dip,
                                start_scroll_x: st.gallery_state.scroll_x_dip,
                                clicked_idx,
                                moved: false,
                            });
                            return;
                        }

                        // Double-click detection on canvas
                        let now = Instant::now();
                        let is_dbl = st.last_left_click.is_some_and(|(t, (lx, ly))| {
                            now.duration_since(t) < Duration::from_millis(DOUBLE_CLICK_MS)
                                && (st.last_mouse_px.0 - lx).abs() < 6.0
                                && (st.last_mouse_px.1 - ly).abs() < 6.0
                        });
                        if is_dbl {
                            st.last_left_click = None;
                            match st.config.double_click_action {
                                DoubleClickAction::ToggleFullscreen => {
                                    st.handle_action(Action::ToggleFullscreen)
                                }
                                DoubleClickAction::ToggleZoomFit100 => {
                                    if st.camera.fit_mode {
                                        st.handle_action(Action::Zoom100)
                                    } else {
                                        st.handle_action(Action::ZoomFit)
                                    }
                                }
                                DoubleClickAction::None => {}
                            }
                            return;
                        }
                        st.last_left_click = Some((now, st.last_mouse_px));
                        st.dragging = true;
                    }
                    (MouseButton::Left, ElementState::Released) if st.core.is_dragging_panel() => {
                        match st.core.panel_mouse_up(cw_dip, ch_dip, x_dip, y_dip) {
                            PanelReleaseOutcome::ClickThrough => {
                                if let Some(out) =
                                    st.core.browse_docked_click(cw_dip, ch_dip, x_dip, y_dip)
                                {
                                    st.apply_popup_outcome(out);
                                } else {
                                    let outcome =
                                        st.core.sidebar_click(cw_dip, ch_dip, x_dip, y_dip, false);
                                    st.apply_sidebar_outcome(outcome);
                                }
                            }
                            PanelReleaseOutcome::Handled => {
                                if st.overview.is_some() {
                                    st.relayout_overview();
                                } else {
                                    st.refit_if_needed();
                                    st.request_redraw();
                                }
                            }
                            PanelReleaseOutcome::None => {}
                        }
                        st.update_cursor(x_dip, y_dip);
                    }
                    (MouseButton::Left, ElementState::Released) if st.core.drag.is_some() => {
                        let copy = st.modifiers.control_key();
                        let outcome = st.core.drop_images(cw_dip, ch_dip, copy);
                        st.apply_popup_outcome(outcome);
                    }
                    (MouseButton::Left, ElementState::Released) if st.core.is_marquee_selecting() => {
                        st.core.finish_marquee();
                        st.timer_drag = None;
                        st.request_redraw();
                    }
                    (MouseButton::Left, ElementState::Released) => {
                        st.dragging = false;
                        if let Some(ov) = st.overview.as_mut()
                            && ov.ui.scrollbar_grab.take().is_some()
                        {
                            st.request_redraw();
                        }
                        if let Some(title_changed) = st.core.settings_release() {
                            if title_changed {
                                st.update_title(true);
                            }
                            st.request_redraw();
                        }
                        if st.settings.open {
                            return;
                        }
                        if let Some(drag) = st.gallery_drag.take() {
                            st.gallery_state.scrollbar_dragging = false;
                            if let GalleryDragState::Strip {
                                clicked_idx: Some(idx),
                                moved: false,
                                ..
                            } = drag
                                && let Some(p) = st.folder_index.jump_to(idx)
                            {
                                st.open_path(p, false);
                            }
                            st.request_redraw();
                        }
                    }
                    _ => {}
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                if let Some(ref mut menu) = st.popup_menu {
                    if menu.max_scroll_y_dip > 0.0 {
                        let dy_lines = match delta {
                            MouseScrollDelta::LineDelta(_, y) => y,
                            MouseScrollDelta::PixelDelta(p) => {
                                p.y as f32 / (32.0 * st.scale_factor.max(0.5))
                            }
                        };
                        menu.scroll_by(-dy_lines * POPUP_ITEM_H_DIP * 1.5);
                        let s = st.scale_factor.max(0.5);
                        let (x_dip, y_dip) = (
                            (st.last_mouse_px.0 as f32) / s,
                            (st.last_mouse_px.1 as f32) / s,
                        );
                        menu.hovered_index = menu.hit_test(x_dip, y_dip);
                        st.request_redraw();
                    }
                    return;
                }
                let is_trackpad = matches!(delta, MouseScrollDelta::PixelDelta(_));
                let px_scale = f64::from(st.scale_factor.max(0.5));
                let (dx_lines, dy_lines, raw_px) = match delta {
                    MouseScrollDelta::LineDelta(x, y) => (x, y, None),
                    MouseScrollDelta::PixelDelta(p) => {
                        let div = (32.0 * px_scale) as f32;
                        (p.x as f32 / div, p.y as f32 / div, Some((p.x, p.y)))
                    }
                };
                let (x_dip, y_dip) = st.px_to_dip(st.last_mouse_px.0, st.last_mouse_px.1);
                let (cw_dip, ch_dip) = st.renderer.client_size_dip();

                if st.settings.open {
                    st.core.settings_scroll_by(cw_dip, ch_dip, -dy_lines * 60.0);
                    st.request_redraw();
                    return;
                }
                if st.core.is_popup_open() {
                    st.core.popup_scroll(cw_dip, ch_dip, -(dy_lines * 3.0).round() as isize);
                    st.request_redraw();
                    return;
                }
                if st.core.is_menu_open() || st.popup_menu.is_some() {
                    return; // Scrolling must not change what is behind the open menu.
                }
                if st.core.is_over_sidebar(cw_dip, ch_dip, x_dip, y_dip) {
                    st.core.sidebar_scroll(cw_dip, ch_dip, -dy_lines * 3.0);
                    st.request_redraw();
                    return;
                }
                if st.core.is_over_browse_panel(cw_dip, ch_dip, x_dip, y_dip) {
                    st.core.browse_docked_scroll(cw_dip, ch_dip, -dy_lines * 3.0);
                    st.request_redraw();
                    return;
                }
                if st.core.is_over_properties(cw_dip, ch_dip, x_dip, y_dip) {
                    st.core.properties_scroll(cw_dip, ch_dip, -dy_lines * 3.0);
                    st.request_redraw();
                    return;
                }
                if st.overview.is_some() {
                    st.clear_tooltip();
                    st.overview_wheel(match raw_px {
                        Some((_, py)) => (py / px_scale) as f32,
                        None => dy_lines * 120.0,
                    });
                    return;
                }
                if st.is_gallery_shown() && y_dip >= (ch_dip - GALLERY_HEIGHT_DIP).max(0.0) {
                    let scroll = if dx_lines.abs() > dy_lines.abs() {
                        -dx_lines * 72.0
                    } else {
                        -dy_lines * 72.0
                    };
                    let count = st.folder_index.items.len();
                    st.gallery_state.scroll_by(scroll, count, cw_dip);
                    st.request_visible_thumbnails();
                    st.request_redraw();
                    return;
                }

                if st.config.trackpad_pan
                    && is_trackpad
                    && let Some((px, py)) = raw_px
                {
                    let zoom_mod_down = match st.config.trackpad_zoom_modifier {
                        TrackpadZoomModifier::Ctrl => st.modifiers.control_key(),
                        TrackpadZoomModifier::Alt => st.modifiers.alt_key(),
                        TrackpadZoomModifier::Shift => st.modifiers.shift_key(),
                    };
                    if zoom_mod_down {
                        let factor = 1.15_f64.powf(dy_lines as f64);
                        let vp = st.viewport_px();
                        let (mx, my) = st.last_mouse_px;
                        st.camera.zoom_at_cursor(mx, my, factor, vp);
                        st.schedule_hq_settle();
                        st.update_title(false);
                        st.request_redraw();
                    } else {
                        st.camera.pan_by(px, py);
                        st.schedule_hq_settle();
                        st.request_redraw();
                    }
                    return;
                }

                let force_zoom = st.modifiers.control_key();
                if st.config.wheel_behavior == WheelBehavior::Navigate && !force_zoom {
                    st.wheel_nav_accum += dy_lines;
                    while st.wheel_nav_accum >= 1.0 {
                        st.wheel_nav_accum -= 1.0;
                        st.handle_action(Action::PrevImage);
                    }
                    while st.wheel_nav_accum <= -1.0 {
                        st.wheel_nav_accum += 1.0;
                        st.handle_action(Action::NextImage);
                    }
                } else {
                    let factor = 1.15_f64.powf(dy_lines as f64);
                    let vp = st.viewport_px();
                    let (mx, my) = st.last_mouse_px;
                    st.camera.zoom_at_cursor(mx, my, factor, vp);
                    st.schedule_hq_settle();
                    st.update_title(false);
                    st.request_redraw();
                }
            }
            WindowEvent::PinchGesture { delta, .. } => {
                if st.settings.open || st.overview.is_some() || !delta.is_finite() || delta.abs() <= f64::EPSILON {
                    return;
                }
                let factor = (1.0 + delta).clamp(0.25, 4.0);
                let vp = st.viewport_px();
                let (mx, my) = st.last_mouse_px;
                st.camera.zoom_at_cursor(mx, my, factor, vp);
                st.schedule_hq_settle();
                st.update_title(false);
                st.request_redraw();
            }
            WindowEvent::RedrawRequested => {
                let (cw_dip, ch_dip) = st.renderer.client_size_dip();
                let c = &st.core;
                let toolbar = c.toolbar_layout(cw_dip);
                let show_toolbar = c.is_toolbar_shown();
                let show_gallery = c.is_gallery_shown();
                let transform = c.combined_transform();
                let anim_frame_info = c.anim_frame_info();
                let img_has_alpha = c.current_meta.as_ref().is_some_and(|m| m.has_alpha);
                let hist = c
                    .cached_histogram
                    .as_ref()
                    .filter(|(p, _)| c.current_path.as_deref() == Some(p.as_path()))
                    .map(|(_, h)| h);
                let status_hint = if c.demosaicing_current {
                    Some("Demosaicing RAW…")
                } else {
                    c.status_hint.as_deref()
                };
                let compared = c.compare_frames(st.window_size());
                let overview = c.overview_frame(cw_dip, ch_dip).filter(|_| compared.is_none());
                // Nothing of the image is drawn below what covers the canvas.
                let covered = c.is_image_covered();
                let no_search = SearchBarState::default();
                let panels = c.panels(cw_dip, ch_dip);
                let outcome = st.renderer.render(&RenderFrameParams {
                    camera: &c.camera,
                    transform,
                    img_has_alpha,
                    view: c.active_view(),
                    config: &c.config,
                    show_toolbar,
                    show_gallery,
                    toolbar: &toolbar,
                    hovered_toolbar: c.hovered_toolbar,
                    gallery_items: &c.folder_index.items,
                    gallery_total_count: c.folder_index.total(),
                    index: &c.folder_index,
                    gallery_filter: &c.folder_index.filter,
                    panels: &panels,
                    search_bar: if compared.is_some() { &no_search } else { &c.search_bar },
                    active_folder_index: c.folder_index.current_index,
                    ratings: &c.rating_cache,
                    gallery_state: &c.gallery_state,
                    info_hud_visible: c.info_hud_visible && !covered,
                    current_path: c.current_path.as_deref(),
                    current_meta: c.current_meta.as_ref(),
                    anim_frame_info,
                    histogram: hist,
                    tooltip: c.active_tooltip.as_ref(),
                    popup_menu: st.popup_menu.as_ref(),
                    interactive_motion: c.interactive_motion,
                    status_hint: status_hint.filter(|_| !covered),
                    suppress_empty_prompt: c.loading_initial || covered || c.all_rejected_count().is_some(),
                    overview,
                    compared: compared.as_deref(),
                });
                if let Some(compare) = st.core.compare.as_mut() {
                    // A frame that wasn't drawn has not taken them.
                    if outcome == RenderOutcome::Ok {
                        compare.release_pixels();
                    }
                }
                if outcome == RenderOutcome::NeedsRedraw {
                    st.request_redraw();
                }
            }
            _ => {}
        }

        if st.should_close && st.request_close() {
            event_loop.exit();
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let Some(st) = self.state.as_mut() else {
            return;
        };
        if let Some(next_deadline) = st.process_timers() {
            event_loop.set_control_flow(ControlFlow::WaitUntil(next_deadline));
        } else {
            event_loop.set_control_flow(ControlFlow::Wait);
        }
    }
}

fn keycode_to_keychord(code: KeyCode, mods: ModifiersState) -> Option<KeyChord> {
    let key = match code {
        KeyCode::ArrowRight => "Right",
        KeyCode::ArrowLeft => "Left",
        KeyCode::ArrowUp => "Up",
        KeyCode::ArrowDown => "Down",
        KeyCode::Home => "Home",
        KeyCode::End => "End",
        KeyCode::PageUp => "PageUp",
        KeyCode::PageDown => "PageDown",
        KeyCode::Space => "Space",
        KeyCode::Enter | KeyCode::NumpadEnter => "Enter",
        KeyCode::Escape => "Escape",
        KeyCode::Insert => "Insert",
        KeyCode::Delete => "Delete",
        KeyCode::Backspace => "Backspace",
        KeyCode::Tab => "Tab",
        KeyCode::Semicolon => ";",
        KeyCode::Equal => "=",
        KeyCode::Comma => ",",
        KeyCode::Minus => "-",
        KeyCode::Period => ".",
        KeyCode::Slash => "/",
        KeyCode::Backquote => "`",
        KeyCode::BracketLeft => "[",
        KeyCode::Backslash => "\\",
        KeyCode::BracketRight => "]",
        KeyCode::Quote => "'",
        KeyCode::Numpad0 => "Numpad0",
        KeyCode::Numpad1 => "Numpad1",
        KeyCode::Numpad2 => "Numpad2",
        KeyCode::Numpad3 => "Numpad3",
        KeyCode::Numpad4 => "Numpad4",
        KeyCode::Numpad5 => "Numpad5",
        KeyCode::Numpad6 => "Numpad6",
        KeyCode::Numpad7 => "Numpad7",
        KeyCode::Numpad8 => "Numpad8",
        KeyCode::Numpad9 => "Numpad9",
        KeyCode::NumpadMultiply => "NumpadMultiply",
        KeyCode::NumpadAdd => "NumpadAdd",
        KeyCode::NumpadSubtract => "NumpadSubtract",
        KeyCode::NumpadDecimal => "NumpadDecimal",
        KeyCode::NumpadDivide => "NumpadDivide",
        KeyCode::Digit0 => "0",
        KeyCode::Digit1 => "1",
        KeyCode::Digit2 => "2",
        KeyCode::Digit3 => "3",
        KeyCode::Digit4 => "4",
        KeyCode::Digit5 => "5",
        KeyCode::Digit6 => "6",
        KeyCode::Digit7 => "7",
        KeyCode::Digit8 => "8",
        KeyCode::Digit9 => "9",
        KeyCode::KeyA => "A",
        KeyCode::KeyB => "B",
        KeyCode::KeyC => "C",
        KeyCode::KeyD => "D",
        KeyCode::KeyE => "E",
        KeyCode::KeyF => "F",
        KeyCode::KeyG => "G",
        KeyCode::KeyH => "H",
        KeyCode::KeyI => "I",
        KeyCode::KeyJ => "J",
        KeyCode::KeyK => "K",
        KeyCode::KeyL => "L",
        KeyCode::KeyM => "M",
        KeyCode::KeyN => "N",
        KeyCode::KeyO => "O",
        KeyCode::KeyP => "P",
        KeyCode::KeyQ => "Q",
        KeyCode::KeyR => "R",
        KeyCode::KeyS => "S",
        KeyCode::KeyT => "T",
        KeyCode::KeyU => "U",
        KeyCode::KeyV => "V",
        KeyCode::KeyW => "W",
        KeyCode::KeyX => "X",
        KeyCode::KeyY => "Y",
        KeyCode::KeyZ => "Z",
        KeyCode::F1 => "F1",
        KeyCode::F2 => "F2",
        KeyCode::F3 => "F3",
        KeyCode::F4 => "F4",
        KeyCode::F5 => "F5",
        KeyCode::F6 => "F6",
        KeyCode::F7 => "F7",
        KeyCode::F8 => "F8",
        KeyCode::F9 => "F9",
        KeyCode::F10 => "F10",
        KeyCode::F11 => "F11",
        KeyCode::F12 => "F12",
        _ => return None,
    };
    Some(KeyChord {
        ctrl: mods.control_key(),
        shift: mods.shift_key(),
        alt: mods.alt_key(),
        key: key.to_string(),
    })
}

pub fn run(
    config: AppConfig,
    early_decode: Option<EarlyDecodeHandle>,
    start_view: StartView,
) -> Result<(), String> {
    let event_loop = EventLoop::<AppUserEvent>::with_user_event()
        .build()
        .map_err(|e| format!("Failed to create event loop: {e}"))?;
    let proxy = event_loop.create_proxy();
    let mut app = LinuxApp {
        config: Some(config),
        early_decode,
        start_view,
        proxy,
        state: None,
    };
    let result = event_loop
        .run_app(&mut app)
        .map_err(|e| format!("Event loop error: {e}"));
    // Normally no file operation is running any more. If the window system went away, it still
    // must not be left half-copied. Dropping the state writes pending metadata.
    if let Some(mut st) = app.state.take() {
        st.core.cancel_background_jobs();
        if let Some(thread) = st.file_op_thread.take() {
            let _ = thread.join();
        }
    }
    result
}

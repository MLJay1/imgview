use crate::core::cache::{
    CacheKey, DecodeEvent, DecodeScheduler, DecodedRamCache, PrefetchRequest,
    DEFAULT_RAM_CACHE_BYTES,
};
use crate::core::canvas::{CanvasCamera, ViewTransform, ViewportRect};
use crate::core::config::{
    Action, AppConfig, DoubleClickAction, KeyChord, TrackpadZoomModifier, WheelBehavior,
};
use crate::core::decode::{
    decode_animation, decode_file, has_fast_scrub_preview, is_cr3_extension, is_raw_extension,
    DecodedAnimation, DecodeMode, DecodedImage, ImageMeta,
};
use crate::core::folder::FolderIndex;
use crate::core::histogram::{compute_histogram, HistogramData};
use crate::core::metadata::{
    record_self_write, supports_embedded_metadata, ImageRatingMeta, MetadataEvent, MetadataWorker,
    RecentSelfWrite, WriteOutcome, PICK_ACCEPTED, PICK_NONE, PICK_REJECTED,
};
use crate::core::thumbnails::{
    recommended_thumb_max_dim, thumbnail_from_decoded, ThumbnailScheduler,
};
use crate::core::ui::{
    compute_filter_menu_layout, compute_search_bar_layout, compute_settings_layout,
    compute_toolbar_layout, directional_scrub_thumb_indices, find_sidecar_if_exists,
    format_titlebar, hit_test_filter_menu, hit_test_settings, ordered_titlebar_fields,
    prioritize_thumbnail_indices, settings_tooltip, titlebar_insert_index, toolbar_tooltip,
    ContextMenuFlags, FilterMenuHit, FilterMenuState, GalleryDragState, GalleryState, MenuCommand,
    SearchBarState, SettingsHit, SettingsState, TitlebarDragState, ToastState, ToolbarIcon,
    ToolbarLayout, TooltipState, GALLERY_HEIGHT_DIP, TOOLBAR_HEIGHT_DIP,
};
use crate::platform::linux::folder_watch::{scan_folder_natural, FolderWatcher};
use crate::platform::linux::menu::{
    build_canvas_context_menu, build_hamburger_menu, export_config_dialog, import_config_dialog,
    open_image_dialog, PopupMenu,
};
use crate::platform::linux::pipe::SingleInstanceServer;
use crate::platform::linux::register::{register_default_app, unregister_default_app};
use crate::platform::linux::renderer::{RenderFrameParams, RenderOutcome, WgpuRenderer};
use crate::platform::linux::reveal::reveal_in_file_manager;
use crate::platform::linux::shell_ops::{
    move_to_recycle_bin, open_with_dialog, show_file_properties, LinuxClipboard,
};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition};
use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{KeyCode, ModifiersState, PhysicalKey};
use winit::window::{Fullscreen, Icon, Window, WindowAttributes, WindowId, WindowLevel};

const SETTLE_HQ_DELAY_MS: u64 = 60;
const PREFETCH_PROMOTE_DELAY_MS: u64 = 50;
const RAPID_SCRUB_WINDOW_MS: u64 = 180;
const TOAST_DURATION_MS: u64 = 2450;
const TOOLTIP_DELAY_MS: u64 = 450;
const TITLEBAR_THROTTLE_MS: u64 = 50;
const PREFETCH_AHEAD: usize = 6;
const MAX_UNDO_PER_IMAGE: usize = 64;
const DOUBLE_CLICK_MS: u64 = 400;

pub enum AppUserEvent {
    Decode(DecodeEvent),
    FolderScanned {
        folder: PathBuf,
        items: Vec<PathBuf>,
    },
    FolderDirty,
    ThumbsReady,
    Metadata(MetadataEvent),
    ExternalOpen(Option<PathBuf>),
    AnimReady {
        generation: u64,
        anim: DecodedAnimation,
    },
}

/// Zero-bridge-thread handoff for the initial CLI image decoded in parallel with window creation.
pub struct EarlyDecodeHandle {
    pub path: PathBuf,
    state: Arc<Mutex<EarlyDelivery>>,
}

enum EarlyDelivery {
    Pending,
    Finished(Result<Arc<DecodedImage>, String>),
    Bound {
        proxy: EventLoopProxy<AppUserEvent>,
        generation: u64,
    },
}

/// Spawns Priority-0 decoding on line 1 of `main()` before Wayland/X11/wgpu initialization.
pub fn start_early_decode(path: PathBuf) -> EarlyDecodeHandle {
    let state = Arc::new(Mutex::new(EarlyDelivery::Pending));
    let state_bg = Arc::clone(&state);
    let path_bg = path.clone();

    std::thread::spawn(move || {
        let result = decode_file(&path_bg).map(Arc::new);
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

fn spawn_folder_scan(proxy: EventLoopProxy<AppUserEvent>, folder: PathBuf) {
    std::thread::spawn(move || {
        let items = scan_folder_natural(&folder);
        let _ = proxy.send_event(AppUserEvent::FolderScanned { folder, items });
    });
}

fn spawn_anim_decode(proxy: EventLoopProxy<AppUserEvent>, path: PathBuf, generation: u64) {
    std::thread::Builder::new()
        .name("imgview-anim-decode".into())
        .spawn(move || {
            if let Some(anim) = decode_animation(&path) {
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
    ram_cache: DecodedRamCache,
    folder_index: FolderIndex,
    folder_watcher: Option<FolderWatcher>,
    recent_self_write: RecentSelfWrite,
    config: AppConfig,
    camera: CanvasCamera,
    current_path: Option<PathBuf>,
    current_meta: Option<ImageMeta>,
    rating_cache: HashMap<PathBuf, ImageRatingMeta>,
    undo_stacks: HashMap<PathBuf, Vec<ImageRatingMeta>>,
    user_transforms: HashMap<PathBuf, ViewTransform>,
    raw_demosaic_toggled: HashSet<PathBuf>,
    demosaicing_current: bool,
    last_nav_dir: i8,
    last_open_time: Instant,
    key_auto_repeat: bool,
    decode_generation: u64,
    loading_initial: bool,
    status_hint: Option<String>,
    hovered_toolbar: Option<ToolbarIcon>,
    gallery_state: GalleryState,
    gallery_drag: Option<GalleryDragState>,
    last_synced_gallery_index: Option<usize>,
    filter_menu: FilterMenuState,
    search_bar: SearchBarState,
    settings: SettingsState,
    popup_menu: Option<PopupMenu>,
    info_hud_visible: bool,
    cached_histogram: Option<(PathBuf, HistogramData)>,
    fullscreen: bool,
    fullscreen_gallery_override: bool,
    always_on_top: bool,
    slideshow_active: bool,
    slideshow_paused: bool,
    active_anim: Option<DecodedAnimation>,
    anim_frame_idx: usize,
    anim_paused: bool,
    wheel_nav_accum: f32,
    toast: Option<ToastState>,
    pending_tooltip: Option<TooltipState>,
    active_tooltip: Option<TooltipState>,
    modifiers: ModifiersState,
    dragging: bool,
    interactive_motion: bool,
    last_mouse_px: (f64, f64),
    last_left_click: Option<(Instant, (f64, f64))>,
    last_titlebar_update: Instant,
    titlebar_dirty: bool,
    scale_factor: f32,

    // Deadline-driven timers (0% CPU when idle!)
    timer_hq_settle: Option<Instant>,
    timer_toast_expire: Option<Instant>,
    timer_tooltip_show: Option<Instant>,
    timer_anim_frame: Option<Instant>,
    timer_slideshow: Option<Instant>,
    timer_prefetch_promote: Option<Instant>,
    should_close: bool,
}

impl LinuxState {
    fn is_toolbar_shown(&self) -> bool {
        self.config.toolbar_visible && !self.fullscreen
    }

    fn is_gallery_shown(&self) -> bool {
        let visible = if self.fullscreen {
            self.fullscreen_gallery_override || self.search_bar.open
        } else {
            self.config.gallery_visible || self.search_bar.open
        };
        visible
            && (!self.folder_index.items.is_empty()
                || (!self.folder_index.all_items.is_empty()
                    && (self.folder_index.has_active_filter_or_search() || self.search_bar.open)))
    }

    fn viewport_px(&self) -> ViewportRect {
        self.renderer
            .canvas_viewport_px(self.is_toolbar_shown(), self.is_gallery_shown())
    }

    fn px_to_dip(&self, x_px: f64, y_px: f64) -> (f32, f32) {
        let s = self.scale_factor.max(0.5);
        ((x_px as f32) / s, (y_px as f32) / s)
    }

    fn current_is_raw(&self) -> bool {
        self.current_path.as_deref().is_some_and(is_raw_extension)
    }

    fn current_raw_demosaiced(&self) -> bool {
        self.current_path
            .as_deref()
            .is_some_and(|p| self.raw_demosaic_toggled.contains(p))
    }

    fn current_rating_meta(&self) -> ImageRatingMeta {
        self.current_path
            .as_ref()
            .and_then(|p| self.rating_cache.get(p).copied())
            .unwrap_or_default()
    }

    fn can_undo_current_meta(&self) -> bool {
        self.current_path
            .as_ref()
            .and_then(|p| self.undo_stacks.get(p))
            .is_some_and(|s| !s.is_empty())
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
        let can_prev = self.folder_index.can_step(-1, self.config.gallery_overflow);
        let can_next = self.folder_index.can_step(1, self.config.gallery_overflow);
        let zoom_100 = !self.camera.fit_mode && (self.camera.zoom - 1.0).abs() < 0.005;
        compute_toolbar_layout(
            cw_dip,
            can_prev,
            can_next,
            self.camera.fit_mode,
            zoom_100,
            self.config.checkerboard_transparency,
            self.current_is_raw(),
            self.current_raw_demosaiced(),
            self.is_gallery_shown(),
            self.filter_menu.open || self.folder_index.filter.is_active(),
        )
    }

    fn save_config(&self) {
        if let Some(path) = AppConfig::default_config_path() {
            let _ = self.config.save_to_path(&path);
        }
    }

    fn request_redraw(&self) {
        self.window.request_redraw();
    }

    fn show_toast(&mut self, msg: impl Into<String>) {
        if !self.config.show_toasts {
            return;
        }
        self.toast = Some(ToastState::show(msg));
        self.timer_toast_expire = Some(Instant::now() + Duration::from_millis(TOAST_DURATION_MS));
        self.request_redraw();
    }

    fn active_toast_text(&self) -> Option<&str> {
        self.toast
            .as_ref()
            .filter(|t| t.is_active())
            .map(|t| t.message.as_str())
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

    fn decode_mode_for(&self, path: &Path) -> DecodeMode {
        if is_raw_extension(path) && self.raw_demosaic_toggled.contains(path) {
            DecodeMode::RawDemosaic
        } else {
            DecodeMode::FastPreview
        }
    }

    fn current_cache_key(&self) -> Option<CacheKey> {
        self.current_path
            .as_ref()
            .map(|p| CacheKey::new(p.clone(), self.decode_mode_for(p)))
    }

    fn user_transform(&self) -> ViewTransform {
        self.current_path
            .as_ref()
            .and_then(|p| self.user_transforms.get(p).copied())
            .unwrap_or(ViewTransform::IDENTITY)
    }

    fn combined_transform(&self) -> ViewTransform {
        let base = self
            .current_meta
            .as_ref()
            .map_or(ViewTransform::IDENTITY, |m| m.base_orientation);
        base.then(self.user_transform())
    }

    fn effective_texture_size(&self) -> Option<(u32, u32)> {
        let meta = self.current_meta.as_ref()?;
        Some(
            self.combined_transform()
                .effective_dimensions(meta.texture_width, meta.texture_height),
        )
    }

    fn format_current_title(&self) -> String {
        format_titlebar(
            &self.config,
            self.current_path.as_deref(),
            self.folder_index.display_position(),
            self.current_meta.as_ref(),
            self.current_rating_meta(),
            self.combined_transform(),
            self.camera.zoom,
        )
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
        if self.camera.fit_mode
            && let Some((ew, eh)) = self.effective_texture_size()
        {
            self.camera.fit_to_viewport(ew, eh, self.viewport_px());
        }
    }

    fn stop_anim_timer(&mut self) {
        self.timer_anim_frame = None;
        self.active_anim = None;
        self.anim_frame_idx = 0;
        self.anim_paused = false;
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
        if let Some((w, h, bgra)) = self.renderer.read_current_image_bgra() {
            let hist = compute_histogram(&bgra, w, h);
            self.cached_histogram = Some((path.clone(), hist));
        }
    }

    fn anim_frame_info(&self) -> Option<(usize, usize)> {
        self.active_anim
            .as_ref()
            .map(|a| (self.anim_frame_idx, a.frames.len()))
    }

    fn request_visible_thumbnails(&self) {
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
        let missing: Vec<PathBuf> = self
            .folder_index
            .all_items
            .iter()
            .filter(|p| !self.rating_cache.contains_key(*p))
            .cloned()
            .collect();
        if !missing.is_empty() {
            self.meta_worker.request_read_batch(missing);
        }
    }

    fn rebuild_gallery_filter_and_search(&mut self) {
        if self.folder_index.filter.needs_metadata() {
            self.prefetch_missing_folder_metadata();
        }
        let was_shown = self.is_gallery_shown();
        let active = self.current_path.clone();
        self.folder_index
            .rebuild_filtered_items(&self.rating_cache, active.as_deref());
        if was_shown != self.is_gallery_shown() {
            self.refit_if_needed();
        }
        self.last_synced_gallery_index = None;
        self.sync_gallery_to_active();
        self.update_title(true);
        self.request_redraw();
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
        if self.folder_index.folder.as_ref() == Some(&parent) {
            self.folder_index.set_active_path(path);
            self.sync_gallery_to_active();
            return;
        }
        self.folder_index.filter.clear();
        self.folder_index.search_query.clear();
        self.search_bar.close_and_clear();
        self.filter_menu.open = false;
        self.filter_menu.hovered_hit = None;
        self.folder_index.clear(parent.clone());
        self.last_synced_gallery_index = None;
        spawn_folder_scan(self.proxy.clone(), parent.clone());

        let proxy = self.proxy.clone();
        self.folder_watcher = FolderWatcher::start(
            parent,
            Arc::clone(&self.recent_self_write),
            move || {
                let _ = proxy.send_event(AppUserEvent::FolderDirty);
            },
        );
    }

    fn request_metadata_if_needed(&self, path: &Path) {
        if !self.rating_cache.contains_key(path) {
            self.meta_worker.request_read(path.to_path_buf());
        }
    }

    fn schedule_neighbor_prefetch(&mut self, promote_next_to_vram: bool, rapid_scrub: bool) {
        let lookahead = if rapid_scrub { 8 } else { PREFETCH_AHEAD };
        let neighbors = self.folder_index.prefetch_neighbors_directional(
            lookahead,
            self.last_nav_dir,
            self.config.gallery_overflow,
        );
        if promote_next_to_vram {
            let mut keep = neighbors.clone();
            if let Some(ref cur) = self.current_path {
                keep.push(cur.clone());
            }
            self.ram_cache.retain_neighbors(&keep);
        }
        if neighbors.is_empty() {
            return;
        }
        let mut reqs = Vec::with_capacity(neighbors.len());
        for (idx, p) in neighbors.iter().enumerate() {
            let mode = self.decode_mode_for(p);
            let key = CacheKey::new(p.clone(), mode);
            if promote_next_to_vram && idx == 0 && !self.renderer.has_vram_cached(&key) {
                if let Some(cached) = self.ram_cache.take(&key)
                    && !cached.meta.is_progressive_preview
                {
                    self.renderer
                        .upload_and_cache(key.clone(), &cached.meta, &cached.bgra, false);
                }
            }
            if self.renderer.has_vram_cached(&key) || self.ram_cache.contains_full(&key) {
                continue;
            }
            let want_compact = mode == DecodeMode::FastPreview
                && has_fast_scrub_preview(p)
                && (rapid_scrub || (is_cr3_extension(p) && idx > 0) || idx >= 2);
            if want_compact && self.ram_cache.contains(&key) {
                continue;
            }
            reqs.push(PrefetchRequest {
                key,
                compact_cr3: want_compact,
            });
        }
        if !reqs.is_empty() {
            self.scheduler.schedule_prefetch(reqs, self.decode_generation);
        }
    }

    fn open_path(&mut self, path: PathBuf, preserve_camera_for_same_path: bool) {
        let same_path = self.current_path.as_deref() == Some(path.as_path());
        if !same_path {
            self.stop_anim_timer();
            self.cached_histogram = None;
        }
        let now = Instant::now();
        let rapid_scrub = !same_path
            && (self.key_auto_repeat
                || now.duration_since(self.last_open_time)
                    < Duration::from_millis(RAPID_SCRUB_WINDOW_MS));
        self.last_open_time = now;

        self.decode_generation = self.decode_generation.wrapping_add(1);
        self.scheduler.set_generation(self.decode_generation);
        self.current_path = Some(path.clone());
        self.status_hint = None;
        self.demosaicing_current = false;
        self.ensure_folder_loaded(&path);
        self.request_metadata_if_needed(&path);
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
            self.apply_camera_after_switch(prev_effective_w);
            self.ensure_histogram_if_hud_open();
            self.schedule_neighbor_prefetch(false, rapid_scrub);
            self.timer_prefetch_promote =
                Some(Instant::now() + Duration::from_millis(PREFETCH_PROMOTE_DELAY_MS));
            if is_animated && self.active_anim.is_none() {
                spawn_anim_decode(self.proxy.clone(), path, self.decode_generation);
            }
            self.update_title(true);
            self.request_redraw();
            return;
        }

        if let Some(decoded) = self.ram_cache.take(&key) {
            let is_prog = decoded.meta.is_progressive_preview;
            let is_animated = decoded.meta.is_animated;
            self.current_meta = Some(decoded.meta.clone());
            self.loading_initial = false;
            if is_prog {
                self.renderer.upload_progressive_frame(
                    decoded.meta.texture_width,
                    decoded.meta.texture_height,
                    &decoded.bgra,
                );
                if !rapid_scrub {
                    self.scheduler.request_target_full(key, self.decode_generation);
                }
            } else {
                self.renderer
                    .upload_and_cache(key, &decoded.meta, &decoded.bgra, true);
                if !self.renderer.has_thumbnail(&path) {
                    let thumb = thumbnail_from_decoded(&path, &decoded, self.thumb_scheduler.max_dim());
                    self.renderer.upload_thumbnail(&thumb);
                }
            }
            if self.info_hud_visible {
                self.cached_histogram = Some((
                    path.clone(),
                    compute_histogram(
                        &decoded.bgra,
                        decoded.meta.texture_width,
                        decoded.meta.texture_height,
                    ),
                ));
            }
            self.apply_camera_after_switch(prev_effective_w);
            self.schedule_neighbor_prefetch(false, rapid_scrub);
            self.timer_prefetch_promote =
                Some(Instant::now() + Duration::from_millis(PREFETCH_PROMOTE_DELAY_MS));
            if is_animated {
                spawn_anim_decode(self.proxy.clone(), path, self.decode_generation);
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
        let Some((ew, eh)) = self.effective_texture_size() else {
            return;
        };
        let vp = self.viewport_px();
        if let Some(old_w) = prev_effective_w
            && !self.camera.fit_mode
            && old_w > 0
            && ew > 0
        {
            let ratio = f64::from(old_w) / f64::from(ew);
            self.camera.zoom =
                (self.camera.zoom * ratio).clamp(CanvasCamera::MIN_ZOOM, CanvasCamera::MAX_ZOOM);
            self.camera.center_x /= ratio;
            self.camera.center_y /= ratio;
        } else {
            self.camera.fit_to_viewport(ew, eh, vp);
        }
    }

    fn handle_decode_event(&mut self, event: DecodeEvent) {
        let wanted_key = self.current_cache_key();
        let is_current_wanted = wanted_key.as_ref() == Some(&event.key);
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
                self.current_meta = Some(decoded.meta.clone());
                self.loading_initial = false;
                self.status_hint = None;

                if is_prog {
                    self.renderer.upload_progressive_frame(
                        decoded.meta.texture_width,
                        decoded.meta.texture_height,
                        &decoded.bgra,
                    );
                    self.schedule_neighbor_prefetch(false, true);
                } else {
                    self.demosaicing_current = false;
                    self.renderer.upload_and_cache(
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
                            event.key.path.clone(),
                            self.decode_generation,
                        );
                    }
                }
                if self.info_hud_visible {
                    self.cached_histogram = Some((
                        event.key.path.clone(),
                        compute_histogram(
                            &decoded.bgra,
                            decoded.meta.texture_width,
                            decoded.meta.texture_height,
                        ),
                    ));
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

    fn apply_metadata_edit(&mut self, mutate: impl FnOnce(&mut ImageRatingMeta), label: &str) {
        let Some(path) = self.current_path.clone() else {
            return;
        };
        if !supports_embedded_metadata(&path) && !self.config.enable_xmp_sidecars {
            self.show_toast("Enable XMP sidecars in Settings to rate this format");
            return;
        }
        let prev = self.rating_cache.get(&path).copied().unwrap_or_default();
        let mut next = prev;
        mutate(&mut next);
        if next == prev {
            return;
        }
        let stack = self.undo_stacks.entry(path.clone()).or_default();
        if stack.len() >= MAX_UNDO_PER_IMAGE {
            stack.remove(0);
        }
        stack.push(prev);

        self.rating_cache.insert(path.clone(), next);
        if let Some(name) = path.file_name().map(|n| n.to_string_lossy().into_owned()) {
            record_self_write(&self.recent_self_write, &name);
        }
        self.meta_worker.enqueue_write(
            path.clone(),
            next,
            self.config.enable_xmp_sidecars,
            self.config.preserve_mtime_on_rate,
        );
        if self.folder_index.filter.needs_metadata() {
            self.rebuild_gallery_filter_and_search();
        }
        self.show_toast(label);
        self.update_title(true);
        if self.config.auto_advance_on_rate {
            self.handle_action(Action::NextImage);
        }
        self.request_redraw();
    }

    fn undo_current_metadata(&mut self) {
        let Some(path) = self.current_path.clone() else {
            return;
        };
        let Some(prev) = self.undo_stacks.get_mut(&path).and_then(Vec::pop) else {
            self.show_toast("Nothing to undo");
            return;
        };
        self.rating_cache.insert(path.clone(), prev);
        if let Some(name) = path.file_name().map(|n| n.to_string_lossy().into_owned()) {
            record_self_write(&self.recent_self_write, &name);
        }
        self.meta_worker.enqueue_write(
            path.clone(),
            prev,
            self.config.enable_xmp_sidecars,
            self.config.preserve_mtime_on_rate,
        );
        if self.folder_index.filter.needs_metadata() {
            self.rebuild_gallery_filter_and_search();
        }
        self.show_toast("Undid metadata edit");
        self.update_title(true);
        self.request_redraw();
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
            ToolbarIcon::Filter => self.handle_action(Action::ToggleFilterMenu),
            ToolbarIcon::Reveal => self.handle_action(Action::RevealInExplorer),
            ToolbarIcon::OpenFile => self.handle_action(Action::OpenFile),
            ToolbarIcon::Menu => {
                let (cw_dip, ch_dip) = self.renderer.client_size_dip();
                self.popup_menu = Some(build_hamburger_menu(
                    btn_right_dip - 260.0,
                    TOOLBAR_HEIGHT_DIP + 2.0,
                    cw_dip,
                    ch_dip,
                    &self.config,
                    self.is_gallery_shown(),
                    self.config.toolbar_visible,
                    self.fullscreen,
                    self.always_on_top,
                    self.info_hud_visible,
                    self.slideshow_active,
                ));
                self.request_redraw();
            }
        }
    }

    fn handle_menu_command(&mut self, cmd: MenuCommand) {
        match cmd {
            MenuCommand::Action(action) => self.handle_action(action),
            MenuCommand::OpenWith => {
                if let Some(ref p) = self.current_path
                    && let Err(e) = open_with_dialog(p)
                {
                    self.show_toast(e);
                }
            }
            MenuCommand::CopyPath => self.handle_action(Action::CopyPath),
            MenuCommand::ExportConfig => {
                if let Some(p) = export_config_dialog() {
                    match self.config.save_to_path(&p) {
                        Ok(()) => self.show_toast("Settings exported"),
                        Err(e) => self.show_toast(format!("Export failed: {e}")),
                    }
                }
            }
            MenuCommand::ImportConfig => {
                if let Some(p) = import_config_dialog() {
                    match AppConfig::import_from_path(&p) {
                        Ok(cfg) => {
                            self.config = cfg;
                            self.sync_single_instance_server();
                            self.save_config();
                            self.show_toast("Settings imported");
                            self.update_title(true);
                            self.request_redraw();
                        }
                        Err(e) => self.show_toast(format!("Import failed: {e}")),
                    }
                }
            }
        }
    }

    fn handle_settings_click(&mut self, x_dip: f32, y_dip: f32) {
        let (cw_dip, ch_dip) = self.renderer.client_size_dip();
        let layout = compute_settings_layout(cw_dip, ch_dip, &self.settings, &self.config);
        let Some(hit) = hit_test_settings(&layout, x_dip, y_dip) else {
            return;
        };
        match hit {
            SettingsHit::BackdropClose | SettingsHit::CloseButton => {
                self.settings.open = false;
                self.settings.capturing_action = None;
                self.settings.titlebar_drag = None;
                self.request_redraw();
            }
            SettingsHit::Tab(tab) => {
                self.settings.tab = tab;
                self.settings.scroll_y_dip = 0.0;
                self.settings.capturing_action = None;
                self.request_redraw();
            }
            SettingsHit::ToggleSingleInstance => {
                self.config.single_instance = !self.config.single_instance;
                self.sync_single_instance_server();
                self.save_config();
            }
            SettingsHit::ToggleGallery => self.handle_action(Action::ToggleGallery),
            SettingsHit::ToggleGalleryOverflow => {
                self.config.gallery_overflow = !self.config.gallery_overflow;
                self.save_config();
            }
            SettingsHit::ToggleToolbar => {
                self.config.toolbar_visible = !self.config.toolbar_visible;
                self.save_config();
                self.refit_if_needed();
            }
            SettingsHit::ToggleCheckerboard => self.handle_action(Action::ToggleCheckerboard),
            SettingsHit::ToggleAcceptedBorder => {
                self.config.gallery_accepted_border = !self.config.gallery_accepted_border;
                self.save_config();
            }
            SettingsHit::ToggleRejectedDim => {
                self.config.gallery_rejected_dim = !self.config.gallery_rejected_dim;
                self.save_config();
            }
            SettingsHit::ToggleFlagDots => {
                self.config.gallery_flag_dots = !self.config.gallery_flag_dots;
                self.save_config();
            }
            SettingsHit::ToggleStarBadges => {
                self.config.gallery_star_badges = !self.config.gallery_star_badges;
                self.save_config();
            }
            SettingsHit::ToggleGalleryFilenames => {
                self.config.gallery_filenames = !self.config.gallery_filenames;
                self.save_config();
            }
            SettingsHit::ToggleGalleryThumbnailFill => {
                self.config.gallery_thumbnail_fill = !self.config.gallery_thumbnail_fill;
                self.save_config();
            }
            SettingsHit::ToggleShowToasts => {
                self.config.show_toasts = !self.config.show_toasts;
                if !self.config.show_toasts {
                    self.toast = None;
                }
                self.save_config();
            }
            SettingsHit::SetCanvasBackground(bg) => {
                self.config.canvas_background = bg;
                self.save_config();
            }
            SettingsHit::SetAccentColor(acc) => {
                self.config.accent_color = acc;
                self.save_config();
            }
            SettingsHit::ToggleSidecars => {
                self.config.enable_xmp_sidecars = !self.config.enable_xmp_sidecars;
                self.save_config();
            }
            SettingsHit::TogglePreserveMtime => {
                self.config.preserve_mtime_on_rate = !self.config.preserve_mtime_on_rate;
                self.save_config();
            }
            SettingsHit::ToggleAutoAdvance => {
                self.config.auto_advance_on_rate = !self.config.auto_advance_on_rate;
                self.save_config();
            }
            SettingsHit::SetDoubleClick(act) => {
                self.config.double_click_action = act;
                self.save_config();
            }
            SettingsHit::SetWheelBehavior(mode) => {
                self.config.wheel_behavior = mode;
                self.save_config();
            }
            SettingsHit::ToggleTrackpadPan => {
                self.config.trackpad_pan = !self.config.trackpad_pan;
                self.save_config();
            }
            SettingsHit::SetTrackpadZoomModifier(modifier) => {
                self.config.trackpad_zoom_modifier = modifier;
                self.save_config();
            }
            SettingsHit::SetSlideshowInterval(ms) => {
                self.config.slideshow_interval_ms = ms;
                self.save_config();
            }
            SettingsHit::RegisterDefaultApp => match register_default_app() {
                Ok(()) => self.show_toast("Registered imgview.desktop"),
                Err(e) => self.show_toast(e),
            },
            SettingsHit::UnregisterDefaultApp => match unregister_default_app() {
                Ok(()) => self.show_toast("Removed imgview.desktop"),
                Err(e) => self.show_toast(e),
            },
            SettingsHit::SetSeparator(sep) => {
                self.config.titlebar_separator = sep.to_string();
                self.save_config();
                self.update_title(true);
            }
            SettingsHit::TitlebarRow { field, index } => {
                self.settings.titlebar_drag = Some(TitlebarDragState {
                    field,
                    from_index: index,
                    start_y_dip: y_dip,
                    current_y_dip: y_dip,
                    insert_index: index,
                    active: false,
                });
            }
            SettingsHit::CaptureKeybind(action) => {
                self.settings.capturing_action = Some(action);
            }
            SettingsHit::ResetKeybinds => {
                self.config.keybinds = crate::core::config::default_keybinds();
                self.save_config();
                self.show_toast("Keybinds reset");
            }
            SettingsHit::ExportConfig => self.handle_menu_command(MenuCommand::ExportConfig),
            SettingsHit::ImportConfig => self.handle_menu_command(MenuCommand::ImportConfig),
            SettingsHit::ResetAllSettings => {
                self.config = AppConfig::default();
                self.sync_single_instance_server();
                self.save_config();
                self.show_toast("Settings reset to defaults");
                self.update_title(true);
            }
            SettingsHit::SetFileManager(_) | SettingsHit::PickRustyFilesPath => {}
        }
        self.request_redraw();
    }

    fn handle_action(&mut self, action: Action) {
        match action {
            Action::NextImage => {
                self.last_nav_dir = 1;
                if let Some(p) = self.folder_index.step(1, self.config.gallery_overflow) {
                    self.open_path(p, false);
                }
            }
            Action::PrevImage => {
                self.last_nav_dir = -1;
                if let Some(p) = self.folder_index.step(-1, self.config.gallery_overflow) {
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
                if let Some(p) = self.folder_index.step(10, self.config.gallery_overflow) {
                    self.open_path(p, false);
                }
            }
            Action::StepBackBatch => {
                self.last_nav_dir = -1;
                if let Some(p) = self.folder_index.step(-10, self.config.gallery_overflow) {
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
            Action::Rate1 => self.apply_metadata_edit(|m| m.rating = 1, "Rated ★☆☆☆☆"),
            Action::Rate2 => self.apply_metadata_edit(|m| m.rating = 2, "Rated ★★☆☆☆"),
            Action::Rate3 => self.apply_metadata_edit(|m| m.rating = 3, "Rated ★★★☆☆"),
            Action::Rate4 => self.apply_metadata_edit(|m| m.rating = 4, "Rated ★★★★☆"),
            Action::Rate5 => self.apply_metadata_edit(|m| m.rating = 5, "Rated ★★★★★"),
            Action::ClearRating => self.apply_metadata_edit(|m| m.rating = 0, "Cleared rating"),
            Action::ToggleAccept => self.apply_metadata_edit(
                |m| {
                    m.pick_label = if m.pick_label == PICK_ACCEPTED {
                        PICK_NONE
                    } else {
                        PICK_ACCEPTED
                    };
                },
                "Toggled Accept",
            ),
            Action::ToggleReject => self.apply_metadata_edit(
                |m| {
                    m.pick_label = if m.pick_label == PICK_REJECTED {
                        PICK_NONE
                    } else {
                        PICK_REJECTED
                    };
                },
                "Toggled Reject",
            ),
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
                self.config.toolbar_visible = !self.config.toolbar_visible;
                if !self.config.toolbar_visible {
                    self.filter_menu.open = false;
                }
                self.save_config();
                self.refit_if_needed();
                self.request_redraw();
            }
            Action::ToggleSearch => {
                self.filter_menu.open = false;
                self.filter_menu.hovered_hit = None;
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
            Action::ToggleFilterMenu => {
                self.filter_menu.open = !self.filter_menu.open;
                self.filter_menu.hovered_hit = None;
                if self.filter_menu.open {
                    self.search_bar.focused = false;
                    self.search_bar.select_all = false;
                    self.prefetch_missing_folder_metadata();
                }
                self.request_redraw();
            }
            Action::ClearFilters => {
                let had_any = self.folder_index.has_active_filter_or_search() || self.search_bar.open;
                self.folder_index.filter.clear();
                self.folder_index.search_query.clear();
                self.search_bar.close_and_clear();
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
                self.fullscreen = !self.fullscreen;
                self.fullscreen_gallery_override = false;
                if self.fullscreen {
                    self.window.set_fullscreen(Some(Fullscreen::Borderless(None)));
                } else {
                    self.window.set_fullscreen(None);
                }
                self.refit_if_needed();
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
                    self.timer_slideshow = Some(
                        Instant::now() + Duration::from_millis(self.config.slideshow_interval_ms.max(500) as u64),
                    );
                    self.show_toast("Slideshow started");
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
                    } else {
                        self.timer_anim_frame = Some(Instant::now() + Duration::from_millis(16));
                    }
                    self.show_toast(if self.anim_paused { "Animation paused" } else { "Animation playing" });
                } else if self.slideshow_active {
                    self.slideshow_paused = !self.slideshow_paused;
                    if self.slideshow_paused {
                        self.timer_slideshow = None;
                        self.show_toast("Slideshow paused");
                    } else {
                        self.timer_slideshow = Some(
                            Instant::now()
                                + Duration::from_millis(self.config.slideshow_interval_ms.max(500) as u64),
                        );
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
                if let Some(ref p) = self.current_path {
                    let ok = self.clipboard.copy_path(p);
                    self.show_toast(if ok { "Path copied" } else { "Clipboard copy failed" });
                }
            }
            Action::DeleteToRecycleBin => {
                let Some(path) = self.current_path.clone() else {
                    return;
                };
                let sidecar = find_sidecar_if_exists(&path);
                match move_to_recycle_bin(&path, sidecar.as_deref()) {
                    Ok(true) => {
                        self.renderer.evict_path(&path);
                        self.ram_cache.remove_path(&path);
                        self.rating_cache.remove(&path);
                        self.undo_stacks.remove(&path);
                        self.user_transforms.remove(&path);
                        self.raw_demosaic_toggled.remove(&path);
                        let next = self.folder_index.remove_path(&path);
                        self.last_synced_gallery_index = None;
                        self.show_toast("Moved to Trash");
                        if let Some(np) = next {
                            self.open_path(np, false);
                        } else {
                            self.current_path = None;
                            self.current_meta = None;
                            self.renderer.clear_image();
                            self.status_hint = Some("No images remaining in folder".into());
                            self.update_title(true);
                            self.request_redraw();
                        }
                    }
                    Ok(false) => {}
                    Err(e) => self.show_toast(e),
                }
            }
            Action::FileProperties => {
                if let Some(ref p) = self.current_path
                    && let Err(e) = show_file_properties(p)
                {
                    self.show_toast(e);
                }
            }
            Action::RevealInExplorer => {
                if let Some(ref p) = self.current_path {
                    match reveal_in_file_manager(
                        p,
                        self.config.file_manager,
                        &self.config.rustyfiles_path,
                    ) {
                        Ok(name) => self.show_toast(format!("Revealed in {name}")),
                        Err(e) => self.show_toast(e),
                    }
                }
            }
            Action::OpenFile => {
                if let Some(p) = open_image_dialog() {
                    self.open_path(p, false);
                }
            }
            Action::OpenSettings => {
                let opening = !self.settings.open;
                self.settings.open = opening;
                self.settings.capturing_action = None;
                self.settings.titlebar_drag = None;
                self.settings.scroll_y_dip = 0.0;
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
        }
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
        }
        if self.timer_slideshow.is_some_and(|t| now >= t) {
            if self.slideshow_active && !self.slideshow_paused {
                if !self.settings.open && self.folder_index.items.len() > 1 {
                    self.handle_action(Action::NextImage);
                }
                self.timer_slideshow = Some(
                    now + Duration::from_millis(self.config.slideshow_interval_ms.max(500) as u64),
                );
            } else {
                self.timer_slideshow = None;
            }
        }
        if self.timer_anim_frame.is_some_and(|t| now >= t) {
            if let Some(ref anim) = self.active_anim
                && !self.anim_paused
                && !anim.frames.is_empty()
            {
                self.anim_frame_idx = (self.anim_frame_idx + 1) % anim.frames.len();
                let frame = &anim.frames[self.anim_frame_idx];
                self.renderer
                    .upload_ephemeral_frame(anim.width, anim.height, &frame.bgra);
                if let Some(ref mut meta) = self.current_meta {
                    meta.has_alpha = frame.has_alpha;
                }
                let delay = frame.delay_ms.max(16) as u64;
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
        ]
        .into_iter()
        .flatten()
        .min()
    }

    fn save_window_geometry(&mut self) {
        let max = self.window.is_maximized();
        self.config.window_maximized = max;
        if !max && !self.fullscreen {
            let size = self.window.inner_size();
            let s = self.scale_factor.max(0.5);
            if size.width > 100 && size.height > 100 {
                self.config.window_width = (size.width as f32 / s).round() as u32;
                self.config.window_height = (size.height as f32 / s).round() as u32;
            }
            if let Ok(pos) = self.window.outer_position() {
                self.config.window_x = Some(pos.x);
                self.config.window_y = Some(pos.y);
            }
        }
        self.save_config();
    }
}

struct LinuxApp {
    config: Option<AppConfig>,
    early_decode: Option<EarlyDecodeHandle>,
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

        let renderer = match WgpuRenderer::new(Arc::clone(&window), event_loop) {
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
        let meta_worker = MetadataWorker::new(move |event| {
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
            ram_cache: DecodedRamCache::new(DEFAULT_RAM_CACHE_BYTES),
            folder_index: FolderIndex::default(),
            folder_watcher: None,
            recent_self_write: Arc::new(Mutex::new(HashMap::new())),
            config,
            camera: CanvasCamera::default(),
            current_path: None,
            current_meta: None,
            rating_cache: HashMap::new(),
            undo_stacks: HashMap::new(),
            user_transforms: HashMap::new(),
            raw_demosaic_toggled: HashSet::new(),
            demosaicing_current: false,
            last_nav_dir: 1,
            last_open_time: Instant::now() - Duration::from_secs(10),
            key_auto_repeat: false,
            decode_generation: 1,
            loading_initial: false,
            status_hint: None,
            hovered_toolbar: None,
            gallery_state: GalleryState::default(),
            gallery_drag: None,
            last_synced_gallery_index: None,
            filter_menu: FilterMenuState::default(),
            search_bar: SearchBarState::default(),
            settings: SettingsState::default(),
            popup_menu: None,
            info_hud_visible: false,
            cached_histogram: None,
            fullscreen: false,
            fullscreen_gallery_override: false,
            always_on_top: false,
            slideshow_active: false,
            slideshow_paused: false,
            active_anim: None,
            anim_frame_idx: 0,
            anim_paused: false,
            wheel_nav_accum: 0.0,
            toast: None,
            pending_tooltip: None,
            active_tooltip: None,
            modifiers: ModifiersState::empty(),
            dragging: false,
            interactive_motion: false,
            last_mouse_px: (0.0, 0.0),
            last_left_click: None,
            last_titlebar_update: Instant::now(),
            titlebar_dirty: false,
            scale_factor,
            timer_hq_settle: None,
            timer_toast_expire: None,
            timer_tooltip_show: None,
            timer_anim_frame: None,
            timer_slideshow: None,
            timer_prefetch_promote: None,
            should_close: false,
        };

        if let Some(early) = self.early_decode.take() {
            let path = early.path.clone();
            st.current_path = Some(path.clone());
            st.loading_initial = true;
            st.ensure_folder_loaded(&path);
            st.request_metadata_if_needed(&path);

            let mut guard = early.state.lock().unwrap();
            match std::mem::replace(
                &mut *guard,
                EarlyDelivery::Bound {
                    proxy: self.proxy.clone(),
                    generation: st.decode_generation,
                },
            ) {
                EarlyDelivery::Finished(result) => {
                    drop(guard);
                    st.handle_decode_event(DecodeEvent {
                        key: CacheKey::new(path, DecodeMode::FastPreview),
                        generation: st.decode_generation,
                        is_target: true,
                        is_progressive: false,
                        result,
                    });
                }
                _ => {
                    drop(guard);
                }
            }
            st.update_title(true);
        }

        st.request_redraw();
        self.state = Some(st);
    }

    fn user_event(&mut self, _event_loop: &ActiveEventLoop, event: AppUserEvent) {
        let Some(st) = self.state.as_mut() else {
            return;
        };
        match event {
            AppUserEvent::Decode(ev) => st.handle_decode_event(ev),
            AppUserEvent::FolderScanned { folder, items } => {
                if st.folder_index.folder.as_deref() == Some(folder.as_path()) {
                    let active = st.current_path.clone();
                    let filter = st.folder_index.filter;
                    st.folder_index.set_items_with_filter(
                        folder,
                        items,
                        filter,
                        &st.rating_cache,
                        active.as_deref(),
                    );
                    if st.folder_index.filter.needs_metadata() {
                        st.prefetch_missing_folder_metadata();
                    }
                    st.last_synced_gallery_index = None;
                    st.sync_gallery_to_active();
                    st.schedule_neighbor_prefetch(false, false);
                    st.update_title(true);
                    st.request_redraw();
                }
            }
            AppUserEvent::FolderDirty => {
                if let Some(folder) = st.folder_index.folder.clone() {
                    spawn_folder_scan(st.proxy.clone(), folder);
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
            AppUserEvent::Metadata(ev) => match ev {
                MetadataEvent::Read { path, meta } => {
                    st.rating_cache.insert(path.clone(), meta);
                    if st.folder_index.filter.needs_metadata() {
                        st.rebuild_gallery_filter_and_search();
                    }
                    if st.current_path.as_deref() == Some(path.as_path()) {
                        st.update_title(true);
                    }
                    if st.is_gallery_shown() || st.info_hud_visible {
                        st.request_redraw();
                    }
                }
                MetadataEvent::Written { outcome } => match outcome {
                    Ok(WriteOutcome::SkippedSidecarsDisabled) => {
                        st.show_toast("Enable XMP sidecars in Settings to save");
                    }
                    Err(e) => st.show_toast(format!("Metadata save failed: {e}")),
                    _ => {}
                },
            },
            AppUserEvent::ExternalOpen(path_opt) => {
                st.window.focus_window();
                if let Some(p) = path_opt {
                    st.open_path(p, false);
                }
            }
            AppUserEvent::AnimReady { generation, anim } => {
                if generation == st.decode_generation && anim.frames.len() > 1 {
                    st.anim_frame_idx = 0;
                    st.anim_paused = false;
                    let delay = anim.frames[0].delay_ms.max(16) as u64;
                    st.active_anim = Some(anim);
                    st.timer_anim_frame = Some(Instant::now() + Duration::from_millis(delay));
                    st.request_redraw();
                }
            }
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

        match event {
            WindowEvent::CloseRequested => {
                st.save_window_geometry();
                event_loop.exit();
            }
            WindowEvent::Resized(size) => {
                if size.width == 0 || size.height == 0 {
                    st.scheduler.clear_prefetch();
                    st.ram_cache.clear();
                    st.renderer.trim_for_minimize();
                    return;
                }
                st.renderer.resize(size.width, size.height);
                st.refit_if_needed();
                st.last_synced_gallery_index = None;
                st.sync_gallery_to_active();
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
                st.request_redraw();
            }
            WindowEvent::Occluded(true) => {
                st.scheduler.clear_prefetch();
                st.ram_cache.clear();
                st.renderer.trim_for_minimize();
            }
            WindowEvent::Focused(false) => {
                st.dragging = false;
                st.gallery_drag = None;
                st.gallery_state.scrollbar_dragging = false;
                st.settings.titlebar_drag = None;
                st.popup_menu = None;
                st.hovered_toolbar = None;
                st.gallery_state.hovered_index = None;
                st.gallery_state.scrollbar_hovered = false;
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
                    changed = true;
                }
                if st.gallery_state.scrollbar_hovered {
                    st.gallery_state.scrollbar_hovered = false;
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
                        scan_folder_natural(&abs).into_iter().next().unwrap_or(abs)
                    } else {
                        abs
                    };
                    st.open_path(target, false);
                }
            }
            WindowEvent::KeyboardInput { event, .. } => {
                if event.state != ElementState::Pressed {
                    return;
                }
                let PhysicalKey::Code(code) = event.physical_key else {
                    return;
                };
                if st.popup_menu.is_some() && code == KeyCode::Escape {
                    st.popup_menu = None;
                    st.request_redraw();
                    return;
                }
                if let Some(target_action) = st.settings.capturing_action {
                    if code == KeyCode::Escape {
                        st.settings.capturing_action = None;
                    } else if let Some(chord) = keycode_to_keychord(code, st.modifiers) {
                        st.config.keybinds.insert(target_action, chord);
                        st.settings.capturing_action = None;
                        st.save_config();
                        st.show_toast(format!("Bound {}", target_action.label()));
                    }
                    st.request_redraw();
                    return;
                }
                if st.settings.open {
                    if code == KeyCode::Escape {
                        st.settings.open = false;
                        st.settings.titlebar_drag = None;
                        st.clear_tooltip();
                        st.request_redraw();
                    } else if let Some(chord) = keycode_to_keychord(code, st.modifiers)
                        && let Some(action @ (Action::OpenSettings | Action::CloseWindow)) =
                            st.config.action_for_chord(&chord)
                    {
                        st.handle_action(action);
                    }
                    return;
                }
                if st.filter_menu.open && code == KeyCode::Escape {
                    st.filter_menu.open = false;
                    st.filter_menu.hovered_hit = None;
                    st.request_redraw();
                    return;
                }
                if st.search_bar.open && st.search_bar.focused {
                    match code {
                        KeyCode::Escape => {
                            st.search_bar.close_and_clear();
                            st.folder_index.search_query.clear();
                            st.rebuild_gallery_filter_and_search();
                            return;
                        }
                        KeyCode::Enter => {
                            st.search_bar.focused = false;
                            st.search_bar.select_all = false;
                            if st.folder_index.current_index.is_none()
                                && let Some(first) = st.folder_index.items.first().cloned()
                            {
                                st.open_path(first, false);
                            } else {
                                st.request_redraw();
                            }
                            return;
                        }
                        KeyCode::Backspace => {
                            let changed = if st.modifiers.control_key() {
                                st.search_bar.backspace_word()
                            } else {
                                st.search_bar.backspace()
                            };
                            if changed {
                                st.folder_index.search_query = st.search_bar.query.clone();
                                st.rebuild_gallery_filter_and_search();
                            }
                            return;
                        }
                        KeyCode::Delete => {
                            if st.search_bar.delete_forward() {
                                st.folder_index.search_query = st.search_bar.query.clone();
                                st.rebuild_gallery_filter_and_search();
                            }
                            return;
                        }
                        KeyCode::ArrowLeft => {
                            st.search_bar.move_left();
                            st.request_redraw();
                            return;
                        }
                        KeyCode::ArrowRight => {
                            st.search_bar.move_right();
                            st.request_redraw();
                            return;
                        }
                        KeyCode::Home => {
                            st.search_bar.move_home();
                            st.request_redraw();
                            return;
                        }
                        KeyCode::End => {
                            st.search_bar.move_end();
                            st.request_redraw();
                            return;
                        }
                        KeyCode::ArrowUp => {
                            st.handle_action(Action::PrevImage);
                            return;
                        }
                        KeyCode::ArrowDown => {
                            st.handle_action(Action::NextImage);
                            return;
                        }
                        KeyCode::KeyA if st.modifiers.control_key() && !st.modifiers.alt_key() => {
                            st.search_bar.select_all = !st.search_bar.query.is_empty();
                            st.request_redraw();
                            return;
                        }
                        _ => {}
                    }
                    if let Some(chord) = keycode_to_keychord(code, st.modifiers)
                        && let Some(
                            action @ (Action::ToggleSearch
                            | Action::ToggleFilterMenu
                            | Action::ClearFilters
                            | Action::CloseWindow),
                        ) = st.config.action_for_chord(&chord)
                    {
                        st.handle_action(action);
                        return;
                    }
                    if !st.modifiers.control_key()
                        && !st.modifiers.alt_key()
                        && let Some(txt) = event.text.as_deref()
                    {
                        st.search_bar.insert_str(txt);
                        st.folder_index.search_query = st.search_bar.query.clone();
                        st.rebuild_gallery_filter_and_search();
                    }
                    return;
                }
                if code == KeyCode::Escape && st.search_bar.open {
                    st.search_bar.close_and_clear();
                    st.folder_index.search_query.clear();
                    st.rebuild_gallery_filter_and_search();
                    return;
                }
                if code == KeyCode::Escape && st.fullscreen {
                    st.handle_action(Action::ToggleFullscreen);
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

                if let Some(mut drag) = st.settings.titlebar_drag {
                    if (y_dip - drag.start_y_dip).abs() > 4.0 {
                        drag.active = true;
                    }
                    drag.current_y_dip = y_dip;
                    let (cw_dip, ch_dip) = st.renderer.client_size_dip();
                    let layout =
                        compute_settings_layout(cw_dip, ch_dip, &st.settings, &st.config);
                    let count = ordered_titlebar_fields(&st.config).len();
                    drag.insert_index =
                        titlebar_insert_index(y_dip, layout.titlebar_list_top_dip, count);
                    st.settings.titlebar_drag = Some(drag);
                    st.request_redraw();
                    return;
                }

                if st.settings.open {
                    let (cw_dip, ch_dip) = st.renderer.client_size_dip();
                    let layout =
                        compute_settings_layout(cw_dip, ch_dip, &st.settings, &st.config);
                    if let Some(hit) = hit_test_settings(&layout, x_dip, y_dip)
                        && let Some(text) = settings_tooltip(&hit)
                    {
                        st.update_hover_tooltip(Some(TooltipState {
                            text: text.to_string(),
                            anchor_x_dip: x_dip,
                            anchor_y_dip: y_dip,
                            below: true,
                        }));
                    } else {
                        st.clear_tooltip();
                    }
                    return;
                }

                if st.dragging {
                    st.camera.pan_by(dx, dy);
                    st.schedule_hq_settle();
                    st.request_redraw();
                    return;
                }

                if let Some(ref drag) = st.gallery_drag {
                    let (cw_dip, ch_dip) = st.renderer.client_size_dip();
                    let count = st.folder_index.items.len();
                    match drag {
                        GalleryDragState::Scrollbar { grab_offset_dip } => {
                            if let Some((track, thumb)) =
                                st.gallery_state.scrollbar_rects(count, cw_dip, ch_dip)
                            {
                                st.gallery_state.scroll_from_thumb_x(
                                    x_dip - *grab_offset_dip,
                                    track,
                                    thumb.width(),
                                    count,
                                    cw_dip,
                                );
                                st.request_visible_thumbnails();
                                st.request_redraw();
                            }
                        }
                        GalleryDragState::Strip {
                            start_x_dip,
                            start_scroll_x,
                            clicked_idx,
                            moved,
                        } => {
                            let delta = x_dip - *start_x_dip;
                            if delta.abs() > 4.0 || *moved {
                                st.gallery_state.scroll_x_dip = (*start_scroll_x - delta)
                                    .clamp(0.0, GalleryState::max_scroll(count, cw_dip));
                                st.gallery_drag = Some(GalleryDragState::Strip {
                                    start_x_dip: *start_x_dip,
                                    start_scroll_x: *start_scroll_x,
                                    clicked_idx: *clicked_idx,
                                    moved: true,
                                });
                                st.request_visible_thumbnails();
                                st.request_redraw();
                            }
                        }
                    }
                    return;
                }

                // Hover states & tooltips
                if st.filter_menu.open {
                    let (cw_dip, ch_dip) = st.renderer.client_size_dip();
                    let tb = st.toolbar_layout();
                    let fm = compute_filter_menu_layout(&tb, cw_dip, ch_dip, st.is_toolbar_shown());
                    let next_hov = hit_test_filter_menu(&fm, x_dip, y_dip);
                    if next_hov != st.filter_menu.hovered_hit {
                        st.filter_menu.hovered_hit = next_hov;
                        st.request_redraw();
                    }
                }
                if st.search_bar.open {
                    let (cw_dip, ch_dip) = st.renderer.client_size_dip();
                    let sb = compute_search_bar_layout(cw_dip, ch_dip, st.is_gallery_shown());
                    let next_close = sb.close_rect.contains(x_dip, y_dip);
                    if next_close != st.search_bar.close_hovered {
                        st.search_bar.close_hovered = next_close;
                        st.request_redraw();
                    }
                }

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
                        st.request_redraw();
                    }
                    let sb_hov = st
                        .gallery_state
                        .scrollbar_rects(st.folder_index.items.len(), cw_dip, ch_dip)
                        .is_some_and(|(track, _)| track.contains(x_dip, y_dip));
                    if sb_hov != st.gallery_state.scrollbar_hovered {
                        st.gallery_state.scrollbar_hovered = sb_hov;
                        st.request_redraw();
                    }
                }
                st.clear_tooltip();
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
                    (MouseButton::Right, ElementState::Released) => {
                        if st.settings.open {
                            return;
                        }
                        let flags = ContextMenuFlags {
                            has_image: st.current_meta.is_some(),
                            can_prev: st.folder_index.can_step(-1, st.config.gallery_overflow),
                            can_next: st.folder_index.can_step(1, st.config.gallery_overflow),
                            is_raw: st.current_is_raw(),
                            raw_demosaiced: st.current_raw_demosaiced(),
                            fit_mode: st.camera.fit_mode,
                            fullscreen: st.fullscreen,
                            always_on_top: st.always_on_top,
                            info_hud_visible: st.info_hud_visible,
                            slideshow_active: st.slideshow_active,
                            gallery_visible: st.config.gallery_visible,
                            toolbar_visible: st.config.toolbar_visible,
                            checkerboard: st.config.checkerboard_transparency,
                            rating: st.current_rating_meta().rating,
                            pick_label: st.current_rating_meta().pick_label,
                            can_undo_meta: st.can_undo_current_meta(),
                        };
                        st.popup_menu = Some(build_canvas_context_menu(
                            x_dip, y_dip, cw_dip, ch_dip, &st.config, &flags,
                        ));
                        st.request_redraw();
                    }
                    (MouseButton::Left, ElementState::Pressed) => {
                        st.clear_tooltip();
                        if st.settings.open {
                            st.handle_settings_click(x_dip, y_dip);
                            return;
                        }
                        if st.filter_menu.open {
                            let tb = st.toolbar_layout();
                            let fm = compute_filter_menu_layout(
                                &tb,
                                cw_dip,
                                ch_dip,
                                st.is_toolbar_shown(),
                            );
                            if let Some(hit) = hit_test_filter_menu(&fm, x_dip, y_dip) {
                                match hit {
                                    FilterMenuHit::Toggle(opt) => {
                                        st.folder_index.filter.toggle(opt);
                                        st.rebuild_gallery_filter_and_search();
                                    }
                                    FilterMenuHit::ClearAll => {
                                        st.folder_index.filter.clear();
                                        st.rebuild_gallery_filter_and_search();
                                    }
                                }
                            } else if !fm.card_rect.contains(x_dip, y_dip) {
                                st.filter_menu.open = false;
                                st.filter_menu.hovered_hit = None;
                                st.request_redraw();
                            }
                            return;
                        }
                        if st.search_bar.open {
                            let sb = compute_search_bar_layout(cw_dip, ch_dip, st.is_gallery_shown());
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
                        if st.is_gallery_shown() && y_dip >= (ch_dip - GALLERY_HEIGHT_DIP).max(0.0) {
                            let count = st.folder_index.items.len();
                            if let Some((track, thumb)) =
                                st.gallery_state.scrollbar_rects(count, cw_dip, ch_dip)
                                && track.contains(x_dip, y_dip)
                            {
                                let grab = if thumb.contains(x_dip, y_dip) {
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
                    (MouseButton::Left, ElementState::Released) => {
                        st.dragging = false;
                        if let Some(drag) = st.settings.titlebar_drag.take() {
                            let changed = if drag.active {
                                st.config
                                    .move_titlebar_field(drag.from_index, drag.insert_index)
                            } else {
                                st.config.toggle_titlebar_field(drag.field);
                                true
                            };
                            if changed {
                                st.save_config();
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
                if st.popup_menu.is_some() {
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
                let (_x_dip, y_dip) = st.px_to_dip(st.last_mouse_px.0, st.last_mouse_px.1);
                let (cw_dip, ch_dip) = st.renderer.client_size_dip();

                if st.settings.open {
                    let layout =
                        compute_settings_layout(cw_dip, ch_dip, &st.settings, &st.config);
                    st.settings.scroll_y_dip = (st.settings.scroll_y_dip - dy_lines * 36.0)
                        .clamp(0.0, layout.max_scroll);
                    st.request_redraw();
                    return;
                }
                if st.is_gallery_shown() && y_dip >= (ch_dip - GALLERY_HEIGHT_DIP).max(0.0) {
                    let scroll = if dx_lines.abs() > dy_lines.abs() {
                        -dx_lines * 72.0
                    } else {
                        -dy_lines * 72.0
                    };
                    st.gallery_state
                        .scroll_by(scroll, st.folder_index.items.len(), cw_dip);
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
                        st.camera
                            .zoom_at_cursor(st.last_mouse_px.0, st.last_mouse_px.1, factor, vp);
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
                    st.camera
                        .zoom_at_cursor(st.last_mouse_px.0, st.last_mouse_px.1, factor, vp);
                    st.schedule_hq_settle();
                    st.update_title(false);
                    st.request_redraw();
                }
            }
            WindowEvent::PinchGesture { delta, .. } => {
                if st.settings.open || !delta.is_finite() || delta.abs() <= f64::EPSILON {
                    return;
                }
                let factor = (1.0 + delta).clamp(0.25, 4.0);
                let vp = st.viewport_px();
                st.camera
                    .zoom_at_cursor(st.last_mouse_px.0, st.last_mouse_px.1, factor, vp);
                st.schedule_hq_settle();
                st.update_title(false);
                st.request_redraw();
            }
            WindowEvent::RedrawRequested => {
                let toolbar = st.toolbar_layout();
                let show_toolbar = st.is_toolbar_shown();
                let show_gallery = st.is_gallery_shown();
                let transform = st.combined_transform();
                let anim_frame_info = st.anim_frame_info();
                let toast_message = st.active_toast_text().map(str::to_string);
                let img_has_alpha = st.current_meta.as_ref().is_some_and(|m| m.has_alpha);
                let hist = st
                    .cached_histogram
                    .as_ref()
                    .filter(|(p, _)| st.current_path.as_deref() == Some(p.as_path()))
                    .map(|(_, h)| h);
                let status_hint = if st.demosaicing_current {
                    Some("Demosaicing RAW…")
                } else {
                    st.status_hint.as_deref()
                };
                let outcome = st.renderer.render(&RenderFrameParams {
                    camera: &st.camera,
                    transform,
                    img_has_alpha,
                    config: &st.config,
                    show_toolbar,
                    show_gallery,
                    toolbar: &toolbar,
                    hovered_toolbar: st.hovered_toolbar,
                    gallery_items: &st.folder_index.items,
                    gallery_total_count: st.folder_index.all_items.len(),
                    gallery_filter: &st.folder_index.filter,
                    filter_menu: &st.filter_menu,
                    search_bar: &st.search_bar,
                    active_folder_index: st.folder_index.current_index,
                    ratings: &st.rating_cache,
                    gallery_state: &st.gallery_state,
                    settings: &st.settings,
                    info_hud_visible: st.info_hud_visible,
                    current_path: st.current_path.as_deref(),
                    current_meta: st.current_meta.as_ref(),
                    anim_frame_info,
                    histogram: hist,
                    toast_message: toast_message.as_deref(),
                    tooltip: st.active_tooltip.as_ref(),
                    popup_menu: st.popup_menu.as_ref(),
                    interactive_motion: st.interactive_motion,
                    status_hint,
                    suppress_empty_prompt: st.loading_initial,
                });
                if outcome == RenderOutcome::NeedsRedraw {
                    st.request_redraw();
                }
            }
            _ => {}
        }

        if st.should_close {
            st.save_window_geometry();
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
        KeyCode::Enter => "Enter",
        KeyCode::Escape => "Escape",
        KeyCode::Delete => "Delete",
        KeyCode::Backspace => "Backspace",
        KeyCode::Tab => "Tab",
        KeyCode::Comma => ",",
        KeyCode::Period => ".",
        KeyCode::Equal => "=",
        KeyCode::Minus => "-",
        KeyCode::NumpadAdd => "NumpadAdd",
        KeyCode::NumpadSubtract => "NumpadSubtract",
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

pub fn run(config: AppConfig, early_decode: Option<EarlyDecodeHandle>) -> Result<(), String> {
    let event_loop = EventLoop::<AppUserEvent>::with_user_event()
        .build()
        .map_err(|e| format!("Failed to create event loop: {e}"))?;
    let proxy = event_loop.create_proxy();
    let mut app = LinuxApp {
        config: Some(config),
        early_decode,
        proxy,
        state: None,
    };
    event_loop
        .run_app(&mut app)
        .map_err(|e| format!("Event loop error: {e}"))
}

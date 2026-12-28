use crate::core::cache::{
    CacheKey, DecodeEvent, DecodeScheduler, DecodedRamCache, PrefetchCandidate,
    DEFAULT_RAM_CACHE_BYTES,
};
use crate::core::canvas::{CanvasCamera, ViewTransform, ViewportRect};
use crate::core::config::{
    Action, AppConfig, DoubleClickAction, KeyChord, SortOrder, TrackpadZoomModifier, WheelBehavior,
};
use crate::core::decode::{
    decode_animation_while, decode_file, has_fast_scrub_preview, is_cr3_extension, is_raw_extension,
    DecodedAnimation, DecodeMode, DecodedImage, ImageMeta,
};
use crate::core::folder::{apply_sort_order, FolderIndex};
use crate::core::histogram::{compute_histogram, HistogramData};
use crate::core::metadata::{
    cached_or_read_rating, record_self_write, supports_embedded_metadata, ImageRatingMeta,
    MetadataEvent, MetadataWorker,
    RecentSelfWrite, WriteOutcome, PICK_ACCEPTED, PICK_NONE, PICK_REJECTED,
};
use crate::core::overview::{
    status_text, CursorMove, FileOp, FileOpKind, OverviewBar, OverviewButton, OverviewFrame,
    OverviewGrid, OverviewHit, OverviewState, RatingEdit, MAX_BLOCKING_RATING_READS,
    OVERVIEW_BAR_HEIGHT_DIP, OVERVIEW_CARD_WIDTHS,
};
use crate::core::thumbnails::{
    decode_overview_thumbnail, recommended_thumb_max_dim, thumbnail_from_decoded, ThumbnailScheduler,
};
use crate::core::ui::{
    compute_filter_menu_layout, compute_overview_toolbar_layout, compute_search_bar_layout,
    compute_settings_layout,
    compute_sort_menu_layout,
    compute_toolbar_layout, directional_scrub_thumb_indices, find_sidecar_if_exists,
    format_titlebar, hit_test_filter_menu, hit_test_settings, hit_test_sort_menu,
    ordered_titlebar_fields, overview_tooltip,
    prioritize_thumbnail_indices, settings_tooltip, titlebar_insert_index, toolbar_tooltip,
    ContextMenuFlags, FilterMenuHit, FilterMenuState, GalleryDragState, GalleryState, MenuCommand,
    OverviewMenuFlags,
    SearchBarState, SortMenuLayout, SortMenuState, SettingsHit, SettingsState, TitlebarDragState, ToastState, ToolbarIcon,
    ToolbarLayout, TooltipState, GALLERY_HEIGHT_DIP, TOOLBAR_HEIGHT_DIP,
};
use crate::platform::linux::folder_watch::{scan_folder_natural, FolderWatcher};
use crate::platform::linux::menu::{
    build_canvas_context_menu, build_hamburger_menu, build_overview_context_menu,
    export_config_dialog, import_config_dialog, open_image_dialog, pick_folder_dialog, PopupMenu, POPUP_ITEM_H_DIP,
};
use crate::platform::linux::pipe::SingleInstanceServer;
use crate::platform::linux::register::{register_default_app_async, unregister_default_app_async};
use crate::platform::linux::renderer::{RenderFrameParams, RenderOutcome, WgpuRenderer};
use crate::platform::linux::reveal::reveal_in_file_manager;
use crate::platform::linux::shell_ops::{
    move_to_recycle_bin, open_with_dialog, run_file_op, show_file_properties, LinuxClipboard,
};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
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
/// How often the overview catches up with ratings still being read from disk.
const OVERVIEW_REBUILD_DELAY_MS: u64 = 200;

pub enum AppUserEvent {
    Decode(DecodeEvent),
    FolderScanned {
        folder: PathBuf,
        items: Vec<PathBuf>,
        scan_gen: u64,
    },
    FolderDirty(Vec<PathBuf>),
    ThumbsReady,
    OverviewThumbsReady,
    FileOpDone(FileOp, Result<(), String>),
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

/// First image of `dir` in the user's sort order (for opening a folder instead of a file).
pub fn first_image_in_folder(dir: &Path, config: &AppConfig) -> Option<PathBuf> {
    let mut items = scan_folder_natural(dir);
    apply_sort_order(&mut items, config.sort_order());
    items.into_iter().next()
}

fn spawn_folder_scan(
    proxy: EventLoopProxy<AppUserEvent>,
    folder: PathBuf,
    order: SortOrder,
    scan_gen: u64,
) {
    std::thread::spawn(move || {
        let mut items = scan_folder_natural(&folder);
        apply_sort_order(&mut items, order);
        let _ = proxy.send_event(AppUserEvent::FolderScanned {
            folder,
            items,
            scan_gen,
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

/// Exists only while the folder overview is open.
struct Overview {
    ui: OverviewState,
    /// Its own workers and queue, so the gallery strip's thumbnails are left alone.
    thumbs: ThumbnailScheduler,
    thumb_dim: u32,
    /// Images changed by each rating edit made here, for Ctrl+Z.
    undo: Vec<Vec<PathBuf>>,
    /// Ratings the active filter still waits for.
    ratings_left: usize,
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
    /// Latest started folder scan; results of older scans are ignored.
    folder_scan_gen: u64,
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
    sort_menu: SortMenuState,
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
    timer_filter_rebuild: Option<Instant>,
    occluded: bool,
    should_close: bool,

    overview: Option<Box<Overview>>,
    /// Waits until all rating changes are saved.
    pending_file_op: Option<Box<FileOp>>,
    /// Set while a file operation runs. Joined on exit, so that no file is left half copied.
    file_op_thread: Option<std::thread::JoinHandle<()>>,
    last_transfer_dir: Option<PathBuf>,
}

impl LinuxState {
    fn is_toolbar_shown(&self) -> bool {
        self.config.toolbar_visible && !self.fullscreen
    }

    fn is_gallery_shown(&self) -> bool {
        self.overview.is_none() && self.has_gallery_strip()
    }

    /// Whether normal viewing shows the strip, even if the overview covers it right now.
    fn has_gallery_strip(&self) -> bool {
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

    /// Height of whatever sits below the floating search bar.
    fn bottom_bar_h_dip(&self) -> f32 {
        if self.overview.is_some() {
            OVERVIEW_BAR_HEIGHT_DIP
        } else if self.is_gallery_shown() {
            GALLERY_HEIGHT_DIP
        } else {
            0.0
        }
    }

    fn viewport_px(&self) -> ViewportRect {
        self.renderer
            .canvas_viewport_px(self.is_toolbar_shown(), self.has_gallery_strip())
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
        if self.overview.is_some() {
            return compute_overview_toolbar_layout(
                cw_dip,
                self.filter_menu.open || self.folder_index.filter.is_active(),
                self.sort_menu.open,
            );
        }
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
            self.sort_menu.open,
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
        if self.overview.is_some()
            && let Some(name) = self.folder_index.folder.as_deref().and_then(Path::file_name)
        {
            return format!("{}  —  Folder Overview", name.to_string_lossy());
        }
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
            && self.overview.is_none()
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

    fn toggle_star_rating(&mut self, stars: u8) {
        let Some(path) = self.current_path.clone() else {
            return;
        };
        let Some(cur) = cached_or_read_rating(&mut self.rating_cache, &path) else {
            self.show_toast("Nothing changed: the current rating could not be read");
            return;
        };
        let cur = cur.rating;
        let next_rating = if cur == stars { 0 } else { stars };
        let label = match next_rating {
            0 => "Cleared rating",
            1 => "Rated ★☆☆☆☆",
            2 => "Rated ★★☆☆☆",
            3 => "Rated ★★★☆☆",
            4 => "Rated ★★★★☆",
            _ => "Rated ★★★★★",
        };
        self.apply_metadata_edit(|m| m.rating = next_rating, label);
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
                .filter(|p| !self.rating_cache.contains_key(*p))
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

    /// Starts a background scan of `folder`; results of any older scan are then ignored.
    fn start_folder_scan(&mut self, folder: PathBuf) {
        self.folder_scan_gen = self.folder_scan_gen.wrapping_add(1);
        spawn_folder_scan(
            self.proxy.clone(),
            folder,
            self.config.sort_order(),
            self.folder_scan_gen,
        );
    }

    fn sort_menu_layout(&self) -> SortMenuLayout {
        let (client_w_dip, client_h_dip) = self.renderer.client_size_dip();
        compute_sort_menu_layout(
            &self.toolbar_layout(),
            client_w_dip,
            client_h_dip,
            self.is_toolbar_shown(),
        )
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
        change(&mut self.config);
        self.save_config();
        if let Some(folder) = self.folder_index.folder.clone() {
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
    /// screen if it is one of them.
    fn reload_changed_files(&mut self, changed: &[PathBuf]) {
        let current = self
            .current_path
            .clone()
            .filter(|p| changed.contains(p) && p.is_file());
        for path in changed {
            self.ram_cache.remove_path(path);
            self.rating_cache.remove(path);
            // A deleted image stays on screen; everything else is dropped and decoded again.
            if self.current_path.as_ref() != Some(path) || current.is_some() {
                self.renderer.evict_path(path);
            }
        }
        if let Some(path) = current {
            self.stop_anim_timer();
            self.cached_histogram = None;
            self.open_path(path, true);
        }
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
        self.sort_menu.close();
        self.folder_index.clear(parent.clone());
        self.last_synced_gallery_index = None;
        self.start_folder_scan(parent.clone());

        let proxy = self.proxy.clone();
        self.folder_watcher = FolderWatcher::start(
            parent,
            Arc::clone(&self.recent_self_write),
            move |changed| {
                let _ = proxy.send_event(AppUserEvent::FolderDirty(changed));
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
            let want_compact = mode == DecodeMode::FastPreview
                && has_fast_scrub_preview(p)
                && (rapid_scrub || (is_cr3_extension(p) && idx > 0) || idx >= 2);
            candidates.push(PrefetchCandidate {
                in_vram: self.renderer.has_vram_cached(&key),
                key,
                want_compact,
            });
        }
        let (reqs, mut keep) = self.ram_cache.plan_prefetch(candidates);
        if promote_next_to_vram {
            keep.extend(self.current_path.clone());
            self.ram_cache.retain_neighbors(&keep);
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
            let (uw, uh) = if is_prog {
                let dims = self.renderer.upload_progressive_frame(
                    decoded.meta.texture_width,
                    decoded.meta.texture_height,
                    &decoded.bgra,
                );
                if !rapid_scrub {
                    self.scheduler.request_target_full(key, self.decode_generation);
                }
                dims
            } else {
                let dims = self
                    .renderer
                    .upload_and_cache(key, &decoded.meta, &decoded.bgra, true);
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
        if self.file_op_thread.is_some() {
            self.show_toast("Another file operation is still running");
            return;
        }
        let Some(path) = self.current_path.clone() else {
            return;
        };
        if !supports_embedded_metadata(&path) && !self.config.enable_xmp_sidecars {
            self.show_toast("Enable XMP sidecars in Settings to rate this format");
            return;
        }
        let Some(prev) = cached_or_read_rating(&mut self.rating_cache, &path) else {
            self.show_toast("Nothing changed: the current rating could not be read");
            return;
        };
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
        if self.file_op_thread.is_some() {
            self.show_toast("Another file operation is still running");
            return;
        }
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
            ToolbarIcon::Sort => self.handle_action(Action::ToggleSortMenu),
            ToolbarIcon::Overview => self.handle_action(Action::ToggleOverview),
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
                    self.overview.is_some(),
                ));
                self.request_redraw();
            }
        }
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
            MenuCommand::CopyPath => self.handle_action(Action::CopyPath),
            MenuCommand::OverviewOpen => self.open_overview_selection(),
            MenuCommand::OverviewSelectAll => self.overview_select_all(),
            MenuCommand::OverviewCopyTo => self.pick_transfer_folder(true),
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
                            if self.slideshow_active && !self.slideshow_paused && !self.occluded {
                                let ms = self.config.slideshow_interval_ms.max(500) as u64;
                                self.timer_slideshow =
                                    Some(Instant::now() + Duration::from_millis(ms));
                            }
                            self.relayout_overview();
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
        if !matches!(hit, SettingsHit::CaptureKeybind(_)) {
            self.settings.capturing_action = None;
        }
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
            // Not through `handle_action`: the folder overview ignores these two actions.
            SettingsHit::ToggleGallery => {
                self.config.gallery_visible = !self.config.gallery_visible;
                self.save_config();
                self.refit_if_needed();
                self.sync_gallery_to_active();
            }
            SettingsHit::ToggleGalleryOverflow => {
                self.config.gallery_overflow = !self.config.gallery_overflow;
                self.save_config();
            }
            SettingsHit::ToggleToolbar => {
                self.config.toolbar_visible = !self.config.toolbar_visible;
                self.save_config();
                self.refit_if_needed();
                self.relayout_overview();
            }
            SettingsHit::ToggleCheckerboard => {
                self.config.checkerboard_transparency = !self.config.checkerboard_transparency;
                self.save_config();
            }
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
                if self.slideshow_active && !self.slideshow_paused && !self.occluded {
                    self.timer_slideshow =
                        Some(Instant::now() + Duration::from_millis(ms.max(500) as u64));
                }
            }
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
                self.settings.capturing_action = if self.settings.capturing_action == Some(action) {
                    None
                } else {
                    Some(action)
                };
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
                if self.slideshow_active && !self.slideshow_paused && !self.occluded {
                    let ms = self.config.slideshow_interval_ms.max(500) as u64;
                    self.timer_slideshow = Some(Instant::now() + Duration::from_millis(ms));
                }
                self.relayout_overview();
                self.show_toast("Settings reset to defaults");
                self.update_title(true);
            }
            SettingsHit::SetFileManager(_) | SettingsHit::PickRustyFilesPath => {}
        }
        self.request_redraw();
    }

    fn handle_action(&mut self, action: Action) {
        if self.overview.is_some() && self.handle_overview_action(action) {
            return;
        }
        match action {
            Action::ToggleOverview => {
                if self.overview.is_some() {
                    self.close_overview(None);
                } else {
                    self.open_overview();
                }
            }
            Action::MoveToFolder => self.pick_transfer_folder(false),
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
            Action::Rate1 => self.toggle_star_rating(1),
            Action::Rate2 => self.toggle_star_rating(2),
            Action::Rate3 => self.toggle_star_rating(3),
            Action::Rate4 => self.toggle_star_rating(4),
            Action::Rate5 => self.toggle_star_rating(5),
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
                    self.sort_menu.close();
                }
                self.save_config();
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
                if let Some(ref p) = self.current_path {
                    let ok = self.clipboard.copy_paths(std::slice::from_ref(p));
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
                        self.stop_anim_timer();
                        self.cached_histogram = None;
                        self.show_toast("Moved to Trash");
                        if let Some(np) = next {
                            self.open_path(np, false);
                        } else {
                            self.show_no_image();
                        }
                    }
                    Ok(false) => {}
                    Err(e) => self.show_toast(e),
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
        if self.timer_filter_rebuild.is_some_and(|t| now >= t) {
            self.timer_filter_rebuild = None;
            if self.overview.is_some() {
                self.request_redraw();
            }
            if self.folder_index.filter.needs_metadata() {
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
            if !self.occluded
                && self.overview.is_none()
                && let Some(ref anim) = self.active_anim
                && !self.anim_paused
                && !anim.frames.is_empty()
            {
                self.anim_frame_idx = (self.anim_frame_idx + 1) % anim.frames.len();
                let frame = &anim.frames[self.anim_frame_idx];
                let (uw, uh) = self
                    .renderer
                    .upload_ephemeral_frame(anim.width, anim.height, &frame.bgra);
                if let Some(ref mut meta) = self.current_meta {
                    meta.has_alpha = frame.has_alpha;
                    meta.texture_width = uw;
                    meta.texture_height = uh;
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
            self.timer_filter_rebuild,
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

/// Folder overview (`Action::ToggleOverview`). All of its state is created on opening and dropped
/// on closing, so it costs normal viewing nothing.
impl LinuxState {
    fn overview_grid(&self) -> OverviewGrid {
        let (w, h) = self.renderer.client_size_dip();
        let toolbar_h = if self.is_toolbar_shown() { TOOLBAR_HEIGHT_DIP } else { 0.0 };
        OverviewGrid::new(
            w,
            h,
            toolbar_h,
            self.config.overview_card_size,
            self.folder_index.items.len(),
            self.search_bar.open,
        )
    }

    fn overview_bar(&self, selected: usize) -> OverviewBar {
        let (w, h) = self.renderer.client_size_dip();
        OverviewBar::new(
            w,
            h,
            selected,
            self.folder_index.items.len(),
            self.config.overview_card_size,
        )
    }

    fn start_overview_thumbs(&self, dim: u32) -> ThumbnailScheduler {
        let proxy = self.proxy.clone();
        ThumbnailScheduler::with_decoder(dim, decode_overview_thumbnail, move || {
            let _ = proxy.send_event(AppUserEvent::OverviewThumbsReady);
        })
    }

    fn open_overview(&mut self) {
        if self.folder_index.folder.is_none() {
            self.show_toast("Open an image first to see its folder");
            return;
        }
        if self.slideshow_active {
            self.handle_action(Action::ToggleSlideshow);
        }
        self.clear_tooltip();
        self.dragging = false;
        self.timer_anim_frame = None;
        self.gallery_drag = None;
        self.gallery_state.scrollbar_dragging = false;
        self.gallery_state.scrollbar_hovered = false;
        self.gallery_state.hovered_index = None;
        let grid = self.overview_grid();
        let thumb_dim = grid.thumb_dim(self.scale_factor * 96.0);
        self.overview = Some(Box::new(Overview {
            ui: OverviewState::open_at(
                &self.folder_index.items,
                self.folder_index.current_index,
                &grid,
            ),
            thumbs: self.start_overview_thumbs(thumb_dim),
            thumb_dim,
            undo: Vec::new(),
            ratings_left: 0,
        }));
        self.sync_overview();
        self.prefetch_missing_folder_metadata();
        self.request_redraw();
        self.update_title(true);
    }

    /// Returns to normal viewing, showing `open` if given.
    fn close_overview(&mut self, open: Option<PathBuf>) {
        if self.overview.take().is_none() {
            return;
        }
        self.renderer.clear_overview_thumbnails();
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
            self.sync_gallery_to_active();
            self.resume_playback_timers();
        }
        self.request_redraw();
        self.update_title(true);
    }

    /// Images whose stars and flag have not been read yet.
    fn unread_ratings(&self) -> usize {
        self.folder_index
            .all_items
            .iter()
            .filter(|p| !self.rating_cache.contains_key(*p))
            .count()
    }

    /// Call after the list of shown images changed.
    fn sync_overview(&mut self) {
        let ratings_left = if self.folder_index.filter.needs_metadata() {
            self.unread_ratings()
        } else {
            0
        };
        if let Some(ov) = self.overview.as_mut() {
            ov.ratings_left = ratings_left;
            ov.ui.sync_items(
                &self.folder_index.items,
                self.folder_index.filter,
                &self.folder_index.search_query,
                ratings_left > 0,
            );
        }
        self.relayout_overview();
    }

    /// Call after the window, toolbar or card size changed.
    fn relayout_overview(&mut self) {
        if self.overview.is_none() {
            return;
        }
        let grid = self.overview_grid();
        let dim = grid.thumb_dim(self.scale_factor * 96.0);
        let restart = self
            .overview
            .as_ref()
            .is_some_and(|ov| ov.thumb_dim != dim)
            .then(|| self.start_overview_thumbs(dim));
        if let Some(ov) = self.overview.as_mut() {
            ov.ui.relayout(&grid);
            if let Some(thumbs) = restart {
                ov.thumbs = thumbs;
                ov.thumb_dim = dim;
            }
        }
        self.request_visible_thumbnails();
        self.request_redraw();
    }

    fn request_overview_thumbnails(&self, ov: &Overview) {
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
            .filter(|p| !self.rating_cache.contains_key(*p))
            .cloned()
            .collect();
        self.meta_worker.request_read_batch(unrated);
    }

    fn receive_overview_thumbs(&mut self) {
        let Some(ov) = self.overview.as_ref() else {
            return;
        };
        let dim = ov.thumb_dim;
        let batch = ov.thumbs.drain_ready();
        let visible = self.overview_grid().visible_range(ov.ui.scroll_y_dip);
        let shown = self.folder_index.items.get(visible).unwrap_or_default();
        self.renderer.touch_overview_thumbnails(shown);
        let mut redraw = false;
        for thumb in &batch {
            self.renderer.upload_overview_thumbnail(thumb, dim);
            redraw |= shown.contains(&thumb.path);
        }
        if redraw {
            self.request_redraw();
        }
    }

    /// The selection, or `None` (after telling the user why) if there is nothing to act on.
    fn overview_targets(&mut self) -> Option<Vec<PathBuf>> {
        if self.folder_index.filter.needs_metadata() {
            // Unread images count as unrated, so the filter may still show wrong ones.
            if self.unread_ratings() > 0 {
                self.show_toast("Still reading ratings, try again in a moment");
                return None;
            }
            self.rebuild_gallery_filter_and_search();
        }
        let ov = self.overview.as_ref()?;
        let paths = ov.ui.selected_paths(&self.folder_index.items);
        if paths.is_empty() {
            self.show_toast("No images selected");
            return None;
        }
        Some(paths)
    }

    /// The one selected image, or else the one under the keyboard cursor.
    fn overview_focused_path(&self) -> Option<PathBuf> {
        let ov = self.overview.as_ref()?;
        if ov.ui.selected_count() == 1 {
            return ov.ui.selected_paths(&self.folder_index.items).pop();
        }
        self.folder_index.items.get(ov.ui.cursor()?).cloned()
    }

    fn open_overview_selection(&mut self) {
        if let Some(path) = self.overview_focused_path() {
            if let (Some(prev), Some(next)) =
                (self.folder_index.current_index, self.folder_index.find_index(&path))
            {
                self.last_nav_dir = if next < prev { -1 } else { 1 };
            }
            self.close_overview(Some(path));
        }
    }

    fn overview_select_all(&mut self) {
        if let Some(ov) = self.overview.as_mut() {
            ov.ui.select_all(
                &self.folder_index.items,
                self.folder_index.filter,
                &self.folder_index.search_query,
                ov.ratings_left > 0,
            );
            self.request_redraw();
        }
    }

    fn move_overview_cursor(&mut self, step: CursorMove, ctrl: bool, shift: bool) {
        let grid = self.overview_grid();
        if let Some(ov) = self.overview.as_mut() {
            ov.ui.move_cursor(&self.folder_index.items, &grid, step, ctrl, shift);
        }
        self.request_visible_thumbnails();
        self.request_redraw();
    }

    fn change_overview_card_size(&mut self, delta: i8) {
        let last = OVERVIEW_CARD_WIDTHS.len() as u8 - 1;
        let step = self.config.overview_card_size.min(last);
        let next = step.saturating_add_signed(delta).min(last);
        if next != step {
            self.config.overview_card_size = next;
            self.save_config();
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
        let step = match action {
            Action::ToggleOverview
            | Action::MoveToFolder
            | Action::ToggleToolbar
            | Action::ToggleSearch
            | Action::ToggleFilterMenu
            | Action::ClearFilters
            | Action::ToggleSortMenu
            | Action::ReverseSort
            | Action::ToggleFullscreen
            | Action::ToggleAlwaysOnTop
            | Action::OpenFile
            | Action::OpenSettings
            | Action::CloseWindow => return false,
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
                    self.start_file_op(FileOp { kind: FileOpKind::Recycle, paths });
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
                if let Some(ov) = self.overview.as_mut()
                    && let Some(cursor) = ov.ui.cursor()
                {
                    ov.ui.toggle(&self.folder_index.items, cursor);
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
                    self.request_redraw();
                } else {
                    self.close_overview(None);
                }
                return true;
            }
            _ => return false,
        };
        self.move_overview_cursor(step, ctrl, shift);
        true
    }

    fn overview_hit(&self, x_dip: f32, y_dip: f32) -> Option<OverviewHit> {
        let ov = self.overview.as_ref()?;
        let bar = self.overview_bar(ov.ui.selected_count());
        ov.ui.hit_test(&self.overview_grid(), &bar, x_dip, y_dip)
    }

    fn overview_mouse_down(&mut self, x_dip: f32, y_dip: f32) {
        let (ctrl, shift) = (self.modifiers.control_key(), self.modifiers.shift_key());
        let now = Instant::now();
        let double = self.last_left_click.take().is_some_and(|(t, (x, y))| {
            now.duration_since(t) < Duration::from_millis(DOUBLE_CLICK_MS)
                && (self.last_mouse_px.0 - x).abs() < 6.0
                && (self.last_mouse_px.1 - y).abs() < 6.0
        });
        let hit = self.overview_hit(x_dip, y_dip);
        let grid = self.overview_grid();
        let Some(ov) = self.overview.as_mut() else {
            return;
        };
        let items = &self.folder_index.items;
        match hit {
            Some(OverviewHit::Card { index, on_check: false }) if double && !ctrl && !shift => {
                ov.ui.select_only(items, index);
                self.open_overview_selection();
                return;
            }
            Some(OverviewHit::Card { index, on_check }) => {
                ov.ui.click(items, index, ctrl || on_check, shift);
                if !on_check && !ctrl && !shift {
                    self.last_left_click = Some((now, self.last_mouse_px));
                }
            }
            Some(OverviewHit::Scrollbar) => {
                ov.ui.grab_scrollbar(&grid, y_dip);
                self.request_visible_thumbnails();
            }
            Some(OverviewHit::Button(button)) => self.press_overview_button(button),
            None if y_dip < grid.area.bottom && !ctrl && !shift => ov.ui.clear_selection(),
            None => {}
        }
        self.request_redraw();
    }

    /// Updates what the mouse is over and returns its tooltip.
    fn hover_overview(&mut self, x_dip: f32, y_dip: f32) -> Option<TooltipState> {
        self.overview.as_ref()?;
        let (cw_dip, ch_dip) = self.renderer.client_size_dip();
        let over_popup = self.filter_menu.open
            || self.sort_menu.open
            || (self.search_bar.open
                && compute_search_bar_layout(cw_dip, ch_dip, self.bottom_bar_h_dip())
                    .bar_rect
                    .contains(x_dip, y_dip));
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
            OverviewHit::Scrollbar => return None,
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
        let Some(ov) = self.overview.as_mut() else {
            return;
        };
        let items = &self.folder_index.items;
        // Right-clicking outside the selection acts on that image, as in Explorer.
        if let Some(OverviewHit::Card { index, .. }) = hit
            && items.get(index).is_some_and(|p| !ov.ui.is_selected(p))
        {
            ov.ui.select_only(items, index);
        }
        let mut picks = items
            .iter()
            .filter(|p| ov.ui.is_selected(p))
            .map(|p| self.rating_cache.get(p).map_or(PICK_NONE, |m| m.pick_label));
        let first = picks.next();
        let flags = OverviewMenuFlags {
            selected: ov.ui.selected_count(),
            pick_label: first.filter(|f| picks.all(|p| p == *f)),
            can_undo: !ov.undo.is_empty(),
        };
        let (cw_dip, ch_dip) = self.renderer.client_size_dip();
        self.popup_menu =
            Some(build_overview_context_menu(x_dip, y_dip, cw_dip, ch_dip, &self.config, &flags));
        self.clear_tooltip();
        self.request_redraw();
    }

    fn rate_overview_selection(&mut self, edit: RatingEdit) {
        if self.file_op_thread.is_some() {
            return;
        }
        let Some(mut paths) = self.overview_targets() else {
            return;
        };
        let selected = paths.len();
        if !self.config.enable_xmp_sidecars {
            paths.retain(|p| supports_embedded_metadata(p));
        }
        if paths.is_empty() {
            self.show_toast("Enable XMP sidecars in Settings to rate this format");
            return;
        }
        let unread = paths.iter().filter(|p| !self.rating_cache.contains_key(*p)).count();
        if unread > MAX_BLOCKING_RATING_READS {
            self.prefetch_missing_folder_metadata();
            self.show_toast("Still reading ratings, try again in a moment");
            return;
        }
        let before: Option<Vec<ImageRatingMeta>> = paths
            .iter()
            .map(|p| cached_or_read_rating(&mut self.rating_cache, p))
            .collect();
        let Some(before) = before else {
            self.show_toast("Nothing changed: the current rating could not be read");
            return;
        };
        let edit = edit.resolve(&before);
        let mut changed = Vec::new();
        for (path, &prev) in paths.iter().zip(&before) {
            let next = edit.apply(prev);
            if next == prev {
                continue;
            }
            let stack = self.undo_stacks.entry(path.clone()).or_default();
            if stack.len() >= MAX_UNDO_PER_IMAGE {
                stack.remove(0);
            }
            stack.push(prev);
            self.save_rating(path, next);
            changed.push(path.clone());
        }
        if !changed.is_empty()
            && let Some(ov) = self.overview.as_mut()
        {
            ov.undo.push(changed);
        }
        let mut message = edit.describe(paths.len());
        if paths.len() < selected {
            message.push_str(&format!(
                ", {} skipped (enable XMP sidecars in Settings)",
                selected - paths.len()
            ));
        }
        self.show_toast(message);
        self.after_overview_rating();
    }

    fn undo_overview_rating(&mut self) {
        if self.file_op_thread.is_some() {
            return;
        }
        let Some(paths) = self.overview.as_mut().and_then(|ov| ov.undo.pop()) else {
            return;
        };
        let mut count = 0;
        for path in &paths {
            if let Some(prev) = self.undo_stacks.get_mut(path).and_then(Vec::pop) {
                self.save_rating(path, prev);
                count += 1;
            }
        }
        self.show_toast(format!("Undone for {count} image{}", if count == 1 { "" } else { "s" }));
        self.after_overview_rating();
    }

    fn save_rating(&mut self, path: &Path, meta: ImageRatingMeta) {
        self.rating_cache.insert(path.to_path_buf(), meta);
        self.meta_worker.enqueue_write(
            path.to_path_buf(),
            meta,
            self.config.enable_xmp_sidecars,
            self.config.preserve_mtime_on_rate,
        );
    }

    fn after_overview_rating(&mut self) {
        if self.folder_index.filter.needs_metadata() {
            self.rebuild_gallery_filter_and_search();
        }
        self.request_redraw();
    }
}

/// Batch file operations, on the overview's selection or the viewed image.
impl LinuxState {
    fn pick_transfer_folder(&mut self, copy: bool) {
        let paths = if self.overview.is_some() {
            self.overview_targets()
        } else {
            self.current_path.clone().map(|p| vec![p])
        };
        let Some(paths) = paths else {
            return;
        };
        let start = self
            .last_transfer_dir
            .clone()
            .or_else(|| self.folder_index.folder.clone());
        let title = format!(
            "{} {} image{} to…",
            if copy { "Copy" } else { "Move" },
            paths.len(),
            if paths.len() == 1 { "" } else { "s" }
        );
        let Some(dest) = pick_folder_dialog(&title, start.as_deref()) else {
            return;
        };
        let same_folder = |p: &PathBuf| {
            p.parent().is_some_and(|dir| {
                dir == dest
                    || matches!((dir.canonicalize(), dest.canonicalize()), (Ok(a), Ok(b)) if a == b)
            })
        };
        if !copy && paths.first().is_some_and(same_folder) {
            self.show_toast("The images already are in that folder");
            return;
        }
        self.last_transfer_dir = Some(dest.clone());
        let kind = if copy { FileOpKind::Copy(dest) } else { FileOpKind::Move(dest) };
        self.start_file_op(FileOp { kind, paths });
    }

    /// Starts `op` now, or as soon as pending rating changes are saved into the files.
    fn start_file_op(&mut self, op: FileOp) {
        if self.file_op_thread.is_some() || self.pending_file_op.is_some() {
            self.show_toast("Another file operation is still running");
            return;
        }
        if self.meta_worker.has_pending_writes() {
            self.show_toast("Saving ratings first…");
            self.pending_file_op = Some(Box::new(op));
            return;
        }
        let proxy = self.proxy.clone();
        self.file_op_thread = Some(run_file_op(op, move |op, result| {
            let _ = proxy.send_event(AppUserEvent::FileOpDone(op, result));
        }));
    }

    /// Forgets the files that are gone.
    fn finish_file_op(&mut self, op: &FileOp, result: Result<(), String>) {
        self.file_op_thread = None;
        let removed = match op.kind {
            FileOpKind::Copy(_) => HashSet::new(),
            FileOpKind::Move(_) | FileOpKind::Recycle => op.removed_paths(),
        };
        match (&op.kind, result) {
            (_, Err(e)) => self.show_toast(e),
            (FileOpKind::Copy(_), Ok(())) => self.show_toast(op.describe(op.paths.len())),
            (_, Ok(())) => self.show_toast(op.describe(removed.len())),
        }
        if removed.is_empty() {
            return;
        }
        for path in &removed {
            self.ram_cache.remove_path(path);
            self.renderer.evict_path(path);
            self.rating_cache.remove(path);
            self.undo_stacks.remove(path);
            self.user_transforms.remove(path);
            self.raw_demosaic_toggled.remove(path);
        }
        // It ran in the background, so another folder may be open by now; its list then
        // does not contain these paths and stays as it is.
        let next = self.folder_index.remove_paths(&removed);
        if self.current_path.as_ref().is_some_and(|p| removed.contains(p)) {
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
            ram_cache: DecodedRamCache::new(DEFAULT_RAM_CACHE_BYTES),
            folder_index: FolderIndex::default(),
            folder_watcher: None,
            recent_self_write,
            folder_scan_gen: 0,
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
            sort_menu: SortMenuState::default(),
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
            timer_filter_rebuild: None,
            occluded: false,
            should_close: false,
            overview: None,
            pending_file_op: None,
            file_op_thread: None,
            last_transfer_dir: None,
        };

        if let Some(early) = self.early_decode.take() {
            let path = early.path.clone();
            st.current_path = Some(path.clone());
            st.loading_initial = true;
            st.ensure_folder_loaded(&path);
            st.request_metadata_if_needed(&path);

            // The early decode bypasses `open_path`, so publish its generation here.
            st.scheduler.set_generation(st.decode_generation);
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
            AppUserEvent::FolderScanned {
                folder,
                items,
                scan_gen,
            } => {
                if scan_gen == st.folder_scan_gen
                    && st.folder_index.folder.as_deref() == Some(folder.as_path())
                {
                    let was_gallery_shown = st.is_gallery_shown();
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
            AppUserEvent::FolderDirty(changed) => {
                st.reload_changed_files(&changed);
                if let Some(folder) = st.folder_index.folder.clone() {
                    st.start_folder_scan(folder);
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
            AppUserEvent::FileOpDone(op, result) => st.finish_file_op(&op, result),
            AppUserEvent::Metadata(ev) => match ev {
                MetadataEvent::Read { path, meta } => {
                    // Never overwrite a rating the user set while this read was still queued.
                    if !st.rating_cache.contains_key(&path) {
                        st.rating_cache.insert(path.clone(), meta);
                        if st.overview.is_some() {
                            // Selected images, stars and flags can be anywhere on screen.
                            st.timer_filter_rebuild.get_or_insert_with(|| {
                                Instant::now() + Duration::from_millis(OVERVIEW_REBUILD_DELAY_MS)
                            });
                        } else if st.folder_index.filter.needs_metadata() {
                            // Coalesce bursts: rebuilding per file is O(N^2) on large folders.
                            st.timer_filter_rebuild
                                .get_or_insert_with(|| Instant::now() + Duration::from_millis(50));
                        }
                    }
                    if st.current_path.as_deref() == Some(path.as_path()) {
                        st.update_title(true);
                    }
                    if st.is_gallery_shown() || st.info_hud_visible {
                        st.request_redraw();
                    }
                }
                MetadataEvent::ReadFailed { .. } => {}
                MetadataEvent::Written { path, outcome } => {
                    if !matches!(
                        outcome,
                        Ok(WriteOutcome::WrittenEmbedded | WriteOutcome::WrittenSidecar(_))
                    ) {
                        // Nothing was saved: show what the file really holds again.
                        st.rating_cache.remove(&path);
                        st.undo_stacks.remove(&path);
                        st.meta_worker.request_read(path);
                    }
                    match outcome {
                        Ok(WriteOutcome::SkippedSidecarsDisabled) => {
                            st.show_toast("Enable XMP sidecars in Settings to save");
                        }
                        Err(e) => st.show_toast(format!("Metadata save failed: {e}")),
                        _ => {}
                    }
                    if st.pending_file_op.is_some()
                        && !st.meta_worker.has_pending_writes()
                        && let Some(op) = st.pending_file_op.take()
                    {
                        st.start_file_op(*op);
                    }
                }
            },
            AppUserEvent::ExternalOpen(path_opt) => {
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
                    if !st.occluded && st.overview.is_none() {
                        st.timer_anim_frame = Some(Instant::now() + Duration::from_millis(delay));
                    }
                    st.request_redraw();
                }
            }
            AppUserEvent::Toast(msg) => st.show_toast(msg),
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
                    st.pause_playback_timers();
                    st.scheduler.clear_prefetch();
                    st.ram_cache.clear();
                    st.renderer.trim_for_minimize();
                    return;
                }
                st.renderer.resize(size.width, size.height);
                st.resume_playback_timers();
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
                st.relayout_overview();
                st.request_redraw();
            }
            WindowEvent::Occluded(true) => {
                st.occluded = true;
                st.pause_playback_timers();
                st.scheduler.clear_prefetch();
                st.ram_cache.clear();
                st.renderer.trim_for_minimize();
            }
            WindowEvent::Occluded(false) => {
                st.occluded = false;
                st.resume_playback_timers();
                // `trim_for_minimize` dropped the gallery thumbnails; fetch them again.
                st.request_visible_thumbnails();
                st.schedule_neighbor_prefetch(false, false);
                st.request_redraw();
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
                    changed = true;
                }
                if st.gallery_state.scrollbar_hovered {
                    st.gallery_state.scrollbar_hovered = false;
                    changed = true;
                }
                if let Some(ov) = st.overview.as_mut() {
                    changed |= ov.ui.hovered.take().is_some();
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
                    } else if let Some(new_chord) = keycode_to_keychord(code, st.modifiers) {
                        let old_chord = st.config.keybinds.get(&target_action).cloned();
                        let conflicting = st
                            .config
                            .keybinds
                            .iter()
                            .find(|(a, c)| **a != target_action && **c == new_chord)
                            .map(|(&a, _)| a);
                        match (conflicting, old_chord) {
                            (Some(other_action), Some(prev_chord)) => {
                                st.config.keybinds.insert(other_action, prev_chord);
                                st.config.keybinds.insert(target_action, new_chord.clone());
                                st.show_toast(format!(
                                    "Bound {} (swapped with {})",
                                    new_chord.display(),
                                    other_action.label()
                                ));
                            }
                            (Some(other_action), None) => {
                                st.config.keybinds.remove(&other_action);
                                st.config.keybinds.insert(target_action, new_chord.clone());
                                st.show_toast(format!(
                                    "Bound {} (cleared {})",
                                    new_chord.display(),
                                    other_action.label()
                                ));
                            }
                            (None, _) => {
                                st.config.keybinds.insert(target_action, new_chord.clone());
                                st.show_toast(format!(
                                    "{} bound to {}",
                                    target_action.label(),
                                    new_chord.display()
                                ));
                            }
                        }
                        st.settings.capturing_action = None;
                        st.save_config();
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
                            if st.overview.is_none()
                                && st.folder_index.current_index.is_none()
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
                        KeyCode::ArrowUp | KeyCode::ArrowDown if st.overview.is_some() => {
                            // Leave the text field for the results.
                            st.search_bar.focused = false;
                            st.search_bar.select_all = false;
                            st.handle_overview_key(code);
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
                        KeyCode::KeyA
                            if st.modifiers.control_key()
                                && !st.modifiers.alt_key()
                                && !st.modifiers.shift_key() =>
                        {
                            st.search_bar.select_all = !st.search_bar.query.is_empty();
                            st.request_redraw();
                            return;
                        }
                        KeyCode::KeyV
                            if st.modifiers.control_key()
                                && !st.modifiers.alt_key()
                                && !st.modifiers.shift_key() =>
                        {
                            if let Some(clip) = st.clipboard.read_text() {
                                st.search_bar.insert_str(&clip);
                                st.folder_index.search_query = st.search_bar.query.clone();
                                st.rebuild_gallery_filter_and_search();
                            }
                            return;
                        }
                        _ => {}
                    }
                    if let Some(chord) = keycode_to_keychord(code, st.modifiers)
                        && let Some(
                            action @ (Action::ToggleSearch
                            | Action::ToggleFilterMenu
                            | Action::ToggleSortMenu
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
                if st.sort_menu.open {
                    let hovered = hit_test_sort_menu(&st.sort_menu_layout(), x_dip, y_dip);
                    if hovered != st.sort_menu.hovered_hit {
                        st.sort_menu.hovered_hit = hovered;
                        st.request_redraw();
                    }
                }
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
                    let sb = compute_search_bar_layout(cw_dip, ch_dip, st.bottom_bar_h_dip());
                    let next_close = sb.close_rect.contains(x_dip, y_dip);
                    if next_close != st.search_bar.close_hovered {
                        st.search_bar.close_hovered = next_close;
                        st.request_redraw();
                    }
                }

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
                st.update_hover_tooltip(overview_tip);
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
                        if !st.settings.open && !st.dragging && st.gallery_drag.is_none() {
                            st.handle_action(if button == MouseButton::Back {
                                Action::PrevImage
                            } else {
                                Action::NextImage
                            });
                        }
                    }
                    (MouseButton::Right, ElementState::Released) => {
                        if st.settings.open {
                            return;
                        }
                        if st.overview.is_some() {
                            st.show_overview_menu(x_dip, y_dip);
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
                            x_dip,
                            y_dip,
                            cw_dip,
                            ch_dip,
                            &st.config,
                            &flags,
                            st.current_path.is_some(),
                        ));
                        st.request_redraw();
                    }
                    (MouseButton::Left, ElementState::Pressed) => {
                        st.clear_tooltip();
                        if st.settings.open {
                            st.handle_settings_click(x_dip, y_dip);
                            return;
                        }
                        if st.sort_menu.open {
                            st.handle_sort_menu_click(x_dip, y_dip);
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
                            let sb = compute_search_bar_layout(cw_dip, ch_dip, st.bottom_bar_h_dip());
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
                        if st.overview.is_some() {
                            st.overview_mouse_down(x_dip, y_dip);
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
                        if let Some(ov) = st.overview.as_mut()
                            && ov.ui.scrollbar_grab.take().is_some()
                        {
                            st.request_redraw();
                        }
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
                if st.settings.open || st.overview.is_some() || !delta.is_finite() || delta.abs() <= f64::EPSILON {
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
                let overview = st.overview.as_ref().map(|ov| OverviewFrame {
                    state: &ov.ui,
                    grid: st.overview_grid(),
                    bar: st.overview_bar(ov.ui.selected_count()),
                    status: status_text(
                        ov.ui.selected_count(),
                        st.folder_index.items.len(),
                        st.folder_index.all_items.len(),
                        ov.ratings_left,
                    ),
                });
                // The overview covers the canvas, so nothing about the image is drawn.
                let covered = overview.is_some();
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
                    sort_menu: &st.sort_menu,
                    search_bar: &st.search_bar,
                    active_folder_index: st.folder_index.current_index,
                    ratings: &st.rating_cache,
                    gallery_state: &st.gallery_state,
                    settings: &st.settings,
                    info_hud_visible: st.info_hud_visible && !covered,
                    current_path: st.current_path.as_deref(),
                    current_meta: st.current_meta.as_ref(),
                    anim_frame_info,
                    histogram: hist,
                    toast_message: toast_message.as_deref(),
                    tooltip: st.active_tooltip.as_ref(),
                    popup_menu: st.popup_menu.as_ref(),
                    interactive_motion: st.interactive_motion,
                    status_hint: status_hint.filter(|_| !covered),
                    suppress_empty_prompt: st.loading_initial || covered,
                    overview,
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
    let result = event_loop
        .run_app(&mut app)
        .map_err(|e| format!("Event loop error: {e}"));
    // Closes the window, then lets a running file operation finish.
    if let Some(thread) = app.state.take().and_then(|mut st| st.file_op_thread.take()) {
        let _ = thread.join();
    }
    result
}

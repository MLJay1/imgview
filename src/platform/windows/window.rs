use crate::core::cache::{
    CacheKey, DecodeEvent, DecodeScheduler, DecodedRamCache, PrefetchRequest,
    DEFAULT_RAM_CACHE_BYTES,
};
use crate::core::canvas::{CanvasCamera, ViewTransform, ViewportRect};
use crate::core::config::{
    Action, AppConfig, DoubleClickAction, KeyChord, TrackpadZoomModifier, WheelBehavior,
};
use crate::core::decode::{
    decode_animation, decode_file_progressive, has_fast_scrub_preview, is_cr3_extension,
    is_raw_extension, DecodedAnimation, DecodeMode, DecodedImage, ImageMeta,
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
use crate::platform::windows::folder_watch::{scan_folder_natural, FolderWatcher};
use crate::platform::windows::menu::{
    copy_path_to_clipboard, export_config_dialog, import_config_dialog, open_image_dialog,
    pick_executable_dialog, show_canvas_context_menu, show_hamburger_menu, ContextMenuFlags,
    MenuCommand,
};
use crate::platform::windows::pipe::SingleInstanceServer;
use crate::platform::windows::register::{
    open_windows_default_apps_settings, register_default_app, unregister_default_app,
};
use crate::platform::windows::renderer::{
    is_device_lost_error, D2DRenderer, RenderFrameParams, RenderOutcome,
};
use crate::platform::windows::reveal::reveal_in_file_manager;
use crate::platform::windows::shell_ops::{
    copy_image_to_clipboard, move_to_recycle_bin, open_with_dialog, read_text_from_clipboard,
    show_file_properties,
};
use crate::core::ui::{
    compute_filter_menu_layout, compute_search_bar_layout, compute_settings_layout,
    compute_toolbar_layout, directional_scrub_thumb_indices, find_sidecar_if_exists,
    format_titlebar, hit_test_filter_menu, hit_test_settings, ordered_titlebar_fields,
    prioritize_thumbnail_indices, settings_tooltip, titlebar_insert_index, toolbar_tooltip,
    FilterMenuHit, FilterMenuState, GalleryDragState, GalleryState, SearchBarState, SettingsHit,
    SettingsState, TitlebarDragState, ToastState, ToolbarIcon, ToolbarLayout, TooltipState,
    TrackpadScrollDetector, GALLERY_HEIGHT_DIP, TOOLBAR_HEIGHT_DIP,
};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWINDOWATTRIBUTE, DWMWA_USE_IMMERSIVE_DARK_MODE,
};
use windows::Win32::Graphics::Gdi::{
    ClientToScreen, GetMonitorInfoW, InvalidateRect, MonitorFromRect, MonitorFromWindow,
    ScreenToClient, ValidateRect, MONITORINFO, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTONULL,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::{
    GetDpiForWindow, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
    VK_CONTROL, VK_MENU, VK_RMENU, VK_SHIFT,
};
use windows::Win32::UI::Input::{
    GetRawInputData, RegisterRawInputDevices, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE,
    RAWINPUTDEVICE_FLAGS, RAWINPUTHEADER, RID_HEADER, RID_INPUT, RIM_TYPEHID, RIM_TYPEMOUSE,
};
use windows::Win32::UI::Shell::{DragAcceptFiles, DragFinish, DragQueryFileW, HDROP};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, GetWindowLongPtrW,
    GetWindowPlacement, IsIconic, KillTimer, LoadCursorW, LoadIconW, PostMessageW, PostQuitMessage,
    RegisterClassW, SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowPlacement,
    SetWindowPos, SetWindowTextW, ShowWindow, TranslateMessage, CS_DBLCLKS, CW_USEDEFAULT,
    GWLP_USERDATA, GWL_STYLE, HWND_NOTOPMOST, HWND_TOP, HWND_TOPMOST, IDC_ARROW, MSG,
    SIZE_MINIMIZED, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE,
    SWP_NOZORDER, SW_RESTORE, SW_SHOW, SW_SHOWMAXIMIZED, WINDOWPLACEMENT, WM_APP,
    WM_CAPTURECHANGED, WM_CHAR, WM_DESTROY, WM_DPICHANGED, WM_DROPFILES, WM_ERASEBKGND, WM_INPUT,
    WM_KEYDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEHWHEEL,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCDESTROY, WM_PAINT, WM_RBUTTONUP, WM_SIZE, WM_SYSCHAR,
    WM_SYSKEYDOWN, WM_TIMER, WNDCLASSW, WPF_RESTORETOMAXIMIZED, WS_EX_APPWINDOW, WS_MAXIMIZE,
    WS_OVERLAPPEDWINDOW,
};
use windows::core::{w, PCWSTR};

const WM_APP_DECODE_EVENT: u32 = WM_APP + 1;
const WM_APP_FOLDER_SCANNED: u32 = WM_APP + 2;
const WM_APP_FOLDER_DIRTY: u32 = WM_APP + 3;
const WM_APP_THUMB_READY: u32 = WM_APP + 4;
const WM_APP_META_EVENT: u32 = WM_APP + 5;
const WM_APP_OPEN_EXTERNAL: u32 = WM_APP + 6;
const WM_APP_ANIM_READY: u32 = WM_APP + 7;
const TIMER_SETTLE_HQ: usize = 1;
const TIMER_TOAST_EXPIRE: usize = 2;
const TIMER_TOOLTIP_SHOW: usize = 3;
const TIMER_ANIM_FRAME: usize = 4;
const TIMER_SLIDESHOW: usize = 5;
const TIMER_PREFETCH_PROMOTE: usize = 6;
const TIMER_FILTER_REBUILD: usize = 7;
const SETTLE_HQ_DELAY_MS: u32 = 60;
const PREFETCH_PROMOTE_DELAY_MS: u32 = 50;
const RAPID_SCRUB_WINDOW_MS: u64 = 180;
const TOAST_DURATION_MS: u32 = 2450;
const TOOLTIP_DELAY_MS: u32 = 450;
const TITLEBAR_THROTTLE_MS: u64 = 50;
const PREFETCH_AHEAD: usize = 6;
const MAX_UNDO_PER_IMAGE: usize = 64;

struct FolderScanMsg {
    folder: PathBuf,
    items: Vec<PathBuf>,
    scan_gen: u64,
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
        hwnd_raw: isize,
        alive: Arc<AtomicBool>,
        generation: u64,
    },
}

/// Spawns Priority-0 progressive decoding on line 1 of `main()` before Win32/COM/D3D11 init.
/// For large CR3/JPEG files, delivers a fast ~6–10 ms preview frame first, then seamlessly
/// upgrades to full native resolution!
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
                    EarlyDelivery::Bound {
                        hwnd_raw,
                        alive,
                        generation,
                    } => {
                        let target_raw = *hwnd_raw;
                        let alive_clone = Arc::clone(alive);
                        let gen_id = *generation;
                        drop(guard);
                        post_decode_event(
                            target_raw,
                            &alive_clone,
                            DecodeEvent {
                                key: CacheKey::new(path_prog, DecodeMode::FastPreview),
                                generation: gen_id,
                                is_target: true,
                                is_progressive: true,
                                result: Ok(prvw_arc),
                            },
                        );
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
            EarlyDelivery::Bound {
                hwnd_raw,
                alive,
                generation,
            } => {
                let target_raw = *hwnd_raw;
                let alive_clone = Arc::clone(alive);
                let gen_id = *generation;
                drop(guard);
                post_decode_event(
                    target_raw,
                    &alive_clone,
                    DecodeEvent {
                        key: CacheKey::new(path_bg, DecodeMode::FastPreview),
                        generation: gen_id,
                        is_target: true,
                        is_progressive: false,
                        result,
                    },
                );
            }
            _ => {
                *guard = EarlyDelivery::Finished(result);
            }
        }
    });

    EarlyDecodeHandle { path, state }
}

fn post_boxed<T>(hwnd_raw: isize, alive: &AtomicBool, msg: u32, payload: T) {
    if !alive.load(Ordering::Acquire) {
        return;
    }
    let ptr = Box::into_raw(Box::new(payload));
    unsafe {
        let target = HWND(hwnd_raw as *mut std::ffi::c_void);
        if PostMessageW(Some(target), msg, WPARAM(0), LPARAM(ptr as isize)).is_err() {
            drop(Box::from_raw(ptr));
        }
    }
}

fn post_decode_event(hwnd_raw: isize, alive: &AtomicBool, event: DecodeEvent) {
    post_boxed(hwnd_raw, alive, WM_APP_DECODE_EVENT, event);
}

fn post_thumb_wakeup(hwnd_raw: isize, alive: &AtomicBool) {
    if !alive.load(Ordering::Acquire) {
        return;
    }
    unsafe {
        let target = HWND(hwnd_raw as *mut std::ffi::c_void);
        let _ = PostMessageW(Some(target), WM_APP_THUMB_READY, WPARAM(0), LPARAM(0));
    }
}

fn post_meta_event(hwnd_raw: isize, alive: &AtomicBool, event: MetadataEvent) {
    post_boxed(hwnd_raw, alive, WM_APP_META_EVENT, event);
}

fn post_external_open(hwnd_raw: isize, alive: &AtomicBool, path: Option<PathBuf>) {
    post_boxed(hwnd_raw, alive, WM_APP_OPEN_EXTERNAL, path);
}

fn spawn_folder_scan(hwnd: HWND, alive: Arc<AtomicBool>, folder: PathBuf, scan_gen: u64) {
    let hwnd_raw = hwnd.0 as isize;
    std::thread::spawn(move || {
        let items = scan_folder_natural(&folder);
        post_boxed(
            hwnd_raw,
            &alive,
            WM_APP_FOLDER_SCANNED,
            FolderScanMsg {
                folder,
                items,
                scan_gen,
            },
        );
    });
}

struct AnimReadyMsg {
    generation: u64,
    anim: DecodedAnimation,
}

fn spawn_anim_decode(hwnd: HWND, alive: Arc<AtomicBool>, path: PathBuf, generation: u64) {
    let hwnd_raw = hwnd.0 as isize;
    std::thread::Builder::new()
        .name("imgview-anim-decode".into())
        .spawn(move || {
            if let Some(anim) = decode_animation(&path)
                && alive.load(Ordering::Acquire)
            {
                post_boxed(
                    hwnd_raw,
                    &alive,
                    WM_APP_ANIM_READY,
                    AnimReadyMsg { generation, anim },
                );
            }
        })
        .ok();
}

/// Deferred Win32 side effects executed AFTER dropping `RefCell<WindowState>` borrow
/// so synchronous Win32 re-entrancy (`OpenFileDialog`, `TrackPopupMenuEx`, `DestroyWindow`,
/// `SetWindowPos`, `SetWindowTextW`) can never alias `&mut WindowState`.
enum DeferredOp {
    None,
    SetTitle(String),
    OpenFileDialog,
    PickRustyFiles,
    ExportConfig,
    ImportConfig,
    ShowContextMenu {
        screen_x: i32,
        screen_y: i32,
        config: AppConfig,
        flags: ContextMenuFlags,
    },
    ShowHamburgerMenu {
        screen_x: i32,
        screen_y: i32,
        config: AppConfig,
        gallery_visible: bool,
        toolbar_visible: bool,
        fullscreen: bool,
        always_on_top: bool,
        info_hud_visible: bool,
        slideshow_active: bool,
    },
    SetFullscreen {
        enter: bool,
        title: String,
    },
    SetTopmost {
        topmost: bool,
        title: String,
    },
    RecycleCurrent {
        path: PathBuf,
        sidecar: Option<PathBuf>,
    },
    ShowFileProperties(PathBuf),
    OpenWith(PathBuf),
    RevealInExplorer {
        path: PathBuf,
        pref: crate::core::config::FileManagerPreference,
        rustyfiles_path: String,
    },
    RegisterDefaultApp,
    UnregisterDefaultApp,
    DestroyWindow,
    ApplyDpiRect {
        rect: RECT,
        title: Option<String>,
    },
    CaptureMouse,
    ReleaseMouse,
    ReleaseMouseAndSetTitle(String),
}

struct WindowState {
    hwnd: HWND,
    alive: Arc<AtomicBool>,
    renderer: D2DRenderer,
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
    /// Cached star rating & digiKam pick label per image path.
    rating_cache: HashMap<PathBuf, ImageRatingMeta>,
    /// Per-image `Ctrl+Z` undo history (strictly only undoes the currently viewed image).
    undo_stacks: HashMap<PathBuf, Vec<ImageRatingMeta>>,
    /// Per-image view-only rotations & flips remembered within this window instance.
    user_transforms: HashMap<PathBuf, ViewTransform>,
    /// Per-image RAW direct demosaic toggles remembered within this window instance.
    raw_demosaic_toggled: HashSet<PathBuf>,
    /// True while an async `D` RAW demosaic is actively running for the current image.
    demosaicing_current: bool,
    /// Last folder navigation direction (`+1` forward, `-1` backward) for directional prefetching.
    last_nav_dir: i8,
    /// Timestamp of the last `open_path` switch (used to detect rapid arrow-key scrubbing).
    last_open_time: Instant,
    /// True while dispatching an auto-repeating `WM_KEYDOWN` (`lparam` bit 30 == 1).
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
    info_hud_visible: bool,
    cached_histogram: Option<(PathBuf, HistogramData)>,
    fullscreen: bool,
    fullscreen_gallery_override: bool,
    saved_placement: WINDOWPLACEMENT,
    saved_style: isize,
    always_on_top: bool,
    slideshow_active: bool,
    slideshow_paused: bool,
    active_anim: Option<DecodedAnimation>,
    anim_frame_idx: usize,
    anim_paused: bool,
    folder_scan_gen: u64,
    folder_scan_in_flight: bool,
    folder_scan_pending: bool,
    was_minimized: bool,
    mouse_tracking: bool,
    last_syskey_handled: bool,
    toast: Option<ToastState>,
    pending_tooltip: Option<TooltipState>,
    active_tooltip: Option<TooltipState>,
    dragging: bool,
    interactive_motion: bool,
    trackpad_detector: TrackpadScrollDetector,
    last_mouse_px: (i32, i32),
    last_titlebar_update: Instant,
    titlebar_dirty: bool,
    dpi: f32,
}

impl WindowState {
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

    fn stop_anim_timer(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_ANIM_FRAME);
        }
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
            .map(|a| (self.anim_frame_idx + 1, a.frames.len()))
    }

    fn is_trackpad_zoom_modifier_down(&self, wparam: WPARAM) -> bool {
        let keys = (wparam.0 & 0xFFFF) as u32;
        let mk_ctrl = (keys & 0x0008) != 0; // MK_CONTROL
        let mk_shift = (keys & 0x0004) != 0; // MK_SHIFT
        let vk_ctrl = unsafe { GetKeyState(VK_CONTROL.0 as i32) < 0 };
        let vk_alt = unsafe { GetKeyState(VK_MENU.0 as i32) < 0 };
        let vk_shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) < 0 };
        // Windows Precision Touchpad pinch-to-zoom synthesizes WM_MOUSEWHEEL with MK_CONTROL
        // even when no physical Ctrl key is held down — always treat pinch as zoom.
        if mk_ctrl && !vk_ctrl {
            return true;
        }
        match self.config.trackpad_zoom_modifier {
            TrackpadZoomModifier::Ctrl => mk_ctrl || vk_ctrl,
            TrackpadZoomModifier::Alt => vk_alt,
            TrackpadZoomModifier::Shift => mk_shift || vk_shift,
        }
    }

    fn px_to_dip(&self, x_px: i32, y_px: i32) -> (f32, f32) {
        let scale = 96.0 / self.dpi.max(1.0);
        (x_px as f32 * scale, y_px as f32 * scale)
    }

    fn current_is_raw(&self) -> bool {
        self.current_path.as_deref().is_some_and(is_raw_extension)
    }

    fn current_raw_demosaiced(&self) -> bool {
        self.current_path
            .as_ref()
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
        if self.config.single_instance {
            if self.single_instance_server.is_none() {
                let hwnd_raw = self.hwnd.0 as isize;
                let alive = Arc::clone(&self.alive);
                self.single_instance_server = Some(SingleInstanceServer::start(move |path| {
                    post_external_open(hwnd_raw, &alive, path);
                }));
            }
        } else {
            self.single_instance_server = None;
        }
    }

    fn toolbar_layout(&self) -> ToolbarLayout {
        let (client_w_dip, _) = self.renderer.client_size_dip();
        let zoom_100 = !self.camera.fit_mode && (self.camera.zoom - 1.0).abs() < 0.005;
        let can_prev = self.folder_index.can_step(-1, self.config.gallery_overflow);
        let can_next = self.folder_index.can_step(1, self.config.gallery_overflow);
        compute_toolbar_layout(
            client_w_dip,
            can_prev,
            can_next,
            self.camera.fit_mode,
            zoom_100,
            self.config.checkerboard_transparency,
            self.current_is_raw(),
            self.current_raw_demosaiced(),
            self.config.gallery_visible,
            self.filter_menu.open || self.folder_index.filter.is_active(),
        )
    }

    fn save_config(&self) {
        if let Some(path) = AppConfig::default_config_path() {
            let _ = self.config.save_to_path(&path);
        }
    }

    fn show_toast(&mut self, msg: impl Into<String>) {
        if !self.config.show_toasts {
            return;
        }
        self.toast = Some(ToastState::show(msg));
        unsafe {
            let _ = SetTimer(Some(self.hwnd), TIMER_TOAST_EXPIRE, TOAST_DURATION_MS, None);
        }
        self.invalidate();
    }

    fn active_toast_text(&self) -> Option<&str> {
        self.toast
            .as_ref()
            .filter(|t| t.is_active())
            .map(|t| t.message.as_str())
    }

    fn clear_tooltip(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_TOOLTIP_SHOW);
        }
        self.pending_tooltip = None;
        if self.active_tooltip.is_some() {
            self.active_tooltip = None;
            self.invalidate();
        }
    }

    fn update_hover_tooltip(&mut self, next: Option<TooltipState>) {
        if next == self.pending_tooltip {
            return;
        }
        let had_active = self.active_tooltip.take().is_some();
        self.pending_tooltip = next;
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_TOOLTIP_SHOW);
            if self.pending_tooltip.is_some() {
                let _ = SetTimer(Some(self.hwnd), TIMER_TOOLTIP_SHOW, TOOLTIP_DELAY_MS, None);
            }
        }
        if had_active {
            self.invalidate();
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
        let p = self.current_path.as_ref()?;
        Some(CacheKey::new(p.clone(), self.decode_mode_for(p)))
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
        let mut title = format_titlebar(
            &self.config,
            self.current_path.as_deref(),
            self.folder_index.display_position(),
            self.current_meta.as_ref(),
            self.current_rating_meta(),
            self.combined_transform(),
            self.camera.zoom,
        );
        if self.demosaicing_current {
            title.push_str("  —  Demosaicing RAW…");
        }
        title
    }

    fn invalidate(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    fn schedule_hq_settle(&mut self) {
        self.interactive_motion = true;
        unsafe {
            let _ = SetTimer(Some(self.hwnd), TIMER_SETTLE_HQ, SETTLE_HQ_DELAY_MS, None);
        }
    }

    fn refit_if_needed(&mut self) {
        if self.camera.fit_mode
            && let Some((ew, eh)) = self.effective_texture_size()
        {
            let vp = self.viewport_px();
            self.camera.fit_to_viewport(ew, eh, vp);
        }
    }

    fn request_visible_thumbnails(&self) {
        let count = self.folder_index.items.len();
        if count == 0 {
            return;
        }
        let mut wanted = Vec::new();
        let mut wanted_meta = Vec::new();

        if self.is_gallery_shown() {
            let (client_w_dip, client_h_dip) = self.renderer.client_size_dip();
            let visible = self
                .gallery_state
                .visible_items(count, client_w_dip, client_h_dip);
            if !visible.is_empty() {
                let first = visible.first().map_or(0, |v| v.index);
                let last_excl = visible.last().map_or(0, |v| v.index + 1);
                let indices = prioritize_thumbnail_indices(
                    count,
                    first,
                    last_excl,
                    self.folder_index.current_index,
                );
                for (rank, idx) in indices.into_iter().enumerate() {
                    if let Some(p) = self.folder_index.items.get(idx) {
                        if !self.renderer.has_thumbnail(p) {
                            wanted.push(p.clone());
                        }
                        if rank < 36 && !self.rating_cache.contains_key(p) {
                            wanted_meta.push(p.clone());
                        }
                    }
                }
            }
        } else if let Some(cur) = self.folder_index.current_index {
            // Even when the gallery strip is collapsed, pre-warm 32 directional thumbnails ahead
            // + 8 behind (~0.5 ms each in background!) so superscrubbing hits 0 ms GPU previews!
            for idx in directional_scrub_thumb_indices(
                count,
                cur,
                self.last_nav_dir,
                self.config.gallery_overflow,
            ) {
                if let Some(p) = self.folder_index.items.get(idx)
                    && !self.renderer.has_thumbnail(p)
                {
                    wanted.push(p.clone());
                }
            }
        }

        if !wanted.is_empty() {
            self.thumb_scheduler.request_visible(wanted);
        }
        if !wanted_meta.is_empty() {
            self.meta_worker.request_read_batch(wanted_meta);
        }
    }

    fn sync_gallery_to_active(&mut self) {
        let (client_w_dip, _) = self.renderer.client_size_dip();
        let count = self.folder_index.items.len();
        if let Some(active) = self.folder_index.current_index {
            let should_center = match self.last_synced_gallery_index {
                None => true,
                Some(prev) => active.abs_diff(prev) > 2,
            };
            if should_center {
                self.gallery_state.center_on(active, count, client_w_dip);
            } else {
                self.gallery_state.ensure_visible(active, count, client_w_dip);
            }
            self.last_synced_gallery_index = Some(active);
        } else {
            // Always clamp scroll when the active image is filtered out so the gallery strip
            // never appears empty until a manual scroll event!
            self.gallery_state.clamp_scroll(count, client_w_dip);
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
        self.invalidate();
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
        self.gallery_state.scroll_x_dip = 0.0;
        self.gallery_state.hovered_index = None;
        self.last_synced_gallery_index = None;
        self.folder_scan_gen = self.folder_scan_gen.wrapping_add(1);
        self.folder_scan_in_flight = true;
        self.folder_scan_pending = false;
        spawn_folder_scan(
            self.hwnd,
            Arc::clone(&self.alive),
            parent.clone(),
            self.folder_scan_gen,
        );

        let hwnd_raw = self.hwnd.0 as isize;
        let alive_w = Arc::clone(&self.alive);
        self.folder_watcher = FolderWatcher::start(
            parent,
            Arc::clone(&self.recent_self_write),
            move || {
                if alive_w.load(Ordering::Acquire) {
                    unsafe {
                        let target = HWND(hwnd_raw as *mut std::ffi::c_void);
                        let _ =
                            PostMessageW(Some(target), WM_APP_FOLDER_DIRTY, WPARAM(0), LPARAM(0));
                    }
                }
            },
        );
    }

    fn schedule_neighbor_prefetch(&mut self, promote_next_to_vram: bool, rapid_scrub: bool) {
        let lookahead = if rapid_scrub { 8 } else { PREFETCH_AHEAD };
        let neighbors = self.folder_index.prefetch_neighbors_directional(
            lookahead,
            self.last_nav_dir,
            self.config.gallery_overflow,
        );
        if promote_next_to_vram {
            // Once navigation pauses, drop stale FastPreview entries outside the active
            // neighborhood so idle RAM stays low while every neighbor remains hot.
            let mut keep = neighbors.clone();
            if let Some(ref cur) = self.current_path {
                keep.push(cur.clone());
            }
            self.ram_cache.retain_neighbors(&keep);
        }
        let mut to_decode = Vec::new();
        let mut promoted = false;
        for (idx, path) in neighbors.into_iter().enumerate() {
            let mode = self.decode_mode_for(&path);
            let key = CacheKey::new(path.clone(), mode);
            // Tiered prefetch: immediate N+1 (idx 0) and N-1 (idx 1, except huge CR3) stay
            // full-res for instant single-tap & A<->B switching, while deep lookahead (idx >= 2)
            // uses compact ~7 MB HD previews (~65% less RAM, 15x faster multi-step warmup!).
            let want_compact = mode == DecodeMode::FastPreview
                && has_fast_scrub_preview(&path)
                && (rapid_scrub || (is_cr3_extension(&path) && idx > 0) || idx >= 2);

            if promote_next_to_vram
                && !promoted
                && idx == 0
                && !self.renderer.has_vram_cached(&key)
                && self.ram_cache.contains_full(&key)
            {
                if let Some(decoded) = self.ram_cache.take(&key) {
                    let cached_in_vram = self
                        .renderer
                        .upload_and_cache(
                            key.clone(),
                            decoded.meta.clone(),
                            &decoded.bgra,
                            false,
                        )
                        .unwrap_or(false);
                    if cached_in_vram {
                        promoted = true;
                    } else {
                        let pinned = self.current_cache_key();
                        self.ram_cache.insert(key, decoded, pinned.as_ref());
                    }
                    continue;
                }
            }

            if self.renderer.has_vram_cached(&key) || self.ram_cache.contains_full(&key) {
                continue;
            }
            if want_compact && self.ram_cache.contains(&key) {
                continue;
            }
            to_decode.push(PrefetchRequest {
                key,
                compact_cr3: want_compact,
            });
        }
        if !to_decode.is_empty() {
            self.scheduler
                .schedule_prefetch(to_decode, self.decode_generation);
        }
        if !promote_next_to_vram {
            unsafe {
                let _ = SetTimer(
                    Some(self.hwnd),
                    TIMER_PREFETCH_PROMOTE,
                    PREFETCH_PROMOTE_DELAY_MS,
                    None,
                );
            }
        }
    }

    fn request_metadata_if_needed(&self, path: &Path) {
        if !self.rating_cache.contains_key(path) {
            self.meta_worker.request_read(path.to_path_buf());
        }
    }

    /// Switches to `path` using the fastest available tier:
    /// 1. **VRAM GPU Cache HIT** (`< 0.5 ms` — zero decode, zero upload!)
    /// 2. **RAM Decoded Cache HIT** (`< 0.5 ms` for compact CR3 `PRVW`, `~3–10 ms` for full!)
    /// 3. **Dedicated Interactive Worker** (Lane 0a fast / Lane 0b demosaic, never blocked behind prefetches!)
    fn open_path(&mut self, path: PathBuf, preserve_camera_for_same_path: bool) -> String {
        let now = Instant::now();
        let rapid_scrub = !preserve_camera_for_same_path
            && (self.key_auto_repeat
                || now.duration_since(self.last_open_time)
                    < Duration::from_millis(RAPID_SCRUB_WINDOW_MS));
        self.last_open_time = now;

        self.decode_generation = self.decode_generation.wrapping_add(1);
        let generation = self.decode_generation;
        self.scheduler.set_generation(generation);

        let mode = self.decode_mode_for(&path);
        let key = CacheKey::new(path.clone(), mode);
        let prev_effective_w = if preserve_camera_for_same_path {
            self.effective_texture_size().map(|(w, _)| w)
        } else {
            None
        };

        if !preserve_camera_for_same_path || self.current_path.as_ref() != Some(&path) {
            self.stop_anim_timer();
            self.cached_histogram = None;
        }

        self.current_path = Some(path.clone());
        self.ensure_folder_loaded(&path);
        self.request_metadata_if_needed(&path);
        // Use fast hardware LINEAR draw during switches (avoiding 10-25 ms 6x6 bicubic over 32 MP),
        // then automatically settle to HIGH_QUALITY_CUBIC 60 ms after navigation pauses.
        if !preserve_camera_for_same_path {
            self.schedule_hq_settle();
        }

        // Tier 1: Instant VRAM hit!
        if let Some(meta) = self.renderer.activate_vram_cached(&key) {
            let is_animated = meta.is_animated;
            self.loading_initial = false;
            self.demosaicing_current = false;
            self.status_hint = None;
            self.current_meta = Some(meta);
            self.apply_camera_after_switch(prev_effective_w);
            self.ensure_histogram_if_hud_open();
            if is_animated {
                spawn_anim_decode(self.hwnd, Arc::clone(&self.alive), path, generation);
            }
            // Do not synchronously upload neighbor textures inside open_path (avoids stalling WM_PAINT).
            self.schedule_neighbor_prefetch(false, rapid_scrub);
            self.invalidate();
            self.last_titlebar_update = Instant::now();
            self.titlebar_dirty = false;
            return self.format_current_title();
        }

        // Tier 2: RAM cache hit (either full-res or compact scrub preview!)
        if let Some(decoded) = self.ram_cache.take(&key) {
            self.demosaicing_current = false;
            if decoded.meta.is_progressive_preview {
                // Instant <0.5 ms display from compact preview without touching VRAM cache.
                let title = self.finish_progressive_preview(key.clone(), decoded, prev_effective_w);
                if !rapid_scrub {
                    self.scheduler.request_target_full(key, generation);
                }
                self.schedule_neighbor_prefetch(false, rapid_scrub);
                return title;
            }
            let title = self.finish_target_decoded(key, Ok(decoded), prev_effective_w);
            self.schedule_neighbor_prefetch(false, rapid_scrub);
            return title;
        }

        // Tier 3: Async interactive decode. Pause new background prefetch work until the active
        // target arrives so interactive scrubbing gets 100% of disk and CPU bandwidth!
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_PREFETCH_PROMOTE);
        }
        self.scheduler.clear_prefetch();
        self.status_hint = None;
        self.demosaicing_current = mode == DecodeMode::RawDemosaic;

        if rapid_scrub && mode == DecodeMode::FastPreview {
            // Instant 0 ms superscrub bridge: if the gallery thumbnail is already on the GPU,
            // display it immediately so holding Left/Right feels instantaneous even on 40 MP files.
            let showed_thumb = self.renderer.activate_thumbnail_as_preview(&path);
            if let Some((tw, th, has_alpha)) = showed_thumb {
                self.loading_initial = false;
                self.current_meta = Some(ImageMeta::thumbnail_preview(&path, tw, th, has_alpha));
                self.apply_camera_after_switch(None);
            }

            if has_fast_scrub_preview(&path) {
                // Fast ~2–8 ms crisp scrub preview (CR3 PRVW, TIFF-RAW JPEG, WIC DCT-scaled JPEG).
                self.scheduler.request_target_compact(key, generation);
                unsafe {
                    let _ = SetTimer(
                        Some(self.hwnd),
                        TIMER_PREFETCH_PROMOTE,
                        PREFETCH_PROMOTE_DELAY_MS,
                        None,
                    );
                }
            } else if showed_thumb.is_some() {
                // Heavy format (PNG/JXL/AVIF/HEIC/PSD) already showing 0 ms GPU preview: don't
                // choke the CPU while the key is still held down; upgrade to full res 70 ms after stop.
                unsafe {
                    let _ = SetTimer(
                        Some(self.hwnd),
                        TIMER_PREFETCH_PROMOTE,
                        PREFETCH_PROMOTE_DELAY_MS,
                        None,
                    );
                }
            } else {
                self.scheduler.request_target(key, generation);
            }
        } else {
            self.scheduler.request_target(key, generation);
        }
        self.invalidate();
        self.format_current_title()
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

    fn finish_progressive_preview(
        &mut self,
        key: CacheKey,
        decoded: Arc<DecodedImage>,
        prev_effective_w: Option<u32>,
    ) -> String {
        self.loading_initial = false;
        self.demosaicing_current = false;
        if self
            .renderer
            .upload_progressive_frame(
                decoded.meta.texture_width,
                decoded.meta.texture_height,
                &decoded.bgra,
                decoded.meta.has_alpha,
            )
            .is_ok()
        {
            if !self.renderer.has_thumbnail(&key.path) {
                let thumb = thumbnail_from_decoded(
                    &key.path,
                    &decoded,
                    self.thumb_scheduler.max_dim(),
                );
                let _ = self.renderer.upload_thumbnail(&thumb);
            }
            self.current_path = Some(key.path.clone());
            self.current_meta = Some(decoded.meta.clone());
            self.status_hint = None;
            if self.info_hud_visible {
                self.cached_histogram = Some((
                    key.path,
                    compute_histogram(
                        &decoded.bgra,
                        decoded.meta.texture_width,
                        decoded.meta.texture_height,
                    ),
                ));
            }
            self.apply_camera_after_switch(prev_effective_w);
        }
        self.last_titlebar_update = Instant::now();
        self.titlebar_dirty = false;
        self.invalidate();
        self.format_current_title()
    }

    fn finish_target_decoded(
        &mut self,
        key: CacheKey,
        result: Result<Arc<DecodedImage>, String>,
        prev_effective_w: Option<u32>,
    ) -> String {
        self.loading_initial = false;
        self.demosaicing_current = false;
        match result {
            Ok(decoded) => {
                let upload_res = self.renderer.upload_and_cache(
                    key.clone(),
                    decoded.meta.clone(),
                    &decoded.bgra,
                    true,
                );
                match upload_res {
                    Ok(_) => {
                        if !self.renderer.has_thumbnail(&key.path) {
                            let thumb = thumbnail_from_decoded(
                                &key.path,
                                &decoded,
                                self.thumb_scheduler.max_dim(),
                            );
                            let _ = self.renderer.upload_thumbnail(&thumb);
                        }
                        self.current_path = Some(key.path.clone());
                        self.current_meta = Some(decoded.meta.clone());
                        self.status_hint = None;
                        if self.info_hud_visible {
                            self.cached_histogram = Some((
                                key.path.clone(),
                                compute_histogram(
                                    &decoded.bgra,
                                    decoded.meta.texture_width,
                                    decoded.meta.texture_height,
                                ),
                            ));
                        }
                        if decoded.meta.is_animated {
                            spawn_anim_decode(
                                self.hwnd,
                                Arc::clone(&self.alive),
                                key.path,
                                self.decode_generation,
                            );
                        }
                        self.apply_camera_after_switch(prev_effective_w);
                    }
                    Err(err) => {
                        self.renderer.clear_image();
                        self.current_path = Some(key.path);
                        self.current_meta = None;
                        self.status_hint = Some(format!("GPU upload failed: {err:?}"));
                    }
                }
            }
            Err(err) => {
                self.renderer.clear_image();
                self.current_path = Some(key.path);
                self.current_meta = None;
                self.status_hint = Some(err);
            }
        }
        self.last_titlebar_update = Instant::now();
        self.titlebar_dirty = false;
        self.invalidate();
        self.format_current_title()
    }

    fn handle_decode_event(&mut self, event: DecodeEvent) -> Option<String> {
        let wanted_key = self.current_cache_key();
        let is_currently_displayed = self.renderer.current_key() == Some(&event.key);
        let is_current_wanted = wanted_key.as_ref() == Some(&event.key) && !is_currently_displayed;

        // Progressive / compact scrub preview (from Lane 0a or Lane 1 compact prefetch).
        if event.is_progressive {
            if let Ok(decoded) = event.result {
                let cur_prog_w = self
                    .current_meta
                    .as_ref()
                    .filter(|m| m.is_progressive_preview)
                    .map(|m| m.texture_width)
                    .unwrap_or(0);
                let is_sharper_preview = decoded.meta.texture_width > cur_prog_w;
                if is_current_wanted
                    && (event.is_target && event.generation == self.decode_generation
                        || (!event.is_target && (cur_prog_w == 0 || is_sharper_preview)))
                {
                    let key_clone = event.key.clone();
                    let title = self.finish_progressive_preview(event.key, decoded, None);
                    let rapid = self.last_open_time.elapsed()
                        < Duration::from_millis(RAPID_SCRUB_WINDOW_MS);
                    if !event.is_target && !rapid {
                        self.scheduler
                            .request_target_full(key_clone, self.decode_generation);
                    }
                    // Keep lightweight compact scrub preview prefetch flowing ahead!
                    self.schedule_neighbor_prefetch(false, true);
                    return Some(title);
                }
                // Background compact PRVW prefetch: keep in lightweight RAM cache (~7 MB each),
                // NEVER upload compact previews to VRAM cache.
                let neighbors = self.folder_index.prefetch_neighbors_directional(
                    PREFETCH_AHEAD,
                    self.last_nav_dir,
                    self.config.gallery_overflow,
                );
                if neighbors.contains(&event.key.path) && !self.renderer.has_vram_cached(&event.key) {
                    if !self.renderer.has_thumbnail(&event.key.path) {
                        let thumb = thumbnail_from_decoded(
                            &event.key.path,
                            &decoded,
                            self.thumb_scheduler.max_dim(),
                        );
                        let _ = self.renderer.upload_thumbnail(&thumb);
                    }
                    let pinned = self.current_cache_key();
                    self.ram_cache.insert(event.key, decoded, pinned.as_ref());
                }
            }
            return None;
        }

        // If this completed decode matches the exact (path, mode) the user is currently waiting
        // for, display it IMMEDIATELY — whether it came from Lane 0a, Lane 0b (even an earlier
        // generation when rapidly swapping A <-> B!), or a Lane 1 prefetch worker!
        if is_current_wanted {
            if !event.is_target && event.result.is_err() {
                return None;
            }
            let same_displayed_path = self
                .renderer
                .current_key()
                .is_some_and(|k| k.path == event.key.path)
                || (self.current_path.as_ref() == Some(&event.key.path)
                    && self
                        .current_meta
                        .as_ref()
                        .is_some_and(|m| m.is_progressive_preview));
            let prev_w = if same_displayed_path {
                self.effective_texture_size().map(|(w, _)| w)
            } else {
                None
            };
            let title = self.finish_target_decoded(event.key, event.result, prev_w);
            let rapid =
                self.last_open_time.elapsed() < Duration::from_millis(RAPID_SCRUB_WINDOW_MS);
            self.schedule_neighbor_prefetch(false, rapid);
            return Some(title);
        }

        // Background prefetch or completed earlier-generation full decode: cache without disturbing screen.
        if let Ok(decoded) = event.result {
            if !self.renderer.has_thumbnail(&event.key.path) {
                let thumb = thumbnail_from_decoded(
                    &event.key.path,
                    &decoded,
                    self.thumb_scheduler.max_dim(),
                );
                let _ = self.renderer.upload_thumbnail(&thumb);
            }
            let neighbors = self.folder_index.prefetch_neighbors_directional(
                PREFETCH_AHEAD,
                self.last_nav_dir,
                self.config.gallery_overflow,
            );
            let is_companion_of_current = self.current_path.as_ref() == Some(&event.key.path);
            let is_next_in_direction = neighbors.first() == Some(&event.key.path);
            let is_neighbor = is_next_in_direction || neighbors.contains(&event.key.path);
            let is_expensive_demosaic = event.key.mode == DecodeMode::RawDemosaic;

            if !is_companion_of_current && !is_neighbor && !is_expensive_demosaic {
                return None;
            }

            let mut uploaded_to_vram = false;
            if (is_next_in_direction || is_companion_of_current || is_expensive_demosaic)
                && !self.renderer.has_vram_cached(&event.key)
            {
                uploaded_to_vram = self
                    .renderer
                    .upload_and_cache(
                        event.key.clone(),
                        decoded.meta.clone(),
                        &decoded.bgra,
                        false,
                    )
                    .unwrap_or(false);
            }
            if !uploaded_to_vram {
                let pinned = self.current_cache_key();
                self.ram_cache.insert(event.key, decoded, pinned.as_ref());
            }
        }
        None
    }

    fn apply_metadata_edit(
        &mut self,
        mutate: impl FnOnce(ImageRatingMeta) -> ImageRatingMeta,
    ) -> DeferredOp {
        let Some(path) = self.current_path.clone() else {
            return DeferredOp::None;
        };
        if !supports_embedded_metadata(&path) && !self.config.enable_xmp_sidecars {
            self.show_toast("Cannot embed metadata in this format — enable XMP sidecars in Settings");
            return DeferredOp::None;
        }
        let prev = self.current_rating_meta();
        let next = mutate(prev);
        if next == prev {
            return DeferredOp::None;
        }
        let stack = self.undo_stacks.entry(path.clone()).or_default();
        if stack.len() >= MAX_UNDO_PER_IMAGE {
            stack.remove(0);
        }
        stack.push(prev);

        self.rating_cache.insert(path.clone(), next);
        if let Some(fname) = path.file_name().map(|n| n.to_string_lossy().into_owned()) {
            record_self_write(&self.recent_self_write, &fname);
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
        if self.config.auto_advance_on_rate
            && let Some(next_path) = self.folder_index.step(1, self.config.gallery_overflow)
        {
            self.last_nav_dir = 1;
            return DeferredOp::SetTitle(self.open_path(next_path, false));
        }
        self.invalidate();
        DeferredOp::SetTitle(self.format_current_title())
    }

    fn undo_current_metadata(&mut self) -> DeferredOp {
        let Some(path) = self.current_path.clone() else {
            return DeferredOp::None;
        };
        let Some(prev) = self.undo_stacks.get_mut(&path).and_then(Vec::pop) else {
            return DeferredOp::None;
        };
        self.rating_cache.insert(path.clone(), prev);
        if let Some(fname) = path.file_name().map(|n| n.to_string_lossy().into_owned()) {
            record_self_write(&self.recent_self_write, &fname);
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
        self.invalidate();
        DeferredOp::SetTitle(self.format_current_title())
    }

    fn mutate_user_transform(&mut self, f: impl FnOnce(&mut ViewTransform)) -> Option<String> {
        let path = self.current_path.clone()?;
        let entry = self.user_transforms.entry(path).or_default();
        f(entry);
        self.refit_if_needed();
        self.invalidate();
        Some(self.format_current_title())
    }

    fn render_now(&mut self) {
        let img_tex_size = self
            .current_meta
            .as_ref()
            .map(|m| (m.texture_width, m.texture_height));
        let has_alpha = self.current_meta.as_ref().is_some_and(|m| m.has_alpha);
        let toolbar = self.toolbar_layout();
        let toast_message = self.active_toast_text().map(str::to_string);
        let histogram = self
            .cached_histogram
            .as_ref()
            .filter(|(p, _)| self.current_path.as_ref() == Some(p))
            .map(|(_, h)| h);
        let params = RenderFrameParams {
            camera: &self.camera,
            transform: self.combined_transform(),
            img_tex_size,
            img_has_alpha: has_alpha,
            config: &self.config,
            show_toolbar: self.is_toolbar_shown(),
            show_gallery: self.is_gallery_shown(),
            toolbar: &toolbar,
            hovered_toolbar: self.hovered_toolbar,
            gallery_items: &self.folder_index.items,
            gallery_total_count: self.folder_index.all_items.len(),
            gallery_filter: &self.folder_index.filter,
            filter_menu: &self.filter_menu,
            search_bar: &self.search_bar,
            active_folder_index: self.folder_index.current_index,
            ratings: &self.rating_cache,
            gallery_state: &self.gallery_state,
            settings: &self.settings,
            info_hud_visible: self.info_hud_visible,
            current_path: self.current_path.as_deref(),
            current_meta: self.current_meta.as_ref(),
            anim_frame_info: self.anim_frame_info(),
            histogram,
            toast_message: toast_message.as_deref(),
            tooltip: self.active_tooltip.as_ref(),
            interactive_motion: self.interactive_motion,
            status_hint: self.status_hint.as_deref(),
            suppress_empty_prompt: self.loading_initial,
        };
        let outcome = self.renderer.render(&params);
        if let Ok(RenderOutcome::DeviceLost) = outcome {
            if self.renderer.recreate_device().is_ok() {
                if let Some(path) = self.current_path.clone() {
                    let _ = self.open_path(path, true);
                }
                self.request_visible_thumbnails();
            }
        }
    }

    fn handle_toolbar_click(&mut self, icon: ToolbarIcon, btn_right_dip: f32) -> DeferredOp {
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
            ToolbarIcon::OpenFile => DeferredOp::OpenFileDialog,
            ToolbarIcon::Menu => {
                let scale = self.dpi / 96.0;
                let mut pt = POINT {
                    x: (btn_right_dip * scale).round() as i32,
                    y: (TOOLBAR_HEIGHT_DIP * scale).round() as i32,
                };
                unsafe {
                    let _ = ClientToScreen(self.hwnd, &mut pt);
                }
                DeferredOp::ShowHamburgerMenu {
                    screen_x: pt.x,
                    screen_y: pt.y,
                    config: self.config.clone(),
                    gallery_visible: self.is_gallery_shown(),
                    toolbar_visible: self.config.toolbar_visible,
                    fullscreen: self.fullscreen,
                    always_on_top: self.always_on_top,
                    info_hud_visible: self.info_hud_visible,
                    slideshow_active: self.slideshow_active,
                }
            }
        }
    }

    fn handle_settings_click(&mut self, x_dip: f32, y_dip: f32) -> DeferredOp {
        let (client_w_dip, client_h_dip) = self.renderer.client_size_dip();
        let layout = compute_settings_layout(client_w_dip, client_h_dip, &self.settings, &self.config);
        let Some(hit) = hit_test_settings(&layout, x_dip, y_dip) else {
            return DeferredOp::None;
        };

        if !matches!(hit, SettingsHit::CaptureKeybind(_)) {
            self.settings.capturing_action = None;
        }

        match hit {
            SettingsHit::BackdropClose | SettingsHit::CloseButton => {
                self.settings.open = false;
                self.settings.capturing_action = None;
                self.invalidate();
                DeferredOp::None
            }
            SettingsHit::Tab(tab) => {
                self.settings.tab = tab;
                self.settings.scroll_y_dip = 0.0;
                self.invalidate();
                DeferredOp::None
            }
            SettingsHit::ToggleSingleInstance => {
                self.config.single_instance = !self.config.single_instance;
                self.sync_single_instance_server();
                self.save_config();
                self.invalidate();
                DeferredOp::None
            }
            SettingsHit::ToggleGallery => {
                self.config.gallery_visible = !self.config.gallery_visible;
                self.save_config();
                self.refit_if_needed();
                self.sync_gallery_to_active();
                self.invalidate();
                DeferredOp::SetTitle(self.format_current_title())
            }
            SettingsHit::ToggleGalleryOverflow => {
                self.config.gallery_overflow = !self.config.gallery_overflow;
                self.save_config();
                self.schedule_neighbor_prefetch(false, false);
                self.invalidate();
                DeferredOp::None
            }
            SettingsHit::ToggleToolbar => {
                self.config.toolbar_visible = !self.config.toolbar_visible;
                self.save_config();
                self.refit_if_needed();
                self.invalidate();
                DeferredOp::SetTitle(self.format_current_title())
            }
            SettingsHit::ToggleCheckerboard => {
                self.config.checkerboard_transparency = !self.config.checkerboard_transparency;
                self.save_config();
                self.invalidate();
                DeferredOp::None
            }
            SettingsHit::ToggleAcceptedBorder => {
                self.config.gallery_accepted_border = !self.config.gallery_accepted_border;
                self.save_config();
                self.invalidate();
                DeferredOp::None
            }
            SettingsHit::ToggleRejectedDim => {
                self.config.gallery_rejected_dim = !self.config.gallery_rejected_dim;
                self.save_config();
                self.invalidate();
                DeferredOp::None
            }
            SettingsHit::ToggleFlagDots => {
                self.config.gallery_flag_dots = !self.config.gallery_flag_dots;
                self.save_config();
                self.invalidate();
                DeferredOp::None
            }
            SettingsHit::ToggleStarBadges => {
                self.config.gallery_star_badges = !self.config.gallery_star_badges;
                self.save_config();
                self.invalidate();
                DeferredOp::None
            }
            SettingsHit::ToggleGalleryFilenames => {
                self.config.gallery_filenames = !self.config.gallery_filenames;
                self.save_config();
                self.invalidate();
                DeferredOp::None
            }
            SettingsHit::ToggleGalleryThumbnailFill => {
                self.config.gallery_thumbnail_fill = !self.config.gallery_thumbnail_fill;
                self.save_config();
                self.invalidate();
                DeferredOp::None
            }
            SettingsHit::ToggleShowToasts => {
                self.config.show_toasts = !self.config.show_toasts;
                if !self.config.show_toasts {
                    self.toast = None;
                }
                self.save_config();
                self.invalidate();
                DeferredOp::None
            }
            SettingsHit::SetCanvasBackground(bg) => {
                self.config.canvas_background = bg;
                self.save_config();
                self.invalidate();
                DeferredOp::None
            }
            SettingsHit::SetAccentColor(acc) => {
                self.config.accent_color = acc;
                self.save_config();
                self.invalidate();
                DeferredOp::None
            }
            SettingsHit::ToggleSidecars => {
                self.config.enable_xmp_sidecars = !self.config.enable_xmp_sidecars;
                self.save_config();
                self.invalidate();
                DeferredOp::None
            }
            SettingsHit::TogglePreserveMtime => {
                self.config.preserve_mtime_on_rate = !self.config.preserve_mtime_on_rate;
                self.save_config();
                self.invalidate();
                DeferredOp::None
            }
            SettingsHit::ToggleAutoAdvance => {
                self.config.auto_advance_on_rate = !self.config.auto_advance_on_rate;
                self.save_config();
                self.invalidate();
                DeferredOp::None
            }
            SettingsHit::SetDoubleClick(action) => {
                self.config.double_click_action = action;
                self.save_config();
                self.invalidate();
                DeferredOp::None
            }
            SettingsHit::SetWheelBehavior(mode) => {
                self.config.wheel_behavior = mode;
                self.save_config();
                self.invalidate();
                DeferredOp::None
            }
            SettingsHit::ToggleTrackpadPan => {
                self.config.trackpad_pan = !self.config.trackpad_pan;
                self.save_config();
                self.invalidate();
                DeferredOp::None
            }
            SettingsHit::SetTrackpadZoomModifier(modifier) => {
                self.config.trackpad_zoom_modifier = modifier;
                self.save_config();
                self.invalidate();
                DeferredOp::None
            }
            SettingsHit::SetSlideshowInterval(ms) => {
                self.config.slideshow_interval_ms = ms;
                self.save_config();
                if self.slideshow_active {
                    unsafe {
                        let _ = SetTimer(Some(self.hwnd), TIMER_SLIDESHOW, ms.max(500), None);
                    }
                }
                self.invalidate();
                DeferredOp::None
            }
            SettingsHit::SetFileManager(pref) => {
                self.config.file_manager = pref;
                self.save_config();
                self.invalidate();
                DeferredOp::None
            }
            SettingsHit::PickRustyFilesPath => DeferredOp::PickRustyFiles,
            SettingsHit::RegisterDefaultApp => DeferredOp::RegisterDefaultApp,
            SettingsHit::UnregisterDefaultApp => DeferredOp::UnregisterDefaultApp,
            SettingsHit::TitlebarRow { field, index } => {
                self.settings.titlebar_drag = Some(TitlebarDragState {
                    field,
                    from_index: index,
                    start_y_dip: y_dip,
                    current_y_dip: y_dip,
                    insert_index: index,
                    active: false,
                });
                DeferredOp::CaptureMouse
            }
            SettingsHit::SetSeparator(sep) => {
                self.config.titlebar_separator = sep.to_string();
                self.save_config();
                self.invalidate();
                DeferredOp::SetTitle(self.format_current_title())
            }
            SettingsHit::CaptureKeybind(action) => {
                self.settings.capturing_action = if self.settings.capturing_action == Some(action) {
                    None
                } else {
                    Some(action)
                };
                self.invalidate();
                DeferredOp::None
            }
            SettingsHit::ResetKeybinds => {
                self.config.reset_keybinds();
                self.save_config();
                self.show_toast("Keybinds reset to defaults");
                DeferredOp::None
            }
            SettingsHit::ExportConfig => DeferredOp::ExportConfig,
            SettingsHit::ImportConfig => DeferredOp::ImportConfig,
            SettingsHit::ResetAllSettings => {
                self.config = AppConfig::default();
                self.sync_single_instance_server();
                self.save_config();
                if self.slideshow_active && !self.slideshow_paused {
                    let ms = self.config.slideshow_interval_ms.max(500);
                    unsafe {
                        let _ = SetTimer(Some(self.hwnd), TIMER_SLIDESHOW, ms, None);
                    }
                }
                self.refit_if_needed();
                self.sync_gallery_to_active();
                self.show_toast("All settings reset to defaults");
                DeferredOp::SetTitle(self.format_current_title())
            }
        }
    }

    fn handle_menu_command(&mut self, cmd: MenuCommand) -> DeferredOp {
        match cmd {
            MenuCommand::Action(action) => self.handle_action(action),
            MenuCommand::OpenWith => {
                let Some(path) = self.current_path.clone() else {
                    return DeferredOp::None;
                };
                DeferredOp::OpenWith(path)
            }
            MenuCommand::CopyPath => {
                if let Some(ref p) = self.current_path {
                    if copy_path_to_clipboard(self.hwnd, p) {
                        self.show_toast("Copied file path to clipboard");
                    }
                }
                DeferredOp::None
            }
            MenuCommand::ExportConfig => DeferredOp::ExportConfig,
            MenuCommand::ImportConfig => DeferredOp::ImportConfig,
        }
    }

    fn handle_action(&mut self, action: Action) -> DeferredOp {
        match action {
            Action::NextImage => {
                if let Some(next_path) = self.folder_index.step(1, self.config.gallery_overflow) {
                    self.last_nav_dir = 1;
                    let title = self.open_path(next_path, false);
                    return DeferredOp::SetTitle(title);
                }
                DeferredOp::None
            }
            Action::PrevImage => {
                if let Some(prev_path) = self.folder_index.step(-1, self.config.gallery_overflow) {
                    self.last_nav_dir = -1;
                    let title = self.open_path(prev_path, false);
                    return DeferredOp::SetTitle(title);
                }
                DeferredOp::None
            }
            Action::FirstImage => {
                if let Some(p) = self.folder_index.jump_to(0) {
                    self.last_nav_dir = 1;
                    return DeferredOp::SetTitle(self.open_path(p, false));
                }
                DeferredOp::None
            }
            Action::LastImage => {
                let last = self.folder_index.items.len().saturating_sub(1);
                if let Some(p) = self.folder_index.jump_to(last) {
                    self.last_nav_dir = -1;
                    return DeferredOp::SetTitle(self.open_path(p, false));
                }
                DeferredOp::None
            }
            Action::StepBackBatch => {
                if let Some(p) = self.folder_index.step(-10, self.config.gallery_overflow) {
                    self.last_nav_dir = -1;
                    return DeferredOp::SetTitle(self.open_path(p, false));
                }
                DeferredOp::None
            }
            Action::StepForwardBatch => {
                if let Some(p) = self.folder_index.step(10, self.config.gallery_overflow) {
                    self.last_nav_dir = 1;
                    return DeferredOp::SetTitle(self.open_path(p, false));
                }
                DeferredOp::None
            }
            Action::ZoomIn => {
                let vp = self.viewport_px();
                let (cx, cy) = vp.center();
                self.camera.zoom_at_cursor(cx, cy, 1.25, vp);
                self.schedule_hq_settle();
                self.invalidate();
                DeferredOp::SetTitle(self.format_current_title())
            }
            Action::ZoomOut => {
                let vp = self.viewport_px();
                let (cx, cy) = vp.center();
                self.camera.zoom_at_cursor(cx, cy, 0.8, vp);
                self.schedule_hq_settle();
                self.invalidate();
                DeferredOp::SetTitle(self.format_current_title())
            }
            Action::ToggleFullscreen => {
                let enter = !self.fullscreen;
                self.fullscreen = enter;
                if enter {
                    self.fullscreen_gallery_override = false;
                }
                self.refit_if_needed();
                self.invalidate();
                DeferredOp::SetFullscreen {
                    enter,
                    title: self.format_current_title(),
                }
            }
            Action::ToggleAlwaysOnTop => {
                self.always_on_top = !self.always_on_top;
                self.show_toast(if self.always_on_top {
                    "Always on Top: On"
                } else {
                    "Always on Top: Off"
                });
                DeferredOp::SetTopmost {
                    topmost: self.always_on_top,
                    title: self.format_current_title(),
                }
            }
            Action::ToggleInfoHud => {
                self.info_hud_visible = !self.info_hud_visible;
                if self.info_hud_visible {
                    self.ensure_histogram_if_hud_open();
                } else {
                    self.cached_histogram = None;
                }
                self.invalidate();
                DeferredOp::None
            }
            Action::ToggleSlideshow => {
                self.slideshow_active = !self.slideshow_active;
                self.slideshow_paused = false;
                if self.slideshow_active {
                    let ms = self.config.slideshow_interval_ms.max(500);
                    unsafe {
                        let _ = SetTimer(Some(self.hwnd), TIMER_SLIDESHOW, ms, None);
                    }
                    self.show_toast(format!("Slideshow started ({:.1}s)", f64::from(ms) / 1000.0));
                } else {
                    unsafe {
                        let _ = KillTimer(Some(self.hwnd), TIMER_SLIDESHOW);
                    }
                    self.show_toast("Slideshow stopped");
                }
                DeferredOp::None
            }
            Action::TogglePlayPause => {
                if let Some(ref anim) = self.active_anim {
                    self.anim_paused = !self.anim_paused;
                    if self.anim_paused {
                        unsafe {
                            let _ = KillTimer(Some(self.hwnd), TIMER_ANIM_FRAME);
                        }
                        self.show_toast("Animation paused");
                    } else {
                        let delay = anim
                            .frames
                            .get(self.anim_frame_idx)
                            .map_or(100, |f| f.delay_ms);
                        unsafe {
                            let _ = SetTimer(Some(self.hwnd), TIMER_ANIM_FRAME, delay, None);
                        }
                        self.show_toast("Animation playing");
                    }
                    DeferredOp::None
                } else if self.slideshow_active {
                    self.slideshow_paused = !self.slideshow_paused;
                    if self.slideshow_paused {
                        unsafe {
                            let _ = KillTimer(Some(self.hwnd), TIMER_SLIDESHOW);
                        }
                        self.show_toast("Slideshow paused");
                    } else {
                        let ms = self.config.slideshow_interval_ms.max(500);
                        unsafe {
                            let _ = SetTimer(Some(self.hwnd), TIMER_SLIDESHOW, ms, None);
                        }
                        self.show_toast("Slideshow resumed");
                    }
                    DeferredOp::None
                } else {
                    self.handle_action(Action::NextImage)
                }
            }
            Action::ToggleToolbar => {
                self.config.toolbar_visible = !self.config.toolbar_visible;
                if !self.config.toolbar_visible {
                    self.filter_menu.open = false;
                }
                self.save_config();
                self.refit_if_needed();
                self.invalidate();
                DeferredOp::SetTitle(self.format_current_title())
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
                    self.invalidate();
                }
                DeferredOp::SetTitle(self.format_current_title())
            }
            Action::ToggleFilterMenu => {
                self.filter_menu.open = !self.filter_menu.open;
                self.filter_menu.hovered_hit = None;
                if self.filter_menu.open {
                    self.search_bar.focused = false;
                    self.search_bar.select_all = false;
                    self.prefetch_missing_folder_metadata();
                }
                self.invalidate();
                DeferredOp::None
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
                DeferredOp::SetTitle(self.format_current_title())
            }
            Action::CopyImage => {
                if let Some((w, h, bgra)) = self.renderer.read_current_image_bgra() {
                    let has_alpha = self.current_meta.as_ref().is_some_and(|m| m.has_alpha);
                    if copy_image_to_clipboard(
                        self.hwnd,
                        w,
                        h,
                        &bgra,
                        has_alpha,
                        self.combined_transform(),
                    ) {
                        self.show_toast("Copied image to clipboard");
                    } else {
                        self.show_toast("Failed to copy image to clipboard");
                    }
                }
                DeferredOp::None
            }
            Action::CopyPath => {
                if let Some(ref p) = self.current_path {
                    if copy_path_to_clipboard(self.hwnd, p) {
                        self.show_toast("Copied file path to clipboard");
                    }
                }
                DeferredOp::None
            }
            Action::DeleteToRecycleBin => {
                let Some(path) = self.current_path.clone() else {
                    return DeferredOp::None;
                };
                let sidecar = find_sidecar_if_exists(&path);
                DeferredOp::RecycleCurrent { path, sidecar }
            }
            Action::FileProperties => {
                let Some(path) = self.current_path.clone() else {
                    return DeferredOp::None;
                };
                DeferredOp::ShowFileProperties(path)
            }
            Action::ToggleRawDemosaic => {
                let Some(path) = self.current_path.clone() else {
                    return DeferredOp::None;
                };
                if !is_raw_extension(&path) {
                    self.show_toast("Direct RAW demosaic only applies to camera RAW files");
                    return DeferredOp::None;
                }
                if self.raw_demosaic_toggled.contains(&path) {
                    self.raw_demosaic_toggled.remove(&path);
                } else {
                    self.raw_demosaic_toggled.insert(path.clone());
                }
                let title = self.open_path(path, true);
                DeferredOp::SetTitle(title)
            }
            Action::ZoomFit => {
                if let Some((ew, eh)) = self.effective_texture_size() {
                    let vp = self.viewport_px();
                    self.camera.fit_to_viewport(ew, eh, vp);
                    self.interactive_motion = false;
                    self.invalidate();
                    return DeferredOp::SetTitle(self.format_current_title());
                }
                DeferredOp::None
            }
            Action::Zoom100 => {
                self.camera.set_100_percent();
                self.interactive_motion = false;
                self.invalidate();
                DeferredOp::SetTitle(self.format_current_title())
            }
            Action::RotateCcw => self
                .mutate_user_transform(|t| t.rotate_ccw())
                .map_or(DeferredOp::None, DeferredOp::SetTitle),
            Action::RotateCw => self
                .mutate_user_transform(|t| t.rotate_cw())
                .map_or(DeferredOp::None, DeferredOp::SetTitle),
            Action::FlipHorizontal => self
                .mutate_user_transform(|t| t.toggle_flip_h())
                .map_or(DeferredOp::None, DeferredOp::SetTitle),
            Action::FlipVertical => self
                .mutate_user_transform(|t| t.toggle_flip_v())
                .map_or(DeferredOp::None, DeferredOp::SetTitle),
            Action::ToggleGallery => {
                if self.fullscreen {
                    self.fullscreen_gallery_override = !self.fullscreen_gallery_override;
                } else {
                    self.config.gallery_visible = !self.config.gallery_visible;
                    self.save_config();
                }
                self.refit_if_needed();
                self.sync_gallery_to_active();
                self.invalidate();
                DeferredOp::SetTitle(self.format_current_title())
            }
            Action::ToggleCheckerboard => {
                self.config.checkerboard_transparency = !self.config.checkerboard_transparency;
                self.save_config();
                self.invalidate();
                DeferredOp::None
            }
            Action::OpenSettings => {
                let opening = !self.settings.open;
                self.settings.open = opening;
                self.settings.capturing_action = None;
                self.settings.titlebar_drag = None;
                self.settings.scroll_y_dip = 0.0;
                let had_capture = self.dragging || self.gallery_drag.is_some();
                if opening {
                    self.dragging = false;
                    self.gallery_drag = None;
                    self.gallery_state.scrollbar_dragging = false;
                    self.hovered_toolbar = None;
                    self.gallery_state.hovered_index = None;
                    self.gallery_state.scrollbar_hovered = false;
                }
                self.clear_tooltip();
                self.invalidate();
                if opening && had_capture {
                    DeferredOp::ReleaseMouse
                } else {
                    DeferredOp::None
                }
            }
            Action::OpenFile => DeferredOp::OpenFileDialog,
            Action::CloseWindow => DeferredOp::DestroyWindow,
            Action::RevealInExplorer => {
                let Some(path) = self.current_path.clone() else {
                    return DeferredOp::None;
                };
                DeferredOp::RevealInExplorer {
                    path,
                    pref: self.config.file_manager,
                    rustyfiles_path: self.config.rustyfiles_path.clone(),
                }
            }
            Action::Rate1 => self.apply_metadata_edit(|mut m| {
                m.rating = if m.rating == 1 { 0 } else { 1 };
                m
            }),
            Action::Rate2 => self.apply_metadata_edit(|mut m| {
                m.rating = if m.rating == 2 { 0 } else { 2 };
                m
            }),
            Action::Rate3 => self.apply_metadata_edit(|mut m| {
                m.rating = if m.rating == 3 { 0 } else { 3 };
                m
            }),
            Action::Rate4 => self.apply_metadata_edit(|mut m| {
                m.rating = if m.rating == 4 { 0 } else { 4 };
                m
            }),
            Action::Rate5 => self.apply_metadata_edit(|mut m| {
                m.rating = if m.rating == 5 { 0 } else { 5 };
                m
            }),
            Action::ClearRating => self.apply_metadata_edit(|mut m| {
                m.rating = 0;
                m
            }),
            Action::ToggleAccept => self.apply_metadata_edit(|mut m| {
                m.pick_label = if m.pick_label == PICK_ACCEPTED {
                    PICK_NONE
                } else {
                    PICK_ACCEPTED
                };
                m
            }),
            Action::ToggleReject => self.apply_metadata_edit(|mut m| {
                m.pick_label = if m.pick_label == PICK_REJECTED {
                    PICK_NONE
                } else {
                    PICK_REJECTED
                };
                m
            }),
            Action::UndoMetadata => self.undo_current_metadata(),
        }
    }
}

fn set_window_title(hwnd: HWND, title: &str) {
    let wide: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let _ = SetWindowTextW(hwnd, PCWSTR(wide.as_ptr()));
    }
}

pub fn run(config: AppConfig, early_decode: Option<EarlyDecodeHandle>) -> windows::core::Result<()> {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }

    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class_name = w!("ImgViewMainWindow");
        let app_icon = LoadIconW(Some(instance.into()), PCWSTR(1 as *const u16)).unwrap_or_default();
        let wnd_class = WNDCLASSW {
            style: CS_DBLCLKS,
            lpfnWndProc: Some(wnd_proc),
            hInstance: instance.into(),
            hIcon: app_icon,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: class_name,
            ..Default::default()
        };
        RegisterClassW(&wnd_class);

        let (win_x, win_y, win_w, win_h) = {
            let w = config.window_width.clamp(320, 16_384) as i32;
            let h = config.window_height.clamp(240, 16_384) as i32;
            if let (Some(x), Some(y)) = (config.window_x, config.window_y) {
                let r = RECT {
                    left: x,
                    top: y,
                    right: x.saturating_add(w),
                    bottom: y.saturating_add(h),
                };
                if !MonitorFromRect(&r, MONITOR_DEFAULTTONULL).is_invalid() {
                    (x, y, w, h)
                } else {
                    (CW_USEDEFAULT, CW_USEDEFAULT, 1280, 820)
                }
            } else {
                (CW_USEDEFAULT, CW_USEDEFAULT, w, h)
            }
        };

        let hwnd = CreateWindowExW(
            WS_EX_APPWINDOW,
            class_name,
            w!("imgview"),
            WS_OVERLAPPEDWINDOW,
            win_x,
            win_y,
            win_w,
            win_h,
            None,
            None,
            Some(instance.into()),
            None,
        )?;

        let dark_mode: i32 = 1;
        if DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark_mode as *const i32 as *const _,
            std::mem::size_of::<i32>() as u32,
        )
        .is_err()
        {
            // Fallback attribute ID for Windows 10 1809–1909 (builds 17763–18363).
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWINDOWATTRIBUTE(19),
                &dark_mode as *const i32 as *const _,
                std::mem::size_of::<i32>() as u32,
            );
        }
        DragAcceptFiles(hwnd, true);
        let mouse_rid = [RAWINPUTDEVICE {
            usUsagePage: 0x01,
            usUsage: 0x02,
            dwFlags: RAWINPUTDEVICE_FLAGS(0),
            hwndTarget: hwnd,
        }];
        let _ = RegisterRawInputDevices(&mouse_rid, std::mem::size_of::<RAWINPUTDEVICE>() as u32);
        let touchpad_rid = [RAWINPUTDEVICE {
            usUsagePage: 0x0D,
            usUsage: 0x05,
            dwFlags: RAWINPUTDEVICE_FLAGS(0),
            hwndTarget: hwnd,
        }];
        let _ = RegisterRawInputDevices(&touchpad_rid, std::mem::size_of::<RAWINPUTDEVICE>() as u32);

        let dpi = GetDpiForWindow(hwnd).max(96) as f32;
        let renderer = D2DRenderer::new(hwnd, dpi)?;
        let alive = Arc::new(AtomicBool::new(true));

        let hwnd_raw = hwnd.0 as isize;
        let alive_sched = Arc::clone(&alive);
        let scheduler = DecodeScheduler::new(move |event| {
            post_decode_event(hwnd_raw, &alive_sched, event);
        });
        scheduler.set_generation(1);

        let alive_thumb = Arc::clone(&alive);
        let thumb_scheduler = ThumbnailScheduler::new(recommended_thumb_max_dim(dpi), move || {
            post_thumb_wakeup(hwnd_raw, &alive_thumb);
        });

        let alive_meta = Arc::clone(&alive);
        let meta_worker = MetadataWorker::new(move |event| {
            post_meta_event(hwnd_raw, &alive_meta, event);
        });

        let single_instance_server = if config.single_instance {
            let alive_pipe = Arc::clone(&alive);
            Some(SingleInstanceServer::start(move |path| {
                post_external_open(hwnd_raw, &alive_pipe, path);
            }))
        } else {
            None
        };

        let initial_maximized = config.window_maximized;
        let initial_path = early_decode.as_ref().map(|h| h.path.clone());
        let mut initial_placement = WINDOWPLACEMENT {
            length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
            ..Default::default()
        };
        let _ = GetWindowPlacement(hwnd, &mut initial_placement);
        let initial_style = GetWindowLongPtrW(hwnd, GWL_STYLE);
        let mut state = WindowState {
            hwnd,
            alive: Arc::clone(&alive),
            renderer,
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
            current_path: initial_path.clone(),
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
            loading_initial: early_decode.is_some(),
            status_hint: None,
            hovered_toolbar: None,
            gallery_state: GalleryState::default(),
            gallery_drag: None,
            last_synced_gallery_index: None,
            filter_menu: FilterMenuState::default(),
            search_bar: SearchBarState::default(),
            settings: SettingsState::default(),
            info_hud_visible: false,
            cached_histogram: None,
            fullscreen: false,
            fullscreen_gallery_override: false,
            saved_placement: initial_placement,
            saved_style: initial_style,
            always_on_top: false,
            slideshow_active: false,
            slideshow_paused: false,
            active_anim: None,
            anim_frame_idx: 0,
            anim_paused: false,
            folder_scan_gen: 0,
            folder_scan_in_flight: false,
            folder_scan_pending: false,
            was_minimized: false,
            mouse_tracking: false,
            last_syskey_handled: false,
            toast: None,
            pending_tooltip: None,
            active_tooltip: None,
            dragging: false,
            interactive_motion: false,
            trackpad_detector: TrackpadScrollDetector::default(),
            last_mouse_px: (0, 0),
            last_titlebar_update: Instant::now(),
            titlebar_dirty: false,
            dpi,
        };

        if let Some(ref p) = initial_path {
            state.ensure_folder_loaded(p);
            state.request_metadata_if_needed(p);
        }

        let mut initial_title = state.format_current_title();
        if let Some(early) = early_decode {
            let ready = {
                let mut guard = early.state.lock().unwrap();
                std::mem::replace(
                    &mut *guard,
                    EarlyDelivery::Bound {
                        hwnd_raw,
                        alive: Arc::clone(&alive),
                        generation: state.decode_generation,
                    },
                )
            };
            let key = CacheKey::new(early.path, DecodeMode::FastPreview);
            match ready {
                EarlyDelivery::Finished(result) => {
                    initial_title = state.finish_target_decoded(key, result, None);
                }
                EarlyDelivery::Progressive(prvw) => {
                    initial_title = state.finish_progressive_preview(key, prvw, None);
                }
                _ => {}
            }
        }

        let cell_ptr = Rc::into_raw(Rc::new(RefCell::new(state)));
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, cell_ptr as isize);
        set_window_title(hwnd, &initial_title);

        let _ = ShowWindow(
            hwnd,
            if initial_maximized {
                SW_SHOWMAXIMIZED
            } else {
                SW_SHOW
            },
        );

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        let remaining = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<WindowState>;
        if !remaining.is_null() {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            drop(Rc::from_raw(remaining));
        }
        CoUninitialize();
    }

    Ok(())
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<WindowState>;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }

    if msg == WM_NCDESTROY {
        let owned_rc = unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            Rc::from_raw(ptr)
        };
        if let Ok(state) = owned_rc.try_borrow() {
            state.alive.store(false, Ordering::Release);
        }
        drop(owned_rc);
        return LRESULT(0);
    }

    // Hold a strong `Rc` clone for the duration of `wnd_proc` + `execute_deferred` so even if
    // `WM_NCDESTROY` arrives inside a modal Win32 loop, `cell` remains valid (zero UAF UB!).
    let cell: Rc<RefCell<WindowState>> = unsafe {
        Rc::increment_strong_count(ptr);
        Rc::from_raw(ptr)
    };

    if msg == WM_ERASEBKGND {
        return LRESULT(1);
    }

    let Ok(mut state) = cell.try_borrow_mut() else {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    };

    let (handled, deferred) = match msg {
        WM_SIZE => {
            if wparam.0 == SIZE_MINIMIZED as usize {
                state.was_minimized = true;
                unsafe {
                    let _ = KillTimer(Some(hwnd), TIMER_ANIM_FRAME);
                }
                state.ram_cache.clear();
                state.renderer.trim_for_minimize();
                (Some(LRESULT(0)), DeferredOp::None)
            } else {
                let restored_from_min = std::mem::take(&mut state.was_minimized);
                let w = (lparam.0 & 0xFFFF) as u32;
                let h = ((lparam.0 >> 16) & 0xFFFF) as u32;
                let mut op = DeferredOp::None;
                if w > 0 && h > 0 {
                    if let Err(err) = state.renderer.resize(w, h)
                        && is_device_lost_error(&err)
                        && state.renderer.recreate_device().is_ok()
                    {
                        if let Some(path) = state.current_path.clone() {
                            let _ = state.open_path(path, true);
                        }
                        state.request_visible_thumbnails();
                    }
                    let (client_w_dip, client_h_dip) = state.renderer.client_size_dip();
                    let item_count = state.folder_index.items.len();
                    state.gallery_state.clamp_scroll(item_count, client_w_dip);
                    if state.settings.open {
                        let layout = compute_settings_layout(
                            client_w_dip,
                            client_h_dip,
                            &state.settings,
                            &state.config,
                        );
                        state.settings.scroll_y_dip =
                            state.settings.scroll_y_dip.clamp(0.0, layout.max_scroll);
                    }
                    if state.camera.fit_mode
                        && let Some((ew, eh)) = state.effective_texture_size()
                    {
                        let vp = state.viewport_px();
                        state.camera.fit_to_viewport(ew, eh, vp);
                        op = DeferredOp::SetTitle(state.format_current_title());
                    }
                    if restored_from_min {
                        if let Some(ref anim) = state.active_anim
                            && !state.anim_paused
                        {
                            let delay = anim
                                .frames
                                .get(state.anim_frame_idx)
                                .map_or(100, |f| f.delay_ms);
                            unsafe {
                                let _ = SetTimer(Some(hwnd), TIMER_ANIM_FRAME, delay, None);
                            }
                        }
                        if state
                            .current_meta
                            .as_ref()
                            .is_some_and(|m| m.is_progressive_preview)
                            && let Some(key) = state.current_cache_key()
                        {
                            state
                                .scheduler
                                .request_target_full(key, state.decode_generation);
                        }
                        state.schedule_neighbor_prefetch(false, false);
                    }
                    state.request_visible_thumbnails();
                    state.render_now();
                    // Validate client rect so Windows doesn't immediately dispatch a redundant WM_PAINT.
                    unsafe {
                        let _ = ValidateRect(Some(hwnd), None);
                    }
                }
                (Some(LRESULT(0)), op)
            }
        }
        WM_DPICHANGED => {
            let new_dpi = ((wparam.0 & 0xFFFF) as f32).max(96.0);
            let old_thumb_dim = state.thumb_scheduler.max_dim();
            let new_thumb_dim = recommended_thumb_max_dim(new_dpi);
            state.dpi = new_dpi;
            state.renderer.set_dpi(new_dpi);
            state.thumb_scheduler.set_max_dim(new_thumb_dim);
            if new_thumb_dim > old_thumb_dim {
                state.renderer.clear_thumbnails();
                state.request_visible_thumbnails();
            }
            if state.settings.open {
                let (cw, ch) = state.renderer.client_size_dip();
                let layout = compute_settings_layout(cw, ch, &state.settings, &state.config);
                state.settings.scroll_y_dip =
                    state.settings.scroll_y_dip.clamp(0.0, layout.max_scroll);
            }
            let suggested = unsafe { *(lparam.0 as *const RECT) };
            let title = if state.camera.fit_mode
                && let Some((ew, eh)) = state.effective_texture_size()
            {
                let vp = state.viewport_px();
                state.camera.fit_to_viewport(ew, eh, vp);
                Some(state.format_current_title())
            } else {
                None
            };
            state.invalidate();
            (
                Some(LRESULT(0)),
                DeferredOp::ApplyDpiRect {
                    rect: suggested,
                    title,
                },
            )
        }
        WM_APP_DECODE_EVENT => {
            let event = unsafe { *Box::from_raw(lparam.0 as *mut DecodeEvent) };
            let op = state
                .handle_decode_event(event)
                .map_or(DeferredOp::None, DeferredOp::SetTitle);
            (Some(LRESULT(0)), op)
        }
        WM_APP_THUMB_READY => {
            let batch = state.thumb_scheduler.drain_ready();
            if !batch.is_empty() {
                let mut any_visible_updated = false;
                let visible = if state.is_gallery_shown() {
                    let (client_w_dip, client_h_dip) = state.renderer.client_size_dip();
                    state.gallery_state.visible_items(
                        state.folder_index.items.len(),
                        client_w_dip,
                        client_h_dip,
                    )
                } else {
                    Vec::new()
                };
                for thumb in &batch {
                    if state.renderer.upload_thumbnail(thumb).is_ok()
                        && visible.iter().any(|it| {
                            state
                                .folder_index
                                .items
                                .get(it.index)
                                .is_some_and(|p| p == &thumb.path)
                        })
                    {
                        any_visible_updated = true;
                    }
                }
                if any_visible_updated {
                    state.invalidate();
                }
            }
            (Some(LRESULT(0)), DeferredOp::None)
        }
        WM_APP_META_EVENT => {
            let event = unsafe { *Box::from_raw(lparam.0 as *mut MetadataEvent) };
            let op = match event {
                MetadataEvent::Read { path, meta } => {
                    // Only populate if the user hasn't already optimistically edited this image.
                    let inserted = !state.rating_cache.contains_key(&path);
                    state.rating_cache.entry(path.clone()).or_insert(meta);
                    let mut changed = false;
                    if state.folder_index.filter.needs_metadata() && inserted {
                        // Coalesce rapid MetadataEvent::Read bursts into a 50ms filter rebuild (avoids O(N^2)).
                        unsafe {
                            let _ = SetTimer(Some(hwnd), TIMER_FILTER_REBUILD, 50, None);
                        }
                    }
                    if inserted && (meta.rating > 0 || meta.pick_label != 0) && state.is_gallery_shown()
                    {
                        changed = true;
                    }
                    if changed {
                        state.invalidate();
                    }
                    if state.current_path.as_ref() == Some(&path) {
                        DeferredOp::SetTitle(state.format_current_title())
                    } else {
                        DeferredOp::None
                    }
                }
                MetadataEvent::Written { outcome } => {
                    match outcome {
                        Ok(WriteOutcome::SkippedSidecarsDisabled) => {
                            state.show_toast(
                                "Cannot embed metadata in this format — enable XMP sidecars in Settings",
                            );
                        }
                        Err(err) => {
                            state.show_toast(format!("Metadata save failed: {err}"));
                        }
                        Ok(WriteOutcome::WrittenEmbedded | WriteOutcome::WrittenSidecar(_)) => {}
                    }
                    DeferredOp::None
                }
            };
            (Some(LRESULT(0)), op)
        }
        WM_APP_ANIM_READY => {
            let msg_anim = unsafe { *Box::from_raw(lparam.0 as *mut AnimReadyMsg) };
            if msg_anim.generation == state.decode_generation
                && state.current_path.as_ref() == Some(&msg_anim.anim.path)
                && msg_anim.anim.frames.len() > 1
            {
                let first_delay = msg_anim.anim.frames[0].delay_ms;
                state.active_anim = Some(msg_anim.anim);
                state.anim_frame_idx = 0;
                state.anim_paused = false;
                unsafe {
                    let _ = SetTimer(Some(hwnd), TIMER_ANIM_FRAME, first_delay, None);
                }
                if state.info_hud_visible {
                    state.invalidate();
                }
            }
            (Some(LRESULT(0)), DeferredOp::None)
        }
        WM_APP_OPEN_EXTERNAL => {
            let ext_path = unsafe { *Box::from_raw(lparam.0 as *mut Option<PathBuf>) };
            unsafe {
                if IsIconic(hwnd).as_bool() {
                    let _ = ShowWindow(hwnd, SW_RESTORE);
                }
                let _ = SetForegroundWindow(hwnd);
            }
            let op = if let Some(path) = ext_path {
                let target = if path.is_dir() {
                    scan_folder_natural(&path).into_iter().next().unwrap_or(path)
                } else {
                    path
                };
                let title = state.open_path(target, false);
                DeferredOp::SetTitle(title)
            } else {
                DeferredOp::None
            };
            (Some(LRESULT(0)), op)
        }
        WM_APP_FOLDER_SCANNED => {
            let scan = unsafe { Box::from_raw(lparam.0 as *mut FolderScanMsg) };
            state.folder_scan_in_flight = false;
            if state.folder_scan_pending {
                state.folder_scan_pending = false;
                if let Some(folder) = state.folder_index.folder.clone() {
                    state.folder_scan_gen = state.folder_scan_gen.wrapping_add(1);
                    state.folder_scan_in_flight = true;
                    spawn_folder_scan(
                        state.hwnd,
                        Arc::clone(&state.alive),
                        folder,
                        state.folder_scan_gen,
                    );
                }
            }
            let op = if scan.scan_gen == state.folder_scan_gen
                && state.folder_index.folder.as_ref() == Some(&scan.folder)
            {
                let active = state.current_path.clone();
                let was_gallery_shown = state.is_gallery_shown();
                let s = &mut *state;
                let filter = s.folder_index.filter;
                s.folder_index.set_items_with_filter(
                    scan.folder,
                    scan.items,
                    filter,
                    &s.rating_cache,
                    active.as_deref(),
                );
                // Normalize `current_path` to the exact casing returned by `scan_folder_natural`
                // so `rating_cache`, `thumb_cache`, `vram_cache`, and `user_transforms` keys match.
                if let Some(idx) = state.folder_index.current_index
                    && let Some(canon_path) = state.folder_index.items.get(idx).cloned()
                    && let Some(old_path) = state.current_path.as_ref()
                    && old_path != &canon_path
                {
                    let old_path = old_path.clone();
                    if let Some(r) = state.rating_cache.remove(&old_path) {
                        state.rating_cache.entry(canon_path.clone()).or_insert(r);
                    }
                    if let Some(u) = state.undo_stacks.remove(&old_path) {
                        state.undo_stacks.entry(canon_path.clone()).or_insert(u);
                    }
                    if let Some(t) = state.user_transforms.remove(&old_path) {
                        state.user_transforms.entry(canon_path.clone()).or_insert(t);
                    }
                    if state.raw_demosaic_toggled.remove(&old_path) {
                        state.raw_demosaic_toggled.insert(canon_path.clone());
                    }
                    state.current_path = Some(canon_path);
                } else if let Some(ref p) = active
                    && state.folder_index.all_items.iter().all(|item| item != p)
                    && !p.exists()
                {
                    state.ram_cache.remove_path(p);
                    state.renderer.evict_path(p);
                }
                if was_gallery_shown != state.is_gallery_shown() {
                    state.refit_if_needed();
                }
                state.sync_gallery_to_active();
                state.schedule_neighbor_prefetch(false, false);
                state.invalidate();
                DeferredOp::SetTitle(state.format_current_title())
            } else {
                DeferredOp::None
            };
            (Some(LRESULT(0)), op)
        }
        WM_APP_FOLDER_DIRTY => {
            if state.folder_scan_in_flight {
                state.folder_scan_pending = true;
            } else if let Some(folder) = state.folder_index.folder.clone() {
                state.folder_scan_gen = state.folder_scan_gen.wrapping_add(1);
                state.folder_scan_in_flight = true;
                spawn_folder_scan(
                    state.hwnd,
                    Arc::clone(&state.alive),
                    folder,
                    state.folder_scan_gen,
                );
            }
            (Some(LRESULT(0)), DeferredOp::None)
        }
        WM_PAINT => {
            state.render_now();
            unsafe {
                let _ = ValidateRect(Some(hwnd), None);
            }
            (Some(LRESULT(0)), DeferredOp::None)
        }
        WM_TIMER => {
            if wparam.0 == TIMER_SETTLE_HQ {
                unsafe {
                    let _ = KillTimer(Some(hwnd), TIMER_SETTLE_HQ);
                }
                state.interactive_motion = false;
                state.invalidate();
                let op = if state.titlebar_dirty {
                    state.titlebar_dirty = false;
                    state.last_titlebar_update = Instant::now();
                    DeferredOp::SetTitle(state.format_current_title())
                } else {
                    DeferredOp::None
                };
                (Some(LRESULT(0)), op)
            } else if wparam.0 == TIMER_TOAST_EXPIRE {
                unsafe {
                    let _ = KillTimer(Some(hwnd), TIMER_TOAST_EXPIRE);
                }
                if state.toast.as_ref().is_some_and(|t| !t.is_active()) {
                    state.toast = None;
                }
                state.invalidate();
                (Some(LRESULT(0)), DeferredOp::None)
            } else if wparam.0 == TIMER_TOOLTIP_SHOW {
                unsafe {
                    let _ = KillTimer(Some(hwnd), TIMER_TOOLTIP_SHOW);
                }
                state.active_tooltip = state.pending_tooltip.clone();
                if state.active_tooltip.is_some() {
                    state.invalidate();
                }
                (Some(LRESULT(0)), DeferredOp::None)
            } else if wparam.0 == TIMER_ANIM_FRAME {
                if !state.anim_paused && !unsafe { IsIconic(hwnd).as_bool() } {
                    let s = &mut *state;
                    let next_info = if let Some(ref anim) = s.active_anim
                        && !anim.frames.is_empty()
                    {
                        let next_idx = (s.anim_frame_idx + 1) % anim.frames.len();
                        let frame = &anim.frames[next_idx];
                        let uploaded = s
                            .renderer
                            .upload_ephemeral_frame(
                                anim.width,
                                anim.height,
                                &frame.bgra,
                                frame.has_alpha,
                            )
                            .is_ok();
                        Some((next_idx, frame.delay_ms, uploaded, frame.has_alpha))
                    } else {
                        None
                    };
                    if let Some((next_idx, delay_ms, uploaded, has_alpha)) = next_info {
                        state.anim_frame_idx = next_idx;
                        if let Some(ref mut meta) = state.current_meta {
                            meta.has_alpha = has_alpha;
                        }
                        unsafe {
                            let _ = SetTimer(Some(hwnd), TIMER_ANIM_FRAME, delay_ms, None);
                        }
                        if uploaded {
                            state.invalidate();
                        }
                    }
                }
                (Some(LRESULT(0)), DeferredOp::None)
            } else if wparam.0 == TIMER_SLIDESHOW {
                if state.slideshow_active
                    && !state.slideshow_paused
                    && !state.settings.open
                    && state.folder_index.items.len() > 1
                    && !unsafe { IsIconic(hwnd).as_bool() }
                {
                    if let Some(next_path) = state.folder_index.step(1, true) {
                        state.last_nav_dir = 1;
                        let title = state.open_path(next_path, false);
                        (Some(LRESULT(0)), DeferredOp::SetTitle(title))
                    } else {
                        (Some(LRESULT(0)), DeferredOp::None)
                    }
                } else {
                    (Some(LRESULT(0)), DeferredOp::None)
                }
            } else if wparam.0 == TIMER_FILTER_REBUILD {
                unsafe {
                    let _ = KillTimer(Some(hwnd), TIMER_FILTER_REBUILD);
                }
                if state.folder_index.filter.needs_metadata() {
                    state.rebuild_gallery_filter_and_search();
                    (
                        Some(LRESULT(0)),
                        DeferredOp::SetTitle(state.format_current_title()),
                    )
                } else {
                    (Some(LRESULT(0)), DeferredOp::None)
                }
            } else if wparam.0 == TIMER_PREFETCH_PROMOTE {
                unsafe {
                    let _ = KillTimer(Some(hwnd), TIMER_PREFETCH_PROMOTE);
                }
                if !unsafe { IsIconic(hwnd).as_bool() } {
                    // If rapid scrubbing landed on a compact 1620×1080 CR3 PRVW, upgrade it to
                    // full 6960×4640 now that the user paused!
                    if state
                        .current_meta
                        .as_ref()
                        .is_some_and(|m| m.is_progressive_preview)
                        && let Some(key) = state.current_cache_key()
                    {
                        state
                            .scheduler
                            .request_target_full(key, state.decode_generation);
                    }
                    state.schedule_neighbor_prefetch(true, false);
                    if state.renderer.needs_gpu_trim() {
                        state.renderer.trim_gpu_memory();
                    }
                }
                (Some(LRESULT(0)), DeferredOp::None)
            } else {
                (None, DeferredOp::None)
            }
        }
        WM_LBUTTONDOWN => {
            state.clear_tooltip();
            let pt = signed_point(lparam);
            let (x_dip, y_dip) = state.px_to_dip(pt.0, pt.1);
            let (client_w_dip, client_h_dip) = state.renderer.client_size_dip();

            if state.settings.open {
                let op = state.handle_settings_click(x_dip, y_dip);
                (Some(LRESULT(0)), op)
            } else if state.filter_menu.open {
                let toolbar = state.toolbar_layout();
                let fm_layout = compute_filter_menu_layout(
                    &toolbar,
                    client_w_dip,
                    client_h_dip,
                    state.is_toolbar_shown(),
                );
                if let Some(hit) = hit_test_filter_menu(&fm_layout, x_dip, y_dip) {
                    match hit {
                        FilterMenuHit::Toggle(opt) => {
                            state.folder_index.filter.toggle(opt);
                            state.rebuild_gallery_filter_and_search();
                        }
                        FilterMenuHit::ClearAll => {
                            state.folder_index.filter.clear();
                            state.rebuild_gallery_filter_and_search();
                        }
                    }
                    (
                        Some(LRESULT(0)),
                        DeferredOp::SetTitle(state.format_current_title()),
                    )
                } else if fm_layout.card_rect.contains(x_dip, y_dip) {
                    (Some(LRESULT(0)), DeferredOp::None)
                } else {
                    state.filter_menu.open = false;
                    state.filter_menu.hovered_hit = None;
                    state.invalidate();
                    (Some(LRESULT(0)), DeferredOp::None)
                }
            } else if state.search_bar.open
                && compute_search_bar_layout(client_w_dip, client_h_dip, state.is_gallery_shown())
                    .bar_rect
                    .contains(x_dip, y_dip)
            {
                let sb_layout = compute_search_bar_layout(
                    client_w_dip,
                    client_h_dip,
                    state.is_gallery_shown(),
                );
                if sb_layout.close_rect.contains(x_dip, y_dip) {
                    state.search_bar.close_and_clear();
                    state.folder_index.search_query.clear();
                    state.rebuild_gallery_filter_and_search();
                    (
                        Some(LRESULT(0)),
                        DeferredOp::SetTitle(state.format_current_title()),
                    )
                } else {
                    state.search_bar.focused = true;
                    state.search_bar.select_all = false;
                    state.search_bar.cursor = state.search_bar.query.chars().count();
                    state.invalidate();
                    (Some(LRESULT(0)), DeferredOp::None)
                }
            } else if state.is_toolbar_shown() && y_dip < TOOLBAR_HEIGHT_DIP {
                if state.search_bar.focused {
                    state.search_bar.focused = false;
                    state.search_bar.select_all = false;
                }
                let layout = state.toolbar_layout();
                if let Some(btn) = layout
                    .buttons
                    .iter()
                    .find(|b| b.enabled && b.rect.contains(x_dip, y_dip))
                {
                    let op = state.handle_toolbar_click(btn.icon, btn.rect.right);
                    (Some(LRESULT(0)), op)
                } else {
                    (Some(LRESULT(0)), DeferredOp::None)
                }
            } else if state.is_gallery_shown() && y_dip >= client_h_dip - GALLERY_HEIGHT_DIP {
                if state.search_bar.focused {
                    state.search_bar.focused = false;
                    state.search_bar.select_all = false;
                }
                let count = state.folder_index.items.len();
                if y_dip >= client_h_dip - 12.0
                    && let Some((track, thumb)) =
                        state
                            .gallery_state
                            .scrollbar_rects(count, client_w_dip, client_h_dip)
                {
                    let grab_offset = if x_dip >= thumb.left && x_dip <= thumb.right {
                        x_dip - thumb.left
                    } else {
                        let off = thumb.width() * 0.5;
                        state.gallery_state.scroll_from_thumb_x(
                            x_dip - off,
                            track,
                            thumb.width(),
                            count,
                            client_w_dip,
                        );
                        state.request_visible_thumbnails();
                        state.invalidate();
                        off
                    };
                    state.gallery_state.scrollbar_dragging = true;
                    state.gallery_drag = Some(GalleryDragState::Scrollbar {
                        grab_offset_dip: grab_offset,
                    });
                    (Some(LRESULT(0)), DeferredOp::CaptureMouse)
                } else {
                    let clicked_idx = state
                        .gallery_state
                        .hit_test(x_dip, y_dip, count, client_w_dip, client_h_dip);
                    state.gallery_drag = Some(GalleryDragState::Strip {
                        start_x_dip: x_dip,
                        start_scroll_x: state.gallery_state.scroll_x_dip,
                        clicked_idx,
                        moved: false,
                    });
                    (Some(LRESULT(0)), DeferredOp::CaptureMouse)
                }
            } else {
                if state.search_bar.focused {
                    state.search_bar.focused = false;
                    state.search_bar.select_all = false;
                    state.invalidate();
                }
                state.dragging = true;
                state.interactive_motion = true;
                state.last_mouse_px = pt;
                (Some(LRESULT(0)), DeferredOp::CaptureMouse)
            }
        }
        WM_LBUTTONDBLCLK => {
            state.clear_tooltip();
            let pt = signed_point(lparam);
            let (x_dip, y_dip) = state.px_to_dip(pt.0, pt.1);
            let (client_w_dip, client_h_dip) = state.renderer.client_size_dip();
            let in_toolbar = state.is_toolbar_shown() && y_dip < TOOLBAR_HEIGHT_DIP;
            let in_gallery = state.is_gallery_shown() && y_dip >= client_h_dip - GALLERY_HEIGHT_DIP;
            if state.settings.open {
                let op = state.handle_settings_click(x_dip, y_dip);
                (Some(LRESULT(0)), op)
            } else if in_toolbar {
                let layout = state.toolbar_layout();
                if let Some(btn) = layout
                    .buttons
                    .iter()
                    .find(|b| b.enabled && b.rect.contains(x_dip, y_dip))
                {
                    let op = state.handle_toolbar_click(btn.icon, btn.rect.right);
                    (Some(LRESULT(0)), op)
                } else {
                    (Some(LRESULT(0)), DeferredOp::None)
                }
            } else if in_gallery {
                let count = state.folder_index.items.len();
                let clicked_idx = state
                    .gallery_state
                    .hit_test(x_dip, y_dip, count, client_w_dip, client_h_dip);
                if let Some(idx) = clicked_idx
                    && let Some(path) = state.folder_index.items.get(idx).cloned()
                {
                    if let Some(prev) = state.folder_index.current_index {
                        state.last_nav_dir = if idx < prev { -1 } else { 1 };
                    }
                    (Some(LRESULT(0)), DeferredOp::SetTitle(state.open_path(path, false)))
                } else {
                    (Some(LRESULT(0)), DeferredOp::None)
                }
            } else {
                let op = match state.config.double_click_action {
                    DoubleClickAction::ToggleFullscreen => {
                        state.handle_action(Action::ToggleFullscreen)
                    }
                    DoubleClickAction::ToggleZoomFit100 => {
                        if state.camera.fit_mode {
                            let vp = state.viewport_px();
                            let factor = (1.0 / state.camera.zoom.max(1e-4)).clamp(1e-4, 1e4);
                            state.camera.zoom_at_cursor(
                                f64::from(pt.0),
                                f64::from(pt.1),
                                factor,
                                vp,
                            );
                            state.interactive_motion = false;
                            state.invalidate();
                            DeferredOp::SetTitle(state.format_current_title())
                        } else {
                            state.handle_action(Action::ZoomFit)
                        }
                    }
                    DoubleClickAction::None => DeferredOp::None,
                };
                (Some(LRESULT(0)), op)
            }
        }
        WM_INPUT => {
            if state.config.trackpad_pan {
                let hraw = HRAWINPUT(lparam.0 as *mut std::ffi::c_void);
                let mut header = RAWINPUTHEADER::default();
                let mut header_size = std::mem::size_of::<RAWINPUTHEADER>() as u32;
                let got = unsafe {
                    GetRawInputData(
                        hraw,
                        RID_HEADER,
                        Some(&mut header as *mut RAWINPUTHEADER as *mut std::ffi::c_void),
                        &mut header_size,
                        std::mem::size_of::<RAWINPUTHEADER>() as u32,
                    )
                };
                if got != u32::MAX && got as usize >= std::mem::size_of::<RAWINPUTHEADER>() {
                    if header.dwType == RIM_TYPEHID.0 {
                        state.trackpad_detector.on_touchpad_hid(Instant::now());
                    } else if header.dwType == RIM_TYPEMOUSE.0 && !header.hDevice.is_invalid() {
                        let mut raw = RAWINPUT::default();
                        let mut raw_size = std::mem::size_of::<RAWINPUT>() as u32;
                        let read = unsafe {
                            GetRawInputData(
                                hraw,
                                RID_INPUT,
                                Some(&mut raw as *mut RAWINPUT as *mut std::ffi::c_void),
                                &mut raw_size,
                                std::mem::size_of::<RAWINPUTHEADER>() as u32,
                            )
                        };
                        if read != u32::MAX {
                            let btn_flags =
                                unsafe { raw.data.mouse.Anonymous.Anonymous.usButtonFlags };
                            // RI_MOUSE_WHEEL (0x0400) | RI_MOUSE_HWHEEL (0x0800)
                            if (btn_flags & (0x0400 | 0x0800)) != 0 {
                                state
                                    .trackpad_detector
                                    .on_physical_mouse_wheel(Instant::now());
                            }
                        }
                    }
                }
            }
            // Return None so DefWindowProcW performs standard WM_INPUT cleanup.
            (None, DeferredOp::None)
        }
        WM_MOUSELEAVE => {
            state.mouse_tracking = false;
            let mut changed = false;
            if state.hovered_toolbar.take().is_some() {
                changed = true;
            }
            if state.gallery_state.hovered_index.take().is_some() {
                changed = true;
            }
            if state.gallery_state.scrollbar_hovered {
                state.gallery_state.scrollbar_hovered = false;
                changed = true;
            }
            state.clear_tooltip();
            if changed {
                state.invalidate();
            }
            (Some(LRESULT(0)), DeferredOp::None)
        }
        WM_MOUSEMOVE => {
            if !state.mouse_tracking {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                if unsafe { TrackMouseEvent(&mut tme) }.is_ok() {
                    state.mouse_tracking = true;
                }
            }
            let pt = signed_point(lparam);
            if state.settings.open {
                let (x_dip, y_dip) = state.px_to_dip(pt.0, pt.1);
                let (client_w_dip, client_h_dip) = state.renderer.client_size_dip();
                if let Some(mut drag) = state.settings.titlebar_drag {
                    drag.current_y_dip = y_dip;
                    if !drag.active && (y_dip - drag.start_y_dip).abs() > 5.0 {
                        drag.active = true;
                        state.clear_tooltip();
                    }
                    if drag.active {
                        let layout = compute_settings_layout(
                            client_w_dip,
                            client_h_dip,
                            &state.settings,
                            &state.config,
                        );
                        // Gentle auto-scroll when dragging near top or bottom of the list viewport
                        if y_dip < layout.content_clip.top + 24.0 && state.settings.scroll_y_dip > 0.0
                        {
                            state.settings.scroll_y_dip =
                                (state.settings.scroll_y_dip - 10.0).max(0.0);
                        } else if y_dip > layout.content_clip.bottom - 24.0
                            && state.settings.scroll_y_dip < layout.max_scroll
                        {
                            state.settings.scroll_y_dip =
                                (state.settings.scroll_y_dip + 10.0).min(layout.max_scroll);
                        }
                        let updated_layout = compute_settings_layout(
                            client_w_dip,
                            client_h_dip,
                            &state.settings,
                            &state.config,
                        );
                        let count = ordered_titlebar_fields(&state.config).len();
                        drag.insert_index = titlebar_insert_index(
                            y_dip,
                            updated_layout.titlebar_list_top_dip,
                            count,
                        );
                    }
                    state.settings.titlebar_drag = Some(drag);
                    state.invalidate();
                } else {
                    let layout = compute_settings_layout(
                        client_w_dip,
                        client_h_dip,
                        &state.settings,
                        &state.config,
                    );
                    let tip = layout.hits.iter().find_map(|hb| {
                        let is_header =
                            matches!(hb.hit, SettingsHit::CloseButton | SettingsHit::Tab(_));
                        if !is_header && !layout.content_clip.contains(x_dip, y_dip) {
                            return None;
                        }
                        if hb.rect.contains(x_dip, y_dip) {
                            settings_tooltip(&hb.hit).map(|text| TooltipState {
                                text: text.to_string(),
                                anchor_x_dip: (hb.rect.left + hb.rect.right) * 0.5,
                                anchor_y_dip: hb.rect.top,
                                below: false,
                            })
                        } else {
                            None
                        }
                    });
                    state.update_hover_tooltip(tip);
                }
            } else if state.gallery_drag.is_some() {
                let (x_dip, _) = state.px_to_dip(pt.0, pt.1);
                let (client_w_dip, client_h_dip) = state.renderer.client_size_dip();
                let count = state.folder_index.items.len();
                let s = &mut *state;
                let mut need_thumb_refresh = false;
                if let Some(gdrag) = s.gallery_drag.as_mut() {
                    match gdrag {
                        GalleryDragState::Scrollbar { grab_offset_dip } => {
                            if let Some((track, thumb)) =
                                s.gallery_state
                                    .scrollbar_rects(count, client_w_dip, client_h_dip)
                            {
                                s.gallery_state.scroll_from_thumb_x(
                                    x_dip - *grab_offset_dip,
                                    track,
                                    thumb.width(),
                                    count,
                                    client_w_dip,
                                );
                                need_thumb_refresh = true;
                            }
                        }
                        GalleryDragState::Strip {
                            start_x_dip,
                            start_scroll_x,
                            moved,
                            ..
                        } => {
                            let dx = x_dip - *start_x_dip;
                            if !*moved && dx.abs() > 6.0 {
                                *moved = true;
                            }
                            if *moved {
                                s.gallery_state.scroll_x_dip = *start_scroll_x - dx;
                                s.gallery_state.clamp_scroll(count, client_w_dip);
                                need_thumb_refresh = true;
                            }
                        }
                    }
                }
                if need_thumb_refresh {
                    state.request_visible_thumbnails();
                    state.invalidate();
                }
            } else if state.dragging {
                let dx_px = pt.0 - state.last_mouse_px.0;
                let dy_px = pt.1 - state.last_mouse_px.1;
                state.last_mouse_px = pt;
                state.camera.pan_by(f64::from(dx_px), f64::from(dy_px));
                state.invalidate();
            } else {
                let (x_dip, y_dip) = state.px_to_dip(pt.0, pt.1);
                let (client_w_dip, client_h_dip) = state.renderer.client_size_dip();
                let mut changed = false;
                let mut next_tip = None;

                if state.filter_menu.open {
                    let toolbar = state.toolbar_layout();
                    let fm = compute_filter_menu_layout(
                        &toolbar,
                        client_w_dip,
                        client_h_dip,
                        state.is_toolbar_shown(),
                    );
                    let next_fm_hover = hit_test_filter_menu(&fm, x_dip, y_dip);
                    if next_fm_hover != state.filter_menu.hovered_hit {
                        state.filter_menu.hovered_hit = next_fm_hover;
                        changed = true;
                    }
                }
                if state.search_bar.open {
                    let sb = compute_search_bar_layout(
                        client_w_dip,
                        client_h_dip,
                        state.is_gallery_shown(),
                    );
                    let next_close = sb.close_rect.contains(x_dip, y_dip);
                    if next_close != state.search_bar.close_hovered {
                        state.search_bar.close_hovered = next_close;
                        changed = true;
                    }
                }

                let next_tb = if state.is_toolbar_shown() && y_dip < TOOLBAR_HEIGHT_DIP {
                    state
                        .toolbar_layout()
                        .buttons
                        .into_iter()
                        .find(|b| b.rect.contains(x_dip, y_dip))
                        .map(|b| {
                            let label = toolbar_tooltip(b.icon, &state.config);
                            let tip_text = if b.enabled {
                                label
                            } else {
                                match b.icon {
                                    ToolbarIcon::RawDemosaic => {
                                        format!("{label} (RAW files only)")
                                    }
                                    ToolbarIcon::Prev if !state.folder_index.items.is_empty() => {
                                        format!("{label} (At first image)")
                                    }
                                    ToolbarIcon::Next if !state.folder_index.items.is_empty() => {
                                        format!("{label} (At last image)")
                                    }
                                    _ => label,
                                }
                            };
                            next_tip = Some(TooltipState {
                                text: tip_text,
                                anchor_x_dip: (b.rect.left + b.rect.right) * 0.5,
                                anchor_y_dip: b.rect.bottom,
                                below: true,
                            });
                            b
                        })
                        .filter(|b| b.enabled)
                        .map(|b| b.icon)
                } else {
                    None
                };
                if next_tb != state.hovered_toolbar {
                    state.hovered_toolbar = next_tb;
                    changed = true;
                }

                let next_gal = if state.is_gallery_shown()
                    && y_dip >= client_h_dip - GALLERY_HEIGHT_DIP
                {
                    let visible = state.gallery_state.visible_items(
                        state.folder_index.items.len(),
                        client_w_dip,
                        client_h_dip,
                    );
                    visible
                        .into_iter()
                        .find(|it| it.card_rect.contains(x_dip, y_dip))
                        .map(|it| {
                            if let Some(fname) = state
                                .folder_index
                                .items
                                .get(it.index)
                                .and_then(|p| p.file_name())
                                .map(|n| n.to_string_lossy().into_owned())
                            {
                                next_tip = Some(TooltipState {
                                    text: fname,
                                    anchor_x_dip: (it.card_rect.left + it.card_rect.right) * 0.5,
                                    anchor_y_dip: it.card_rect.top,
                                    below: false,
                                });
                            }
                            it.index
                        })
                } else {
                    None
                };
                if next_gal != state.gallery_state.hovered_index {
                    state.gallery_state.hovered_index = next_gal;
                    changed = true;
                }

                let next_sb_hover = state.is_gallery_shown()
                    && y_dip >= client_h_dip - 12.0
                    && state
                        .gallery_state
                        .scrollbar_rects(state.folder_index.items.len(), client_w_dip, client_h_dip)
                        .is_some();
                if next_sb_hover != state.gallery_state.scrollbar_hovered {
                    state.gallery_state.scrollbar_hovered = next_sb_hover;
                    changed = true;
                }

                state.update_hover_tooltip(next_tip);
                if changed {
                    state.invalidate();
                }
            }
            (Some(LRESULT(0)), DeferredOp::None)
        }
        WM_LBUTTONUP => {
            if let Some(gdrag) = state.gallery_drag.take() {
                state.gallery_state.scrollbar_dragging = false;
                let op = match gdrag {
                    GalleryDragState::Strip {
                        clicked_idx: Some(idx),
                        moved: false,
                        ..
                    } => {
                        if let Some(path) = state.folder_index.items.get(idx).cloned() {
                            if let Some(prev) = state.folder_index.current_index {
                                state.last_nav_dir = if idx < prev { -1 } else { 1 };
                            }
                            DeferredOp::ReleaseMouseAndSetTitle(state.open_path(path, false))
                        } else {
                            DeferredOp::ReleaseMouse
                        }
                    }
                    _ => DeferredOp::ReleaseMouse,
                };
                state.invalidate();
                (Some(LRESULT(0)), op)
            } else if let Some(drag) = state.settings.titlebar_drag.take() {
                let changed = if drag.active {
                    state
                        .config
                        .move_titlebar_field(drag.from_index, drag.insert_index)
                } else {
                    state.config.toggle_titlebar_field(drag.field);
                    true
                };
                state.invalidate();
                let op = if changed {
                    state.save_config();
                    DeferredOp::ReleaseMouseAndSetTitle(state.format_current_title())
                } else {
                    DeferredOp::ReleaseMouse
                };
                (Some(LRESULT(0)), op)
            } else if state.dragging {
                state.dragging = false;
                state.schedule_hq_settle();
                (Some(LRESULT(0)), DeferredOp::ReleaseMouse)
            } else {
                (Some(LRESULT(0)), DeferredOp::None)
            }
        }
        WM_RBUTTONUP => {
            state.clear_tooltip();
            if state.settings.open || state.dragging || state.gallery_drag.is_some() {
                (Some(LRESULT(0)), DeferredOp::None)
            } else {
                let pt = signed_point(lparam);
                let mut screen_pt = POINT { x: pt.0, y: pt.1 };
                unsafe {
                    let _ = ClientToScreen(hwnd, &mut screen_pt);
                }
                let rating_meta = state.current_rating_meta();
                let flags = ContextMenuFlags {
                    has_image: state.current_path.is_some(),
                    can_prev: state.current_path.is_some()
                        && state
                            .folder_index
                            .can_step(-1, state.config.gallery_overflow),
                    can_next: state.current_path.is_some()
                        && state
                            .folder_index
                            .can_step(1, state.config.gallery_overflow),
                    is_raw: state.current_is_raw(),
                    raw_demosaiced: state.current_raw_demosaiced(),
                    fit_mode: state.camera.fit_mode,
                    fullscreen: state.fullscreen,
                    always_on_top: state.always_on_top,
                    info_hud_visible: state.info_hud_visible,
                    slideshow_active: state.slideshow_active,
                    gallery_visible: state.is_gallery_shown(),
                    toolbar_visible: state.config.toolbar_visible,
                    checkerboard: state.config.checkerboard_transparency,
                    rating: rating_meta.rating,
                    pick_label: rating_meta.pick_label,
                    can_undo_meta: state.can_undo_current_meta(),
                };
                (
                    Some(LRESULT(0)),
                    DeferredOp::ShowContextMenu {
                        screen_x: screen_pt.x,
                        screen_y: screen_pt.y,
                        config: state.config.clone(),
                        flags,
                    },
                )
            }
        }
        WM_CAPTURECHANGED => {
            if state.gallery_drag.take().is_some() {
                state.gallery_state.scrollbar_dragging = false;
                state.invalidate();
            }
            if state.settings.titlebar_drag.take().is_some() {
                state.invalidate();
            }
            if state.dragging {
                state.dragging = false;
                state.schedule_hq_settle();
            }
            (Some(LRESULT(0)), DeferredOp::None)
        }
        WM_MOUSEWHEEL => {
            state.clear_tooltip();
            let raw_z_delta = (wparam.0 >> 16) as i16;
            let delta = f64::from(raw_z_delta) / 120.0;
            let mut op = DeferredOp::None;
            if delta.abs() > f64::EPSILON {
                let screen_pt = signed_point(lparam);
                let mut client_pt = POINT {
                    x: screen_pt.0,
                    y: screen_pt.1,
                };
                unsafe {
                    let _ = ScreenToClient(hwnd, &mut client_pt);
                }
                let (_x_dip, y_dip) = state.px_to_dip(client_pt.x, client_pt.y);
                let (client_w_dip, client_h_dip) = state.renderer.client_size_dip();

                if state.settings.open {
                    let layout = compute_settings_layout(
                        client_w_dip,
                        client_h_dip,
                        &state.settings,
                        &state.config,
                    );
                    state.settings.scroll_y_dip = (state.settings.scroll_y_dip
                        - (delta as f32) * 44.0)
                        .clamp(0.0, layout.max_scroll);
                    state.invalidate();
                } else if state.is_gallery_shown() && y_dip >= client_h_dip - GALLERY_HEIGHT_DIP {
                    let item_count = state.folder_index.items.len();
                    state
                        .gallery_state
                        .scroll_by(-(delta as f32) * 168.0, item_count, client_w_dip);
                    state.request_visible_thumbnails();
                    state.invalidate();
                } else {
                    let is_trackpad =
                        state
                            .trackpad_detector
                            .classify_wheel(Instant::now(), raw_z_delta, false);
                    if state.config.trackpad_pan && is_trackpad {
                        if state.is_trackpad_zoom_modifier_down(wparam) {
                            let factor = 1.15_f64.powf(delta);
                            let vp = state.viewport_px();
                            state.camera.zoom_at_cursor(
                                f64::from(client_pt.x),
                                f64::from(client_pt.y),
                                factor,
                                vp,
                            );
                            state.schedule_hq_settle();
                            if state.last_titlebar_update.elapsed()
                                >= Duration::from_millis(TITLEBAR_THROTTLE_MS)
                            {
                                state.last_titlebar_update = Instant::now();
                                state.titlebar_dirty = false;
                                op = DeferredOp::SetTitle(state.format_current_title());
                            } else {
                                state.titlebar_dirty = true;
                            }
                            state.invalidate();
                        } else {
                            let dy_px = f64::from(raw_z_delta) * f64::from(state.dpi / 96.0);
                            state.camera.pan_by(0.0, dy_px);
                            state.schedule_hq_settle();
                            state.invalidate();
                        }
                    } else {
                        let mk_ctrl = ((wparam.0 & 0xFFFF) as u32 & 0x0008) != 0;
                        let ctrl_down =
                            mk_ctrl || unsafe { GetKeyState(VK_CONTROL.0 as i32) < 0 };
                        if state.config.wheel_behavior == WheelBehavior::Navigate && !ctrl_down {
                            let step = if delta > 0.0 { -1 } else { 1 };
                            op = state.handle_action(if step < 0 {
                                Action::PrevImage
                            } else {
                                Action::NextImage
                            });
                        } else {
                            let factor = 1.15_f64.powf(delta);
                            let vp = state.viewport_px();
                            state.camera.zoom_at_cursor(
                                f64::from(client_pt.x),
                                f64::from(client_pt.y),
                                factor,
                                vp,
                            );
                            state.schedule_hq_settle();
                            if state.last_titlebar_update.elapsed()
                                >= Duration::from_millis(TITLEBAR_THROTTLE_MS)
                            {
                                state.last_titlebar_update = Instant::now();
                                state.titlebar_dirty = false;
                                op = DeferredOp::SetTitle(state.format_current_title());
                            } else {
                                state.titlebar_dirty = true;
                            }
                            state.invalidate();
                        }
                    }
                }
            }
            (Some(LRESULT(0)), op)
        }
        WM_MOUSEHWHEEL => {
            state.clear_tooltip();
            let raw_z_delta = (wparam.0 >> 16) as i16;
            let delta = f64::from(raw_z_delta) / 120.0;
            if delta.abs() > f64::EPSILON && !state.settings.open {
                let screen_pt = signed_point(lparam);
                let mut client_pt = POINT {
                    x: screen_pt.0,
                    y: screen_pt.1,
                };
                unsafe {
                    let _ = ScreenToClient(hwnd, &mut client_pt);
                }
                let (_x_dip, y_dip) = state.px_to_dip(client_pt.x, client_pt.y);
                let (client_w_dip, client_h_dip) = state.renderer.client_size_dip();
                if state.is_gallery_shown() && y_dip >= client_h_dip - GALLERY_HEIGHT_DIP {
                    let item_count = state.folder_index.items.len();
                    // Win32 WM_MOUSEHWHEEL sign convention: positive delta scrolls right (+scroll_x_dip).
                    state
                        .gallery_state
                        .scroll_by((delta as f32) * 168.0, item_count, client_w_dip);
                    state.request_visible_thumbnails();
                    state.invalidate();
                } else {
                    let is_trackpad =
                        state
                            .trackpad_detector
                            .classify_wheel(Instant::now(), raw_z_delta, true);
                    if state.config.trackpad_pan
                        && is_trackpad
                        && !state.is_trackpad_zoom_modifier_down(wparam)
                    {
                        // Win32 WM_MOUSEHWHEEL: positive delta scrolls right, so content shifts left (-X).
                        let dx_px = -f64::from(raw_z_delta) * f64::from(state.dpi / 96.0);
                        state.camera.pan_by(dx_px, 0.0);
                        state.schedule_hq_settle();
                        state.invalidate();
                    }
                }
            }
            (Some(LRESULT(0)), DeferredOp::None)
        }
        WM_CHAR => {
            if state.search_bar.open
                && state.search_bar.focused
                && !state.settings.open
                && let Some(ch) = char::from_u32(wparam.0 as u32)
                && ch >= ' '
                && ch != '\x7f'
            {
                state.search_bar.insert_char(ch);
                state.folder_index.search_query = state.search_bar.query.clone();
                state.rebuild_gallery_filter_and_search();
                (
                    Some(LRESULT(0)),
                    DeferredOp::SetTitle(state.format_current_title()),
                )
            } else {
                (Some(LRESULT(0)), DeferredOp::None)
            }
        }
        WM_SYSCHAR => {
            // Suppress Windows default system beep on Alt+Enter and any handled Alt keybind.
            if wparam.0 == 0x0D || std::mem::take(&mut state.last_syskey_handled) {
                (Some(LRESULT(0)), DeferredOp::None)
            } else {
                (None, DeferredOp::None)
            }
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            state.clear_tooltip();
            state.last_syskey_handled = false;
            let vk = wparam.0 as u16;
            if let Some(target_action) = state.settings.capturing_action {
                if vk == 0x1B {
                    state.settings.capturing_action = None;
                    state.invalidate();
                    (Some(LRESULT(0)), DeferredOp::None)
                } else if let Some(new_chord) = vk_to_keychord(vk) {
                    if msg == WM_SYSKEYDOWN {
                        state.last_syskey_handled = true;
                    }
                    let old_chord = state.config.keybinds.get(&target_action).cloned();
                    let conflicting = state
                        .config
                        .keybinds
                        .iter()
                        .find(|(a, c)| **a != target_action && **c == new_chord)
                        .map(|(&a, _)| a);
                    if let (Some(other_action), Some(prev_chord)) = (conflicting, old_chord) {
                        state.config.keybinds.insert(other_action, prev_chord);
                        state.config.keybinds.insert(target_action, new_chord.clone());
                        state.show_toast(format!(
                            "Bound {} (swapped with {})",
                            new_chord.display(),
                            other_action.label()
                        ));
                    } else {
                        state.config.keybinds.insert(target_action, new_chord.clone());
                        state.show_toast(format!(
                            "{} bound to {}",
                            target_action.label(),
                            new_chord.display()
                        ));
                    }
                    state.settings.capturing_action = None;
                    state.save_config();
                    state.invalidate();
                    (Some(LRESULT(0)), DeferredOp::None)
                } else {
                    (Some(LRESULT(0)), DeferredOp::None)
                }
            } else if state.settings.open {
                if vk == 0x1B {
                    let had_drag = state.settings.titlebar_drag.take().is_some();
                    state.settings.open = false;
                    state.clear_tooltip();
                    state.invalidate();
                    let op = if had_drag {
                        DeferredOp::ReleaseMouse
                    } else {
                        DeferredOp::None
                    };
                    (Some(LRESULT(0)), op)
                } else if let Some(chord) = vk_to_keychord(vk)
                    && let Some(action @ (Action::OpenSettings | Action::CloseWindow)) =
                        state.config.action_for_chord(&chord)
                {
                    if msg == WM_SYSKEYDOWN {
                        state.last_syskey_handled = true;
                    }
                    let op = state.handle_action(action);
                    (Some(LRESULT(0)), op)
                } else if msg == WM_SYSKEYDOWN && vk == 0x73 {
                    // Allow Alt+F4 while Settings is open.
                    (None, DeferredOp::None)
                } else {
                    (Some(LRESULT(0)), DeferredOp::None)
                }
            } else if state.filter_menu.open && vk == 0x1B {
                state.filter_menu.open = false;
                state.filter_menu.hovered_hit = None;
                state.invalidate();
                (Some(LRESULT(0)), DeferredOp::None)
            } else if state.search_bar.open && state.search_bar.focused {
                let ctrl_down = unsafe { GetKeyState(VK_CONTROL.0 as i32) < 0 };
                let shift_down = unsafe { GetKeyState(VK_SHIFT.0 as i32) < 0 };
                let alt_down = unsafe { GetKeyState(VK_MENU.0 as i32) < 0 };
                if vk == 0x1B {
                    // Escape closes & clears search bar.
                    state.search_bar.close_and_clear();
                    state.folder_index.search_query.clear();
                    state.rebuild_gallery_filter_and_search();
                    (
                        Some(LRESULT(0)),
                        DeferredOp::SetTitle(state.format_current_title()),
                    )
                } else if vk == 0x0D {
                    // Enter commits search, unfocuses input so arrows navigate results,
                    // and opens the first matching image if the current image isn't in results.
                    state.search_bar.focused = false;
                    state.search_bar.select_all = false;
                    let op = if state.folder_index.current_index.is_none()
                        && let Some(first) = state.folder_index.items.first().cloned()
                    {
                        DeferredOp::SetTitle(state.open_path(first, false))
                    } else {
                        state.invalidate();
                        DeferredOp::None
                    };
                    (Some(LRESULT(0)), op)
                } else if vk == 0x08 {
                    let changed = if ctrl_down {
                        state.search_bar.backspace_word()
                    } else {
                        state.search_bar.backspace()
                    };
                    if changed {
                        state.folder_index.search_query = state.search_bar.query.clone();
                        state.rebuild_gallery_filter_and_search();
                        (
                            Some(LRESULT(0)),
                            DeferredOp::SetTitle(state.format_current_title()),
                        )
                    } else {
                        (Some(LRESULT(0)), DeferredOp::None)
                    }
                } else if vk == 0x2E {
                    if state.search_bar.delete_forward() {
                        state.folder_index.search_query = state.search_bar.query.clone();
                        state.rebuild_gallery_filter_and_search();
                        (
                            Some(LRESULT(0)),
                            DeferredOp::SetTitle(state.format_current_title()),
                        )
                    } else {
                        (Some(LRESULT(0)), DeferredOp::None)
                    }
                } else if vk == 0x25 {
                    state.search_bar.move_left();
                    state.invalidate();
                    (Some(LRESULT(0)), DeferredOp::None)
                } else if vk == 0x27 {
                    state.search_bar.move_right();
                    state.invalidate();
                    (Some(LRESULT(0)), DeferredOp::None)
                } else if vk == 0x24 {
                    state.search_bar.move_home();
                    state.invalidate();
                    (Some(LRESULT(0)), DeferredOp::None)
                } else if vk == 0x23 {
                    state.search_bar.move_end();
                    state.invalidate();
                    (Some(LRESULT(0)), DeferredOp::None)
                } else if vk == 0x26 || vk == 0x28 {
                    // Up / Down steps through matching filtered images without leaving search!
                    let op = state.handle_action(if vk == 0x26 {
                        Action::PrevImage
                    } else {
                        Action::NextImage
                    });
                    (Some(LRESULT(0)), op)
                } else if ctrl_down && !alt_down && !shift_down && vk == 0x41 {
                    state.search_bar.select_all = !state.search_bar.query.is_empty();
                    state.invalidate();
                    (Some(LRESULT(0)), DeferredOp::None)
                } else if ctrl_down && !alt_down && !shift_down && vk == 0x56 {
                    if let Some(clip) = read_text_from_clipboard(hwnd) {
                        state.search_bar.insert_str(&clip);
                        state.folder_index.search_query = state.search_bar.query.clone();
                        state.rebuild_gallery_filter_and_search();
                        (
                            Some(LRESULT(0)),
                            DeferredOp::SetTitle(state.format_current_title()),
                        )
                    } else {
                        (Some(LRESULT(0)), DeferredOp::None)
                    }
                } else if let Some(chord) = vk_to_keychord(vk)
                    && let Some(
                        action @ (Action::ToggleSearch
                        | Action::ToggleFilterMenu
                        | Action::ClearFilters
                        | Action::CloseWindow),
                    ) = state.config.action_for_chord(&chord)
                {
                    if msg == WM_SYSKEYDOWN {
                        state.last_syskey_handled = true;
                    }
                    let op = state.handle_action(action);
                    (Some(LRESULT(0)), op)
                } else if msg == WM_SYSKEYDOWN && vk == 0x73 {
                    (None, DeferredOp::None)
                } else {
                    // Let TranslateMessage emit WM_CHAR without firing single-key image shortcuts.
                    (Some(LRESULT(0)), DeferredOp::None)
                }
            } else if vk == 0x1B && state.search_bar.open {
                state.search_bar.close_and_clear();
                state.folder_index.search_query.clear();
                state.rebuild_gallery_filter_and_search();
                (
                    Some(LRESULT(0)),
                    DeferredOp::SetTitle(state.format_current_title()),
                )
            } else if vk == 0x1B && state.fullscreen {
                let op = state.handle_action(Action::ToggleFullscreen);
                (Some(LRESULT(0)), op)
            } else if vk == 0x1B && state.slideshow_active {
                let op = state.handle_action(Action::ToggleSlideshow);
                (Some(LRESULT(0)), op)
            } else if let Some(chord) = vk_to_keychord(vk)
                && let Some(action) = state.config.action_for_chord(&chord)
            {
                if msg == WM_SYSKEYDOWN {
                    state.last_syskey_handled = true;
                }
                state.key_auto_repeat = ((lparam.0 >> 30) & 1) != 0;
                let op = state.handle_action(action);
                state.key_auto_repeat = false;
                (Some(LRESULT(0)), op)
            } else {
                (None, DeferredOp::None)
            }
        }
        WM_DROPFILES => {
            let hdrop = HDROP(wparam.0 as *mut std::ffi::c_void);
            let mut op = DeferredOp::None;
            unsafe {
                if !state.settings.open {
                    let len = DragQueryFileW(hdrop, 0, None);
                    if len > 0 {
                        let mut buf = vec![0u16; (len + 1) as usize];
                        let copied = DragQueryFileW(hdrop, 0, Some(&mut buf));
                        if copied > 0 {
                            let dropped = PathBuf::from(OsString::from_wide(&buf[..copied as usize]));
                            let target = if dropped.is_dir() {
                                scan_folder_natural(&dropped)
                                    .into_iter()
                                    .next()
                                    .unwrap_or(dropped)
                            } else {
                                dropped
                            };
                            let title = state.open_path(target, false);
                            op = DeferredOp::SetTitle(title);
                        }
                    }
                }
                DragFinish(hdrop);
            }
            (Some(LRESULT(0)), op)
        }
        WM_DESTROY => {
            state.alive.store(false, Ordering::Release);
            state.folder_watcher = None;
            state.single_instance_server = None;
            // Save normal window bounds & maximized state (use saved_placement when fullscreen).
            let wp = if state.fullscreen {
                state.saved_placement
            } else {
                let mut cur = WINDOWPLACEMENT {
                    length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
                    ..Default::default()
                };
                if unsafe { GetWindowPlacement(hwnd, &mut cur) }.is_ok() {
                    cur
                } else {
                    state.saved_placement
                }
            };
            let rc = wp.rcNormalPosition;
            let w = (rc.right - rc.left).clamp(320, 16_384) as u32;
            let h = (rc.bottom - rc.top).clamp(240, 16_384) as u32;
            let maximized = wp.showCmd == SW_SHOWMAXIMIZED.0 as u32
                || (wp.flags.0 & WPF_RESTORETOMAXIMIZED.0) != 0;
            state.config.window_x = Some(rc.left);
            state.config.window_y = Some(rc.top);
            state.config.window_width = w;
            state.config.window_height = h;
            state.config.window_maximized = maximized;
            if let Some(path) = AppConfig::default_config_path() {
                // Reload latest on-disk config before updating geometry so closing an older
                // window never clobbers settings changed in another instance.
                let mut latest = if path.is_file() {
                    AppConfig::load_or_default(&path)
                } else {
                    state.config.clone()
                };
                latest.window_x = Some(rc.left);
                latest.window_y = Some(rc.top);
                latest.window_width = w;
                latest.window_height = h;
                latest.window_maximized = maximized;
                let _ = latest.save_to_path(&path);
            }
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_SETTLE_HQ);
                let _ = KillTimer(Some(hwnd), TIMER_TOAST_EXPIRE);
                let _ = KillTimer(Some(hwnd), TIMER_TOOLTIP_SHOW);
                let _ = KillTimer(Some(hwnd), TIMER_ANIM_FRAME);
                let _ = KillTimer(Some(hwnd), TIMER_SLIDESHOW);
                let _ = KillTimer(Some(hwnd), TIMER_PREFETCH_PROMOTE);
                let _ = KillTimer(Some(hwnd), TIMER_FILTER_REBUILD);
                PostQuitMessage(0);
            }
            (Some(LRESULT(0)), DeferredOp::None)
        }
        _ => (None, DeferredOp::None),
    };

    drop(state);

    execute_deferred(hwnd, &cell, deferred);

    match handled {
        Some(res) => res,
        None => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn is_window_alive(cell: &Rc<RefCell<WindowState>>) -> bool {
    cell.try_borrow()
        .is_ok_and(|st| st.alive.load(Ordering::Acquire))
}

fn execute_deferred(hwnd: HWND, cell: &Rc<RefCell<WindowState>>, deferred: DeferredOp) {
    match deferred {
        DeferredOp::None => {}
        DeferredOp::SetTitle(title) => set_window_title(hwnd, &title),
        DeferredOp::OpenFileDialog => {
            if let Some(path) = open_image_dialog(hwnd)
                && is_window_alive(cell)
            {
                let title = cell.borrow_mut().open_path(path, false);
                set_window_title(hwnd, &title);
            }
        }
        DeferredOp::PickRustyFiles => {
            if let Some(path) = pick_executable_dialog(hwnd)
                && is_window_alive(cell)
            {
                let mut st = cell.borrow_mut();
                st.config.rustyfiles_path = path.to_string_lossy().into_owned();
                st.save_config();
                st.show_toast("Updated RustyFiles executable path");
            }
        }
        DeferredOp::ExportConfig => {
            if let Some(path) = export_config_dialog(hwnd)
                && is_window_alive(cell)
            {
                let mut st = cell.borrow_mut();
                match st.config.save_to_path(&path) {
                    Ok(()) => st.show_toast("Exported settings successfully"),
                    Err(e) => st.show_toast(format!("Export failed: {e}")),
                }
            }
        }
        DeferredOp::ImportConfig => {
            if let Some(path) = import_config_dialog(hwnd)
                && is_window_alive(cell)
            {
                let title = {
                    let mut st = cell.borrow_mut();
                    match AppConfig::import_from_path(&path) {
                        Ok(new_cfg) => {
                            st.config = new_cfg;
                            st.sync_single_instance_server();
                            st.save_config();
                            if st.slideshow_active && !st.slideshow_paused {
                                let ms = st.config.slideshow_interval_ms.max(500);
                                unsafe {
                                    let _ = SetTimer(Some(hwnd), TIMER_SLIDESHOW, ms, None);
                                }
                            }
                            st.refit_if_needed();
                            st.sync_gallery_to_active();
                            st.show_toast("Imported settings successfully");
                            Some(st.format_current_title())
                        }
                        Err(e) => {
                            st.show_toast(format!("Import failed: {e}"));
                            None
                        }
                    }
                };
                if let Some(t) = title {
                    set_window_title(hwnd, &t);
                }
            }
        }
        DeferredOp::ShowContextMenu {
            screen_x,
            screen_y,
            config,
            flags,
        } => {
            if let Some(cmd) = show_canvas_context_menu(hwnd, screen_x, screen_y, &config, &flags)
                && is_window_alive(cell)
            {
                let next_op = cell.borrow_mut().handle_menu_command(cmd);
                execute_deferred(hwnd, cell, next_op);
            }
        }
        DeferredOp::ShowHamburgerMenu {
            screen_x,
            screen_y,
            config,
            gallery_visible,
            toolbar_visible,
            fullscreen,
            always_on_top,
            info_hud_visible,
            slideshow_active,
        } => {
            if let Some(cmd) = show_hamburger_menu(
                hwnd,
                screen_x,
                screen_y,
                &config,
                gallery_visible,
                toolbar_visible,
                fullscreen,
                always_on_top,
                info_hud_visible,
                slideshow_active,
            ) && is_window_alive(cell)
            {
                let next_op = cell.borrow_mut().handle_menu_command(cmd);
                execute_deferred(hwnd, cell, next_op);
            }
        }
        DeferredOp::SetFullscreen { enter, title } => {
            unsafe {
                if enter {
                    let mut wp = WINDOWPLACEMENT {
                        length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
                        ..Default::default()
                    };
                    let _ = GetWindowPlacement(hwnd, &mut wp);
                    let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
                    let always_on_top = {
                        let mut st = cell.borrow_mut();
                        st.saved_placement = wp;
                        st.saved_style = style;
                        st.always_on_top
                    };
                    let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
                    let mut mi = MONITORINFO {
                        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                        ..Default::default()
                    };
                    if GetMonitorInfoW(monitor, &mut mi).as_bool() {
                        let new_style =
                            style & !((WS_OVERLAPPEDWINDOW.0 | WS_MAXIMIZE.0) as isize);
                        SetWindowLongPtrW(hwnd, GWL_STYLE, new_style);
                        let mr = mi.rcMonitor;
                        let z_after = if always_on_top {
                            HWND_TOPMOST
                        } else {
                            HWND_TOP
                        };
                        let _ = SetWindowPos(
                            hwnd,
                            Some(z_after),
                            mr.left,
                            mr.top,
                            mr.right - mr.left,
                            mr.bottom - mr.top,
                            SWP_NOOWNERZORDER | SWP_FRAMECHANGED,
                        );
                    } else if is_window_alive(cell) {
                        cell.borrow_mut().fullscreen = false;
                    }
                } else {
                    let (saved_style, saved_wp, topmost) = {
                        let st = cell.borrow();
                        (st.saved_style, st.saved_placement, st.always_on_top)
                    };
                    SetWindowLongPtrW(hwnd, GWL_STYLE, saved_style);
                    let _ = SetWindowPlacement(hwnd, &saved_wp);
                    let z_after = if topmost { HWND_TOPMOST } else { HWND_NOTOPMOST };
                    let _ = SetWindowPos(
                        hwnd,
                        Some(z_after),
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOOWNERZORDER | SWP_FRAMECHANGED,
                    );
                }
            }
            if is_window_alive(cell) {
                set_window_title(hwnd, &title);
            }
        }
        DeferredOp::SetTopmost { topmost, title } => {
            unsafe {
                let z = if topmost { HWND_TOPMOST } else { HWND_NOTOPMOST };
                let _ = SetWindowPos(
                    hwnd,
                    Some(z),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
            set_window_title(hwnd, &title);
        }
        DeferredOp::RecycleCurrent { path, sidecar } => {
            let res = move_to_recycle_bin(hwnd, &path, sidecar.as_deref());
            if !is_window_alive(cell) {
                return;
            }
            let title_opt = {
                let mut st = cell.borrow_mut();
                match res {
                    Ok(true) => {
                        let fname = path
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| "file".to_string());
                        let still_viewing_deleted = st.current_path.as_ref() == Some(&path);
                        st.ram_cache.remove_path(&path);
                        st.renderer.evict_path(&path);
                        st.rating_cache.remove(&path);
                        st.undo_stacks.remove(&path);
                        st.user_transforms.remove(&path);
                        st.raw_demosaic_toggled.remove(&path);
                        let next = st.folder_index.remove_path(&path);
                        let t = if still_viewing_deleted {
                            st.stop_anim_timer();
                            st.cached_histogram = None;
                            if let Some(next_path) = next {
                                st.open_path(next_path, false)
                            } else {
                                st.renderer.clear_image();
                                st.current_path = None;
                                st.current_meta = None;
                                st.status_hint = Some(
                                    if st.folder_index.all_items.is_empty() {
                                        "Folder is empty"
                                    } else {
                                        "No images match current filter"
                                    }
                                    .to_string(),
                                );
                                st.invalidate();
                                st.format_current_title()
                            }
                        } else {
                            st.invalidate();
                            st.format_current_title()
                        };
                        st.show_toast(format!("Moved {fname} to Recycle Bin"));
                        Some(t)
                    }
                    Ok(false) => None,
                    Err(e) => {
                        st.show_toast(e);
                        None
                    }
                }
            };
            if let Some(t) = title_opt {
                set_window_title(hwnd, &t);
            }
        }
        DeferredOp::ShowFileProperties(path) => {
            if let Err(err) = show_file_properties(hwnd, &path)
                && is_window_alive(cell)
            {
                cell.borrow_mut().show_toast(err);
            }
        }
        DeferredOp::OpenWith(path) => {
            if let Err(err) = open_with_dialog(hwnd, &path)
                && is_window_alive(cell)
            {
                cell.borrow_mut().show_toast(err);
            }
        }
        DeferredOp::RevealInExplorer {
            path,
            pref,
            rustyfiles_path,
        } => {
            if let Err(err) = reveal_in_file_manager(&path, pref, &rustyfiles_path)
                && is_window_alive(cell)
            {
                cell.borrow_mut().show_toast(err);
            }
        }
        DeferredOp::RegisterDefaultApp => {
            let res = register_default_app();
            if res.is_ok() {
                open_windows_default_apps_settings();
            }
            if is_window_alive(cell) {
                let mut st = cell.borrow_mut();
                match res {
                    Ok(()) => st.show_toast("Registered imgview — opening Windows Default Apps"),
                    Err(e) => st.show_toast(e),
                }
            }
        }
        DeferredOp::UnregisterDefaultApp => {
            let res = unregister_default_app();
            if is_window_alive(cell) {
                let mut st = cell.borrow_mut();
                match res {
                    Ok(()) => st.show_toast("Removed imgview file-association registration"),
                    Err(e) => st.show_toast(e),
                }
            }
        }
        DeferredOp::DestroyWindow => unsafe {
            let _ = DestroyWindow(hwnd);
        },
        DeferredOp::ApplyDpiRect { rect, title } => {
            if let Some(t) = title {
                set_window_title(hwnd, &t);
            }
            unsafe {
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    rect.left,
                    rect.top,
                    rect.right - rect.left,
                    rect.bottom - rect.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
        }
        DeferredOp::CaptureMouse => unsafe {
            SetCapture(hwnd);
        },
        DeferredOp::ReleaseMouse => unsafe {
            let _ = ReleaseCapture();
        },
        DeferredOp::ReleaseMouseAndSetTitle(title) => {
            unsafe {
                let _ = ReleaseCapture();
            }
            set_window_title(hwnd, &title);
        }
    }
}

fn signed_point(lparam: LPARAM) -> (i32, i32) {
    let x = (lparam.0 & 0xFFFF) as i16 as i32;
    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
    (x, y)
}

fn vk_to_keychord(vk: u16) -> Option<KeyChord> {
    let owned: String;
    let key: &str = match vk {
        0x08 => "Backspace",
        0x09 => "Tab",
        0x0D => "Enter",
        0x1B => "Escape",
        0x20 => "Space",
        0x21 => "PageUp",
        0x22 => "PageDown",
        0x23 => "End",
        0x24 => "Home",
        0x25 => "Left",
        0x26 => "Up",
        0x27 => "Right",
        0x28 => "Down",
        0x2D => "Insert",
        0x2E => "Delete",
        0x30..=0x39 => {
            owned = ((vk as u8) as char).to_string();
            &owned
        }
        0x41..=0x5A => {
            owned = ((vk as u8) as char).to_string();
            &owned
        }
        0x60..=0x69 => {
            owned = format!("Numpad{}", vk - 0x60);
            &owned
        }
        0x6A => "NumpadMultiply",
        0x6B => "NumpadAdd",
        0x6D => "NumpadSubtract",
        0x6E => "NumpadDecimal",
        0x6F => "NumpadDivide",
        0x70..=0x7B => {
            owned = format!("F{}", vk - 0x6F);
            &owned
        }
        0xBA => ";",
        0xBB => "=",
        0xBC => ",",
        0xBD => "-",
        0xBE => ".",
        0xBF => "/",
        0xC0 => "`",
        0xDB => "[",
        0xDC => "\\",
        0xDD => "]",
        0xDE => "'",
        _ => return None,
    };
    Some(with_modifiers(key))
}

fn with_modifiers(key: &str) -> KeyChord {
    unsafe {
        let ctrl_down = GetKeyState(VK_CONTROL.0 as i32) < 0;
        let alt_down = GetKeyState(VK_MENU.0 as i32) < 0;
        let rmenu_down = GetKeyState(VK_RMENU.0 as i32) < 0;
        let is_altgr = ctrl_down && rmenu_down;
        KeyChord {
            ctrl: ctrl_down && !is_altgr,
            shift: GetKeyState(VK_SHIFT.0 as i32) < 0,
            alt: alt_down && !is_altgr,
            key: key.to_string(),
        }
    }
}

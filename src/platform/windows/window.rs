use crate::core::cache::{
    CacheKey, DecodeEvent, DecodeScheduler, DecodedRamCache, PrefetchCandidate,
    DEFAULT_RAM_CACHE_BYTES,
};
use crate::core::canvas::{CanvasCamera, ViewTransform, ViewportRect};
use crate::core::config::{
    Action, AppConfig, DoubleClickAction, KeyChord, SortOrder, TrackpadZoomModifier, WheelBehavior,
};
use crate::core::decode::{
    decode_animation_while, decode_file_progressive, has_fast_scrub_preview, is_cr3_extension,
    is_raw_extension, DecodedAnimation, DecodeMode, DecodedImage, ImageMeta,
};
use crate::core::folder::{apply_sort_order, with_on_disk_name, FolderIndex};
use crate::core::histogram::{compute_histogram, HistogramData};
use crate::core::metadata::{
    cached_or_read_rating, record_self_write, supports_embedded_metadata, ImageRatingMeta, MetadataEvent, MetadataWorker,
    RecentSelfWrite, WriteOutcome, PICK_ACCEPTED, PICK_NONE, PICK_REJECTED,
};
use crate::core::overview::{
    status_text, CursorMove, FileOp, FileOpKind, OverviewBar, OverviewButton, OverviewFrame,
    OverviewGrid, OverviewHit, OverviewState, RatingEdit, MAX_BLOCKING_RATING_READS,
    OVERVIEW_BAR_HEIGHT_DIP, OVERVIEW_CARD_WIDTHS,
};
use crate::core::thumbnails::{
    decode_overview_thumbnail, recommended_thumb_max_dim, thumbnail_from_decoded,
    ThumbnailScheduler,
};
use crate::platform::windows::folder_watch::{scan_folder_natural, FolderWatcher};
use crate::platform::windows::menu::{
    copy_path_to_clipboard, copy_paths_to_clipboard, export_config_dialog, import_config_dialog,
    open_image_dialog, pick_executable_dialog, pick_folder_dialog, show_canvas_context_menu,
    show_hamburger_menu, show_overview_context_menu, ContextMenuFlags, MenuCommand,
    OverviewMenuFlags,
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
    confirm, copy_image_to_clipboard, open_with_dialog, read_text_from_clipboard,
    run_file_op, show_file_properties,
};
use crate::core::ui::{
    compute_filter_menu_layout, compute_overview_toolbar_layout, compute_search_bar_layout, compute_settings_layout,
    compute_sort_menu_layout,
    compute_toolbar_layout, directional_scrub_thumb_indices,
    format_titlebar, hit_test_filter_menu, hit_test_settings, hit_test_sort_menu,
    ordered_titlebar_fields,
    overview_tooltip, prioritize_thumbnail_indices, settings_tooltip, titlebar_insert_index, toolbar_tooltip,
    FilterMenuHit, FilterMenuState, GalleryDragState, GalleryState, SearchBarState, SortMenuLayout, SortMenuState, SettingsHit,
    SettingsState, TitlebarDragState, ToastState, ToolbarIcon, ToolbarLayout, TooltipState,
    TrackpadScrollDetector, GALLERY_HEIGHT_DIP, TOOLBAR_HEIGHT_DIP,
};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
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
use windows::Win32::System::Shutdown::{ShutdownBlockReasonCreate, ShutdownBlockReasonDestroy};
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
    GetWindowPlacement, GetWindowTextW, IsIconic, KillTimer, LoadCursorW, LoadIconW, PostMessageW, PostQuitMessage,
    RegisterClassW, SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowPlacement,
    SetWindowPos, SetWindowTextW, ShowWindow, TranslateMessage, CS_DBLCLKS, CW_USEDEFAULT,
    GWLP_USERDATA, GWL_STYLE, HWND_NOTOPMOST, HWND_TOP, HWND_TOPMOST, IDC_ARROW, MSG,
    SIZE_MINIMIZED, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE,
    SWP_NOZORDER, SW_RESTORE, SW_SHOW, SW_SHOWMAXIMIZED, WINDOWPLACEMENT, WM_APP,
    WM_CAPTURECHANGED, WM_CHAR, WM_DESTROY, WM_DPICHANGED, WM_DROPFILES, WM_ENTERSIZEMOVE, WM_ERASEBKGND,
    WM_EXITSIZEMOVE, WM_INPUT,
    SW_HIDE, WM_CLOSE, WM_ENDSESSION, WM_QUERYENDSESSION, WM_KEYDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEHWHEEL,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCDESTROY, WM_PAINT, WM_RBUTTONUP, WM_SIZE, WM_SYSCHAR,
    WM_SYSKEYDOWN, WM_TIMER, WM_XBUTTONUP, WNDCLASSW, WPF_RESTORETOMAXIMIZED, WS_EX_APPWINDOW, WS_MAXIMIZE,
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
const WM_APP_OVERVIEW_THUMB: u32 = WM_APP + 8;
const TIMER_SETTLE_HQ: usize = 1;
const TIMER_TOAST_EXPIRE: usize = 2;
const TIMER_TOOLTIP_SHOW: usize = 3;
const TIMER_ANIM_FRAME: usize = 4;
const TIMER_SLIDESHOW: usize = 5;
const TIMER_PREFETCH_PROMOTE: usize = 6;
const TIMER_FILTER_REBUILD: usize = 7;
const TIMER_DEVICE_RETRY: usize = 8;
/// How often the overview catches up with ratings still being read from disk.
const OVERVIEW_REBUILD_DELAY_MS: u32 = 200;
const DEVICE_RETRY_DELAY_MS: u32 = 500;
const WHEEL_NAV_RESET_MS: u64 = 300;
const MAX_CACHED_HISTOGRAMS: usize = 16;
const SETTLE_HQ_DELAY_MS: u32 = 60;
const PREFETCH_PROMOTE_DELAY_MS: u32 = 50;
const RAPID_SCRUB_WINDOW_MS: u64 = 180;
const TOAST_DURATION_MS: u32 = 2450;
const TOOLTIP_DELAY_MS: u32 = 450;
const TITLEBAR_THROTTLE_MS: u64 = 50;
/// Size changes closer together than this belong to one continuous resize.
const LIVE_RESIZE_GAP_MS: u64 = 100;
const PREFETCH_AHEAD: usize = 6;
const MAX_UNDO_PER_IMAGE: usize = 64;
const UNREADABLE_RATING: &str = "Nothing changed: the current rating could not be read";
/// Checks whether everything is saved, so a window the user has closed can go away.
const TIMER_CLOSE_WHEN_IDLE: usize = 9;
/// Windows waits about five seconds for an answer at shutdown.
const SHUTDOWN_SAVE_TIME: Duration = Duration::from_millis(3500);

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

fn post_wakeup(hwnd_raw: isize, alive: &AtomicBool, msg: u32) {
    if !alive.load(Ordering::Acquire) {
        return;
    }
    unsafe {
        let target = HWND(hwnd_raw as *mut std::ffi::c_void);
        let _ = PostMessageW(Some(target), msg, WPARAM(0), LPARAM(0));
    }
}

fn post_meta_event(hwnd_raw: isize, alive: &AtomicBool, event: MetadataEvent) {
    post_boxed(hwnd_raw, alive, WM_APP_META_EVENT, event);
}

fn post_external_open(hwnd_raw: isize, alive: &AtomicBool, path: Option<PathBuf>) {
    post_boxed(hwnd_raw, alive, WM_APP_OPEN_EXTERNAL, path);
}

/// First image of `dir` in the user's sort order (for opening a folder instead of a file).
pub fn first_image_in_folder(dir: &Path, config: &AppConfig) -> Option<PathBuf> {
    let mut items = scan_folder_natural(dir);
    apply_sort_order(&mut items, config.sort_order());
    items.into_iter().next()
}

fn spawn_folder_scan(
    hwnd: HWND,
    alive: Arc<AtomicBool>,
    folder: PathBuf,
    order: SortOrder,
    scan_gen: u64,
) {
    let hwnd_raw = hwnd.0 as isize;
    std::thread::spawn(move || {
        let mut items = scan_folder_natural(&folder);
        apply_sort_order(&mut items, order);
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

fn spawn_anim_decode(
    hwnd: HWND,
    alive: Arc<AtomicBool>,
    current_generation: Arc<AtomicU64>,
    path: PathBuf,
    generation: u64,
) {
    let hwnd_raw = hwnd.0 as isize;
    std::thread::Builder::new()
        .name("imgview-anim-decode".into())
        .spawn(move || {
            let wanted = || {
                alive.load(Ordering::Acquire)
                    && current_generation.load(Ordering::Acquire) == generation
            };
            if let Some(anim) = decode_animation_while(&path, &wanted)
                && wanted()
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
        overview_open: bool,
    },
    SetFullscreen {
        enter: bool,
        title: String,
    },
    SetTopmost {
        topmost: bool,
        title: String,
    },
    PickTransferFolder {
        paths: Vec<PathBuf>,
        copy: bool,
        start: Option<PathBuf>,
    },
    RunFileOp(FileOp),
    ShowOverviewMenu {
        screen_x: i32,
        screen_y: i32,
        config: AppConfig,
        flags: OverviewMenuFlags,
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
    HideWindow,
    ApplyDpiRect {
        rect: RECT,
        title: Option<String>,
    },
    CaptureMouse,
    ReleaseMouse,
    ReleaseMouseAndSetTitle(String),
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
    rebuild_due: bool,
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
    /// Files whose metadata read failed (e.g. locked/inaccessible). Excluded from `rating_cache`
    /// so edits still refuse them and filters never misclassify them as unrated, while letting
    /// folder-wide rating scans finish instead of waiting on them forever.
    unreadable_ratings: HashSet<PathBuf>,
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
    sort_menu: SortMenuState,
    search_bar: SearchBarState,
    settings: SettingsState,
    info_hud_visible: bool,
    cached_histogram: Option<(PathBuf, HistogramData)>,
    /// Recently computed histograms, so returning to an image needs no GPU readback.
    recent_histograms: VecDeque<(CacheKey, HistogramData)>,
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
    /// The user is dragging the window or one of its edges.
    in_size_move: bool,
    last_resize: Option<Instant>,
    /// Fractions of a wheel notch not yet turned into a step, and when the last one arrived.
    wheel_nav: (f64, Instant),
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
    overview: Option<Box<Overview>>,
    /// Waits until changed ratings are saved, see `start_file_op`.
    pending_file_op: Option<Box<FileOp>>,
    file_op_running: bool,
    /// The user closed the window, but files are still being saved, moved or deleted.
    closing: bool,
    placement_saved: bool,
    last_transfer_dir: Option<PathBuf>,
}

impl WindowState {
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

    fn is_over_popup(&self, pt: (i32, i32)) -> bool {
        if self.settings.open {
            return false;
        }
        let (x_dip, y_dip) = self.px_to_dip(pt.0, pt.1);
        let (w_dip, h_dip) = self.renderer.client_size_dip();
        self.filter_menu.open
            || self.sort_menu.open
            || (self.search_bar.open
                && compute_search_bar_layout(w_dip, h_dip, self.bottom_bar_h_dip())
                    .bar_rect
                    .contains(x_dip, y_dip))
    }

    fn viewport_px(&self) -> ViewportRect {
        self.renderer
            .canvas_viewport_px(self.is_toolbar_shown(), self.has_gallery_strip())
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
        let key = self.renderer.current_key().cloned();
        if let Some((_, hist)) = self
            .recent_histograms
            .iter()
            .find(|(k, _)| Some(k) == key.as_ref())
        {
            self.cached_histogram = Some((path.clone(), hist.clone()));
            return;
        }
        if let Some((w, h, bgra)) = self.renderer.read_current_image_bgra() {
            let hist = compute_histogram(&bgra, w, h);
            self.cached_histogram = Some((path.clone(), hist.clone()));
            if let Some(key) = key {
                self.remember_histogram(key, hist);
            }
        }
    }

    fn remember_histogram(&mut self, key: CacheKey, hist: HistogramData) {
        self.recent_histograms.retain(|(k, _)| k != &key);
        self.recent_histograms.push_front((key, hist));
        self.recent_histograms.truncate(MAX_CACHED_HISTOGRAMS);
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
        if self.overview.is_some() {
            return compute_overview_toolbar_layout(
                client_w_dip,
                self.filter_menu.open || self.folder_index.filter.is_active(),
                self.sort_menu.open,
            );
        }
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
            self.sort_menu.open,
        )
    }

    fn save_config(&self) {
        if let Some(path) = AppConfig::default_config_path() {
            let _ = self.config.save_to_path(&path);
        }
    }

    fn show_toast(&mut self, msg: impl Into<String>) {
        if self.config.show_toasts {
            self.show_warning(msg);
        }
    }

    /// For problems with the user's files, which must be visible even with toasts turned off.
    fn show_warning(&mut self, msg: impl Into<String>) {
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
        if self.overview.is_some() {
            let folder = self.folder_index.folder.as_deref().unwrap_or(Path::new(""));
            let name = folder.file_name().map_or(folder.as_os_str(), |n| n);
            return format!("{}  —  Folder Overview", name.to_string_lossy());
        }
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

    /// Resizes the drawing surface, reloading everything if the GPU device was lost.
    fn resize_surface(&mut self, width_px: u32, height_px: u32, live: bool) {
        if let Err(err) = self.renderer.resize(width_px, height_px, live)
            && is_device_lost_error(&err)
            && self.renderer.recreate_device().is_ok()
        {
            if let Some(path) = self.current_path.clone() {
                let _ = self.open_path(path, true);
            }
            self.request_visible_thumbnails();
        }
    }

    /// Title update for continuous zooming or resizing: the settle timer catches up on the last one.
    fn throttled_title(&mut self) -> DeferredOp {
        if self.last_titlebar_update.elapsed() >= Duration::from_millis(TITLEBAR_THROTTLE_MS) {
            self.last_titlebar_update = Instant::now();
            self.titlebar_dirty = false;
            DeferredOp::SetTitle(self.format_current_title())
        } else {
            self.titlebar_dirty = true;
            DeferredOp::None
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
        if let Some(ov) = &self.overview {
            self.request_overview_thumbnails(ov);
            return;
        }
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
        if self.overview.is_some() {
            self.sync_overview();
            return;
        }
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
        // Avoid re-scanning & locking the queue every 200 ms while a batch is already queued,
        // while topping up automatically for huge (>4096-image) folders as earlier reads finish.
        if self.meta_worker.pending_read_count() >= 2048 {
            return;
        }
        let missing: Vec<PathBuf> = self
            .folder_index
            .all_items
            .iter()
            .filter(|p| {
                !self.rating_cache.contains_key(*p) && !self.unreadable_ratings.contains(*p)
            })
            .take(4096)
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

    /// Starts a background scan of `folder`; results of any older scan are then ignored.
    fn start_folder_scan(&mut self, folder: PathBuf) {
        self.folder_scan_gen = self.folder_scan_gen.wrapping_add(1);
        self.folder_scan_in_flight = true;
        self.folder_scan_pending = false;
        spawn_folder_scan(
            self.hwnd,
            Arc::clone(&self.alive),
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

    fn handle_sort_menu_click(&mut self, x_dip: f32, y_dip: f32) -> DeferredOp {
        let layout = self.sort_menu_layout();
        if let Some(hit) = hit_test_sort_menu(&layout, x_dip, y_dip) {
            if !hit.is_selected(self.config.sort_order()) {
                return self.change_sort_order(|c| hit.apply(c));
            }
        } else if !layout.card_rect.contains(x_dip, y_dip) {
            self.sort_menu.close();
            self.invalidate();
        }
        DeferredOp::None
    }

    fn change_sort_order(&mut self, change: impl FnOnce(&mut AppConfig)) -> DeferredOp {
        change(&mut self.config);
        self.save_config();
        self.last_synced_gallery_index = None;
        if let Some(folder) = self.folder_index.folder.clone() {
            self.start_folder_scan(folder);
        }
        // The open dropdown already shows the new order.
        if self.sort_menu.open {
            self.invalidate();
        } else {
            self.show_toast(format!("Sorted by {}", self.config.sort_order().label()));
        }
        DeferredOp::None
    }

    /// Drops everything cached for files that another program rewrote, and reloads the image on
    /// screen if it is one of them. External `.xmp` sidecar changes only refresh ratings without
    /// evicting pixels or triggering a folder rescan. Returns `(new_title, need_folder_rescan)`.
    fn reload_changed_files(&mut self, changed: &[PathBuf]) -> (Option<String>, bool) {
        if changed.is_empty() {
            // Buffer overflow: rescan folder, keep cached metadata intact.
            return (None, true);
        }
        let mut need_rescan = false;
        let mut current_changed = false;
        let mut meta_to_reread: Vec<PathBuf> = Vec::new();
        let want_bg_meta = self.overview.is_some() || self.folder_index.filter.needs_metadata();

        for path in changed {
            let is_xmp = path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("xmp"));
            if is_xmp {
                let Some(xmp_stem) = path.file_stem().map(|s| s.to_string_lossy().to_lowercase())
                else {
                    continue;
                };
                for item in &self.folder_index.all_items {
                    let matches_name = item
                        .file_name()
                        .is_some_and(|n| n.to_string_lossy().to_lowercase() == xmp_stem);
                    let matches_stem = item
                        .file_stem()
                        .is_some_and(|s| s.to_string_lossy().to_lowercase() == xmp_stem);
                    if (matches_name || matches_stem) && !self.meta_worker.has_pending_write_for(item)
                    {
                        self.rating_cache.remove(item);
                        self.unreadable_ratings.remove(item);
                        self.undo_stacks.remove(item);
                        if want_bg_meta || self.current_path.as_ref() == Some(item) {
                            meta_to_reread.push(item.clone());
                        }
                    }
                }
                continue;
            }

            need_rescan = true;
            self.ram_cache.remove_path(path);
            self.renderer.evict_path(path);
            self.recent_histograms.retain(|(k, _)| &k.path != path);
            if !self.meta_worker.has_pending_write_for(path) {
                self.rating_cache.remove(path);
                self.unreadable_ratings.remove(path);
                self.undo_stacks.remove(path);
                if want_bg_meta {
                    meta_to_reread.push(path.clone());
                }
            }
            if self.current_path.as_ref() == Some(path) {
                current_changed = true;
            }
        }

        if !meta_to_reread.is_empty() {
            self.meta_worker.request_read_batch(meta_to_reread);
            self.invalidate();
        }
        if current_changed
            && let Some(current) = self.current_path.clone()
            && current.is_file()
        {
            self.stop_anim_timer();
            self.cached_histogram = None;
            return (Some(self.open_path(current, true)), need_rescan);
        }
        (None, need_rescan)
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
        // Drop per-folder caches so switching folders never leaks RAM or applies stale ratings
        // later if the user returns after editing files in another app.
        self.rating_cache
            .retain(|p, _| self.meta_worker.has_pending_write_for(p));
        self.unreadable_ratings.clear();
        self.undo_stacks.clear();
        self.user_transforms.clear();
        self.raw_demosaic_toggled.clear();
        self.recent_histograms.clear();
        self.ram_cache.clear_folder_history();
        self.folder_index.filter.clear();
        self.folder_index.search_query.clear();
        self.search_bar.close_and_clear();
        self.filter_menu.open = false;
        self.filter_menu.hovered_hit = None;
        self.sort_menu.close();
        self.folder_index.clear(parent.clone());
        self.gallery_state.scroll_x_dip = 0.0;
        self.gallery_state.hovered_index = None;
        self.last_synced_gallery_index = None;
        self.start_folder_scan(parent.clone());

        let hwnd_raw = self.hwnd.0 as isize;
        let alive_w = Arc::clone(&self.alive);
        self.folder_watcher = FolderWatcher::start(
            parent,
            Arc::clone(&self.recent_self_write),
            move |changed| post_boxed(hwnd_raw, &alive_w, WM_APP_FOLDER_DIRTY, changed),
        );
    }

    fn schedule_neighbor_prefetch(&mut self, promote_next_to_vram: bool, rapid_scrub: bool) {
        let lookahead = if rapid_scrub { 8 } else { PREFETCH_AHEAD };
        let neighbors = self.folder_index.prefetch_neighbors_directional(
            lookahead,
            self.last_nav_dir,
            self.config.gallery_overflow,
        );
        let mut candidates = Vec::with_capacity(neighbors.len());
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
                        self.ram_cache.insert(key.clone(), decoded, pinned.as_ref());
                    }
                }
            }

            candidates.push(PrefetchCandidate {
                in_vram: self.renderer.has_vram_cached(&key),
                key,
                want_compact,
            });
        }
        let (to_decode, mut keep) = self.ram_cache.plan_prefetch(candidates);
        if promote_next_to_vram {
            // Once navigation pauses, drop stale FastPreview entries outside the active
            // neighborhood so idle RAM stays low while every neighbor remains hot.
            keep.extend(self.current_path.clone());
            self.ram_cache.retain_neighbors(&keep);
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
                spawn_anim_decode(
                    self.hwnd,
                    Arc::clone(&self.alive),
                    self.scheduler.generation_handle(),
                    path,
                    generation,
                );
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
                self.ram_cache.note_decoded(&key, &decoded);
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
                            let hist = compute_histogram(
                                &decoded.bgra,
                                decoded.meta.texture_width,
                                decoded.meta.texture_height,
                            );
                            self.cached_histogram = Some((key.path.clone(), hist.clone()));
                            self.remember_histogram(key.clone(), hist);
                        }
                        if decoded.meta.is_animated {
                            spawn_anim_decode(
                                self.hwnd,
                                Arc::clone(&self.alive),
                                self.scheduler.generation_handle(),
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
            } else {
                self.ram_cache.note_no_compact(event.key.path);
                // Plan again with full decodes, unless the image on screen is still loading:
                // its arrival does that, and must not have to compete for the CPU.
                if wanted_key.is_some() && self.renderer.current_key() == wanted_key.as_ref() {
                    let rapid = self.last_open_time.elapsed()
                        < Duration::from_millis(RAPID_SCRUB_WINDOW_MS);
                    self.schedule_neighbor_prefetch(false, rapid);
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
            self.ram_cache.note_decoded(&event.key, &decoded);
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
        // Saving would race with the move and could leave a stray sidecar behind.
        if self.file_op_running || self.pending_file_op.is_some() {
            return DeferredOp::None;
        }
        if !supports_embedded_metadata(&path) && !self.config.enable_xmp_sidecars {
            self.show_toast("Cannot embed metadata in this format — enable XMP sidecars in Settings");
            return DeferredOp::None;
        }
        let Some(prev) = cached_or_read_rating(&mut self.rating_cache, &path) else {
            self.show_warning(UNREADABLE_RATING);
            return DeferredOp::None;
        };
        self.unreadable_ratings.remove(&path);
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
        self.show_rating_toast("", next);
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
        if self.file_op_running || self.pending_file_op.is_some() {
            return DeferredOp::None;
        }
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
        self.show_rating_toast("Undone: ", prev);
        if self.folder_index.filter.needs_metadata() {
            self.rebuild_gallery_filter_and_search();
        }
        self.invalidate();
        DeferredOp::SetTitle(self.format_current_title())
    }

    /// Fullscreen hides the title bar, the only other place that confirms a rating or flag.
    fn show_rating_toast(&mut self, prefix: &str, meta: ImageRatingMeta) {
        if !self.fullscreen {
            return;
        }
        let stars = match meta.rating {
            0 => "Unrated".to_string(),
            n => "★".repeat(usize::from(n)),
        };
        let flag = match meta.pick_label {
            PICK_ACCEPTED => " · Accepted",
            PICK_REJECTED => " · Rejected",
            _ => "",
        };
        self.show_toast(format!("{prefix}{stars}{flag}"));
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
        if !self.render_frame() {
            return;
        }
        if self.renderer.recreate_device().is_err() {
            // The GPU may still be resetting (driver update, display switch): try again shortly.
            unsafe {
                let _ = SetTimer(Some(self.hwnd), TIMER_DEVICE_RETRY, DEVICE_RETRY_DELAY_MS, None);
            }
            return;
        }
        if let Some(path) = self.current_path.clone() {
            let _ = self.open_path(path, true);
        }
        self.request_visible_thumbnails();
        // Callers validate the window right after this, which would leave the new surface blank.
        self.render_frame();
    }

    /// Draws one frame; returns `true` if the GPU device is gone.
    fn render_frame(&mut self) -> bool {
        let img_tex_size = self
            .current_meta
            .as_ref()
            .map(|m| (m.texture_width, m.texture_height));
        let has_alpha = self.current_meta.as_ref().is_some_and(|m| m.has_alpha);
        let toolbar = self.toolbar_layout();
        let toast_message = self.active_toast_text().map(str::to_string);
        let overview = self.overview.as_ref().map(|ov| OverviewFrame {
            state: &ov.ui,
            grid: self.overview_grid(),
            bar: self.overview_bar(ov.ui.selected_count()),
            status: status_text(
                ov.ui.selected_count(),
                self.folder_index.items.len(),
                self.folder_index.all_items.len(),
                ov.ratings_left,
            ),
        });
        // The overview covers the canvas, so nothing of the image is drawn below it.
        let covered = overview.is_some();
        let histogram = self
            .cached_histogram
            .as_ref()
            .filter(|(p, _)| self.current_path.as_ref() == Some(p))
            .map(|(_, h)| h);
        let params = RenderFrameParams {
            camera: &self.camera,
            transform: self.combined_transform(),
            img_tex_size: img_tex_size.filter(|_| !covered),
            img_has_alpha: has_alpha && !covered,
            config: &self.config,
            show_toolbar: self.is_toolbar_shown(),
            show_gallery: self.is_gallery_shown(),
            toolbar: &toolbar,
            hovered_toolbar: self.hovered_toolbar,
            gallery_items: &self.folder_index.items,
            gallery_total_count: self.folder_index.all_items.len(),
            gallery_filter: &self.folder_index.filter,
            filter_menu: &self.filter_menu,
            sort_menu: &self.sort_menu,
            search_bar: &self.search_bar,
            active_folder_index: self.folder_index.current_index,
            ratings: &self.rating_cache,
            gallery_state: &self.gallery_state,
            settings: &self.settings,
            info_hud_visible: self.info_hud_visible && !covered,
            current_path: self.current_path.as_deref(),
            current_meta: self.current_meta.as_ref(),
            anim_frame_info: self.anim_frame_info(),
            histogram,
            toast_message: toast_message.as_deref(),
            tooltip: self.active_tooltip.as_ref(),
            interactive_motion: self.interactive_motion,
            status_hint: self.status_hint.as_deref().filter(|_| !covered),
            suppress_empty_prompt: self.loading_initial || covered,
            overview,
        };
        matches!(self.renderer.render(&params), Ok(RenderOutcome::DeviceLost))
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
            ToolbarIcon::Sort => self.handle_action(Action::ToggleSortMenu),
            ToolbarIcon::Overview => self.handle_action(Action::ToggleOverview),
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
                    overview_open: self.overview.is_some(),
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
                self.relayout_overview();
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
                if self.slideshow_active && !self.slideshow_paused {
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
            MenuCommand::CopyPath if self.overview.is_some() => self.handle_action(Action::CopyPath),
            MenuCommand::OverviewOpen => self.open_overview_selection(),
            MenuCommand::OverviewSelectAll => {
                self.overview_select_all();
                DeferredOp::None
            }
            MenuCommand::OverviewCopyTo => self.pick_transfer_folder(true),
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
        if self.overview.is_some()
            && let Some(op) = self.handle_overview_action(action)
        {
            return op;
        }
        match action {
            Action::ToggleOverview => {
                if self.overview.is_some() {
                    self.close_overview(None)
                } else {
                    self.open_overview()
                }
            }
            Action::MoveToFolder => self.pick_transfer_folder(false),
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
                    self.sort_menu.close();
                }
                self.save_config();
                self.refit_if_needed();
                self.relayout_overview();
                self.invalidate();
                DeferredOp::SetTitle(self.format_current_title())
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
                    self.invalidate();
                }
                DeferredOp::SetTitle(self.format_current_title())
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
                self.start_file_op(FileOp { kind: FileOpKind::Recycle, paths: vec![path] })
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
                if self.demosaicing_current {
                    self.show_toast("Demosaicing RAW…");
                }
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
            Action::CloseWindow => self.request_close(),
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
                self.invalidate();
                DeferredOp::None
            }
            Action::ReverseSort => {
                self.change_sort_order(|c| c.sort_descending = !c.sort_descending)
            }
        }
    }
}

/// Folder overview (`Action::ToggleOverview`). All of its state is created on opening and dropped
/// on closing, so it costs normal viewing nothing.
impl WindowState {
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
        let hwnd_raw = self.hwnd.0 as isize;
        let alive = Arc::clone(&self.alive);
        ThumbnailScheduler::with_decoder(dim, decode_overview_thumbnail, move || {
            post_wakeup(hwnd_raw, &alive, WM_APP_OVERVIEW_THUMB);
        })
    }

    fn open_overview(&mut self) -> DeferredOp {
        if self.folder_index.folder.is_none() {
            self.show_toast("Open an image first to see its folder");
            return DeferredOp::None;
        }
        if self.slideshow_active {
            self.handle_action(Action::ToggleSlideshow);
        }
        self.clear_tooltip();
        self.dragging = false;
        self.gallery_drag = None;
        self.gallery_state.scrollbar_dragging = false;
        self.gallery_state.scrollbar_hovered = false;
        self.gallery_state.hovered_index = None;
        let grid = self.overview_grid();
        let thumb_dim = grid.thumb_dim(self.dpi);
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
            rebuild_due: false,
        }));
        self.sync_overview();
        self.prefetch_missing_folder_metadata();
        self.invalidate();
        DeferredOp::ReleaseMouseAndSetTitle(self.format_current_title())
    }

    /// Returns to normal viewing, showing `open` if given.
    fn close_overview(&mut self, open: Option<PathBuf>) -> DeferredOp {
        if self.overview.take().is_none() {
            return DeferredOp::None;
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
            if let Some(ref anim) = self.active_anim
                && !self.anim_paused
            {
                let delay = anim.frames.get(self.anim_frame_idx).map_or(100, |f| f.delay_ms);
                unsafe {
                    let _ = SetTimer(Some(self.hwnd), TIMER_ANIM_FRAME, delay, None);
                }
            }
            // Its handler returns the freed video memory to the system.
            unsafe {
                let _ = SetTimer(
                    Some(self.hwnd),
                    TIMER_PREFETCH_PROMOTE,
                    PREFETCH_PROMOTE_DELAY_MS,
                    None,
                );
            }
        }
        self.invalidate();
        DeferredOp::ReleaseMouseAndSetTitle(self.format_current_title())
    }

    /// Images whose stars and flag have not been read yet (excluding files that failed to read).
    fn unread_ratings(&self) -> usize {
        self.folder_index
            .all_items
            .iter()
            .filter(|p| {
                !self.rating_cache.contains_key(*p) && !self.unreadable_ratings.contains(*p)
            })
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
        let dim = grid.thumb_dim(self.dpi);
        if let Some(ov) = self.overview.as_mut() {
            ov.ui.relayout(&grid);
            if ov.thumb_dim != dim {
                ov.thumbs.set_max_dim(dim);
                ov.thumb_dim = dim;
            }
        }
        self.request_visible_thumbnails();
        self.invalidate();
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
            .filter(|p| {
                !self.rating_cache.contains_key(*p) && !self.unreadable_ratings.contains(*p)
            })
            .cloned()
            .collect();
        self.meta_worker.request_read_batch(unrated);
    }

    fn receive_overview_thumbs(&mut self) {
        let Some(ov) = self.overview.as_ref() else {
            return;
        };
        let batch = ov.thumbs.drain_ready_with_dim();
        let visible = self.overview_grid().visible_range(ov.ui.scroll_y_dip);
        let shown = self.folder_index.items.get(visible).unwrap_or_default();
        let mut redraw = false;
        for (thumb, decoded_dim) in &batch {
            redraw |= self.renderer.upload_overview_thumbnail(thumb, *decoded_dim).is_ok()
                && shown.contains(&thumb.path);
        }
        if redraw {
            self.invalidate();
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

    fn open_overview_selection(&mut self) -> DeferredOp {
        match self.overview_focused_path() {
            Some(path) => {
                if let (Some(prev), Some(next)) =
                    (self.folder_index.current_index, self.folder_index.find_index(&path))
                {
                    self.last_nav_dir = if next < prev { -1 } else { 1 };
                }
                self.close_overview(Some(path))
            }
            None => DeferredOp::None,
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
            self.invalidate();
        }
    }

    fn move_overview_cursor(&mut self, step: CursorMove, ctrl: bool, shift: bool) {
        let grid = self.overview_grid();
        if let Some(ov) = self.overview.as_mut() {
            ov.ui.move_cursor(&self.folder_index.items, &grid, step, ctrl, shift);
        }
        self.request_visible_thumbnails();
        self.invalidate();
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

    /// What `action` does while the overview is open; `None` if the same as always.
    fn handle_overview_action(&mut self, action: Action) -> Option<DeferredOp> {
        if let Some(edit) = RatingEdit::from_action(action) {
            return Some(self.rate_overview_selection(edit));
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
            | Action::CloseWindow => return None,
            Action::NextImage => CursorMove::Right,
            Action::PrevImage => CursorMove::Left,
            Action::FirstImage => CursorMove::First,
            Action::LastImage => CursorMove::Last,
            Action::StepBackBatch => CursorMove::PageUp,
            Action::StepForwardBatch => CursorMove::PageDown,
            Action::ZoomIn => {
                self.change_overview_card_size(1);
                return Some(DeferredOp::None);
            }
            Action::ZoomOut => {
                self.change_overview_card_size(-1);
                return Some(DeferredOp::None);
            }
            Action::UndoMetadata => return Some(self.undo_overview_rating()),
            Action::DeleteToRecycleBin => {
                return Some(match self.overview_targets() {
                    Some(paths) => self.start_file_op(FileOp { kind: FileOpKind::Recycle, paths }),
                    None => DeferredOp::None,
                });
            }
            Action::CopyPath => {
                if let Some(paths) = self.overview_targets()
                    && copy_paths_to_clipboard(self.hwnd, &paths)
                {
                    self.show_toast(if paths.len() == 1 {
                        "Copied file path to clipboard".to_string()
                    } else {
                        format!("Copied {} file paths to clipboard", paths.len())
                    });
                }
                return Some(DeferredOp::None);
            }
            Action::FileProperties => {
                return Some(
                    self.overview_focused_path()
                        .map_or(DeferredOp::None, DeferredOp::ShowFileProperties),
                );
            }
            Action::RevealInExplorer => {
                return Some(match self.overview_focused_path() {
                    Some(path) => DeferredOp::RevealInExplorer {
                        path,
                        pref: self.config.file_manager,
                        rustyfiles_path: self.config.rustyfiles_path.clone(),
                    },
                    None => DeferredOp::None,
                });
            }
            // Everything else is about the single image, which is not on screen.
            _ => return Some(DeferredOp::None),
        };
        self.move_overview_cursor(step, false, false);
        Some(DeferredOp::None)
    }

    /// Fixed keys of the grid. They need the state of Shift and Ctrl, unlike bindable actions.
    fn handle_overview_key(&mut self, vk: u16) -> Option<DeferredOp> {
        let down = |key: i32| unsafe { GetKeyState(key) < 0 };
        let ctrl = down(VK_CONTROL.0 as i32);
        let shift = down(VK_SHIFT.0 as i32);
        if down(VK_MENU.0 as i32) {
            return None;
        }
        let step = match vk {
            0x25 => CursorMove::Left,
            0x26 => CursorMove::Up,
            0x27 => CursorMove::Right,
            0x28 => CursorMove::Down,
            0x21 => CursorMove::PageUp,
            0x22 => CursorMove::PageDown,
            0x23 => CursorMove::Last,
            0x24 => CursorMove::First,
            0x0D => return Some(self.open_overview_selection()),
            0x20 => {
                if let Some(ov) = self.overview.as_mut()
                    && let Some(cursor) = ov.ui.cursor()
                {
                    ov.ui.toggle(&self.folder_index.items, cursor);
                    self.invalidate();
                }
                return Some(DeferredOp::None);
            }
            0x41 if ctrl && !shift => {
                self.overview_select_all();
                return Some(DeferredOp::None);
            }
            0x1B => {
                if let Some(ov) = self.overview.as_mut()
                    && ov.ui.selected_count() > 0
                {
                    ov.ui.clear_selection();
                    self.invalidate();
                    return Some(DeferredOp::None);
                }
                return Some(self.close_overview(None));
            }
            _ => return None,
        };
        self.move_overview_cursor(step, ctrl, shift);
        Some(DeferredOp::None)
    }

    fn overview_hit(&self, x_dip: f32, y_dip: f32) -> Option<OverviewHit> {
        let ov = self.overview.as_ref()?;
        let bar = self.overview_bar(ov.ui.selected_count());
        ov.ui.hit_test(&self.overview_grid(), &bar, x_dip, y_dip)
    }

    fn overview_mouse_down(&mut self, x_dip: f32, y_dip: f32, wparam: WPARAM, double: bool) -> DeferredOp {
        let (ctrl, shift) = ((wparam.0 & 0x0008) != 0, (wparam.0 & 0x0004) != 0);
        let hit = self.overview_hit(x_dip, y_dip);
        let grid = self.overview_grid();
        let Some(ov) = self.overview.as_mut() else {
            return DeferredOp::None;
        };
        let items = &self.folder_index.items;
        match hit {
            Some(OverviewHit::Card { index, on_check: false }) if double && !ctrl && !shift => {
                ov.ui.select_only(items, index);
                return self.open_overview_selection();
            }
            Some(OverviewHit::Card { index, on_check }) => {
                ov.ui.click(items, index, ctrl || on_check, shift);
            }
            Some(OverviewHit::Scrollbar) => {
                ov.ui.grab_scrollbar(&grid, y_dip);
                self.request_visible_thumbnails();
                self.invalidate();
                return DeferredOp::CaptureMouse;
            }
            Some(OverviewHit::Button(button)) => return self.press_overview_button(button),
            None if y_dip < grid.area.bottom && !ctrl && !shift => ov.ui.clear_selection(),
            None => {}
        }
        self.invalidate();
        DeferredOp::None
    }

    fn press_overview_button(&mut self, button: OverviewButton) -> DeferredOp {
        match button {
            OverviewButton::SelectAll => {
                let all = self.folder_index.items.len();
                if let Some(ov) = self.overview.as_mut()
                    && ov.ui.selected_count() == all
                {
                    ov.ui.clear_selection();
                    self.invalidate();
                } else {
                    self.overview_select_all();
                }
                DeferredOp::None
            }
            OverviewButton::MoveTo => self.pick_transfer_folder(false),
            OverviewButton::CopyTo => self.pick_transfer_folder(true),
            OverviewButton::Recycle => self.handle_action(Action::DeleteToRecycleBin),
            OverviewButton::SmallerCards => self.handle_action(Action::ZoomOut),
            OverviewButton::LargerCards => self.handle_action(Action::ZoomIn),
        }
    }

    fn overview_context_menu(&mut self, x_dip: f32, y_dip: f32, screen: POINT) -> DeferredOp {
        let hit = self.overview_hit(x_dip, y_dip);
        let Some(ov) = self.overview.as_mut() else {
            return DeferredOp::None;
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
        self.invalidate();
        DeferredOp::ShowOverviewMenu {
            screen_x: screen.x,
            screen_y: screen.y,
            config: self.config.clone(),
            flags,
        }
    }

    fn rate_overview_selection(&mut self, edit: RatingEdit) -> DeferredOp {
        if self.file_op_running || self.pending_file_op.is_some() {
            return DeferredOp::None;
        }
        let Some(mut paths) = self.overview_targets() else {
            return DeferredOp::None;
        };
        let selected = paths.len();
        if !self.config.enable_xmp_sidecars {
            paths.retain(|p| supports_embedded_metadata(p));
        }
        if paths.is_empty() {
            self.show_toast("Cannot embed metadata in this format — enable XMP sidecars in Settings");
            return DeferredOp::None;
        }
        let unread = paths.iter().filter(|p| !self.rating_cache.contains_key(*p)).count();
        if unread > MAX_BLOCKING_RATING_READS {
            self.prefetch_missing_folder_metadata();
            self.show_toast("Still reading ratings, try again in a moment");
            return DeferredOp::None;
        }
        let before: Option<Vec<ImageRatingMeta>> = paths
            .iter()
            .map(|p| cached_or_read_rating(&mut self.rating_cache, p))
            .collect();
        let Some(before) = before else {
            self.show_warning(UNREADABLE_RATING);
            return DeferredOp::None;
        };
        for p in &paths {
            self.unreadable_ratings.remove(p);
        }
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
            if ov.undo.len() >= MAX_UNDO_PER_IMAGE {
                ov.undo.remove(0);
            }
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
        self.after_overview_rating()
    }

    fn undo_overview_rating(&mut self) -> DeferredOp {
        if self.file_op_running || self.pending_file_op.is_some() {
            return DeferredOp::None;
        }
        let Some(paths) = self.overview.as_mut().and_then(|ov| ov.undo.pop()) else {
            return DeferredOp::None;
        };
        let mut count = 0;
        for path in &paths {
            if let Some(prev) = self.undo_stacks.get_mut(path).and_then(Vec::pop) {
                self.save_rating(path, prev);
                count += 1;
            }
        }
        self.show_toast(format!("Undone for {count} image{}", if count == 1 { "" } else { "s" }));
        self.after_overview_rating()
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

    fn after_overview_rating(&mut self) -> DeferredOp {
        if self.folder_index.filter.needs_metadata() {
            self.rebuild_gallery_filter_and_search();
        }
        self.invalidate();
        DeferredOp::None
    }
}

/// Batch file operations, on the overview's selection or the viewed image.
impl WindowState {
    fn pick_transfer_folder(&mut self, copy: bool) -> DeferredOp {
        let paths = if self.overview.is_some() {
            self.overview_targets()
        } else {
            self.current_path.clone().map(|p| vec![p])
        };
        let Some(paths) = paths else {
            return DeferredOp::None;
        };
        let start = self
            .last_transfer_dir
            .clone()
            .or_else(|| self.folder_index.folder.clone());
        DeferredOp::PickTransferFolder { paths, copy, start }
    }

    /// Starts `op` now, or as soon as pending rating changes are saved into the files.
    fn start_file_op(&mut self, op: FileOp) -> DeferredOp {
        if self.file_op_running || self.pending_file_op.is_some() {
            self.show_warning("Another file operation is still running");
            return DeferredOp::None;
        }
        if self.meta_worker.has_pending_writes() {
            self.show_toast("Saving ratings first…");
            self.pending_file_op = Some(Box::new(op));
            return DeferredOp::None;
        }
        self.file_op_running = true;
        DeferredOp::RunFileOp(op)
    }

    /// Forgets the files that are gone and returns the new title.
    fn finish_file_op(&mut self, op: &FileOp, result: Result<bool, String>) -> String {
        self.file_op_running = false;
        let removed = match op.kind {
            FileOpKind::Copy(_) => HashSet::new(),
            FileOpKind::Move(_) | FileOpKind::Recycle => op.removed_paths(),
        };
        match (&op.kind, result) {
            (_, Err(e)) => self.show_warning(e),
            (FileOpKind::Copy(_), Ok(true)) => self.show_toast(op.describe(op.paths.len())),
            (FileOpKind::Copy(_), Ok(false)) => self.show_warning("Not all files were copied"),
            (_, Ok(_)) if !removed.is_empty() => self.show_toast(op.describe(removed.len())),
            // Cancelled before anything happened.
            (_, Ok(_)) => {}
        }
        if removed.is_empty() {
            return self.format_current_title();
        }
        for path in &removed {
            self.ram_cache.remove_path(path);
            self.renderer.evict_path(path);
            self.rating_cache.remove(path);
            self.unreadable_ratings.remove(path);
            self.undo_stacks.remove(path);
            self.user_transforms.remove(path);
            self.raw_demosaic_toggled.remove(path);
        }
        if let Some(ov) = self.overview.as_mut() {
            for entry in &mut ov.undo {
                entry.retain(|p| !removed.contains(p));
            }
            ov.undo.retain(|entry| !entry.is_empty());
        }
        self.recent_histograms.retain(|(k, _)| !removed.contains(&k.path));
        // Messages were handled meanwhile, so another folder may be open by now; its list then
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
        self.invalidate();
        self.format_current_title()
    }

    /// Closes the window once no file is being changed any more. Ratings are saved in the
    /// background, so for those it disappears right away.
    fn request_close(&mut self) -> DeferredOp {
        self.closing = true;
        if self.file_op_running || self.pending_file_op.is_some() {
            self.show_warning("Closing as soon as the files are done…");
            return DeferredOp::None;
        }
        if !self.meta_worker.has_pending_writes() {
            return DeferredOp::DestroyWindow;
        }
        // Kept, only hidden: Windows gives programs without a window no time at shutdown.
        self.save_window_placement();
        self.folder_watcher = None;
        self.single_instance_server = None;
        self.stop_anim_timer();
        unsafe {
            let _ = SetTimer(Some(self.hwnd), TIMER_CLOSE_WHEN_IDLE, 50, None);
        }
        DeferredOp::HideWindow
    }

    /// Windows is about to log off or shut down. Returns whether it may go ahead.
    fn prepare_shutdown(&mut self) -> bool {
        let reason = if self.file_op_running || self.pending_file_op.is_some() {
            w!("Images are still being moved, copied or deleted.")
        } else if !self.meta_worker.wait_for_writes(SHUTDOWN_SAVE_TIME) {
            w!("Ratings are still being saved.")
        } else {
            return true;
        };
        unsafe {
            let _ = ShutdownBlockReasonCreate(self.hwnd, reason);
        }
        false
    }

    fn save_window_placement(&mut self) {
        if std::mem::replace(&mut self.placement_saved, true) {
            return;
        }
        let hwnd = self.hwnd;
        // Save normal window bounds & maximized state (use saved_placement when fullscreen).
        let wp = if self.fullscreen {
            self.saved_placement
        } else {
            let mut cur = WINDOWPLACEMENT {
                length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
                ..Default::default()
            };
            if unsafe { GetWindowPlacement(hwnd, &mut cur) }.is_ok() {
                cur
            } else {
                self.saved_placement
            }
        };
        // Placement is relative to the work area, window creation to the screen; without this
        // the window drifts on every restart when the taskbar is at the top or left.
        let mut rc = wp.rcNormalPosition;
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if unsafe {
            GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut mi)
        }
        .as_bool()
        {
            let (dx, dy) = (
                mi.rcWork.left - mi.rcMonitor.left,
                mi.rcWork.top - mi.rcMonitor.top,
            );
            rc.left += dx;
            rc.right += dx;
            rc.top += dy;
            rc.bottom += dy;
        }
        let w = (rc.right - rc.left).clamp(320, 16_384) as u32;
        let h = (rc.bottom - rc.top).clamp(240, 16_384) as u32;
        let maximized = wp.showCmd == SW_SHOWMAXIMIZED.0 as u32
            || (wp.flags.0 & WPF_RESTORETOMAXIMIZED.0) != 0;
        self.config.window_x = Some(rc.left);
        self.config.window_y = Some(rc.top);
        self.config.window_width = w;
        self.config.window_height = h;
        self.config.window_maximized = maximized;
        if let Some(path) = AppConfig::default_config_path() {
            // Reload latest on-disk config before updating geometry so closing an older
            // window never clobbers settings changed in another instance.
            // If it can't be read right now, never write factory defaults over it.
            let mut latest =
                AppConfig::try_load(&path).unwrap_or_else(|| self.config.clone());
            latest.window_x = Some(rc.left);
            latest.window_y = Some(rc.top);
            latest.window_width = w;
            latest.window_height = h;
            latest.window_maximized = maximized;
            let _ = latest.save_to_path(&path);
        }
    }

    fn show_no_image(&mut self) {
        self.renderer.clear_image();
        self.current_path = None;
        self.current_meta = None;
        self.status_hint = Some(
            if self.folder_index.all_items.is_empty() {
                "Folder is empty"
            } else {
                "No images match current filter"
            }
            .to_string(),
        );
        self.invalidate();
    }
}

fn set_window_title(hwnd: HWND, title: &str) {
    let wide: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        // Even an unchanged title makes Windows redraw the whole frame.
        let mut shown = vec![0u16; wide.len() + 1];
        let len = GetWindowTextW(hwnd, &mut shown) as usize;
        if shown[..len] == wide[..wide.len() - 1] {
            return;
        }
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
            post_wakeup(hwnd_raw, &alive_thumb, WM_APP_THUMB_READY);
        });

        let alive_meta = Arc::clone(&alive);
        let recent_self_write = RecentSelfWrite::default();
        let meta_worker = MetadataWorker::new(Arc::clone(&recent_self_write), move |event| {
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
            recent_self_write,
            config,
            camera: CanvasCamera::default(),
            current_path: initial_path.clone(),
            current_meta: None,
            rating_cache: HashMap::new(),
            unreadable_ratings: HashSet::new(),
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
            sort_menu: SortMenuState::default(),
            search_bar: SearchBarState::default(),
            settings: SettingsState::default(),
            info_hud_visible: false,
            cached_histogram: None,
            recent_histograms: VecDeque::new(),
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
            in_size_move: false,
            last_resize: None,
            wheel_nav: (0.0, Instant::now()),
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
            overview: None,
            pending_file_op: None,
            file_op_running: false,
            closing: false,
            placement_saved: false,
            last_transfer_dir: None,
        };

        if let Some(ref p) = initial_path {
            state.ensure_folder_loaded(p);
            state.request_metadata_if_needed(p);
        }

        let mut initial_title = state.format_current_title();
        // The early decode bypasses `open_path`, so publish its generation here.
        state.scheduler.set_generation(state.decode_generation);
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

    if msg == WM_APP_OPEN_EXTERNAL {
        // Restoring sends WM_SIZE synchronously, which must not find the state already borrowed.
        unsafe {
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            }
            let _ = SetForegroundWindow(hwnd);
        }
    }

    let Ok(mut state) = cell.try_borrow_mut() else {
        match msg {
            // The default would destroy the window in the middle of something. Try again later.
            WM_CLOSE => {
                let _ = unsafe { PostMessageW(Some(hwnd), msg, wparam, lparam) };
                return LRESULT(0);
            }
            WM_QUERYENDSESSION => return LRESULT(0),
            _ => {}
        }
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    };

    // Quick clicks on a popup are two clicks, not a double-click on the image behind it.
    let msg = if msg == WM_LBUTTONDBLCLK && state.is_over_popup(signed_point(lparam)) {
        WM_LBUTTONDOWN
    } else {
        msg
    };

    let (handled, deferred) = match msg {
        WM_SIZE => {
            if wparam.0 == SIZE_MINIMIZED as usize {
                state.was_minimized = true;
                unsafe {
                    let _ = KillTimer(Some(hwnd), TIMER_ANIM_FRAME);
                    let _ = KillTimer(Some(hwnd), TIMER_SLIDESHOW);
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
                    let now = Instant::now();
                    let live = state.in_size_move
                        || state.last_resize.replace(now).is_some_and(|t| {
                            now.duration_since(t) < Duration::from_millis(LIVE_RESIZE_GAP_MS)
                        });
                    if live {
                        state.schedule_hq_settle();
                    }
                    state.resize_surface(w, h, live);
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
                        op = if live {
                            state.throttled_title()
                        } else {
                            DeferredOp::SetTitle(state.format_current_title())
                        };
                    }
                    if restored_from_min {
                        if state.slideshow_active && !state.slideshow_paused {
                            let ms = state.config.slideshow_interval_ms.max(500);
                            unsafe {
                                let _ = SetTimer(Some(hwnd), TIMER_SLIDESHOW, ms, None);
                            }
                        }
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
                    if state.overview.is_some() {
                        state.relayout_overview();
                    } else {
                        state.request_visible_thumbnails();
                    }
                    state.render_now();
                    // Validate client rect so Windows doesn't immediately dispatch a redundant WM_PAINT.
                    unsafe {
                        let _ = ValidateRect(Some(hwnd), None);
                    }
                }
                (Some(LRESULT(0)), op)
            }
        }
        WM_ENTERSIZEMOVE | WM_EXITSIZEMOVE => {
            state.in_size_move = msg == WM_ENTERSIZEMOVE;
            if !state.in_size_move && state.renderer.has_spare_buffer() {
                state.schedule_hq_settle();
            }
            (None, DeferredOp::None)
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
            state.relayout_overview();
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
        WM_APP_OVERVIEW_THUMB => {
            state.receive_overview_thumbs();
            (Some(LRESULT(0)), DeferredOp::None)
        }
        WM_APP_META_EVENT => {
            let event = unsafe { *Box::from_raw(lparam.0 as *mut MetadataEvent) };
            let op = match event {
                MetadataEvent::Read { path, meta } => {
                    state.unreadable_ratings.remove(&path);
                    // Only populate if the user hasn't already optimistically edited this image.
                    let inserted = !state.rating_cache.contains_key(&path);
                    state.rating_cache.entry(path.clone()).or_insert(meta);
                    let mut changed = false;
                    if let Some(ov) = state.overview.as_mut()
                        && inserted
                    {
                        // Selected images, stars and flags can be anywhere on screen. Unlike the
                        // strip's timer below this one is not pushed back by further events, so a
                        // large folder fills in while it is being read.
                        if !std::mem::replace(&mut ov.rebuild_due, true) {
                            unsafe {
                                let _ = SetTimer(
                                    Some(hwnd),
                                    TIMER_FILTER_REBUILD,
                                    OVERVIEW_REBUILD_DELAY_MS,
                                    None,
                                );
                            }
                        }
                    } else if state.folder_index.filter.needs_metadata() && inserted {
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
                MetadataEvent::ReadFailed { path } => {
                    // Mark read attempted so overview scans never stall forever, while keeping
                    // `path` out of `rating_cache` so edits still refuse it and filters never
                    // treat it as unrated.
                    if state.unreadable_ratings.insert(path) {
                        if let Some(ov) = state.overview.as_mut() {
                            if !std::mem::replace(&mut ov.rebuild_due, true) {
                                unsafe {
                                    let _ = SetTimer(
                                        Some(hwnd),
                                        TIMER_FILTER_REBUILD,
                                        OVERVIEW_REBUILD_DELAY_MS,
                                        None,
                                    );
                                }
                            }
                        } else if state.folder_index.filter.needs_metadata() {
                            unsafe {
                                let _ = SetTimer(Some(hwnd), TIMER_FILTER_REBUILD, 50, None);
                            }
                        }
                    }
                    DeferredOp::None
                }
                MetadataEvent::Written { path, outcome } => {
                    let saved = matches!(
                        outcome,
                        Ok(WriteOutcome::WrittenEmbedded | WriteOutcome::WrittenSidecar(_))
                    );
                    let mut title_changed = false;
                    if !saved && !state.meta_worker.has_pending_write_for(&path) {
                        // Nothing was saved (and no newer write is queued): show what the file
                        // really holds again.
                        state.rating_cache.remove(&path);
                        state.undo_stacks.remove(&path);
                        state.meta_worker.request_read(path.clone());
                        if state.folder_index.filter.needs_metadata() {
                            state.rebuild_gallery_filter_and_search();
                        }
                        state.invalidate();
                        title_changed = state.current_path.as_ref() == Some(&path);
                    }
                    match &outcome {
                        Ok(WriteOutcome::SkippedSidecarsDisabled) => {
                            state.show_toast(
                                "Cannot embed metadata in this format — enable XMP sidecars in Settings",
                            );
                        }
                        Err(err) => {
                            // Never move or copy files whose pending rating write just failed.
                            if state
                                .pending_file_op
                                .as_ref()
                                .is_some_and(|op| op.paths.contains(&path))
                            {
                                state.pending_file_op = None;
                                state.show_warning(format!(
                                    "File operation cancelled — rating not saved: {err}"
                                ));
                            } else {
                                state.show_warning(format!("Rating not saved: {err}"));
                            }
                        }
                        Ok(WriteOutcome::WrittenEmbedded | WriteOutcome::WrittenSidecar(_)) => {}
                    }
                    if state.pending_file_op.is_some()
                        && !state.meta_worker.has_pending_writes()
                        && let Some(op) = state.pending_file_op.take()
                    {
                        state.start_file_op(*op)
                    } else if title_changed {
                        DeferredOp::SetTitle(state.format_current_title())
                    } else {
                        DeferredOp::None
                    }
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
            let op = if let Some(path) = ext_path {
                // Closed during a file operation, but wanted again before that has finished.
                if state.file_op_running || state.pending_file_op.is_some() {
                    state.closing = false;
                }
                let target = if path.is_dir() {
                    first_image_in_folder(&path, &state.config).unwrap_or(path)
                } else {
                    with_on_disk_name(path)
                };
                state.close_overview(None);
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
            // Apply this result even if a rescan is due: continuous changes in the folder would
            // otherwise keep superseding the scans and the list would never update.
            let is_latest = scan.scan_gen == state.folder_scan_gen;
            if state.folder_scan_pending
                && let Some(folder) = state.folder_index.folder.clone()
            {
                state.start_folder_scan(folder);
            }
            let op = if is_latest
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
                if state.overview.is_some() || state.folder_index.filter.needs_metadata() {
                    state.prefetch_missing_folder_metadata();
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
            let changed = unsafe { *Box::from_raw(lparam.0 as *mut Vec<PathBuf>) };
            let (title, need_rescan) = state.reload_changed_files(&changed);
            if need_rescan {
                if state.folder_scan_in_flight {
                    state.folder_scan_pending = true;
                } else if let Some(folder) = state.folder_index.folder.clone() {
                    state.start_folder_scan(folder);
                }
            }
            (
                Some(LRESULT(0)),
                title.map_or(DeferredOp::None, DeferredOp::SetTitle),
            )
        }
        WM_PAINT => {
            state.render_now();
            unsafe {
                let _ = ValidateRect(Some(hwnd), None);
            }
            (Some(LRESULT(0)), DeferredOp::None)
        }
        WM_TIMER if wparam.0 == TIMER_CLOSE_WHEN_IDLE => {
            let op = if state.closing && !state.meta_worker.has_pending_writes() {
                DeferredOp::DestroyWindow
            } else {
                DeferredOp::None
            };
            (Some(LRESULT(0)), op)
        }
        WM_TIMER => {
            if wparam.0 == TIMER_SETTLE_HQ {
                unsafe {
                    let _ = KillTimer(Some(hwnd), TIMER_SETTLE_HQ);
                }
                state.interactive_motion = false;
                if !state.in_size_move && state.renderer.has_spare_buffer() {
                    let (w, h) = state.renderer.client_size_px();
                    state.resize_surface(w, h, false);
                    // New buffers are blank until the next frame, so draw it right away.
                    state.render_now();
                    unsafe {
                        let _ = ValidateRect(Some(hwnd), None);
                    }
                } else {
                    state.invalidate();
                }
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
            } else if wparam.0 == TIMER_ANIM_FRAME && state.overview.is_some() {
                // Covered; closing the overview starts it again.
                unsafe {
                    let _ = KillTimer(Some(hwnd), TIMER_ANIM_FRAME);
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
            } else if wparam.0 == TIMER_DEVICE_RETRY {
                unsafe {
                    let _ = KillTimer(Some(hwnd), TIMER_DEVICE_RETRY);
                }
                state.invalidate();
                (Some(LRESULT(0)), DeferredOp::None)
            } else if wparam.0 == TIMER_FILTER_REBUILD {
                unsafe {
                    let _ = KillTimer(Some(hwnd), TIMER_FILTER_REBUILD);
                }
                if let Some(ov) = state.overview.as_mut() {
                    ov.rebuild_due = false;
                    state.invalidate();
                }
                if state.overview.is_some() || state.folder_index.filter.needs_metadata() {
                    state.prefetch_missing_folder_metadata();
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
            } else if state.sort_menu.open {
                let op = state.handle_sort_menu_click(x_dip, y_dip);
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
                && compute_search_bar_layout(client_w_dip, client_h_dip, state.bottom_bar_h_dip())
                    .bar_rect
                    .contains(x_dip, y_dip)
            {
                let sb_layout = compute_search_bar_layout(
                    client_w_dip,
                    client_h_dip,
                    state.bottom_bar_h_dip(),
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
            } else if state.overview.is_some() {
                state.search_bar.focused = false;
                state.search_bar.select_all = false;
                let op = state.overview_mouse_down(x_dip, y_dip, wparam, false);
                (Some(LRESULT(0)), op)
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
            } else if state.overview.is_some() {
                let op = state.overview_mouse_down(x_dip, y_dip, wparam, true);
                (Some(LRESULT(0)), op)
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
            if let Some(ov) = state.overview.as_mut()
                && ov.ui.hovered.take().is_some()
            {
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
            } else if state.overview.as_ref().is_some_and(|ov| ov.ui.scrollbar_grab.is_some()) {
                let (_, y_dip) = state.px_to_dip(pt.0, pt.1);
                let grid = state.overview_grid();
                if let Some(ov) = state.overview.as_mut() {
                    ov.ui.drag_scrollbar(&grid, y_dip);
                }
                state.request_visible_thumbnails();
                state.invalidate();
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

                if state.sort_menu.open {
                    let hovered = hit_test_sort_menu(&state.sort_menu_layout(), x_dip, y_dip);
                    if hovered != state.sort_menu.hovered_hit {
                        state.sort_menu.hovered_hit = hovered;
                        changed = true;
                    }
                }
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
                        state.bottom_bar_h_dip(),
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

                if state.overview.is_some() {
                    let hit = if state.is_over_popup(pt) {
                        None
                    } else {
                        state.overview_hit(x_dip, y_dip)
                    };
                    match hit {
                        Some(OverviewHit::Card { index, .. }) => {
                            let grid = state.overview_grid();
                            let scroll =
                                state.overview.as_ref().map_or(0.0, |ov| ov.ui.scroll_y_dip);
                            let card = grid.card(index, scroll).card_rect;
                            next_tip = state
                                .folder_index
                                .items
                                .get(index)
                                .and_then(|p| p.file_name())
                                .map(|n| TooltipState {
                                    text: n.to_string_lossy().into_owned(),
                                    anchor_x_dip: (card.left + card.right) * 0.5,
                                    anchor_y_dip: card.top.max(grid.area.top),
                                    below: false,
                                });
                        }
                        Some(OverviewHit::Button(button)) => {
                            let selected =
                                state.overview.as_ref().map_or(0, |ov| ov.ui.selected_count());
                            next_tip = state
                                .overview_bar(selected)
                                .buttons
                                .iter()
                                .find(|b| b.button == button)
                                .map(|b| TooltipState {
                                    text: overview_tooltip(button, &state.config),
                                    anchor_x_dip: (b.rect.left + b.rect.right) * 0.5,
                                    anchor_y_dip: b.rect.top,
                                    below: false,
                                });
                        }
                        _ => {}
                    }
                    if let Some(ov) = state.overview.as_mut()
                        && ov.ui.hovered != hit
                    {
                        ov.ui.hovered = hit;
                        changed = true;
                    }
                }

                state.update_hover_tooltip(next_tip);
                if changed {
                    state.invalidate();
                }
            }
            (Some(LRESULT(0)), DeferredOp::None)
        }
        WM_LBUTTONUP => {
            if let Some(ov) = state.overview.as_mut()
                && ov.ui.scrollbar_grab.take().is_some()
            {
                state.invalidate();
                (Some(LRESULT(0)), DeferredOp::ReleaseMouse)
            } else if let Some(gdrag) = state.gallery_drag.take() {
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
        WM_XBUTTONUP => {
            // Mouse "back" / "forward" side buttons browse the folder.
            let op = if state.settings.open
                || state.dragging
                || state.gallery_drag.is_some()
                || state.overview.is_some()
            {
                DeferredOp::None
            } else {
                state.handle_action(if (wparam.0 >> 16) as u16 == 1 {
                    Action::PrevImage
                } else {
                    Action::NextImage
                })
            };
            (Some(LRESULT(1)), op)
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
                if state.overview.is_some() {
                    let (x_dip, y_dip) = state.px_to_dip(pt.0, pt.1);
                    let in_toolbar = state.is_toolbar_shown() && y_dip < TOOLBAR_HEIGHT_DIP;
                    let op = if in_toolbar || state.is_over_popup(pt) {
                        DeferredOp::None
                    } else {
                        state.overview_context_menu(x_dip, y_dip, screen_pt)
                    };
                    drop(state);
                    execute_deferred(hwnd, &cell, op);
                    return LRESULT(0);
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
            if let Some(ov) = state.overview.as_mut()
                && ov.ui.scrollbar_grab.take().is_some()
            {
                state.invalidate();
            }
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
                } else if state.overview.is_some() {
                    if (wparam.0 & 0x0008) != 0 {
                        // Ctrl+wheel resizes the cards, one step per notch.
                        let (mut pending, last) = state.wheel_nav;
                        if last.elapsed() > Duration::from_millis(WHEEL_NAV_RESET_MS)
                            || pending * delta < 0.0
                        {
                            pending = 0.0;
                        }
                        pending += delta;
                        if pending.abs() >= 0.99 {
                            state.change_overview_card_size(if pending > 0.0 { 1 } else { -1 });
                            pending = 0.0;
                        }
                        state.wheel_nav = (pending, Instant::now());
                    } else {
                        let grid = state.overview_grid();
                        if let Some(ov) = state.overview.as_mut() {
                            ov.ui.scroll_by(-(delta as f32) * 120.0, &grid);
                        }
                        state.request_visible_thumbnails();
                        state.invalidate();
                    }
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
                            op = state.throttled_title();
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
                            // High-resolution wheels send many small deltas per notch.
                            let (mut pending, last) = state.wheel_nav;
                            if last.elapsed() > Duration::from_millis(WHEEL_NAV_RESET_MS)
                                || pending * delta < 0.0
                            {
                                pending = 0.0;
                            }
                            pending += delta;
                            if pending.abs() >= 0.99 {
                                op = state.handle_action(if pending > 0.0 {
                                    Action::PrevImage
                                } else {
                                    Action::NextImage
                                });
                                pending = 0.0;
                            }
                            state.wheel_nav = (pending, Instant::now());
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
                            op = state.throttled_title();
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
            if delta.abs() > f64::EPSILON && !state.settings.open && state.overview.is_none() {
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
            } else if state.sort_menu.open && vk == 0x1B {
                state.sort_menu.close();
                state.invalidate();
                (Some(LRESULT(0)), DeferredOp::None)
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
                    let op = if state.overview.is_none()
                        && state.folder_index.current_index.is_none()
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
                } else if (vk == 0x26 || vk == 0x28) && state.overview.is_some() {
                    // Leave the text field for the results.
                    state.search_bar.focused = false;
                    state.search_bar.select_all = false;
                    let op = state.handle_overview_key(vk).unwrap_or(DeferredOp::None);
                    (Some(LRESULT(0)), op)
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
                        | Action::ToggleSortMenu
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
            } else if state.overview.is_some()
                && let Some(op) = state.handle_overview_key(vk)
            {
                (Some(LRESULT(0)), op)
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
                                first_image_in_folder(&dropped, &state.config).unwrap_or(dropped)
                            } else {
                                with_on_disk_name(dropped)
                            };
                            state.close_overview(None);
                            let title = state.open_path(target, false);
                            op = DeferredOp::SetTitle(title);
                        }
                    }
                }
                DragFinish(hdrop);
            }
            (Some(LRESULT(0)), op)
        }
        WM_CLOSE => (Some(LRESULT(0)), state.request_close()),
        WM_QUERYENDSESSION => {
            let allowed = state.prepare_shutdown();
            (Some(LRESULT(isize::from(allowed))), DeferredOp::None)
        }
        WM_ENDSESSION => {
            // The process may be ended as soon as this returns; `WM_DESTROY` never comes.
            if wparam.0 != 0 {
                state.save_window_placement();
                state.meta_worker.wait_for_writes(SHUTDOWN_SAVE_TIME);
            } else {
                unsafe {
                    let _ = ShutdownBlockReasonDestroy(hwnd);
                }
            }
            (Some(LRESULT(0)), DeferredOp::None)
        }
        WM_DESTROY => {
            state.alive.store(false, Ordering::Release);
            state.folder_watcher = None;
            state.single_instance_server = None;
            state.save_window_placement();
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_SETTLE_HQ);
                let _ = KillTimer(Some(hwnd), TIMER_TOAST_EXPIRE);
                let _ = KillTimer(Some(hwnd), TIMER_TOOLTIP_SHOW);
                let _ = KillTimer(Some(hwnd), TIMER_ANIM_FRAME);
                let _ = KillTimer(Some(hwnd), TIMER_SLIDESHOW);
                let _ = KillTimer(Some(hwnd), TIMER_PREFETCH_PROMOTE);
                let _ = KillTimer(Some(hwnd), TIMER_FILTER_REBUILD);
                let _ = KillTimer(Some(hwnd), TIMER_DEVICE_RETRY);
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
                let title = {
                    let mut st = cell.borrow_mut();
                    st.close_overview(None);
                    st.open_path(path, false)
                };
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
                            let resort = new_cfg.sort_order() != st.config.sort_order();
                            st.config = new_cfg;
                            if resort && let Some(folder) = st.folder_index.folder.clone() {
                                st.start_folder_scan(folder);
                            }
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
            overview_open,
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
                overview_open,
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
        DeferredOp::PickTransferFolder { paths, copy, start } => {
            let title = format!(
                "{} {} image{} to…",
                if copy { "Copy" } else { "Move" },
                paths.len(),
                if paths.len() == 1 { "" } else { "s" }
            );
            let Some(dest) = pick_folder_dialog(hwnd, &title, start.as_deref()) else {
                return;
            };
            if !is_window_alive(cell) {
                return;
            }
            let same_folder = |p: &PathBuf| {
                p.parent().is_some_and(|dir| {
                    dir == dest
                        || matches!((dir.canonicalize(), dest.canonicalize()), (Ok(a), Ok(b)) if a == b)
                })
            };
            let next_op = {
                let mut st = cell.borrow_mut();
                if !copy && paths.first().is_some_and(same_folder) {
                    st.show_toast("The images already are in that folder");
                    DeferredOp::None
                } else {
                    st.last_transfer_dir = Some(dest.clone());
                    let kind = if copy { FileOpKind::Copy(dest) } else { FileOpKind::Move(dest) };
                    st.start_file_op(FileOp { kind, paths })
                }
            };
            execute_deferred(hwnd, cell, next_op);
        }
        DeferredOp::RunFileOp(op) => {
            let count = op.paths.len();
            let question = format!("Move {count} images to the Recycle Bin?");
            let result = if op.kind == FileOpKind::Recycle
                && count > 1
                && !confirm(hwnd, &question, true)
            {
                Ok(false)
            } else {
                let sidecars = op.sidecars();
                run_file_op(hwnd, &op, &sidecars, &mut |done, total| {
                    if is_window_alive(cell) {
                        cell.borrow_mut()
                            .show_warning(format!("Checking copies… {done} of {total}"));
                    }
                })
            };
            if is_window_alive(cell) {
                let (title, closing) = {
                    let mut st = cell.borrow_mut();
                    (st.finish_file_op(&op, result), st.closing)
                };
                unsafe {
                    let _ = ShutdownBlockReasonDestroy(hwnd);
                }
                set_window_title(hwnd, &title);
                if closing {
                    let op = cell.borrow_mut().request_close();
                    execute_deferred(hwnd, cell, op);
                }
            }
        }
        DeferredOp::ShowOverviewMenu { screen_x, screen_y, config, flags } => {
            if let Some(cmd) = show_overview_context_menu(hwnd, screen_x, screen_y, &config, &flags)
                && is_window_alive(cell)
            {
                let next_op = cell.borrow_mut().handle_menu_command(cmd);
                execute_deferred(hwnd, cell, next_op);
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
        DeferredOp::HideWindow => unsafe {
            let _ = ShowWindow(hwnd, SW_HIDE);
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

use crate::core::app::{
    AppCore, EditToast, OverviewCore, OverviewRatingOutcome, OverviewUndoOutcome,
    SearchKeyOutcome, SingleRatingOutcome, UndoSingleOutcome, OVERVIEW_REBUILD_DELAY_MS, PREFETCH_AHEAD, PREFETCH_PROMOTE_DELAY_MS,
    HOVER_LOAD_DELAY_MS, RAPID_SCRUB_WINDOW_MS, SETTLE_HQ_DELAY_MS, TITLEBAR_THROTTLE_MS,
    TOOLTIP_DELAY_MS,
};
use crate::core::cache::{CacheKey, DecodeEvent, DecodeScheduler, PrefetchCandidate};
use crate::core::canvas::{ViewTransform, ViewportRect};
use crate::core::compare::{CompareOutcome, WindowSize};
use crate::core::catalog::Selection;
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
use crate::core::folder::{
    first_image_in_folder as first_image_in_folder_core, sort_scanned, with_on_disk_name,
};
use crate::core::histogram::compute_histogram;
use crate::core::metadata::{MetadataEvent, MetadataWorker, RecentSelfWrite};
use crate::core::folder_ops::FolderTask;
use crate::core::overview::{
    CursorMove, FileOp, FileOpKind, Moves, OverviewBar, OverviewButton, OverviewGrid, OverviewHit,
    OverviewState, RatingEdit,
};
use crate::core::album_popup::FileOpStart;
use crate::core::library::{LibraryMessage, SidebarOutcome, ViewChange};
use crate::core::menu::{MenuCommand, MenuEntry};
use crate::core::panels::{CursorKind, PanelMouseOutcome, PanelReleaseOutcome, UiFocus};
use crate::core::popup::{PopupOutcome, TaskMessage};
use crate::core::toast::ToastState;
use crate::core::video::is_video;
use crate::core::rename::RenameJob;
use crate::core::settings::SettingsHit;
use crate::core::theme::Theme;
use crate::core::thumbnails::{
    recommended_thumb_max_dim, thumbnail_from_decoded,
    ThumbnailScheduler,
};
use crate::platform::windows::folder_watch::{scan_folder_natural, FolderWatcher};
use crate::platform::windows::menu::{
    copy_path_to_clipboard, copy_paths_to_clipboard, export_config_dialog, import_config_dialog,
    open_image_dialog, pick_executable_dialog, pick_folder_dialog, show_popup_menu,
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
    copy_image_to_clipboard, open_with_default_app, open_with_dialog, read_text_from_clipboard,
    run_file_op, show_file_properties,
};
use crate::core::ui::{
    directional_scrub_thumb_indices, hit_test_sort_menu, overview_tooltip,
    prioritize_thumbnail_indices, toolbar_tooltip, GalleryDragState, SearchBarState,
    SortMenuLayout, TextKey, ToolbarIcon, ToolbarLayout, TooltipState, TrackpadScrollDetector,
    GALLERY_HEIGHT_DIP, TOOLBAR_HEIGHT_DIP,
};
use std::cell::RefCell;
use std::collections::HashSet;
use std::ffi::OsString;
use std::ops::{Deref, DerefMut};
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_CAPTION_COLOR, DWMWA_COLOR_DEFAULT, DWMWA_USE_IMMERSIVE_DARK_MODE,
    DWMWINDOWATTRIBUTE,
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
    RegisterClassW, SetCursor, SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowPlacement,
    SetWindowPos, SetWindowTextW, ShowWindow, TranslateMessage, CS_DBLCLKS, CW_USEDEFAULT,
    GWLP_USERDATA, GWL_STYLE, HTCLIENT, HWND_NOTOPMOST, HWND_TOP, HWND_TOPMOST, IDC_ARROW,
    IDC_SIZEALL, IDC_SIZEWE, MSG,
    SIZE_MINIMIZED, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE,
    SWP_NOZORDER, SW_RESTORE, SW_SHOW, SW_SHOWMAXIMIZED, WINDOWPLACEMENT, WM_APP,
    WM_CAPTURECHANGED, WM_CHAR, WM_DESTROY, WM_DPICHANGED, WM_DROPFILES, WM_ENTERSIZEMOVE, WM_ERASEBKGND,
    WM_EXITSIZEMOVE, WM_INPUT,
    SW_HIDE, WM_CLOSE, WM_ENDSESSION, WM_QUERYENDSESSION, WM_KEYDOWN, WM_KEYUP, WM_KILLFOCUS, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEHWHEEL,
    WM_MBUTTONDBLCLK, WM_MBUTTONDOWN, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCDESTROY, WM_PAINT, WM_RBUTTONUP,
    WM_SETCURSOR, WM_SETFOCUS, WM_SIZE, WM_SYSCHAR, WM_SYSCOMMAND, WM_SYSKEYDOWN, WM_SYSKEYUP, SC_KEYMENU, WM_TIMER, WM_XBUTTONUP, WNDCLASSW, WPF_RESTORETOMAXIMIZED, WS_EX_APPWINDOW, WS_MAXIMIZE,
    WS_OVERLAPPEDWINDOW,
};
use windows::core::{w, PCWSTR};

const WM_APP_DECODE_EVENT: u32 = WM_APP + 1;
const WM_APP_FOLDER_SCANNED: u32 = WM_APP + 2;
const WM_APP_FOLDER_DIRTY: u32 = WM_APP + 3;
const WM_APP_LIBRARY: u32 = WM_APP + 40;
const WM_APP_TASK: u32 = WM_APP + 41;
const WM_APP_TITLE_BAR: u32 = WM_APP + 42;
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
const DEVICE_RETRY_DELAY_MS: u32 = 500;
const WHEEL_NAV_RESET_MS: u64 = 300;
/// Size changes closer together than this belong to one continuous resize.
const LIVE_RESIZE_GAP_MS: u64 = 100;
/// Checks whether everything is saved, so a window the user has closed can go away.
const TIMER_CLOSE_WHEN_IDLE: usize = 9;
const TIMER_HOVER_LOAD: usize = 10;
const TIMER_DRAG: usize = 11;
const TIMER_HIDE_REJECTED: usize = 12;
/// Windows waits about five seconds for an answer at shutdown.
const SHUTDOWN_SAVE_TIME: Duration = Duration::from_millis(3500);

struct FolderScanMsg {
    folder: PathBuf,
    items: Vec<PathBuf>,
    days: Days,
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
    first_image_in_folder_core(dir, config.sort_order(), scan_folder_natural)
}

fn spawn_folder_scan(
    hwnd: HWND,
    alive: Arc<AtomicBool>,
    folder: PathBuf,
    (order, videos): (SortOrder, bool),
    scan_gen: u64,
) {
    let hwnd_raw = hwnd.0 as isize;
    std::thread::spawn(move || {
        sort_scanned(scan_folder_natural(&folder, videos), order, |items, days| {
            let msg = FolderScanMsg { folder: folder.clone(), items, days, scan_gen };
            post_boxed(hwnd_raw, &alive, WM_APP_FOLDER_SCANNED, msg);
        });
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
    StyleTitleBar(TitleBarLook),
    OpenFileDialog,
    PickRustyFiles,
    PickLibraryFolder,
    /// Title and where to start; for the import.
    AskFolder(&'static str, Option<PathBuf>),
    ExportConfig,
    ImportConfig,
    ShowMenu {
        at: POINT,
        right_align: bool,
        entries: Vec<MenuEntry>,
    },
    SetFullscreen {
        enter: bool,
        title: String,
    },
    SetTopmost {
        topmost: bool,
        title: String,
    },
    /// Ask for the destination of a file operation and start it.
    PickFolder(FileOp),
    RunFileOp(FileOp),
    ShowFileProperties(PathBuf),
    OpenWith(PathBuf),
    /// In the default program for it.
    OpenVideo(PathBuf),
    RevealInExplorer {
        path: PathBuf,
        pref: crate::core::config::FileManagerPreference,
        rustyfiles_path: String,
    },
    RegisterDefaultApp,
    UnregisterDefaultApp,
    DestroyWindow,
    /// Brings a minimized window back, because it has a question.
    RestoreWindow,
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
struct WindowState {
    hwnd: HWND,
    alive: Arc<AtomicBool>,
    renderer: D2DRenderer,
    scheduler: DecodeScheduler,
    thumb_scheduler: ThumbnailScheduler,
    meta_worker: MetadataWorker,
    single_instance_server: Option<SingleInstanceServer>,
    folder_watcher: Option<FolderWatcher>,
    core: AppCore,
    saved_placement: WINDOWPLACEMENT,
    saved_style: isize,
    was_minimized: bool,
    /// The user is dragging the window or one of its edges.
    in_size_move: bool,
    last_resize: Option<Instant>,
    /// Fractions of a wheel notch not yet turned into a step, and when the last one arrived.
    wheel_nav: (f64, Instant),
    mouse_tracking: bool,
    last_syskey_handled: bool,
    /// `Alt` was held for a click. Letting go of it would open the window menu, which waits for keys.
    ignore_alt_release: bool,
    /// Drop the character of the key press that has just opened a text field.
    ignore_char: bool,
    trackpad_detector: TrackpadScrollDetector,
    last_mouse_px: (i32, i32),
    dpi: f32,
    file_op_running: bool,
    /// The user closed the window, but files are still being saved, moved or deleted.
    closing: bool,
    placement_saved: bool,
    title_bar_look: TitleBarLook,
    cursor: CursorKind,
}

impl Deref for WindowState {
    type Target = AppCore;
    fn deref(&self) -> &Self::Target {
        &self.core
    }
}

impl DerefMut for WindowState {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.core
    }
}

impl WindowState {
    fn is_over_popup(&self, pt: (i32, i32)) -> bool {
        if self.settings.open {
            return false;
        }
        let (x_dip, y_dip) = self.px_to_dip(pt.0, pt.1);
        let (w_dip, h_dip) = self.renderer.client_size_dip();
        self.core.is_over_popup(w_dip, h_dip, x_dip, y_dip)
    }

    fn viewport_px(&self) -> ViewportRect {
        let mut vp = self
            .renderer
            .canvas_viewport_px(self.is_toolbar_shown(), self.has_gallery_strip());
        if self.overview.is_none() && self.compare.is_none() {
            let (cw_dip, ch_dip) = self.renderer.client_size_dip();
            let layout = self.core.panel_layout(cw_dip, ch_dip);
            if !layout.panels.is_empty() {
                let scale = self.dpi.max(1.0) / 96.0;
                let left_inset = layout.left_edge * scale;
                let right_inset = (cw_dip - layout.right_edge).max(0.0) * scale;
                vp.x += left_inset;
                vp.width = (vp.width - left_inset - right_inset).max(1.0);
            }
        }
        vp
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
        self.core.toolbar_layout(client_w_dip)
    }

    fn show_toast(&mut self, msg: impl Into<String>) {
        if self.config.show_toasts {
            self.show_warning(msg);
        }
    }

    /// For problems with the user's files, which must be visible even with toasts turned off.
    fn show_warning(&mut self, msg: impl Into<String>) {
        self.set_toast(ToastState::show(msg));
    }

    fn sync_rejected_hide_timer(&mut self) {
        match self.core.next_rejected_hide_deadline() {
            Some(deadline) => {
                let ms = deadline
                    .saturating_duration_since(Instant::now())
                    .as_millis()
                    .max(1) as u32;
                unsafe {
                    let _ = SetTimer(Some(self.hwnd), TIMER_HIDE_REJECTED, ms, None);
                }
            }
            None => unsafe {
                let _ = KillTimer(Some(self.hwnd), TIMER_HIDE_REJECTED);
            },
        }
    }

    fn sync_toast_timer(&mut self) {
        if let Some(toast) = &self.toast {
            let timer = toast.timer().as_millis().max(1) as u32;
            unsafe {
                let _ = SetTimer(Some(self.hwnd), TIMER_TOAST_EXPIRE, timer, None);
            }
        }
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

    fn set_toast(&mut self, toast: ToastState) {
        let timer = toast.timer().as_millis() as u32;
        self.toast = Some(toast);
        unsafe {
            let _ = SetTimer(Some(self.hwnd), TIMER_TOAST_EXPIRE, timer, None);
        }
        self.invalidate();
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
                let _ = SetTimer(Some(self.hwnd), TIMER_TOOLTIP_SHOW, TOOLTIP_DELAY_MS as u32, None);
            }
        }
        if had_active {
            self.invalidate();
        }
    }

    fn invalidate(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    fn schedule_hq_settle(&mut self) {
        self.interactive_motion = true;
        unsafe {
            let _ = SetTimer(Some(self.hwnd), TIMER_SETTLE_HQ, SETTLE_HQ_DELAY_MS as u32, None);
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
        let vp = self.viewport_px();
        self.core.refit_if_needed(vp);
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
        self.core.prefetch_missing_folder_metadata(&self.meta_worker);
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
            (self.config.sort_order(), self.config.videos == ShowVideos::Everywhere),
            self.folder_scan_gen,
        );
    }

    fn sort_menu_layout(&self) -> SortMenuLayout {
        let (client_w_dip, client_h_dip) = self.renderer.client_size_dip();
        self.core.sort_menu_layout(client_w_dip, client_h_dip)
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
        self.core.set_sort_order(change);
        self.last_synced_gallery_index = None;
        if !self.resort_library()
            && let Some(folder) = self.folder_index.folder.clone()
        {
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
        let fx = self.core.process_changed_files(&self.meta_worker, changed);
        for path in &fx.evict_paths {
            self.renderer.evict_path(path);
        }
        if fx.redraw {
            self.invalidate();
        }
        if let Some(current) = fx.reload_current {
            self.stop_anim_timer();
            return (Some(self.open_path(current, true)), fx.need_folder_rescan);
        }
        (None, fx.need_folder_rescan)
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
        self.folder_index.clear(folder.clone());
        self.start_folder_scan(folder.clone());

        let hwnd_raw = self.hwnd.0 as isize;
        let alive_w = Arc::clone(&self.alive);
        self.folder_watcher = FolderWatcher::start(
            folder,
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
            let want_compact = self.core.preloads_preview(&path, mode, idx, rapid_scrub);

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
            keep.extend(self.hover_load.as_ref().map(|key| key.path.clone()));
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
                    PREFETCH_PROMOTE_DELAY_MS as u32,
                    None,
                );
            }
        }
    }

    /// Loads what the mouse is on in the strip, if it stays there for a moment.
    fn hovered_image_changed(&mut self) {
        self.core.forget_hovered();
        unsafe {
            if self.gallery_state.hovered_index.is_some() {
                SetTimer(Some(self.hwnd), TIMER_HOVER_LOAD, HOVER_LOAD_DELAY_MS as u32, None);
            } else {
                let _ = KillTimer(Some(self.hwnd), TIMER_HOVER_LOAD);
            }
        }
    }

    fn request_metadata_if_needed(&self, path: &Path) {
        self.core.request_metadata_if_needed(&self.meta_worker, path);
    }

    /// Switches to `path` using the fastest available tier:
    /// 1. **VRAM GPU Cache HIT** (`< 0.5 ms` — zero decode, zero upload!)
    /// 2. **RAM Decoded Cache HIT** (`< 0.5 ms` for compact CR3 `PRVW`, `~3–10 ms` for full!)
    /// 3. **Dedicated Interactive Worker** (Lane 0a fast / Lane 0b demosaic, never blocked behind prefetches!)
    fn open_path(&mut self, path: PathBuf, preserve_camera_for_same_path: bool) -> String {
        self.core.mark_viewer_stepping();
        let rapid_scrub = self.core.note_step() && !preserve_camera_for_same_path;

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

        let prev_path = self.current_path.clone();
        self.current_path = Some(path.clone());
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
        // Use fast hardware LINEAR draw during switches (avoiding 10-25 ms 6x6 bicubic over 32 MP),
        // then automatically settle to HIGH_QUALITY_CUBIC 60 ms after navigation pauses.
        if !preserve_camera_for_same_path {
            self.schedule_hq_settle();
        }

        // Tier 1: Instant VRAM hit!
        if let Some(meta) = self.renderer.activate_vram_cached(&key) {
            let is_animated = meta.is_animated;
            self.loading_initial = false;
            self.prefetch_viewing_ratings_if_needed();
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
                        PREFETCH_PROMOTE_DELAY_MS as u32,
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
                        PREFETCH_PROMOTE_DELAY_MS as u32,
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
        let vp = self.viewport_px();
        self.core.apply_camera_after_switch(prev_effective_w, vp);
    }

    fn finish_progressive_preview(
        &mut self,
        key: CacheKey,
        decoded: Arc<DecodedImage>,
        prev_effective_w: Option<u32>,
    ) -> String {
        self.loading_initial = false;
        self.prefetch_viewing_ratings_if_needed();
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
        self.prefetch_viewing_ratings_if_needed();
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
            let is_neighbor = is_next_in_direction
                || neighbors.contains(&event.key.path)
                || self.hover_load.as_ref() == Some(&event.key);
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

    fn apply_metadata_edit(&mut self, edit: RatingEdit) -> DeferredOp {
        match self
            .core
            .apply_single_rating_edit(&self.meta_worker, edit, self.file_op_running)
        {
            SingleRatingOutcome::NoChange => DeferredOp::None,
            SingleRatingOutcome::Toast(msg) => {
                self.show_toast(msg);
                DeferredOp::None
            }
            SingleRatingOutcome::Warning(msg) => {
                self.show_warning(msg);
                DeferredOp::None
            }
            SingleRatingOutcome::Applied {
                toast,
                rebuild_filter,
                auto_advance,
            } => {
                self.show_edit_toast(toast);
                if rebuild_filter {
                    self.rebuild_gallery_filter_and_search();
                } else {
                    self.sync_rejected_hide_timer();
                }
                let overflow = self.config.gallery_overflow;
                if auto_advance
                    && let Some(next_path) = self.folder_index.step(1, overflow)
                {
                    self.last_nav_dir = 1;
                    return DeferredOp::SetTitle(self.open_path(next_path, false));
                }
                self.invalidate();
                DeferredOp::SetTitle(self.format_current_title())
            }
        }
    }

    fn undo_current_metadata(&mut self) -> DeferredOp {
        match self
            .core
            .undo_single_rating(&self.meta_worker, self.file_op_running)
        {
            UndoSingleOutcome::NoChange => DeferredOp::None,
            UndoSingleOutcome::Undone {
                toast,
                rebuild_filter,
            } => {
                self.show_edit_toast(toast);
                if rebuild_filter {
                    self.rebuild_gallery_filter_and_search();
                } else {
                    self.sync_rejected_hide_timer();
                }
                self.invalidate();
                DeferredOp::SetTitle(self.format_current_title())
            }
        }
    }

    /// Fullscreen hides the title bar, the only other place that confirms a rating or flag.
    fn show_edit_toast(&mut self, toast: EditToast) {
        if self.fullscreen || !toast.in_title {
            self.show_toast(toast.text);
        }
    }

    fn apply_popup_outcome(&mut self, outcome: PopupOutcome) -> DeferredOp {
        match outcome {
            PopupOutcome::Redraw => {
                self.invalidate();
                DeferredOp::None
            }
            PopupOutcome::Edit(edit) if self.edits_selection() => {
                self.rate_overview_selection(edit)
            }
            PopupOutcome::Edit(edit) => self.apply_metadata_edit(edit),
            PopupOutcome::RebuildFilter => {
                self.rebuild_gallery_filter_and_search();
                DeferredOp::SetTitle(self.format_current_title())
            }
            PopupOutcome::PickFolder(op) => {
                self.invalidate();
                DeferredOp::PickFolder(op)
            }
            PopupOutcome::AskFolder(title, start) => DeferredOp::AskFolder(title, start),
            PopupOutcome::FileOp(op) => {
                self.invalidate();
                self.start_file_op(op)
            }
            PopupOutcome::RebuildAndToast(message) => {
                self.rebuild_gallery_filter_and_search();
                self.show_toast(message);
                DeferredOp::SetTitle(self.format_current_title())
            }
            PopupOutcome::Toast(message) => {
                self.show_toast(message);
                DeferredOp::None
            }
            PopupOutcome::Reveal(path) => DeferredOp::RevealInExplorer {
                path,
                pref: self.config.file_manager,
                rustyfiles_path: self.config.rustyfiles_path.clone(),
            },
            PopupOutcome::CopyPath(path) => {
                if copy_path_to_clipboard(self.hwnd, &path) {
                    self.show_toast("Copied folder path to clipboard");
                }
                DeferredOp::None
            }
            PopupOutcome::UndoToast(message) => {
                self.set_toast(ToastState::with_undo(message));
                DeferredOp::None
            }
            PopupOutcome::ChangeTags => {
                let message = self.core.change_tags(&self.meta_worker, self.file_op_running);
                self.rebuild_gallery_filter_and_search();
                self.show_toast(message);
                DeferredOp::SetTitle(self.format_current_title())
            }
            PopupOutcome::UndoHiddenRejected(paths) => {
                let message = self.core.undo_hidden_rejected(
                    &self.meta_worker,
                    paths,
                    self.file_op_running,
                );
                self.rebuild_gallery_filter_and_search();
                self.show_toast(message);
                DeferredOp::SetTitle(self.format_current_title())
            }
            PopupOutcome::SaveTurnsAndClose => {
                let (done, message) =
                    self.core.save_turns_and_close(&self.meta_worker, self.file_op_running);
                if done {
                    return self.request_close();
                }
                self.show_toast(message);
                DeferredOp::None
            }
            PopupOutcome::Close => self.request_close(),
        }
    }

    fn has_text_focus(&self) -> bool {
        self.core.is_popup_open()
            || (self.search_bar.open && self.search_bar.focused)
            || self.core.has_properties_text_focus()
            || self.core.has_settings_search_focus()
    }

    fn type_text(&mut self, text: String) -> DeferredOp {
        let key = TextKey::Insert(text);
        if self.core.has_settings_search_focus() {
            if self.core.settings_key(&key) {
                self.invalidate();
            }
            DeferredOp::None
        } else if self.core.is_popup_open() {
            let outcome = self.core.popup_key(&key);
            self.apply_popup_outcome(outcome)
        } else if self.core.has_properties_text_focus() {
            let outcome = self.core.properties_text_key(&key);
            self.apply_popup_outcome(outcome)
        } else if self.has_text_focus() {
            self.handle_search_key(&key, 0)
        } else {
            DeferredOp::None
        }
    }

    fn handle_search_key(&mut self, key: &TextKey, vk: u16) -> DeferredOp {
        match self.core.search_bar_key(key) {
            SearchKeyOutcome::Redraw => {
                self.invalidate();
                DeferredOp::None
            }
            SearchKeyOutcome::RebuildFilter => {
                self.rebuild_gallery_filter_and_search();
                DeferredOp::SetTitle(self.format_current_title())
            }
            SearchKeyOutcome::Open(path) => DeferredOp::SetTitle(self.open_path(path, false)),
            SearchKeyOutcome::Step(action) => self.handle_action(action),
            SearchKeyOutcome::ToResults => self.handle_overview_key(vk).unwrap_or(DeferredOp::None),
        }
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
        self.core.reload_compared();
        self.request_visible_thumbnails();
        // Callers validate the window right after this, which would leave the new surface blank.
        self.render_frame();
    }

    /// Draws one frame; returns `true` if the GPU device is gone.
    fn render_frame(&mut self) -> bool {
        let c = &self.core;
        let img_tex_size = c
            .current_meta
            .as_ref()
            .map(|m| (m.texture_width, m.texture_height));
        let has_alpha = c.current_meta.as_ref().is_some_and(|m| m.has_alpha);
        let (w_dip, h_dip) = self.renderer.client_size_dip();
        let toolbar = c.toolbar_layout(w_dip);
        let compared = c.compare_frames(self.window_size());
        let overview = c.overview_frame(w_dip, h_dip).filter(|_| compared.is_none());
        // Nothing of the image is drawn below what covers the canvas.
        let covered = c.is_image_covered();
        let no_search = SearchBarState::default();
        let histogram = c
            .cached_histogram
            .as_ref()
            .filter(|(p, _)| c.current_path.as_ref() == Some(p))
            .map(|(_, h)| h);
        let panels = c.panels(w_dip, h_dip);
        let params = RenderFrameParams {
            camera: &c.camera,
            transform: c.combined_transform(),
            img_tex_size: img_tex_size.filter(|_| !covered),
            img_has_alpha: has_alpha && !covered,
            view: c.active_view(),
            config: &c.config,
            show_toolbar: c.is_toolbar_shown(),
            show_gallery: c.is_gallery_shown(),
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
            anim_frame_info: c.anim_frame_info(),
            histogram,
            tooltip: c.active_tooltip.as_ref(),
            interactive_motion: c.interactive_motion,
            status_hint: c.status_hint.as_deref().filter(|_| !covered),
            suppress_empty_prompt: c.loading_initial || covered || c.all_rejected_count().is_some(),
            overview,
            compared: compared.as_deref(),
        };
        let lost = matches!(self.renderer.render(&params), Ok(RenderOutcome::DeviceLost));
        if let Some(compare) = self.core.compare.as_mut() {
            compare.release_pixels();
        }
        let look = title_bar_look(self.renderer.theme());
        if self.title_bar_look != look {
            self.title_bar_look = look;
            post_wakeup(self.hwnd.0 as isize, &self.alive, WM_APP_TITLE_BAR);
        }
        lost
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
            ToolbarIcon::Browse => self.handle_action(Action::ToggleBrowse),
            ToolbarIcon::Filter => self.handle_action(Action::ToggleFilterMenu),
            ToolbarIcon::Sort => self.handle_action(Action::ToggleSortMenu),
            ToolbarIcon::Overview => self.handle_action(Action::ToggleOverview),
            ToolbarIcon::Library => self.handle_action(Action::ToggleLibrary),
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
                DeferredOp::ShowMenu { at: pt, right_align: true, entries: self.core.main_menu() }
            }
        }
    }

    fn handle_settings_click(&mut self, x_dip: f32, y_dip: f32) -> DeferredOp {
        let (client_w_dip, client_h_dip) = self.renderer.client_size_dip();
        let out = self.core.settings_press(client_w_dip, client_h_dip, x_dip, y_dip);
        if let Some(platform) = out.platform_hit {
            return match platform {
                SettingsHit::PickRustyFilesPath => DeferredOp::PickRustyFiles,
                SettingsHit::RegisterDefaultApp => DeferredOp::RegisterDefaultApp,
                SettingsHit::UnregisterDefaultApp => DeferredOp::UnregisterDefaultApp,
                SettingsHit::ExportConfig => DeferredOp::ExportConfig,
                SettingsHit::ImportConfig => DeferredOp::ImportConfig,
                _ => DeferredOp::None,
            };
        }
        if out.sync_single_instance {
            self.sync_single_instance_server();
        }
        if out.update_slideshow_timer && self.slideshow_active && !self.slideshow_paused {
            let ms = self.config.slideshow_interval_ms.max(500);
            unsafe {
                let _ = SetTimer(Some(self.hwnd), TIMER_SLIDESHOW, ms, None);
            }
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
        if out.reschedule_prefetch {
            self.schedule_neighbor_prefetch(false, false);
        }
        if let Some(msg) = out.toast {
            self.show_toast(msg);
        } else {
            self.invalidate();
        }
        if out.capture_mouse {
            DeferredOp::CaptureMouse
        } else if out.update_title {
            DeferredOp::SetTitle(self.format_current_title())
        } else {
            DeferredOp::None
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
            MenuCommand::OpenSelected => self.open_overview_selection(),
            MenuCommand::SelectAll => {
                self.overview_select_all();
                DeferredOp::None
            }
            MenuCommand::CopyTo => self.pick_transfer_folder(true),
            MenuCommand::Library(command) => {
                let outcome = self.core.library_command(command);
                self.apply_popup_outcome(outcome)
            }
        }
    }

    fn handle_action(&mut self, action: Action) -> DeferredOp {
        if self.compare.is_some() {
            let size = self.window_size();
            let s = &mut *self;
            let outcome = s.core.compare_action(&s.meta_worker, action, size);
            if let Some(op) = self.apply_compare_outcome(outcome) {
                return op;
            }
        }
        if action == Action::UndoMetadata
            && let Some(outcome) = self.core.undo_from_toast()
        {
            return self.apply_popup_outcome(outcome);
        }
        if action == Action::UndoMetadata
            && let Some(op) = self.core.undo_file_op()
        {
            return self.start_file_op(op);
        }
        if action == Action::UndoMetadata
            && let Some(outcome) = self.core.undo_tags()
        {
            return self.apply_popup_outcome(outcome);
        }
        if self.edits_selection()
            && let Some(op) = self.handle_overview_action(action)
        {
            return op;
        }
        match action {
            Action::ToggleOverview | Action::ToggleLibrary => self.change_view(action),
            Action::ToggleFoldersPanel => {
                self.core.toggle_panel(PanelId::Folders);
                self.relayout_overview();
                DeferredOp::None
            }
            Action::TogglePropertiesPanel => {
                self.core.toggle_panel(PanelId::Properties);
                if self.overview.is_some() {
                    self.relayout_overview();
                } else {
                    self.refit_if_needed();
                    self.invalidate();
                }
                DeferredOp::None
            }
            Action::ToggleAllPanels => {
                if self.core.toggle_all_panels() {
                    if self.overview.is_some() {
                        self.relayout_overview();
                    } else {
                        self.refit_if_needed();
                        self.invalidate();
                    }
                }
                DeferredOp::None
            }
            Action::NextFolder | Action::PrevFolder => {
                if self
                    .core
                    .cycle_library_folder(action == Action::NextFolder, self.key_auto_repeat)
                {
                    self.invalidate();
                    return DeferredOp::SetTitle(self.format_current_title());
                }
                DeferredOp::None
            }
            Action::Compare => self.open_compare(),
            Action::FindIdentical | Action::FindSimilar => {
                let op =
                    if self.overview.is_none() { self.open_overview() } else { DeferredOp::None };
                let message = self.core.find_duplicates(action == Action::FindSimilar);
                self.show_toast(message);
                op
            }
            Action::SelectExtraCopies => {
                self.core.select_extra_copies();
                self.invalidate();
                DeferredOp::None
            }
            Action::RenameFiles => {
                if let Err(message) = self.core.open_rename() {
                    self.show_toast(message);
                }
                self.invalidate();
                DeferredOp::None
            }
            Action::Export => {
                if let Err(message) = self.core.open_export() {
                    self.show_toast(message);
                }
                self.invalidate();
                DeferredOp::None
            }
            Action::ImportPhotos => self.open_import(),
            Action::TogglePairs => {
                let message = self.core.toggle_pairs();
                self.rebuild_gallery_filter_and_search();
                self.show_toast(message);
                DeferredOp::SetTitle(self.format_current_title())
            }
            Action::ToggleBursts => {
                let message = self.core.toggle_bursts();
                self.rebuild_gallery_filter_and_search();
                self.show_toast(message);
                DeferredOp::SetTitle(self.format_current_title())
            }
            Action::ToggleShowRejected => {
                if let Some(message) = self.core.toggle_show_rejected() {
                    self.rebuild_gallery_filter_and_search();
                    self.show_toast(message);
                    return DeferredOp::SetTitle(self.format_current_title());
                }
                DeferredOp::None
            }
            Action::ToggleStack => self.toggle_stack(None),
            Action::MoveToFolder => self.pick_transfer_folder(false),
            Action::NextImage => {
                let overflow = self.config.gallery_overflow;
                if let Some(next_path) = self.folder_index.step(1, overflow) {
                    self.last_nav_dir = 1;
                    let title = self.open_path(next_path, false);
                    return DeferredOp::SetTitle(title);
                }
                DeferredOp::None
            }
            Action::PrevImage => {
                let overflow = self.config.gallery_overflow;
                if let Some(prev_path) = self.folder_index.step(-1, overflow) {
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
                let overflow = self.config.gallery_overflow;
                if let Some(p) = self.folder_index.step(-10, overflow) {
                    self.last_nav_dir = -1;
                    return DeferredOp::SetTitle(self.open_path(p, false));
                }
                DeferredOp::None
            }
            Action::StepForwardBatch => {
                let overflow = self.config.gallery_overflow;
                if let Some(p) = self.folder_index.step(10, overflow) {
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
                self.core.toggle_fullscreen();
                let enter = self.fullscreen;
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
                if self.active_anim.is_some() {
                    self.anim_paused = !self.anim_paused;
                    if self.anim_paused {
                        unsafe {
                            let _ = KillTimer(Some(self.hwnd), TIMER_ANIM_FRAME);
                        }
                        self.show_toast("Animation paused");
                    } else {
                        let delay = self
                            .active_anim
                            .as_ref()
                            .and_then(|anim| anim.frames.get(self.anim_frame_idx))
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
                self.core.toggle_toolbar();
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
            Action::ToggleBrowse => {
                self.core.toggle_browse(&self.meta_worker);
                if self.overview.is_some() {
                    self.relayout_overview();
                } else {
                    self.invalidate();
                }
                DeferredOp::None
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
                let had_any = self.core.clear_filters();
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
                if self.current_path.is_none() {
                    return DeferredOp::None;
                }
                match self.file_op_targets() {
                    Some(paths) => self.start_file_op(self.file_op(FileOpKind::Recycle, paths)),
                    None => DeferredOp::None,
                }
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
            Action::SaveRotations => {
                let message = self.core.save_turns(&self.meta_worker, self.file_op_running);
                self.show_toast(message);
                DeferredOp::None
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
                self.core.toggle_settings();
                let opening = self.settings.open;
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
            | Action::LabelPurple => match RatingEdit::from_action(action) {
                Some(edit) => self.apply_metadata_edit(edit),
                None => DeferredOp::None,
            },
            Action::EditTags => {
                if let Some(message) = self.core.toggle_tag_editor(&self.meta_worker) {
                    self.show_toast(message);
                }
                self.invalidate();
                DeferredOp::None
            }
            Action::AddToAlbum => {
                if let Some(message) = self.core.toggle_album_picker() {
                    self.show_toast(message);
                }
                self.invalidate();
                DeferredOp::None
            }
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
        self.core.overview_grid(w, h)
    }

    fn overview_bar(&self, selected: usize) -> OverviewBar {
        let (w, h) = self.renderer.client_size_dip();
        self.core.overview_bar(w, h, selected)
    }

    fn start_overview_thumbs(&self, dim: u32) -> ThumbnailScheduler {
        let hwnd_raw = self.hwnd.0 as isize;
        let alive = Arc::clone(&self.alive);
        ThumbnailScheduler::with_decoder(dim, self.overview_thumb_decoder(), move || {
            post_wakeup(hwnd_raw, &alive, WM_APP_OVERVIEW_THUMB);
        })
    }

    fn open_overview(&mut self) -> DeferredOp {
        if self.folder_index.folder.is_none() && self.library.is_none() {
            self.show_toast("Open an image first to see its folder");
            return DeferredOp::None;
        }
        if self.slideshow_active {
            self.handle_action(Action::ToggleSlideshow);
        }
        self.clear_tooltip();
        self.core.close_popups();
        self.core.grid_opening();
        self.dragging = false;
        self.gallery_drag = None;
        self.gallery_state.scrollbar_dragging = false;
        self.gallery_state.scrollbar_hovered = false;
        self.gallery_state.hovered_index = None;
        let grid = self.overview_grid();
        let thumb_dim = grid.thumb_dim(self.dpi);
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
        self.invalidate();
        DeferredOp::ReleaseMouseAndSetTitle(self.format_current_title())
    }

    /// Goes on with the animation that was stopped while something covered it.
    fn resume_animation(&mut self) {
        if let Some(ref anim) = self.active_anim
            && !self.anim_paused
        {
            let delay = anim.frames.get(self.anim_frame_idx).map_or(100, |f| f.delay_ms);
            unsafe {
                let _ = SetTimer(Some(self.hwnd), TIMER_ANIM_FRAME, delay, None);
            }
        }
    }

    fn window_size(&self) -> WindowSize {
        let (w_dip, h_dip) = self.renderer.client_size_dip();
        WindowSize { w_dip, h_dip, scale: self.dpi / 96.0 }
    }

    fn open_compare(&mut self) -> DeferredOp {
        if self.slideshow_active {
            self.handle_action(Action::ToggleSlideshow);
        }
        if let Err(message) = self.core.open_compare(&self.meta_worker) {
            self.show_toast(message);
            return DeferredOp::None;
        }
        self.clear_tooltip();
        self.dragging = false;
        self.gallery_drag = None;
        self.invalidate();
        DeferredOp::ReleaseMouseAndSetTitle(self.format_current_title())
    }

    /// `None` if the action should be handled as usual.
    fn apply_compare_outcome(&mut self, outcome: CompareOutcome) -> Option<DeferredOp> {
        match outcome {
            CompareOutcome::Normal => return None,
            CompareOutcome::Nothing => return Some(DeferredOp::None),
            CompareOutcome::Redraw => {}
            CompareOutcome::Moved => self.schedule_hq_settle(),
            CompareOutcome::Closed => {
                self.core.compare_closed_rejected_hide(Instant::now());
                self.sync_rejected_hide_timer();
                self.refit_if_needed();
                if self.overview.is_none() {
                    self.resume_animation();
                }
                self.last_synced_gallery_index = None;
                self.sync_gallery_to_active();
                self.invalidate();
                return Some(DeferredOp::ReleaseMouseAndSetTitle(self.format_current_title()));
            }
        }
        self.invalidate();
        Some(DeferredOp::None)
    }

    /// Input for the light table, which gets everything that isn't meant for a popup above it.
    fn compare_input(
        &mut self,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> Option<(Option<LRESULT>, DeferredOp)> {
        if self.compare.is_none() || self.core.is_popup_open() {
            return None;
        }
        let done = Some(LRESULT(0));
        let size = self.window_size();
        let pt = signed_point(lparam);
        let (x, y) = self.px_to_dip(pt.0, pt.1);
        let outcome = match msg {
            WM_LBUTTONDOWN => {
                self.last_mouse_px = pt;
                self.core.compare_press(size, x, y);
                self.invalidate();
                return Some((done, DeferredOp::CaptureMouse));
            }
            WM_LBUTTONDBLCLK => self.core.compare_double_click(size, x, y),
            WM_MOUSEMOVE => {
                let (dx, dy) = (pt.0 - self.last_mouse_px.0, pt.1 - self.last_mouse_px.1);
                self.last_mouse_px = pt;
                if !self.compare.as_ref().is_some_and(|c| c.dragging) || (dx, dy) == (0, 0) {
                    return Some((done, DeferredOp::None));
                }
                self.core.compare_pan(size, f64::from(dx), f64::from(dy))
            }
            WM_LBUTTONUP | WM_CAPTURECHANGED => {
                if let Some(compare) = self.compare.as_mut() {
                    compare.dragging = false;
                }
                let release = msg == WM_LBUTTONUP;
                return Some((done, if release { DeferredOp::ReleaseMouse } else { DeferredOp::None }));
            }
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                let sideways = msg == WM_MOUSEHWHEEL;
                let raw = (wparam.0 >> 16) as i16;
                let trackpad = self.trackpad_detector.classify_wheel(Instant::now(), raw, sideways);
                let pan = self.config.trackpad_pan
                    && trackpad
                    && !self.is_trackpad_zoom_modifier_down(wparam);
                let distance = f64::from(raw) * f64::from(size.scale);
                match (pan, sideways) {
                    (true, true) => self.core.compare_pan(size, -distance, 0.0),
                    (true, false) => self.core.compare_pan(size, 0.0, distance),
                    (false, true) => CompareOutcome::Nothing,
                    (false, false) => {
                        let mut at = POINT { x: pt.0, y: pt.1 };
                        unsafe {
                            let _ = ScreenToClient(self.hwnd, &mut at);
                        }
                        let factor = 1.15_f64.powf(f64::from(raw) / 120.0);
                        let at = self.px_to_dip(at.x, at.y);
                        self.core.compare_zoom(size, Some(at), |_| factor)
                    }
                }
            }
            WM_RBUTTONUP => CompareOutcome::Nothing,
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                self.clear_tooltip();
                self.last_syskey_handled = false;
                self.ignore_char &= (lparam.0 >> 30) & 1 != 0;
                let vk = wparam.0 as u16;
                let action = match vk {
                    0x1B if self.fullscreen => Some(Action::ToggleFullscreen),
                    0x1B => Some(Action::Compare),
                    0x09 => {
                        if let Some(compare) = self.compare.as_mut() {
                            compare.focus_next();
                        }
                        self.invalidate();
                        return Some((done, DeferredOp::None));
                    }
                    _ => vk_to_keychord(vk).and_then(|c| self.config.action_for_chord(&c)),
                };
                let Some(action) = action else { return Some((None, DeferredOp::None)) };
                self.last_syskey_handled = msg == WM_SYSKEYDOWN;
                let op = self.handle_action(action);
                self.ignore_char = self.has_text_focus();
                return Some((done, op));
            }
            _ => return None,
        };
        self.apply_compare_outcome(outcome).map(|op| (done, op))
    }

    /// Returns to normal viewing, showing `open` if given.
    fn close_overview(&mut self, open: Option<PathBuf>) -> DeferredOp {
        self.core.compare = None;
        // Until an image is picked in a grid again.
        self.core.grid_is_home &= open.is_some();
        if self.overview.take().is_none() {
            return DeferredOp::None;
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
            self.resume_animation();
            // Its handler returns the freed video memory to the system.
            unsafe {
                let _ = SetTimer(
                    Some(self.hwnd),
                    TIMER_PREFETCH_PROMOTE,
                    PREFETCH_PROMOTE_DELAY_MS as u32,
                    None,
                );
            }
        }
        self.invalidate();
        DeferredOp::ReleaseMouseAndSetTitle(self.format_current_title())
    }

    /// Switches between the image, the overview of its folder and the library.
    fn change_view(&mut self, action: Action) -> DeferredOp {
        let busy = self.file_op_running || self.pending_file_op.is_some();
        match self.core.view_change(action, busy) {
            ViewChange::OpenGrid => self.open_overview(),
            ViewChange::CloseGrid => self.close_overview(None),
            ViewChange::OpenLibrary(selection) => self.open_library(selection),
            ViewChange::LeaveLibrary => {
                self.core.leave_library();
                self.close_overview(None)
            }
            ViewChange::FolderOf(image) => {
                self.core.leave_library();
                if self.overview.is_some() {
                    self.close_overview(Some(image));
                } else {
                    self.ensure_folder_loaded(&image);
                }
                self.open_overview()
            }
            ViewChange::Refused(message) => {
                self.show_toast(message);
                DeferredOp::None
            }
        }
    }

    /// Opens the import, for which the library has to be open, or stops the one that is running.
    fn open_import(&mut self) -> DeferredOp {
        if let Some(message) = self.core.cancel_import() {
            self.show_warning(message);
            return DeferredOp::None;
        }
        if !self.config.grid_views.has_library() {
            self.show_warning("Photos are imported into the library, which is turned off in Settings");
            return DeferredOp::None;
        }
        let op = if self.library.is_none() {
            self.change_view(Action::ToggleLibrary)
        } else {
            DeferredOp::None
        };
        if self.library.is_some() {
            self.core.open_import();
            self.invalidate();
        }
        op
    }

    fn open_library(&mut self, selection: Selection) -> DeferredOp {
        if self.overview.take().is_some() {
            self.renderer.clear_overview_thumbnails();
        }
        self.folder_watcher = None;
        let hwnd_raw = self.hwnd.0 as isize;
        let alive = Arc::clone(&self.alive);
        self.core.open_library(&self.meta_worker, selection, move |message| {
            post_boxed(hwnd_raw, &alive, WM_APP_LIBRARY, message);
        });
        self.open_overview()
    }

    fn handle_library_message(&mut self, message: LibraryMessage) -> DeferredOp {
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
            self.invalidate();
            return DeferredOp::SetTitle(self.format_current_title());
        }
        if fx.redraw && self.overview.is_some() {
            self.invalidate();
        }
        DeferredOp::None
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
        if self.folder_index.needs_metadata() {
            // Unread images count as unrated, so the filter may still show wrong ones.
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

    fn open_overview_selection(&mut self) -> DeferredOp {
        match self.overview_focused_path() {
            Some(path) if is_video(&path) => DeferredOp::OpenVideo(path),
            Some(path) => {
                if let (Some(prev), Some(next)) =
                    (self.folder_index.current_index, self.folder_index.find_index(&path))
                {
                    self.last_nav_dir = if next < prev { -1 } else { 1 };
                }
                self.core.grid_is_home = true;
                self.close_overview(Some(path))
            }
            None => DeferredOp::None,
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
            self.invalidate();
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
        self.invalidate();
    }

    fn change_overview_card_size(&mut self, delta: i8) {
        if self.core.change_overview_card_size(delta) {
            self.relayout_overview();
        }
    }

    /// What `action` does while the overview is open; `None` if the same as always.
    fn handle_overview_action(&mut self, action: Action) -> Option<DeferredOp> {
        if let Some(edit) = RatingEdit::from_action(action) {
            return Some(self.rate_overview_selection(edit));
        }
        if action.runs_directly_in_overview() {
            return None;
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
                return Some(DeferredOp::None);
            }
            Action::ZoomOut => {
                self.change_overview_card_size(-1);
                return Some(DeferredOp::None);
            }
            Action::UndoMetadata => return Some(self.undo_overview_rating()),
            Action::DeleteToRecycleBin => {
                return Some(match self.overview_targets() {
                    Some(paths) => self.start_file_op(self.file_op(FileOpKind::Recycle, paths)),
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

    fn update_cursor(&mut self, x_dip: f32, y_dip: f32) {
        let (cw, ch) = self.renderer.client_size_dip();
        let next = self.core.cursor_at(cw, ch, x_dip, y_dip);
        if next != self.cursor {
            self.cursor = next;
            unsafe {
                apply_cursor(next);
            }
        }
    }

    fn dispatch_sidebar_click(&mut self, x_dip: f32, y_dip: f32, double: bool) -> (bool, DeferredOp) {
        let (client_w_dip, client_h_dip) = self.renderer.client_size_dip();
        match self.core.sidebar_click(client_w_dip, client_h_dip, x_dip, y_dip, double) {
            SidebarOutcome::Outside => (false, DeferredOp::None),
            SidebarOutcome::Redraw => {
                self.invalidate();
                (true, DeferredOp::None)
            }
            SidebarOutcome::RebuildFilter => {
                self.rebuild_gallery_filter_and_search();
                (true, DeferredOp::SetTitle(self.format_current_title()))
            }
            SidebarOutcome::PickFolder => (true, DeferredOp::PickLibraryFolder),
            SidebarOutcome::Import => (true, self.handle_action(Action::ImportPhotos)),
            SidebarOutcome::Toast(message) => {
                self.show_toast(message);
                (true, DeferredOp::None)
            }
            SidebarOutcome::UndoToast(message) => {
                self.set_toast(ToastState::with_undo(message));
                (true, DeferredOp::None)
            }
        }
    }

    /// Fixed keys of the grid. They need the state of Shift and Ctrl, unlike bindable actions.
    fn handle_overview_key(&mut self, vk: u16) -> Option<DeferredOp> {
        let down = |key: i32| unsafe { GetKeyState(key) < 0 };
        let ctrl = down(VK_CONTROL.0 as i32);
        let shift = down(VK_SHIFT.0 as i32);
        if down(VK_MENU.0 as i32) {
            return None;
        }
        if self.core.panels.focus == UiFocus::Panel(PanelId::Folders) {
            let key = match vk {
                0x25 => Some(TextKey::Left),
                0x26 => Some(TextKey::Up),
                0x27 => Some(TextKey::Right),
                0x28 => Some(TextKey::Down),
                0x23 => Some(TextKey::End),
                0x24 => Some(TextKey::Home),
                0x0D => Some(TextKey::Enter),
                0x1B => Some(TextKey::Escape),
                _ => None,
            };
            if let Some(key) = key {
                let (cw, ch) = self.renderer.client_size_dip();
                let outcome = self.core.sidebar_key(&key, cw, ch);
                let op = match outcome {
                    SidebarOutcome::Outside | SidebarOutcome::Redraw => {
                        self.invalidate();
                        DeferredOp::None
                    }
                    SidebarOutcome::RebuildFilter => {
                        self.rebuild_gallery_filter_and_search();
                        DeferredOp::SetTitle(self.format_current_title())
                    }
                    SidebarOutcome::PickFolder => DeferredOp::PickLibraryFolder,
                    SidebarOutcome::Import => self.handle_action(Action::ImportPhotos),
                    SidebarOutcome::Toast(message) => {
                        self.show_toast(message);
                        DeferredOp::None
                    }
                    SidebarOutcome::UndoToast(message) => {
                        self.set_toast(ToastState::with_undo(message));
                        DeferredOp::None
                    }
                };
                return Some(op);
            }
        }
        if self.core.panels.focus == UiFocus::Panel(PanelId::Browse) {
            let key = match vk {
                0x26 => Some(TextKey::Up),
                0x28 => Some(TextKey::Down),
                0x23 => Some(TextKey::End),
                0x24 => Some(TextKey::Home),
                0x0D => Some(TextKey::Enter),
                0x2E => Some(TextKey::Delete),
                0xBD => Some(TextKey::Insert("-".into())),
                0x1B => Some(TextKey::Escape),
                _ => None,
            };
            if let Some(key) = key {
                let (cw, ch) = self.renderer.client_size_dip();
                let outcome = self.core.browse_docked_key(&key, cw, ch);
                return Some(self.apply_popup_outcome(outcome));
            }
        }
        if self.core.panels.focus == UiFocus::Panel(PanelId::Properties) {
            let key = match vk {
                0x26 => Some(TextKey::Up),
                0x28 => Some(TextKey::Down),
                0x23 => Some(TextKey::End),
                0x24 => Some(TextKey::Home),
                0x1B => Some(TextKey::Escape),
                _ => None,
            };
            if let Some(key) = key {
                let (cw, ch) = self.renderer.client_size_dip();
                if self.core.properties_key(&key, cw, ch) {
                    self.invalidate();
                }
                return Some(DeferredOp::None);
            }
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
                let c = &mut self.core;
                if let Some(ov) = c.overview.as_mut()
                    && let Some(cursor) = ov.ui.cursor()
                {
                    ov.ui.toggle(&c.folder_index.items, cursor);
                    c.sync_properties();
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
                    self.core.sync_properties();
                    self.invalidate();
                    return Some(DeferredOp::None);
                }
                if self.core.escape_closes_grid() {
                    return Some(self.close_overview(None));
                }
                if self.fullscreen {
                    return Some(self.handle_action(Action::ToggleFullscreen));
                }
                return Some(DeferredOp::None);
            }
            _ => return None,
        };
        self.move_overview_cursor(step, ctrl, shift);
        Some(DeferredOp::None)
    }

    fn overview_hit(&self, x_dip: f32, y_dip: f32) -> Option<OverviewHit> {
        let (client_w_dip, client_h_dip) = self.renderer.client_size_dip();
        self.core.overview_hit(client_w_dip, client_h_dip, x_dip, y_dip)
    }

    /// `None` if the click isn't meant for excluding something.
    fn exclude_click(&mut self, wparam: WPARAM, x_dip: f32, y_dip: f32) -> Option<DeferredOp> {
        let alt = unsafe { GetKeyState(VK_MENU.0 as i32) < 0 };
        let (ctrl, shift) = ((wparam.0 & 0x0008) != 0, (wparam.0 & 0x0004) != 0);
        let op = if self.core.is_exclude_click(alt, ctrl, shift) { self.exclude_at(x_dip, y_dip) } else { None };
        self.ignore_alt_release |= alt && op.is_some();
        op
    }

    fn exclude_at(&mut self, x_dip: f32, y_dip: f32) -> Option<DeferredOp> {
        let (client_w_dip, client_h_dip) = self.renderer.client_size_dip();
        self.core.exclude_at(client_w_dip, client_h_dip, x_dip, y_dip).then(|| {
            self.rebuild_gallery_filter_and_search();
            DeferredOp::SetTitle(self.format_current_title())
        })
    }

    fn overview_mouse_down(&mut self, x_dip: f32, y_dip: f32, wparam: WPARAM, double: bool) -> DeferredOp {
        let (ctrl, shift) = ((wparam.0 & 0x0008) != 0, (wparam.0 & 0x0004) != 0);
        let (client_w_dip, client_h_dip) = self.renderer.client_size_dip();
        match self.core.panel_mouse_down(client_w_dip, client_h_dip, x_dip, y_dip, double) {
            PanelMouseOutcome::CaptureMouse => {
                self.update_cursor(x_dip, y_dip);
                self.invalidate();
                return DeferredOp::CaptureMouse;
            }
            PanelMouseOutcome::Handled => {
                self.relayout_overview();
                self.update_cursor(x_dip, y_dip);
                return DeferredOp::None;
            }
            PanelMouseOutcome::Outside => {}
        }
        let (handled, op) = self.dispatch_sidebar_click(x_dip, y_dip, double);
        if handled {
            return op;
        }
        if let Some(outcome) = self.core.browse_docked_click(client_w_dip, client_h_dip, x_dip, y_dip) {
            return self.apply_popup_outcome(outcome);
        }
        let alt = unsafe { GetKeyState(VK_MENU.0 as i32) < 0 };
        if let Some(outcome) = self.core.properties_click(client_w_dip, client_h_dip, x_dip, y_dip, alt) {
            self.ignore_alt_release |= alt;
            return self.apply_popup_outcome(outcome);
        }
        let hit = self.overview_hit(x_dip, y_dip);
        let grid = self.overview_grid();
        let c = &mut self.core;
        let Some(ov) = c.overview.as_mut() else {
            return DeferredOp::None;
        };
        let items = &c.folder_index.items;
        match hit {
            Some(OverviewHit::Card { index, on_check: false }) if double && !ctrl && !shift => {
                ov.ui.select_only(items, index);
                return self.open_overview_selection();
            }
            Some(OverviewHit::Card { index, on_check }) => {
                c.press_image(index, on_check, ctrl, shift, (x_dip, y_dip));
                c.sync_properties();
                self.invalidate();
                return if self.core.drag.is_some() { DeferredOp::CaptureMouse } else { DeferredOp::None };
            }
            Some(OverviewHit::Stack(_)) if double => {}
            Some(OverviewHit::Stack(index)) => return self.toggle_stack(Some(index)),
            Some(OverviewHit::Scrollbar) => {
                ov.ui.grab_scrollbar(&grid, y_dip);
                self.request_visible_thumbnails();
                self.invalidate();
                return DeferredOp::CaptureMouse;
            }
            Some(OverviewHit::Button(button)) => return self.press_overview_button(button),
            None if grid.area.contains(x_dip, y_dip) => {
                if ov.ui.begin_marquee(&grid, x_dip, y_dip, ctrl, shift) {
                    c.sync_properties();
                    self.invalidate();
                    return DeferredOp::CaptureMouse;
                }
            }
            None => {}
        }
        self.invalidate();
        DeferredOp::None
    }

    /// The mouse was moved with the button down on an image.
    fn drag_images(&mut self, x_dip: f32, y_dip: f32) -> DeferredOp {
        let (client_w_dip, client_h_dip) = self.renderer.client_size_dip();
        match self.core.drag_moved(client_w_dip, client_h_dip, (x_dip, y_dip)) {
            DragStep::Nothing => return DeferredOp::None,
            DragStep::Redraw => {}
            DragStep::Begin => match self.overview_targets() {
                Some(paths) => {
                    self.core.start_drag(paths);
                    unsafe {
                        SetTimer(Some(self.hwnd), TIMER_DRAG, drag::TICK.as_millis() as u32, None);
                    }
                }
                None => {
                    self.core.cancel_drag();
                    return DeferredOp::ReleaseMouse;
                }
            },
        }
        self.invalidate();
        DeferredOp::None
    }

    /// Opens or closes the stack of a card, or of the current photo.
    fn toggle_stack(&mut self, index: Option<usize>) -> DeferredOp {
        match self.core.toggle_stack(index) {
            Ok(()) => self.rebuild_gallery_filter_and_search(),
            Err(message) => self.show_toast(message),
        }
        DeferredOp::SetTitle(self.format_current_title())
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
        let (client_w_dip, client_h_dip) = self.renderer.client_size_dip();
        if self.core.is_over_sidebar(client_w_dip, client_h_dip, x_dip, y_dip) {
            let entries = self.core.sidebar_menu(client_w_dip, client_h_dip, x_dip, y_dip);
            if entries.is_empty() {
                return DeferredOp::None;
            }
            return DeferredOp::ShowMenu { at: screen, right_align: false, entries };
        }
        let hit = self.overview_hit(x_dip, y_dip);
        if let Some(OverviewHit::Card { index, .. } | OverviewHit::Stack(index)) = hit {
            let core = &mut self.core;
            if let Some(ov) = core.overview.as_mut()
                && core
                    .folder_index
                    .items
                    .get(index)
                    .is_some_and(|p| !ov.ui.is_selected(p))
            {
                // Right-clicking outside the selection acts on that image, as in Explorer.
                ov.ui.select_only(&core.folder_index.items, index);
            }
        }
        self.invalidate();
        DeferredOp::ShowMenu { at: screen, right_align: false, entries: self.core.context_menu() }
    }

    fn rate_overview_selection(&mut self, edit: RatingEdit) -> DeferredOp {
        if self.folder_index.needs_metadata() && self.unread_ratings() == 0 {
            self.rebuild_gallery_filter_and_search();
        }
        match self
            .core
            .rate_overview_selection(&self.meta_worker, edit, self.file_op_running)
        {
            OverviewRatingOutcome::NoChange => DeferredOp::None,
            OverviewRatingOutcome::Toast(msg) => {
                self.show_toast(msg);
                DeferredOp::None
            }
            OverviewRatingOutcome::Warning(msg) => {
                self.show_warning(msg);
                DeferredOp::None
            }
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
                self.invalidate();
                DeferredOp::None
            }
        }
    }

    fn undo_overview_rating(&mut self) -> DeferredOp {
        match self
            .core
            .undo_overview_rating(&self.meta_worker, self.file_op_running)
        {
            OverviewUndoOutcome::NoChange => DeferredOp::None,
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
                self.invalidate();
                DeferredOp::None
            }
        }
    }
}

/// Batch file operations, on the overview's selection or the viewed image.
impl WindowState {
    fn pick_transfer_folder(&mut self, copy: bool) -> DeferredOp {
        let paths = if self.overview.is_some() {
            self.overview_targets()
        } else if self.current_path.is_some() {
            self.file_op_targets()
        } else {
            None
        };
        let Some(paths) = paths else {
            return DeferredOp::None;
        };
        let make_kind = if copy { FileOpKind::Copy } else { FileOpKind::Move };
        DeferredOp::PickFolder(self.file_op(make_kind(PathBuf::new()), paths))
    }

    /// Starts `op` now, or as soon as pending rating changes are saved into the files.
    fn start_file_op(&mut self, op: FileOp) -> DeferredOp {
        let unsaved = self.meta_worker.has_pending_writes();
        let start = self.core.begin_file_op(op, self.file_op_running, unsaved);
        self.apply_file_op_start(start)
    }

    fn apply_file_op_start(&mut self, start: FileOpStart) -> DeferredOp {
        match start {
            FileOpStart::Run(op) => {
                self.file_op_running = true;
                return DeferredOp::RunFileOp(op);
            }
            FileOpStart::Waits(message) => self.show_toast(message),
            FileOpStart::Refused(message) => self.show_warning(message),
            FileOpStart::Asking => self.invalidate(),
        }
        DeferredOp::None
    }

    /// Forgets the files that are gone and returns the new title.
    fn finish_file_op(&mut self, op: &FileOp, result: Result<bool, String>, moved: &Moves) -> String {
        self.file_op_running = false;
        if let FileOpKind::Rename(job) = &op.kind {
            return self.finish_rename(job, result.err());
        }
        if let FileOpKind::Export(job) = &op.kind {
            let message = self.core.finish_export(op, job);
            match result {
                Err(e) => self.show_warning(e),
                Ok(_) => self.show_toast(message),
            }
            return self.format_current_title();
        }
        if let FileOpKind::Import(job) = &op.kind {
            if let Some(message) = self.core.finish_import(job, result.err()) {
                self.show_warning(message);
            }
            self.invalidate();
            return self.format_current_title();
        }
        if let FileOpKind::Folder(task) = &op.kind {
            let done = self.core.finish_folder_task(task, matches!(result, Ok(true)));
            match (result, done.message) {
                (Err(e), _) => self.show_warning(e),
                (Ok(_), Some(message)) => self.show_toast(message),
                (Ok(false), None) if matches!(task, FolderTask::Copy { .. }) => {
                    self.show_warning("Not everything in the folder was copied");
                }
                (Ok(_), None) => {}
            }
            return if done.moved.is_empty() {
                self.show_without(&done.removed)
            } else {
                self.show_under_new_names(&done.moved)
            };
        }
        let removed = match op.kind {
            FileOpKind::Rename(_) | FileOpKind::Export(_) | FileOpKind::Import(_) | FileOpKind::Folder(_) => {
                return self.format_current_title();
            }
            FileOpKind::Copy(_) => HashSet::new(),
            FileOpKind::Move(_) | FileOpKind::Recycle => op.removed_paths(),
        };
        let album_warning = self.core.albums_after_file_op(&op.kind, &removed, moved);
        self.core.library_files_moved(&removed);
        match (&op.kind, result) {
            (_, Err(e)) => self.show_warning(e),
            (FileOpKind::Copy(_), Ok(true)) => self.show_toast(op.describe(op.paths.len())),
            (FileOpKind::Copy(_), Ok(false)) => self.show_warning("Not all files were copied"),
            (_, Ok(_)) if !removed.is_empty() => {
                if self.config.show_toasts {
                    self.set_toast(self.core.file_op_toast(op, removed.len()));
                }
            }
            // Cancelled before anything happened.
            (_, Ok(_)) => {}
        }
        if let Some(warning) = album_warning {
            self.show_warning(warning);
        }
        self.show_without(&removed)
    }

    /// Drops images that are gone and returns the new title.
    fn show_without(&mut self, removed: &HashSet<PathBuf>) -> String {
        if removed.is_empty() {
            self.invalidate();
            return self.format_current_title();
        }
        for path in removed {
            self.renderer.evict_path(path);
        }
        // Messages were handled meanwhile, so another folder may be open by now; its list then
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
        self.invalidate();
        self.format_current_title()
    }

    fn finish_rename(&mut self, job: &RenameJob, error: Option<String>) -> String {
        self.renaming = false;
        let (touched, message) = self.core.finish_rename(job);
        if let Some(e) = error {
            self.show_warning(e);
        } else if let Some(message) = message {
            self.show_toast(message);
        }
        self.show_under_new_names(&touched)
    }

    /// `touched` are the old and the new names. Returns the new title.
    fn show_under_new_names(&mut self, touched: &[PathBuf]) -> String {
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
        self.invalidate();
        self.format_current_title()
    }

    /// Closes the window once no file is being changed any more. Ratings are saved in the
    /// background, so for those it disappears right away.
    fn request_close(&mut self) -> DeferredOp {
        if self.core.asks_before_closing() {
            self.invalidate();
            return DeferredOp::RestoreWindow;
        }
        self.closing = true;
        self.core.cancel_background_jobs();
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
        if self.core.asks_before_closing() {
            self.invalidate();
            unsafe {
                let _ = ShutdownBlockReasonCreate(self.hwnd, w!("Rotated images have not been saved."));
            }
            return false;
        }
        self.core.cancel_background_jobs();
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
        self.core
            .save_config_with_geometry(Some(rc.left), Some(rc.top), w, h, maximized);
    }

    fn show_no_image(&mut self) {
        // Whatever is still being decoded must not appear any more.
        self.decode_generation = self.decode_generation.wrapping_add(1);
        self.scheduler.set_generation(self.decode_generation);
        self.scheduler.clear_prefetch();
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_PREFETCH_PROMOTE);
        }
        self.demosaicing_current = false;
        self.loading_initial = false;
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

/// Whether the title bar is a light one, and its colour if it isn't the system's.
type TitleBarLook = (bool, Option<COLORREF>);

fn title_bar_look(theme: &Theme) -> TitleBarLook {
    let color = theme.title_bar.map(|[r, g, b, _]| {
        let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u32;
        COLORREF(byte(r) | byte(g) << 8 | byte(b) << 16)
    });
    (theme.is_light, color)
}

fn style_title_bar(hwnd: HWND, (light, color): TitleBarLook) {
    let set = |attribute, value: u32| unsafe {
        let size = std::mem::size_of::<u32>() as u32;
        DwmSetWindowAttribute(hwnd, attribute, &value as *const u32 as *const _, size)
    };
    let dark = u32::from(!light);
    if set(DWMWA_USE_IMMERSIVE_DARK_MODE, dark).is_err() {
        // Its number in Windows 10 1809–1909 (builds 17763–18363).
        let _ = set(DWMWINDOWATTRIBUTE(19), dark);
    }
    // Only Windows 11 has this one.
    let _ = set(DWMWA_CAPTION_COLOR, color.map_or(DWMWA_COLOR_DEFAULT, |c| c.0));
}

pub fn run(
    config: AppConfig,
    early_decode: Option<EarlyDecodeHandle>,
    start_view: StartView,
) -> windows::core::Result<()> {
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

        let initial_view = start_view.background_view();
        let title_bar_look = title_bar_look(&Theme::new(&config, initial_view));
        style_title_bar(hwnd, title_bar_look);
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
        let renderer = D2DRenderer::new(hwnd, dpi, &config, initial_view)?;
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
            folder_watcher: None,
            core: AppCore::new(
                config,
                recent_self_write,
                initial_path.clone(),
                early_decode.is_some(),
            ),
            saved_placement: initial_placement,
            saved_style: initial_style,
            was_minimized: false,
            in_size_move: false,
            last_resize: None,
            wheel_nav: (0.0, Instant::now()),
            mouse_tracking: false,
            last_syskey_handled: false,
            ignore_alt_release: false,
            ignore_char: false,
            trackpad_detector: TrackpadScrollDetector::default(),
            last_mouse_px: (0, 0),
            dpi,
            file_op_running: false,
            closing: false,
            placement_saved: false,
            title_bar_look,
            cursor: CursorKind::Default,
        };

        let (hwnd_raw, alive_tasks) = (hwnd.0 as isize, Arc::clone(&alive));
        state.core.tasks = Some(Arc::new(move |message| {
            post_boxed(hwnd_raw, &alive_tasks, WM_APP_TASK, message);
        }));

        if let Some(ref p) = initial_path {
            state.ensure_folder_loaded(p);
            state.request_metadata_if_needed(p);
        }

        // The title is set below.
        match start_view {
            StartView::Image => {}
            StartView::Library => {
                state.open_library(Selection::default());
            }
            StartView::Overview => {
                if initial_path.is_none()
                    && let Some(folder) = state.config.last_folder.clone().filter(|f| f.is_dir())
                {
                    state.load_folder(folder);
                }
                if state.folder_index.folder.is_some() {
                    state.open_overview();
                }
            }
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

        if state.core.config.keybinds_migrated {
            state.core.config.keybinds_migrated = false;
            state.core.save_config();
            state.show_toast("Shortcuts updated to simpler defaults — see Settings → Mouse & keys");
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

    if let Some((handled, op)) = state.compare_input(msg, wparam, lparam) {
        drop(state);
        execute_deferred(hwnd, &cell, op);
        return handled.unwrap_or_else(|| unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) });
    }

    let (handled, deferred) = match msg {
        WM_SIZE => {
            if wparam.0 == SIZE_MINIMIZED as usize {
                state.was_minimized = true;
                unsafe {
                    let _ = KillTimer(Some(hwnd), TIMER_ANIM_FRAME);
                    let _ = KillTimer(Some(hwnd), TIMER_SLIDESHOW);
                }
                state.ram_cache.clear();
                state.core.unload_compared();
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
                        state.core.settings_scroll_by(client_w_dip, client_h_dip, 0.0);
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
                        state.core.restore_compared();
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
                state.core.settings_scroll_by(cw, ch, 0.0);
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
            let s = &mut *state;
            let fx = s.core.handle_metadata_event(&s.meta_worker, event);
            if fx.schedule_overview_rebuild {
                unsafe {
                    let _ = SetTimer(
                        Some(hwnd),
                        TIMER_FILTER_REBUILD,
                        OVERVIEW_REBUILD_DELAY_MS as u32,
                        None,
                    );
                }
            } else if fx.schedule_strip_rebuild {
                unsafe {
                    let _ = SetTimer(Some(hwnd), TIMER_FILTER_REBUILD, 50, None);
                }
            }
            if fx.rebuild_filter_now {
                state.rebuild_gallery_filter_and_search();
            }
            if let Some((path, turn)) = fx.turned {
                state.renderer.turn_path(&path, turn);
                state.request_visible_thumbnails();
            }
            if fx.redraw {
                state.invalidate();
            }
            if let Some(msg) = fx.toast {
                state.show_toast(msg);
            }
            if let Some(msg) = fx.undo_toast {
                state.set_toast(ToastState::with_undo(msg));
            }
            if let Some(msg) = fx.warning {
                state.show_warning(msg);
            }
            let op = if let Some(pending) = fx.start_pending_file_op {
                let unsaved = state.meta_worker.has_pending_writes();
                let running = state.file_op_running;
                let start = state.core.resume_file_op(pending, running, unsaved);
                state.apply_file_op_start(start)
            } else if fx.close {
                state.request_close()
            } else if fx.update_title {
                DeferredOp::SetTitle(state.format_current_title())
            } else {
                DeferredOp::None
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
                && !state.renaming
                && state.folder_index.folder.as_ref() == Some(&scan.folder)
            {
                let active = state.current_path.clone();
                let was_gallery_shown = state.is_gallery_shown();
                let c = &mut state.core;
                c.sync_rejected_hide_to_index();
                let filter = c.folder_index.filter.clone();
                c.folder_index.set_items_with_filter(
                    scan.folder,
                    (scan.items, scan.days),
                    filter,
                    &c.rating_cache,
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
                if state.overview.is_some() || state.folder_index.wants_ratings() {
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
        WM_APP_TITLE_BAR => {
            (Some(LRESULT(0)), DeferredOp::StyleTitleBar(state.title_bar_look))
        }
        WM_APP_TASK => {
            let message = unsafe { *Box::from_raw(lparam.0 as *mut TaskMessage) };
            let outcome = state.core.handle_task(message);
            (Some(LRESULT(0)), state.apply_popup_outcome(outcome))
        }
        WM_APP_LIBRARY => {
            let message = unsafe { *Box::from_raw(lparam.0 as *mut LibraryMessage) };
            let op = state.handle_library_message(message);
            (Some(LRESULT(0)), op)
        }
        WM_SETFOCUS => {
            state.core.check_library_for_changes();
            (None, DeferredOp::None)
        }
        WM_APP_FOLDER_DIRTY => {
            let changed = unsafe { *Box::from_raw(lparam.0 as *mut Vec<PathBuf>) };
            // After a rename the folder is listed again anyway.
            let (title, need_rescan) =
                if state.renaming { (None, false) } else { state.reload_changed_files(&changed) };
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
        WM_TIMER if wparam.0 == TIMER_DRAG => {
            let (w_dip, h_dip) = state.renderer.client_size_dip();
            let ctrl = unsafe { GetKeyState(VK_CONTROL.0 as i32) < 0 };
            let mut redraw = state.core.drag_tick(w_dip, h_dip, ctrl);
            if state.core.marquee_tick(w_dip, h_dip) {
                state.request_visible_thumbnails();
                redraw = true;
            }
            if redraw {
                state.invalidate();
            }
            if !state.core.is_dragging_images() && !state.core.is_marquee_selecting() {
                unsafe {
                    let _ = KillTimer(Some(hwnd), TIMER_DRAG);
                }
            }
            (Some(LRESULT(0)), DeferredOp::None)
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
            } else if wparam.0 == TIMER_ANIM_FRAME && state.is_image_covered() {
                // Started again by whatever uncovers it.
                unsafe {
                    let _ = KillTimer(Some(hwnd), TIMER_ANIM_FRAME);
                }
                (Some(LRESULT(0)), DeferredOp::None)
            } else if wparam.0 == TIMER_ANIM_FRAME {
                if !state.anim_paused && !unsafe { IsIconic(hwnd).as_bool() } {
                    let s = &mut *state;
                    let next_info = if let Some(ref anim) = s.core.active_anim
                        && !anim.frames.is_empty()
                    {
                        let next_idx = (s.core.anim_frame_idx + 1) % anim.frames.len();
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
            } else if wparam.0 == TIMER_HIDE_REJECTED {
                unsafe {
                    let _ = KillTimer(Some(hwnd), TIMER_HIDE_REJECTED);
                }
                let changed = state.core.poll_rejected_hide(Instant::now());
                state.sync_rejected_hide_timer();
                if changed {
                    state.sync_toast_timer();
                    state.last_synced_gallery_index = None;
                    state.sync_gallery_to_active();
                    state.invalidate();
                    (
                        Some(LRESULT(0)),
                        DeferredOp::SetTitle(state.format_current_title()),
                    )
                } else {
                    (Some(LRESULT(0)), DeferredOp::None)
                }
            } else if wparam.0 == TIMER_FILTER_REBUILD {
                unsafe {
                    let _ = KillTimer(Some(hwnd), TIMER_FILTER_REBUILD);
                }
                if let Some(ov) = state.overview.as_mut() {
                    ov.rebuild_due = false;
                    state.invalidate();
                }
                if state.overview.is_some()
                    || state.folder_index.wants_ratings()
                    || (!state.loading_initial && state.core.list_follows_metadata())
                {
                    state.prefetch_missing_folder_metadata();
                }
                if state.core.list_follows_metadata() {
                    state.rebuild_gallery_filter_and_search();
                    (
                        Some(LRESULT(0)),
                        DeferredOp::SetTitle(state.format_current_title()),
                    )
                } else {
                    (Some(LRESULT(0)), DeferredOp::None)
                }
            } else if wparam.0 == TIMER_HOVER_LOAD {
                unsafe {
                    let _ = KillTimer(Some(hwnd), TIMER_HOVER_LOAD);
                }
                if let Some(key) = state.core.hovered_to_load()
                    && !state.renderer.has_vram_cached(&key)
                {
                    state.scheduler.load_ahead(key, state.decode_generation);
                }
                (Some(LRESULT(0)), DeferredOp::None)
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
                    if state.core.settle_viewer_properties() {
                        state.invalidate();
                    }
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

            if let Some(outcome) = state.core.toast_click(client_w_dip, client_h_dip, x_dip, y_dip) {
                let op = state.apply_popup_outcome(outcome);
                (Some(LRESULT(0)), op)
            } else if let Some(op) = state.exclude_click(wparam, x_dip, y_dip) {
                (Some(LRESULT(0)), op)
            } else if state.settings.open {
                let op = state.handle_settings_click(x_dip, y_dip);
                (Some(LRESULT(0)), op)
            } else if state.sort_menu.open {
                let op = state.handle_sort_menu_click(x_dip, y_dip);
                (Some(LRESULT(0)), op)
            } else if state.core.is_popup_open() {
                let outcome = state.core.popup_click(client_w_dip, client_h_dip, x_dip, y_dip);
                let op = state.apply_popup_outcome(outcome);
                (Some(LRESULT(0)), op)
            } else if state.filter_menu.open {
                let changed =
                    state.core.filter_menu_click(client_w_dip, client_h_dip, x_dip, y_dip);
                if changed {
                    state.rebuild_gallery_filter_and_search();
                    (
                        Some(LRESULT(0)),
                        DeferredOp::SetTitle(state.format_current_title()),
                    )
                } else {
                    state.invalidate();
                    (Some(LRESULT(0)), DeferredOp::None)
                }
            } else if state.search_bar.open
                && state
                    .core
                    .search_bar_layout(client_w_dip, client_h_dip)
                    .bar_rect
                    .contains(x_dip, y_dip)
            {
                let sb_layout = state.core.search_bar_layout(client_w_dip, client_h_dip);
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
            } else if state.core.empty_show_rejected_click(client_w_dip, client_h_dip, x_dip, y_dip) {
                state.rebuild_gallery_filter_and_search();
                (
                    Some(LRESULT(0)),
                    DeferredOp::SetTitle(state.format_current_title()),
                )
            } else if state.overview.is_some() {
                state.search_bar.focused = false;
                state.search_bar.select_all = false;
                let op = state.overview_mouse_down(x_dip, y_dip, wparam, false);
                (Some(LRESULT(0)), op)
            } else if let Some(op) = {
                match state.core.panel_mouse_down(client_w_dip, client_h_dip, x_dip, y_dip, false) {
                    PanelMouseOutcome::CaptureMouse => {
                        state.update_cursor(x_dip, y_dip);
                        state.invalidate();
                        Some(DeferredOp::CaptureMouse)
                    }
                    PanelMouseOutcome::Handled => {
                        state.refit_if_needed();
                        state.update_cursor(x_dip, y_dip);
                        state.invalidate();
                        Some(DeferredOp::None)
                    }
                    PanelMouseOutcome::Outside => {
                        let alt = unsafe { GetKeyState(VK_MENU.0 as i32) < 0 };
                        state
                            .core
                            .properties_click(client_w_dip, client_h_dip, x_dip, y_dip, alt)
                            .map(|outcome| {
                                state.ignore_alt_release |= alt;
                                state.apply_popup_outcome(outcome)
                            })
                    }
                }
            } {
                (Some(LRESULT(0)), op)
            } else if state.is_gallery_shown() && y_dip >= client_h_dip - GALLERY_HEIGHT_DIP {
                if state.search_bar.focused {
                    state.search_bar.focused = false;
                    state.search_bar.select_all = false;
                }
                let count = state.folder_index.items.len();
                if let Some((track, thumb)) =
                    state.gallery_state.scrollbar_at(y_dip, count, client_w_dip, client_h_dip)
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
        WM_MBUTTONDOWN | WM_MBUTTONDBLCLK if state.config.exclude_click == ExcludeClick::Middle => {
            let pt = signed_point(lparam);
            let (x_dip, y_dip) = state.px_to_dip(pt.0, pt.1);
            (Some(LRESULT(0)), state.exclude_at(x_dip, y_dip).unwrap_or(DeferredOp::None))
        }
        WM_LBUTTONDBLCLK => {
            state.clear_tooltip();
            let pt = signed_point(lparam);
            let (x_dip, y_dip) = state.px_to_dip(pt.0, pt.1);
            let (client_w_dip, client_h_dip) = state.renderer.client_size_dip();
            let in_toolbar = state.is_toolbar_shown() && y_dip < TOOLBAR_HEIGHT_DIP;
            let in_gallery = state.is_gallery_shown() && y_dip >= client_h_dip - GALLERY_HEIGHT_DIP;
            if let Some(op) = state.exclude_click(wparam, x_dip, y_dip) {
                (Some(LRESULT(0)), op)
            } else if state.settings.open {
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
            } else if state.core.panel_mouse_down(client_w_dip, client_h_dip, x_dip, y_dip, true)
                != PanelMouseOutcome::Outside
            {
                state.refit_if_needed();
                state.update_cursor(x_dip, y_dip);
                state.invalidate();
                (Some(LRESULT(0)), DeferredOp::None)
            } else if state.core.is_over_properties(client_w_dip, client_h_dip, x_dip, y_dip) {
                (Some(LRESULT(0)), DeferredOp::None)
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
                state.hovered_image_changed();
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
            if state.core.panels.close_hovered.take().is_some() {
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
                if state.core.settings_mouse_move(client_w_dip, client_h_dip, x_dip, y_dip) {
                    state.invalidate();
                }
            } else if state.core.is_dragging_panel() {
                let (x_dip, y_dip) = state.px_to_dip(pt.0, pt.1);
                let (client_w_dip, client_h_dip) = state.renderer.client_size_dip();
                if state.core.panel_mouse_move(client_w_dip, client_h_dip, x_dip, y_dip) {
                    if state.overview.is_some() {
                        state.relayout_overview();
                    } else {
                        state.refit_if_needed();
                        state.invalidate();
                    }
                }
                state.update_cursor(x_dip, y_dip);
            } else if state.core.drag.is_some() {
                let (x_dip, y_dip) = state.px_to_dip(pt.0, pt.1);
                let op = state.drag_images(x_dip, y_dip);
                drop(state);
                execute_deferred(hwnd, &cell, op);
                return LRESULT(0);
            } else if state.core.is_marquee_selecting() {
                let (x_dip, y_dip) = state.px_to_dip(pt.0, pt.1);
                let (w_dip, h_dip) = state.renderer.client_size_dip();
                let (redraw, needs_scroll) = state.core.update_marquee(w_dip, h_dip, x_dip, y_dip);
                if needs_scroll {
                    unsafe {
                        SetTimer(Some(hwnd), TIMER_DRAG, drag::TICK.as_millis() as u32, None);
                    }
                }
                if redraw {
                    state.invalidate();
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
                let c = &mut state.core;
                let mut need_thumb_refresh = false;
                if let Some(gdrag) = c.gallery_drag.as_mut() {
                    match gdrag {
                        GalleryDragState::Scrollbar { grab_offset_dip } => {
                            if let Some((track, thumb)) =
                                c.gallery_state
                                    .scrollbar_rects(count, client_w_dip, client_h_dip)
                            {
                                c.gallery_state.scroll_from_thumb_x(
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
                                c.gallery_state.scroll_x_dip = *start_scroll_x - dx;
                                c.gallery_state.clamp_scroll(count, client_w_dip);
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
                let mut changed =
                    state.core.hover_popups(client_w_dip, client_h_dip, x_dip, y_dip)
                        | state.core.sidebar_hover(client_w_dip, client_h_dip, x_dip, y_dip)
                        | state.core.panel_mouse_move(client_w_dip, client_h_dip, x_dip, y_dip);
                state.update_cursor(x_dip, y_dip);
                let mut next_tip = None;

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
                    state.hovered_image_changed();
                    changed = true;
                }

                let next_sb_hover = state.is_gallery_shown()
                    && state
                        .gallery_state
                        .scrollbar_at(y_dip, state.folder_index.items.len(), client_w_dip, client_h_dip)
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

                let next_tip = next_tip
                    .or_else(|| state.shortened_tip(client_w_dip, client_h_dip, x_dip, y_dip));
                state.update_hover_tooltip(next_tip);
                if changed {
                    state.invalidate();
                }
            }
            (Some(LRESULT(0)), DeferredOp::None)
        }
        WM_LBUTTONUP if state.core.is_dragging_panel() => {
            let pt = signed_point(lparam);
            let (x_dip, y_dip) = state.px_to_dip(pt.0, pt.1);
            let (w_dip, h_dip) = state.renderer.client_size_dip();
            let outcome = state.core.panel_mouse_up(w_dip, h_dip, x_dip, y_dip);
            let op = match outcome {
                PanelReleaseOutcome::ClickThrough => {
                    if let Some(out) = state.core.browse_docked_click(w_dip, h_dip, x_dip, y_dip) {
                        state.apply_popup_outcome(out)
                    } else {
                        state.dispatch_sidebar_click(x_dip, y_dip, false).1
                    }
                }
                PanelReleaseOutcome::Handled => {
                    if state.overview.is_some() {
                        state.relayout_overview();
                    } else {
                        state.refit_if_needed();
                        state.invalidate();
                    }
                    DeferredOp::None
                }
                PanelReleaseOutcome::None => DeferredOp::None,
            };
            state.update_cursor(x_dip, y_dip);
            drop(state);
            execute_deferred(hwnd, &cell, DeferredOp::ReleaseMouse);
            execute_deferred(hwnd, &cell, op);
            return LRESULT(0);
        }
        WM_LBUTTONUP if state.core.drag.is_some() => {
            let (w_dip, h_dip) = state.renderer.client_size_dip();
            let outcome = state.core.drop_images(w_dip, h_dip, (wparam.0 & 0x0008) != 0);
            let op = state.apply_popup_outcome(outcome);
            drop(state);
            execute_deferred(hwnd, &cell, DeferredOp::ReleaseMouse);
            execute_deferred(hwnd, &cell, op);
            return LRESULT(0);
        }
        WM_LBUTTONUP if state.core.is_marquee_selecting() => {
            state.core.finish_marquee();
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_DRAG);
            }
            state.invalidate();
            (Some(LRESULT(0)), DeferredOp::ReleaseMouse)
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
            } else if let Some(title_changed) = state.core.settings_release() {
                state.invalidate();
                let op = if title_changed {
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
                || state.core.is_menu_open()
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
            if state.settings.open
                || state.dragging
                || state.gallery_drag.is_some()
                || state.core.drag.is_some()
            {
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
                if state.is_over_popup(pt) {
                    return LRESULT(0);
                }
                let entries = state.core.context_menu();
                (
                    Some(LRESULT(0)),
                    DeferredOp::ShowMenu { at: screen_pt, right_align: false, entries },
                )
            }
        }
        WM_CAPTURECHANGED => {
            if state.core.cancel_panel_drag() {
                state.relayout_overview();
                state.invalidate();
            }
            if state.core.cancel_drag() {
                state.invalidate();
            }
            if state.core.finish_marquee() {
                unsafe {
                    let _ = KillTimer(Some(hwnd), TIMER_DRAG);
                }
                state.invalidate();
            }
            if let Some(ov) = state.overview.as_mut()
                && ov.ui.scrollbar_grab.take().is_some()
            {
                state.invalidate();
            }
            if state.gallery_drag.take().is_some() {
                state.gallery_state.scrollbar_dragging = false;
                state.invalidate();
            }
            if state.core.settings_cancel_drag() {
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
                let (x_dip, y_dip) = state.px_to_dip(client_pt.x, client_pt.y);
                let (client_w_dip, client_h_dip) = state.renderer.client_size_dip();

                if state.settings.open {
                    let by = -(delta as f32) * 60.0;
                    state.core.settings_scroll_by(client_w_dip, client_h_dip, by);
                    state.invalidate();
                } else if state.core.is_popup_open() {
                    state.core.popup_scroll(
                        client_w_dip,
                        client_h_dip,
                        -(delta * 3.0).round() as isize,
                    );
                    state.invalidate();
                } else if state.core.is_menu_open() {
                    // Scrolling must not change what is behind the open menu.
                } else if state.core.is_over_sidebar(client_w_dip, client_h_dip, x_dip, y_dip) {
                    state.core.sidebar_scroll(client_w_dip, client_h_dip, -(delta as f32) * 3.0);
                    state.invalidate();
                } else if state.core.is_over_browse_panel(client_w_dip, client_h_dip, x_dip, y_dip) {
                    state.core.browse_docked_scroll(client_w_dip, client_h_dip, -(delta as f32) * 3.0);
                    state.invalidate();
                } else if state.core.is_over_properties(client_w_dip, client_h_dip, x_dip, y_dip) {
                    state.core.properties_scroll(client_w_dip, client_h_dip, -(delta as f32) * 3.0);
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
            // The key that opened a text field also arrives here and isn't meant for it.
            let typed = char::from_u32(wparam.0 as u32)
                .filter(|&ch| ch >= ' ' && ch != '\x7f')
                .filter(|_| {
                    !state.ignore_char
                        && (!state.settings.open || state.core.has_settings_search_focus())
                });
            let op = match typed {
                Some(ch) => state.type_text(ch.to_string()),
                None => DeferredOp::None,
            };
            (Some(LRESULT(0)), op)
        }
        // Without a letter: only `Alt` was pressed.
        WM_SYSCOMMAND if wparam.0 & 0xFFF0 == SC_KEYMENU as usize && lparam.0 == 0 => {
            let ignored = std::mem::take(&mut state.ignore_alt_release);
            (ignored.then_some(LRESULT(0)), DeferredOp::None)
        }
        WM_SYSCHAR => {
            // Suppress Windows default system beep on Alt+Enter and any handled Alt keybind.
            if wparam.0 == 0x0D || std::mem::take(&mut state.last_syskey_handled) {
                (Some(LRESULT(0)), DeferredOp::None)
            } else {
                (None, DeferredOp::None)
            }
        }
        WM_SETCURSOR => {
            if (lparam.0 & 0xFFFF) as u32 == HTCLIENT {
                unsafe {
                    apply_cursor(state.cursor);
                }
                (Some(LRESULT(1)), DeferredOp::None)
            } else {
                (None, DeferredOp::None)
            }
        }
        WM_KEYUP | WM_SYSKEYUP | WM_KILLFOCUS => {
            state.core.flush_deferred_library_query();
            (None, DeferredOp::None)
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            state.clear_tooltip();
            state.last_syskey_handled = false;
            // Bit 30: the key was already down, so its characters are still not wanted.
            state.ignore_char &= (lparam.0 >> 30) & 1 != 0;
            let vk = wparam.0 as u16;
            if state.core.is_dragging_panel() {
                state.last_syskey_handled = msg == WM_SYSKEYDOWN;
                let op = if vk == 0x1B {
                    state.core.cancel_panel_drag();
                    state.relayout_overview();
                    state.cursor = CursorKind::Default;
                    unsafe {
                        apply_cursor(state.cursor);
                    }
                    DeferredOp::ReleaseMouse
                } else {
                    DeferredOp::None
                };
                (Some(LRESULT(0)), op)
            } else if state.core.is_dragging_images() {
                // Other keys must not change what is being dragged.
                state.last_syskey_handled = msg == WM_SYSKEYDOWN;
                let op = if vk == 0x1B { DeferredOp::ReleaseMouse } else { DeferredOp::None };
                (Some(LRESULT(0)), op)
            } else if state.core.is_marquee_selecting() {
                state.last_syskey_handled = msg == WM_SYSKEYDOWN;
                let op = if vk == 0x1B {
                    state.core.cancel_marquee();
                    unsafe {
                        let _ = KillTimer(Some(hwnd), TIMER_DRAG);
                    }
                    state.invalidate();
                    DeferredOp::ReleaseMouse
                } else {
                    DeferredOp::None
                };
                (Some(LRESULT(0)), op)
            } else if let Some(target_action) = state.settings.capturing_action {
                if vk == 0x1B {
                    state.settings.capturing_action = None;
                    state.invalidate();
                    (Some(LRESULT(0)), DeferredOp::None)
                } else if vk == 0x2E
                    && unsafe {
                        GetKeyState(VK_CONTROL.0 as i32) >= 0
                            && GetKeyState(VK_SHIFT.0 as i32) >= 0
                            && GetKeyState(VK_MENU.0 as i32) >= 0
                    }
                {
                    let toast = state.core.clear_captured_keybind(target_action);
                    state.ignore_char = true;
                    state.show_toast(toast);
                    state.invalidate();
                    (Some(LRESULT(0)), DeferredOp::None)
                } else if let Some(new_chord) = vk_to_keychord(vk) {
                    if msg == WM_SYSKEYDOWN {
                        state.last_syskey_handled = true;
                    }
                    let toast = state.core.apply_keybind_capture(target_action, new_chord);
                    state.ignore_char = true;
                    state.show_toast(toast);
                    state.invalidate();
                    (Some(LRESULT(0)), DeferredOp::None)
                } else {
                    (Some(LRESULT(0)), DeferredOp::None)
                }
            } else if state.settings.open {
                if vk == 0x1B {
                    if state.core.settings_key(&TextKey::Escape) {
                        state.invalidate();
                        (Some(LRESULT(0)), DeferredOp::None)
                    } else {
                        let had_drag = state.settings.drag.is_some();
                        state.core.toggle_settings();
                        state.clear_tooltip();
                        state.invalidate();
                        let op = if had_drag {
                            DeferredOp::ReleaseMouse
                        } else {
                            DeferredOp::None
                        };
                        (Some(LRESULT(0)), op)
                    }
                } else if let Some(chord) = vk_to_keychord(vk)
                    && let Some(
                        action @ (Action::OpenSettings
                        | Action::CloseWindow
                        | Action::ToggleSearch
                        | Action::NextFolder
                        | Action::PrevFolder),
                    ) = state.config.action_for_chord(&chord)
                {
                    if msg == WM_SYSKEYDOWN {
                        state.last_syskey_handled = true;
                    }
                    let op = match action {
                        Action::ToggleSearch => {
                            state.core.focus_settings_search();
                            state.ignore_char = true;
                            state.invalidate();
                            DeferredOp::None
                        }
                        Action::NextFolder | Action::PrevFolder => {
                            state.core.cycle_settings_tab(action == Action::NextFolder);
                            state.ignore_char = true;
                            state.invalidate();
                            DeferredOp::None
                        }
                        _ => state.handle_action(action),
                    };
                    (Some(LRESULT(0)), op)
                } else if msg == WM_SYSKEYDOWN && vk == 0x73 {
                    // Allow Alt+F4 while Settings is open.
                    (None, DeferredOp::None)
                } else if let Some(key) = text_key(vk, hwnd) {
                    if state.core.settings_key(&key) {
                        state.invalidate();
                    }
                    (Some(LRESULT(0)), DeferredOp::None)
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
            } else if state.core.is_popup_open()
                || (state.search_bar.open && state.search_bar.focused)
                || state.core.has_properties_text_focus()
            {
                if let Some(key) = text_key(vk, hwnd) {
                    let op = if state.core.is_popup_open() {
                        let outcome = state.core.popup_key(&key);
                        state.apply_popup_outcome(outcome)
                    } else if state.core.has_properties_text_focus() {
                        let outcome = state.core.properties_text_key(&key);
                        state.apply_popup_outcome(outcome)
                    } else {
                        state.handle_search_key(&key, vk)
                    };
                    (Some(LRESULT(0)), op)
                } else if let Some(chord) = vk_to_keychord(vk)
                    && let Some(action) = state.config.action_for_chord(&chord)
                    && (chord.ctrl || chord.alt || vk >= 0x70)
                    && match action {
                        Action::CloseWindow => true,
                        Action::UndoMetadata => {
                            state.tag_picker.open
                                || state.browse.open
                                || state.core.has_properties_text_focus()
                        }
                        Action::EditTags => state.tag_picker.open,
                        Action::TogglePropertiesPanel => state.core.has_properties_text_focus(),
                        Action::ToggleBrowse => state.browse.open || !state.core.is_popup_open(),
                        Action::ToggleSearch
                        | Action::ToggleFilterMenu
                        | Action::ToggleSortMenu
                        | Action::ClearFilters => !state.core.is_popup_open(),
                        _ => false,
                    }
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
            } else if vk == 0x1B && state.core.escape_opens_grid() {
                (Some(LRESULT(0)), state.open_overview())
            } else if let Some(chord) = vk_to_keychord(vk)
                && let Some(action) = state.config.action_for_chord(&chord)
            {
                if msg == WM_SYSKEYDOWN {
                    state.last_syskey_handled = true;
                }
                state.key_auto_repeat = ((lparam.0 >> 30) & 1) != 0;
                let op = state.handle_action(action);
                state.key_auto_repeat = false;
                state.ignore_char = state.has_text_focus();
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
                let _ = KillTimer(Some(hwnd), TIMER_HIDE_REJECTED);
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
        DeferredOp::StyleTitleBar(look) => style_title_bar(hwnd, look),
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
                match st.core.export_backup_to_path(&path) {
                    Ok(msg) => st.show_toast(msg),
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
                    match st.core.import_backup_from_path(&path) {
                        Ok((rescan, msg)) => {
                            st.rebuild_gallery_filter_and_search();
                            if rescan
                                && let Some(folder) = st.folder_index.folder.clone()
                            {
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
                            st.relayout_overview();
                            st.show_toast(msg);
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
        DeferredOp::ShowMenu { at, right_align, entries } => {
            if let Some(cmd) = show_popup_menu(hwnd, at.x, at.y, right_align, &entries)
                && is_window_alive(cell)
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
        DeferredOp::PickLibraryFolder => {
            let start = cell.borrow().last_transfer_dir.clone();
            let picked = pick_folder_dialog(hwnd, "Add a folder to the library", start.as_deref());
            if let Some(folder) = picked
                && is_window_alive(cell)
            {
                let mut st = cell.borrow_mut();
                let message = st.core.add_library_folder(folder);
                st.show_toast(message);
            }
        }
        DeferredOp::AskFolder(title, start) => {
            if let Some(folder) = pick_folder_dialog(hwnd, title, start.as_deref())
                && is_window_alive(cell)
            {
                let op = {
                    let mut st = cell.borrow_mut();
                    let outcome = st.core.folder_chosen(folder);
                    st.apply_popup_outcome(outcome)
                };
                execute_deferred(hwnd, cell, op);
            }
        }
        DeferredOp::PickFolder(op) => {
            let start = cell.borrow().destination_to_offer(&op);
            let Some(dest) = pick_folder_dialog(hwnd, &op.picker_title(), start.as_deref()) else {
                return;
            };
            if !is_window_alive(cell) {
                return;
            }
            let next_op = {
                let mut st = cell.borrow_mut();
                match st.core.with_destination(op, dest) {
                    Ok(op) => st.start_file_op(op),
                    Err(message) => {
                        st.show_toast(message);
                        DeferredOp::None
                    }
                }
            };
            execute_deferred(hwnd, cell, next_op);
        }
        DeferredOp::RunFileOp(op) => {
            let mut moved = Moves::new();
            let sidecars = op.sidecars();
            let result = run_file_op(hwnd, &op, &sidecars, &mut moved, &mut |done, total| {
                if is_window_alive(cell) {
                    cell.borrow_mut().show_warning(format!("Checking copies… {done} of {total}"));
                }
            });
            if is_window_alive(cell) {
                let (title, closing) = {
                    let mut st = cell.borrow_mut();
                    (st.finish_file_op(&op, result, &moved), st.closing)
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
        DeferredOp::OpenVideo(path) => {
            if let Err(err) = open_with_default_app(hwnd, &path)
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
        DeferredOp::RestoreWindow => unsafe {
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            }
        },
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

unsafe fn apply_cursor(kind: CursorKind) {
    let idc = match kind {
        CursorKind::Default => IDC_ARROW,
        CursorKind::ResizeEw => IDC_SIZEWE,
        CursorKind::Grab | CursorKind::Grabbing => IDC_SIZEALL,
    };
    if let Ok(handle) = unsafe { LoadCursorW(None, idc) } {
        unsafe {
            let _ = SetCursor(Some(handle));
        }
    }
}

/// The editing key `vk` stands for in a text field. Characters arrive as `WM_CHAR` instead.
fn text_key(vk: u16, hwnd: HWND) -> Option<TextKey> {
    let down = |key: u16| unsafe { GetKeyState(i32::from(key)) < 0 };
    let ctrl = down(VK_CONTROL.0);
    let only_ctrl = ctrl && !down(VK_SHIFT.0) && !down(VK_MENU.0);
    Some(match vk {
        0x08 => TextKey::Backspace { word: ctrl },
        0x0D => TextKey::Enter,
        0x1B => TextKey::Escape,
        0x23 => TextKey::End,
        0x24 => TextKey::Home,
        0x25 => TextKey::Left,
        0x26 => TextKey::Up,
        0x27 => TextKey::Right,
        0x28 => TextKey::Down,
        0x2E => TextKey::Delete,
        0x41 if only_ctrl => TextKey::SelectAll,
        0x56 if only_ctrl => TextKey::Insert(read_text_from_clipboard(hwnd)?),
        _ => return None,
    })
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

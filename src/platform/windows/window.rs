use crate::core::canvas::{CanvasCamera, ViewTransform};
use crate::core::config::{Action, AppConfig, KeyChord, TitlebarField};
use crate::core::decode::{decode_file, DecodedImage, ImageMeta};
use crate::platform::windows::renderer::{D2DRenderer, RenderOutcome};
use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE};
use windows::Win32::Graphics::Gdi::{InvalidateRect, ScreenToClient, ValidateRect};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    GetDpiForWindow, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, VK_CONTROL, VK_MENU, VK_RMENU, VK_SHIFT,
};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    DragAcceptFiles, DragFinish, DragQueryFileW, FileOpenDialog, IFileOpenDialog, FOS_FILEMUSTEXIST,
    FOS_FORCEFILESYSTEM, HDROP, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, GetWindowLongPtrW,
    KillTimer, LoadCursorW, PostMessageW, PostQuitMessage, RegisterClassW, SetTimer,
    SetWindowLongPtrW, SetWindowPos, SetWindowTextW, ShowWindow, TranslateMessage, CW_USEDEFAULT,
    GWLP_USERDATA, IDC_ARROW, MSG, SWP_NOACTIVATE, SWP_NOZORDER, SW_SHOW, WM_APP,
    WM_CAPTURECHANGED, WM_DESTROY, WM_DPICHANGED, WM_DROPFILES, WM_ERASEBKGND, WM_KEYDOWN,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCDESTROY, WM_PAINT, WM_SIZE,
    WM_SYSKEYDOWN, WM_TIMER, WNDCLASSW, WS_EX_APPWINDOW, WS_OVERLAPPEDWINDOW,
};
use windows::core::{w, PCWSTR};

const WM_APP_DECODED: u32 = WM_APP + 1;
const TIMER_SETTLE_HQ: usize = 1;
const SETTLE_HQ_DELAY_MS: u32 = 80;
const TITLEBAR_THROTTLE_MS: u64 = 50;

struct DecodeResultMsg {
    path: PathBuf,
    generation: u64,
    result: Result<DecodedImage, String>,
}

/// Zero-bridge-thread handoff for the initial CLI image decoded in parallel with window creation.
pub struct EarlyDecodeHandle {
    pub path: PathBuf,
    state: Arc<Mutex<EarlyDelivery>>,
}

enum EarlyDelivery {
    Pending,
    Finished(Result<DecodedImage, String>),
    Bound {
        hwnd_raw: isize,
        alive: Arc<AtomicBool>,
        generation: u64,
    },
}

/// Spawns Priority-0 decoding on line 1 of `main()` before Win32/COM/config initialization.
pub fn start_early_decode(path: PathBuf) -> EarlyDecodeHandle {
    let state = Arc::new(Mutex::new(EarlyDelivery::Pending));
    let state_bg = Arc::clone(&state);
    let path_bg = path.clone();

    std::thread::spawn(move || {
        let result = decode_file(&path_bg);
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
                post_decode_result(target_raw, &alive_clone, path_bg, gen_id, result);
            }
            _ => {
                *guard = EarlyDelivery::Finished(result);
            }
        }
    });

    EarlyDecodeHandle { path, state }
}

fn post_decode_result(
    hwnd_raw: isize,
    alive: &AtomicBool,
    path: PathBuf,
    generation: u64,
    result: Result<DecodedImage, String>,
) {
    if !alive.load(Ordering::Acquire) {
        return;
    }
    let payload = Box::new(DecodeResultMsg {
        path,
        generation,
        result,
    });
    let ptr = Box::into_raw(payload);
    unsafe {
        let target = HWND(hwnd_raw as *mut std::ffi::c_void);
        if PostMessageW(Some(target), WM_APP_DECODED, WPARAM(0), LPARAM(ptr as isize)).is_err() {
            drop(Box::from_raw(ptr));
        }
    }
}

/// Deferred Win32 side effects executed AFTER dropping `RefCell<WindowState>` borrow
/// so synchronous Win32 re-entrancy (`OpenFileDialog`, `DestroyWindow`, `SetWindowPos`, `SetWindowTextW`)
/// can never alias `&mut WindowState`.
enum DeferredOp {
    None,
    SetTitle(String),
    OpenFileDialog,
    DestroyWindow,
    ApplyDpiRect { rect: RECT, title: Option<String> },
    CaptureMouse,
    ReleaseMouse,
}

struct WindowState {
    hwnd: HWND,
    alive: Arc<AtomicBool>,
    renderer: D2DRenderer,
    config: AppConfig,
    camera: CanvasCamera,
    current_path: Option<PathBuf>,
    current_meta: Option<ImageMeta>,
    user_transforms: HashMap<PathBuf, ViewTransform>,
    decode_generation: u64,
    loading_initial: bool,
    status_hint: Option<String>,
    dragging: bool,
    interactive_motion: bool,
    last_mouse_px: (i32, i32),
    last_titlebar_update: Instant,
    titlebar_dirty: bool,
    dpi: f32,
}

impl WindowState {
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
            self.current_meta.as_ref(),
            self.combined_transform(),
            self.camera.zoom,
        )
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

    fn apply_decoded(&mut self, path: PathBuf, result: Result<DecodedImage, String>) -> String {
        self.loading_initial = false;
        match result {
            Ok(decoded) => {
                let upload_res = self.renderer.upload_image(
                    decoded.meta.texture_width,
                    decoded.meta.texture_height,
                    &decoded.bgra,
                    decoded.meta.has_alpha,
                );
                // `decoded.bgra` drops right here after GPU upload — zero duplicate RAM held!
                match upload_res {
                    Ok(()) => {
                        self.current_path = Some(path);
                        self.current_meta = Some(decoded.meta);
                        self.status_hint = None;
                        if let Some((ew, eh)) = self.effective_texture_size() {
                            let vp = self.renderer.canvas_viewport_px(self.config.toolbar_visible);
                            self.camera.fit_to_viewport(ew, eh, vp);
                        }
                    }
                    Err(err) => {
                        self.renderer.clear_image();
                        self.current_path = Some(path);
                        self.current_meta = None;
                        self.status_hint = Some(format!("GPU upload failed: {err:?}"));
                    }
                }
            }
            Err(err) => {
                self.renderer.clear_image();
                self.current_path = Some(path);
                self.current_meta = None;
                self.status_hint = Some(err);
            }
        }
        self.last_titlebar_update = Instant::now();
        self.titlebar_dirty = false;
        self.format_current_title()
    }

    fn start_open_path(&mut self, path: PathBuf) -> String {
        self.decode_generation = self.decode_generation.wrapping_add(1);
        let generation = self.decode_generation;
        self.current_path = Some(path.clone());
        self.status_hint = Some(format!("Loading {}...", path.display()));
        spawn_decode_job(self.hwnd, Arc::clone(&self.alive), path, generation);
        self.invalidate();
        self.format_current_title()
    }

    fn mutate_user_transform(&mut self, f: impl FnOnce(&mut ViewTransform)) -> Option<String> {
        let path = self.current_path.clone()?;
        let entry = self.user_transforms.entry(path).or_default();
        f(entry);
        if self.camera.fit_mode
            && let Some((ew, eh)) = self.effective_texture_size()
        {
            let vp = self.renderer.canvas_viewport_px(self.config.toolbar_visible);
            self.camera.fit_to_viewport(ew, eh, vp);
        }
        self.invalidate();
        Some(self.format_current_title())
    }

    fn render_now(&mut self) {
        let img_tex_size = self
            .current_meta
            .as_ref()
            .map(|m| (m.texture_width, m.texture_height));
        let has_alpha = self.current_meta.as_ref().is_some_and(|m| m.has_alpha);
        let outcome = self.renderer.render(
            &self.camera,
            self.combined_transform(),
            img_tex_size,
            has_alpha,
            self.config.checkerboard_transparency,
            self.config.toolbar_visible,
            self.interactive_motion,
            self.status_hint.as_deref(),
            self.loading_initial,
        );
        if let Ok(RenderOutcome::DeviceLost) = outcome {
            if self.renderer.recreate_device().is_ok()
                && let Some(path) = self.current_path.clone()
            {
                let _ = self.start_open_path(path);
            }
        }
    }

    fn handle_action(&mut self, action: Action) -> DeferredOp {
        match action {
            Action::ZoomFit => {
                if let Some((ew, eh)) = self.effective_texture_size() {
                    let vp = self.renderer.canvas_viewport_px(self.config.toolbar_visible);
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
            Action::ToggleCheckerboard => {
                self.config.checkerboard_transparency = !self.config.checkerboard_transparency;
                self.invalidate();
                DeferredOp::None
            }
            Action::OpenFile => DeferredOp::OpenFileDialog,
            Action::CloseWindow => DeferredOp::DestroyWindow,
            _ => DeferredOp::None,
        }
    }
}

fn spawn_decode_job(hwnd: HWND, alive: Arc<AtomicBool>, path: PathBuf, generation: u64) {
    let hwnd_raw = hwnd.0 as isize;
    std::thread::spawn(move || {
        let result = decode_file(&path);
        post_decode_result(hwnd_raw, &alive, path, generation, result);
    });
}

fn set_window_title(hwnd: HWND, title: &str) {
    let wide: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let _ = SetWindowTextW(hwnd, PCWSTR(wide.as_ptr()));
    }
}

pub fn run(early_decode: Option<EarlyDecodeHandle>) -> windows::core::Result<()> {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }

    let config = AppConfig::default_config_path()
        .map(|p| AppConfig::load_or_default(&p))
        .unwrap_or_default();

    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class_name = w!("ImgViewMainWindow");
        let wnd_class = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: class_name,
            ..Default::default()
        };
        RegisterClassW(&wnd_class);

        let hwnd = CreateWindowExW(
            WS_EX_APPWINDOW,
            class_name,
            w!("imgview"),
            WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            1280,
            820,
            None,
            None,
            Some(instance.into()),
            None,
        )?;

        let dark_mode: i32 = 1;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark_mode as *const i32 as *const _,
            std::mem::size_of::<i32>() as u32,
        );
        DragAcceptFiles(hwnd, true);

        let dpi = GetDpiForWindow(hwnd).max(96) as f32;
        let renderer = D2DRenderer::new(hwnd, dpi)?;
        let alive = Arc::new(AtomicBool::new(true));

        let initial_path = early_decode.as_ref().map(|h| h.path.clone());
        let mut state = WindowState {
            hwnd,
            alive: Arc::clone(&alive),
            renderer,
            config,
            camera: CanvasCamera::default(),
            current_path: initial_path,
            current_meta: None,
            user_transforms: HashMap::new(),
            decode_generation: 1,
            loading_initial: early_decode.is_some(),
            status_hint: None,
            dragging: false,
            interactive_motion: false,
            last_mouse_px: (0, 0),
            last_titlebar_update: Instant::now(),
            titlebar_dirty: false,
            dpi,
        };

        // Check if the parallel early decode already finished while D3D11 was initializing.
        // If so, upload immediately so the VERY FIRST painted frame displays the image!
        let mut initial_title = state.format_current_title();
        if let Some(early) = early_decode {
            let ready = {
                let mut guard = early.state.lock().unwrap();
                match std::mem::replace(
                    &mut *guard,
                    EarlyDelivery::Bound {
                        hwnd_raw: hwnd.0 as isize,
                        alive: Arc::clone(&alive),
                        generation: state.decode_generation,
                    },
                ) {
                    EarlyDelivery::Finished(res) => Some(res),
                    _ => None,
                }
            };
            if let Some(result) = ready {
                initial_title = state.apply_decoded(early.path, result);
            }
        }

        let cell_ptr = Box::into_raw(Box::new(RefCell::new(state)));
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, cell_ptr as isize);
        set_window_title(hwnd, &initial_title);

        let _ = ShowWindow(hwnd, SW_SHOW);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        // If WM_NCDESTROY didn't already reclaim the state (safety net), clean up now.
        let remaining = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut RefCell<WindowState>;
        if !remaining.is_null() {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            drop(Box::from_raw(remaining));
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
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut RefCell<WindowState>;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let cell = unsafe { &*ptr };

    if msg == WM_NCDESTROY {
        if let Ok(state) = cell.try_borrow() {
            state.alive.store(false, Ordering::Release);
        }
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            drop(Box::from_raw(ptr));
        }
        return LRESULT(0);
    }

    if msg == WM_ERASEBKGND {
        return LRESULT(1);
    }

    // Never panic on nested synchronous Win32 callbacks; fall back cleanly if already borrowed.
    let Ok(mut state) = cell.try_borrow_mut() else {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    };

    let (handled, deferred) = match msg {
        WM_SIZE => {
            let w = (lparam.0 & 0xFFFF) as u32;
            let h = ((lparam.0 >> 16) & 0xFFFF) as u32;
            let mut op = DeferredOp::None;
            if w > 0 && h > 0 {
                let _ = state.renderer.resize(w, h);
                if state.camera.fit_mode
                    && let Some((ew, eh)) = state.effective_texture_size()
                {
                    let vp = state.renderer.canvas_viewport_px(state.config.toolbar_visible);
                    state.camera.fit_to_viewport(ew, eh, vp);
                    op = DeferredOp::SetTitle(state.format_current_title());
                }
                state.render_now();
            }
            (Some(LRESULT(0)), op)
        }
        WM_DPICHANGED => {
            let new_dpi = ((wparam.0 & 0xFFFF) as f32).max(96.0);
            state.dpi = new_dpi;
            state.renderer.set_dpi(new_dpi);
            let suggested = unsafe { *(lparam.0 as *const RECT) };
            let title = if state.camera.fit_mode
                && let Some((ew, eh)) = state.effective_texture_size()
            {
                let vp = state.renderer.canvas_viewport_px(state.config.toolbar_visible);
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
        WM_APP_DECODED => {
            let msg_box = unsafe { Box::from_raw(lparam.0 as *mut DecodeResultMsg) };
            let op = if msg_box.generation == state.decode_generation {
                let title = state.apply_decoded(msg_box.path, msg_box.result);
                state.invalidate();
                DeferredOp::SetTitle(title)
            } else {
                DeferredOp::None
            };
            (Some(LRESULT(0)), op)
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
            } else {
                (None, DeferredOp::None)
            }
        }
        WM_LBUTTONDOWN => {
            state.dragging = true;
            state.interactive_motion = true;
            state.last_mouse_px = signed_point(lparam);
            (Some(LRESULT(0)), DeferredOp::CaptureMouse)
        }
        WM_MOUSEMOVE => {
            if state.dragging {
                let pt = signed_point(lparam);
                let dx_px = pt.0 - state.last_mouse_px.0;
                let dy_px = pt.1 - state.last_mouse_px.1;
                state.last_mouse_px = pt;
                state.camera.pan_by(f64::from(dx_px), f64::from(dy_px));
                state.invalidate();
            }
            (Some(LRESULT(0)), DeferredOp::None)
        }
        WM_LBUTTONUP => {
            if state.dragging {
                state.dragging = false;
                state.schedule_hq_settle();
                (Some(LRESULT(0)), DeferredOp::ReleaseMouse)
            } else {
                (Some(LRESULT(0)), DeferredOp::None)
            }
        }
        WM_CAPTURECHANGED => {
            if state.dragging {
                state.dragging = false;
                state.schedule_hq_settle();
            }
            (Some(LRESULT(0)), DeferredOp::None)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) as i16) as f64 / 120.0;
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
                let factor = 1.15_f64.powf(delta);
                let vp = state.renderer.canvas_viewport_px(state.config.toolbar_visible);
                state.camera.zoom_at_cursor(
                    f64::from(client_pt.x),
                    f64::from(client_pt.y),
                    factor,
                    vp,
                );
                state.schedule_hq_settle();
                if state.last_titlebar_update.elapsed() >= Duration::from_millis(TITLEBAR_THROTTLE_MS)
                {
                    state.last_titlebar_update = Instant::now();
                    state.titlebar_dirty = false;
                    op = DeferredOp::SetTitle(state.format_current_title());
                } else {
                    state.titlebar_dirty = true;
                }
                state.invalidate();
            }
            (Some(LRESULT(0)), op)
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            if let Some(chord) = vk_to_keychord(wparam.0 as u16)
                && let Some(action) = state.config.action_for_chord(&chord)
            {
                let op = state.handle_action(action);
                (Some(LRESULT(0)), op)
            } else {
                (None, DeferredOp::None)
            }
        }
        WM_DROPFILES => {
            let hdrop = HDROP(wparam.0 as *mut std::ffi::c_void);
            let mut op = DeferredOp::None;
            unsafe {
                let len = DragQueryFileW(hdrop, 0, None);
                if len > 0 {
                    let mut buf = vec![0u16; (len + 1) as usize];
                    let copied = DragQueryFileW(hdrop, 0, Some(&mut buf));
                    if copied > 0 {
                        let path = PathBuf::from(OsString::from_wide(&buf[..copied as usize]));
                        let title = state.start_open_path(path);
                        op = DeferredOp::SetTitle(title);
                    }
                }
                DragFinish(hdrop);
            }
            (Some(LRESULT(0)), op)
        }
        WM_DESTROY => {
            state.alive.store(false, Ordering::Release);
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_SETTLE_HQ);
                PostQuitMessage(0);
            }
            (Some(LRESULT(0)), DeferredOp::None)
        }
        _ => (None, DeferredOp::None),
    };

    // CRITICAL: Release mutable borrow BEFORE invoking any re-entrant Win32 API!
    drop(state);

    match deferred {
        DeferredOp::None => {}
        DeferredOp::SetTitle(title) => set_window_title(hwnd, &title),
        DeferredOp::OpenFileDialog => {
            if let Some(path) = open_file_dialog(hwnd) {
                let title = cell.borrow_mut().start_open_path(path);
                set_window_title(hwnd, &title);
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
    }

    match handled {
        Some(res) => res,
        None => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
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
        _ => return None,
    };
    Some(with_modifiers(key))
}

fn with_modifiers(key: &str) -> KeyChord {
    unsafe {
        let ctrl_down = GetKeyState(VK_CONTROL.0 as i32) < 0;
        let alt_down = GetKeyState(VK_MENU.0 as i32) < 0;
        let rmenu_down = GetKeyState(VK_RMENU.0 as i32) < 0;
        // On European keyboards (e.g., German QWERTZ), AltGr synthesizes LCtrl+RAlt.
        let is_altgr = ctrl_down && rmenu_down;
        KeyChord {
            ctrl: ctrl_down && !is_altgr,
            shift: GetKeyState(VK_SHIFT.0 as i32) < 0,
            alt: alt_down && !is_altgr,
            key: key.to_string(),
        }
    }
}

fn open_file_dialog(owner: HWND) -> Option<PathBuf> {
    unsafe {
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let filter = [COMDLG_FILTERSPEC {
            pszName: w!("Images"),
            pszSpec: w!(
                "*.jpg;*.jpeg;*.png;*.webp;*.jxl;*.gif;*.bmp;*.tif;*.tiff;*.ico;*.tga;*.qoi"
            ),
        }];
        let _ = dialog.SetFileTypes(&filter);
        let opts = dialog.GetOptions().ok()?;
        let _ = dialog.SetOptions(opts | FOS_FILEMUSTEXIST | FOS_FORCEFILESYSTEM);
        dialog.Show(Some(owner)).ok()?;
        let item = dialog.GetResult().ok()?;
        let pwstr = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let s = pwstr.to_string().ok();
        CoTaskMemFree(Some(pwstr.0 as *const _));
        s.map(PathBuf::from)
    }
}

pub fn format_titlebar(
    config: &AppConfig,
    path: Option<&Path>,
    meta: Option<&ImageMeta>,
    transform: ViewTransform,
    zoom: f64,
) -> String {
    let mut parts = Vec::new();
    for field in &config.titlebar_fields {
        let val: Option<String> = match field {
            TitlebarField::Filename => path
                .and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy().into_owned()),
            TitlebarField::Index => None, // Wired in Milestone 2 with folder index
            TitlebarField::Zoom => meta.map(|_| format!("{:.2}%", zoom * 100.0)),
            TitlebarField::Dimensions => meta.map(|m| {
                let (w, h) = transform.effective_dimensions(m.natural_width, m.natural_height);
                format!("{}×{}", format_thousands(w), format_thousands(h))
            }),
            TitlebarField::FileSize => meta.map(|m| format_file_size(m.file_size_bytes)),
            TitlebarField::ColorSpace => meta.map(|m| m.color_space.clone()),
            TitlebarField::Date => meta.and_then(|m| m.date_label.clone()),
            TitlebarField::Rating | TitlebarField::Flag => None, // Wired in Milestone 4
            TitlebarField::AppName => Some("imgview".to_string()),
        };
        if let Some(v) = val
            && !v.is_empty()
        {
            parts.push(v);
        }
    }
    if parts.is_empty() {
        "imgview".to_string()
    } else {
        parts.join(&config.titlebar_separator)
    }
}

fn format_thousands(n: u32) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (idx, ch) in s.chars().rev().enumerate() {
        if idx > 0 && idx % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out.chars().rev().collect()
}

fn format_file_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.2} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

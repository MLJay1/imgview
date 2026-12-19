use crate::core::canvas::{CanvasCamera, ViewTransform};
use crate::core::config::{Action, AppConfig, KeyChord, TitlebarField};
use crate::core::decode::{decode_file, DecodedImage};
use crate::platform::windows::renderer::D2DRenderer;
use std::collections::HashMap;
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE};
use windows::Win32::Graphics::Gdi::{InvalidateRect, ScreenToClient};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    GetDpiForWindow, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, VK_CONTROL, VK_MENU, VK_SHIFT,
};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    DragAcceptFiles, DragFinish, DragQueryFileW, FileOpenDialog, IFileOpenDialog, FOS_FILEMUSTEXIST,
    FOS_FORCEFILESYSTEM, HDROP, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, LoadCursorW,
    PostMessageW, PostQuitMessage, RegisterClassW, SetWindowLongPtrW, SetWindowTextW, ShowWindow,
    TranslateMessage, CS_HREDRAW, CS_VREDRAW, CW_USEDEFAULT, GWLP_USERDATA, IDC_ARROW, MSG,
    SW_SHOW, WM_APP, WM_DESTROY, WM_DPICHANGED, WM_DROPFILES, WM_KEYDOWN, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_SIZE, WNDCLASSW, WS_EX_APPWINDOW,
    WS_OVERLAPPEDWINDOW,
};
use windows::core::{w, PCWSTR};

const WM_APP_DECODED: u32 = WM_APP + 1;

struct DecodeResultMsg {
    path: PathBuf,
    generation: u64,
    result: Result<DecodedImage, String>,
}

struct WindowState {
    hwnd: HWND,
    renderer: D2DRenderer,
    config: AppConfig,
    camera: CanvasCamera,
    current_path: Option<PathBuf>,
    current_image: Option<DecodedImage>,
    view_transforms: HashMap<PathBuf, ViewTransform>,
    decode_generation: u64,
    status_hint: Option<String>,
    dragging: bool,
    last_mouse_px: (i32, i32),
    dpi: f32,
}

impl WindowState {
    fn current_transform(&self) -> ViewTransform {
        self.current_path
            .as_ref()
            .and_then(|p| self.view_transforms.get(p).copied())
            .unwrap_or_default()
    }

    fn mutate_transform(&mut self, f: impl FnOnce(&mut ViewTransform)) {
        let Some(path) = self.current_path.clone() else {
            return;
        };
        let entry = self.view_transforms.entry(path).or_default();
        f(entry);
        if self.camera.fit_mode
            && let Some(img) = &self.current_image
        {
            let (ew, eh) = entry.effective_dimensions(img.width, img.height);
            let vp = self.renderer.canvas_viewport(self.config.toolbar_visible);
            self.camera.fit_to_viewport(ew, eh, vp);
        }
        self.update_titlebar();
        self.invalidate();
    }

    fn effective_image_size(&self) -> Option<(u32, u32)> {
        let img = self.current_image.as_ref()?;
        let vt = self.current_transform();
        Some(vt.effective_dimensions(img.width, img.height))
    }

    fn dip_scale(&self) -> f64 {
        96.0 / f64::from(self.dpi.max(1.0))
    }

    fn update_titlebar(&self) {
        let title = format_titlebar(
            &self.config,
            self.current_path.as_deref(),
            self.current_image.as_ref(),
            self.current_transform(),
            self.camera.zoom,
        );
        let wide: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let _ = SetWindowTextW(self.hwnd, PCWSTR(wide.as_ptr()));
        }
    }

    fn invalidate(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    fn start_open_path(&mut self, path: PathBuf) {
        self.decode_generation = self.decode_generation.wrapping_add(1);
        let generation = self.decode_generation;
        self.current_path = Some(path.clone());
        self.status_hint = Some(format!("Loading {}...", path.display()));
        self.update_titlebar();
        self.invalidate();
        spawn_decode_job(self.hwnd, path, generation);
    }

    fn handle_action(&mut self, action: Action) {
        match action {
            Action::ZoomFit => {
                if let Some((ew, eh)) = self.effective_image_size() {
                    let vp = self.renderer.canvas_viewport(self.config.toolbar_visible);
                    self.camera.fit_to_viewport(ew, eh, vp);
                    self.update_titlebar();
                    self.invalidate();
                }
            }
            Action::Zoom100 => {
                self.camera.set_100_percent();
                self.update_titlebar();
                self.invalidate();
            }
            Action::RotateCcw => self.mutate_transform(|t| t.rotate_ccw()),
            Action::RotateCw => self.mutate_transform(|t| t.rotate_cw()),
            Action::FlipHorizontal => self.mutate_transform(|t| t.toggle_flip_h()),
            Action::FlipVertical => self.mutate_transform(|t| t.toggle_flip_v()),
            Action::OpenFile => {
                if let Some(path) = open_file_dialog(self.hwnd) {
                    self.start_open_path(path);
                }
            }
            Action::CloseWindow => unsafe {
                let _ = DestroyWindow(self.hwnd);
            },
            _ => {}
        }
    }
}

fn spawn_decode_job(hwnd: HWND, path: PathBuf, generation: u64) {
    let hwnd_raw = hwnd.0 as isize;
    std::thread::spawn(move || {
        let result = decode_file(&path);
        let payload = Box::new(DecodeResultMsg {
            path,
            generation,
            result,
        });
        let ptr = Box::into_raw(payload);
        unsafe {
            let target = HWND(hwnd_raw as *mut std::ffi::c_void);
            if PostMessageW(Some(target), WM_APP_DECODED, WPARAM(0), LPARAM(ptr as isize)).is_err()
            {
                drop(Box::from_raw(ptr));
            }
        }
    });
}

pub fn run(initial_path: Option<PathBuf>) -> windows::core::Result<()> {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }

    let config = AppConfig::default_config_path()
        .map(|p| AppConfig::load_or_default(&p))
        .unwrap_or_default();

    // Start decoding the initial image immediately on a worker thread before creating the window.
    let early_rx = initial_path.as_ref().map(|path| {
        let (tx, rx) = std::sync::mpsc::channel();
        let path_clone = path.clone();
        std::thread::spawn(move || {
            let res = decode_file(&path_clone);
            let _ = tx.send((path_clone, res));
        });
        rx
    });

    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class_name = w!("ImgViewMainWindow");
        let wnd_class = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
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

        let state = Box::new(WindowState {
            hwnd,
            renderer,
            config,
            camera: CanvasCamera::default(),
            current_path: initial_path,
            current_image: None,
            view_transforms: HashMap::new(),
            decode_generation: 1,
            status_hint: None,
            dragging: false,
            last_mouse_px: (0, 0),
            dpi,
        });

        // Bridge early decode completion straight to HWND message queue once HWND exists.
        if let Some(rx) = early_rx {
            let hwnd_raw = hwnd.0 as isize;
            let generation = state.decode_generation;
            std::thread::spawn(move || {
                if let Ok((path, result)) = rx.recv() {
                    let payload = Box::new(DecodeResultMsg {
                        path,
                        generation,
                        result,
                    });
                    let ptr = Box::into_raw(payload);
                    let target = HWND(hwnd_raw as *mut std::ffi::c_void);
                    if PostMessageW(Some(target), WM_APP_DECODED, WPARAM(0), LPARAM(ptr as isize))
                        .is_err()
                    {
                        drop(Box::from_raw(ptr));
                    }
                }
            });
        }

        state.update_titlebar();
        let state_ptr = Box::into_raw(state);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);

        let _ = ShowWindow(hwnd, SW_SHOW);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        let _ = Box::from_raw(state_ptr);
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
    let ptr = unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(hwnd, GWLP_USERDATA) }
        as *mut WindowState;

    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let state = unsafe { &mut *ptr };

    match msg {
        WM_SIZE => {
            let w = (lparam.0 & 0xFFFF) as u32;
            let h = ((lparam.0 >> 16) & 0xFFFF) as u32;
            if w > 0 && h > 0 {
                let _ = state.renderer.resize(w, h);
                if state.camera.fit_mode
                    && let Some((ew, eh)) = state.effective_image_size()
                {
                    let vp = state.renderer.canvas_viewport(state.config.toolbar_visible);
                    state.camera.fit_to_viewport(ew, eh, vp);
                    state.update_titlebar();
                }
            }
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let new_dpi = (wparam.0 & 0xFFFF) as f32;
            state.dpi = new_dpi.max(96.0);
            state.renderer.set_dpi(state.dpi);
            state.invalidate();
            LRESULT(0)
        }
        WM_APP_DECODED => {
            let msg_box = unsafe { Box::from_raw(lparam.0 as *mut DecodeResultMsg) };
            if msg_box.generation == state.decode_generation {
                match msg_box.result {
                    Ok(decoded) => {
                        state.current_path = Some(msg_box.path);
                        let _ = state.renderer.upload_image(
                            decoded.width,
                            decoded.height,
                            &decoded.bgra_premul,
                        );
                        state.current_image = Some(decoded);
                        state.status_hint = None;
                        if let Some((ew, eh)) = state.effective_image_size() {
                            let vp = state.renderer.canvas_viewport(state.config.toolbar_visible);
                            state.camera.fit_to_viewport(ew, eh, vp);
                        }
                        state.update_titlebar();
                    }
                    Err(err) => {
                        state.current_image = None;
                        state.status_hint = Some(err);
                        state.update_titlebar();
                    }
                }
                state.invalidate();
            }
            LRESULT(0)
        }
        WM_PAINT => {
            let img_raw_size = state.current_image.as_ref().map(|i| (i.width, i.height));
            let _ = state.renderer.render(
                &state.camera,
                state.current_transform(),
                img_raw_size,
                state.config.toolbar_visible,
                state.status_hint.as_deref(),
            );
            unsafe {
                let _ = windows::Win32::Graphics::Gdi::ValidateRect(Some(hwnd), None);
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            state.dragging = true;
            state.last_mouse_px = signed_point(lparam);
            unsafe {
                SetCapture(hwnd);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if state.dragging {
                let pt = signed_point(lparam);
                let dx_px = pt.0 - state.last_mouse_px.0;
                let dy_px = pt.1 - state.last_mouse_px.1;
                state.last_mouse_px = pt;
                let scale = state.dip_scale();
                state
                    .camera
                    .pan_by(f64::from(dx_px) * scale, f64::from(dy_px) * scale);
                state.invalidate();
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if state.dragging {
                state.dragging = false;
                unsafe {
                    let _ = ReleaseCapture();
                }
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) as i16) as f64 / 120.0;
            if delta.abs() > f64::EPSILON {
                let screen_pt = signed_point(lparam);
                let mut client_pt = POINT {
                    x: screen_pt.0,
                    y: screen_pt.1,
                };
                unsafe {
                    let _ = ScreenToClient(hwnd, &mut client_pt);
                }
                let scale = state.dip_scale();
                let cursor_x = f64::from(client_pt.x) * scale;
                let cursor_y = f64::from(client_pt.y) * scale;
                let factor = 1.15_f64.powf(delta);
                let vp = state.renderer.canvas_viewport(state.config.toolbar_visible);
                state.camera.zoom_at_cursor(cursor_x, cursor_y, factor, vp);
                state.update_titlebar();
                state.invalidate();
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if let Some(chord) = vk_to_keychord(wparam.0 as u16)
                && let Some(action) = state.config.action_for_chord(&chord)
            {
                state.handle_action(action);
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_DROPFILES => {
            let hdrop = HDROP(wparam.0 as *mut std::ffi::c_void);
            unsafe {
                let len = DragQueryFileW(hdrop, 0, None);
                if len > 0 {
                    let mut buf = vec![0u16; (len + 1) as usize];
                    let copied = DragQueryFileW(hdrop, 0, Some(&mut buf));
                    if copied > 0 {
                        let path = PathBuf::from(OsString::from_wide(&buf[..copied as usize]));
                        state.start_open_path(path);
                    }
                }
                DragFinish(hdrop);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe {
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn signed_point(lparam: LPARAM) -> (i32, i32) {
    let x = (lparam.0 & 0xFFFF) as i16 as i32;
    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
    (x, y)
}

fn vk_to_keychord(vk: u16) -> Option<KeyChord> {
    let key = match vk {
        0x25 => "Left",
        0x26 => "Up",
        0x27 => "Right",
        0x28 => "Down",
        0x30..=0x39 => {
            let ch = (vk as u8) as char;
            return Some(with_modifiers(&ch.to_string()));
        }
        0x41..=0x5A => {
            let ch = (vk as u8) as char;
            return Some(with_modifiers(&ch.to_string()));
        }
        0xBC => ",",
        0xBD => "-",
        0xBB => "=",
        0x1B => "Escape",
        0x20 => "Space",
        0x0D => "Enter",
        _ => return None,
    };
    Some(with_modifiers(key))
}

fn with_modifiers(key: &str) -> KeyChord {
    unsafe {
        KeyChord {
            ctrl: GetKeyState(VK_CONTROL.0 as i32) < 0,
            shift: GetKeyState(VK_SHIFT.0 as i32) < 0,
            alt: GetKeyState(VK_MENU.0 as i32) < 0,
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
            pszSpec: w!("*.jpg;*.jpeg;*.png;*.webp;*.jxl;*.gif;*.bmp;*.tif;*.tiff;*.ico;*.tga;*.qoi"),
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
    image: Option<&DecodedImage>,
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
            TitlebarField::Zoom => image.map(|_| format!("{:.2}%", zoom * 100.0)),
            TitlebarField::Dimensions => image.map(|img| {
                let (w, h) = transform.effective_dimensions(img.width, img.height);
                format!("{}×{}", format_thousands(w), format_thousands(h))
            }),
            TitlebarField::FileSize => image.map(|img| format_file_size(img.file_size_bytes)),
            TitlebarField::ColorSpace => image.map(|img| img.color_space.clone()),
            TitlebarField::Date => image.and_then(|img| img.date_label.clone()),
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

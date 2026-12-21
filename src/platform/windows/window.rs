use crate::core::cache::{
    CacheKey, DecodeEvent, DecodeScheduler, DecodedRamCache, DEFAULT_RAM_CACHE_BYTES,
};
use crate::core::canvas::{CanvasCamera, ViewTransform, ViewportRect};
use crate::core::config::{Action, AppConfig, KeyChord, TitlebarField};
use crate::core::decode::{decode_file, is_raw_extension, DecodeMode, DecodedImage, ImageMeta};
use crate::core::folder::FolderIndex;
use crate::core::metadata::{
    supports_embedded_metadata, ImageRatingMeta, MetadataEvent, MetadataWorker, WriteOutcome,
    PICK_ACCEPTED, PICK_NONE, PICK_REJECTED,
};
use crate::core::thumbnails::{DecodedThumbnail, ThumbnailScheduler};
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
use crate::platform::windows::renderer::{D2DRenderer, RenderFrameParams, RenderOutcome};
use crate::platform::windows::reveal::reveal_in_file_manager;
use crate::platform::windows::ui::{
    compute_settings_layout, compute_toolbar_layout, hit_test_settings, ordered_titlebar_fields,
    settings_tooltip, titlebar_insert_index, toolbar_tooltip, GalleryState, SettingsHit,
    SettingsState, TitlebarDragState, ToastState, ToolbarIcon, ToolbarLayout, TooltipState,
    GALLERY_HEIGHT_DIP, TOOLBAR_HEIGHT_DIP,
};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE};
use windows::Win32::Graphics::Gdi::{ClientToScreen, InvalidateRect, ScreenToClient, ValidateRect};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    GetDpiForWindow, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, VK_CONTROL, VK_MENU, VK_RMENU, VK_SHIFT,
};
use windows::Win32::UI::Shell::{DragAcceptFiles, DragFinish, DragQueryFileW, HDROP};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, GetWindowLongPtrW,
    IsIconic, KillTimer, LoadCursorW, LoadIconW, PostMessageW, PostQuitMessage, RegisterClassW,
    SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowPos, SetWindowTextW, ShowWindow,
    TranslateMessage, CW_USEDEFAULT, GWLP_USERDATA, IDC_ARROW, MSG, SWP_NOACTIVATE, SWP_NOZORDER,
    SW_RESTORE, SW_SHOW, WM_APP, WM_CAPTURECHANGED, WM_DESTROY, WM_DPICHANGED, WM_DROPFILES,
    WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL,
    WM_NCDESTROY, WM_PAINT, WM_RBUTTONUP, WM_SIZE, WM_SYSKEYDOWN, WM_TIMER, WNDCLASSW,
    WS_EX_APPWINDOW, WS_OVERLAPPEDWINDOW,
};
use windows::core::{w, PCWSTR};

const WM_APP_DECODE_EVENT: u32 = WM_APP + 1;
const WM_APP_FOLDER_SCANNED: u32 = WM_APP + 2;
const WM_APP_FOLDER_DIRTY: u32 = WM_APP + 3;
const WM_APP_THUMB_READY: u32 = WM_APP + 4;
const WM_APP_META_EVENT: u32 = WM_APP + 5;
const WM_APP_OPEN_EXTERNAL: u32 = WM_APP + 6;
const TIMER_SETTLE_HQ: usize = 1;
const TIMER_TOAST_EXPIRE: usize = 2;
const TIMER_TOOLTIP_SHOW: usize = 3;
const SETTLE_HQ_DELAY_MS: u32 = 80;
const TOAST_DURATION_MS: u32 = 2450;
const TOOLTIP_DELAY_MS: u32 = 450;
const TITLEBAR_THROTTLE_MS: u64 = 50;
const PREFETCH_RADIUS: usize = 2;
const MAX_UNDO_PER_IMAGE: usize = 64;

struct FolderScanMsg {
    folder: PathBuf,
    items: Vec<PathBuf>,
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
        hwnd_raw: isize,
        alive: Arc<AtomicBool>,
        generation: u64,
    },
}

/// Spawns Priority-0 decoding on line 1 of `main()` before Win32/COM/D3D11 initialization.
pub fn start_early_decode(path: PathBuf) -> EarlyDecodeHandle {
    let state = Arc::new(Mutex::new(EarlyDelivery::Pending));
    let state_bg = Arc::clone(&state);
    let path_bg = path.clone();

    std::thread::spawn(move || {
        let result = decode_file(&path_bg).map(Arc::new);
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

fn post_thumb_ready(hwnd_raw: isize, alive: &AtomicBool, thumb: DecodedThumbnail) {
    post_boxed(hwnd_raw, alive, WM_APP_THUMB_READY, thumb);
}

fn post_meta_event(hwnd_raw: isize, alive: &AtomicBool, event: MetadataEvent) {
    post_boxed(hwnd_raw, alive, WM_APP_META_EVENT, event);
}

fn post_external_open(hwnd_raw: isize, alive: &AtomicBool, path: Option<PathBuf>) {
    post_boxed(hwnd_raw, alive, WM_APP_OPEN_EXTERNAL, path);
}

fn spawn_folder_scan(hwnd: HWND, alive: Arc<AtomicBool>, folder: PathBuf) {
    let hwnd_raw = hwnd.0 as isize;
    std::thread::spawn(move || {
        let items = scan_folder_natural(&folder);
        post_boxed(
            hwnd_raw,
            &alive,
            WM_APP_FOLDER_SCANNED,
            FolderScanMsg { folder, items },
        );
    });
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
    },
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
    decode_generation: u64,
    loading_initial: bool,
    status_hint: Option<String>,
    hovered_toolbar: Option<ToolbarIcon>,
    gallery_state: GalleryState,
    settings: SettingsState,
    toast: Option<ToastState>,
    pending_tooltip: Option<TooltipState>,
    active_tooltip: Option<TooltipState>,
    dragging: bool,
    interactive_motion: bool,
    last_mouse_px: (i32, i32),
    last_titlebar_update: Instant,
    titlebar_dirty: bool,
    dpi: f32,
}

impl WindowState {
    fn is_gallery_shown(&self) -> bool {
        self.config.gallery_visible && !self.folder_index.items.is_empty()
    }

    fn viewport_px(&self) -> ViewportRect {
        self.renderer
            .canvas_viewport_px(self.config.toolbar_visible, self.is_gallery_shown())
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
        )
    }

    fn save_config(&self) {
        if let Some(path) = AppConfig::default_config_path() {
            let _ = self.config.save_to_path(&path);
        }
    }

    fn show_toast(&mut self, msg: impl Into<String>) {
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
        if !self.is_gallery_shown() {
            return;
        }
        let (client_w_dip, client_h_dip) = self.renderer.client_size_dip();
        let count = self.folder_index.items.len();
        let visible = self
            .gallery_state
            .visible_items(count, client_w_dip, client_h_dip);
        if visible.is_empty() {
            return;
        }
        let first = visible.first().map_or(0, |v| v.index);
        let last = visible.last().map_or(0, |v| v.index);
        let start = first.saturating_sub(12);
        let end = (last + 13).min(count);

        let mut wanted = Vec::with_capacity(end.saturating_sub(start));
        for item in &visible {
            let p = &self.folder_index.items[item.index];
            if !self.renderer.has_thumbnail(p) {
                wanted.push(p.clone());
            }
        }
        for idx in start..end {
            if idx >= first && idx <= last {
                continue;
            }
            let p = &self.folder_index.items[idx];
            if !self.renderer.has_thumbnail(p) {
                wanted.push(p.clone());
            }
        }
        if !wanted.is_empty() {
            self.thumb_scheduler.request_visible(wanted);
        }
    }

    fn sync_gallery_to_active(&mut self) {
        if let Some(active) = self.folder_index.current_index {
            let (client_w_dip, _) = self.renderer.client_size_dip();
            self.gallery_state
                .ensure_visible(active, self.folder_index.items.len(), client_w_dip);
            self.request_visible_thumbnails();
        }
    }

    fn ensure_folder_loaded(&mut self, path: &Path) {
        let Some(parent) = path.parent().map(Path::to_path_buf) else {
            return;
        };
        if self.folder_index.folder.as_ref() == Some(&parent) {
            self.folder_index.set_active_path(path);
            self.sync_gallery_to_active();
            return;
        }
        self.folder_index.folder = Some(parent.clone());
        self.folder_index.items.clear();
        self.folder_index.current_index = None;
        self.gallery_state.scroll_x_dip = 0.0;
        self.gallery_state.hovered_index = None;
        spawn_folder_scan(self.hwnd, Arc::clone(&self.alive), parent.clone());

        let hwnd_raw = self.hwnd.0 as isize;
        let alive_w = Arc::clone(&self.alive);
        self.folder_watcher = FolderWatcher::start(parent, move || {
            if alive_w.load(Ordering::Acquire) {
                unsafe {
                    let target = HWND(hwnd_raw as *mut std::ffi::c_void);
                    let _ = PostMessageW(Some(target), WM_APP_FOLDER_DIRTY, WPARAM(0), LPARAM(0));
                }
            }
        });
    }

    fn schedule_neighbor_prefetch(&mut self) {
        let neighbors = self
            .folder_index
            .prefetch_neighbors(PREFETCH_RADIUS, self.config.gallery_overflow);
        let mut to_decode = Vec::new();
        for (idx, path) in neighbors.into_iter().enumerate() {
            let mode = self.decode_mode_for(&path);
            let key = CacheKey::new(path, mode);
            if idx < 2 && !self.renderer.has_vram_cached(&key) {
                if let Some(decoded) = self.ram_cache.get(&key) {
                    let _ = self.renderer.upload_and_cache(
                        key.clone(),
                        decoded.meta.clone(),
                        &decoded.bgra,
                        false,
                    );
                    continue;
                }
            }
            if !self.renderer.has_vram_cached(&key) && !self.ram_cache.contains(&key) {
                to_decode.push(key);
            }
        }
        if !to_decode.is_empty() {
            self.scheduler
                .schedule_prefetch(to_decode, self.decode_generation);
        }
    }

    fn request_metadata_if_needed(&self, path: &Path) {
        if !self.rating_cache.contains_key(path) {
            self.meta_worker.request_read(path.to_path_buf());
        }
    }

    /// Switches to `path` using the fastest available tier:
    /// 1. **VRAM GPU Cache HIT** (`< 0.5 ms` — zero decode, zero upload!)
    /// 2. **RAM Decoded Cache HIT** (`~3–10 ms` — zero disk/decode, direct GPU upload!)
    /// 3. **Dedicated Priority-0 Worker** (async decode, never blocked behind prefetches!)
    fn open_path(&mut self, path: PathBuf, preserve_camera_for_same_path: bool) -> String {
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

        self.current_path = Some(path.clone());
        self.ensure_folder_loaded(&path);
        self.request_metadata_if_needed(&path);

        // Tier 1: Instant VRAM hit!
        if let Some(meta) = self.renderer.activate_vram_cached(&key) {
            self.loading_initial = false;
            self.demosaicing_current = false;
            self.status_hint = None;
            self.current_meta = Some(meta);
            self.apply_camera_after_switch(prev_effective_w);
            self.schedule_neighbor_prefetch();
            self.invalidate();
            self.last_titlebar_update = Instant::now();
            self.titlebar_dirty = false;
            return self.format_current_title();
        }

        // Tier 2: RAM cache hit -> direct upload to VRAM!
        if let Some(decoded) = self.ram_cache.get(&key) {
            self.demosaicing_current = false;
            let title = self.finish_target_decoded(key, Ok(decoded), prev_effective_w);
            self.schedule_neighbor_prefetch();
            return title;
        }

        // Tier 3: Async Priority-0 decode on dedicated interactive lane
        if preserve_camera_for_same_path && mode == DecodeMode::RawDemosaic {
            self.demosaicing_current = true;
        } else {
            self.demosaicing_current = false;
            self.status_hint = Some(format!(
                "Loading {}...",
                path.file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.display().to_string())
            ));
        }
        self.scheduler.request_target(key, generation);
        self.schedule_neighbor_prefetch();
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
                    Ok(()) => {
                        self.current_path = Some(key.path.clone());
                        self.current_meta = Some(decoded.meta.clone());
                        self.status_hint = None;
                        if decoded.meta.is_raw_demosaiced {
                            let pinned = self.current_cache_key();
                            self.ram_cache.insert(key, decoded, pinned.as_ref());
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
        if event.is_target {
            if event.generation != self.decode_generation {
                return None;
            }
            let same_path_toggle = self.current_path.as_ref() == Some(&event.key.path)
                && self.current_meta.is_some();
            let prev_w = if same_path_toggle {
                self.effective_texture_size().map(|(w, _)| w)
            } else {
                None
            };
            let title = self.finish_target_decoded(event.key, event.result, prev_w);
            self.schedule_neighbor_prefetch();
            Some(title)
        } else {
            if let Ok(decoded) = event.result {
                let immediate_neighbors = self
                    .folder_index
                    .prefetch_neighbors(1, self.config.gallery_overflow);
                let is_immediate = immediate_neighbors.contains(&event.key.path);
                if is_immediate && !self.renderer.has_vram_cached(&event.key) {
                    let _ = self.renderer.upload_and_cache(
                        event.key.clone(),
                        decoded.meta.clone(),
                        &decoded.bgra,
                        false,
                    );
                }
                let pinned = self.current_cache_key();
                self.ram_cache.insert(event.key, decoded, pinned.as_ref());
            }
            None
        }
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
        self.meta_worker.enqueue_write(
            path,
            next,
            self.config.enable_xmp_sidecars,
            self.config.preserve_mtime_on_rate,
        );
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
        self.meta_worker.enqueue_write(
            path,
            prev,
            self.config.enable_xmp_sidecars,
            self.config.preserve_mtime_on_rate,
        );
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
        let params = RenderFrameParams {
            camera: &self.camera,
            transform: self.combined_transform(),
            img_tex_size,
            img_has_alpha: has_alpha,
            config: &self.config,
            toolbar: &toolbar,
            hovered_toolbar: self.hovered_toolbar,
            gallery_items: &self.folder_index.items,
            active_folder_index: self.folder_index.current_index,
            gallery_state: &self.gallery_state,
            settings: &self.settings,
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
            ToolbarIcon::Reveal => self.handle_action(Action::RevealInExplorer),
            ToolbarIcon::OpenFile => DeferredOp::OpenFileDialog,
            ToolbarIcon::Menu => {
                let scale = self.dpi / 96.0;
                let mut pt = POINT {
                    x: ((btn_right_dip - 160.0).max(0.0) * scale).round() as i32,
                    y: (TOOLBAR_HEIGHT_DIP * scale).round() as i32,
                };
                unsafe {
                    let _ = ClientToScreen(self.hwnd, &mut pt);
                }
                DeferredOp::ShowHamburgerMenu {
                    screen_x: pt.x,
                    screen_y: pt.y,
                    config: self.config.clone(),
                    gallery_visible: self.config.gallery_visible,
                    toolbar_visible: self.config.toolbar_visible,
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
                self.schedule_neighbor_prefetch();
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
            SettingsHit::SetFileManager(pref) => {
                self.config.file_manager = pref;
                self.save_config();
                self.invalidate();
                DeferredOp::None
            }
            SettingsHit::PickRustyFilesPath => DeferredOp::PickRustyFiles,
            SettingsHit::RegisterDefaultApp => {
                match register_default_app() {
                    Ok(()) => {
                        open_windows_default_apps_settings();
                        self.show_toast("Registered imgview — opening Windows Default Apps");
                    }
                    Err(e) => self.show_toast(e),
                }
                DeferredOp::None
            }
            SettingsHit::UnregisterDefaultApp => {
                match unregister_default_app() {
                    Ok(()) => self.show_toast("Removed imgview file-association registration"),
                    Err(e) => self.show_toast(e),
                }
                DeferredOp::None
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
            MenuCommand::ToggleToolbar => {
                self.config.toolbar_visible = !self.config.toolbar_visible;
                self.save_config();
                self.refit_if_needed();
                self.invalidate();
                DeferredOp::SetTitle(self.format_current_title())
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
                    let title = self.open_path(next_path, false);
                    return DeferredOp::SetTitle(title);
                }
                DeferredOp::None
            }
            Action::PrevImage => {
                if let Some(prev_path) = self.folder_index.step(-1, self.config.gallery_overflow) {
                    let title = self.open_path(prev_path, false);
                    return DeferredOp::SetTitle(title);
                }
                DeferredOp::None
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
                self.config.gallery_visible = !self.config.gallery_visible;
                self.save_config();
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
                self.settings.open = !self.settings.open;
                self.settings.capturing_action = None;
                self.settings.scroll_y_dip = 0.0;
                self.clear_tooltip();
                self.invalidate();
                DeferredOp::None
            }
            Action::OpenFile => DeferredOp::OpenFileDialog,
            Action::CloseWindow => DeferredOp::DestroyWindow,
            Action::RevealInExplorer => {
                let Some(ref path) = self.current_path else {
                    return DeferredOp::None;
                };
                if let Err(err) = reveal_in_file_manager(
                    path,
                    self.config.file_manager,
                    &self.config.rustyfiles_path,
                ) {
                    self.show_toast(err);
                }
                DeferredOp::None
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
            lpfnWndProc: Some(wnd_proc),
            hInstance: instance.into(),
            hIcon: app_icon,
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

        let hwnd_raw = hwnd.0 as isize;
        let alive_sched = Arc::clone(&alive);
        let scheduler = DecodeScheduler::new(move |event| {
            post_decode_event(hwnd_raw, &alive_sched, event);
        });
        scheduler.set_generation(1);

        let alive_thumb = Arc::clone(&alive);
        let thumb_scheduler = ThumbnailScheduler::new(move |thumb| {
            post_thumb_ready(hwnd_raw, &alive_thumb, thumb);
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

        let initial_path = early_decode.as_ref().map(|h| h.path.clone());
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
            config,
            camera: CanvasCamera::default(),
            current_path: initial_path.clone(),
            current_meta: None,
            rating_cache: HashMap::new(),
            undo_stacks: HashMap::new(),
            user_transforms: HashMap::new(),
            raw_demosaic_toggled: HashSet::new(),
            demosaicing_current: false,
            decode_generation: 1,
            loading_initial: early_decode.is_some(),
            status_hint: None,
            hovered_toolbar: None,
            gallery_state: GalleryState::default(),
            settings: SettingsState::default(),
            toast: None,
            pending_tooltip: None,
            active_tooltip: None,
            dragging: false,
            interactive_motion: false,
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
                match std::mem::replace(
                    &mut *guard,
                    EarlyDelivery::Bound {
                        hwnd_raw,
                        alive: Arc::clone(&alive),
                        generation: state.decode_generation,
                    },
                ) {
                    EarlyDelivery::Finished(res) => Some(res),
                    _ => None,
                }
            };
            if let Some(result) = ready {
                let key = CacheKey::new(early.path, DecodeMode::FastPreview);
                initial_title = state.finish_target_decoded(key, result, None);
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
                let (client_w_dip, _) = state.renderer.client_size_dip();
                let item_count = state.folder_index.items.len();
                state.gallery_state.clamp_scroll(item_count, client_w_dip);
                if state.camera.fit_mode
                    && let Some((ew, eh)) = state.effective_texture_size()
                {
                    let vp = state.viewport_px();
                    state.camera.fit_to_viewport(ew, eh, vp);
                    op = DeferredOp::SetTitle(state.format_current_title());
                }
                state.request_visible_thumbnails();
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
            let thumb = unsafe { Box::from_raw(lparam.0 as *mut DecodedThumbnail) };
            let _ = state.renderer.upload_thumbnail(&thumb);
            if state.is_gallery_shown() {
                state.invalidate();
            }
            (Some(LRESULT(0)), DeferredOp::None)
        }
        WM_APP_META_EVENT => {
            let event = unsafe { *Box::from_raw(lparam.0 as *mut MetadataEvent) };
            let op = match event {
                MetadataEvent::Read { path, meta } => {
                    // Only populate if the user hasn't already optimistically edited this image.
                    state.rating_cache.entry(path.clone()).or_insert(meta);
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
        WM_APP_OPEN_EXTERNAL => {
            let ext_path = unsafe { *Box::from_raw(lparam.0 as *mut Option<PathBuf>) };
            unsafe {
                if IsIconic(hwnd).as_bool() {
                    let _ = ShowWindow(hwnd, SW_RESTORE);
                }
                let _ = SetForegroundWindow(hwnd);
            }
            let op = if let Some(path) = ext_path {
                let title = state.open_path(path, false);
                DeferredOp::SetTitle(title)
            } else {
                DeferredOp::None
            };
            (Some(LRESULT(0)), op)
        }
        WM_APP_FOLDER_SCANNED => {
            let scan = unsafe { Box::from_raw(lparam.0 as *mut FolderScanMsg) };
            let op = if state.folder_index.folder.as_ref() == Some(&scan.folder) {
                let active = state.current_path.clone();
                let was_gallery_shown = state.is_gallery_shown();
                state
                    .folder_index
                    .set_items(scan.folder, scan.items, active.as_deref());
                if let Some(ref p) = active
                    && !p.exists()
                {
                    state.ram_cache.remove_path(p);
                    state.renderer.evict_path(p);
                }
                if was_gallery_shown != state.is_gallery_shown() {
                    state.refit_if_needed();
                }
                state.sync_gallery_to_active();
                state.schedule_neighbor_prefetch();
                state.invalidate();
                DeferredOp::SetTitle(state.format_current_title())
            } else {
                DeferredOp::None
            };
            (Some(LRESULT(0)), op)
        }
        WM_APP_FOLDER_DIRTY => {
            if let Some(folder) = state.folder_index.folder.clone() {
                spawn_folder_scan(state.hwnd, Arc::clone(&state.alive), folder);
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
            } else if state.config.toolbar_visible && y_dip < TOOLBAR_HEIGHT_DIP {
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
                if let Some(idx) = state.gallery_state.hit_test(
                    x_dip,
                    y_dip,
                    state.folder_index.items.len(),
                    client_w_dip,
                    client_h_dip,
                ) && let Some(path) = state.folder_index.items.get(idx).cloned()
                {
                    let title = state.open_path(path, false);
                    (Some(LRESULT(0)), DeferredOp::SetTitle(title))
                } else {
                    (Some(LRESULT(0)), DeferredOp::None)
                }
            } else {
                state.dragging = true;
                state.interactive_motion = true;
                state.last_mouse_px = pt;
                (Some(LRESULT(0)), DeferredOp::CaptureMouse)
            }
        }
        WM_MOUSEMOVE => {
            let pt = signed_point(lparam);
            if state.dragging {
                let dx_px = pt.0 - state.last_mouse_px.0;
                let dy_px = pt.1 - state.last_mouse_px.1;
                state.last_mouse_px = pt;
                state.camera.pan_by(f64::from(dx_px), f64::from(dy_px));
                state.invalidate();
            } else if state.settings.open {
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
            } else {
                let (x_dip, y_dip) = state.px_to_dip(pt.0, pt.1);
                let (client_w_dip, client_h_dip) = state.renderer.client_size_dip();
                let mut changed = false;
                let mut next_tip = None;

                let next_tb = if state.config.toolbar_visible && y_dip < TOOLBAR_HEIGHT_DIP {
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

                state.update_hover_tooltip(next_tip);
                if changed {
                    state.invalidate();
                }
            }
            (Some(LRESULT(0)), DeferredOp::None)
        }
        WM_LBUTTONUP => {
            if let Some(drag) = state.settings.titlebar_drag.take() {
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
            if state.settings.open || state.dragging {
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
                    gallery_visible: state.config.gallery_visible,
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
            (Some(LRESULT(0)), op)
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            state.clear_tooltip();
            let vk = wparam.0 as u16;
            if let Some(target_action) = state.settings.capturing_action {
                if vk == 0x1B {
                    state.settings.capturing_action = None;
                    state.invalidate();
                    (Some(LRESULT(0)), DeferredOp::None)
                } else if let Some(new_chord) = vk_to_keychord(vk) {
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
            } else if state.settings.open && vk == 0x1B {
                state.settings.open = false;
                state.invalidate();
                (Some(LRESULT(0)), DeferredOp::None)
            } else if let Some(chord) = vk_to_keychord(vk)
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
                        let title = state.open_path(path, false);
                        op = DeferredOp::SetTitle(title);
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
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_SETTLE_HQ);
                let _ = KillTimer(Some(hwnd), TIMER_TOAST_EXPIRE);
                let _ = KillTimer(Some(hwnd), TIMER_TOOLTIP_SHOW);
                PostQuitMessage(0);
            }
            (Some(LRESULT(0)), DeferredOp::None)
        }
        _ => (None, DeferredOp::None),
    };

    drop(state);

    execute_deferred(hwnd, cell, deferred);

    match handled {
        Some(res) => res,
        None => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn execute_deferred(hwnd: HWND, cell: &RefCell<WindowState>, deferred: DeferredOp) {
    match deferred {
        DeferredOp::None => {}
        DeferredOp::SetTitle(title) => set_window_title(hwnd, &title),
        DeferredOp::OpenFileDialog => {
            if let Some(path) = open_image_dialog(hwnd) {
                let title = cell.borrow_mut().open_path(path, false);
                set_window_title(hwnd, &title);
            }
        }
        DeferredOp::PickRustyFiles => {
            if let Some(path) = pick_executable_dialog(hwnd) {
                let mut st = cell.borrow_mut();
                st.config.rustyfiles_path = path.to_string_lossy().into_owned();
                st.save_config();
                st.show_toast("Updated RustyFiles executable path");
            }
        }
        DeferredOp::ExportConfig => {
            if let Some(path) = export_config_dialog(hwnd) {
                let mut st = cell.borrow_mut();
                match st.config.save_to_path(&path) {
                    Ok(()) => st.show_toast("Exported settings successfully"),
                    Err(e) => st.show_toast(format!("Export failed: {e}")),
                }
            }
        }
        DeferredOp::ImportConfig => {
            if let Some(path) = import_config_dialog(hwnd) {
                let title = {
                    let mut st = cell.borrow_mut();
                    match AppConfig::import_from_path(&path) {
                        Ok(new_cfg) => {
                            st.config = new_cfg;
                            st.sync_single_instance_server();
                            st.save_config();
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
            if let Some(cmd) = show_canvas_context_menu(hwnd, screen_x, screen_y, &config, &flags) {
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
        } => {
            if let Some(cmd) = show_hamburger_menu(
                hwnd,
                screen_x,
                screen_y,
                &config,
                gallery_visible,
                toolbar_visible,
            ) {
                let next_op = cell.borrow_mut().handle_menu_command(cmd);
                execute_deferred(hwnd, cell, next_op);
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
        let is_altgr = ctrl_down && rmenu_down;
        KeyChord {
            ctrl: ctrl_down && !is_altgr,
            shift: GetKeyState(VK_SHIFT.0 as i32) < 0,
            alt: alt_down && !is_altgr,
            key: key.to_string(),
        }
    }
}

pub fn format_titlebar(
    config: &AppConfig,
    path: Option<&Path>,
    folder_pos: Option<(usize, usize)>,
    meta: Option<&ImageMeta>,
    rating_meta: ImageRatingMeta,
    transform: ViewTransform,
    zoom: f64,
) -> String {
    let mut parts = Vec::new();
    for field in &config.titlebar_fields {
        let val: Option<String> = match field {
            TitlebarField::Filename => path
                .and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy().into_owned()),
            TitlebarField::Index => folder_pos.map(|(i, n)| format!("{i}/{n} file(s)")),
            TitlebarField::Zoom => meta.map(|_| format!("{:.2}%", zoom * 100.0)),
            TitlebarField::Dimensions => meta.map(|m| {
                let (w, h) = transform.effective_dimensions(m.natural_width, m.natural_height);
                format!("{}×{}", format_thousands(w), format_thousands(h))
            }),
            TitlebarField::FileSize => meta.map(|m| format_file_size(m.file_size_bytes)),
            TitlebarField::ColorSpace => meta.map(|m| m.color_space.clone()),
            TitlebarField::Date => meta.and_then(|m| m.date_label.clone()),
            TitlebarField::Rating => rating_meta.format_stars(),
            TitlebarField::Flag => rating_meta.format_flag().map(str::to_string),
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

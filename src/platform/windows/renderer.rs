use crate::core::cache::CacheKey;
use crate::core::canvas::{CanvasCamera, ImageView, ViewTransform, ViewportRect};
use crate::core::compare::{PaneFrame, LABEL_H};
use crate::core::config::{AppConfig, BackgroundView};
use crate::core::decode::{DecodeMode, ImageMeta};
use crate::core::folder::{FolderIndex, GalleryFilter};
use crate::core::histogram::HistogramData;
use crate::core::metadata::{ImageRatingMeta, PICK_ACCEPTED, PICK_REJECTED};
use crate::core::overview::{check_rect, OverviewFrame, OverviewHit, OVERVIEW_BAR_HEIGHT_DIP};
use crate::core::paint::{Ink, Panel, Shape, TextStyle};
use crate::core::theme::{Rgba, Theme, ThemeCache};
use crate::core::thumbnails::DecodedThumbnail;
use crate::core::ui::{
    compute_search_bar_layout_in, empty_canvas_hint, fill_src_rect_for_bounds, fit_rect_inside,
    format_exposure_summary, format_file_size, format_label_and_tags, truncate_middle, DipRect,
    GalleryItemLayout, GalleryState, SearchBarState, ToolbarIcon, ToolbarLayout, TooltipState,
    GALLERY_HEIGHT_DIP, SEARCH_BAR_HEIGHT_DIP, TOOLBAR_HEIGHT_DIP,
};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::{D2DERR_RECREATE_TARGET, HMODULE, HWND, RECT};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_IGNORE, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
    D2D_POINT_2F, D2D_RECT_F, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, D2D1_ANTIALIAS_MODE_ALIASED,
    D2D1_BITMAP_BRUSH_PROPERTIES1, D2D1_BITMAP_OPTIONS_CANNOT_DRAW, D2D1_BITMAP_OPTIONS_CPU_READ,
    D2D1_BITMAP_OPTIONS_NONE, D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES1,
    D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_DRAW_TEXT_OPTIONS_NONE,
    D2D1_ELLIPSE, D2D1_EXTEND_MODE_WRAP, D2D1_FACTORY_TYPE_SINGLE_THREADED,
    D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, D2D1_INTERPOLATION_MODE_LINEAR,
    D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR, D2D1_MAP_OPTIONS_READ, D2D1_ROUNDED_RECT,
    ID2D1Bitmap1, ID2D1BitmapBrush1, ID2D1Device, ID2D1DeviceContext, ID2D1Factory1,
    ID2D1SolidColorBrush,
};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_11_0,
    D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, D3D11_BIND_SHADER_RESOURCE, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_SDK_VERSION, D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE2D_DESC, D3D11_USAGE_IMMUTABLE,
    ID3D11Device,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, DWRITE_FACTORY_TYPE_SHARED,
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_NORMAL,
    DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_MEASURING_MODE_NATURAL,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_WORD_WRAPPING_NO_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGIDevice, IDXGIDevice3, IDXGIFactory2, IDXGISurface, IDXGISwapChain1,
    DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET, DXGI_MWA_NO_ALT_ENTER, DXGI_PRESENT,
    DXGI_SCALING_NONE, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG,
    DXGI_SWAP_EFFECT_FLIP_DISCARD, DXGI_USAGE_RENDER_TARGET_OUTPUT,
};
use windows::Win32::Foundation::E_INVALIDARG;
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::UI::WindowsAndMessaging::GetClientRect;
use windows::core::{w, Error, Interface, Result};
use windows_numerics::Matrix3x2;

const MAX_VRAM_CACHE_BYTES: usize = 400 * 1024 * 1024;
const MAX_VRAM_TEXTURES: usize = 16;
const MAX_VRAM_THUMBNAILS: usize = 1024;
/// Several screens full even with the largest cards on a 4K monitor.
const MAX_OVERVIEW_THUMB_BYTES: usize = 192 * 1024 * 1024;
const GPU_TRIM_EVICTION_THRESHOLD_BYTES: usize = 64 * 1024 * 1024;

struct CachedGpuEntry {
    bitmap: ID2D1Bitmap1,
    meta: ImageMeta,
    vram_bytes: usize,
}

struct CachedThumbEntry {
    bitmap: ID2D1Bitmap1,
    width: u32,
    height: u32,
    has_alpha: bool,
    last_used: std::cell::Cell<u64>,
}

/// Sharper thumbnail for the folder overview, kept apart from the strip's so that opening the
/// overview never evicts anything normal viewing relies on.
struct OverviewThumb {
    entry: CachedThumbEntry,
    /// Size it was decoded for; the image itself may be smaller.
    dim: u32,
    bytes: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CardHighlight {
    None,
    Accent,
    Cursor,
}

struct DevSlot(Option<DeviceResources>);

impl std::ops::Deref for DevSlot {
    type Target = DeviceResources;
    fn deref(&self) -> &Self::Target {
        self.0.as_ref().expect("D2D device resources initialized")
    }
}

impl std::ops::DerefMut for DevSlot {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.0.as_mut().expect("D2D device resources initialized")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderOutcome {
    Ok,
    DeviceLost,
}

struct LazyTextResources {
    factory: IDWriteFactory,
    empty_format: IDWriteTextFormat,
    small_center: IDWriteTextFormat,
    ui_left: IDWriteTextFormat,
    ui_bold_left: IDWriteTextFormat,
    ui_center: IDWriteTextFormat,
    small_left: IDWriteTextFormat,
}

/// All but the last five are recoloured by `set_theme`.
struct Brushes {
    bar_brush: ID2D1SolidColorBrush,
    border_brush: ID2D1SolidColorBrush,
    text_brush: ID2D1SolidColorBrush,
    text_muted_brush: ID2D1SolidColorBrush,
    icon_brush: ID2D1SolidColorBrush,
    icon_dim_brush: ID2D1SolidColorBrush,
    hover_brush: ID2D1SolidColorBrush,
    accent_fill_brush: ID2D1SolidColorBrush,
    accent_border_brush: ID2D1SolidColorBrush,
    modal_backdrop_brush: ID2D1SolidColorBrush,
    modal_card_brush: ID2D1SolidColorBrush,
    pill_bg_brush: ID2D1SolidColorBrush,
    toast_bg_brush: ID2D1SolidColorBrush,
    badge_bg_brush: ID2D1SolidColorBrush,
    pick_green_brush: ID2D1SolidColorBrush,
    reject_red_brush: ID2D1SolidColorBrush,
    star_gold_brush: ID2D1SolidColorBrush,
    /// Recoloured for every use; for the few colours that aren't part of the theme.
    any_brush: ID2D1SolidColorBrush,
    hist_r_brush: ID2D1SolidColorBrush,
    hist_g_brush: ID2D1SolidColorBrush,
    hist_b_brush: ID2D1SolidColorBrush,
    hist_luma_brush: ID2D1SolidColorBrush,
}

impl Brushes {
    unsafe fn new(ctx: &ID2D1DeviceContext) -> Result<Self> {
        let colored = |r, g, b, a| unsafe { ctx.CreateSolidColorBrush(&rgba(r, g, b, a), None) };
        let brush = || colored(1.0, 1.0, 1.0, 1.0);
        Ok(Self {
            bar_brush: brush()?,
            border_brush: brush()?,
            text_brush: brush()?,
            text_muted_brush: brush()?,
            icon_brush: brush()?,
            icon_dim_brush: brush()?,
            hover_brush: brush()?,
            accent_fill_brush: brush()?,
            accent_border_brush: brush()?,
            modal_backdrop_brush: brush()?,
            modal_card_brush: brush()?,
            pill_bg_brush: brush()?,
            toast_bg_brush: brush()?,
            badge_bg_brush: brush()?,
            pick_green_brush: brush()?,
            reject_red_brush: brush()?,
            star_gold_brush: brush()?,
            any_brush: brush()?,
            hist_r_brush: colored(0.95, 0.34, 0.34, 0.85)?,
            hist_g_brush: colored(0.32, 0.85, 0.44, 0.85)?,
            hist_b_brush: colored(0.34, 0.62, 0.98, 0.85)?,
            hist_luma_brush: colored(0.92, 0.93, 0.96, 0.68)?,
        })
    }

    fn set_theme(&self, t: &Theme) {
        for (brush, [r, g, b, a]) in [
            (&self.bar_brush, t.bar),
            (&self.border_brush, t.border),
            (&self.text_brush, t.text),
            (&self.text_muted_brush, t.muted),
            (&self.icon_brush, t.icon),
            (&self.icon_dim_brush, t.dim),
            (&self.hover_brush, t.hover),
            (&self.accent_fill_brush, t.accent_fill),
            (&self.accent_border_brush, t.accent_border),
            (&self.modal_backdrop_brush, t.backdrop),
            (&self.modal_card_brush, t.card),
            (&self.pill_bg_brush, t.pill),
            (&self.toast_bg_brush, t.toast),
            (&self.badge_bg_brush, t.badge),
            (&self.pick_green_brush, t.green),
            (&self.reject_red_brush, t.red),
            (&self.star_gold_brush, t.gold),
        ] {
            unsafe { brush.SetColor(&rgba(r, g, b, a)) };
        }
    }
}

struct DeviceResources {
    d3d_device: ID3D11Device,
    dxgi_device3: Option<IDXGIDevice3>,
    _d2d_factory: ID2D1Factory1,
    d2d_device: ID2D1Device,
    d2d_context: ID2D1DeviceContext,
    swap_chain: Option<IDXGISwapChain1>,
    /// Allocated back buffer size; larger than the window while it is being resized.
    buffer_px: (u32, u32),
    target_bitmap: Option<ID2D1Bitmap1>,
    brushes: Brushes,
    checker_brush: Option<ID2D1BitmapBrush1>,
}

pub struct RenderFrameParams<'a> {
    pub camera: &'a CanvasCamera,
    pub transform: ViewTransform,
    pub img_tex_size: Option<(u32, u32)>,
    pub img_has_alpha: bool,
    pub view: BackgroundView,
    pub config: &'a AppConfig,
    pub show_toolbar: bool,
    pub show_gallery: bool,
    pub toolbar: &'a ToolbarLayout,
    pub hovered_toolbar: Option<ToolbarIcon>,
    pub gallery_items: &'a [PathBuf],
    pub gallery_total_count: usize,
    pub index: &'a FolderIndex,
    pub gallery_filter: &'a GalleryFilter,
    pub panels: &'a [Panel],
    pub search_bar: &'a SearchBarState,
    pub active_folder_index: Option<usize>,
    pub ratings: &'a HashMap<PathBuf, ImageRatingMeta>,
    pub gallery_state: &'a GalleryState,
    pub info_hud_visible: bool,
    pub current_path: Option<&'a Path>,
    pub current_meta: Option<&'a ImageMeta>,
    pub anim_frame_info: Option<(usize, usize)>,
    pub histogram: Option<&'a HistogramData>,
    pub tooltip: Option<&'a TooltipState>,
    pub interactive_motion: bool,
    pub status_hint: Option<&'a str>,
    pub suppress_empty_prompt: bool,
    /// Set while the folder overview covers the canvas and gallery strip.
    pub overview: Option<OverviewFrame<'a>>,
    /// Set while the light table covers everything.
    pub compared: Option<&'a [PaneFrame<'a>]>,
}

pub struct D2DRenderer {
    hwnd: HWND,
    dev: DevSlot,
    current_key: Option<CacheKey>,
    current_image: Option<ID2D1Bitmap1>,
    vram_cache: HashMap<CacheKey, CachedGpuEntry>,
    vram_lru: VecDeque<CacheKey>,
    vram_bytes: usize,
    evicted_bytes_since_trim: usize,
    thumb_cache: HashMap<PathBuf, CachedThumbEntry>,
    thumb_use_tick: std::cell::Cell<u64>,
    overview_thumbs: HashMap<PathBuf, OverviewThumb>,
    /// The images on the light table.
    compared_images: HashMap<PathBuf, ID2D1Bitmap1>,
    overview_thumb_bytes: usize,
    text_res: Option<LazyTextResources>,
    themes: ThemeCache,
    theme: Theme,
    width_px: u32,
    height_px: u32,
    dpi: f32,
}

pub(crate) fn is_device_lost_error(err: &Error) -> bool {
    let code = err.code();
    code == D2DERR_RECREATE_TARGET
        || code == DXGI_ERROR_DEVICE_REMOVED
        || code == DXGI_ERROR_DEVICE_RESET
}

/// Back buffer size to allocate for a window of `size`, or `None` to keep the current buffers.
/// While `live` resizing, buffers only ever grow, straight to the monitor size, because every
/// reallocation waits for the GPU. Otherwise they match the window exactly.
fn plan_back_buffer(
    current: (u32, u32),
    size: (u32, u32),
    live: bool,
    monitor: impl FnOnce() -> (u32, u32),
) -> Option<(u32, u32)> {
    if !live {
        return (current != size).then_some(size);
    }
    if size.0 <= current.0 && size.1 <= current.1 {
        return None;
    }
    let monitor = monitor();
    Some((
        size.0.max(current.0).max(monitor.0),
        size.1.max(current.1).max(monitor.1),
    ))
}

fn monitor_size_px(hwnd: HWND) -> (u32, u32) {
    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    unsafe {
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        if !GetMonitorInfoW(monitor, &mut mi).as_bool() {
            return (0, 0);
        }
    }
    let r = mi.rcMonitor;
    (
        (r.right - r.left).max(0) as u32,
        (r.bottom - r.top).max(0) as u32,
    )
}

fn rgba(r: f32, g: f32, b: f32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r, g, b, a }
}

fn to_d2d_rect(r: DipRect) -> D2D_RECT_F {
    D2D_RECT_F {
        left: r.left,
        top: r.top,
        right: r.right,
        bottom: r.bottom,
    }
}

fn to_rounded(r: DipRect, radius: f32) -> D2D1_ROUNDED_RECT {
    D2D1_ROUNDED_RECT {
        rect: to_d2d_rect(r),
        radiusX: radius,
        radiusY: radius,
    }
}

unsafe fn create_d3d11_device() -> Result<ID3D11Device> {
    let feature_levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
    let mut d3d_device_opt = None;
    let res = unsafe {
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&feature_levels),
            D3D11_SDK_VERSION,
            Some(&mut d3d_device_opt),
            None,
            None,
        )
    };
    if res.is_err() {
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_WARP,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&feature_levels),
                D3D11_SDK_VERSION,
                Some(&mut d3d_device_opt),
                None,
                None,
            )?;
        }
    }
    Ok(d3d_device_opt.expect("D3D11 device created"))
}

unsafe fn upload_bgra_to_d2d_bitmap(
    d3d_device: &ID3D11Device,
    d2d_context: &ID2D1DeviceContext,
    width: u32,
    height: u32,
    bgra: &[u8],
    has_alpha: bool,
) -> Result<ID2D1Bitmap1> {
    let Some(row_bytes) = width.checked_mul(4) else {
        return Err(Error::from(E_INVALIDARG));
    };
    let Some(total_bytes) = (row_bytes as usize).checked_mul(height as usize) else {
        return Err(Error::from(E_INVALIDARG));
    };
    if width == 0 || height == 0 || bgra.len() < total_bytes {
        return Err(Error::from(E_INVALIDARG));
    }
    let alpha_mode = if has_alpha {
        D2D1_ALPHA_MODE_PREMULTIPLIED
    } else {
        D2D1_ALPHA_MODE_IGNORE
    };
    let props = D2D1_BITMAP_PROPERTIES1 {
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: alpha_mode,
        },
        dpiX: 96.0,
        dpiY: 96.0,
        bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
        colorContext: std::mem::ManuallyDrop::new(None),
    };

    unsafe {
        // Fast single-call upload directly into a GPU-optimal default texture (no WDDM CPU shadow copy!).
        if let Ok(bmp) = d2d_context.CreateBitmap(
            D2D_SIZE_U { width, height },
            Some(bgra.as_ptr() as *const std::ffi::c_void),
            row_bytes,
            &props,
        ) {
            return Ok(bmp);
        }

        // Fallback: D3D11_USAGE_IMMUTABLE texture initialized in one shot via pInitialData.
        let imm_desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_IMMUTABLE,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let init_data = D3D11_SUBRESOURCE_DATA {
            pSysMem: bgra.as_ptr() as *const std::ffi::c_void,
            SysMemPitch: row_bytes,
            SysMemSlicePitch: 0,
        };
        let mut tex_opt = None;
        d3d_device.CreateTexture2D(&imm_desc, Some(&init_data), Some(&mut tex_opt))?;
        let tex = tex_opt.expect("D3D11 immutable texture created");
        let surface: IDXGISurface = tex.cast()?;
        d2d_context.CreateBitmapFromDxgiSurface(&surface, Some(&props))
    }
}

impl DeviceResources {
    unsafe fn new(hwnd: HWND, width_px: u32, height_px: u32, dpi: f32) -> Result<Self> {
        unsafe {
            let d3d_device = create_d3d11_device()?;
            let dxgi_device: IDXGIDevice = d3d_device.cast()?;
            let dxgi_device3: Option<IDXGIDevice3> = dxgi_device.cast().ok();
            let adapter = dxgi_device.GetAdapter()?;
            let dxgi_factory: IDXGIFactory2 = adapter.GetParent()?;

            let swap_desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: width_px,
                Height: height_px,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                Stereo: false.into(),
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 3,
                Scaling: DXGI_SCALING_NONE,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                AlphaMode: DXGI_ALPHA_MODE_IGNORE,
                Flags: 0,
            };

            let swap_chain =
                dxgi_factory.CreateSwapChainForHwnd(&d3d_device, hwnd, &swap_desc, None, None)?;
            // Prevent DXGI from hijacking Alt+Enter into unmanaged exclusive fullscreen.
            let _ = dxgi_factory.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER);

            let d2d_factory: ID2D1Factory1 =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let d2d_device = d2d_factory.CreateDevice(&dxgi_device)?;
            let d2d_context = d2d_device.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
            d2d_context.SetDpi(dpi, dpi);

            let brushes = Brushes::new(&d2d_context)?;

            let mut res = Self {
                d3d_device,
                dxgi_device3,
                _d2d_factory: d2d_factory,
                d2d_device,
                d2d_context,
                swap_chain: Some(swap_chain),
                buffer_px: (width_px, height_px),
                target_bitmap: None,
                brushes,
                checker_brush: None,
            };
            res.bind_backbuffer(dpi)?;
            Ok(res)
        }
    }

    unsafe fn bind_backbuffer(&mut self, dpi: f32) -> Result<()> {
        unsafe {
            let Some(ref sc) = self.swap_chain else {
                return Ok(());
            };
            let back_buffer: IDXGISurface = sc.GetBuffer(0)?;
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: dpi,
                dpiY: dpi,
                bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                colorContext: std::mem::ManuallyDrop::new(None),
            };
            let target = self
                .d2d_context
                .CreateBitmapFromDxgiSurface(&back_buffer, Some(&props))?;
            self.d2d_context.SetTarget(&target);
            self.target_bitmap = Some(target);
        }
        Ok(())
    }

    unsafe fn ensure_checker_brush(&mut self) -> Result<&ID2D1BitmapBrush1> {
        if self.checker_brush.is_none() {
            const TILE: u32 = 16;
            let mut pixels = Vec::with_capacity((TILE * TILE * 4) as usize);
            for y in 0..TILE {
                for x in 0..TILE {
                    let light = ((x / 8) + (y / 8)) % 2 == 0;
                    if light {
                        pixels.extend_from_slice(&[0x40, 0x38, 0x38, 0xFF]);
                    } else {
                        pixels.extend_from_slice(&[0x30, 0x2A, 0x2A, 0xFF]);
                    }
                }
            }
            let bmp = unsafe {
                upload_bgra_to_d2d_bitmap(
                    &self.d3d_device,
                    &self.d2d_context,
                    TILE,
                    TILE,
                    &pixels,
                    false,
                )?
            };
            let brush_props = D2D1_BITMAP_BRUSH_PROPERTIES1 {
                extendModeX: D2D1_EXTEND_MODE_WRAP,
                extendModeY: D2D1_EXTEND_MODE_WRAP,
                interpolationMode: D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
            };
            let brush = unsafe {
                self.d2d_context
                    .CreateBitmapBrush(&bmp, Some(&brush_props), None)?
            };
            self.checker_brush = Some(brush);
        }
        Ok(self.checker_brush.as_ref().unwrap())
    }
}

impl D2DRenderer {
    pub fn new(hwnd: HWND, dpi: f32, config: &AppConfig, initial_view: BackgroundView) -> Result<Self> {
        unsafe {
            let mut rect = RECT::default();
            let _ = GetClientRect(hwnd, &mut rect);
            let width_px = (rect.right - rect.left).max(1) as u32;
            let height_px = (rect.bottom - rect.top).max(1) as u32;
            let dev = DeviceResources::new(hwnd, width_px, height_px, dpi)?;
            Ok(Self {
                hwnd,
                dev: DevSlot(Some(dev)),
                current_key: None,
                current_image: None,
                vram_cache: HashMap::new(),
                vram_lru: VecDeque::new(),
                vram_bytes: 0,
                evicted_bytes_since_trim: 0,
                thumb_cache: HashMap::new(),
                thumb_use_tick: std::cell::Cell::new(0),
                overview_thumbs: HashMap::new(),
                compared_images: HashMap::new(),
                overview_thumb_bytes: 0,
                text_res: None,
                themes: ThemeCache::default(),
                theme: Theme::new(config, initial_view),
                width_px,
                height_px,
                dpi,
            })
        }
    }

    pub fn recreate_device(&mut self) -> Result<()> {
        self.current_key = None;
        self.current_image = None;
        self.vram_cache.clear();
        self.vram_lru.clear();
        self.vram_bytes = 0;
        self.evicted_bytes_since_trim = 0;
        self.thumb_cache.clear();
        self.overview_thumbs.clear();
        self.overview_thumb_bytes = 0;
        self.compared_images.clear();
        // Drop the old flip-model IDXGISwapChain1 and D3D/D2D devices BEFORE recreating on `self.hwnd`!
        self.dev.0 = None;
        self.themes = ThemeCache::default();
        unsafe {
            self.dev.0 = Some(DeviceResources::new(
                self.hwnd,
                self.width_px,
                self.height_px,
                self.dpi,
            )?);
        }
        Ok(())
    }

    /// Fails with a device-lost error while a lost device has not been recreated yet.
    fn ensure_device(&self) -> Result<()> {
        if self.dev.0.is_some() {
            Ok(())
        } else {
            Err(Error::from(DXGI_ERROR_DEVICE_REMOVED))
        }
    }

    /// The colours of the last frame.
    pub fn theme(&self) -> &Theme {
        &self.theme
    }

    pub fn clear_thumbnails(&mut self) {
        self.thumb_cache.clear();
    }

    pub fn set_dpi(&mut self, dpi: f32) {
        self.dpi = dpi.max(96.0);
        if self.ensure_device().is_err() {
            return;
        }
        unsafe {
            self.dev.d2d_context.SetDpi(self.dpi, self.dpi);
        }
    }

    /// Adapts the surface to a new window size. During a `live` resize the buffers may be larger
    /// than the window instead of being reallocated for every step: `DXGI_SCALING_NONE` shows them
    /// unscaled from the top left and clips the rest. (`SetSourceSize` would stretch the picture.)
    /// Call again with `live` off afterwards to release the excess.
    pub fn resize(&mut self, width_px: u32, height_px: u32, live: bool) -> Result<()> {
        let w = width_px.max(1);
        let h = height_px.max(1);
        let same_size = w == self.width_px && h == self.height_px;
        if same_size && (live || !self.has_spare_buffer()) {
            return Ok(());
        }
        self.width_px = w;
        self.height_px = h;
        self.ensure_device()?;
        let hwnd = self.hwnd;
        if let Some((bw, bh)) =
            plan_back_buffer(self.dev.buffer_px, (w, h), live, || monitor_size_px(hwnd))
        {
            unsafe { self.reallocate_buffers(bw, bh)? };
        }
        Ok(())
    }

    unsafe fn reallocate_buffers(&mut self, w: u32, h: u32) -> Result<()> {
        unsafe {
            self.dev.d2d_context.SetTarget(None);
            self.dev.target_bitmap = None;
            if let Some(ref sc) = self.dev.swap_chain {
                sc.ResizeBuffers(
                    0,
                    w,
                    h,
                    DXGI_FORMAT_B8G8R8A8_UNORM,
                    DXGI_SWAP_CHAIN_FLAG(0),
                )?;
            }
            self.dev.buffer_px = (w, h);
            self.dev.bind_backbuffer(self.dpi)
        }
    }

    /// Whether a live resize left buffers larger than the window.
    pub fn has_spare_buffer(&self) -> bool {
        self.dev
            .0
            .as_ref()
            .is_some_and(|d| d.buffer_px != (self.width_px, self.height_px))
    }

    #[inline]
    pub fn client_size_px(&self) -> (u32, u32) {
        (self.width_px, self.height_px)
    }

    #[inline]
    pub fn client_size_dip(&self) -> (f32, f32) {
        let scale = 96.0 / self.dpi.max(1.0);
        (self.width_px as f32 * scale, self.height_px as f32 * scale)
    }

    #[inline]
    pub fn toolbar_height_px(&self, toolbar_visible: bool) -> f32 {
        if toolbar_visible {
            (TOOLBAR_HEIGHT_DIP * (self.dpi / 96.0)).round()
        } else {
            0.0
        }
    }

    #[inline]
    pub fn gallery_height_px(&self, gallery_visible: bool) -> f32 {
        if gallery_visible {
            (GALLERY_HEIGHT_DIP * (self.dpi / 96.0)).round()
        } else {
            0.0
        }
    }

    /// Canvas viewport in **physical screen pixels** between top toolbar and bottom gallery strip.
    pub fn canvas_viewport_px(&self, toolbar_visible: bool, gallery_visible: bool) -> ViewportRect {
        let top = self.toolbar_height_px(toolbar_visible);
        let bottom = self.gallery_height_px(gallery_visible);
        ViewportRect {
            x: 0.0,
            y: top,
            width: (self.width_px as f32).max(1.0),
            height: (self.height_px as f32 - top - bottom).max(1.0),
        }
    }

    pub fn clear_image(&mut self) {
        self.current_key = None;
        self.current_image = None;
    }

    /// Releases D2D's internal freed-surface cache and asks DXGI/WDDM to trim deferred GPU
    /// memory backing evicted textures (reclaims 125–250+ MB after scrubbing large CR3s).
    pub fn trim_gpu_memory(&mut self) {
        if self.ensure_device().is_err() {
            return;
        }
        unsafe {
            self.dev.d2d_device.ClearResources(0);
            let _ = self.dev.d2d_context.Flush(None, None);
            if let Some(ref dxgi3) = self.dev.dxgi_device3 {
                dxgi3.Trim();
            }
        }
        self.evicted_bytes_since_trim = 0;
    }

    pub fn needs_gpu_trim(&self) -> bool {
        self.evicted_bytes_since_trim > 0
    }

    /// Releases all non-active prefetched neighbor GPU textures when the window is minimized.
    pub fn trim_for_minimize(&mut self) {
        if let Some(ref cur) = self.current_key {
            self.vram_cache.retain(|k, _| k == cur);
            self.vram_lru.retain(|k| k == cur);
            self.vram_bytes = self.vram_cache.values().map(|e| e.vram_bytes).sum();
        } else {
            self.vram_cache.clear();
            self.vram_lru.clear();
            self.vram_bytes = 0;
        }
        self.clear_overview_thumbnails();
        self.compared_images.clear();
        self.trim_gpu_memory();
    }

    /// Uploads a transient animation frame directly to `current_image` without disturbing VRAM cache.
    /// Reuses an existing unshared bitmap via `CopyFromMemory` when size and alpha mode match.
    pub fn upload_ephemeral_frame(
        &mut self,
        width: u32,
        height: u32,
        bgra: &[u8],
        has_alpha: bool,
    ) -> Result<()> {
        self.ensure_device()?;
        let Some(row_bytes) = width.checked_mul(4) else {
            return Err(Error::from(E_INVALIDARG));
        };
        let Some(total_bytes) = (row_bytes as usize).checked_mul(height as usize) else {
            return Err(Error::from(E_INVALIDARG));
        };
        if width == 0 || height == 0 || bgra.len() < total_bytes {
            return Err(Error::from(E_INVALIDARG));
        }

        let want_alpha = if has_alpha {
            D2D1_ALPHA_MODE_PREMULTIPLIED
        } else {
            D2D1_ALPHA_MODE_IGNORE
        };
        // Only update in place if `current_image` is already detached from `vram_cache` (`current_key.is_none()`).
        if self.current_key.is_none()
            && let Some(ref bmp) = self.current_image
        {
            let size = unsafe { bmp.GetPixelSize() };
            let fmt = unsafe { bmp.GetPixelFormat() };
            if size.width == width
                && size.height == height
                && fmt.alphaMode == want_alpha
                && unsafe {
                    bmp.CopyFromMemory(None, bgra.as_ptr() as *const std::ffi::c_void, row_bytes)
                }
                .is_ok()
            {
                return Ok(());
            }
        }

        let bmp = unsafe {
            upload_bgra_to_d2d_bitmap(
                &self.dev.d3d_device,
                &self.dev.d2d_context,
                width,
                height,
                bgra,
                has_alpha,
            )?
        };
        self.current_image = Some(bmp);
        self.current_key = None;
        self.evicted_bytes_since_trim = self.evicted_bytes_since_trim.saturating_add(total_bytes);
        if self.evicted_bytes_since_trim >= GPU_TRIM_EVICTION_THRESHOLD_BYTES {
            self.trim_gpu_memory();
        }
        Ok(())
    }

    /// Uploads a fast progressive scrub preview (e.g. CR3 1620×1080 `PRVW`) directly to
    /// `current_image` without evicting any cached full-res VRAM textures, and clears
    /// `current_key` so the incoming full-res frame knows it still needs to upgrade.
    pub fn upload_progressive_frame(
        &mut self,
        width: u32,
        height: u32,
        bgra: &[u8],
        has_alpha: bool,
    ) -> Result<()> {
        self.ensure_device()?;
        let bmp = unsafe {
            upload_bgra_to_d2d_bitmap(
                &self.dev.d3d_device,
                &self.dev.d2d_context,
                width,
                height,
                bgra,
                has_alpha,
            )?
        };
        self.current_image = Some(bmp);
        self.current_key = None;
        self.evicted_bytes_since_trim = self
            .evicted_bytes_since_trim
            .saturating_add((width as usize).saturating_mul(height as usize).saturating_mul(4));
        Ok(())
    }

    pub fn current_key(&self) -> Option<&CacheKey> {
        self.current_key.as_ref()
    }

    /// Reads back the currently displayed GPU bitmap on demand (for `Ctrl+C` copy or lazy histogram).
    /// Zero steady-state CPU RAM overhead when idle.
    pub fn read_current_image_bgra(&self) -> Option<(u32, u32, Vec<u8>)> {
        let bmp = self.current_image.as_ref()?;
        unsafe {
            let size = bmp.GetPixelSize();
            let w = size.width;
            let h = size.height;
            if w == 0 || h == 0 {
                return None;
            }
            let fmt = bmp.GetPixelFormat();
            let staging_props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: fmt,
                dpiX: 96.0,
                dpiY: 96.0,
                bitmapOptions: D2D1_BITMAP_OPTIONS_CPU_READ | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                colorContext: std::mem::ManuallyDrop::new(None),
            };
            let staging = self
                .dev
                .d2d_context
                .CreateBitmap(D2D_SIZE_U { width: w, height: h }, None, 0, &staging_props)
                .ok()?;
            staging.CopyFromBitmap(None, bmp, None).ok()?;
            let mapped = staging.Map(D2D1_MAP_OPTIONS_READ).ok()?;
            let row_bytes = (w as usize) * 4;
            let pitch = mapped.pitch as usize;
            let mut out = vec![0u8; row_bytes * (h as usize)];
            if pitch == row_bytes {
                std::ptr::copy_nonoverlapping(mapped.bits, out.as_mut_ptr(), out.len());
            } else {
                for y in 0..(h as usize) {
                    std::ptr::copy_nonoverlapping(
                        mapped.bits.add(y * pitch),
                        out.as_mut_ptr().add(y * row_bytes),
                        row_bytes,
                    );
                }
            }
            let _ = staging.Unmap();
            Some((w, h, out))
        }
    }

    pub fn has_vram_cached(&self, key: &CacheKey) -> bool {
        self.vram_cache.contains_key(key)
    }

    pub fn activate_vram_cached(&mut self, key: &CacheKey) -> Option<ImageMeta> {
        let entry = self.vram_cache.get(key)?;
        let meta = entry.meta.clone();
        self.current_image = Some(entry.bitmap.clone());
        self.current_key = Some(key.clone());
        self.vram_lru.retain(|k| k != key);
        self.vram_lru.push_back(key.clone());
        Some(meta)
    }

    pub fn evict_path(&mut self, path: &Path) {
        let keys: Vec<CacheKey> = self
            .vram_cache
            .keys()
            .filter(|k| k.path == path)
            .cloned()
            .collect();
        for k in keys {
            if let Some(removed) = self.vram_cache.remove(&k) {
                self.vram_bytes = self.vram_bytes.saturating_sub(removed.vram_bytes);
                self.evicted_bytes_since_trim = self
                    .evicted_bytes_since_trim
                    .saturating_add(removed.vram_bytes);
            }
            self.vram_lru.retain(|x| x != &k);
        }
        // Keep drawing the current bitmap, but forget its key so that a fresh decode of the same
        // file is shown instead of being treated as already on screen.
        if self.current_key.as_ref().is_some_and(|k| k.path == path) {
            self.current_key = None;
        }
        self.evict_thumbnails(path);
    }

    /// The image file has been turned: its pixels stay, its thumbnails are out of date.
    pub fn turn_path(&mut self, path: &Path, turn: ViewTransform) {
        for (_, entry) in self.vram_cache.iter_mut().filter(|(key, _)| key.path == path) {
            entry.meta.base_orientation = entry.meta.base_orientation.then(turn);
        }
        self.evict_thumbnails(path);
    }

    fn evict_thumbnails(&mut self, path: &Path) {
        self.thumb_cache.remove(path);
        if let Some(old) = self.overview_thumbs.remove(path) {
            self.overview_thumb_bytes -= old.bytes;
        }
    }

    /// Uploads `bgra` into VRAM and inserts into the LRU GPU cache.
    ///
    /// Returns `Ok(true)` if cached in VRAM, or `Ok(false)` when a background prefetch
    /// (`activate == false`) declined to upload so it would not evict the active image's
    /// companion mode (`FastPreview` <-> `RawDemosaic`) or a cached `RawDemosaic` texture.
    pub fn upload_and_cache(
        &mut self,
        key: CacheKey,
        meta: ImageMeta,
        bgra: &[u8],
        activate: bool,
    ) -> Result<bool> {
        self.ensure_device()?;
        let bytes = (meta.texture_width as usize) * (meta.texture_height as usize) * 4;
        let active_path: Option<PathBuf> = if activate {
            Some(key.path.clone())
        } else {
            self.current_key.as_ref().map(|k| k.path.clone())
        };

        // For background prefetches, check BEFORE GPU upload whether we can fit without
        // evicting the active path's companion pair or a cached RawDemosaic texture.
        if !activate {
            let mut protected_bytes = 0usize;
            let mut protected_count = 0usize;
            for (k, entry) in &self.vram_cache {
                if k == &key {
                    continue;
                }
                let is_active_pair = active_path.as_ref().is_some_and(|ap| ap == &k.path);
                let is_protected_demosaic = k.mode == DecodeMode::RawDemosaic
                    && key.mode == DecodeMode::FastPreview;
                if is_active_pair || is_protected_demosaic {
                    protected_bytes += entry.vram_bytes;
                    protected_count += 1;
                }
            }
            if protected_bytes + bytes > MAX_VRAM_CACHE_BYTES
                || protected_count >= MAX_VRAM_TEXTURES
            {
                return Ok(false);
            }
        }

        let bmp = unsafe {
            upload_bgra_to_d2d_bitmap(
                &self.dev.d3d_device,
                &self.dev.d2d_context,
                meta.texture_width,
                meta.texture_height,
                bgra,
                meta.has_alpha,
            )?
        };

        if let Some(old) = self.vram_cache.remove(&key) {
            self.vram_bytes = self.vram_bytes.saturating_sub(old.vram_bytes);
            self.evicted_bytes_since_trim = self
                .evicted_bytes_since_trim
                .saturating_add(old.vram_bytes);
            self.vram_lru.retain(|k| k != &key);
        }

        // Pass 1: Evict oldest entries that are NOT on `active_path` and NOT `RawDemosaic`.
        let mut attempts = self.vram_lru.len();
        while (self.vram_bytes + bytes > MAX_VRAM_CACHE_BYTES
            || self.vram_cache.len() >= MAX_VRAM_TEXTURES)
            && attempts > 0
        {
            attempts -= 1;
            let Some(oldest) = self.vram_lru.pop_front() else {
                break;
            };
            let keep = active_path.as_ref().is_some_and(|ap| ap == &oldest.path)
                || oldest.mode == DecodeMode::RawDemosaic;
            if keep {
                self.vram_lru.push_back(oldest);
                continue;
            }
            if let Some(removed) = self.vram_cache.remove(&oldest) {
                self.vram_bytes = self.vram_bytes.saturating_sub(removed.vram_bytes);
                self.evicted_bytes_since_trim = self
                    .evicted_bytes_since_trim
                    .saturating_add(removed.vram_bytes);
            }
        }

        // Pass 2: If still over budget and either activating or caching a RawDemosaic,
        // evict older `RawDemosaic` entries belonging to OTHER paths.
        if activate || key.mode == DecodeMode::RawDemosaic {
            let mut attempts = self.vram_lru.len();
            while (self.vram_bytes + bytes > MAX_VRAM_CACHE_BYTES
                || self.vram_cache.len() >= MAX_VRAM_TEXTURES)
                && attempts > 0
            {
                attempts -= 1;
                let Some(oldest) = self.vram_lru.pop_front() else {
                    break;
                };
                if active_path.as_ref().is_some_and(|ap| ap == &oldest.path) {
                    self.vram_lru.push_back(oldest);
                    continue;
                }
                if let Some(removed) = self.vram_cache.remove(&oldest) {
                    self.vram_bytes = self.vram_bytes.saturating_sub(removed.vram_bytes);
                    self.evicted_bytes_since_trim = self
                        .evicted_bytes_since_trim
                        .saturating_add(removed.vram_bytes);
                }
            }
        }

        // Pass 3: For extreme >75MP sensors where even the 2-mode pair of `active_path`
        // exceeds 1.5x the VRAM budget, allow evicting the inactive companion mode so VRAM
        // stays strictly bounded.
        if activate {
            let pair_hard_cap = MAX_VRAM_CACHE_BYTES + (MAX_VRAM_CACHE_BYTES / 2);
            let mut attempts = self.vram_lru.len();
            while (self.vram_bytes + bytes > pair_hard_cap
                || self.vram_cache.len() >= MAX_VRAM_TEXTURES)
                && attempts > 0
            {
                attempts -= 1;
                let Some(oldest) = self.vram_lru.pop_front() else {
                    break;
                };
                if &oldest == &key {
                    self.vram_lru.push_back(oldest);
                    continue;
                }
                if let Some(removed) = self.vram_cache.remove(&oldest) {
                    self.vram_bytes = self.vram_bytes.saturating_sub(removed.vram_bytes);
                    self.evicted_bytes_since_trim = self
                        .evicted_bytes_since_trim
                        .saturating_add(removed.vram_bytes);
                }
            }
        }

        if activate {
            self.current_image = Some(bmp.clone());
            self.current_key = Some(key.clone());
        }
        self.vram_bytes += bytes;
        self.vram_cache.insert(
            key.clone(),
            CachedGpuEntry {
                bitmap: bmp,
                meta,
                vram_bytes: bytes,
            },
        );
        self.vram_lru.push_back(key);
        // Defer routine Direct2D Flush + DXGI Trim off the active-switch paint path so image
        // transitions stay stall-free; only trim synchronously during background prefetch or
        // under heavy eviction pressure (256 MB safety valve).
        if (!activate && self.evicted_bytes_since_trim >= GPU_TRIM_EVICTION_THRESHOLD_BYTES)
            || self.evicted_bytes_since_trim >= 256 * 1024 * 1024
        {
            self.trim_gpu_memory();
        }
        Ok(true)
    }

    pub fn has_thumbnail(&self, path: &Path) -> bool {
        self.thumb_cache.contains_key(path)
    }

    /// Instant 0 ms scrub bridge: displays an already-uploaded gallery thumbnail as an ephemeral
    /// preview without allocating, decoding, or touching the full-res VRAM cache.
    pub fn activate_thumbnail_as_preview(&mut self, path: &Path) -> Option<(u32, u32, bool)> {
        let entry = self.thumb_cache.get(path)?;
        let tick = self.thumb_use_tick.get().wrapping_add(1);
        self.thumb_use_tick.set(tick);
        entry.last_used.set(tick);
        self.current_image = Some(entry.bitmap.clone());
        self.current_key = None;
        Some((entry.width, entry.height, entry.has_alpha))
    }

    pub fn upload_thumbnail(&mut self, thumb: &DecodedThumbnail) -> Result<()> {
        self.ensure_device()?;
        let bmp = unsafe {
            upload_bgra_to_d2d_bitmap(
                &self.dev.d3d_device,
                &self.dev.d2d_context,
                thumb.width,
                thumb.height,
                &thumb.bgra,
                thumb.has_alpha,
            )?
        };
        if !self.thumb_cache.contains_key(&thumb.path) {
            while self.thumb_cache.len() >= MAX_VRAM_THUMBNAILS {
                if let Some(oldest_key) = self
                    .thumb_cache
                    .iter()
                    .min_by_key(|(_, e)| e.last_used.get())
                    .map(|(k, _)| k.clone())
                {
                    self.thumb_cache.remove(&oldest_key);
                } else {
                    break;
                }
            }
        }
        let tick = self.thumb_use_tick.get().wrapping_add(1);
        self.thumb_use_tick.set(tick);
        self.thumb_cache.insert(
            thumb.path.clone(),
            CachedThumbEntry {
                bitmap: bmp,
                width: thumb.width,
                height: thumb.height,
                has_alpha: thumb.has_alpha,
                last_used: std::cell::Cell::new(tick),
            },
        );
        Ok(())
    }

    /// Whether an overview thumbnail of at least this decode size is loaded.
    pub fn has_overview_thumbnail(&self, path: &Path, dim: u32) -> bool {
        self.overview_thumbs.get(path).is_some_and(|t| t.dim >= dim)
    }

    pub fn upload_overview_thumbnail(&mut self, thumb: &DecodedThumbnail, dim: u32) -> Result<()> {
        self.ensure_device()?;
        let bitmap = unsafe {
            upload_bgra_to_d2d_bitmap(
                &self.dev.d3d_device,
                &self.dev.d2d_context,
                thumb.width,
                thumb.height,
                &thumb.bgra,
                thumb.has_alpha,
            )?
        };
        let tick = self.thumb_use_tick.get().wrapping_add(1);
        self.thumb_use_tick.set(tick);
        let bytes = thumb.width as usize * thumb.height as usize * 4;
        let entry = CachedThumbEntry {
            bitmap,
            width: thumb.width,
            height: thumb.height,
            has_alpha: thumb.has_alpha,
            last_used: std::cell::Cell::new(tick),
        };
        self.overview_thumb_bytes += bytes;
        if let Some(old) = self
            .overview_thumbs
            .insert(thumb.path.clone(), OverviewThumb { entry, dim, bytes })
        {
            self.overview_thumb_bytes -= old.bytes;
        }
        if self.overview_thumb_bytes > MAX_OVERVIEW_THUMB_BYTES {
            // Drop a fifth at once, so that sorting by age is rarely needed.
            let mut by_age: Vec<(u64, PathBuf)> = self
                .overview_thumbs
                .iter()
                .map(|(p, t)| (t.entry.last_used.get(), p.clone()))
                .collect();
            by_age.sort_unstable();
            for (_, path) in by_age {
                if self.overview_thumb_bytes <= MAX_OVERVIEW_THUMB_BYTES / 5 * 4 {
                    break;
                }
                if let Some(old) = self.overview_thumbs.remove(&path) {
                    self.overview_thumb_bytes -= old.bytes;
                    self.evicted_bytes_since_trim =
                        self.evicted_bytes_since_trim.saturating_add(old.bytes);
                }
            }
            if self.evicted_bytes_since_trim >= GPU_TRIM_EVICTION_THRESHOLD_BYTES {
                self.trim_gpu_memory();
            }
        }
        Ok(())
    }

    /// Frees everything the folder overview loaded.
    pub fn clear_overview_thumbnails(&mut self) {
        self.evicted_bytes_since_trim = self
            .evicted_bytes_since_trim
            .saturating_add(std::mem::take(&mut self.overview_thumb_bytes));
        self.overview_thumbs = HashMap::new();
    }

    fn ensure_text_resources(&mut self) -> Result<()> {
        if self.text_res.is_none() {
            unsafe {
                let factory: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
                let make_fmt = |size: f32,
                                weight,
                                align,
                                wrap: bool|
                 -> Result<IDWriteTextFormat> {
                    let fmt = factory.CreateTextFormat(
                        w!("Segoe UI"),
                        None,
                        weight,
                        DWRITE_FONT_STYLE_NORMAL,
                        DWRITE_FONT_STRETCH_NORMAL,
                        size,
                        w!("en-us"),
                    )?;
                    fmt.SetTextAlignment(align)?;
                    fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                    if !wrap {
                        fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
                    }
                    Ok(fmt)
                };
                self.text_res = Some(LazyTextResources {
                    empty_format: make_fmt(
                        14.0,
                        DWRITE_FONT_WEIGHT_NORMAL,
                        DWRITE_TEXT_ALIGNMENT_CENTER,
                        true,
                    )?,
                    small_center: make_fmt(
                        11.0,
                        DWRITE_FONT_WEIGHT_NORMAL,
                        DWRITE_TEXT_ALIGNMENT_CENTER,
                        false,
                    )?,
                    ui_left: make_fmt(
                        13.0,
                        DWRITE_FONT_WEIGHT_NORMAL,
                        DWRITE_TEXT_ALIGNMENT_LEADING,
                        false,
                    )?,
                    ui_bold_left: make_fmt(
                        15.0,
                        DWRITE_FONT_WEIGHT_SEMI_BOLD,
                        DWRITE_TEXT_ALIGNMENT_LEADING,
                        false,
                    )?,
                    ui_center: make_fmt(
                        12.5,
                        DWRITE_FONT_WEIGHT_NORMAL,
                        DWRITE_TEXT_ALIGNMENT_CENTER,
                        false,
                    )?,
                    small_left: make_fmt(
                        11.5,
                        DWRITE_FONT_WEIGHT_NORMAL,
                        DWRITE_TEXT_ALIGNMENT_LEADING,
                        false,
                    )?,
                    factory,
                });
            }
        }
        Ok(())
    }

    /// Keeps exactly the images of the open light table on the graphics card.
    fn sync_compared_images(&mut self, panes: &[PaneFrame<'_>]) {
        self.compared_images.retain(|path, bitmap| {
            let kept = panes.iter().any(|pane| pane.path == path);
            if !kept {
                let size = unsafe { bitmap.GetPixelSize() };
                self.evicted_bytes_since_trim += size.width as usize * size.height as usize * 4;
            }
            kept
        });
        for pane in panes {
            let Some(image) = pane.pixels else { continue };
            let uploaded = unsafe {
                upload_bgra_to_d2d_bitmap(
                    &self.dev.d3d_device,
                    &self.dev.d2d_context,
                    pane.view.size.0,
                    pane.view.size.1,
                    &image.bgra,
                    pane.view.has_alpha,
                )
            };
            if let Ok(bitmap) = uploaded {
                self.compared_images.insert(pane.path.to_path_buf(), bitmap);
            }
        }
    }

    /// Draws an image into a part of the canvas, in physical pixels.
    unsafe fn draw_image(&self, bitmap: &ID2D1Bitmap1, view: &ImageView, p: &RenderFrameParams<'_>) {
        let ctx = &self.dev.d2d_context;
        let &ImageView { viewport: viewport_px, camera, transform, size: (tex_w, tex_h), has_alpha } = view;
        let checkered = has_alpha && p.config.checkerboard_transparency;
        let clip_px = D2D_RECT_F {
            left: viewport_px.x,
            top: viewport_px.y,
            right: viewport_px.x + viewport_px.width,
            bottom: viewport_px.y + viewport_px.height,
        };
        let dst_rect = D2D_RECT_F {
            left: -(tex_w as f32) * 0.5,
            top: -(tex_h as f32) * 0.5,
            right: (tex_w as f32) * 0.5,
            bottom: (tex_h as f32) * 0.5,
        };
        let src_rect = D2D_RECT_F {
            left: 0.0,
            top: 0.0,
            right: tex_w as f32,
            bottom: tex_h as f32,
        };
        let interp = if camera.zoom > 2.0 {
            D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR
        } else if camera.zoom < 1.0 && !p.interactive_motion {
            D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC
        } else {
            D2D1_INTERPOLATION_MODE_LINEAR
        };
        unsafe {
            ctx.SetTransform(&Matrix3x2::identity());
            ctx.PushAxisAlignedClip(&clip_px, D2D1_ANTIALIAS_MODE_ALIASED);
            if checkered && let Some(checker) = &self.dev.checker_brush {
                let (ew, eh) = transform.effective_dimensions(tex_w, tex_h);
                let (l, t, r, b) = camera.image_screen_bounds(ew, eh, viewport_px);
                ctx.FillRectangle(&D2D_RECT_F { left: l, top: t, right: r, bottom: b }, checker);
            }
            ctx.SetTransform(&build_canvas_matrix(&camera, transform, viewport_px));
            ctx.DrawBitmap(bitmap, Some(&dst_rect), 1.0, interp, Some(&src_rect), None);
            ctx.PopAxisAlignedClip();
        }
    }

    pub fn render(&mut self, p: &RenderFrameParams<'_>) -> Result<RenderOutcome> {
        if self.ensure_device().is_err() {
            return Ok(RenderOutcome::DeviceLost);
        }
        let show_gallery = p.show_gallery;
        let show_toolbar = p.show_toolbar;
        let viewport_px = self.canvas_viewport_px(show_toolbar, show_gallery);
        self.sync_compared_images(p.compared.unwrap_or_default());
        let needs_checker = self.current_image.is_some()
            && p.img_has_alpha
            && p.config.checkerboard_transparency;
        if needs_checker || p.compared.is_some() {
            let _ = unsafe { self.dev.ensure_checker_brush() };
        }
        let show_empty_text =
            self.current_image.is_none() && (p.status_hint.is_some() || !p.suppress_empty_prompt);
        let show_filter_badge =
            p.gallery_filter.is_active() && p.panels.is_empty() && p.overview.is_none();
        let bottom_bar_h = if p.compared.is_some() {
            LABEL_H
        } else if p.overview.is_some() {
            OVERVIEW_BAR_HEIGHT_DIP
        } else if show_gallery {
            GALLERY_HEIGHT_DIP
        } else {
            0.0
        };
        if show_empty_text
            || show_gallery
            || show_filter_badge
            || !p.panels.is_empty()
            || p.search_bar.open
            || p.info_hud_visible
            || p.tooltip.is_some()
            || p.overview.is_some()
        {
            let _ = self.ensure_text_resources();
        }

        let (client_w_dip, client_h_dip) = self.client_size_dip();

        let (theme, is_new) = self.themes.update(p.config, p.view);
        if is_new {
            self.theme = theme;
            self.dev.brushes.set_theme(&theme);
        }

        unsafe {
            let ctx = &self.dev.d2d_context;
            ctx.BeginDraw();

            // --- Pass 1: Physical-pixel space for razor-sharp 1:1 image canvas ---
            ctx.SetDpi(96.0, 96.0);
            ctx.SetTransform(&Matrix3x2::identity());
            let bg = self.theme.canvas;
            ctx.Clear(Some(&rgba(bg[0], bg[1], bg[2], bg[3])));

            if let (Some(bitmap), Some(size)) = (&self.current_image, p.img_tex_size) {
                let view = ImageView {
                    viewport: viewport_px,
                    camera: *p.camera,
                    transform: p.transform,
                    size,
                    has_alpha: p.img_has_alpha,
                };
                self.draw_image(bitmap, &view, p);
            }
            for pane in p.compared.unwrap_or_default() {
                if let Some(bitmap) = self.compared_images.get(pane.path) {
                    self.draw_image(bitmap, &pane.view, p);
                }
            }

            // --- Pass 2: DIP space for Windows 11 Fluent UI chrome ---
            ctx.SetDpi(self.dpi, self.dpi);
            ctx.SetTransform(&Matrix3x2::identity());

            if show_empty_text && let Some(tr) = &self.text_res {
                let msg = match p.status_hint {
                    Some(hint) => hint.to_string(),
                    None => empty_canvas_hint(p.config),
                };
                let top_dip = if show_toolbar {
                    TOOLBAR_HEIGHT_DIP
                } else {
                    0.0
                };
                let bot_dip = if show_gallery {
                    client_h_dip - GALLERY_HEIGHT_DIP
                } else {
                    client_h_dip
                };
                draw_text(
                    ctx,
                    &msg,
                    &tr.empty_format,
                    DipRect::new(0.0, top_dip, client_w_dip, (bot_dip - top_dip).max(1.0)),
                    self.color_brush(self.theme.canvas_muted),
                    false,
                );
            }

            if let Some(view) = &p.overview {
                self.draw_overview(
                    view,
                    p.gallery_items,
                    p.ratings,
                    p.index,
                    p.config,
                );
            }

            if show_toolbar {
                self.draw_toolbar(
                    client_w_dip,
                    p.toolbar,
                    p.hovered_toolbar,
                    p.gallery_filter.has_options(),
                );
            }

            if show_gallery {
                self.draw_gallery(
                    client_w_dip,
                    client_h_dip,
                    p.gallery_items,
                    p.active_folder_index,
                    p.gallery_state,
                    p.ratings,
                    p.index,
                    p.config,
                    p.gallery_filter.is_active() || !p.search_bar.query.trim().is_empty(),
                );
            }

            if p.search_bar.open {
                let (sb_left, sb_right) = p
                    .overview
                    .as_ref()
                    .map_or((0.0, client_w_dip), |ov| (ov.grid.area.left, ov.grid.area.right));
                self.draw_search_bar(
                    sb_left,
                    sb_right,
                    client_h_dip,
                    bottom_bar_h,
                    p.search_bar,
                    p.gallery_items.len(),
                    p.gallery_total_count,
                );
            }

            if show_filter_badge {
                let clear_hint = p
                    .config
                    .keybinds
                    .get(&crate::core::config::Action::ClearFilters)
                    .map(|c| format!("  [{}]", c.display()))
                    .unwrap_or_default();
                let badge = format!(
                    "Filter: {} ({}/{}){clear_hint}",
                    p.gallery_filter.summary_label(),
                    p.gallery_items.len(),
                    p.gallery_total_count
                );
                self.draw_filter_badge(
                    client_w_dip,
                    client_h_dip,
                    bottom_bar_h,
                    p.search_bar.open,
                    &badge,
                );
            }

            if p.info_hud_visible
                && let Some(meta) = p.current_meta
            {
                let top_dip = if show_toolbar {
                    TOOLBAR_HEIGHT_DIP
                } else {
                    0.0
                };
                self.draw_info_hud(
                    top_dip,
                    p.current_path,
                    meta,
                    p.transform,
                    p.ratings,
                    p.anim_frame_info,
                    p.histogram,
                );
            }

            for panel in p.panels {
                self.draw_panel(panel);
            }

            if let Some(tip) = p.tooltip {
                self.draw_tooltip(client_w_dip, client_h_dip, tip);
            }

            if let Err(err) = ctx.EndDraw(None, None) {
                return if is_device_lost_error(&err) {
                    Ok(RenderOutcome::DeviceLost)
                } else {
                    Err(err)
                };
            }
            // DWM flip-model (`FLIP_DISCARD` with 3 buffers) is tear-free even at sync interval 0
            // and never blocks the UI thread up to 16.7 ms waiting on VBlank during rapid switching.
            if let Some(ref sc) = self.dev.swap_chain
                && let Err(err) = sc.Present(0, DXGI_PRESENT(0)).ok()
            {
                return if is_device_lost_error(&err) {
                    Ok(RenderOutcome::DeviceLost)
                } else {
                    Err(err)
                };
            }
        }
        Ok(RenderOutcome::Ok)
    }

    unsafe fn draw_toolbar(
        &self,
        client_w_dip: f32,
        toolbar: &ToolbarLayout,
        hovered: Option<ToolbarIcon>,
        filter_has_active: bool,
    ) {
        let ctx = &self.dev.d2d_context;
        unsafe {
            ctx.FillRectangle(
                &D2D_RECT_F {
                    left: 0.0,
                    top: 0.0,
                    right: client_w_dip,
                    bottom: TOOLBAR_HEIGHT_DIP,
                },
                &self.dev.brushes.bar_brush,
            );
            ctx.DrawLine(
                D2D_POINT_2F {
                    x: 0.0,
                    y: TOOLBAR_HEIGHT_DIP - 0.5,
                },
                D2D_POINT_2F {
                    x: client_w_dip,
                    y: TOOLBAR_HEIGHT_DIP - 0.5,
                },
                &self.dev.brushes.border_brush,
                1.0,
                None,
            );

            for &sx in &toolbar.separators_x {
                ctx.DrawLine(
                    D2D_POINT_2F { x: sx, y: 10.0 },
                    D2D_POINT_2F {
                        x: sx,
                        y: TOOLBAR_HEIGHT_DIP - 10.0,
                    },
                    &self.dev.brushes.border_brush,
                    1.0,
                    None,
                );
            }

            for btn in &toolbar.buttons {
                let is_hovered = hovered == Some(btn.icon) && btn.enabled;
                if btn.active {
                    let rr = to_rounded(btn.rect, 5.0);
                    ctx.FillRoundedRectangle(&rr, &self.dev.brushes.accent_fill_brush);
                    ctx.DrawRoundedRectangle(&rr, &self.dev.brushes.accent_border_brush, 1.0, None);
                } else if is_hovered {
                    let rr = to_rounded(btn.rect, 5.0);
                    ctx.FillRoundedRectangle(&rr, &self.dev.brushes.hover_brush);
                }
                let brush = if btn.enabled {
                    &self.dev.brushes.icon_brush
                } else {
                    &self.dev.brushes.icon_dim_brush
                };
                draw_toolbar_icon(ctx, btn.icon, btn.rect, brush);
                if btn.icon == ToolbarIcon::Filter && filter_has_active {
                    ctx.FillEllipse(
                        &D2D1_ELLIPSE {
                            point: D2D_POINT_2F {
                                x: btn.rect.right - 5.5,
                                y: btn.rect.top + 5.5,
                            },
                            radiusX: 2.8,
                            radiusY: 2.8,
                        },
                        &self.dev.brushes.accent_border_brush,
                    );
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn draw_gallery(
        &self,
        client_w_dip: f32,
        client_h_dip: f32,
        items: &[PathBuf],
        active_index: Option<usize>,
        gallery: &GalleryState,
        ratings: &HashMap<PathBuf, ImageRatingMeta>,
        folder: &FolderIndex,
        config: &AppConfig,
        filtered_or_searched: bool,
    ) {
        let unread = ImageRatingMeta::default();
        let ctx = &self.dev.d2d_context;
        let strip_top = (client_h_dip - GALLERY_HEIGHT_DIP).max(0.0);
        unsafe {
            ctx.FillRectangle(
                &D2D_RECT_F {
                    left: 0.0,
                    top: strip_top,
                    right: client_w_dip,
                    bottom: client_h_dip,
                },
                &self.dev.brushes.bar_brush,
            );
            ctx.DrawLine(
                D2D_POINT_2F {
                    x: 0.0,
                    y: strip_top + 0.5,
                },
                D2D_POINT_2F {
                    x: client_w_dip,
                    y: strip_top + 0.5,
                },
                &self.dev.brushes.border_brush,
                1.0,
                None,
            );

            let clip = D2D_RECT_F {
                left: 0.0,
                top: strip_top,
                right: client_w_dip,
                bottom: client_h_dip,
            };
            ctx.PushAxisAlignedClip(&clip, D2D1_ANTIALIAS_MODE_ALIASED);

            if items.is_empty() && filtered_or_searched {
                if let Some(tr) = &self.text_res {
                    draw_text(
                        ctx,
                        "No images match current filter or search",
                        &tr.ui_center,
                        DipRect::new(0.0, strip_top, client_w_dip, GALLERY_HEIGHT_DIP),
                        &self.dev.brushes.text_muted_brush,
                        true,
                    );
                }
                ctx.PopAxisAlignedClip();
                return;
            }

            let visible = gallery.visible_items(items.len(), client_w_dip, client_h_dip);
            for card in visible {
                let Some(path) = items.get(card.index) else {
                    continue;
                };
                let highlight = if active_index == Some(card.index) {
                    CardHighlight::Accent
                } else {
                    CardHighlight::None
                };
                self.draw_card(
                    &card,
                    (folder.card_name(path), folder.card_badge(&card, path)),
                    self.thumb_cache.get(path),
                    ratings.get(path).unwrap_or(&unread),
                    highlight,
                    gallery.hovered_index == Some(card.index),
                    11,
                    (config.gallery_filenames, false),
                    config,
                    false,
                );
            }

            // Gallery scrollbar indicator when items overflow width
            if let Some((track, thumb)) =
                gallery.scrollbar_rects(items.len(), client_w_dip, client_h_dip)
            {
                let track_rr = to_rounded(track, 2.25);
                let thumb_rr = to_rounded(thumb, 2.25);
                ctx.FillRoundedRectangle(&track_rr, &self.dev.brushes.border_brush);
                let thumb_brush = if gallery.scrollbar_dragging || gallery.scrollbar_hovered {
                    &self.dev.brushes.accent_border_brush
                } else {
                    &self.dev.brushes.text_muted_brush
                };
                ctx.FillRoundedRectangle(&thumb_rr, thumb_brush);
            }

            ctx.PopAxisAlignedClip();
        }
    }

    /// One thumbnail card, shared by the gallery strip and the folder overview.
    #[allow(clippy::too_many_arguments)]
    unsafe fn draw_card(
        &self,
        card: &GalleryItemLayout,
        (name, badge): (String, Option<(DipRect, String)>),
        entry: Option<&CachedThumbEntry>,
        rating_meta: &ImageRatingMeta,
        highlight: CardHighlight,
        is_hovered: bool,
        name_chars: usize,
        (show_name, on_canvas): (bool, bool),
        config: &AppConfig,
        dim_all_rejected: bool,
    ) {
        let ctx = &self.dev.d2d_context;
        unsafe {
            let rr = to_rounded(card.card_rect, 6.0);

            let is_active = highlight == CardHighlight::Accent;
            if is_active {
                ctx.FillRoundedRectangle(&rr, &self.dev.brushes.accent_fill_brush);
                ctx.DrawRoundedRectangle(&rr, &self.dev.brushes.accent_border_brush, 1.25, None);
            } else {
                if is_hovered {
                    ctx.FillRoundedRectangle(&rr, &self.dev.brushes.hover_brush);
                }
                if config.gallery_accepted_border && rating_meta.pick_label == PICK_ACCEPTED {
                    ctx.DrawRoundedRectangle(&rr, &self.dev.brushes.pick_green_brush, 1.0, None);
                }
                if highlight == CardHighlight::Cursor {
                    ctx.DrawRoundedRectangle(&rr, &self.dev.brushes.text_muted_brush, 1.25, None);
                }
            }

            // Without a name, its place goes to the thumbnail.
            let thumb_rect = if show_name {
                card.thumb_rect
            } else {
                DipRect {
                    bottom: card.label_rect.bottom,
                    ..card.thumb_rect
                }
            };

            // Thumbnail box backdrop
            let thumb_rr = to_rounded(thumb_rect, 3.0);
            ctx.FillRoundedRectangle(&thumb_rr, &self.dev.brushes.pill_bg_brush);

            if let Some(entry) = entry {
                let tick = self.thumb_use_tick.get().wrapping_add(1);
                self.thumb_use_tick.set(tick);
                entry.last_used.set(tick);
                let (dst, src) = if config.gallery_thumbnail_fill {
                    let (sl, st, sr, sb) =
                        fill_src_rect_for_bounds(thumb_rect, entry.width, entry.height);
                    (
                        thumb_rect,
                        D2D_RECT_F {
                            left: sl,
                            top: st,
                            right: sr,
                            bottom: sb,
                        },
                    )
                } else {
                    (
                        fit_rect_inside(thumb_rect, entry.width, entry.height),
                        D2D_RECT_F {
                            left: 0.0,
                            top: 0.0,
                            right: entry.width as f32,
                            bottom: entry.height as f32,
                        },
                    )
                };
                let opacity =
                    if (config.gallery_rejected_dim || dim_all_rejected)
                        && rating_meta.pick_label == PICK_REJECTED
                    {
                        0.46
                    } else {
                        1.0
                    };
                ctx.DrawBitmap(
                    &entry.bitmap,
                    Some(&to_d2d_rect(dst)),
                    opacity,
                    D2D1_INTERPOLATION_MODE_LINEAR,
                    Some(&src),
                    None,
                );
            }

            // Culling badges: emerald/red Pick/Reject dot (top-right) and gold ★N pill (bottom-left)
            if config.gallery_flag_dots
                && (rating_meta.pick_label == PICK_ACCEPTED
                    || rating_meta.pick_label == PICK_REJECTED)
            {
                let dot_brush = if rating_meta.pick_label == PICK_ACCEPTED {
                    &self.dev.brushes.pick_green_brush
                } else {
                    &self.dev.brushes.reject_red_brush
                };
                let dot = D2D1_ELLIPSE {
                    point: D2D_POINT_2F {
                        x: thumb_rect.right - 6.0,
                        y: thumb_rect.top + 6.0,
                    },
                    radiusX: 3.5,
                    radiusY: 3.5,
                };
                ctx.FillEllipse(&dot, dot_brush);
            }
            if config.gallery_flag_dots
                && let Some([r, g, b]) = rating_meta.color.rgb()
            {
                let dot = DipRect::new(thumb_rect.right - 11.0, thumb_rect.bottom - 11.0, 8.0, 8.0);
                ctx.FillRoundedRectangle(&to_rounded(dot, 2.0), self.ink_brush(Ink::Rgb([r, g, b])));
            }
            if config.gallery_star_badges
                && rating_meta.rating > 0
                && let Some(tr) = &self.text_res
            {
                let pill = DipRect::new(
                    thumb_rect.left + 2.0,
                    thumb_rect.bottom - 14.0,
                    24.0,
                    12.5,
                );
                let pill_rr = to_rounded(pill, 3.0);
                ctx.FillRoundedRectangle(&pill_rr, &self.dev.brushes.badge_bg_brush);
                let star_txt = format!("★{}", rating_meta.rating.min(5));
                draw_text(
                    ctx,
                    &star_txt,
                    &tr.small_center,
                    pill,
                    self.color_brush(self.theme.badge_star),
                    true,
                );
            }

            if let Some((rect, label)) = badge
                && let Some(tr) = &self.text_res
            {
                let pill = to_rounded(rect, 4.0);
                ctx.FillRoundedRectangle(&pill, &self.dev.brushes.badge_bg_brush);
                let t = &self.theme;
                let edge = self.color_brush(if is_hovered { t.knob } else { t.badge_edge });
                ctx.DrawRoundedRectangle(&pill, edge, 1.0, None);
                draw_text(ctx, &label, &tr.small_center, rect, self.color_brush(t.knob), true);
            }

            if show_name
                && let Some(tr) = &self.text_res
            {
                let truncated = truncate_middle(&name, name_chars);
                let brush = self.color_brush(self.theme.card_name(is_active, is_hovered, on_canvas));
                draw_text(ctx, &truncated, &tr.small_center, card.label_rect, brush, true);
            }
        }
    }

    unsafe fn draw_overview(
        &self,
        view: &OverviewFrame<'_>,
        items: &[PathBuf],
        ratings: &HashMap<PathBuf, ImageRatingMeta>,
        folder: &FolderIndex,
        config: &AppConfig,
    ) {
        let Some(tr) = &self.text_res else {
            return;
        };
        let ctx = &self.dev.d2d_context;
        let OverviewFrame { state, grid, bar, status, empty_text, dim_all_rejected, .. } = view;
        let unread = ImageRatingMeta::default();
        unsafe {
            ctx.PushAxisAlignedClip(&to_d2d_rect(grid.area), D2D1_ANTIALIAS_MODE_ALIASED);
            if items.is_empty() {
                let brush = self.color_brush(self.theme.canvas_muted);
                draw_text(ctx, empty_text.as_ref(), &tr.empty_format, grid.area, brush, true);
            }
            let name_chars = ((grid.card_w - 8.0) / 6.0) as usize;
            for index in grid.visible_range(state.scroll_y_dip) {
                let Some(path) = items.get(index) else {
                    break;
                };
                let card = grid.card(index, state.scroll_y_dip);
                let selected = state.is_selected(path);
                let hover = match state.hovered {
                    Some(OverviewHit::Card { index: h, on_check }) if h == index => Some(on_check),
                    Some(OverviewHit::Stack(h)) if h == index => Some(false),
                    _ => None,
                };
                let highlight = if selected {
                    CardHighlight::Accent
                } else if state.cursor() == Some(index) {
                    CardHighlight::Cursor
                } else {
                    CardHighlight::None
                };
                // The strip's small thumbnail stands in until the sharp one is ready.
                let entry = self
                    .overview_thumbs
                    .get(path)
                    .map(|t| &t.entry)
                    .or_else(|| self.thumb_cache.get(path));
                self.draw_card(
                    &card,
                    (folder.card_name(path), folder.card_badge(&card, path)),
                    entry,
                    ratings.get(path).unwrap_or(&unread),
                    highlight,
                    hover.is_some(),
                    name_chars,
                    (view.show_names, true),
                    config,
                    *dim_all_rejected,
                );
                if selected || hover.is_some() {
                    self.draw_check(check_rect(card.card_rect), selected, hover == Some(true));
                }
            }
            if let Some((track, thumb)) = grid.scrollbar_rects(state.scroll_y_dip) {
                ctx.FillRoundedRectangle(&to_rounded(track, 2.5), &self.dev.brushes.border_brush);
                let active =
                    state.scrollbar_grab.is_some() || state.hovered == Some(OverviewHit::Scrollbar);
                let brush = if active {
                    &self.dev.brushes.accent_border_brush
                } else {
                    &self.dev.brushes.text_muted_brush
                };
                ctx.FillRoundedRectangle(&to_rounded(thumb, 2.5), brush);
            }
            ctx.PopAxisAlignedClip();

            ctx.FillRectangle(&to_d2d_rect(bar.bar_rect), &self.dev.brushes.bar_brush);
            let top = bar.bar_rect.top + 0.5;
            ctx.DrawLine(
                D2D_POINT_2F { x: 0.0, y: top },
                D2D_POINT_2F { x: bar.bar_rect.right, y: top },
                &self.dev.brushes.border_brush,
                1.0,
                None,
            );
            let status_brush = if state.selected_count() > 0 {
                &self.dev.brushes.text_brush
            } else {
                &self.dev.brushes.text_muted_brush
            };
            draw_text(ctx, status, &tr.ui_left, bar.status_rect, status_brush, true);
            for b in &bar.buttons {
                let rr = to_rounded(b.rect, 5.0);
                let hovered = state.hovered == Some(OverviewHit::Button(b.button));
                let fill = if hovered { &self.dev.brushes.hover_brush } else { &self.dev.brushes.pill_bg_brush };
                if b.enabled {
                    ctx.FillRoundedRectangle(&rr, fill);
                }
                ctx.DrawRoundedRectangle(&rr, &self.dev.brushes.border_brush, 1.0, None);
                let brush = if b.enabled { &self.dev.brushes.text_brush } else { &self.dev.brushes.icon_dim_brush };
                draw_text(ctx, b.label, &tr.ui_center, b.rect, brush, true);
            }
        }
    }

    unsafe fn draw_check(&self, rect: DipRect, checked: bool, hovered: bool) {
        let ctx = &self.dev.d2d_context;
        let (cx, cy) = ((rect.left + rect.right) * 0.5, (rect.top + rect.bottom) * 0.5);
        let circle = D2D1_ELLIPSE {
            point: D2D_POINT_2F { x: cx, y: cy },
            radiusX: rect.width() * 0.45,
            radiusY: rect.height() * 0.45,
        };
        unsafe {
            let fill = if checked { &self.dev.brushes.accent_border_brush } else { &self.dev.brushes.badge_bg_brush };
            ctx.FillEllipse(&circle, fill);
            let t = &self.theme;
            let edge = self.color_brush(if hovered { t.knob } else { t.badge_edge });
            ctx.DrawEllipse(&circle, edge, 1.25, None);
            if checked {
                let pt = |dx: f32, dy: f32| D2D_POINT_2F { x: cx + dx, y: cy + dy };
                let mark = self.color_brush(t.knob);
                ctx.DrawLine(pt(-4.0, 0.2), pt(-1.2, 3.2), mark, 1.7, None);
                ctx.DrawLine(pt(-1.2, 3.2), pt(4.2, -3.2), mark, 1.7, None);
            }
        }
    }

    unsafe fn draw_filter_badge(
        &self,
        client_w_dip: f32,
        client_h_dip: f32,
        bottom_bar_h: f32,
        search_open: bool,
        text: &str,
    ) {
        let Some(tr) = &self.text_res else {
            return;
        };
        let max_w = (client_w_dip - 24.0).max(140.0);
        let w = ((text.chars().count() as f32) * 6.5 + 24.0).clamp(140.0, max_w);
        let h = 24.0;
        let search_extra = if search_open {
            SEARCH_BAR_HEIGHT_DIP + 10.0
        } else {
            0.0
        };
        let bottom = if bottom_bar_h > 0.0 {
            client_h_dip - bottom_bar_h - 8.0 - search_extra
        } else {
            client_h_dip - 12.0 - search_extra
        };
        let rect = DipRect::new((client_w_dip - w - 12.0).max(8.0), (bottom - h).max(8.0), w, h);
        let rr = to_rounded(rect, 12.0);
        unsafe {
            self.dev.d2d_context.FillRoundedRectangle(&rr, &self.dev.brushes.toast_bg_brush);
            self.dev.d2d_context.DrawRoundedRectangle(&rr, &self.dev.brushes.accent_border_brush, 1.0, None);
            draw_text(
                &self.dev.d2d_context,
                text,
                &tr.small_center,
                rect,
                &self.dev.brushes.text_brush,
                true,
            );
        }
    }

    unsafe fn draw_search_bar(
        &self,
        left_dip: f32,
        right_dip: f32,
        client_h_dip: f32,
        bottom_bar_h: f32,
        search: &SearchBarState,
        matched_count: usize,
        total_count: usize,
    ) {
        let Some(tr) = &self.text_res else {
            return;
        };
        let ctx = &self.dev.d2d_context;
        let layout = compute_search_bar_layout_in(left_dip, right_dip, client_h_dip, bottom_bar_h);
        let rr = to_rounded(layout.bar_rect, 8.0);
        unsafe {
            ctx.FillRoundedRectangle(&rr, &self.dev.brushes.modal_card_brush);
            let border = if search.focused {
                &self.dev.brushes.accent_border_brush
            } else {
                &self.dev.brushes.border_brush
            };
            ctx.DrawRoundedRectangle(&rr, border, if search.focused { 1.35 } else { 1.0 }, None);

            // Magnifying glass vector icon
            let icx = (layout.icon_rect.left + layout.icon_rect.right) * 0.5 - 1.0;
            let icy = (layout.icon_rect.top + layout.icon_rect.bottom) * 0.5 - 1.0;
            ctx.DrawEllipse(
                &D2D1_ELLIPSE {
                    point: D2D_POINT_2F { x: icx, y: icy },
                    radiusX: 4.5,
                    radiusY: 4.5,
                },
                &self.dev.brushes.text_muted_brush,
                1.35,
                None,
            );
            ctx.DrawLine(
                D2D_POINT_2F { x: icx + 3.2, y: icy + 3.2 },
                D2D_POINT_2F { x: icx + 6.5, y: icy + 6.5 },
                &self.dev.brushes.text_muted_brush,
                1.5,
                None,
            );

            self.draw_text_input(
                layout.input_rect,
                &search.query,
                "Search files… (\"quotes\" exact, #tag)",
                search.cursor,
                search.select_all,
                search.focused,
            );

            // Match counter pill
            let count_rr = to_rounded(layout.count_rect, 4.0);
            ctx.FillRoundedRectangle(&count_rr, &self.dev.brushes.pill_bg_brush);
            let count_txt = format!("{matched_count}/{total_count}");
            let count_brush = if matched_count == 0 && !search.query.trim().is_empty() {
                &self.dev.brushes.reject_red_brush
            } else {
                &self.dev.brushes.text_muted_brush
            };
            draw_text(ctx, &count_txt, &tr.small_center, layout.count_rect, count_brush, true);

            // Close ('×') button
            if search.close_hovered {
                ctx.FillRoundedRectangle(&to_rounded(layout.close_rect, 4.0), &self.dev.brushes.hover_brush);
            }
            let ccx = (layout.close_rect.left + layout.close_rect.right) * 0.5;
            let ccy = (layout.close_rect.top + layout.close_rect.bottom) * 0.5;
            let d = 4.0;
            ctx.DrawLine(
                D2D_POINT_2F { x: ccx - d, y: ccy - d },
                D2D_POINT_2F { x: ccx + d, y: ccy + d },
                &self.dev.brushes.text_muted_brush,
                1.4,
                None,
            );
            ctx.DrawLine(
                D2D_POINT_2F { x: ccx + d, y: ccy - d },
                D2D_POINT_2F { x: ccx - d, y: ccy + d },
                &self.dev.brushes.text_muted_brush,
                1.4,
                None,
            );
        }
    }

    /// A brush of any colour, good until the next call.
    fn color_brush(&self, [r, g, b, a]: Rgba) -> &ID2D1SolidColorBrush {
        unsafe { self.dev.brushes.any_brush.SetColor(&rgba(r, g, b, a)) };
        &self.dev.brushes.any_brush
    }

    fn ink_brush(&self, ink: Ink) -> &ID2D1SolidColorBrush {
        let d = &self.dev.brushes;
        match ink {
            Ink::Text => &d.text_brush,
            Ink::Muted => &d.text_muted_brush,
            Ink::Dim => &d.icon_dim_brush,
            Ink::Card => &d.modal_card_brush,
            Ink::Border => &d.border_brush,
            Ink::Pill => &d.pill_bg_brush,
            Ink::Hover => &d.hover_brush,
            Ink::Accent => &d.accent_fill_brush,
            Ink::AccentBorder => &d.accent_border_brush,
            Ink::Gold => &d.star_gold_brush,
            Ink::Green => &d.pick_green_brush,
            Ink::Red => &d.reject_red_brush,
            Ink::Backdrop => &d.modal_backdrop_brush,
            Ink::Knob => self.color_brush(self.theme.knob),
            Ink::Canvas => self.color_brush(self.theme.canvas_muted),
            Ink::Toast => &d.toast_bg_brush,
            Ink::Rgb([r, g, b]) => self.color_brush([r, g, b, 1.0]),
        }
    }

    unsafe fn draw_panel(&self, panel: &Panel) {
        let Some(tr) = &self.text_res else {
            return;
        };
        let ctx = &self.dev.d2d_context;
        unsafe {
            // Room for the outline, which is centered on the edge.
            let c = panel.card;
            let clip = DipRect::new(c.left - 1.0, c.top - 1.0, c.width() + 2.0, c.height() + 2.0);
            ctx.PushAxisAlignedClip(&to_d2d_rect(clip), D2D1_ANTIALIAS_MODE_ALIASED);
            for shape in &panel.shapes {
                match shape {
                    Shape::Box { rect, radius, fill, stroke } => {
                        let rr = to_rounded(*rect, *radius);
                        if let Some(ink) = fill {
                            ctx.FillRoundedRectangle(&rr, self.ink_brush(*ink));
                        }
                        if let Some((ink, width)) = stroke {
                            ctx.DrawRoundedRectangle(&rr, self.ink_brush(*ink), *width, None);
                        }
                    }
                    Shape::Check { rect, ink } => {
                        let at = |x: f32, y: f32| D2D_POINT_2F { x: rect.left + x, y: rect.top + y };
                        let brush = self.ink_brush(*ink);
                        ctx.DrawLine(at(3.2, 7.2), at(6.0, 10.2), brush, 1.6, None);
                        ctx.DrawLine(at(6.0, 10.2), at(11.0, 4.0), brush, 1.6, None);
                    }
                    Shape::Text { rect, text, style, ink } => {
                        let format = match style {
                            TextStyle::Title => &tr.ui_bold_left,
                            TextStyle::Body => &tr.ui_left,
                            TextStyle::BodyCenter => &tr.ui_center,
                            TextStyle::Small => &tr.small_left,
                            TextStyle::SmallCenter => &tr.small_center,
                        };
                        draw_text(ctx, text, format, *rect, self.ink_brush(*ink), true);
                    }
                    Shape::Input { rect, text, placeholder, cursor, select_all, focused } => {
                        self.draw_text_input(
                            *rect,
                            text,
                            placeholder,
                            *cursor,
                            *select_all,
                            *focused,
                        );
                    }
                }
            }
            ctx.PopAxisAlignedClip();
        }
    }

    /// Content of a single-line text field: text or placeholder, selection and exact caret.
    unsafe fn draw_text_input(
        &self,
        rect: DipRect,
        text: &str,
        placeholder: &str,
        cursor: usize,
        select_all: bool,
        focused: bool,
    ) {
        let Some(tr) = &self.text_res else {
            return;
        };
        let ctx = &self.dev.d2d_context;
        unsafe {
            ctx.PushAxisAlignedClip(&to_d2d_rect(rect), D2D1_ANTIALIAS_MODE_ALIASED);
            let caret = |x: f32| {
                ctx.DrawLine(
                    D2D_POINT_2F { x, y: rect.top + 5.0 },
                    D2D_POINT_2F { x, y: rect.bottom - 5.0 },
                    &self.dev.brushes.accent_border_brush,
                    1.5,
                    None,
                );
            };
            if text.is_empty() {
                draw_text(ctx, placeholder, &tr.ui_left, rect, &self.dev.brushes.text_muted_brush, true);
                if focused {
                    caret(rect.left + 1.0);
                }
            } else {
                let wide: Vec<u16> = text.encode_utf16().collect();
                let mut caret_x = 0.0_f32;
                let mut total_w = 0.0_f32;
                if let Ok(tl) =
                    tr.factory.CreateTextLayout(&wide, &tr.ui_left, 10_000.0, rect.height())
                {
                    let utf16_cursor: u32 =
                        text.chars().take(cursor).map(|c| c.len_utf16() as u32).sum();
                    let mut px = 0.0f32;
                    let mut py = 0.0f32;
                    let mut hm = Default::default();
                    if tl.HitTestTextPosition(utf16_cursor, false, &mut px, &mut py, &mut hm).is_ok()
                    {
                        caret_x = px;
                    }
                    let mut metrics = Default::default();
                    if tl.GetMetrics(&mut metrics).is_ok() {
                        total_w = metrics.widthIncludingTrailingWhitespace;
                    }
                }
                let scroll_x = (caret_x - (rect.width() - 4.0).max(20.0)).max(0.0);
                if select_all && focused {
                    let selection = DipRect::new(
                        rect.left,
                        rect.top + 4.0,
                        (total_w - scroll_x).clamp(4.0, rect.width()),
                        rect.height() - 8.0,
                    );
                    ctx.FillRoundedRectangle(&to_rounded(selection, 3.0), &self.dev.brushes.accent_fill_brush);
                }
                let shifted = DipRect::new(
                    rect.left - scroll_x,
                    rect.top,
                    (rect.width() + scroll_x + 40.0).max(100.0),
                    rect.height(),
                );
                draw_text(ctx, text, &tr.ui_left, shifted, &self.dev.brushes.text_brush, false);
                if focused && !select_all {
                    caret((rect.left + caret_x - scroll_x).clamp(rect.left + 1.0, rect.right - 1.0));
                }
            }
            ctx.PopAxisAlignedClip();
        }
    }

    unsafe fn draw_info_hud(
        &self,
        top_offset_dip: f32,
        current_path: Option<&Path>,
        meta: &ImageMeta,
        transform: ViewTransform,
        ratings: &HashMap<PathBuf, ImageRatingMeta>,
        anim_frame_info: Option<(usize, usize)>,
        histogram: Option<&HistogramData>,
    ) {
        let Some(tr) = &self.text_res else {
            return;
        };
        let ctx = &self.dev.d2d_context;

        let mut lines: Vec<String> = Vec::with_capacity(8);
        let fname = current_path
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Image".to_string());
        if let Some((cur, total)) = anim_frame_info {
            lines.push(format!("{fname}  •  {} [{cur}/{total}]", meta.format_name));
        } else {
            lines.push(format!("{fname}  •  {}", meta.format_name));
        }

        let (disp_w, disp_h) = transform.effective_dimensions(meta.natural_width, meta.natural_height);
        let mp = (f64::from(disp_w) * f64::from(disp_h)) / 1_000_000.0;
        let size_str = format_file_size(meta.file_size_bytes);
        lines.push(format!("{disp_w}×{disp_h} ({mp:.1} MP)  •  {size_str}"));

        if let Some(ref date) = meta.date_label {
            lines.push(format!("{}  •  {date}", meta.color_space));
        } else {
            lines.push(meta.color_space.clone());
        }

        let d = &meta.exif_details;
        if let Some(ref cam) = d.camera {
            lines.push(cam.clone());
        }
        if let Some(ref lens) = d.lens {
            lines.push(lens.clone());
        }
        if let Some(exp) = format_exposure_summary(d, "  •  ") {
            lines.push(exp);
        }
        if let Some(p) = current_path
            && let Some(rm) = ratings.get(p)
        {
            let mut st = Vec::new();
            if let Some(stars) = rm.format_stars() {
                st.push(stars);
            }
            if let Some(flag) = rm.format_flag() {
                st.push(flag.to_string());
            }
            if !st.is_empty() {
                lines.push(st.join("  •  "));
            }
            lines.extend(format_label_and_tags(rm));
        }

        let card_w = 272.0;
        let hist_h = if histogram.is_some() { 76.0 } else { 0.0 };
        let line_h = 18.0;
        let card_h = 18.0 + hist_h + (lines.len() as f32) * line_h;
        let card = DipRect::new(14.0, top_offset_dip + 14.0, card_w, card_h);
        let card_rr = to_rounded(card, 8.0);

        unsafe {
            ctx.FillRoundedRectangle(&card_rr, &self.dev.brushes.toast_bg_brush);
            ctx.DrawRoundedRectangle(&card_rr, &self.dev.brushes.border_brush, 1.0, None);

            let mut y = card.top + 10.0;
            if let Some(hist) = histogram {
                let plot = DipRect::new(card.left + 12.0, y, card_w - 24.0, 66.0);
                let plot_rr = to_rounded(plot, 4.0);
                ctx.FillRoundedRectangle(&plot_rr, &self.dev.brushes.badge_bg_brush);
                ctx.DrawRoundedRectangle(&plot_rr, &self.dev.brushes.border_brush, 0.75, None);

                let peak = hist.peak.max(1) as f32;
                let step_x = plot.width() / 255.0;
                let draw_curve = |bins: &[u32; 256], brush: &ID2D1SolidColorBrush, width: f32| {
                    let mut prev_y = plot.bottom - ((bins[0] as f32 / peak).min(1.0) * (plot.height() - 4.0));
                    for i in 1..256 {
                        let nx = plot.left + (i as f32) * step_x;
                        let px = plot.left + ((i - 1) as f32) * step_x;
                        let ny = plot.bottom - ((bins[i] as f32 / peak).min(1.0) * (plot.height() - 4.0));
                        ctx.DrawLine(
                            D2D_POINT_2F { x: px, y: prev_y },
                            D2D_POINT_2F { x: nx, y: ny },
                            brush,
                            width,
                            None,
                        );
                        prev_y = ny;
                    }
                };
                draw_curve(&hist.b, &self.dev.brushes.hist_b_brush, 1.0);
                draw_curve(&hist.g, &self.dev.brushes.hist_g_brush, 1.0);
                draw_curve(&hist.r, &self.dev.brushes.hist_r_brush, 1.0);
                draw_curve(&hist.luma, &self.dev.brushes.hist_luma_brush, 1.15);

                y += hist_h;
            }

            for (i, line) in lines.iter().enumerate() {
                let brush = if i == 0 {
                    &self.dev.brushes.text_brush
                } else {
                    &self.dev.brushes.text_muted_brush
                };
                draw_text(
                    ctx,
                    line,
                    &tr.small_left,
                    DipRect::new(card.left + 12.0, y, card_w - 24.0, line_h),
                    brush,
                    true,
                );
                y += line_h;
            }
        }
    }

    unsafe fn draw_tooltip(
        &self,
        client_w_dip: f32,
        client_h_dip: f32,
        tip: &TooltipState,
    ) {
        let Some(tr) = &self.text_res else {
            return;
        };
        let ctx = &self.dev.d2d_context;
        let w = ((tip.text.chars().count() as f32) * 6.6 + 18.0)
            .clamp(56.0, (client_w_dip - 16.0).max(56.0));
        let h = 24.0;
        let x = (tip.anchor_x_dip - w * 0.5).clamp(8.0, (client_w_dip - w - 8.0).max(8.0));
        let y = if tip.below {
            (tip.anchor_y_dip + 6.0).min((client_h_dip - h - 8.0).max(4.0))
        } else {
            (tip.anchor_y_dip - h - 6.0).max(4.0)
        };
        let rect = DipRect::new(x, y, w, h);
        let rr = to_rounded(rect, 5.0);
        unsafe {
            ctx.FillRoundedRectangle(&rr, &self.dev.brushes.toast_bg_brush);
            ctx.DrawRoundedRectangle(&rr, &self.dev.brushes.border_brush, 1.0, None);
            draw_text(ctx, &tip.text, &tr.small_center, rect, &self.dev.brushes.text_brush, true);
        }
    }
}

unsafe fn draw_text(
    ctx: &ID2D1DeviceContext,
    text: &str,
    format: &IDWriteTextFormat,
    rect: DipRect,
    brush: &ID2D1SolidColorBrush,
    clip: bool,
) {
    let wide: Vec<u16> = text.encode_utf16().collect();
    let opts = if clip {
        D2D1_DRAW_TEXT_OPTIONS_CLIP
    } else {
        D2D1_DRAW_TEXT_OPTIONS_NONE
    };
    unsafe {
        ctx.DrawText(
            &wide,
            format,
            &to_d2d_rect(rect),
            brush,
            opts,
            DWRITE_MEASURING_MODE_NATURAL,
        );
    }
}

/// Crisp DPI-independent Fluent vector stroke icons for the top toolbar.
unsafe fn draw_toolbar_icon(
    ctx: &ID2D1DeviceContext,
    icon: ToolbarIcon,
    rect: DipRect,
    brush: &ID2D1SolidColorBrush,
) {
    let cx = (rect.left + rect.right) * 0.5;
    let cy = (rect.top + rect.bottom) * 0.5;
    let stroke = 1.4_f32;
    let pt = |x: f32, y: f32| D2D_POINT_2F { x, y };

    unsafe {
        match icon {
            ToolbarIcon::Prev => {
                ctx.DrawLine(pt(cx + 6.0, cy), pt(cx - 6.0, cy), brush, stroke, None);
                ctx.DrawLine(pt(cx - 1.0, cy - 5.0), pt(cx - 6.0, cy), brush, stroke, None);
                ctx.DrawLine(pt(cx - 1.0, cy + 5.0), pt(cx - 6.0, cy), brush, stroke, None);
            }
            ToolbarIcon::Next => {
                ctx.DrawLine(pt(cx - 6.0, cy), pt(cx + 6.0, cy), brush, stroke, None);
                ctx.DrawLine(pt(cx + 1.0, cy - 5.0), pt(cx + 6.0, cy), brush, stroke, None);
                ctx.DrawLine(pt(cx + 1.0, cy + 5.0), pt(cx + 6.0, cy), brush, stroke, None);
            }
            ToolbarIcon::RotateCcw => {
                let r = 5.5;
                ctx.DrawEllipse(
                    &D2D1_ELLIPSE {
                        point: pt(cx, cy + 1.0),
                        radiusX: r,
                        radiusY: r,
                    },
                    brush,
                    stroke,
                    None,
                );
                // Arrowhead top-left
                ctx.DrawLine(pt(cx - 5.5, cy - 4.5), pt(cx - 5.5, cy - 0.5), brush, stroke, None);
                ctx.DrawLine(pt(cx - 5.5, cy - 0.5), pt(cx - 1.5, cy - 0.5), brush, stroke, None);
            }
            ToolbarIcon::RotateCw => {
                let r = 5.5;
                ctx.DrawEllipse(
                    &D2D1_ELLIPSE {
                        point: pt(cx, cy + 1.0),
                        radiusX: r,
                        radiusY: r,
                    },
                    brush,
                    stroke,
                    None,
                );
                // Arrowhead top-right
                ctx.DrawLine(pt(cx + 5.5, cy - 4.5), pt(cx + 5.5, cy - 0.5), brush, stroke, None);
                ctx.DrawLine(pt(cx + 5.5, cy - 0.5), pt(cx + 1.5, cy - 0.5), brush, stroke, None);
            }
            ToolbarIcon::FlipH => {
                // Vertical axis + mirrored triangles
                ctx.DrawLine(pt(cx, cy - 6.5), pt(cx, cy + 6.5), brush, stroke, None);
                ctx.DrawLine(pt(cx - 2.5, cy - 4.5), pt(cx - 7.0, cy + 4.5), brush, stroke, None);
                ctx.DrawLine(pt(cx - 7.0, cy + 4.5), pt(cx - 2.5, cy + 4.5), brush, stroke, None);
                ctx.DrawLine(pt(cx - 2.5, cy - 4.5), pt(cx - 2.5, cy + 4.5), brush, stroke, None);
                ctx.DrawLine(pt(cx + 2.5, cy - 4.5), pt(cx + 7.0, cy + 4.5), brush, stroke, None);
                ctx.DrawLine(pt(cx + 7.0, cy + 4.5), pt(cx + 2.5, cy + 4.5), brush, stroke, None);
                ctx.DrawLine(pt(cx + 2.5, cy - 4.5), pt(cx + 2.5, cy + 4.5), brush, stroke, None);
            }
            ToolbarIcon::FlipV => {
                // Horizontal axis + mirrored triangles
                ctx.DrawLine(pt(cx - 6.5, cy), pt(cx + 6.5, cy), brush, stroke, None);
                ctx.DrawLine(pt(cx - 4.5, cy - 2.5), pt(cx + 4.5, cy - 7.0), brush, stroke, None);
                ctx.DrawLine(pt(cx + 4.5, cy - 7.0), pt(cx + 4.5, cy - 2.5), brush, stroke, None);
                ctx.DrawLine(pt(cx - 4.5, cy - 2.5), pt(cx + 4.5, cy - 2.5), brush, stroke, None);
                ctx.DrawLine(pt(cx - 4.5, cy + 2.5), pt(cx + 4.5, cy + 7.0), brush, stroke, None);
                ctx.DrawLine(pt(cx + 4.5, cy + 7.0), pt(cx + 4.5, cy + 2.5), brush, stroke, None);
                ctx.DrawLine(pt(cx - 4.5, cy + 2.5), pt(cx + 4.5, cy + 2.5), brush, stroke, None);
            }
            ToolbarIcon::Fit => {
                // Four corner brackets
                let s = 6.0;
                let k = 3.2;
                ctx.DrawLine(pt(cx - s, cy - s), pt(cx - s + k, cy - s), brush, stroke, None);
                ctx.DrawLine(pt(cx - s, cy - s), pt(cx - s, cy - s + k), brush, stroke, None);
                ctx.DrawLine(pt(cx + s, cy - s), pt(cx + s - k, cy - s), brush, stroke, None);
                ctx.DrawLine(pt(cx + s, cy - s), pt(cx + s, cy - s + k), brush, stroke, None);
                ctx.DrawLine(pt(cx - s, cy + s), pt(cx - s + k, cy + s), brush, stroke, None);
                ctx.DrawLine(pt(cx - s, cy + s), pt(cx - s, cy + s - k), brush, stroke, None);
                ctx.DrawLine(pt(cx + s, cy + s), pt(cx + s - k, cy + s), brush, stroke, None);
                ctx.DrawLine(pt(cx + s, cy + s), pt(cx + s, cy + s - k), brush, stroke, None);
            }
            ToolbarIcon::Zoom100 => {
                // "1:1" vector glyph
                ctx.DrawLine(pt(cx - 4.5, cy - 4.5), pt(cx - 4.5, cy + 4.5), brush, stroke, None);
                ctx.DrawLine(pt(cx + 4.5, cy - 4.5), pt(cx + 4.5, cy + 4.5), brush, stroke, None);
                ctx.FillRectangle(&D2D_RECT_F { left: cx - 0.8, top: cy - 3.0, right: cx + 0.8, bottom: cy - 1.4 }, brush);
                ctx.FillRectangle(&D2D_RECT_F { left: cx - 0.8, top: cy + 1.4, right: cx + 0.8, bottom: cy + 3.0 }, brush);
            }
            ToolbarIcon::Checkerboard => {
                let s = 5.5;
                ctx.DrawRectangle(
                    &D2D_RECT_F { left: cx - s, top: cy - s, right: cx + s, bottom: cy + s },
                    brush,
                    1.1,
                    None,
                );
                ctx.FillRectangle(&D2D_RECT_F { left: cx - s, top: cy - s, right: cx, bottom: cy }, brush);
                ctx.FillRectangle(&D2D_RECT_F { left: cx, top: cy, right: cx + s, bottom: cy + s }, brush);
            }
            ToolbarIcon::RawDemosaic => {
                // Sensor Bayer 2x2 grid badge
                let s = 6.0;
                ctx.DrawRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F { left: cx - s, top: cy - s, right: cx + s, bottom: cy + s },
                        radiusX: 2.0,
                        radiusY: 2.0,
                    },
                    brush,
                    1.2,
                    None,
                );
                ctx.DrawLine(pt(cx, cy - s), pt(cx, cy + s), brush, 1.0, None);
                ctx.DrawLine(pt(cx - s, cy), pt(cx + s, cy), brush, 1.0, None);
                ctx.FillEllipse(&D2D1_ELLIPSE { point: pt(cx - 3.0, cy - 3.0), radiusX: 1.4, radiusY: 1.4 }, brush);
                ctx.FillEllipse(&D2D1_ELLIPSE { point: pt(cx + 3.0, cy + 3.0), radiusX: 1.4, radiusY: 1.4 }, brush);
            }
            ToolbarIcon::Gallery => {
                // Main frame + 3 thumbnail squares below (matching ImageGlass gallery icon!)
                ctx.DrawRectangle(
                    &D2D_RECT_F { left: cx - 6.5, top: cy - 6.0, right: cx + 6.5, bottom: cy + 1.0 },
                    brush,
                    1.2,
                    None,
                );
                for dx in [-4.5_f32, 0.0, 4.5] {
                    ctx.FillRectangle(
                        &D2D_RECT_F { left: cx + dx - 1.5, top: cy + 3.0, right: cx + dx + 1.5, bottom: cy + 6.0 },
                        brush,
                    );
                }
            }
            ToolbarIcon::Browse => {
                // Label with a hole, hanging to the left
                let tag = [(-6.5_f32, 0.0_f32), (-2.5, -4.5), (6.5, -4.5), (6.5, 4.5), (-2.5, 4.5)];
                for (i, (x, y)) in tag.iter().enumerate() {
                    let (to_x, to_y) = tag[(i + 1) % tag.len()];
                    ctx.DrawLine(pt(cx + x, cy + y), pt(cx + to_x, cy + to_y), brush, stroke, None);
                }
                let hole = D2D1_ELLIPSE { point: pt(cx - 1.5, cy), radiusX: 1.5, radiusY: 1.5 };
                ctx.FillEllipse(&hole, brush);
            }
            ToolbarIcon::Filter => {
                // Crisp minimal funnel icon
                ctx.DrawLine(pt(cx - 6.5, cy - 5.5), pt(cx + 6.5, cy - 5.5), brush, stroke, None);
                ctx.DrawLine(pt(cx - 6.5, cy - 5.5), pt(cx - 1.8, cy + 0.5), brush, stroke, None);
                ctx.DrawLine(pt(cx + 6.5, cy - 5.5), pt(cx + 1.8, cy + 0.5), brush, stroke, None);
                ctx.DrawLine(pt(cx - 1.8, cy + 0.5), pt(cx - 1.8, cy + 5.5), brush, stroke, None);
                ctx.DrawLine(pt(cx + 1.8, cy + 0.5), pt(cx + 1.8, cy + 4.2), brush, stroke, None);
                ctx.DrawLine(pt(cx - 1.8, cy + 5.5), pt(cx + 1.8, cy + 4.2), brush, stroke, None);
            }
            ToolbarIcon::Sort => {
                // Down arrow beside lines of growing length
                ctx.DrawLine(pt(cx - 4.0, cy - 5.5), pt(cx - 4.0, cy + 5.5), brush, stroke, None);
                ctx.DrawLine(pt(cx - 6.5, cy + 3.0), pt(cx - 4.0, cy + 5.5), brush, stroke, None);
                ctx.DrawLine(pt(cx - 1.5, cy + 3.0), pt(cx - 4.0, cy + 5.5), brush, stroke, None);
                for (dy, len) in [(-4.5_f32, 3.0_f32), (0.0, 4.75), (4.5, 6.5)] {
                    ctx.DrawLine(pt(cx + 0.5, cy + dy), pt(cx + 0.5 + len, cy + dy), brush, stroke, None);
                }
            }
            ToolbarIcon::Overview => {
                // 3x3 grid of cards
                for dy in [-5.0_f32, 0.0, 5.0] {
                    for dx in [-5.0_f32, 0.0, 5.0] {
                        ctx.FillRectangle(
                            &D2D_RECT_F {
                                left: cx + dx - 1.7,
                                top: cy + dy - 1.7,
                                right: cx + dx + 1.7,
                                bottom: cy + dy + 1.7,
                            },
                            brush,
                        );
                    }
                }
            }
            ToolbarIcon::Library => {
                // Books on a shelf, the last one leaning
                for (x, top) in [(-6.0_f32, -5.5_f32), (-2.6, -3.5)] {
                    ctx.DrawRectangle(
                        &D2D_RECT_F {
                            left: cx + x,
                            top: cy + top,
                            right: cx + x + 3.0,
                            bottom: cy + 5.5,
                        },
                        brush,
                        1.2,
                        None,
                    );
                }
                let book = [(1.6_f32, -4.6_f32), (4.2, -5.4), (7.2, 4.7), (4.6, 5.5)];
                for (i, (x, y)) in book.iter().enumerate() {
                    let (to_x, to_y) = book[(i + 1) % book.len()];
                    ctx.DrawLine(pt(cx + x, cy + y), pt(cx + to_x, cy + to_y), brush, 1.2, None);
                }
            }
            ToolbarIcon::Reveal => {
                // Box with external top-right arrow
                ctx.DrawLine(pt(cx - 5.5, cy - 4.0), pt(cx - 5.5, cy + 5.5), brush, stroke, None);
                ctx.DrawLine(pt(cx - 5.5, cy + 5.5), pt(cx + 4.5, cy + 5.5), brush, stroke, None);
                ctx.DrawLine(pt(cx - 5.5, cy - 4.0), pt(cx - 0.5, cy - 4.0), brush, stroke, None);
                ctx.DrawLine(pt(cx + 4.5, cy + 5.5), pt(cx + 4.5, cy + 0.5), brush, stroke, None);
                ctx.DrawLine(pt(cx - 1.0, cy + 1.0), pt(cx + 6.0, cy - 6.0), brush, stroke, None);
                ctx.DrawLine(pt(cx + 1.5, cy - 6.0), pt(cx + 6.0, cy - 6.0), brush, stroke, None);
                ctx.DrawLine(pt(cx + 6.0, cy - 6.0), pt(cx + 6.0, cy - 1.5), brush, stroke, None);
            }
            ToolbarIcon::OpenFile => {
                // Clean minimal folder outline
                ctx.DrawLine(pt(cx - 7.0, cy - 5.0), pt(cx - 1.5, cy - 5.0), brush, stroke, None);
                ctx.DrawLine(pt(cx - 1.5, cy - 5.0), pt(cx + 0.5, cy - 3.0), brush, stroke, None);
                ctx.DrawLine(pt(cx + 0.5, cy - 3.0), pt(cx + 7.0, cy - 3.0), brush, stroke, None);
                ctx.DrawLine(pt(cx + 7.0, cy - 3.0), pt(cx + 7.0, cy + 5.5), brush, stroke, None);
                ctx.DrawLine(pt(cx + 7.0, cy + 5.5), pt(cx - 7.0, cy + 5.5), brush, stroke, None);
                ctx.DrawLine(pt(cx - 7.0, cy + 5.5), pt(cx - 7.0, cy - 5.0), brush, stroke, None);
            }
            ToolbarIcon::Menu => {
                // Hamburger 3 lines
                for dy in [-4.5_f32, 0.0, 4.5] {
                    ctx.DrawLine(pt(cx - 6.5, cy + dy), pt(cx + 6.5, cy + dy), brush, stroke, None);
                }
            }
        }
    }
}

/// Composes centered local texture coordinates -> exact D4 orientation/flip -> camera pan/zoom -> viewport.
pub fn build_canvas_matrix(
    camera: &CanvasCamera,
    transform: ViewTransform,
    viewport: ViewportRect,
) -> Matrix3x2 {
    let orient = Matrix3x2 {
        M11: f32::from(transform.m11),
        M12: f32::from(transform.m12),
        M21: f32::from(transform.m21),
        M22: f32::from(transform.m22),
        M31: 0.0,
        M32: 0.0,
    };

    let (vcx, vcy) = viewport.center();
    let zoom = camera.zoom as f32;
    let scale = Matrix3x2 {
        M11: zoom,
        M12: 0.0,
        M21: 0.0,
        M22: zoom,
        M31: 0.0,
        M32: 0.0,
    };
    let cam = Matrix3x2::translation(-(camera.center_x as f32), -(camera.center_y as f32))
        * scale
        * Matrix3x2::translation(vcx as f32, vcy as f32);

    orient * cam
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::folder::FilterOption;
    use crate::core::ui::{FilterMenuHit, FilterMenuState};

    /// What a frame refers to, for tests that care about a few parts only.
    #[derive(Default)]
    struct Scene {
        camera: CanvasCamera,
        config: AppConfig,
        items: Vec<PathBuf>,
        index: FolderIndex,
        filter: GalleryFilter,
        panels: Vec<Panel>,
        search_bar: SearchBarState,
        ratings: HashMap<PathBuf, ImageRatingMeta>,
        gallery_state: GalleryState,
    }

    impl Scene {
        fn params<'a>(&'a self, toolbar: &'a ToolbarLayout) -> RenderFrameParams<'a> {
            RenderFrameParams {
                camera: &self.camera,
                transform: ViewTransform::IDENTITY,
                img_tex_size: None,
                img_has_alpha: false,
                view: BackgroundView::Viewing,
                config: &self.config,
                show_toolbar: true,
                show_gallery: false,
                toolbar,
                hovered_toolbar: None,
                gallery_items: &self.items,
                gallery_total_count: self.items.len(),
                index: &self.index,
                gallery_filter: &self.filter,
                panels: &self.panels,
                search_bar: &self.search_bar,
                active_folder_index: Some(0),
                ratings: &self.ratings,
                gallery_state: &self.gallery_state,
                info_hud_visible: false,
                current_path: None,
                current_meta: None,
                anim_frame_info: None,
                histogram: None,
                tooltip: None,
                interactive_motion: false,
                status_hint: None,
                suppress_empty_prompt: true,
                overview: None,
                compared: None,
            }
        }
    }

    #[test]
    fn live_resize_reallocates_at_most_once_then_fits_exactly() {
        let monitor = || (1920, 1200);
        let mut buffer = (1000, 700);
        let mut reallocations = 0;
        for step in 0..400_u32 {
            let size = (900 + step * 2, 600 + step);
            if let Some(b) = plan_back_buffer(buffer, size, true, monitor) {
                buffer = b;
                reallocations += 1;
            }
            assert!(buffer.0 >= size.0 && buffer.1 >= size.1);
        }
        assert_eq!(reallocations, 1);
        assert_eq!(plan_back_buffer(buffer, (800, 600), true, monitor), None);
        // Windows may span monitors.
        assert_eq!(
            plan_back_buffer(buffer, (3000, 600), true, monitor),
            Some((3000, 1200))
        );
        assert_eq!(
            plan_back_buffer(buffer, (800, 600), false, monitor),
            Some((800, 600))
        );
        assert_eq!(plan_back_buffer((800, 600), (800, 600), false, monitor), None);
    }

    #[test]
    fn live_resize_keeps_buffers_until_it_ends() {
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_POPUP,
        };
        unsafe {
            // Never shown.
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!("imgview-test"),
                WS_POPUP,
                0,
                0,
                400,
                300,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            let mut r = D2DRenderer::new(hwnd, 96.0, &AppConfig::default(), BackgroundView::Viewing).unwrap();
            let buffer = |r: &D2DRenderer| {
                let desc = r.dev.swap_chain.as_ref().unwrap().GetDesc1().unwrap();
                (desc.Width, desc.Height)
            };
            assert_eq!(buffer(&r), (400, 300));
            r.resize(500, 320, true).unwrap();
            let grown = buffer(&r);
            assert!(grown.0 >= 500 && grown.1 >= 320);
            r.resize(350, 280, true).unwrap();
            assert_eq!(buffer(&r), grown);
            assert_eq!(r.client_size_px(), (350, 280));
            assert!(r.has_spare_buffer());
            r.resize(350, 280, false).unwrap();
            assert_eq!(buffer(&r), (350, 280));
            assert!(!r.has_spare_buffer());
            drop(r);
            DestroyWindow(hwnd).unwrap();
        }
    }

    #[test]
    fn headless_d2d_uploads_and_renders_rotated_flipped_image() {
        unsafe {
            let d3d_device = create_d3d11_device().expect("D3D11 device");
            let dxgi_device: IDXGIDevice = d3d_device.cast().unwrap();
            let d2d_factory: ID2D1Factory1 =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).unwrap();
            let d2d_device = d2d_factory.CreateDevice(&dxgi_device).unwrap();
            let ctx = d2d_device
                .CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)
                .unwrap();

            let target_props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                colorContext: std::mem::ManuallyDrop::new(None),
            };
            let target = ctx
                .CreateBitmap(D2D_SIZE_U { width: 100, height: 100 }, None, 0, &target_props)
                .unwrap();
            ctx.SetTarget(&target);

            let mut src_pixels = Vec::with_capacity(40 * 10 * 4);
            for _y in 0..10 {
                for x in 0..40 {
                    if x < 20 {
                        src_pixels.extend_from_slice(&[0, 0, 255, 255]); // Red
                    } else {
                        src_pixels.extend_from_slice(&[255, 0, 0, 255]); // Blue
                    }
                }
            }
            let src_bmp =
                upload_bgra_to_d2d_bitmap(&d3d_device, &ctx, 40, 10, &src_pixels, false).unwrap();

            let mut vt = ViewTransform::IDENTITY;
            vt.rotate_cw();
            let (ew, eh) = vt.effective_dimensions(40, 10);
            let vp = ViewportRect {
                x: 0.0,
                y: 0.0,
                width: 100.0,
                height: 100.0,
            };
            let mut cam = CanvasCamera::default();
            cam.fit_to_viewport(ew, eh, vp);

            ctx.BeginDraw();
            ctx.Clear(Some(&rgba(0.0, 0.0, 0.0, 1.0)));
            let mat = build_canvas_matrix(&cam, vt, vp);
            ctx.SetTransform(&mat);
            let src_rect = D2D_RECT_F {
                left: 0.0,
                top: 0.0,
                right: 40.0,
                bottom: 10.0,
            };
            let dst_rect = D2D_RECT_F {
                left: -20.0,
                top: -5.0,
                right: 20.0,
                bottom: 5.0,
            };
            ctx.DrawBitmap(
                &src_bmp,
                Some(&dst_rect),
                1.0,
                D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                Some(&src_rect),
                None,
            );
            ctx.EndDraw(None, None).unwrap();

            let staging_props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                bitmapOptions: D2D1_BITMAP_OPTIONS_CPU_READ | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                colorContext: std::mem::ManuallyDrop::new(None),
            };
            let staging = ctx
                .CreateBitmap(D2D_SIZE_U { width: 100, height: 100 }, None, 0, &staging_props)
                .unwrap();
            staging.CopyFromBitmap(None, &target, None).unwrap();
            let mapped = staging.Map(D2D1_MAP_OPTIONS_READ).unwrap();
            let slice = std::slice::from_raw_parts(mapped.bits, (mapped.pitch * 100) as usize);

            let top_off = (20 * mapped.pitch + 50 * 4) as usize;
            assert_eq!(slice[top_off + 2], 255);
            assert_eq!(slice[top_off], 0);
            let bot_off = (80 * mapped.pitch + 50 * 4) as usize;
            assert_eq!(slice[bot_off], 255);
            assert_eq!(slice[bot_off + 2], 0);
            let side_off = (50 * mapped.pitch + 5 * 4) as usize;
            assert_eq!(slice[side_off], 0);
            assert_eq!(slice[side_off + 2], 0);

            staging.Unmap().unwrap();
        }
    }

    #[test]
    fn d2d_clear_resources_and_dxgi_trim_reclaim_evicted_textures() {
        unsafe {
            let d3d_device = create_d3d11_device().expect("D3D11 device");
            let dxgi_device: IDXGIDevice = d3d_device.cast().unwrap();
            let dxgi_device3: Option<IDXGIDevice3> = dxgi_device.cast().ok();
            let d2d_factory: ID2D1Factory1 =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).unwrap();
            let d2d_device = d2d_factory.CreateDevice(&dxgi_device).unwrap();
            let ctx = d2d_device
                .CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)
                .unwrap();

            let (w, h) = (1024u32, 1024u32);
            let buf = vec![0x80u8; (w as usize) * (h as usize) * 4];
            let bmp = upload_bgra_to_d2d_bitmap(&d3d_device, &ctx, w, h, &buf, false).unwrap();
            drop(bmp);
            d2d_device.ClearResources(0);
            let _ = ctx.Flush(None, None);
            if let Some(dxgi3) = dxgi_device3 {
                dxgi3.Trim();
            }
        }
    }

    /// Renderer drawing into an offscreen bitmap instead of a window.
    fn headless_renderer(w_px: u32, h_px: u32, dpi: f32) -> (D2DRenderer, ID2D1Bitmap1) {
        unsafe {
            let d3d_device = create_d3d11_device().expect("D3D11 device");
            let dxgi_device: IDXGIDevice = d3d_device.cast().unwrap();
            let dxgi_device3: Option<IDXGIDevice3> = dxgi_device.cast().ok();
            let d2d_factory: ID2D1Factory1 =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).unwrap();
            let d2d_device = d2d_factory.CreateDevice(&dxgi_device).unwrap();
            let d2d_context = d2d_device
                .CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)
                .unwrap();
            d2d_context.SetDpi(dpi, dpi);

            let target_props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: dpi,
                dpiY: dpi,
                bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                colorContext: std::mem::ManuallyDrop::new(None),
            };
            let target = d2d_context
                .CreateBitmap(D2D_SIZE_U { width: w_px, height: h_px }, None, 0, &target_props)
                .unwrap();
            d2d_context.SetTarget(&target);

            let dev = DeviceResources {
                brushes: Brushes::new(&d2d_context).unwrap(),
                d3d_device,
                dxgi_device3,
                _d2d_factory: d2d_factory,
                d2d_device,
                d2d_context,
                swap_chain: None,
                buffer_px: (0, 0),
                target_bitmap: Some(target.clone()),
                checker_brush: None,
            };

            let renderer = D2DRenderer {
                hwnd: HWND(std::ptr::null_mut()),
                dev: DevSlot(Some(dev)),
                current_key: None,
                current_image: None,
                vram_cache: HashMap::new(),
                vram_lru: VecDeque::new(),
                vram_bytes: 0,
                evicted_bytes_since_trim: 0,
                thumb_cache: HashMap::new(),
                thumb_use_tick: std::cell::Cell::new(0),
                overview_thumbs: HashMap::new(),
                compared_images: HashMap::new(),
                overview_thumb_bytes: 0,
                text_res: None,
                themes: ThemeCache::default(),
                theme: Theme::new(&AppConfig::default(), BackgroundView::Viewing),
                width_px: w_px,
                height_px: h_px,
                dpi,
            };
            (renderer, target)
        }
    }

    fn save_png(renderer: &D2DRenderer, target: &ID2D1Bitmap1, out_path: &str) {
        let (w_px, h_px, dpi) = (renderer.width_px, renderer.height_px, renderer.dpi);
        if let Some(parent) = Path::new(out_path).parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        unsafe {
            let staging_props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: dpi,
                dpiY: dpi,
                bitmapOptions: D2D1_BITMAP_OPTIONS_CPU_READ | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                colorContext: std::mem::ManuallyDrop::new(None),
            };
            let staging = renderer
                .dev
                .d2d_context
                .CreateBitmap(D2D_SIZE_U { width: w_px, height: h_px }, None, 0, &staging_props)
                .unwrap();
            staging.CopyFromBitmap(None, target, None).unwrap();
            let mapped = staging.Map(D2D1_MAP_OPTIONS_READ).unwrap();
            let mut rgba_out = vec![0u8; (w_px as usize) * (h_px as usize) * 4];
            for y in 0..(h_px as usize) {
                let src_row = std::slice::from_raw_parts(
                    mapped.bits.add(y * mapped.pitch as usize),
                    (w_px as usize) * 4,
                );
                let dst_row = &mut rgba_out[y * (w_px as usize) * 4..(y + 1) * (w_px as usize) * 4];
                for (s, d) in src_row.chunks_exact(4).zip(dst_row.chunks_exact_mut(4)) {
                    d[0] = s[2];
                    d[1] = s[1];
                    d[2] = s[0];
                    d[3] = 255;
                }
            }
            staging.Unmap().unwrap();
            let img = image::RgbaImage::from_raw(w_px, h_px, rgba_out).unwrap();
            img.save(out_path).expect("save UI snapshot png");
        }
    }

    #[test]
    fn headless_ui_renders_filter_dropdown_and_search_bar() {
        let (mut renderer, target) = headless_renderer(1280, 800, 96.0);

        let mut img_bgra = vec![0u8; 640 * 400 * 4];
        for y in 0..400usize {
            for x in 0..640usize {
                let o = (y * 640 + x) * 4;
                img_bgra[o] = ((x * 200) / 640 + 30) as u8;
                img_bgra[o + 1] = ((y * 180) / 400 + 40) as u8;
                img_bgra[o + 2] = 90;
                img_bgra[o + 3] = 255;
            }
        }
        let _ = renderer.upload_progressive_frame(640, 400, &img_bgra, false);

        let items = vec![
            PathBuf::from("1L3A0076.CR3"),
            PathBuf::from("1L3A0550.CR3"),
            PathBuf::from("DSC00910.ARW"),
            PathBuf::from("DSC05828.JPG"),
        ];
        for (idx, p) in items.iter().enumerate() {
            let mut tbgra = vec![0u8; 80 * 56 * 4];
            for px in tbgra.chunks_exact_mut(4) {
                px[0] = (60 + idx * 45) as u8;
                px[1] = (100 + idx * 25) as u8;
                px[2] = (160 - idx * 20) as u8;
                px[3] = 255;
            }
            let _ = renderer.upload_thumbnail(&DecodedThumbnail {
                path: p.clone(),
                width: 80,
                height: 56,
                bgra: tbgra,
                has_alpha: false,
            });
        }

        let mut ratings = HashMap::new();
        ratings.insert(items[0].clone(), ImageRatingMeta { rating: 5, pick_label: PICK_ACCEPTED, ..Default::default() });
        ratings.insert(items[1].clone(), ImageRatingMeta { rating: 4, pick_label: PICK_ACCEPTED, ..Default::default() });
        ratings.insert(items[2].clone(), ImageRatingMeta { rating: 0, pick_label: PICK_REJECTED, ..Default::default() });

        let mut filter = GalleryFilter::default();
        filter.toggle(FilterOption::Accepted);
        filter.toggle(FilterOption::Star4);
        filter.toggle(FilterOption::Star5);
        filter.toggle(FilterOption::RawFiles);
        filter.toggle(FilterOption::Label(1));
        filter.toggle_tag("Subjects/Owl");

        let filter_menu = FilterMenuState {
            open: true,
            hovered_hit: Some(FilterMenuHit::Toggle(FilterOption::JpegFiles)),
        };
        let mut search_bar = SearchBarState::default();
        search_bar.open_and_focus();
        search_bar.insert_str("1L3A \".cr3\"");

        let config = AppConfig::default();
        let toolbar = crate::core::ui::compute_toolbar_layout(
            1280.0, true, true, true, false, true, true, false, true, true, false, &[],
        );
        let layout =
            crate::core::ui::compute_filter_menu_layout(&toolbar, 1280.0, 720.0, true);
        let panels = vec![crate::core::paint::filter_menu_panel(
            &layout,
            &filter,
            &filter_menu,
            &config,
            (2, 9),
        )];
        let mut camera = CanvasCamera::default();
        camera.fit_to_viewport(640, 400, renderer.canvas_viewport_px(true, true));
        let scene = Scene {
            camera,
            config,
            items: items[..2].to_vec(),
            filter,
            panels,
            search_bar,
            ratings,
            ..Scene::default()
        };
        let outcome = renderer
            .render(&RenderFrameParams {
                img_tex_size: Some((640, 400)),
                show_gallery: true,
                hovered_toolbar: Some(ToolbarIcon::Filter),
                gallery_total_count: 9,
                current_path: Some(&items[0]),
                ..scene.params(&toolbar)
            })
            .expect("headless UI render");
        assert_eq!(outcome, RenderOutcome::Ok);
        save_snapshot(&renderer, &target, "filter");
    }

    /// Set `IMGVIEW_SNAPSHOTS` to a folder to look at what the tests draw.
    fn save_snapshot(renderer: &D2DRenderer, target: &ID2D1Bitmap1, name: &str) {
        if let Ok(dir) = std::env::var("IMGVIEW_SNAPSHOTS") {
            save_png(renderer, target, &format!("{dir}/{name}.png"));
        }
    }

    #[test]
    fn headless_settings_render_in_every_theme() {
        use crate::core::app::AppCore;
        use crate::core::config::{AccentColor, CanvasBackground};
        use crate::core::settings::SettingsTab;
        use crate::core::theme::InterfaceTheme;

        let looks = [
            (InterfaceTheme::Dark, CanvasBackground::Dark, AccentColor::Blue),
            (InterfaceTheme::Light, CanvasBackground::White, AccentColor::Orange),
            (InterfaceTheme::Black, CanvasBackground::PureBlack, AccentColor::Teal),
            (InterfaceTheme::Gray, CanvasBackground::MidGray, AccentColor::Silver),
            (InterfaceTheme::MatchBackground, CanvasBackground::Custom, AccentColor::Custom),
        ];
        for (i, (interface_theme, canvas_background, accent_color)) in looks.into_iter().enumerate() {
            let (w, h) = if i == 1 { (560, 420) } else { (1100, 760) };
            let (mut renderer, target) = headless_renderer(w, h, 96.0);
            let config = AppConfig {
                interface_theme,
                canvas_background,
                accent_color,
                ..AppConfig::default()
            };
            let mut core = AppCore::new(config.clone(), Default::default(), None, false);
            let mut scene = Scene { config, ..Scene::default() };
            let toolbar = core.toolbar_layout(w as f32);
            for tab in SettingsTab::ALL {
                core.settings.open = true;
                core.settings.tab = tab;
                scene.panels = core.panels(w as f32, h as f32);
                let outcome = renderer
                    .render(&RenderFrameParams {
                        show_gallery: true,
                        suppress_empty_prompt: false,
                        ..scene.params(&toolbar)
                    })
                    .expect("headless settings render");
                assert_eq!(outcome, RenderOutcome::Ok);
                save_snapshot(&renderer, &target, &format!("settings_{i}_{tab:?}"));
            }
        }
    }

    /// Draws the folder overview at several window sizes. 
    #[test]
    fn headless_overview_renders_grid_selection_and_bar() {
        use crate::core::config::CanvasBackground;
        use crate::core::overview::{status_text, OverviewBar, OverviewGrid, OverviewState};
        use crate::core::thumbnails::decode_overview_thumbnail;
        use crate::core::ui::compute_overview_toolbar_layout;

        let real: Vec<PathBuf> = std::fs::read_dir("test_assets")
            .map(|d| d.flatten().map(|e| e.path()).collect())
            .unwrap_or_default();
        let (dark, white) = (CanvasBackground::Dark, CanvasBackground::White);
        for (name, w, h, dpi, size, filenames, canvas_background) in [
            ("default", 1280u32, 800u32, 96.0f32, 1u8, true, dark),
            ("large_hidpi", 2560, 1440, 144.0, 3, true, CanvasBackground::MidGray),
            ("narrow", 420, 600, 96.0, 0, false, dark),
            ("on_white", 800, 600, 96.0, 1, true, white),
        ] {
            let (mut renderer, target) = headless_renderer(w, h, dpi);
            let (cw, ch) = renderer.client_size_dip();
            let cfg = AppConfig {
                overview_card_size: size,
                canvas_background,
                ..Default::default()
            };
            let mut items = real.clone();
            items.extend((items.len()..300).map(|i| PathBuf::from(format!("IMG_{i:04}.jpg"))));
            let grid = OverviewGrid::new(0.0, cw, ch, TOOLBAR_HEIGHT_DIP, size, items.len(), false);
            let dim = grid.thumb_dim(dpi);
            for p in &real {
                if let Some(t) = decode_overview_thumbnail(p, dim) {
                    renderer.upload_overview_thumbnail(&t, dim).unwrap();
                    assert!(renderer.has_overview_thumbnail(p, dim));
                    assert!(!renderer.has_overview_thumbnail(p, dim + 1));
                }
            }
            let mut ratings = HashMap::new();
            for (i, p) in items.iter().enumerate().take(12) {
                let pick_label = [0, PICK_REJECTED, PICK_ACCEPTED][i % 3];
                ratings.insert(p.clone(), ImageRatingMeta { rating: (i % 6) as u8, pick_label, ..Default::default() });
            }
            let mut state = OverviewState::open_at(&items, Some(9), &grid);
            state.scroll_y_dip = 0.0;
            state.click(&items, 1, true, false);
            state.click(&items, 4, true, false);
            state.click(&items, 5, true, false);
            state.move_cursor(&items, &grid, crate::core::overview::CursorMove::Right, true, false);
            state.hovered = Some(OverviewHit::Card { index: 2, on_check: true });
            let selected = state.selected_count();
            let scene = Scene { config: cfg, items, ratings, ..Scene::default() };
            let toolbar = compute_overview_toolbar_layout(cw, false, false, false, &[]);
            let total = scene.items.len();
            let outcome = renderer
                .render(&RenderFrameParams {
                    view: BackgroundView::Overview,
                    overview: Some(OverviewFrame {
                        state: &state,
                        grid,
                        bar: OverviewBar::new(cw, ch, selected, total, size),
                        status: status_text((selected, 0), total, (total, 0), 0),
                        empty_text: "".into(),
                        show_names: filenames,
                        dim_all_rejected: false,
                    }),
                    ..scene.params(&toolbar)
                })
                .expect("headless overview render");
            assert_eq!(outcome, RenderOutcome::Ok);
            save_snapshot(&renderer, &target, &format!("overview_{name}"));
            if let Some(p) = real.first() {
                renderer.evict_path(p);
                assert!(!renderer.has_overview_thumbnail(p, 1));
            }
            renderer.clear_overview_thumbnails();
            assert_eq!(renderer.overview_thumb_bytes, 0);
        }
    }

    #[test]
    fn overview_thumbnails_stay_within_their_budget() {
        let (mut renderer, _target) = headless_renderer(64, 64, 96.0);
        let bytes = 1024 * 1024 * 4;
        for i in 0..60 {
            let thumb = DecodedThumbnail {
                path: PathBuf::from(format!("{i}.jpg")),
                width: 1024,
                height: 1024,
                bgra: vec![0; bytes],
                has_alpha: false,
            };
            renderer.upload_overview_thumbnail(&thumb, 512).unwrap();
            // Uploading the same image again replaces it.
            renderer.upload_overview_thumbnail(&thumb, 512).unwrap();
            assert!(renderer.overview_thumb_bytes <= MAX_OVERVIEW_THUMB_BYTES);
            assert_eq!(renderer.overview_thumb_bytes, renderer.overview_thumbs.len() * bytes);
        }
        assert!(renderer.has_overview_thumbnail(Path::new("59.jpg"), 512));
        assert!(!renderer.has_overview_thumbnail(Path::new("0.jpg"), 512));
        assert!(renderer.thumb_cache.is_empty(), "the strip's cache is separate");
    }
}

use crate::core::cache::CacheKey;
use crate::core::canvas::{CanvasCamera, ViewTransform, ViewportRect};
use crate::core::config::{
    AccentColor, AppConfig, CanvasBackground, DoubleClickAction, TrackpadZoomModifier,
    WheelBehavior,
};
use crate::core::decode::{downscale_bgra_box, DecodeMode, ImageMeta, MAX_GPU_TEXTURE_DIM};
use crate::core::folder::{FilterOption, GalleryFilter};
use crate::core::histogram::HistogramData;
use crate::core::metadata::{ImageRatingMeta, PICK_ACCEPTED, PICK_REJECTED};
use crate::core::overview::{check_rect, OverviewFrame, OverviewHit, OVERVIEW_BAR_HEIGHT_DIP};
use crate::core::thumbnails::DecodedThumbnail;
use crate::core::ui::{
    compute_filter_menu_layout, compute_search_bar_layout, compute_settings_layout,
    compute_sort_menu_layout, sort_menu_footer,
    fill_rect_cover, fit_rect_inside, format_exposure_summary, ordered_titlebar_fields,
    truncate_middle, DipRect, FilterMenuHit, FilterMenuState, GalleryItemLayout, GalleryState, SearchBarState, SortMenuState,
    SettingsHit, SettingsState, SettingsTab, ToolbarIcon, ToolbarLayout, TooltipState, GALLERY_HEIGHT_DIP,
    SEARCH_BAR_HEIGHT_DIP, SEPARATORS, TITLEBAR_ROW_H_DIP, TITLEBAR_ROW_PITCH_DIP,
    TOOLBAR_HEIGHT_DIP,
};
use crate::platform::linux::menu::{PopupMenu, PopupMenuItem};
use bytemuck::{Pod, Zeroable};
use glyphon::{
    Attrs, Buffer, Cache, Color as GlyphonColor, Family, FontSystem, Metrics, Resolution, Shaping,
    SwashCache, TextArea, TextAtlas, TextBounds, TextRenderer, Viewport, Weight,
};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use wgpu::util::DeviceExt;
use winit::event_loop::ActiveEventLoop;
use winit::window::Window;

const MAX_VRAM_CACHE_BYTES: usize = 400 * 1024 * 1024;
const MAX_VRAM_TEXTURES: usize = 16;
const MAX_VRAM_THUMBNAILS: usize = 1024;
const MAX_OVERVIEW_THUMB_BYTES: usize = 192 * 1024 * 1024;

const COL_BORDER: [f32; 4] = [0.225, 0.230, 0.260, 1.0];
const COL_HOVER: [f32; 4] = [0.24, 0.25, 0.29, 1.0];
const COL_BADGE_BG: [f32; 4] = [0.06, 0.06, 0.08, 0.80];
const COL_GREEN: [f32; 4] = [0.20, 0.78, 0.46, 0.95];
const COL_RED: [f32; 4] = [0.90, 0.30, 0.32, 0.95];
const COL_MUTED: [f32; 4] = [0.62, 0.65, 0.70, 1.0];
const TXT_PRIMARY: [u8; 4] = [230, 235, 242, 255];
const TXT_MUTED: [u8; 4] = [158, 166, 178, 255];
const TXT_GOLD: [u8; 4] = [250, 199, 56, 255];

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct ImageUniforms {
    /// (surface_w, surface_h, tex_w, tex_h)
    dims: [f32; 4],
    /// (vp_x, vp_y, vp_w, vp_h) in physical px
    viewport: [f32; 4],
    /// (cam_cx, cam_cy, zoom, interp_mode: 0=nearest, 1=linear, 2=bicubic)
    camera: [f32; 4],
    /// (m11, m12, m21, m22) D4 transform
    orient: [f32; 4],
    /// (draw_checker, surface_is_srgb, _pad, _pad)
    flags: [f32; 4],
    /// Configured canvas background in sRGB (linearized alongside output when `surface_is_srgb`).
    bg_color: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct RectInstance {
    /// (x, y, w, h) in physical px
    rect: [f32; 4],
    /// (clip_l, clip_t, clip_r, clip_b) in physical px
    clip: [f32; 4],
    fill: [f32; 4],
    border: [f32; 4],
    /// (radius_px, border_w_px, surface_is_srgb, _pad)
    params: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct ThumbUniforms {
    /// (surface_w, surface_h, _pad, _pad)
    surface: [f32; 4],
    /// (x, y, w, h) in physical px
    rect: [f32; 4],
    /// (clip_l, clip_t, clip_r, clip_b) in physical px
    clip: [f32; 4],
    /// (surface_is_srgb, _pad, _pad, _pad)
    flags: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct UiGlobals {
    surface_size: [f32; 2],
    _pad: [f32; 2],
}

const IMAGE_WGSL: &str = r#"
struct ImageUniforms {
    dims: vec4<f32>,
    viewport: vec4<f32>,
    camera: vec4<f32>,
    orient: vec4<f32>,
    flags: vec4<f32>,
    bg_color: vec4<f32>,
};

@group(0) @binding(0) var<uniform> u: ImageUniforms;
@group(0) @binding(1) var img_tex: texture_2d<f32>;
@group(0) @binding(2) var samp_linear: sampler;
@group(0) @binding(3) var samp_nearest: sampler;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> VsOut {
    let corners = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(1.0, 1.0),
        vec2<f32>(0.0, 1.0),
    );
    let c = corners[vid];
    let px = vec2<f32>(
        u.viewport.x + c.x * u.viewport.z,
        u.viewport.y + c.y * u.viewport.w,
    );
    let ndc = vec2<f32>(
        (px.x / u.dims.x) * 2.0 - 1.0,
        1.0 - (px.y / u.dims.y) * 2.0,
    );
    var out: VsOut;
    out.pos = vec4<f32>(ndc, 0.0, 1.0);
    return out;
}

fn srgb_to_linear_channel(c: f32) -> f32 {
    if (c <= 0.04045) {
        return c / 12.92;
    }
    return pow((c + 0.055) / 1.055, 2.4);
}

fn maybe_linearize(rgb: vec3<f32>, is_srgb: f32) -> vec3<f32> {
    if (is_srgb > 0.5) {
        return vec3<f32>(
            srgb_to_linear_channel(rgb.r),
            srgb_to_linear_channel(rgb.g),
            srgb_to_linear_channel(rgb.b),
        );
    }
    return rgb;
}

fn cubic_weight(x: f32) -> f32 {
    let a = -0.5;
    let t = abs(x);
    if (t <= 1.0) {
        return ((a + 2.0) * t - (a + 3.0)) * t * t + 1.0;
    } else if (t < 2.0) {
        return ((a * t - 5.0 * a) * t + 8.0 * a) * t - 4.0 * a;
    }
    return 0.0;
}

fn sample_catmull_rom(tex_px: vec2<f32>, tex_size: vec2<f32>) -> vec4<f32> {
    let base = floor(tex_px - vec2<f32>(0.5));
    let f = (tex_px - vec2<f32>(0.5)) - base;
    let max_i = vec2<i32>(tex_size) - vec2<i32>(1, 1);

    var acc = vec4<f32>(0.0);
    var wsum = 0.0;
    for (var j: i32 = -1; j <= 2; j = j + 1) {
        let wy = cubic_weight(f.y - f32(j));
        let iy = clamp(i32(base.y) + j, 0, max_i.y);
        for (var i: i32 = -1; i <= 2; i = i + 1) {
            let wx = cubic_weight(f.x - f32(i));
            let w = wx * wy;
            let ix = clamp(i32(base.x) + i, 0, max_i.x);
            acc = acc + textureLoad(img_tex, vec2<i32>(ix, iy), 0) * w;
            wsum = wsum + w;
        }
    }
    if (wsum != 0.0) {
        acc = acc / wsum;
    }
    return clamp(acc, vec4<f32>(0.0), vec4<f32>(1.0));
}

@fragment
fn fs_main(@builtin(position) frag_pos: vec4<f32>) -> @location(0) vec4<f32> {
    let vp_center = vec2<f32>(
        u.viewport.x + u.viewport.z * 0.5,
        u.viewport.y + u.viewport.w * 0.5,
    );
    let world = (frag_pos.xy - vp_center) / u.camera.z + vec2<f32>(u.camera.x, u.camera.y);
    // Inverse of row-vector orthogonal D4 matrix is its transpose:
    // x_local = wx * m11 + wy * m12, y_local = wx * m21 + wy * m22
    let local = vec2<f32>(
        world.x * u.orient.x + world.y * u.orient.y,
        world.x * u.orient.z + world.y * u.orient.w,
    );
    let tex_size = vec2<f32>(u.dims.z, u.dims.w);
    let tex_px = local + tex_size * 0.5;
    if (tex_px.x < 0.0 || tex_px.y < 0.0 || tex_px.x > tex_size.x || tex_px.y > tex_size.y) {
        discard;
    }

    let uv = tex_px / tex_size;
    var color: vec4<f32>;
    if (u.camera.w < 0.5) {
        color = textureSampleLevel(img_tex, samp_nearest, uv, 0.0);
    } else if (u.camera.w > 1.5) {
        color = sample_catmull_rom(tex_px, tex_size);
    } else {
        color = textureSampleLevel(img_tex, samp_linear, uv, 0.0);
    }

    var out_rgb = color.rgb;
    if (u.flags.x > 0.5) {
        let cell = (i32(floor(frag_pos.x / 8.0)) + i32(floor(frag_pos.y / 8.0))) & 1;
        let checker = select(
            vec3<f32>(42.0 / 255.0, 42.0 / 255.0, 48.0 / 255.0),
            vec3<f32>(56.0 / 255.0, 56.0 / 255.0, 64.0 / 255.0),
            cell == 0,
        );
        // color.rgb is premultiplied BGRA8
        out_rgb = color.rgb + checker * (1.0 - color.a);
    } else {
        out_rgb = color.rgb + u.bg_color.rgb * (1.0 - color.a);
    }

    return vec4<f32>(maybe_linearize(out_rgb, u.flags.y), 1.0);
}
"#;

const UI_RECT_WGSL: &str = r#"
struct UiGlobals {
    surface_size: vec2<f32>,
    _pad: vec2<f32>,
};

@group(0) @binding(0) var<uniform> g: UiGlobals;

struct VsIn {
    @location(0) rect: vec4<f32>,
    @location(1) clip: vec4<f32>,
    @location(2) fill: vec4<f32>,
    @location(3) border: vec4<f32>,
    @location(4) params: vec4<f32>,
};

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) px: vec2<f32>,
    @location(1) rect: vec4<f32>,
    @location(2) clip: vec4<f32>,
    @location(3) fill: vec4<f32>,
    @location(4) border: vec4<f32>,
    @location(5) params: vec4<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vid: u32, inst: VsIn) -> VsOut {
    let corners = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(1.0, 1.0),
        vec2<f32>(0.0, 1.0),
    );
    let c = corners[vid];
    let pad = 1.5;
    let x = inst.rect.x - pad + c.x * (inst.rect.z + pad * 2.0);
    let y = inst.rect.y - pad + c.y * (inst.rect.w + pad * 2.0);
    let ndc = vec2<f32>(
        (x / g.surface_size.x) * 2.0 - 1.0,
        1.0 - (y / g.surface_size.y) * 2.0,
    );
    var out: VsOut;
    out.pos = vec4<f32>(ndc, 0.0, 1.0);
    out.px = vec2<f32>(x, y);
    out.rect = inst.rect;
    out.clip = inst.clip;
    out.fill = inst.fill;
    out.border = inst.border;
    out.params = inst.params;
    return out;
}

fn srgb_to_linear_channel(c: f32) -> f32 {
    if (c <= 0.04045) {
        return c / 12.92;
    }
    return pow((c + 0.055) / 1.055, 2.4);
}

fn maybe_linearize(rgb: vec3<f32>, is_srgb: f32) -> vec3<f32> {
    if (is_srgb > 0.5) {
        return vec3<f32>(
            srgb_to_linear_channel(rgb.r),
            srgb_to_linear_channel(rgb.g),
            srgb_to_linear_channel(rgb.b),
        );
    }
    return rgb;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    if (in.px.x < in.clip.x || in.px.y < in.clip.y || in.px.x > in.clip.z || in.px.y > in.clip.w) {
        discard;
    }
    let half = in.rect.zw * 0.5;
    let center = in.rect.xy + half;
    let radius = min(in.params.x, min(half.x, half.y));
    let q = abs(in.px - center) - (half - vec2<f32>(radius));
    let dist = length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - radius;

    let outer_alpha = clamp(0.5 - dist, 0.0, 1.0);
    if (outer_alpha <= 0.001) {
        discard;
    }

    let bw = in.params.y;
    var color = in.fill;
    if (bw > 0.01 && in.border.a > 0.001) {
        let inner_alpha = clamp(0.5 - (dist + bw), 0.0, 1.0);
        let fill_a = in.fill.a * inner_alpha;
        let border_a = in.border.a * (outer_alpha - inner_alpha);
        let out_a = fill_a + border_a;
        if (out_a <= 0.001) {
            discard;
        }
        let fill_rgb = maybe_linearize(in.fill.rgb, in.params.z);
        let border_rgb = maybe_linearize(in.border.rgb, in.params.z);
        return vec4<f32>(fill_rgb * fill_a + border_rgb * border_a, out_a);
    }

    color.a = color.a * outer_alpha;
    return vec4<f32>(maybe_linearize(color.rgb, in.params.z) * color.a, color.a);
}
"#;

const THUMB_WGSL: &str = r#"
struct ThumbUniforms {
    surface: vec4<f32>,
    rect: vec4<f32>,
    clip: vec4<f32>,
    flags: vec4<f32>,
};

@group(0) @binding(0) var<uniform> u: ThumbUniforms;
@group(0) @binding(1) var tex: texture_2d<f32>;
@group(0) @binding(2) var samp: sampler;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) px: vec2<f32>,
    @location(1) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> VsOut {
    let corners = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(1.0, 1.0),
        vec2<f32>(0.0, 1.0),
    );
    let c = corners[vid];
    let px = vec2<f32>(u.rect.x + c.x * u.rect.z, u.rect.y + c.y * u.rect.w);
    let ndc = vec2<f32>(
        (px.x / u.surface.x) * 2.0 - 1.0,
        1.0 - (px.y / u.surface.y) * 2.0,
    );
    var out: VsOut;
    out.pos = vec4<f32>(ndc, 0.0, 1.0);
    out.px = px;
    out.uv = c;
    return out;
}

fn srgb_to_linear_channel(c: f32) -> f32 {
    if (c <= 0.04045) {
        return c / 12.92;
    }
    return pow((c + 0.055) / 1.055, 2.4);
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    if (in.px.x < u.clip.x || in.px.y < u.clip.y || in.px.x > u.clip.z || in.px.y > u.clip.w) {
        discard;
    }
    let col = textureSampleLevel(tex, samp, in.uv, 0.0);
    if (u.flags.x > 0.5) {
        return vec4<f32>(
            srgb_to_linear_channel(col.r),
            srgb_to_linear_channel(col.g),
            srgb_to_linear_channel(col.b),
            col.a,
        );
    }
    return col;
}
"#;

struct CachedGpuEntry {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    meta: ImageMeta,
    vram_bytes: usize,
    width: u32,
    height: u32,
}

struct CachedThumbEntry {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    bind_group: wgpu::BindGroup,
    uniform_buf: wgpu::Buffer,
    width: u32,
    height: u32,
    has_alpha: bool,
}

/// Sharper thumbnail for the folder overview, kept apart from the strip's so that opening the
/// overview never evicts anything normal viewing relies on.
struct OverviewThumb {
    entry: CachedThumbEntry,
    /// Longest side it was decoded for.
    dim: u32,
    bytes: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CardHighlight {
    None,
    /// Keyboard cursor of the overview.
    Cursor,
    /// Active image of the strip, selected image of the overview.
    Accent,
}

/// Where the parts of a card go; later layers cover earlier ones.
struct CardLayers<'a> {
    rects: &'a mut Vec<RectInstance>,
    thumbs: &'a mut Vec<(PathBuf, ThumbUniforms)>,
    overlay: &'a mut Vec<RectInstance>,
    texts: &'a mut Vec<TextSpec>,
}

/// What all cards of one frame have in common.
struct CardFrame<'a> {
    config: &'a AppConfig,
    scale: f32,
    surface_px: [f32; 2],
    is_srgb: f32,
}

struct TextSpec {
    text: String,
    rect: DipRect,
    clip: DipRect,
    font_size_dip: f32,
    color: [u8; 4],
    bold: bool,
    center_h: bool,
    center_v: bool,
}

pub struct RenderFrameParams<'a> {
    pub camera: &'a CanvasCamera,
    pub transform: ViewTransform,
    pub img_has_alpha: bool,
    pub config: &'a AppConfig,
    pub show_toolbar: bool,
    pub show_gallery: bool,
    pub toolbar: &'a ToolbarLayout,
    pub hovered_toolbar: Option<ToolbarIcon>,
    pub gallery_items: &'a [PathBuf],
    pub gallery_total_count: usize,
    pub gallery_filter: &'a GalleryFilter,
    pub filter_menu: &'a FilterMenuState,
    pub sort_menu: &'a SortMenuState,
    pub search_bar: &'a SearchBarState,
    pub active_folder_index: Option<usize>,
    pub ratings: &'a HashMap<PathBuf, ImageRatingMeta>,
    pub gallery_state: &'a GalleryState,
    pub settings: &'a SettingsState,
    pub info_hud_visible: bool,
    pub current_path: Option<&'a Path>,
    pub current_meta: Option<&'a ImageMeta>,
    pub anim_frame_info: Option<(usize, usize)>,
    pub histogram: Option<&'a HistogramData>,
    pub toast_message: Option<&'a str>,
    pub tooltip: Option<&'a TooltipState>,
    pub popup_menu: Option<&'a PopupMenu>,
    pub interactive_motion: bool,
    pub status_hint: Option<&'a str>,
    pub suppress_empty_prompt: bool,
    /// Set while the folder overview covers the canvas and gallery strip.
    pub overview: Option<OverviewFrame<'a>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderOutcome {
    Ok,
    NeedsRedraw,
}

pub struct WgpuRenderer {
    instance: wgpu::Instance,
    surface: wgpu::Surface<'static>,
    surface_config: wgpu::SurfaceConfiguration,
    surface_is_srgb: bool,
    device: wgpu::Device,
    queue: wgpu::Queue,
    max_tex_dim: u32,
    backend_name: &'static str,

    sampler_linear: wgpu::Sampler,
    sampler_nearest: wgpu::Sampler,

    image_bgl: wgpu::BindGroupLayout,
    image_pipeline: wgpu::RenderPipeline,
    image_uniform_buf: wgpu::Buffer,
    current_image_bg: Option<wgpu::BindGroup>,

    ui_globals_buf: wgpu::Buffer,
    ui_globals_bg: wgpu::BindGroup,
    ui_rect_pipeline: wgpu::RenderPipeline,
    ui_rect_buf: Option<wgpu::Buffer>,
    ui_rect_cap: usize,

    thumb_bgl: wgpu::BindGroupLayout,
    thumb_pipeline: wgpu::RenderPipeline,

    font_system: FontSystem,
    swash_cache: SwashCache,
    _glyphon_cache: Cache,
    viewport: Viewport,
    atlas: TextAtlas,
    text_renderer: TextRenderer,
    /// Draws the overview's texts below menus and dialogs. Created when first needed.
    overview_text_renderer: Option<TextRenderer>,

    current_key: Option<CacheKey>,
    /// `(texture, view, width, height, owned_ephemeral)`: `owned_ephemeral` is true only when
    /// no cache (`vram_cache` or `thumb_cache`) shares this texture, allowing safe in-place reuse.
    current_texture: Option<(wgpu::Texture, wgpu::TextureView, u32, u32, bool)>,
    vram_cache: HashMap<CacheKey, CachedGpuEntry>,
    vram_lru: VecDeque<CacheKey>,
    vram_bytes: usize,
    thumb_cache: HashMap<PathBuf, CachedThumbEntry>,
    thumb_lru: VecDeque<PathBuf>,
    overview_thumbs: HashMap<PathBuf, OverviewThumb>,
    /// Oldest first.
    overview_thumb_order: VecDeque<PathBuf>,
    overview_thumb_bytes: usize,

    scale_factor: f32,
    width_px: u32,
    height_px: u32,
    surface_recovery_attempts: u8,
    // Keep Window dropped AFTER wgpu::Surface to prevent driver teardown crashes.
    window: Arc<Window>,
}

fn try_init_backend(
    window: Arc<Window>,
    event_loop: &ActiveEventLoop,
    backends: wgpu::Backends,
) -> Option<(
    wgpu::Instance,
    wgpu::Surface<'static>,
    wgpu::Adapter,
    wgpu::Device,
    wgpu::Queue,
)> {
    let mut desc = wgpu::InstanceDescriptor::new_with_display_handle(Box::new(
        event_loop.owned_display_handle(),
    ));
    desc.backends = backends;
    let instance = wgpu::Instance::new(desc);
    let surface = instance.create_surface(window).ok()?;
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        compatible_surface: Some(&surface),
        force_fallback_adapter: false,
        apply_limit_buckets: false,
    }))
    .or_else(|_| {
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::LowPower,
            compatible_surface: Some(&surface),
            force_fallback_adapter: false,
            apply_limit_buckets: false,
        }))
    })
    .ok()?;

    let adapter_limits = adapter.limits();
    let mut limits = wgpu::Limits::downlevel_webgl2_defaults().using_resolution(adapter_limits.clone());
    limits.max_texture_dimension_2d = adapter_limits.max_texture_dimension_2d.min(MAX_GPU_TEXTURE_DIM);
    limits.max_buffer_size = adapter_limits.max_buffer_size;

    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("imgview-device"),
        required_features: wgpu::Features::empty(),
        required_limits: limits,
        ..Default::default()
    }))
    .ok()?;

    Some((instance, surface, adapter, device, queue))
}

fn pick_surface_format(formats: &[wgpu::TextureFormat]) -> (wgpu::TextureFormat, bool) {
    // Prefer non-sRGB BGRA/RGBA so uploaded sRGB bytes and UI colors match Direct2D gamma identically.
    for preferred in [
        wgpu::TextureFormat::Bgra8Unorm,
        wgpu::TextureFormat::Rgba8Unorm,
    ] {
        if formats.contains(&preferred) {
            return (preferred, false);
        }
    }
    for preferred in [
        wgpu::TextureFormat::Bgra8UnormSrgb,
        wgpu::TextureFormat::Rgba8UnormSrgb,
    ] {
        if formats.contains(&preferred) {
            return (preferred, true);
        }
    }
    let fmt = formats.first().copied().unwrap_or(wgpu::TextureFormat::Bgra8Unorm);
    (fmt, fmt.is_srgb())
}

fn write_bgra_texture(queue: &wgpu::Queue, tex: &wgpu::Texture, width: u32, height: u32, bgra: &[u8]) {
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: tex,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        bgra,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(width.saturating_mul(4)),
            rows_per_image: Some(height),
        },
        wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
    );
}

fn upload_bgra_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    width: u32,
    height: u32,
    bgra: &[u8],
    label: &str,
) -> (wgpu::Texture, wgpu::TextureView) {
    let tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Bgra8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::COPY_DST
            | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    write_bgra_texture(queue, &tex, width, height, bgra);
    let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
    (tex, view)
}

fn measure_text_width_dip(
    font_system: &mut FontSystem,
    scale: f32,
    text: &str,
    font_size_dip: f32,
) -> f32 {
    if text.is_empty() {
        return 0.0;
    }
    let font_px = (font_size_dip * scale).max(8.0);
    let line_px = (font_px * 1.3).ceil();
    let mut buf = Buffer::new(font_system, Metrics::new(font_px, line_px));
    buf.set_size(Some(100_000.0), Some(line_px * 2.0));
    buf.set_text(text, &Attrs::new().family(Family::SansSerif), Shaping::Advanced, None);
    buf.shape_until_scroll(font_system, false);
    let w_px = buf
        .layout_runs()
        .next()
        .map(|run| {
            let glyph_end = run.glyphs.last().map_or(0.0, |g| g.x + g.w);
            run.line_w.max(glyph_end)
        })
        .unwrap_or(0.0);
    w_px / scale.max(0.5)
}

impl WgpuRenderer {
    pub fn new(window: Arc<Window>, event_loop: &ActiveEventLoop) -> Result<Self, String> {
        // Primary: Vulkan. Deterministic fallback: OpenGL / GLES.
        let (instance, surface, adapter, device, queue, backend_name) =
            if let Some((i, s, a, d, q)) =
                try_init_backend(Arc::clone(&window), event_loop, wgpu::Backends::VULKAN)
            {
                (i, s, a, d, q, "Vulkan")
            } else if let Some((i, s, a, d, q)) =
                try_init_backend(Arc::clone(&window), event_loop, wgpu::Backends::GL)
            {
                (i, s, a, d, q, "OpenGL")
            } else {
                return Err("Failed to initialize Vulkan or OpenGL GPU backend".to_string());
            };

        let size = window.inner_size();
        let width_px = size.width.max(1);
        let height_px = size.height.max(1);
        let scale_factor = window.scale_factor() as f32;

        let caps = surface.get_capabilities(&adapter);
        let (swapchain_format, surface_is_srgb) = pick_surface_format(&caps.formats);
        let alpha_mode = if caps.alpha_modes.contains(&wgpu::CompositeAlphaMode::Opaque) {
            wgpu::CompositeAlphaMode::Opaque
        } else {
            caps.alpha_modes
                .first()
                .copied()
                .unwrap_or(wgpu::CompositeAlphaMode::Auto)
        };
        let surface_config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format: swapchain_format,
            width: width_px,
            height: height_px,
            present_mode: wgpu::PresentMode::Fifo,
            alpha_mode,
            view_formats: vec![],
            desired_maximum_frame_latency: 2,
            color_space: wgpu::SurfaceColorSpace::Auto,
        };
        surface.configure(&device, &surface_config);

        let max_tex_dim = device.limits().max_texture_dimension_2d.min(MAX_GPU_TEXTURE_DIM);

        let sampler_linear = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            ..Default::default()
        });
        let sampler_nearest = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Nearest,
            min_filter: wgpu::FilterMode::Nearest,
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            ..Default::default()
        });

        // Image pipeline
        let image_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("img-bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        multisampled: false,
                        view_dimension: wgpu::TextureViewDimension::D2,
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::NonFiltering),
                    count: None,
                },
            ],
        });
        let image_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("image-wgsl"),
            source: wgpu::ShaderSource::Wgsl(IMAGE_WGSL.into()),
        });
        let image_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("img-pl"),
            bind_group_layouts: &[Some(&image_bgl)],
            immediate_size: 0,
        });
        let image_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("img-pipeline"),
            layout: Some(&image_pl),
            vertex: wgpu::VertexState {
                module: &image_shader,
                entry_point: Some("vs_main"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &image_shader,
                entry_point: Some("fs_main"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: swapchain_format,
                    blend: Some(wgpu::BlendState::REPLACE),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });
        let image_uniform_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("img-uniform"),
            contents: bytemuck::bytes_of(&ImageUniforms::zeroed()),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });

        // UI rect pipeline
        let ui_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("ui-bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let ui_globals_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("ui-globals"),
            contents: bytemuck::bytes_of(&UiGlobals {
                surface_size: [width_px as f32, height_px as f32],
                _pad: [0.0; 2],
            }),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
        let ui_globals_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("ui-globals-bg"),
            layout: &ui_bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: ui_globals_buf.as_entire_binding(),
            }],
        });
        let ui_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("ui-rect-wgsl"),
            source: wgpu::ShaderSource::Wgsl(UI_RECT_WGSL.into()),
        });
        let ui_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("ui-pl"),
            bind_group_layouts: &[Some(&ui_bgl)],
            immediate_size: 0,
        });
        let ui_rect_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("ui-rect-pipeline"),
            layout: Some(&ui_pl),
            vertex: wgpu::VertexState {
                module: &ui_shader,
                entry_point: Some("vs_main"),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<RectInstance>() as u64,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &wgpu::vertex_attr_array![
                        0 => Float32x4,
                        1 => Float32x4,
                        2 => Float32x4,
                        3 => Float32x4,
                        4 => Float32x4
                    ],
                })],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &ui_shader,
                entry_point: Some("fs_main"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: swapchain_format,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });

        // Thumbnail pipeline
        let thumb_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("thumb-bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        multisampled: false,
                        view_dimension: wgpu::TextureViewDimension::D2,
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let thumb_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("thumb-wgsl"),
            source: wgpu::ShaderSource::Wgsl(THUMB_WGSL.into()),
        });
        let thumb_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("thumb-pl"),
            bind_group_layouts: &[Some(&thumb_bgl)],
            immediate_size: 0,
        });
        let thumb_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("thumb-pipeline"),
            layout: Some(&thumb_pl),
            vertex: wgpu::VertexState {
                module: &thumb_shader,
                entry_point: Some("vs_main"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &thumb_shader,
                entry_point: Some("fs_main"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: swapchain_format,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });

        let font_system = FontSystem::new();
        let swash_cache = SwashCache::new();
        let glyphon_cache = Cache::new(&device);
        let viewport = Viewport::new(&device, &glyphon_cache);
        let mut atlas = TextAtlas::new(&device, &queue, &glyphon_cache, swapchain_format);
        let text_renderer = TextRenderer::new(
            &mut atlas,
            &device,
            wgpu::MultisampleState::default(),
            None,
        );

        Ok(Self {
            instance,
            surface,
            surface_config,
            surface_is_srgb,
            device,
            queue,
            max_tex_dim,
            backend_name,
            sampler_linear,
            sampler_nearest,
            image_bgl,
            image_pipeline,
            image_uniform_buf,
            current_image_bg: None,
            ui_globals_buf,
            ui_globals_bg,
            ui_rect_pipeline,
            ui_rect_buf: None,
            ui_rect_cap: 0,
            thumb_bgl,
            thumb_pipeline,
            font_system,
            swash_cache,
            _glyphon_cache: glyphon_cache,
            viewport,
            atlas,
            text_renderer,
            overview_text_renderer: None,
            current_key: None,
            current_texture: None,
            vram_cache: HashMap::new(),
            vram_lru: VecDeque::new(),
            vram_bytes: 0,
            thumb_cache: HashMap::new(),
            thumb_lru: VecDeque::new(),
            overview_thumbs: HashMap::new(),
            overview_thumb_order: VecDeque::new(),
            overview_thumb_bytes: 0,
            scale_factor,
            width_px,
            height_px,
            surface_recovery_attempts: 0,
            window,
        })
    }

    pub fn set_scale_factor(&mut self, scale: f32) {
        self.scale_factor = scale.max(0.5);
    }

    fn configure_surface(&mut self, width_px: u32, height_px: u32) {
        self.width_px = width_px;
        self.height_px = height_px;
        self.surface_config.width = width_px;
        self.surface_config.height = height_px;
        self.surface.configure(&self.device, &self.surface_config);
        self.queue.write_buffer(
            &self.ui_globals_buf,
            0,
            bytemuck::bytes_of(&UiGlobals {
                surface_size: [width_px as f32, height_px as f32],
                _pad: [0.0; 2],
            }),
        );
    }

    pub fn resize(&mut self, width_px: u32, height_px: u32) {
        if width_px == 0 || height_px == 0 {
            return;
        }
        self.surface_recovery_attempts = 0;
        self.configure_surface(width_px, height_px);
    }

    pub fn client_size_dip(&self) -> (f32, f32) {
        let s = self.scale_factor.max(0.5);
        (self.width_px as f32 / s, self.height_px as f32 / s)
    }

    pub fn toolbar_height_px(&self, toolbar_visible: bool) -> f32 {
        if toolbar_visible {
            (TOOLBAR_HEIGHT_DIP * self.scale_factor).round()
        } else {
            0.0
        }
    }

    pub fn gallery_height_px(&self, gallery_visible: bool) -> f32 {
        if gallery_visible {
            (GALLERY_HEIGHT_DIP * self.scale_factor).round()
        } else {
            0.0
        }
    }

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

    fn make_image_bind_group(&self, view: &wgpu::TextureView) -> wgpu::BindGroup {
        self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("img-bg"),
            layout: &self.image_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.image_uniform_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&self.sampler_linear),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::Sampler(&self.sampler_nearest),
                },
            ],
        })
    }

    fn maybe_downscale_to_limit(&self, width: u32, height: u32, bgra: &[u8]) -> (u32, u32, Option<Vec<u8>>) {
        let max_d = self.max_tex_dim;
        if width <= max_d && height <= max_d {
            return (width, height, None);
        }
        let scale = (f64::from(max_d) / f64::from(width))
            .min(f64::from(max_d) / f64::from(height));
        let nw = ((f64::from(width) * scale).floor() as u32).clamp(1, max_d);
        let nh = ((f64::from(height) * scale).floor() as u32).clamp(1, max_d);
        (nw, nh, Some(downscale_bgra_box(width, height, bgra, nw, nh)))
    }

    pub fn clear_thumbnails(&mut self) {
        self.thumb_cache.clear();
        self.thumb_lru.clear();
    }

    pub fn clear_image(&mut self) {
        self.current_key = None;
        self.current_texture = None;
        self.current_image_bg = None;
    }

    pub fn trim_for_minimize(&mut self) {
        let keep_key = self.current_key.clone();
        if let Some(ref keep) = keep_key {
            let stale: Vec<CacheKey> = self
                .vram_cache
                .keys()
                .filter(|k| *k != keep)
                .cloned()
                .collect();
            for k in stale {
                if let Some(entry) = self.vram_cache.remove(&k) {
                    self.vram_bytes = self.vram_bytes.saturating_sub(entry.vram_bytes);
                }
            }
            self.vram_lru.retain(|k| k == keep);
        } else {
            self.vram_cache.clear();
            self.vram_lru.clear();
            self.vram_bytes = 0;
        }
        self.thumb_cache.clear();
        self.thumb_lru.clear();
        self.clear_overview_thumbnails();
    }

    pub fn upload_ephemeral_frame(&mut self, width: u32, height: u32, bgra: &[u8]) -> (u32, u32) {
        let (w, h, scaled) = self.maybe_downscale_to_limit(width, height, bgra);
        let src = scaled.as_deref().unwrap_or(bgra);
        if let Some((ref tex, _, cw, ch, true)) = self.current_texture
            && cw == w
            && ch == h
            && self.current_image_bg.is_some()
        {
            write_bgra_texture(&self.queue, tex, w, h, src);
            return (w, h);
        }
        let (tex, view) = upload_bgra_texture(&self.device, &self.queue, w, h, src, "anim-frame");
        self.current_image_bg = Some(self.make_image_bind_group(&view));
        self.current_texture = Some((tex, view, w, h, true));
        (w, h)
    }

    pub fn upload_progressive_frame(&mut self, width: u32, height: u32, bgra: &[u8]) -> (u32, u32) {
        let dims = self.upload_ephemeral_frame(width, height, bgra);
        self.current_key = None;
        dims
    }

    /// Key of the full-resolution image on screen (`None` while a preview is shown).
    pub fn current_key(&self) -> Option<&CacheKey> {
        self.current_key.as_ref()
    }

    pub fn has_vram_cached(&self, key: &CacheKey) -> bool {
        self.vram_cache.contains_key(key)
    }

    pub fn activate_vram_cached(&mut self, key: &CacheKey) -> Option<ImageMeta> {
        let entry = self.vram_cache.get(key)?;
        let bg = self.make_image_bind_group(&entry.view);
        let meta = entry.meta.clone();
        self.current_key = Some(key.clone());
        self.current_image_bg = Some(bg);
        self.current_texture = Some((
            entry.texture.clone(),
            entry.view.clone(),
            entry.width,
            entry.height,
            false,
        ));
        self.vram_lru.retain(|k| k != key);
        self.vram_lru.push_back(key.clone());
        Some(meta)
    }

    pub fn evict_path(&mut self, path: &Path) {
        let to_remove: Vec<CacheKey> = self
            .vram_cache
            .keys()
            .filter(|k| k.path == path)
            .cloned()
            .collect();
        for k in to_remove {
            if let Some(entry) = self.vram_cache.remove(&k) {
                self.vram_bytes = self.vram_bytes.saturating_sub(entry.vram_bytes);
            }
            self.vram_lru.retain(|lk| lk != &k);
        }
        // Keep the current pixels on screen until the replacement finishes decoding (matching D2DRenderer).
        if self.current_key.as_ref().is_some_and(|k| k.path == path) {
            self.current_key = None;
        }
        if self.thumb_cache.remove(path).is_some() {
            self.thumb_lru.retain(|p| p != path);
        }
        if let Some(old) = self.overview_thumbs.remove(path) {
            self.overview_thumb_bytes -= old.bytes;
            self.overview_thumb_order.retain(|p| p != path);
        }
    }

    pub fn upload_and_cache(
        &mut self,
        key: CacheKey,
        meta: &ImageMeta,
        bgra: &[u8],
        make_current: bool,
    ) -> (u32, u32) {
        let (w, h, scaled) = self.maybe_downscale_to_limit(meta.texture_width, meta.texture_height, bgra);
        let src = scaled.as_deref().unwrap_or(bgra);
        let (tex, view) = upload_bgra_texture(&self.device, &self.queue, w, h, src, "cached-image");
        let entry_bytes = (w as usize) * (h as usize) * 4;

        if let Some(old) = self.vram_cache.remove(&key) {
            self.vram_bytes = self.vram_bytes.saturating_sub(old.vram_bytes);
            self.vram_lru.retain(|k| k != &key);
        }

        // Pass 1: Evict oldest unprotected FastPreview entries first.
        let mut attempts = self.vram_lru.len();
        while (self.vram_bytes + entry_bytes > MAX_VRAM_CACHE_BYTES
            || self.vram_cache.len() >= MAX_VRAM_TEXTURES)
            && attempts > 0
        {
            attempts -= 1;
            let Some(oldest) = self.vram_lru.pop_front() else {
                break;
            };
            let is_cur = self.current_key.as_ref() == Some(&oldest);
            if (is_cur && !make_current) || oldest.mode == DecodeMode::RawDemosaic {
                self.vram_lru.push_back(oldest);
                continue;
            }
            if let Some(removed) = self.vram_cache.remove(&oldest) {
                self.vram_bytes = self.vram_bytes.saturating_sub(removed.vram_bytes);
            }
        }

        // Pass 2: If still over budget, evict oldest unprotected entries including RawDemosaic
        // so VRAM never grows unboundedly when browsing many RAW files.
        let mut attempts = self.vram_lru.len();
        while (self.vram_bytes + entry_bytes > MAX_VRAM_CACHE_BYTES
            || self.vram_cache.len() >= MAX_VRAM_TEXTURES)
            && attempts > 0
        {
            attempts -= 1;
            let Some(oldest) = self.vram_lru.pop_front() else {
                break;
            };
            let is_cur = self.current_key.as_ref() == Some(&oldest);
            if is_cur && !make_current {
                self.vram_lru.push_back(oldest);
                continue;
            }
            if let Some(removed) = self.vram_cache.remove(&oldest) {
                self.vram_bytes = self.vram_bytes.saturating_sub(removed.vram_bytes);
            }
        }

        if make_current {
            self.current_key = Some(key.clone());
            self.current_image_bg = Some(self.make_image_bind_group(&view));
            self.current_texture = Some((tex.clone(), view.clone(), w, h, false));
        }

        let mut stored_meta = meta.clone();
        stored_meta.texture_width = w;
        stored_meta.texture_height = h;
        self.vram_bytes += entry_bytes;
        self.vram_cache.insert(
            key.clone(),
            CachedGpuEntry {
                texture: tex,
                view,
                meta: stored_meta,
                vram_bytes: entry_bytes,
                width: w,
                height: h,
            },
        );
        self.vram_lru.push_back(key);
        (w, h)
    }

    pub fn has_thumbnail(&self, path: &Path) -> bool {
        self.thumb_cache.contains_key(path)
    }

    pub fn activate_thumbnail_as_preview(&mut self, path: &Path) -> Option<(u32, u32, bool)> {
        let entry = self.thumb_cache.get(path)?;
        let bg = self.make_image_bind_group(&entry.view);
        let tex = entry.texture.clone();
        let view = entry.view.clone();
        let w = entry.width;
        let h = entry.height;
        let has_alpha = entry.has_alpha;
        self.current_key = None;
        self.current_image_bg = Some(bg);
        self.current_texture = Some((tex, view, w, h, false));
        self.thumb_lru.retain(|p| p != path);
        self.thumb_lru.push_back(path.to_path_buf());
        Some((w, h, has_alpha))
    }

    fn make_thumb_entry(&self, thumb: &DecodedThumbnail) -> CachedThumbEntry {
        let (tex, view) = upload_bgra_texture(
            &self.device,
            &self.queue,
            thumb.width,
            thumb.height,
            &thumb.bgra,
            "thumb",
        );
        let uniform_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("thumb-uniform"),
            contents: bytemuck::bytes_of(&ThumbUniforms::zeroed()),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
        let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("thumb-bg"),
            layout: &self.thumb_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: uniform_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&self.sampler_linear),
                },
            ],
        });

        CachedThumbEntry {
            texture: tex,
            view,
            bind_group,
            uniform_buf,
            width: thumb.width,
            height: thumb.height,
            has_alpha: thumb.has_alpha,
        }
    }

    pub fn upload_thumbnail(&mut self, thumb: &DecodedThumbnail) {
        if thumb.width == 0 || thumb.height == 0 {
            return;
        }
        let entry = self.make_thumb_entry(thumb);
        while self.thumb_cache.len() >= MAX_VRAM_THUMBNAILS {
            let Some(oldest) = self.thumb_lru.pop_front() else {
                break;
            };
            self.thumb_cache.remove(&oldest);
        }

        if self.thumb_cache.contains_key(&thumb.path) {
            self.thumb_lru.retain(|p| p != &thumb.path);
        }
        self.thumb_cache.insert(thumb.path.clone(), entry);
        self.thumb_lru.push_back(thumb.path.clone());
    }

    /// Whether an overview thumbnail of at least this decode size is loaded.
    pub fn has_overview_thumbnail(&self, path: &Path, dim: u32) -> bool {
        self.overview_thumbs.get(path).is_some_and(|t| t.dim >= dim)
    }

    pub fn upload_overview_thumbnail(&mut self, thumb: &DecodedThumbnail, dim: u32) {
        if thumb.width == 0 || thumb.height == 0 {
            return;
        }
        let entry = self.make_thumb_entry(thumb);
        let bytes = thumb.width as usize * thumb.height as usize * 4;
        self.overview_thumb_bytes += bytes;
        if let Some(old) = self
            .overview_thumbs
            .insert(thumb.path.clone(), OverviewThumb { entry, dim, bytes })
        {
            self.overview_thumb_bytes -= old.bytes;
            self.overview_thumb_order.retain(|p| p != &thumb.path);
        }
        self.overview_thumb_order.push_back(thumb.path.clone());
        while self.overview_thumb_bytes > MAX_OVERVIEW_THUMB_BYTES
            && let Some(oldest) = self.overview_thumb_order.pop_front()
        {
            if let Some(old) = self.overview_thumbs.remove(&oldest) {
                self.overview_thumb_bytes -= old.bytes;
            }
        }
    }

    /// Marks the thumbnails on screen as recently used, so that new ones do not push them out.
    pub fn touch_overview_thumbnails(&mut self, shown: &[PathBuf]) {
        // Only matters once the budget is nearly used up.
        if self.overview_thumb_bytes < MAX_OVERVIEW_THUMB_BYTES / 2 {
            return;
        }
        let shown: std::collections::HashSet<&PathBuf> =
            shown.iter().filter(|p| self.overview_thumbs.contains_key(*p)).collect();
        self.overview_thumb_order.retain(|p| !shown.contains(p));
        self.overview_thumb_order.extend(shown.into_iter().cloned());
    }

    /// Frees everything the folder overview loaded.
    pub fn clear_overview_thumbnails(&mut self) {
        self.overview_thumbs = HashMap::new();
        self.overview_thumb_order = VecDeque::new();
        self.overview_thumb_bytes = 0;
    }

    /// The thumbnail to draw for `path`. In the overview the strip's small one stands in until
    /// the sharp one is ready.
    fn thumb_entry(&self, path: &Path, overview: bool) -> Option<&CachedThumbEntry> {
        if overview && let Some(t) = self.overview_thumbs.get(path) {
            return Some(&t.entry);
        }
        self.thumb_cache.get(path)
    }

    /// Reads the currently displayed GPU texture back to tightly-packed BGRA8 CPU memory
    /// (respecting `wgpu::COPY_BYTES_PER_ROW_ALIGNMENT = 256` and `device.limits().max_buffer_size`).
    pub fn read_current_image_bgra(&self) -> Option<(u32, u32, Vec<u8>)> {
        let (tex, _, w, h, _) = self.current_texture.as_ref()?;
        let w = *w;
        let h = *h;
        if w == 0 || h == 0 {
            return None;
        }
        let unpadded_bpr = w.checked_mul(4)?;
        let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let padded_bpr = unpadded_bpr.checked_next_multiple_of(align)?;
        let buf_size = u64::from(padded_bpr).checked_mul(u64::from(h))?;
        if buf_size == 0 || buf_size > self.device.limits().max_buffer_size {
            return None;
        }

        let staging = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("img-readback"),
            size: buf_size,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("img-readback-enc"),
            });
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &staging,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded_bpr),
                    rows_per_image: Some(h),
                },
            },
            wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
        );
        self.queue.submit(Some(encoder.finish()));

        let slice = staging.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
        rx.recv().ok()?.ok()?;

        let mapped = slice.get_mapped_range().ok()?;
        let mut out = Vec::with_capacity((unpadded_bpr as usize) * (h as usize));
        for row in 0..(h as usize) {
            let start = row * (padded_bpr as usize);
            out.extend_from_slice(&mapped[start..start + (unpadded_bpr as usize)]);
        }
        drop(mapped);
        staging.unmap();
        Some((w, h, out))
    }

    pub fn render(&mut self, p: &RenderFrameParams<'_>) -> RenderOutcome {
        let win_size = self.window.inner_size();
        if win_size.width == 0 || win_size.height == 0 {
            return RenderOutcome::Ok;
        }

        let frame = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(frame)
            | wgpu::CurrentSurfaceTexture::Suboptimal(frame) => {
                self.surface_recovery_attempts = 0;
                frame
            }
            wgpu::CurrentSurfaceTexture::Timeout | wgpu::CurrentSurfaceTexture::Occluded => {
                return RenderOutcome::Ok;
            }
            wgpu::CurrentSurfaceTexture::Outdated => {
                let fresh = self.window.inner_size();
                if fresh.width == 0 || fresh.height == 0 {
                    return RenderOutcome::Ok;
                }
                self.configure_surface(fresh.width, fresh.height);
                if self.surface_recovery_attempts < 1 {
                    self.surface_recovery_attempts += 1;
                    return RenderOutcome::NeedsRedraw;
                }
                return RenderOutcome::Ok;
            }
            wgpu::CurrentSurfaceTexture::Lost => {
                let fresh = self.window.inner_size();
                if fresh.width == 0 || fresh.height == 0 || self.surface_recovery_attempts >= 1 {
                    return RenderOutcome::Ok;
                }
                if let Ok(new_surface) = self.instance.create_surface(Arc::clone(&self.window)) {
                    self.surface = new_surface;
                    self.configure_surface(fresh.width, fresh.height);
                    self.surface_recovery_attempts += 1;
                    return RenderOutcome::NeedsRedraw;
                }
                return RenderOutcome::Ok;
            }
            wgpu::CurrentSurfaceTexture::Validation => {
                return RenderOutcome::Ok;
            }
        };

        let s = self.scale_factor;
        let (client_w_dip, client_h_dip) = self.client_size_dip();
        let full_clip = DipRect::new(0.0, 0.0, client_w_dip, client_h_dip);
        let viewport_px = self.canvas_viewport_px(p.show_toolbar, p.show_gallery);
        let is_srgb = if self.surface_is_srgb { 1.0 } else { 0.0 };

        // Update image shader uniforms
        if let Some((_, _, tex_w, tex_h, _)) = &self.current_texture {
            let interp = if p.camera.zoom > 2.0 {
                0.0
            } else if p.camera.zoom < 1.0 && !p.interactive_motion {
                2.0
            } else {
                1.0
            };
            let draw_checker = if p.img_has_alpha && p.config.checkerboard_transparency {
                1.0
            } else {
                0.0
            };
            let uniforms = ImageUniforms {
                dims: [
                    self.width_px as f32,
                    self.height_px as f32,
                    *tex_w as f32,
                    *tex_h as f32,
                ],
                viewport: [
                    viewport_px.x,
                    viewport_px.y,
                    viewport_px.width,
                    viewport_px.height,
                ],
                camera: [
                    p.camera.center_x as f32,
                    p.camera.center_y as f32,
                    p.camera.zoom as f32,
                    interp,
                ],
                orient: [
                    f32::from(p.transform.m11),
                    f32::from(p.transform.m12),
                    f32::from(p.transform.m21),
                    f32::from(p.transform.m22),
                ],
                flags: [draw_checker, is_srgb, 0.0, 0.0],
                bg_color: p.config.canvas_background.rgba(),
            };
            self.queue
                .write_buffer(&self.image_uniform_buf, 0, bytemuck::bytes_of(&uniforms));
        }

        // Collect UI rectangles and text specifications
        let mut rects: Vec<RectInstance> = Vec::with_capacity(256);
        let mut texts: Vec<TextSpec> = Vec::with_capacity(128);
        let mut thumb_draws: Vec<(PathBuf, ThumbUniforms)> = Vec::new();

        let push_rect = |rects: &mut Vec<RectInstance>,
                         r: DipRect,
                         clip: DipRect,
                         fill: [f32; 4],
                         border: [f32; 4],
                         radius_dip: f32,
                         border_dip: f32| {
            rects.push(RectInstance {
                rect: [r.left * s, r.top * s, r.width() * s, r.height() * s],
                clip: [clip.left * s, clip.top * s, clip.right * s, clip.bottom * s],
                fill,
                border,
                params: [radius_dip * s, border_dip * s, is_srgb, 0.0],
            });
        };

        let push_line = |rects: &mut Vec<RectInstance>,
                         x0: f32,
                         y0: f32,
                         x1: f32,
                         y1: f32,
                         thick: f32,
                         color: [f32; 4]| {
            let min_x = x0.min(x1);
            let min_y = y0.min(y1);
            let w = (x1 - x0).abs().max(thick);
            let h = (y1 - y0).abs().max(thick);
            push_rect(
                rects,
                DipRect::new(min_x, min_y, w, h),
                full_clip,
                color,
                [0.0; 4],
                thick * 0.5,
                0.0,
            );
        };

        // Palette (exact match to Direct2D renderer)
        let col_bar = [0.145, 0.148, 0.168, 1.0];
        let col_border = COL_BORDER;
        let col_hover = COL_HOVER;
        let col_accent_fill = p.config.accent_color.fill_rgba();
        let col_accent_border = p.config.accent_color.border_rgba();
        let col_icon = [0.86, 0.88, 0.92, 1.0];
        let col_icon_dim = [0.42, 0.44, 0.49, 1.0];
        let col_modal_backdrop = [0.0, 0.0, 0.0, 0.52];
        let col_modal_card = [0.155, 0.158, 0.180, 1.0];
        let col_pill_bg = [0.20, 0.21, 0.24, 1.0];
        let col_toast_bg = [0.12, 0.13, 0.15, 0.94];
        let col_red = COL_RED;

        let txt_primary = TXT_PRIMARY;
        let txt_muted = TXT_MUTED;
        let txt_dim = [110u8, 115, 128, 255];
        let txt_gold = TXT_GOLD;
        let txt_green = [51u8, 199, 117, 255];
        let txt_red = [230u8, 76, 82, 255];

        // Empty canvas prompt
        if self.current_texture.is_none() && (p.status_hint.is_some() || !p.suppress_empty_prompt) {
            let msg = p
                .status_hint
                .unwrap_or("Drop an image here or press Ctrl+O to open");
            let top_dip = if p.show_toolbar { TOOLBAR_HEIGHT_DIP } else { 0.0 };
            let bot_dip = if p.show_gallery {
                client_h_dip - GALLERY_HEIGHT_DIP
            } else {
                client_h_dip
            };
            texts.push(TextSpec {
                text: msg.to_string(),
                rect: DipRect::new(0.0, top_dip, client_w_dip, (bot_dip - top_dip).max(1.0)),
                clip: full_clip,
                font_size_dip: 15.0,
                color: txt_muted,
                bold: false,
                center_h: true,
                center_v: true,
            });
        }

        // Toolbar
        if p.show_toolbar {
            push_rect(
                &mut rects,
                DipRect::new(0.0, 0.0, client_w_dip, TOOLBAR_HEIGHT_DIP),
                full_clip,
                col_bar,
                [0.0; 4],
                0.0,
                0.0,
            );
            push_rect(
                &mut rects,
                DipRect::new(0.0, TOOLBAR_HEIGHT_DIP - 1.0, client_w_dip, 1.0),
                full_clip,
                col_border,
                [0.0; 4],
                0.0,
                0.0,
            );
            for &sx in &p.toolbar.separators_x {
                push_rect(
                    &mut rects,
                    DipRect::new(sx - 0.5, 10.0, 1.0, TOOLBAR_HEIGHT_DIP - 20.0),
                    full_clip,
                    col_border,
                    [0.0; 4],
                    0.0,
                    0.0,
                );
            }
            for btn in &p.toolbar.buttons {
                let hovered = p.hovered_toolbar == Some(btn.icon) && btn.enabled;
                if btn.active {
                    push_rect(
                        &mut rects,
                        btn.rect,
                        full_clip,
                        col_accent_fill,
                        col_accent_border,
                        5.0,
                        1.0,
                    );
                } else if hovered {
                    push_rect(&mut rects, btn.rect, full_clip, col_hover, [0.0; 4], 5.0, 0.0);
                }
                let ic = if btn.enabled { col_icon } else { col_icon_dim };
                let cx = (btn.rect.left + btn.rect.right) * 0.5;
                let cy = (btn.rect.top + btn.rect.bottom) * 0.5;
                draw_toolbar_icon_rects(&mut rects, btn.icon, cx, cy, ic, &push_rect, &push_line, full_clip);
                if btn.icon == ToolbarIcon::Filter && p.gallery_filter.is_active() {
                    push_rect(
                        &mut rects,
                        DipRect::new(btn.rect.right - 8.0, btn.rect.top + 3.0, 5.5, 5.5),
                        full_clip,
                        col_accent_border,
                        [0.0; 4],
                        2.75,
                        0.0,
                    );
                }
            }
        }

        // Gallery strip (backgrounds go in `rects`, badges go into `overlay_rects` AFTER thumbnails!)
        let mut overlay_rects: Vec<RectInstance> = Vec::with_capacity(64);
        let card_frame = CardFrame {
            config: p.config,
            scale: s,
            surface_px: [self.width_px as f32, self.height_px as f32],
            is_srgb,
        };
        let bottom_bar_h = if p.overview.is_some() {
            OVERVIEW_BAR_HEIGHT_DIP
        } else if p.show_gallery {
            GALLERY_HEIGHT_DIP
        } else {
            0.0
        };
        if p.show_gallery {
            let strip_top = (client_h_dip - GALLERY_HEIGHT_DIP).max(0.0);
            let strip_clip = DipRect::new(0.0, strip_top, client_w_dip, GALLERY_HEIGHT_DIP);
            push_rect(&mut rects, strip_clip, full_clip, col_bar, [0.0; 4], 0.0, 0.0);
            push_rect(
                &mut rects,
                DipRect::new(0.0, strip_top, client_w_dip, 1.0),
                full_clip,
                col_border,
                [0.0; 4],
                0.0,
                0.0,
            );

            if p.gallery_items.is_empty()
                && (p.gallery_filter.is_active() || !p.search_bar.query.trim().is_empty())
            {
                texts.push(TextSpec {
                    text: "No images match current filter or search".to_string(),
                    rect: strip_clip,
                    clip: strip_clip,
                    font_size_dip: 12.5,
                    color: txt_muted,
                    bold: false,
                    center_h: true,
                    center_v: true,
                });
            }

            let visible = p
                .gallery_state
                .visible_items(p.gallery_items.len(), client_w_dip, client_h_dip);
            for item in visible {
                let Some(path) = p.gallery_items.get(item.index) else {
                    continue;
                };
                let highlight = if p.active_folder_index == Some(item.index) {
                    CardHighlight::Accent
                } else {
                    CardHighlight::None
                };
                push_card(
                    &mut CardLayers {
                        rects: &mut rects,
                        overlay: &mut overlay_rects,
                        texts: &mut texts,
                        thumbs: &mut thumb_draws,
                    },
                    &push_rect,
                    &card_frame,
                    &item,
                    path,
                    self.thumb_cache.get(path),
                    p.ratings.get(path).copied().unwrap_or_default(),
                    highlight,
                    p.gallery_state.hovered_index == Some(item.index),
                    11,
                    strip_clip,
                );
            }

            if let Some((track, thumb)) =
                p.gallery_state
                    .scrollbar_rects(p.gallery_items.len(), client_w_dip, client_h_dip)
            {
                push_rect(&mut overlay_rects, track, strip_clip, [0.22, 0.23, 0.26, 0.6], [0.0; 4], 2.5, 0.0);
                let thumb_col = if p.gallery_state.scrollbar_dragging || p.gallery_state.scrollbar_hovered {
                    col_accent_border
                } else {
                    [0.50, 0.53, 0.60, 0.85]
                };
                push_rect(&mut overlay_rects, thumb, strip_clip, thumb_col, [0.0; 4], 2.5, 0.0);
            }
        }
        // Folder overview
        let below_overview = texts.len();
        if let Some(view) = &p.overview {
            let OverviewFrame { state, grid, bar, status } = view;
            let text = |text: String, rect: DipRect, size: f32, color: [u8; 4], center_h: bool| TextSpec {
                text,
                rect,
                clip: rect,
                font_size_dip: size,
                color,
                bold: false,
                center_h,
                center_v: true,
            };
            if p.gallery_items.is_empty() {
                let msg = if p.gallery_filter.is_active() || !p.search_bar.query.trim().is_empty() {
                    "No images match current filter or search"
                } else {
                    "No images in this folder"
                };
                texts.push(text(msg.to_string(), grid.area, 15.0, txt_muted, true));
            }
            let name_chars = ((grid.card_w - 8.0) / 6.0) as usize;
            for index in grid.visible_range(state.scroll_y_dip) {
                let Some(path) = p.gallery_items.get(index) else {
                    break;
                };
                let card = grid.card(index, state.scroll_y_dip);
                let selected = state.is_selected(path);
                let hover = match state.hovered {
                    Some(OverviewHit::Card { index: h, on_check }) if h == index => Some(on_check),
                    _ => None,
                };
                let highlight = if selected {
                    CardHighlight::Accent
                } else if state.cursor() == Some(index) {
                    CardHighlight::Cursor
                } else {
                    CardHighlight::None
                };
                push_card(
                    &mut CardLayers {
                        rects: &mut rects,
                        overlay: &mut overlay_rects,
                        texts: &mut texts,
                        thumbs: &mut thumb_draws,
                    },
                    &push_rect,
                    &card_frame,
                    &card,
                    path,
                    self.thumb_entry(path, true),
                    p.ratings.get(path).copied().unwrap_or_default(),
                    highlight,
                    hover.is_some(),
                    name_chars,
                    grid.area,
                );
                if selected || hover.is_some() {
                    let circle = check_rect(card.card_rect);
                    push_rect(
                        &mut overlay_rects,
                        circle,
                        grid.area,
                        if selected { col_accent_border } else { COL_BADGE_BG },
                        if hover == Some(true) { col_icon } else { COL_MUTED },
                        circle.width() * 0.5,
                        1.25,
                    );
                    if selected {
                        texts.push(TextSpec {
                            clip: grid.area,
                            bold: true,
                            ..text("✓".to_string(), circle, 11.5, txt_primary, true)
                        });
                    }
                }
            }
            if let Some((track, thumb)) = grid.scrollbar_rects(state.scroll_y_dip) {
                let active =
                    state.scrollbar_grab.is_some() || state.hovered == Some(OverviewHit::Scrollbar);
                let color = if active { col_accent_border } else { COL_MUTED };
                push_rect(&mut overlay_rects, track, grid.area, col_border, [0.0; 4], 2.5, 0.0);
                push_rect(&mut overlay_rects, thumb, grid.area, color, [0.0; 4], 2.5, 0.0);
            }

            push_rect(&mut overlay_rects, bar.bar_rect, full_clip, col_bar, [0.0; 4], 0.0, 0.0);
            let edge = DipRect::new(0.0, bar.bar_rect.top, bar.bar_rect.width(), 1.0);
            push_rect(&mut overlay_rects, edge, full_clip, col_border, [0.0; 4], 0.0, 0.0);
            let status_color = if state.selected_count() > 0 { txt_primary } else { txt_muted };
            texts.push(text(status.clone(), bar.status_rect, 12.0, status_color, false));
            for b in &bar.buttons {
                let fill = if !b.enabled {
                    [0.0; 4]
                } else if state.hovered == Some(OverviewHit::Button(b.button)) {
                    col_hover
                } else {
                    col_pill_bg
                };
                push_rect(&mut overlay_rects, b.rect, full_clip, fill, col_border, 5.0, 1.0);
                let color = if b.enabled { txt_primary } else { txt_dim };
                texts.push(text(b.label.to_string(), b.rect, 12.0, color, true));
            }
        }
        let overview_texts = below_overview..texts.len();
        // Everything pushed into `rects` from here onward draws ABOVE thumbnails!
        let pre_thumb_rect_count = rects.len();
        rects.extend(overlay_rects);
        let pre_menu_rect_count = rects.len();

        // Floating Search Bar above gallery strip (Ctrl+F)
        if p.search_bar.open {
            let sb = compute_search_bar_layout(client_w_dip, client_h_dip, bottom_bar_h);
            push_rect(
                &mut rects,
                sb.bar_rect,
                full_clip,
                col_modal_card,
                if p.search_bar.focused {
                    col_accent_border
                } else {
                    col_border
                },
                8.0,
                if p.search_bar.focused { 1.35 } else { 1.0 },
            );
            let icx = (sb.icon_rect.left + sb.icon_rect.right) * 0.5;
            let icy = (sb.icon_rect.top + sb.icon_rect.bottom) * 0.5;
            push_rect(
                &mut rects,
                DipRect::new(icx - 5.5, icy - 5.5, 9.0, 9.0),
                full_clip,
                [0.0; 4],
                col_icon_dim,
                4.5,
                1.35,
            );
            push_line(&mut rects, icx + 2.0, icy + 2.0, icx + 5.5, icy + 5.5, 1.5, col_icon_dim);
            if p.search_bar.query.is_empty() {
                texts.push(TextSpec {
                    text: "Search files… (\"quotes\" for exact match)".to_string(),
                    rect: sb.input_rect,
                    clip: sb.input_rect,
                    font_size_dip: 12.5,
                    color: txt_muted,
                    bold: false,
                    center_h: false,
                    center_v: true,
                });
                if p.search_bar.focused {
                    push_rect(
                        &mut rects,
                        DipRect::new(
                            sb.input_rect.left + 1.0,
                            sb.input_rect.top + 5.0,
                            1.5,
                            (sb.input_rect.height() - 10.0).max(4.0),
                        ),
                        sb.input_rect,
                        col_accent_border,
                        [0.0; 4],
                        0.5,
                        0.0,
                    );
                }
            } else {
                let cursor_byte = p
                    .search_bar
                    .query
                    .char_indices()
                    .nth(p.search_bar.cursor)
                    .map_or(p.search_bar.query.len(), |(b, _)| b);
                let caret_x_dip = measure_text_width_dip(
                    &mut self.font_system,
                    s,
                    &p.search_bar.query[..cursor_byte],
                    12.5,
                );
                let total_w_dip = if p.search_bar.select_all && p.search_bar.focused {
                    measure_text_width_dip(&mut self.font_system, s, &p.search_bar.query, 12.5)
                } else {
                    0.0
                };
                let avail_w = (sb.input_rect.width() - 4.0).max(20.0);
                let scroll_x = (caret_x_dip - avail_w).max(0.0);

                if p.search_bar.select_all && p.search_bar.focused {
                    push_rect(
                        &mut rects,
                        DipRect::new(
                            sb.input_rect.left,
                            sb.input_rect.top + 4.0,
                            (total_w_dip - scroll_x).clamp(4.0, sb.input_rect.width()),
                            sb.input_rect.height() - 8.0,
                        ),
                        sb.input_rect,
                        col_accent_fill,
                        [0.0; 4],
                        3.0,
                        0.0,
                    );
                }
                let shifted_rect = DipRect::new(
                    sb.input_rect.left - scroll_x,
                    sb.input_rect.top,
                    (sb.input_rect.width() + scroll_x + 40.0).max(100.0),
                    sb.input_rect.height(),
                );
                texts.push(TextSpec {
                    text: p.search_bar.query.clone(),
                    rect: shifted_rect,
                    clip: sb.input_rect,
                    font_size_dip: 12.5,
                    color: txt_primary,
                    bold: false,
                    center_h: false,
                    center_v: true,
                });
                if p.search_bar.focused && !p.search_bar.select_all {
                    let cx = (sb.input_rect.left + caret_x_dip - scroll_x)
                        .clamp(sb.input_rect.left + 1.0, sb.input_rect.right - 2.0);
                    push_rect(
                        &mut rects,
                        DipRect::new(
                            cx,
                            sb.input_rect.top + 5.0,
                            1.5,
                            (sb.input_rect.height() - 10.0).max(4.0),
                        ),
                        sb.input_rect,
                        col_accent_border,
                        [0.0; 4],
                        0.5,
                        0.0,
                    );
                }
            }
            push_rect(&mut rects, sb.count_rect, full_clip, col_pill_bg, [0.0; 4], 4.0, 0.0);
            texts.push(TextSpec {
                text: format!("{}/{}", p.gallery_items.len(), p.gallery_total_count),
                rect: sb.count_rect,
                clip: sb.count_rect,
                font_size_dip: 10.5,
                color: if p.gallery_items.is_empty() && !p.search_bar.query.trim().is_empty() {
                    txt_red
                } else {
                    txt_muted
                },
                bold: false,
                center_h: true,
                center_v: true,
            });
            if p.search_bar.close_hovered {
                push_rect(&mut rects, sb.close_rect, full_clip, col_hover, [0.0; 4], 4.0, 0.0);
            }
            texts.push(TextSpec {
                text: "×".to_string(),
                rect: sb.close_rect,
                clip: sb.close_rect,
                font_size_dip: 14.0,
                color: txt_muted,
                bold: false,
                center_h: true,
                center_v: true,
            });
        }

        // Filter badge
        if p.gallery_filter.is_active() && !p.filter_menu.open && p.overview.is_none() {
            let clear_hint = p
                .config
                .keybinds
                .get(&crate::core::config::Action::ClearFilters)
                .map(|c| format!("  [{}]", c.display()))
                .unwrap_or_default();
            let label = format!(
                "Filter: {} ({}/{}){clear_hint}",
                p.gallery_filter.summary_label(),
                p.gallery_items.len(),
                p.gallery_total_count
            );
            let bw = (label.chars().count() as f32 * 6.8 + 20.0).max(150.0);
            let search_extra = if p.search_bar.open {
                SEARCH_BAR_HEIGHT_DIP + 10.0
            } else {
                0.0
            };
            let bot = if p.show_gallery {
                client_h_dip - GALLERY_HEIGHT_DIP - 10.0 - search_extra
            } else {
                client_h_dip - 10.0 - search_extra
            };
            let br = DipRect::new(client_w_dip - bw - 12.0, bot - 26.0, bw, 26.0);
            push_rect(&mut rects, br, full_clip, col_accent_fill, col_accent_border, 6.0, 1.0);
            texts.push(TextSpec {
                text: label,
                rect: br,
                clip: full_clip,
                font_size_dip: 11.5,
                color: txt_primary,
                bold: false,
                center_h: true,
                center_v: true,
            });
        }

        // Sort dropdown
        if p.sort_menu.open {
            let order = p.config.sort_order();
            let sm = compute_sort_menu_layout(p.toolbar, client_w_dip, client_h_dip, p.show_toolbar);
            let card = sm.card_rect;
            push_rect(&mut rects, card, full_clip, col_modal_card, col_border, 8.0, 1.0);
            let mut label = |text: String, rect: DipRect, font_size_dip: f32, color, bold: bool| {
                texts.push(TextSpec {
                    text,
                    rect,
                    clip: card,
                    font_size_dip,
                    color,
                    bold,
                    center_h: false,
                    center_v: true,
                });
            };
            label("Sort Gallery".to_string(), sm.header_rect, 13.5, txt_primary, true);
            for (title, y) in [("SORT BY", sm.key_header_y), ("ORDER", sm.direction_header_y)] {
                let rect = DipRect::new(card.left + 12.0, y, card.width() - 24.0, 14.0);
                label(title.to_string(), rect, 10.5, txt_muted, false);
            }
            for &(rect, hit) in &sm.hits {
                let selected = hit.is_selected(order);
                if p.sort_menu.hovered_hit == Some(hit) {
                    push_rect(&mut rects, rect, card, col_hover, [0.0; 4], 4.0, 0.0);
                }
                let cy = (rect.top + rect.bottom) * 0.5;
                push_rect(
                    &mut rects,
                    DipRect::new(rect.left + 6.0, cy - 7.0, 14.0, 14.0),
                    card,
                    if selected { col_accent_fill } else { col_pill_bg },
                    if selected { col_accent_border } else { col_border },
                    7.0,
                    1.0,
                );
                if selected {
                    let dot = DipRect::new(rect.left + 10.0, cy - 3.0, 6.0, 6.0);
                    push_rect(&mut rects, dot, card, col_icon, [0.0; 4], 3.0, 0.0);
                }
                label(
                    hit.label(order).to_string(),
                    DipRect::new(rect.left + 28.0, rect.top, rect.width() - 32.0, rect.height()),
                    11.5,
                    if selected { txt_primary } else { txt_muted },
                    false,
                );
            }
            label(sort_menu_footer(p.config), sm.footer_rect, 10.5, txt_muted, false);
        }

        // Multi-select Filter Dropdown
        if p.filter_menu.open {
            let fm = compute_filter_menu_layout(p.toolbar, client_w_dip, client_h_dip, p.show_toolbar);
            push_rect(&mut rects, fm.card_rect, full_clip, col_modal_card, col_border, 8.0, 1.0);
            texts.push(TextSpec {
                text: "Filter Gallery".to_string(),
                rect: fm.header_rect,
                clip: fm.card_rect,
                font_size_dip: 13.5,
                color: txt_primary,
                bold: true,
                center_h: false,
                center_v: true,
            });
            let clear_active = p.gallery_filter.is_active();
            let clear_hov = p.filter_menu.hovered_hit == Some(FilterMenuHit::ClearAll);
            if clear_active || clear_hov {
                push_rect(
                    &mut rects,
                    fm.clear_rect,
                    fm.card_rect,
                    if clear_hov && clear_active {
                        col_accent_fill
                    } else if clear_active {
                        col_pill_bg
                    } else {
                        col_hover
                    },
                    if clear_active { col_accent_border } else { [0.0; 4] },
                    4.0,
                    if clear_active { 0.9 } else { 0.0 },
                );
            }
            texts.push(TextSpec {
                text: "Clear".to_string(),
                rect: fm.clear_rect,
                clip: fm.card_rect,
                font_size_dip: 11.0,
                color: if clear_active { txt_primary } else { txt_dim },
                bold: false,
                center_h: true,
                center_v: true,
            });
            let x_lbl = fm.card_rect.left + 12.0;
            let w_lbl = fm.card_rect.width() - 24.0;
            for (title, sy) in [
                ("STATUS", fm.status_header_y),
                ("RATING", fm.rating_header_y),
                ("FILE TYPE", fm.format_header_y),
            ] {
                texts.push(TextSpec {
                    text: title.to_string(),
                    rect: DipRect::new(x_lbl, sy, w_lbl, 14.0),
                    clip: fm.card_rect,
                    font_size_dip: 10.5,
                    color: txt_muted,
                    bold: false,
                    center_h: false,
                    center_v: true,
                });
            }
            for hb in &fm.hits {
                let FilterMenuHit::Toggle(opt) = hb.hit else {
                    continue;
                };
                let checked = p.gallery_filter.is_checked(opt);
                let hov = p.filter_menu.hovered_hit == Some(hb.hit);
                if hb.is_pill {
                    push_rect(
                        &mut rects,
                        hb.rect,
                        fm.card_rect,
                        if checked {
                            col_accent_fill
                        } else if hov {
                            col_hover
                        } else {
                            col_pill_bg
                        },
                        if checked { col_accent_border } else { col_border },
                        5.0,
                        if checked { 1.0 } else { 0.75 },
                    );
                    texts.push(TextSpec {
                        text: opt.label().to_string(),
                        rect: hb.rect,
                        clip: fm.card_rect,
                        font_size_dip: 11.0,
                        color: if checked && opt != FilterOption::Unrated {
                            txt_gold
                        } else if checked {
                            txt_primary
                        } else {
                            txt_muted
                        },
                        bold: false,
                        center_h: true,
                        center_v: true,
                    });
                } else {
                    if hov {
                        push_rect(&mut rects, hb.rect, fm.card_rect, col_hover, [0.0; 4], 4.0, 0.0);
                    }
                    let cbox = DipRect::new(
                        hb.rect.left + 6.0,
                        (hb.rect.top + hb.rect.bottom - 14.0) * 0.5,
                        14.0,
                        14.0,
                    );
                    push_rect(
                        &mut rects,
                        cbox,
                        fm.card_rect,
                        if checked { col_accent_fill } else { col_pill_bg },
                        if checked { col_accent_border } else { col_border },
                        3.0,
                        1.0,
                    );
                    if checked {
                        texts.push(TextSpec {
                            text: "✓".to_string(),
                            rect: cbox,
                            clip: fm.card_rect,
                            font_size_dip: 10.5,
                            color: txt_primary,
                            bold: true,
                            center_h: true,
                            center_v: true,
                        });
                    }
                    texts.push(TextSpec {
                        text: opt.label().to_string(),
                        rect: DipRect::new(
                            cbox.right + 8.0,
                            hb.rect.top,
                            (hb.rect.right - cbox.right - 12.0).max(20.0),
                            hb.rect.height(),
                        ),
                        clip: fm.card_rect,
                        font_size_dip: 11.5,
                        color: if checked { txt_primary } else { txt_muted },
                        bold: false,
                        center_h: false,
                        center_v: true,
                    });
                }
            }
            let clear_key = p
                .config
                .keybinds
                .get(&crate::core::config::Action::ClearFilters)
                .map(|c| format!("  •  {} clear", c.display()))
                .unwrap_or_default();
            texts.push(TextSpec {
                text: format!("Showing {}/{}{clear_key}", p.gallery_items.len(), p.gallery_total_count),
                rect: fm.footer_rect,
                clip: fm.card_rect,
                font_size_dip: 10.5,
                color: txt_muted,
                bold: false,
                center_h: false,
                center_v: true,
            });
        }

        // Info HUD (hidden while Settings modal is open so background text never bleeds through modal)
        if p.info_hud_visible
            && !p.settings.open
            && let Some(meta) = p.current_meta
        {
            let top = if p.show_toolbar {
                TOOLBAR_HEIGHT_DIP + 12.0
            } else {
                12.0
            };
            let hud_w = 276.0;
            let mut rows: Vec<(String, String)> = Vec::new();
            if let Some(path) = p.current_path
                && let Some(name) = path.file_name()
            {
                rows.push(("File".into(), truncate_middle(&name.to_string_lossy(), 26)));
            }
            rows.push(("Format".into(), meta.format_name.to_string()));
            let (disp_w, disp_h) = p
                .transform
                .effective_dimensions(meta.natural_width, meta.natural_height);
            rows.push(("Size".into(), format!("{disp_w}×{disp_h} px")));
            rows.push(("Color".into(), meta.color_space.clone()));
            if let Some((cur, total)) = p.anim_frame_info {
                rows.push(("Frame".into(), format!("{}/{total}", cur + 1)));
            }
            if let Some(ref cam) = meta.exif_details.camera {
                rows.push(("Camera".into(), truncate_middle(cam, 24)));
            }
            if let Some(ref lens) = meta.exif_details.lens {
                rows.push(("Lens".into(), truncate_middle(lens, 24)));
            }
            if let Some(exp) = format_exposure_summary(&meta.exif_details, "  ") {
                rows.push(("Exposure".into(), exp));
            }
            if let Some(ref date) = meta.date_label {
                rows.push(("Date".into(), date.clone()));
            }
            if let Some(path) = p.current_path
                && let Some(rm) = p.ratings.get(path)
            {
                if let Some(stars) = rm.format_stars() {
                    rows.push(("Rating".into(), stars));
                }
                if let Some(flag) = rm.format_flag() {
                    rows.push(("Flag".into(), flag.to_string()));
                }
            }
            let hist_h = if p.histogram.is_some() { 76.0 } else { 0.0 };
            let hud_h = 20.0 + (rows.len() as f32) * 18.0 + hist_h;
            let hud = DipRect::new(12.0, top, hud_w, hud_h);
            push_rect(&mut rects, hud, full_clip, col_toast_bg, col_border, 8.0, 1.0);

            let mut ry = hud.top + 10.0;
            for (k, v) in rows {
                texts.push(TextSpec {
                    text: k,
                    rect: DipRect::new(hud.left + 12.0, ry, 68.0, 16.0),
                    clip: hud,
                    font_size_dip: 11.0,
                    color: txt_muted,
                    bold: false,
                    center_h: false,
                    center_v: true,
                });
                texts.push(TextSpec {
                    text: v,
                    rect: DipRect::new(hud.left + 82.0, ry, hud_w - 94.0, 16.0),
                    clip: hud,
                    font_size_dip: 11.0,
                    color: txt_primary,
                    bold: false,
                    center_h: false,
                    center_v: true,
                });
                ry += 18.0;
            }

            if let Some(hist) = p.histogram {
                let hr = DipRect::new(hud.left + 12.0, ry + 6.0, hud_w - 24.0, 58.0);
                push_rect(&mut rects, hr, hud, [0.06, 0.06, 0.08, 0.75], col_border, 4.0, 0.5);
                let max_v = hist
                    .r
                    .iter()
                    .chain(hist.g.iter())
                    .chain(hist.b.iter())
                    .chain(hist.luma.iter())
                    .copied()
                    .max()
                    .unwrap_or(1)
                    .max(1) as f32;
                let bins = 64usize;
                let bw = hr.width() / bins as f32;
                for b in 0..bins {
                    let s0 = b * 4;
                    let avg = |arr: &[u32; 256]| -> f32 {
                        let sum = arr[s0] + arr[s0 + 1] + arr[s0 + 2] + arr[s0 + 3];
                        ((sum as f32 * 0.25) / max_v).clamp(0.0, 1.0)
                    };
                    let x = hr.left + b as f32 * bw;
                    let lh = avg(&hist.luma) * (hr.height() - 4.0);
                    let rh = avg(&hist.r) * (hr.height() - 4.0);
                    let gh = avg(&hist.g) * (hr.height() - 4.0);
                    let bh = avg(&hist.b) * (hr.height() - 4.0);
                    if lh > 0.5 {
                        push_rect(&mut rects, DipRect::new(x, hr.bottom - lh, bw, lh), hr, [0.92, 0.93, 0.96, 0.35], [0.0; 4], 0.0, 0.0);
                    }
                    if rh > 0.5 {
                        push_rect(&mut rects, DipRect::new(x, hr.bottom - rh, bw, rh), hr, [0.95, 0.34, 0.34, 0.40], [0.0; 4], 0.0, 0.0);
                    }
                    if gh > 0.5 {
                        push_rect(&mut rects, DipRect::new(x, hr.bottom - gh, bw, gh), hr, [0.32, 0.85, 0.44, 0.40], [0.0; 4], 0.0, 0.0);
                    }
                    if bh > 0.5 {
                        push_rect(&mut rects, DipRect::new(x, hr.bottom - bh, bw, bh), hr, [0.34, 0.62, 0.98, 0.40], [0.0; 4], 0.0, 0.0);
                    }
                }
            }
        }

        // Toast
        if let Some(msg) = p.toast_message {
            let tw = (msg.chars().count() as f32 * 7.2 + 28.0).clamp(140.0, client_w_dip - 40.0);
            let bot = if bottom_bar_h > 0.0 {
                client_h_dip - bottom_bar_h - 14.0
            } else {
                client_h_dip - 20.0
            };
            let tr = DipRect::new((client_w_dip - tw) * 0.5, bot - 30.0, tw, 30.0);
            push_rect(&mut rects, tr, full_clip, col_toast_bg, col_border, 15.0, 1.0);
            texts.push(TextSpec {
                text: msg.to_string(),
                rect: tr,
                clip: full_clip,
                font_size_dip: 12.0,
                color: txt_primary,
                bold: false,
                center_h: true,
                center_v: true,
            });
        }

        // Settings Modal
        if p.settings.open {
            let layout = compute_settings_layout(client_w_dip, client_h_dip, p.settings, p.config);
            push_rect(&mut rects, full_clip, full_clip, col_modal_backdrop, [0.0; 4], 0.0, 0.0);
            push_rect(&mut rects, layout.card, full_clip, col_modal_card, col_border, 10.0, 1.0);

            texts.push(TextSpec {
                text: "Settings".to_string(),
                rect: DipRect::new(layout.card.left + 20.0, layout.card.top + 10.0, 200.0, 28.0),
                clip: layout.card,
                font_size_dip: 15.0,
                color: txt_primary,
                bold: true,
                center_h: false,
                center_v: true,
            });
            push_rect(&mut rects, layout.close_rect, layout.card, col_pill_bg, col_border, 5.0, 0.75);
            texts.push(TextSpec {
                text: "✕".to_string(),
                rect: layout.close_rect,
                clip: layout.card,
                font_size_dip: 12.0,
                color: txt_primary,
                bold: false,
                center_h: true,
                center_v: true,
            });

            for (tab, tr) in layout.tab_rects {
                let active = p.settings.tab == tab;
                push_rect(
                    &mut rects,
                    tr,
                    layout.card,
                    if active { col_accent_fill } else { col_pill_bg },
                    if active { col_accent_border } else { col_border },
                    5.0,
                    1.0,
                );
                texts.push(TextSpec {
                    text: tab.label().to_string(),
                    rect: tr,
                    clip: layout.card,
                    font_size_dip: 12.0,
                    color: if active { txt_primary } else { txt_muted },
                    bold: active,
                    center_h: true,
                    center_v: true,
                });
            }

            let clip = layout.content_clip;
            let inner_x = clip.left + 6.0;
            let inner_w = clip.width() - 12.0;
            let mut y = clip.top + 6.0 - p.settings.scroll_y_dip;

            match p.settings.tab {
                SettingsTab::General => {
                    let toggles = [
                        ("Single-instance window", p.config.single_instance),
                        ("Show gallery strip", p.config.gallery_visible),
                        ("Wrap gallery navigation (overflow)", p.config.gallery_overflow),
                        ("Show top toolbar", p.config.toolbar_visible),
                        ("Transparency checkerboard", p.config.checkerboard_transparency),
                        ("Write XMP sidecars for RAW/unsupported", p.config.enable_xmp_sidecars),
                        ("Preserve file Date Modified on rate/flag", p.config.preserve_mtime_on_rate),
                        ("Auto-advance after rating/flagging", p.config.auto_advance_on_rate),
                    ];
                    for (label, on) in toggles {
                        let row = DipRect::new(inner_x, y, inner_w, 34.0);
                        push_rect(&mut rects, row, clip, col_pill_bg, col_border, 6.0, 0.75);
                        texts.push(TextSpec {
                            text: label.to_string(),
                            rect: DipRect::new(row.left + 12.0, row.top, row.width() - 70.0, row.height()),
                            clip,
                            font_size_dip: 12.0,
                            color: txt_primary,
                            bold: false,
                            center_h: false,
                            center_v: true,
                        });
                        let sw = DipRect::new(row.right - 52.0, row.top + 7.0, 40.0, 20.0);
                        push_rect(
                            &mut rects,
                            sw,
                            clip,
                            if on { col_accent_fill } else { [0.14, 0.15, 0.17, 1.0] },
                            if on { col_accent_border } else { col_border },
                            10.0,
                            1.0,
                        );
                        let knob_x = if on { sw.right - 17.0 } else { sw.left + 3.0 };
                        push_rect(
                            &mut rects,
                            DipRect::new(knob_x, sw.top + 3.0, 14.0, 14.0),
                            clip,
                            if on { [1.0, 1.0, 1.0, 0.95] } else { [0.65, 0.68, 0.74, 0.9] },
                            [0.0; 4],
                            7.0,
                            0.0,
                        );
                        y += 40.0;
                    }
                    y += 10.0;
                    texts.push(TextSpec {
                        text: "Double-click canvas".to_string(),
                        rect: DipRect::new(inner_x, y, inner_w, 18.0),
                        clip,
                        font_size_dip: 11.5,
                        color: txt_muted,
                        bold: false,
                        center_h: false,
                        center_v: true,
                    });
                    for (i, (lbl, act)) in [
                        ("Fullscreen", DoubleClickAction::ToggleFullscreen),
                        ("Fit ↔ 100%", DoubleClickAction::ToggleZoomFit100),
                        ("Disabled", DoubleClickAction::None),
                    ]
                    .into_iter()
                    .enumerate()
                    {
                        let r = DipRect::new(inner_x + i as f32 * 136.0, y + 22.0, 128.0, 28.0);
                        let sel = p.config.double_click_action == act;
                        push_rect(&mut rects, r, clip, if sel { col_accent_fill } else { col_pill_bg }, if sel { col_accent_border } else { col_border }, 5.0, 1.0);
                        texts.push(TextSpec { text: lbl.to_string(), rect: r, clip, font_size_dip: 11.5, color: txt_primary, bold: sel, center_h: true, center_v: true });
                    }
                    y += 60.0;
                    texts.push(TextSpec {
                        text: "Mouse wheel behavior".to_string(),
                        rect: DipRect::new(inner_x, y, inner_w, 18.0),
                        clip,
                        font_size_dip: 11.5,
                        color: txt_muted,
                        bold: false,
                        center_h: false,
                        center_v: true,
                    });
                    for (i, (lbl, mode)) in [
                        ("Zoom image", WheelBehavior::Zoom),
                        ("Navigate Prev/Next", WheelBehavior::Navigate),
                    ]
                    .into_iter()
                    .enumerate()
                    {
                        let r = DipRect::new(inner_x + i as f32 * 156.0, y + 22.0, 148.0, 28.0);
                        let sel = p.config.wheel_behavior == mode;
                        push_rect(&mut rects, r, clip, if sel { col_accent_fill } else { col_pill_bg }, if sel { col_accent_border } else { col_border }, 5.0, 1.0);
                        texts.push(TextSpec { text: lbl.to_string(), rect: r, clip, font_size_dip: 11.5, color: txt_primary, bold: sel, center_h: true, center_v: true });
                    }
                    y += 60.0;
                    {
                        let row = DipRect::new(inner_x, y, inner_w, 34.0);
                        let on = p.config.trackpad_pan;
                        push_rect(&mut rects, row, clip, col_pill_bg, col_border, 6.0, 0.75);
                        texts.push(TextSpec {
                            text: "Trackpad two-finger pan (auto-detect)".to_string(),
                            rect: DipRect::new(
                                row.left + 12.0,
                                row.top,
                                row.width() - 70.0,
                                row.height(),
                            ),
                            clip,
                            font_size_dip: 12.0,
                            color: txt_primary,
                            bold: false,
                            center_h: false,
                            center_v: true,
                        });
                        let sw = DipRect::new(row.right - 52.0, row.top + 7.0, 40.0, 20.0);
                        push_rect(
                            &mut rects,
                            sw,
                            clip,
                            if on { col_accent_fill } else { [0.14, 0.15, 0.17, 1.0] },
                            if on { col_accent_border } else { col_border },
                            10.0,
                            1.0,
                        );
                        let knob_x = if on { sw.right - 17.0 } else { sw.left + 3.0 };
                        push_rect(
                            &mut rects,
                            DipRect::new(knob_x, sw.top + 3.0, 14.0, 14.0),
                            clip,
                            if on {
                                [1.0, 1.0, 1.0, 0.95]
                            } else {
                                [0.65, 0.68, 0.74, 0.9]
                            },
                            [0.0; 4],
                            7.0,
                            0.0,
                        );
                    }
                    y += 44.0;
                    texts.push(TextSpec {
                        text: "Trackpad zoom modifier (hold + scroll; pinch always zooms)".to_string(),
                        rect: DipRect::new(inner_x, y, inner_w, 18.0),
                        clip,
                        font_size_dip: 11.5,
                        color: txt_muted,
                        bold: false,
                        center_h: false,
                        center_v: true,
                    });
                    for (i, modifier) in [
                        TrackpadZoomModifier::Ctrl,
                        TrackpadZoomModifier::Alt,
                        TrackpadZoomModifier::Shift,
                    ]
                    .into_iter()
                    .enumerate()
                    {
                        let r = DipRect::new(inner_x + i as f32 * 100.0, y + 22.0, 92.0, 28.0);
                        let sel = p.config.trackpad_zoom_modifier == modifier;
                        push_rect(
                            &mut rects,
                            r,
                            clip,
                            if sel { col_accent_fill } else { col_pill_bg },
                            if sel { col_accent_border } else { col_border },
                            5.0,
                            1.0,
                        );
                        texts.push(TextSpec {
                            text: modifier.label().to_string(),
                            rect: r,
                            clip,
                            font_size_dip: 11.5,
                            color: txt_primary,
                            bold: sel,
                            center_h: true,
                            center_v: true,
                        });
                    }
                    y += 60.0;
                    texts.push(TextSpec {
                        text: "Slideshow interval".to_string(),
                        rect: DipRect::new(inner_x, y, inner_w, 18.0),
                        clip,
                        font_size_dip: 11.5,
                        color: txt_muted,
                        bold: false,
                        center_h: false,
                        center_v: true,
                    });
                    for (i, ms) in [2000u32, 3000, 5000, 10000].into_iter().enumerate() {
                        let r = DipRect::new(inner_x + i as f32 * 80.0, y + 22.0, 72.0, 28.0);
                        let sel = p.config.slideshow_interval_ms == ms;
                        push_rect(&mut rects, r, clip, if sel { col_accent_fill } else { col_pill_bg }, if sel { col_accent_border } else { col_border }, 5.0, 1.0);
                        texts.push(TextSpec { text: format!("{} s", ms / 1000), rect: r, clip, font_size_dip: 11.5, color: txt_primary, bold: sel, center_h: true, center_v: true });
                    }
                    y += 60.0;
                    texts.push(TextSpec {
                        text: format!("Desktop integration (GPU backend: {})", self.backend_name),
                        rect: DipRect::new(inner_x, y, inner_w, 18.0),
                        clip,
                        font_size_dip: 11.5,
                        color: txt_muted,
                        bold: false,
                        center_h: false,
                        center_v: true,
                    });
                    let reg = DipRect::new(inner_x, y + 22.0, 224.0, 30.0);
                    let unreg = DipRect::new(inner_x + 234.0, y + 22.0, 120.0, 30.0);
                    push_rect(&mut rects, reg, clip, col_accent_fill, col_accent_border, 5.0, 1.0);
                    texts.push(TextSpec { text: "Register Default App (.desktop)".to_string(), rect: reg, clip, font_size_dip: 11.5, color: txt_primary, bold: false, center_h: true, center_v: true });
                    push_rect(&mut rects, unreg, clip, col_pill_bg, col_border, 5.0, 1.0);
                    texts.push(TextSpec { text: "Unregister".to_string(), rect: unreg, clip, font_size_dip: 11.5, color: txt_primary, bold: false, center_h: true, center_v: true });
                }
                SettingsTab::Personalize => {
                    let toggles = [
                        ("Accepted image green border (gallery)", p.config.gallery_accepted_border),
                        ("Dim rejected images (gallery)", p.config.gallery_rejected_dim),
                        ("Show accept / reject dots (gallery)", p.config.gallery_flag_dots),
                        ("Show star rating badges (gallery)", p.config.gallery_star_badges),
                        ("Show filenames under thumbnails", p.config.gallery_filenames),
                        ("Fill gallery thumbnail boxes (crop to fill)", p.config.gallery_thumbnail_fill),
                        ("Show bottom status toasts", p.config.show_toasts),
                    ];
                    for (label, on) in toggles {
                        let row = DipRect::new(inner_x, y, inner_w, 34.0);
                        push_rect(&mut rects, row, clip, col_pill_bg, col_border, 6.0, 0.75);
                        texts.push(TextSpec {
                            text: label.to_string(),
                            rect: DipRect::new(row.left + 12.0, row.top, row.width() - 70.0, row.height()),
                            clip,
                            font_size_dip: 12.0,
                            color: txt_primary,
                            bold: false,
                            center_h: false,
                            center_v: true,
                        });
                        let sw = DipRect::new(row.right - 52.0, row.top + 7.0, 40.0, 20.0);
                        push_rect(
                            &mut rects,
                            sw,
                            clip,
                            if on { col_accent_fill } else { [0.14, 0.15, 0.17, 1.0] },
                            if on { col_accent_border } else { col_border },
                            10.0,
                            1.0,
                        );
                        let knob_x = if on { sw.right - 17.0 } else { sw.left + 3.0 };
                        push_rect(
                            &mut rects,
                            DipRect::new(knob_x, sw.top + 3.0, 14.0, 14.0),
                            clip,
                            if on { [1.0, 1.0, 1.0, 0.95] } else { [0.65, 0.68, 0.74, 0.9] },
                            [0.0; 4],
                            7.0,
                            0.0,
                        );
                        y += 38.0;
                    }
                    y += 6.0;
                    texts.push(TextSpec {
                        text: "Canvas background".to_string(),
                        rect: DipRect::new(inner_x, y, inner_w, 18.0),
                        clip,
                        font_size_dip: 11.5,
                        color: txt_muted,
                        bold: false,
                        center_h: false,
                        center_v: true,
                    });
                    for (i, bg) in CanvasBackground::ALL.into_iter().enumerate() {
                        let r = DipRect::new(inner_x + i as f32 * 126.0, y + 20.0, 118.0, 28.0);
                        let sel = p.config.canvas_background == bg;
                        push_rect(&mut rects, r, clip, if sel { col_accent_fill } else { col_pill_bg }, if sel { col_accent_border } else { col_border }, 5.0, 1.0);
                        texts.push(TextSpec { text: bg.label().to_string(), rect: r, clip, font_size_dip: 11.5, color: txt_primary, bold: sel, center_h: true, center_v: true });
                    }
                    y += 56.0;
                    texts.push(TextSpec {
                        text: "UI accent color".to_string(),
                        rect: DipRect::new(inner_x, y, inner_w, 18.0),
                        clip,
                        font_size_dip: 11.5,
                        color: txt_muted,
                        bold: false,
                        center_h: false,
                        center_v: true,
                    });
                    for (i, acc) in AccentColor::ALL.into_iter().enumerate() {
                        let r = DipRect::new(inner_x + i as f32 * 104.0, y + 20.0, 96.0, 28.0);
                        let sel = p.config.accent_color == acc;
                        push_rect(&mut rects, r, clip, if sel { col_accent_fill } else { col_pill_bg }, if sel { col_accent_border } else { col_border }, 5.0, 1.0);
                        texts.push(TextSpec { text: acc.label().to_string(), rect: r, clip, font_size_dip: 11.5, color: txt_primary, bold: sel, center_h: true, center_v: true });
                    }
                    texts.push(TextSpec {
                        text: "Toolbar buttons (click to show / hide)".to_string(),
                        rect: DipRect::new(inner_x, layout.toolbar_section_y, inner_w - 92.0, 18.0),
                        clip,
                        font_size_dip: 11.5,
                        color: txt_muted,
                        bold: false,
                        center_h: false,
                        center_v: true,
                    });
                    for hb in &layout.hits {
                        match hb.hit {
                            SettingsHit::ResetToolbarItems => {
                                let any_hidden = !p.config.hidden_toolbar_items.is_empty();
                                push_rect(
                                    &mut rects,
                                    hb.rect,
                                    clip,
                                    if any_hidden { col_accent_fill } else { col_pill_bg },
                                    if any_hidden { col_accent_border } else { col_border },
                                    5.0,
                                    1.0,
                                );
                                texts.push(TextSpec {
                                    text: "Show All".to_string(),
                                    rect: hb.rect,
                                    clip,
                                    font_size_dip: 11.0,
                                    color: if any_hidden { txt_primary } else { txt_muted },
                                    bold: any_hidden,
                                    center_h: true,
                                    center_v: true,
                                });
                            }
                            SettingsHit::ToggleToolbarItem(item) => {
                                let visible = p.config.is_toolbar_item_visible(item);
                                push_rect(
                                    &mut rects,
                                    hb.rect,
                                    clip,
                                    if visible { col_accent_fill } else { col_pill_bg },
                                    if visible { col_accent_border } else { col_border },
                                    5.0,
                                    0.85,
                                );
                                texts.push(TextSpec {
                                    text: format!(
                                        "{}  {}",
                                        if visible { "✓" } else { "○" },
                                        item.label()
                                    ),
                                    rect: DipRect::new(
                                        hb.rect.left + 10.0,
                                        hb.rect.top,
                                        hb.rect.width() - 16.0,
                                        hb.rect.height(),
                                    ),
                                    clip,
                                    font_size_dip: 11.5,
                                    color: if visible { txt_primary } else { txt_muted },
                                    bold: false,
                                    center_h: false,
                                    center_v: true,
                                });
                            }
                            _ => {}
                        }
                    }
                }
                SettingsTab::Titlebar => {
                    texts.push(TextSpec {
                        text: "Separator".to_string(),
                        rect: DipRect::new(inner_x, y, inner_w, 18.0),
                        clip,
                        font_size_dip: 11.5,
                        color: txt_muted,
                        bold: false,
                        center_h: false,
                        center_v: true,
                    });
                    for (i, &(sep, lbl)) in SEPARATORS.iter().enumerate() {
                        let r = DipRect::new(inner_x + i as f32 * 112.0, y + 22.0, 104.0, 26.0);
                        let sel = p.config.titlebar_separator == sep;
                        push_rect(&mut rects, r, clip, if sel { col_accent_fill } else { col_pill_bg }, if sel { col_accent_border } else { col_border }, 5.0, 1.0);
                        texts.push(TextSpec { text: lbl.to_string(), rect: r, clip, font_size_dip: 11.0, color: txt_primary, bold: sel, center_h: true, center_v: true });
                    }
                    y += 60.0;
                    texts.push(TextSpec {
                        text: "Click to toggle  •  Drag to reorder".to_string(),
                        rect: DipRect::new(inner_x, y, inner_w, 18.0),
                        clip,
                        font_size_dip: 11.0,
                        color: txt_muted,
                        bold: false,
                        center_h: false,
                        center_v: true,
                    });
                    y += 22.0;
                    let ordered = ordered_titlebar_fields(p.config);
                    for field in ordered {
                        let enabled = p.config.titlebar_fields.contains(&field);
                        let r = DipRect::new(inner_x, y, inner_w, TITLEBAR_ROW_H_DIP);
                        push_rect(&mut rects, r, clip, if enabled { col_accent_fill } else { col_pill_bg }, if enabled { col_accent_border } else { col_border }, 5.0, 0.75);
                        texts.push(TextSpec {
                            text: format!("{}  {}", if enabled { "✓" } else { "○" }, field.label()),
                            rect: DipRect::new(r.left + 12.0, r.top, r.width() - 24.0, r.height()),
                            clip,
                            font_size_dip: 12.0,
                            color: if enabled { txt_primary } else { txt_muted },
                            bold: false,
                            center_h: false,
                            center_v: true,
                        });
                        y += TITLEBAR_ROW_PITCH_DIP;
                    }
                }
                SettingsTab::Keybinds => {
                    let rst = DipRect::new(inner_x + inner_w - 170.0, y, 170.0, 28.0);
                    push_rect(&mut rects, rst, clip, col_pill_bg, col_border, 5.0, 1.0);
                    texts.push(TextSpec { text: "Reset Keybinds".to_string(), rect: rst, clip, font_size_dip: 11.5, color: txt_primary, bold: false, center_h: true, center_v: true });
                    y += 38.0;
                    for (&action, chord) in &p.config.keybinds {
                        let capturing = p.settings.capturing_action == Some(action);
                        texts.push(TextSpec {
                            text: action.label().to_string(),
                            rect: DipRect::new(inner_x, y, inner_w - 160.0, 28.0),
                            clip,
                            font_size_dip: 12.0,
                            color: txt_primary,
                            bold: false,
                            center_h: false,
                            center_v: true,
                        });
                        let badge = DipRect::new(inner_x + inner_w - 150.0, y + 2.0, 150.0, 26.0);
                        push_rect(&mut rects, badge, clip, if capturing { col_accent_fill } else { col_pill_bg }, if capturing { col_accent_border } else { col_border }, 5.0, 1.0);
                        texts.push(TextSpec {
                            text: if capturing { "Press key…".to_string() } else { chord.display() },
                            rect: badge,
                            clip,
                            font_size_dip: 11.5,
                            color: if capturing { txt_gold } else { txt_primary },
                            bold: capturing,
                            center_h: true,
                            center_v: true,
                        });
                        y += 33.0;
                    }
                }
                SettingsTab::Backup => {
                    texts.push(TextSpec {
                        text: "Export or import your settings & keybinds as JSON".to_string(),
                        rect: DipRect::new(inner_x, y, inner_w, 20.0),
                        clip,
                        font_size_dip: 12.0,
                        color: txt_muted,
                        bold: false,
                        center_h: false,
                        center_v: true,
                    });
                    let exp = DipRect::new(inner_x, y + 26.0, 180.0, 32.0);
                    let imp = DipRect::new(inner_x + 192.0, y + 26.0, 180.0, 32.0);
                    push_rect(&mut rects, exp, clip, col_pill_bg, col_border, 5.0, 1.0);
                    push_rect(&mut rects, imp, clip, col_pill_bg, col_border, 5.0, 1.0);
                    texts.push(TextSpec { text: "Export Settings…".to_string(), rect: exp, clip, font_size_dip: 12.0, color: txt_primary, bold: false, center_h: true, center_v: true });
                    texts.push(TextSpec { text: "Import Settings…".to_string(), rect: imp, clip, font_size_dip: 12.0, color: txt_primary, bold: false, center_h: true, center_v: true });
                    y += 84.0;
                    let rst = DipRect::new(inner_x, y + 26.0, 180.0, 32.0);
                    push_rect(&mut rects, rst, clip, [0.42, 0.14, 0.16, 0.9], col_red, 5.0, 1.0);
                    texts.push(TextSpec { text: "Reset All Settings".to_string(), rect: rst, clip, font_size_dip: 12.0, color: txt_primary, bold: false, center_h: true, center_v: true });
                }
            }
        }

        // In-canvas Popup Menu (right-click & hamburger)
        if let Some(menu) = p.popup_menu {
            push_rect(&mut rects, menu.rect, full_clip, [0.14, 0.145, 0.165, 0.98], col_border, 7.0, 1.0);
            let menu_clip = DipRect::new(
                menu.rect.left,
                menu.rect.top + 2.0,
                menu.rect.width(),
                (menu.rect.height() - 4.0).max(0.0),
            );
            if let Some(div_x) = menu.divider_x_dip {
                push_rect(
                    &mut rects,
                    DipRect::new(div_x, menu.rect.top + 6.0, 1.0, (menu.rect.height() - 12.0).max(0.0)),
                    menu.rect,
                    col_border,
                    [0.0; 4],
                    0.0,
                    0.0,
                );
            }
            for (idx, item) in menu.items.iter().enumerate() {
                match item {
                    PopupMenuItem::Action {
                        label,
                        shortcut,
                        checked,
                        enabled,
                        rect,
                        ..
                    } => {
                        let r = DipRect {
                            left: rect.left,
                            top: rect.top - menu.scroll_y_dip,
                            right: rect.right,
                            bottom: rect.bottom - menu.scroll_y_dip,
                        };
                        if r.bottom < menu_clip.top || r.top > menu_clip.bottom {
                            continue;
                        }
                        if menu.hovered_index == Some(idx) && *enabled {
                            push_rect(&mut rects, r, menu_clip, col_accent_fill, col_accent_border, 4.0, 0.75);
                        }
                        let fg = if !enabled {
                            txt_dim
                        } else if *checked {
                            txt_green
                        } else {
                            txt_primary
                        };
                        if *checked {
                            texts.push(TextSpec {
                                text: "✓".to_string(),
                                rect: DipRect::new(r.left + 4.0, r.top, 16.0, r.height()),
                                clip: menu_clip,
                                font_size_dip: 11.5,
                                color: txt_green,
                                bold: true,
                                center_h: true,
                                center_v: true,
                            });
                        }
                        let shortcut_w = if shortcut.is_empty() { 0.0 } else { 88.0 };
                        texts.push(TextSpec {
                            text: label.clone(),
                            rect: DipRect::new(
                                r.left + 22.0,
                                r.top,
                                (r.width() - 28.0 - shortcut_w).max(40.0),
                                r.height(),
                            ),
                            clip: menu_clip,
                            font_size_dip: 11.5,
                            color: if *enabled { txt_primary } else { fg },
                            bold: false,
                            center_h: false,
                            center_v: true,
                        });
                        if !shortcut.is_empty() {
                            texts.push(TextSpec {
                                text: shortcut.clone(),
                                rect: DipRect::new(r.right - 88.0, r.top, 80.0, r.height()),
                                clip: menu_clip,
                                font_size_dip: 10.5,
                                color: if *enabled { txt_muted } else { txt_dim },
                                bold: false,
                                center_h: false,
                                center_v: true,
                            });
                        }
                    }
                    PopupMenuItem::Separator { rect } => {
                        let r = DipRect {
                            left: rect.left,
                            top: rect.top - menu.scroll_y_dip,
                            right: rect.right,
                            bottom: rect.bottom - menu.scroll_y_dip,
                        };
                        if r.bottom < menu_clip.top || r.top > menu_clip.bottom {
                            continue;
                        }
                        push_rect(&mut rects, r, menu_clip, col_border, [0.0; 4], 0.0, 0.0);
                    }
                }
            }
            if menu.max_scroll_y_dip > 0.0 {
                let track_h = (menu.rect.height() - 12.0).max(12.0);
                let total_h = menu.rect.height() + menu.max_scroll_y_dip;
                let thumb_h = (track_h * (menu.rect.height() / total_h)).clamp(18.0, track_h);
                let frac = (menu.scroll_y_dip / menu.max_scroll_y_dip).clamp(0.0, 1.0);
                let thumb_y = menu.rect.top + 6.0 + (track_h - thumb_h) * frac;
                push_rect(
                    &mut rects,
                    DipRect::new(menu.rect.right - 5.0, thumb_y, 3.0, thumb_h),
                    menu.rect,
                    [0.50, 0.53, 0.60, 0.85],
                    [0.0; 4],
                    1.5,
                    0.0,
                );
            }
        }

        // Hover Tooltip
        if let Some(tip) = p.tooltip {
            let tw = (tip.text.chars().count() as f32 * 6.8 + 18.0).min(client_w_dip - 16.0);
            let th = 24.0;
            let tx = (tip.anchor_x_dip - tw * 0.5).clamp(6.0, (client_w_dip - tw - 6.0).max(6.0));
            let ty = if tip.below {
                (tip.anchor_y_dip + 6.0).min((client_h_dip - th - 6.0).max(6.0))
            } else {
                (tip.anchor_y_dip - th - 6.0).max(6.0)
            };
            let tr = DipRect::new(tx, ty, tw, th);
            push_rect(&mut rects, tr, full_clip, col_toast_bg, col_border, 5.0, 1.0);
            texts.push(TextSpec {
                text: tip.text.clone(),
                rect: tr,
                clip: full_clip,
                font_size_dip: 11.0,
                color: txt_primary,
                bold: false,
                center_h: true,
                center_v: true,
            });
        }

        // Suppress unused color warning cleanly
        let _ = txt_red;

        // Prepare thumbnail uniforms before render pass
        for (path, u) in &thumb_draws {
            if let Some(entry) = self.thumb_entry(path, p.overview.is_some()) {
                self.queue
                    .write_buffer(&entry.uniform_buf, 0, bytemuck::bytes_of(u));
            }
        }

        // Upload UI rects into a reusable growable GPU buffer
        let rect_bytes = (rects.len() * std::mem::size_of::<RectInstance>()) as u64;
        if !rects.is_empty() {
            if rects.len() > self.ui_rect_cap {
                let new_cap = rects.len().next_power_of_two().max(256);
                let alloc_bytes = (new_cap * std::mem::size_of::<RectInstance>()) as u64;
                self.ui_rect_buf = Some(self.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("ui-rect-inst"),
                    size: alloc_bytes,
                    usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                }));
                self.ui_rect_cap = new_cap;
            }
            if let Some(ref rb) = self.ui_rect_buf {
                self.queue.write_buffer(rb, 0, bytemuck::cast_slice(&rects));
            }
        }

        // Prepare glyphon text buffers
        self.viewport.update(
            &self.queue,
            Resolution {
                width: self.width_px,
                height: self.height_px,
            },
        );
        let mut buffers: Vec<(Buffer, DipRect, DipRect, [u8; 4], bool, bool)> =
            Vec::with_capacity(texts.len());
        for spec in texts {
            let font_px = (spec.font_size_dip * s).max(8.0);
            let line_px = (font_px * 1.3).ceil();
            let mut buf = Buffer::new(&mut self.font_system, Metrics::new(font_px, line_px));
            buf.set_size(
                Some((spec.rect.width() * s).max(4.0)),
                Some((spec.rect.height() * s).max(line_px)),
            );
            let attrs = if spec.bold {
                Attrs::new().family(Family::SansSerif).weight(Weight::SEMIBOLD)
            } else {
                Attrs::new().family(Family::SansSerif)
            };
            buf.set_text(&spec.text, &attrs, Shaping::Advanced, None);
            buf.shape_until_scroll(&mut self.font_system, false);
            buffers.push((buf, spec.rect, spec.clip, spec.color, spec.center_h, spec.center_v));
        }

        let mut areas: Vec<TextArea<'_>> = buffers
            .iter()
            .map(|(buf, rect, clip, color, center_h, center_v)| {
                let mut left = rect.left * s;
                let mut top = rect.top * s;
                let max_line_w = buf
                    .layout_runs()
                    .map(|r| r.line_w)
                    .fold(0.0f32, f32::max);
                if *center_h {
                    left += ((rect.width() * s) - max_line_w).max(0.0) * 0.5;
                }
                if *center_v {
                    let lh = buf.metrics().line_height;
                    top += ((rect.height() * s) - lh).max(0.0) * 0.5;
                }
                TextArea {
                    buffer: buf,
                    left,
                    top,
                    scale: 1.0,
                    bounds: TextBounds {
                        left: (clip.left * s).floor() as i32,
                        top: (clip.top * s).floor() as i32,
                        right: (clip.right * s).ceil() as i32,
                        bottom: (clip.bottom * s).ceil() as i32,
                    },
                    default_color: GlyphonColor::rgba(color[0], color[1], color[2], color[3]),
                    custom_glyphs: &[],
                }
            })
            .collect();

        if p.overview.is_some() {
            let overview_areas: Vec<TextArea<'_>> = areas.drain(overview_texts).collect();
            let renderer = self.overview_text_renderer.get_or_insert_with(|| {
                TextRenderer::new(
                    &mut self.atlas,
                    &self.device,
                    wgpu::MultisampleState::default(),
                    None,
                )
            });
            let _ = renderer.prepare(
                &self.device,
                &self.queue,
                &mut self.font_system,
                &mut self.atlas,
                &self.viewport,
                overview_areas,
                &mut self.swash_cache,
            );
        }

        let _ = self.text_renderer.prepare(
            &self.device,
            &self.queue,
            &mut self.font_system,
            &mut self.atlas,
            &self.viewport,
            areas,
            &mut self.swash_cache,
        );

        let srgb_to_lin = |c: f32| -> f64 {
            let c = f64::from(c);
            if c <= 0.04045 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        };
        let bg = p.config.canvas_background.rgba();
        let clear_rgb = if self.surface_is_srgb {
            wgpu::Color {
                r: srgb_to_lin(bg[0]),
                g: srgb_to_lin(bg[1]),
                b: srgb_to_lin(bg[2]),
                a: 1.0,
            }
        } else {
            wgpu::Color {
                r: f64::from(bg[0]),
                g: f64::from(bg[1]),
                b: f64::from(bg[2]),
                a: 1.0,
            }
        };

        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("imgview-frame"),
            });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("main-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(clear_rgb),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });

            if p.overview.is_none()
                && let Some(ref img_bg) = self.current_image_bg
            {
                pass.set_pipeline(&self.image_pipeline);
                pass.set_bind_group(0, img_bg, &[]);
                pass.draw(0..6, 0..1);
            }

            if let Some(ref rb) = self.ui_rect_buf
                && pre_thumb_rect_count > 0
            {
                pass.set_pipeline(&self.ui_rect_pipeline);
                pass.set_bind_group(0, &self.ui_globals_bg, &[]);
                pass.set_vertex_buffer(0, rb.slice(..rect_bytes));
                pass.draw(0..6, 0..(pre_thumb_rect_count as u32));
            }

            if !thumb_draws.is_empty() {
                pass.set_pipeline(&self.thumb_pipeline);
                for (path, _) in &thumb_draws {
                    if let Some(entry) = self.thumb_entry(path, p.overview.is_some()) {
                        pass.set_bind_group(0, &entry.bind_group, &[]);
                        pass.draw(0..6, 0..1);
                    }
                }
            }

            // The overview's texts belong between its cards and the menus above them.
            let overview_texts =
                self.overview_text_renderer.as_ref().filter(|_| p.overview.is_some());
            let layers = if overview_texts.is_some() {
                [pre_thumb_rect_count..pre_menu_rect_count, pre_menu_rect_count..rects.len()]
            } else {
                [pre_thumb_rect_count..rects.len(), 0..0]
            };
            for (i, layer) in layers.into_iter().enumerate() {
                if let Some(ref rb) = self.ui_rect_buf
                    && !layer.is_empty()
                {
                    pass.set_pipeline(&self.ui_rect_pipeline);
                    pass.set_bind_group(0, &self.ui_globals_bg, &[]);
                    pass.set_vertex_buffer(0, rb.slice(..rect_bytes));
                    pass.draw(0..6, (layer.start as u32)..(layer.end as u32));
                }
                if i == 0
                    && let Some(renderer) = overview_texts
                {
                    let _ = renderer.render(&self.atlas, &self.viewport, &mut pass);
                }
            }

            let _ = self.text_renderer.render(&self.atlas, &self.viewport, &mut pass);
        }

        self.queue.submit(Some(encoder.finish()));
        self.queue.present(frame);
        self.atlas.trim();
        RenderOutcome::Ok
    }
}

/// One thumbnail card, shared by the gallery strip and the folder overview.
#[allow(clippy::too_many_arguments)]
fn push_card<F>(
    out: &mut CardLayers<'_>,
    push_rect: &F,
    frame: &CardFrame<'_>,
    card: &GalleryItemLayout,
    path: &Path,
    thumb: Option<&CachedThumbEntry>,
    rating_meta: ImageRatingMeta,
    highlight: CardHighlight,
    is_hovered: bool,
    name_chars: usize,
    clip: DipRect,
) where
    F: Fn(&mut Vec<RectInstance>, DipRect, DipRect, [f32; 4], [f32; 4], f32, f32),
{
    let config = frame.config;
    let s = frame.scale;
    let accepted_border =
        config.gallery_accepted_border && rating_meta.pick_label == PICK_ACCEPTED;
    let (fill, border, border_w) = if highlight == CardHighlight::Accent {
        (config.accent_color.fill_rgba(), config.accent_color.border_rgba(), 1.5)
    } else {
        let fill = if is_hovered { COL_HOVER } else { [0.18, 0.19, 0.21, 0.9] };
        if highlight == CardHighlight::Cursor {
            (fill, COL_MUTED, 1.25)
        } else if accepted_border {
            (fill, COL_GREEN, 1.25)
        } else {
            (fill, COL_BORDER, if is_hovered { 1.0 } else { 0.75 })
        }
    };
    push_rect(out.rects, card.card_rect, clip, fill, border, 6.0, border_w);

    let thumb_rect = if config.gallery_filenames {
        card.thumb_rect
    } else {
        DipRect {
            bottom: card.label_rect.bottom,
            ..card.thumb_rect
        }
    };

    if let Some(thumb) = thumb {
        let (dst, thumb_clip, dim_rect) = if config.gallery_thumbnail_fill {
            let clipped = DipRect {
                left: thumb_rect.left.max(clip.left),
                top: thumb_rect.top.max(clip.top),
                right: thumb_rect.right.min(clip.right),
                bottom: thumb_rect.bottom.min(clip.bottom),
            };
            (fill_rect_cover(thumb_rect, thumb.width, thumb.height), clipped, thumb_rect)
        } else {
            let fit = fit_rect_inside(thumb_rect, thumb.width, thumb.height);
            (fit, clip, fit)
        };
        out.thumbs.push((
            path.to_path_buf(),
            ThumbUniforms {
                surface: [frame.surface_px[0], frame.surface_px[1], 0.0, 0.0],
                rect: [dst.left * s, dst.top * s, dst.width() * s, dst.height() * s],
                clip: [
                    thumb_clip.left * s,
                    thumb_clip.top * s,
                    thumb_clip.right * s,
                    thumb_clip.bottom * s,
                ],
                flags: [frame.is_srgb, 0.0, 0.0, 0.0],
            },
        ));
        if config.gallery_rejected_dim && rating_meta.pick_label == PICK_REJECTED {
            push_rect(out.overlay, dim_rect, clip, [0.08, 0.08, 0.10, 0.54], [0.0; 4], 2.0, 0.0);
        }
    }

    if config.gallery_flag_dots {
        let color = match rating_meta.pick_label {
            PICK_ACCEPTED => Some(COL_GREEN),
            PICK_REJECTED => Some(COL_RED),
            _ => None,
        };
        if let Some(color) = color {
            let dot = DipRect::new(thumb_rect.right - 10.0, thumb_rect.top + 2.0, 8.0, 8.0);
            push_rect(out.overlay, dot, clip, color, [0.0; 4], 4.0, 0.0);
        }
    }
    if config.gallery_star_badges && rating_meta.rating > 0 {
        let pill = DipRect::new(thumb_rect.left + 2.0, thumb_rect.bottom - 13.0, 26.0, 12.0);
        push_rect(out.overlay, pill, clip, COL_BADGE_BG, [0.0; 4], 3.0, 0.0);
        out.texts.push(TextSpec {
            text: format!("{}★", rating_meta.rating),
            rect: pill,
            clip,
            font_size_dip: 9.5,
            color: TXT_GOLD,
            bold: true,
            center_h: true,
            center_v: true,
        });
    }

    if config.gallery_filenames {
        let name = path
            .file_name()
            .map(|n| truncate_middle(&n.to_string_lossy(), name_chars))
            .unwrap_or_default();
        out.texts.push(TextSpec {
            text: name,
            rect: card.label_rect,
            clip,
            font_size_dip: 10.0,
            color: if highlight == CardHighlight::Accent { TXT_PRIMARY } else { TXT_MUTED },
            bold: false,
            center_h: true,
            center_v: true,
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_toolbar_icon_rects<F1, F2>(
    rects: &mut Vec<RectInstance>,
    icon: ToolbarIcon,
    cx: f32,
    cy: f32,
    c: [f32; 4],
    push_rect: &F1,
    push_line: &F2,
    clip: DipRect,
) where
    F1: Fn(&mut Vec<RectInstance>, DipRect, DipRect, [f32; 4], [f32; 4], f32, f32),
    F2: Fn(&mut Vec<RectInstance>, f32, f32, f32, f32, f32, [f32; 4]),
{
    match icon {
        ToolbarIcon::Prev => {
            push_line(rects, cx + 2.5, cy - 5.0, cx - 2.5, cy, 1.8, c);
            push_line(rects, cx - 2.5, cy, cx + 2.5, cy + 5.0, 1.8, c);
        }
        ToolbarIcon::Next => {
            push_line(rects, cx - 2.5, cy - 5.0, cx + 2.5, cy, 1.8, c);
            push_line(rects, cx + 2.5, cy, cx - 2.5, cy + 5.0, 1.8, c);
        }
        ToolbarIcon::RotateCcw => {
            push_rect(rects, DipRect::new(cx - 5.5, cy - 5.5, 11.0, 11.0), clip, [0.0; 4], c, 5.5, 1.5);
            push_rect(rects, DipRect::new(cx - 6.0, cy - 6.0, 4.0, 4.0), clip, c, [0.0; 4], 1.0, 0.0);
        }
        ToolbarIcon::RotateCw => {
            push_rect(rects, DipRect::new(cx - 5.5, cy - 5.5, 11.0, 11.0), clip, [0.0; 4], c, 5.5, 1.5);
            push_rect(rects, DipRect::new(cx + 2.0, cy - 6.0, 4.0, 4.0), clip, c, [0.0; 4], 1.0, 0.0);
        }
        ToolbarIcon::FlipH => {
            push_line(rects, cx, cy - 6.0, cx, cy + 6.0, 1.5, c);
            push_rect(rects, DipRect::new(cx - 6.0, cy - 3.5, 4.0, 7.0), clip, c, [0.0; 4], 1.0, 0.0);
            push_rect(rects, DipRect::new(cx + 2.0, cy - 3.5, 4.0, 7.0), clip, [0.0; 4], c, 1.0, 1.2);
        }
        ToolbarIcon::FlipV => {
            push_line(rects, cx - 6.0, cy, cx + 6.0, cy, 1.5, c);
            push_rect(rects, DipRect::new(cx - 3.5, cy - 6.0, 7.0, 4.0), clip, c, [0.0; 4], 1.0, 0.0);
            push_rect(rects, DipRect::new(cx - 3.5, cy + 2.0, 7.0, 4.0), clip, [0.0; 4], c, 1.0, 1.2);
        }
        ToolbarIcon::Fit => {
            push_rect(rects, DipRect::new(cx - 6.0, cy - 5.0, 12.0, 10.0), clip, [0.0; 4], c, 1.5, 1.5);
            push_rect(rects, DipRect::new(cx - 2.0, cy - 2.0, 4.0, 4.0), clip, c, [0.0; 4], 0.5, 0.0);
        }
        ToolbarIcon::Zoom100 => {
            push_rect(rects, DipRect::new(cx - 5.5, cy - 5.5, 11.0, 11.0), clip, [0.0; 4], c, 5.5, 1.4);
            push_line(rects, cx - 1.0, cy - 2.5, cx - 1.0, cy + 2.5, 1.4, c);
            push_line(rects, cx + 2.0, cy - 2.5, cx + 2.0, cy + 2.5, 1.4, c);
        }
        ToolbarIcon::Checkerboard => {
            push_rect(rects, DipRect::new(cx - 5.0, cy - 5.0, 5.0, 5.0), clip, c, [0.0; 4], 0.0, 0.0);
            push_rect(rects, DipRect::new(cx, cy, 5.0, 5.0), clip, c, [0.0; 4], 0.0, 0.0);
            push_rect(rects, DipRect::new(cx - 5.0, cy - 5.0, 10.0, 10.0), clip, [0.0; 4], c, 0.0, 1.0);
        }
        ToolbarIcon::RawDemosaic => {
            push_rect(rects, DipRect::new(cx - 6.5, cy - 5.0, 13.0, 10.0), clip, [0.0; 4], c, 2.0, 1.4);
            push_rect(rects, DipRect::new(cx - 2.5, cy - 2.5, 5.0, 5.0), clip, c, [0.0; 4], 2.5, 0.0);
        }
        ToolbarIcon::Gallery => {
            for dx in [-6.0, -1.5, 3.0] {
                push_rect(rects, DipRect::new(cx + dx, cy - 4.0, 3.5, 8.0), clip, c, [0.0; 4], 0.8, 0.0);
            }
        }
        ToolbarIcon::Filter => {
            push_line(rects, cx - 6.0, cy - 5.0, cx + 6.0, cy - 5.0, 1.5, c);
            push_line(rects, cx - 4.0, cy - 1.0, cx + 4.0, cy - 1.0, 1.5, c);
            push_line(rects, cx - 1.8, cy + 3.0, cx + 1.8, cy + 3.0, 1.5, c);
        }
        ToolbarIcon::Sort => {
            push_line(rects, cx - 4.0, cy - 5.0, cx - 4.0, cy + 5.0, 1.5, c);
            push_line(rects, cx - 6.5, cy + 2.5, cx - 4.0, cy + 5.0, 1.5, c);
            push_line(rects, cx - 1.5, cy + 2.5, cx - 4.0, cy + 5.0, 1.5, c);
            push_line(rects, cx + 0.5, cy - 4.5, cx + 3.5, cy - 4.5, 1.5, c);
            push_line(rects, cx + 0.5, cy, cx + 5.25, cy, 1.5, c);
            push_line(rects, cx + 0.5, cy + 4.5, cx + 7.0, cy + 4.5, 1.5, c);
        }
        ToolbarIcon::Overview => {
            for dy in [-6.0, -1.75, 2.5] {
                for dx in [-6.0, -1.75, 2.5] {
                    push_rect(rects, DipRect::new(cx + dx, cy + dy, 3.5, 3.5), clip, c, [0.0; 4], 0.8, 0.0);
                }
            }
        }
        ToolbarIcon::Reveal => {
            push_rect(rects, DipRect::new(cx - 6.0, cy - 4.0, 12.0, 9.0), clip, [0.0; 4], c, 1.5, 1.4);
            push_rect(rects, DipRect::new(cx - 6.0, cy - 6.0, 5.5, 3.0), clip, c, [0.0; 4], 1.0, 0.0);
        }
        ToolbarIcon::OpenFile => {
            push_rect(rects, DipRect::new(cx - 6.0, cy - 5.0, 12.0, 10.0), clip, [0.0; 4], c, 1.5, 1.4);
            push_line(rects, cx, cy - 2.5, cx, cy + 3.0, 1.4, c);
            push_line(rects, cx - 2.5, cy - 0.5, cx, cy - 3.0, 1.4, c);
            push_line(rects, cx + 2.5, cy - 0.5, cx, cy - 3.0, 1.4, c);
        }
        ToolbarIcon::Menu => {
            for dy in [-4.0, 0.0, 4.0] {
                push_line(rects, cx - 5.5, cy + dy, cx + 5.5, cy + dy, 1.6, c);
            }
        }
    }
}

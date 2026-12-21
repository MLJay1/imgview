use crate::core::canvas::{CanvasCamera, ViewTransform, ViewportRect};
use windows::Win32::Foundation::{D2DERR_RECREATE_TARGET, HMODULE, HWND, RECT};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_IGNORE, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
    D2D_POINT_2F, D2D_RECT_F,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, D2D1_ANTIALIAS_MODE_ALIASED, D2D1_BITMAP_BRUSH_PROPERTIES1,
    D2D1_BITMAP_OPTIONS_CANNOT_DRAW, D2D1_BITMAP_OPTIONS_NONE, D2D1_BITMAP_OPTIONS_TARGET,
    D2D1_BITMAP_PROPERTIES1, D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_DRAW_TEXT_OPTIONS_NONE,
    D2D1_EXTEND_MODE_WRAP, D2D1_FACTORY_TYPE_SINGLE_THREADED,
    D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, D2D1_INTERPOLATION_MODE_LINEAR,
    D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR, ID2D1Bitmap1, ID2D1BitmapBrush1, ID2D1Device,
    ID2D1DeviceContext, ID2D1Factory1, ID2D1SolidColorBrush,
};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_11_0,
    D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, D3D11_BIND_SHADER_RESOURCE, D3D11_CPU_ACCESS_WRITE,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_WRITE, D3D11_MAP_WRITE_DISCARD,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
    D3D11_USAGE_DYNAMIC, D3D11_USAGE_STAGING, ID3D11Device,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, DWRITE_FACTORY_TYPE_SHARED,
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_NORMAL,
    DWRITE_MEASURING_MODE_NATURAL, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_CENTER,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGIDevice, IDXGIFactory2, IDXGISurface, IDXGISwapChain1, DXGI_ERROR_DEVICE_REMOVED,
    DXGI_ERROR_DEVICE_RESET, DXGI_PRESENT, DXGI_SCALING_NONE, DXGI_SWAP_CHAIN_DESC1,
    DXGI_SWAP_CHAIN_FLAG, DXGI_SWAP_EFFECT_FLIP_DISCARD, DXGI_USAGE_RENDER_TARGET_OUTPUT,
};
use windows::Win32::UI::WindowsAndMessaging::GetClientRect;
use windows::core::{w, Error, Interface, Result};
use windows_numerics::Matrix3x2;

pub const TOOLBAR_HEIGHT_DIP: f32 = 40.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderOutcome {
    Ok,
    DeviceLost,
}

struct LazyTextResources {
    _factory: IDWriteFactory,
    empty_format: IDWriteTextFormat,
}

struct DeviceResources {
    d3d_device: ID3D11Device,
    _d2d_factory: ID2D1Factory1,
    _d2d_device: ID2D1Device,
    d2d_context: ID2D1DeviceContext,
    swap_chain: IDXGISwapChain1,
    target_bitmap: Option<ID2D1Bitmap1>,
    bar_brush: ID2D1SolidColorBrush,
    border_brush: ID2D1SolidColorBrush,
    text_brush: ID2D1SolidColorBrush,
    checker_brush: Option<ID2D1BitmapBrush1>,
}

pub struct D2DRenderer {
    hwnd: HWND,
    dev: DeviceResources,
    current_image: Option<ID2D1Bitmap1>,
    text_res: Option<LazyTextResources>,
    width_px: u32,
    height_px: u32,
    dpi: f32,
}

fn is_device_lost_error(err: &Error) -> bool {
    let code = err.code();
    code == D2DERR_RECREATE_TARGET
        || code == DXGI_ERROR_DEVICE_REMOVED
        || code == DXGI_ERROR_DEVICE_RESET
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
    let row_bytes = (width as usize) * 4;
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

    // Fast 1-texture path: D3D11_USAGE_DYNAMIC + Map(WRITE_DISCARD) avoids allocating
    // a second staging texture, avoids CopyResource, and works inside AppContainer sandboxes.
    let dyn_desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DYNAMIC,
        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
        CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
        MiscFlags: 0,
    };

    unsafe {
        let imm_ctx = d3d_device.GetImmediateContext()?;
        let mut dyn_tex_opt = None;
        if d3d_device
            .CreateTexture2D(&dyn_desc, None, Some(&mut dyn_tex_opt))
            .is_ok()
            && let Some(dyn_tex) = dyn_tex_opt
        {
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            if imm_ctx
                .Map(&dyn_tex, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))
                .is_ok()
            {
                copy_rows(bgra, mapped.pData as *mut u8, row_bytes, mapped.RowPitch as usize, height as usize);
                imm_ctx.Unmap(&dyn_tex, 0);
                if let Ok(surface) = dyn_tex.cast::<IDXGISurface>()
                    && let Ok(bmp) = d2d_context.CreateBitmapFromDxgiSurface(&surface, Some(&props))
                {
                    return Ok(bmp);
                }
            }
        }

        // Fallback path for any driver rejecting DYNAMIC DXGI surfaces in Direct2D:
        // DEFAULT texture + STAGING upload (no synchronous Flush needed on same immediate context).
        let tex_desc = D3D11_TEXTURE2D_DESC {
            Usage: D3D11_USAGE_DEFAULT,
            CPUAccessFlags: 0,
            ..dyn_desc
        };
        let mut tex_opt = None;
        d3d_device.CreateTexture2D(&tex_desc, None, Some(&mut tex_opt))?;
        let tex = tex_opt.expect("D3D11 texture created");

        let stg_desc = D3D11_TEXTURE2D_DESC {
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
            ..tex_desc
        };
        let mut stg_opt = None;
        d3d_device.CreateTexture2D(&stg_desc, None, Some(&mut stg_opt))?;
        let stg = stg_opt.expect("D3D11 staging texture created");

        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        imm_ctx.Map(&stg, 0, D3D11_MAP_WRITE, 0, Some(&mut mapped))?;
        copy_rows(bgra, mapped.pData as *mut u8, row_bytes, mapped.RowPitch as usize, height as usize);
        imm_ctx.Unmap(&stg, 0);
        imm_ctx.CopyResource(&tex, &stg);

        let surface: IDXGISurface = tex.cast()?;
        d2d_context.CreateBitmapFromDxgiSurface(&surface, Some(&props))
    }
}

#[inline]
unsafe fn copy_rows(
    src: &[u8],
    dst: *mut u8,
    row_bytes: usize,
    dst_pitch: usize,
    height: usize,
) {
    unsafe {
        if dst_pitch == row_bytes {
            std::ptr::copy_nonoverlapping(src.as_ptr(), dst, row_bytes * height);
        } else {
            for y in 0..height {
                std::ptr::copy_nonoverlapping(
                    src.as_ptr().add(y * row_bytes),
                    dst.add(y * dst_pitch),
                    row_bytes,
                );
            }
        }
    }
}

impl DeviceResources {
    unsafe fn new(hwnd: HWND, width_px: u32, height_px: u32, dpi: f32) -> Result<Self> {
        unsafe {
            let d3d_device = create_d3d11_device()?;
            let dxgi_device: IDXGIDevice = d3d_device.cast()?;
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
                BufferCount: 2,
                Scaling: DXGI_SCALING_NONE,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                AlphaMode: DXGI_ALPHA_MODE_IGNORE,
                Flags: 0,
            };

            let swap_chain =
                dxgi_factory.CreateSwapChainForHwnd(&d3d_device, hwnd, &swap_desc, None, None)?;

            let d2d_factory: ID2D1Factory1 =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let d2d_device = d2d_factory.CreateDevice(&dxgi_device)?;
            let d2d_context = d2d_device.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
            d2d_context.SetDpi(dpi, dpi);

            let bar_brush = d2d_context.CreateSolidColorBrush(
                &D2D1_COLOR_F {
                    r: 0.149,
                    g: 0.149,
                    b: 0.169,
                    a: 1.0,
                },
                None,
            )?;
            let border_brush = d2d_context.CreateSolidColorBrush(
                &D2D1_COLOR_F {
                    r: 0.215,
                    g: 0.215,
                    b: 0.245,
                    a: 1.0,
                },
                None,
            )?;
            let text_brush = d2d_context.CreateSolidColorBrush(
                &D2D1_COLOR_F {
                    r: 0.72,
                    g: 0.74,
                    b: 0.78,
                    a: 1.0,
                },
                None,
            )?;

            let mut res = Self {
                d3d_device,
                _d2d_factory: d2d_factory,
                _d2d_device: d2d_device,
                d2d_context,
                swap_chain,
                target_bitmap: None,
                bar_brush,
                border_brush,
                text_brush,
                checker_brush: None,
            };
            res.bind_backbuffer(dpi)?;
            Ok(res)
        }
    }

    unsafe fn bind_backbuffer(&mut self, dpi: f32) -> Result<()> {
        unsafe {
            let back_buffer: IDXGISurface = self.swap_chain.GetBuffer(0)?;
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
            // Subtle dark-Fluent 16x16 checkerboard (8x8 tiles: #2A2A30 and #383840).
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
                upload_bgra_to_d2d_bitmap(&self.d3d_device, &self.d2d_context, TILE, TILE, &pixels, false)?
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
    pub fn new(hwnd: HWND, dpi: f32) -> Result<Self> {
        unsafe {
            let mut rect = RECT::default();
            let _ = GetClientRect(hwnd, &mut rect);
            let width_px = (rect.right - rect.left).max(1) as u32;
            let height_px = (rect.bottom - rect.top).max(1) as u32;
            let dev = DeviceResources::new(hwnd, width_px, height_px, dpi)?;
            Ok(Self {
                hwnd,
                dev,
                current_image: None,
                text_res: None,
                width_px,
                height_px,
                dpi,
            })
        }
    }

    pub fn recreate_device(&mut self) -> Result<()> {
        self.current_image = None;
        unsafe {
            self.dev = DeviceResources::new(self.hwnd, self.width_px, self.height_px, self.dpi)?;
        }
        Ok(())
    }

    pub fn set_dpi(&mut self, dpi: f32) {
        self.dpi = dpi.max(96.0);
        unsafe {
            self.dev.d2d_context.SetDpi(self.dpi, self.dpi);
        }
    }

    pub fn resize(&mut self, width_px: u32, height_px: u32) -> Result<()> {
        let w = width_px.max(1);
        let h = height_px.max(1);
        if w == self.width_px && h == self.height_px {
            return Ok(());
        }
        self.width_px = w;
        self.height_px = h;
        unsafe {
            self.dev.d2d_context.SetTarget(None);
            self.dev.target_bitmap = None;
            self.dev.swap_chain.ResizeBuffers(
                0,
                w,
                h,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                DXGI_SWAP_CHAIN_FLAG(0),
            )?;
            self.dev.bind_backbuffer(self.dpi)?;
        }
        Ok(())
    }

    #[inline]
    pub fn toolbar_height_px(&self, toolbar_visible: bool) -> f32 {
        if toolbar_visible {
            (TOOLBAR_HEIGHT_DIP * (self.dpi / 96.0)).round()
        } else {
            0.0
        }
    }

    /// Canvas viewport in **physical screen pixels** (so 100% zoom is true 1:1 on HiDPI displays).
    pub fn canvas_viewport_px(&self, toolbar_visible: bool) -> ViewportRect {
        let top = self.toolbar_height_px(toolbar_visible);
        ViewportRect {
            x: 0.0,
            y: top,
            width: (self.width_px as f32).max(1.0),
            height: (self.height_px as f32 - top).max(1.0),
        }
    }

    pub fn clear_image(&mut self) {
        self.current_image = None;
    }

    pub fn upload_image(
        &mut self,
        width: u32,
        height: u32,
        bgra: &[u8],
        has_alpha: bool,
    ) -> Result<()> {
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
        Ok(())
    }

    fn ensure_text_resources(&mut self) -> Result<&IDWriteTextFormat> {
        if self.text_res.is_none() {
            unsafe {
                let factory: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
                let empty_format = factory.CreateTextFormat(
                    w!("Segoe UI"),
                    None,
                    DWRITE_FONT_WEIGHT_NORMAL,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    14.0,
                    w!("en-us"),
                )?;
                empty_format.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
                empty_format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                self.text_res = Some(LazyTextResources {
                    _factory: factory,
                    empty_format,
                });
            }
        }
        Ok(&self.text_res.as_ref().unwrap().empty_format)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &mut self,
        camera: &CanvasCamera,
        transform: ViewTransform,
        img_tex_size: Option<(u32, u32)>,
        img_has_alpha: bool,
        checkerboard_enabled: bool,
        toolbar_visible: bool,
        interactive_motion: bool,
        status_hint: Option<&str>,
        suppress_empty_prompt: bool,
    ) -> Result<RenderOutcome> {
        let viewport_px = self.canvas_viewport_px(toolbar_visible);
        let needs_checker = self.current_image.is_some() && img_has_alpha && checkerboard_enabled;
        if needs_checker {
            let _ = unsafe { self.dev.ensure_checker_brush() };
        }
        let show_text = self.current_image.is_none() && (status_hint.is_some() || !suppress_empty_prompt);
        if show_text {
            let _ = self.ensure_text_resources();
        }

        let dip_scale = 96.0 / self.dpi.max(1.0);
        let client_w_dip = self.width_px as f32 * dip_scale;

        unsafe {
            let ctx = &self.dev.d2d_context;
            ctx.BeginDraw();
            // --- Pass 1: Physical-pixel space for razor-sharp 1:1 image rendering ---
            ctx.SetDpi(96.0, 96.0);
            ctx.SetTransform(&Matrix3x2::identity());
            ctx.Clear(Some(&D2D1_COLOR_F {
                r: 0.118,
                g: 0.118,
                b: 0.133,
                a: 1.0,
            }));

            let clip_px = D2D_RECT_F {
                left: viewport_px.x,
                top: viewport_px.y,
                right: viewport_px.x + viewport_px.width,
                bottom: viewport_px.y + viewport_px.height,
            };
            ctx.PushAxisAlignedClip(&clip_px, D2D1_ANTIALIAS_MODE_ALIASED);

            if let (Some(bitmap), Some((tex_w, tex_h))) = (&self.current_image, img_tex_size) {
                let mat = build_canvas_matrix(camera, transform, viewport_px);
                let dst_rect = D2D_RECT_F {
                    left: -(tex_w as f32) * 0.5,
                    top: -(tex_h as f32) * 0.5,
                    right: (tex_w as f32) * 0.5,
                    bottom: (tex_h as f32) * 0.5,
                };

                // Optional checkerboard behind transparent images in screen-aligned tile size.
                if needs_checker && let Some(checker) = &self.dev.checker_brush {
                    let (ew, eh) = transform.effective_dimensions(tex_w, tex_h);
                    let (l, t, r, b) = camera.image_screen_bounds(ew, eh, viewport_px);
                    ctx.SetTransform(&Matrix3x2::identity());
                    ctx.FillRectangle(
                        &D2D_RECT_F {
                            left: l,
                            top: t,
                            right: r,
                            bottom: b,
                        },
                        checker,
                    );
                }

                ctx.SetTransform(&mat);
                // Adaptive quality: fast LINEAR while actively dragging/zooming, crisp HIGH_QUALITY_CUBIC at rest.
                let interp = if camera.zoom > 2.0 {
                    D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR
                } else if camera.zoom < 1.0 && !interactive_motion {
                    D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC
                } else {
                    D2D1_INTERPOLATION_MODE_LINEAR
                };

                let src_rect = D2D_RECT_F {
                    left: 0.0,
                    top: 0.0,
                    right: tex_w as f32,
                    bottom: tex_h as f32,
                };
                ctx.DrawBitmap(
                    bitmap,
                    Some(&dst_rect),
                    1.0,
                    interp,
                    Some(&src_rect),
                    None,
                );
            }

            ctx.PopAxisAlignedClip();

            // --- Pass 2: DIP space for Windows 11 DPI-scaled UI chrome & typography ---
            ctx.SetDpi(self.dpi, self.dpi);
            ctx.SetTransform(&Matrix3x2::identity());

            if show_text && let Some(text_res) = &self.text_res {
                let msg = status_hint.unwrap_or("Drop an image here or press Ctrl+O to open");
                let wide: Vec<u16> = msg.encode_utf16().collect();
                let top_dip = if toolbar_visible { TOOLBAR_HEIGHT_DIP } else { 0.0 };
                let text_rect = D2D_RECT_F {
                    left: 0.0,
                    top: top_dip,
                    right: client_w_dip,
                    bottom: self.height_px as f32 * dip_scale,
                };
                ctx.DrawText(
                    &wide,
                    &text_res.empty_format,
                    &text_rect,
                    &self.dev.text_brush,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                    DWRITE_MEASURING_MODE_NATURAL,
                );
            }

            if toolbar_visible {
                let bar_rect = D2D_RECT_F {
                    left: 0.0,
                    top: 0.0,
                    right: client_w_dip,
                    bottom: TOOLBAR_HEIGHT_DIP,
                };
                ctx.FillRectangle(&bar_rect, &self.dev.bar_brush);
                ctx.DrawLine(
                    D2D_POINT_2F {
                        x: 0.0,
                        y: TOOLBAR_HEIGHT_DIP - 0.5,
                    },
                    D2D_POINT_2F {
                        x: client_w_dip,
                        y: TOOLBAR_HEIGHT_DIP - 0.5,
                    },
                    &self.dev.border_brush,
                    1.0,
                    None,
                );
            }

            if let Err(err) = ctx.EndDraw(None, None) {
                return if is_device_lost_error(&err) {
                    Ok(RenderOutcome::DeviceLost)
                } else {
                    Err(err)
                };
            }
            if let Err(err) = self.dev.swap_chain.Present(1, DXGI_PRESENT(0)).ok() {
                return if is_device_lost_error(&err) {
                    Ok(RenderOutcome::DeviceLost)
                } else {
                    Err(err)
                };
            }
        }
        Ok(RenderOutcome::Ok)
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
    use windows::Win32::Graphics::Direct2D::Common::D2D_SIZE_U;
    use windows::Win32::Graphics::Direct2D::{
        D2D1_BITMAP_OPTIONS_CPU_READ, D2D1_MAP_OPTIONS_READ,
    };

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

            // Asymmetric 40x10 BGRA bitmap: left half Red, right half Blue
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

            // Rotate 90° CW: left half (Red) goes to TOP, right half (Blue) goes to BOTTOM.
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
            ctx.Clear(Some(&D2D1_COLOR_F {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 1.0,
            }));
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

            // Top center (50, 20) must be Red [0, 0, 255]
            let top_off = (20 * mapped.pitch + 50 * 4) as usize;
            assert_eq!(slice[top_off + 2], 255);
            assert_eq!(slice[top_off], 0);
            // Bottom center (50, 80) must be Blue [255, 0, 0]
            let bot_off = (80 * mapped.pitch + 50 * 4) as usize;
            assert_eq!(slice[bot_off], 255);
            assert_eq!(slice[bot_off + 2], 0);
            // Outer side (5, 50) must be black background
            let side_off = (50 * mapped.pitch + 5 * 4) as usize;
            assert_eq!(slice[side_off], 0);
            assert_eq!(slice[side_off + 2], 0);

            staging.Unmap().unwrap();
        }
    }
}

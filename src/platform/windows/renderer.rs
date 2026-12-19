use crate::core::canvas::{CanvasCamera, ViewTransform, ViewportRect};
use std::ffi::c_void;
use windows::Win32::Foundation::{HMODULE, HWND, RECT};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, D2D1_ANTIALIAS_MODE_ALIASED, D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
    D2D1_BITMAP_OPTIONS_NONE, D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES1,
    D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_FACTORY_TYPE_SINGLE_THREADED,
    D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, D2D1_INTERPOLATION_MODE_LINEAR,
    D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR, ID2D1Bitmap1, ID2D1Device, ID2D1DeviceContext,
    ID2D1Factory1, ID2D1SolidColorBrush,
};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT, D2D_RECT_F, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_11_0,
    D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, D3D11_BIND_SHADER_RESOURCE, D3D11_CPU_ACCESS_WRITE,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_WRITE, D3D11_MAPPED_SUBRESOURCE,
    D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING,
    ID3D11Device,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, DWRITE_FACTORY_TYPE_SHARED,
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_NORMAL,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_CENTER,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGIDevice, IDXGIFactory2, IDXGISurface, IDXGISwapChain1, DXGI_PRESENT, DXGI_SCALING_NONE,
    DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG, DXGI_SWAP_EFFECT_FLIP_DISCARD,
    DXGI_USAGE_RENDER_TARGET_OUTPUT,
};
use windows::Win32::UI::WindowsAndMessaging::GetClientRect;
use windows::core::{w, Interface, Result};
use windows_numerics::Matrix3x2;

pub const TOOLBAR_HEIGHT_DIP: f32 = 40.0;

pub struct D2DRenderer {
    _d3d_device: ID3D11Device,
    _d2d_factory: ID2D1Factory1,
    _d2d_device: ID2D1Device,
    d2d_context: ID2D1DeviceContext,
    swap_chain: IDXGISwapChain1,
    target_bitmap: Option<ID2D1Bitmap1>,
    current_image: Option<ID2D1Bitmap1>,
    _dwrite_factory: IDWriteFactory,
    empty_text_format: IDWriteTextFormat,
    bg_brush: ID2D1SolidColorBrush,
    bar_brush: ID2D1SolidColorBrush,
    border_brush: ID2D1SolidColorBrush,
    text_brush: ID2D1SolidColorBrush,
    width_px: u32,
    height_px: u32,
    dpi: f32,
}

impl D2DRenderer {
    pub fn new(hwnd: HWND, dpi: f32) -> Result<Self> {
        unsafe {
            let mut rect = RECT::default();
            let _ = GetClientRect(hwnd, &mut rect);
            let width_px = (rect.right - rect.left).max(1) as u32;
            let height_px = (rect.bottom - rect.top).max(1) as u32;

            let feature_levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
            let mut d3d_device_opt = None;
            let res = D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&feature_levels),
                D3D11_SDK_VERSION,
                Some(&mut d3d_device_opt),
                None,
                None,
            );
            if res.is_err() {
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
            let d3d_device = d3d_device_opt.expect("D3D11 device created");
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

            let dwrite_factory: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let empty_text_format = dwrite_factory.CreateTextFormat(
                w!("Segoe UI"),
                None,
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                14.0,
                w!("en-us"),
            )?;
            empty_text_format.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
            empty_text_format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;

            let bg_brush = d2d_context.CreateSolidColorBrush(
                &D2D1_COLOR_F {
                    r: 0.118,
                    g: 0.118,
                    b: 0.133,
                    a: 1.0,
                },
                None,
            )?;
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

            let mut renderer = Self {
                _d3d_device: d3d_device,
                _d2d_factory: d2d_factory,
                _d2d_device: d2d_device,
                d2d_context,
                swap_chain,
                target_bitmap: None,
                current_image: None,
                _dwrite_factory: dwrite_factory,
                empty_text_format,
                bg_brush,
                bar_brush,
                border_brush,
                text_brush,
                width_px,
                height_px,
                dpi,
            };
            renderer.bind_backbuffer()?;
            Ok(renderer)
        }
    }

    unsafe fn bind_backbuffer(&mut self) -> Result<()> {
        unsafe {
            let back_buffer: IDXGISurface = self.swap_chain.GetBuffer(0)?;
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: self.dpi,
                dpiY: self.dpi,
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

    pub fn set_dpi(&mut self, dpi: f32) {
        self.dpi = dpi;
        unsafe {
            self.d2d_context.SetDpi(dpi, dpi);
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
            self.d2d_context.SetTarget(None);
            self.target_bitmap = None;
            self.swap_chain.ResizeBuffers(
                0,
                w,
                h,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                DXGI_SWAP_CHAIN_FLAG(0),
            )?;
            self.bind_backbuffer()?;
        }
        Ok(())
    }

    pub fn client_size_dip(&self) -> (f32, f32) {
        let scale = 96.0 / self.dpi.max(1.0);
        (self.width_px as f32 * scale, self.height_px as f32 * scale)
    }

    pub fn canvas_viewport(&self, toolbar_visible: bool) -> ViewportRect {
        let (w, h) = self.client_size_dip();
        let top = if toolbar_visible {
            TOOLBAR_HEIGHT_DIP
        } else {
            0.0
        };
        ViewportRect {
            x: 0.0,
            y: top,
            width: w.max(1.0),
            height: (h - top).max(1.0),
        }
    }

    pub fn upload_image(&mut self, width: u32, height: u32, bgra_premul: &[u8]) -> Result<()> {
        unsafe {
            let tex_desc = D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut tex_opt = None;
            self._d3d_device
                .CreateTexture2D(&tex_desc, None, Some(&mut tex_opt))?;
            let tex = tex_opt.expect("D3D11 texture created");

            let stg_desc = D3D11_TEXTURE2D_DESC {
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                ..tex_desc
            };
            let mut stg_opt = None;
            self._d3d_device
                .CreateTexture2D(&stg_desc, None, Some(&mut stg_opt))?;
            let stg = stg_opt.expect("D3D11 staging texture created");

            let imm_ctx = self._d3d_device.GetImmediateContext()?;
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            imm_ctx.Map(&stg, 0, D3D11_MAP_WRITE, 0, Some(&mut mapped))?;
            let row_bytes = (width * 4) as usize;
            let dst_pitch = mapped.RowPitch as usize;
            for y in 0..(height as usize) {
                let src_ptr = bgra_premul.as_ptr().add(y * row_bytes);
                let dst_ptr = (mapped.pData as *mut u8).add(y * dst_pitch);
                std::ptr::copy_nonoverlapping(src_ptr, dst_ptr, row_bytes);
            }
            imm_ctx.Unmap(&stg, 0);
            imm_ctx.CopyResource(&tex, &stg);
            imm_ctx.Flush();
            let surface: IDXGISurface = tex.cast()?;

            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
                colorContext: std::mem::ManuallyDrop::new(None),
            };
            let bitmap = self
                .d2d_context
                .CreateBitmapFromDxgiSurface(&surface, Some(&props))?;
            self.current_image = Some(bitmap);
        }
        Ok(())
    }

    pub fn render(
        &self,
        camera: &CanvasCamera,
        transform: ViewTransform,
        img_size: Option<(u32, u32)>,
        toolbar_visible: bool,
        status_hint: Option<&str>,
    ) -> Result<()> {
        let (client_w, _client_h) = self.client_size_dip();
        let viewport = self.canvas_viewport(toolbar_visible);

        unsafe {
            let ctx = &self.d2d_context;
            ctx.BeginDraw();
            ctx.SetTransform(&Matrix3x2::identity());
            ctx.Clear(Some(&D2D1_COLOR_F {
                r: 0.118,
                g: 0.118,
                b: 0.133,
                a: 1.0,
            }));

            // Clip image drawing strictly to canvas viewport so panning never bleeds over the toolbar.
            let clip_rect = D2D_RECT_F {
                left: viewport.x,
                top: viewport.y,
                right: viewport.x + viewport.width,
                bottom: viewport.y + viewport.height,
            };
            ctx.PushAxisAlignedClip(&clip_rect, D2D1_ANTIALIAS_MODE_ALIASED);

            if let (Some(bitmap), Some((raw_w, raw_h))) = (&self.current_image, img_size) {
                let mat = build_canvas_matrix(camera, transform, viewport);
                ctx.SetTransform(&mat);

                let interp = if camera.zoom < 1.0 {
                    D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC
                } else if camera.zoom <= 2.0 {
                    D2D1_INTERPOLATION_MODE_LINEAR
                } else {
                    D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR
                };

                let src_rect = D2D_RECT_F {
                    left: 0.0,
                    top: 0.0,
                    right: raw_w as f32,
                    bottom: raw_h as f32,
                };
                let dst_rect = D2D_RECT_F {
                    left: -(raw_w as f32) * 0.5,
                    top: -(raw_h as f32) * 0.5,
                    right: (raw_w as f32) * 0.5,
                    bottom: (raw_h as f32) * 0.5,
                };
                ctx.DrawBitmap(
                    bitmap,
                    Some(&dst_rect),
                    1.0,
                    interp,
                    Some(&src_rect),
                    None,
                );
            } else {
                ctx.SetTransform(&Matrix3x2::identity());
                let msg = status_hint.unwrap_or("Drop an image here or press Ctrl+O to open");
                let wide: Vec<u16> = msg.encode_utf16().collect();
                ctx.DrawText(
                    &wide,
                    &self.empty_text_format,
                    &clip_rect,
                    &self.text_brush,
                    windows::Win32::Graphics::Direct2D::D2D1_DRAW_TEXT_OPTIONS_NONE,
                    windows::Win32::Graphics::DirectWrite::DWRITE_MEASURING_MODE_NATURAL,
                );
            }

            ctx.PopAxisAlignedClip();

            if toolbar_visible {
                ctx.SetTransform(&Matrix3x2::identity());
                let bar_rect = D2D_RECT_F {
                    left: 0.0,
                    top: 0.0,
                    right: client_w,
                    bottom: TOOLBAR_HEIGHT_DIP,
                };
                ctx.FillRectangle(&bar_rect, &self.bar_brush);
                ctx.DrawLine(
                    windows::Win32::Graphics::Direct2D::Common::D2D_POINT_2F {
                        x: 0.0,
                        y: TOOLBAR_HEIGHT_DIP - 0.5,
                    },
                    windows::Win32::Graphics::Direct2D::Common::D2D_POINT_2F {
                        x: client_w,
                        y: TOOLBAR_HEIGHT_DIP - 0.5,
                    },
                    &self.border_brush,
                    1.0,
                    None,
                );
            }

            let _ = &self.bg_brush;
            ctx.EndDraw(None, None)?;
            self.swap_chain.Present(1, DXGI_PRESENT(0)).ok()?;
        }
        Ok(())
    }
}

/// Composes local centered image coordinates -> view flip/rotate -> camera pan/zoom -> viewport.
pub fn build_canvas_matrix(
    camera: &CanvasCamera,
    transform: ViewTransform,
    viewport: ViewportRect,
) -> Matrix3x2 {
    let sx = if transform.flip_h { -1.0 } else { 1.0 };
    let sy = if transform.flip_v { -1.0 } else { 1.0 };
    let flip = Matrix3x2 {
        M11: sx,
        M12: 0.0,
        M21: 0.0,
        M22: sy,
        M31: 0.0,
        M32: 0.0,
    };

    let angle_deg = (transform.quarter_turns as f32) * 90.0;
    let rot = Matrix3x2::rotation(angle_deg, 0.0, 0.0);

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

    flip * rot * cam
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Direct2D::{
        D2D1_BITMAP_OPTIONS_CPU_READ, D2D1_MAP_OPTIONS_READ,
    };

    #[test]
    fn headless_d2d_renders_rotated_fitted_image() {
        unsafe {
            let feature_levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
            let mut d3d_device_opt = None;
            let res = D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&feature_levels),
                D3D11_SDK_VERSION,
                Some(&mut d3d_device_opt),
                None,
                None,
            );
            if res.is_err() {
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
                )
                .expect("WARP D3D11 device");
            }
            let d3d_device = d3d_device_opt.unwrap();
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

            // Solid red 40x10 BGRA bitmap ([0, 0, 255, 255]) uploaded via D3D11 immutable texture
            let mut src_pixels = Vec::with_capacity(40 * 10 * 4);
            for _ in 0..(40 * 10) {
                src_pixels.extend_from_slice(&[0, 0, 255, 255]);
            }
            let tex_desc = D3D11_TEXTURE2D_DESC {
                Width: 40,
                Height: 10,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut tex_opt = None;
            d3d_device
                .CreateTexture2D(&tex_desc, None, Some(&mut tex_opt))
                .unwrap();
            let tex = tex_opt.unwrap();
            let stg_desc = D3D11_TEXTURE2D_DESC {
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                ..tex_desc
            };
            let mut stg_opt = None;
            d3d_device
                .CreateTexture2D(&stg_desc, None, Some(&mut stg_opt))
                .unwrap();
            let stg = stg_opt.unwrap();
            let imm_ctx = d3d_device.GetImmediateContext().unwrap();
            let mut mapped_stg = D3D11_MAPPED_SUBRESOURCE::default();
            imm_ctx
                .Map(&stg, 0, D3D11_MAP_WRITE, 0, Some(&mut mapped_stg))
                .unwrap();
            for y in 0..10usize {
                std::ptr::copy_nonoverlapping(
                    src_pixels.as_ptr().add(y * 160),
                    (mapped_stg.pData as *mut u8).add(y * mapped_stg.RowPitch as usize),
                    160,
                );
            }
            imm_ctx.Unmap(&stg, 0);
            imm_ctx.CopyResource(&tex, &stg);
            imm_ctx.Flush();
            let surface: IDXGISurface = tex.cast().unwrap();
            let src_props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
                colorContext: std::mem::ManuallyDrop::new(None),
            };
            let src_bmp = ctx
                .CreateBitmapFromDxgiSurface(&surface, Some(&src_props))
                .unwrap();

            let mut vt = ViewTransform::default();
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

            // Center pixel (50, 50) must be red: BGRA = [0, 0, 255, 255]
            let center_off = (50 * mapped.pitch + 50 * 4) as usize;
            assert_eq!(slice[center_off + 2], 255);
            assert_eq!(slice[center_off], 0);
            // Outer side pixel (5, 50) must remain black background (rotated image is 25x100)
            let side_off = (50 * mapped.pitch + 5 * 4) as usize;
            assert_eq!(slice[side_off + 2], 0);

            staging.Unmap().unwrap();
        }
    }
}

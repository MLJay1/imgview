/// Exact 2D dihedral group (`D4`) orientation/flip transform in row-vector convention:
///
/// ```text
/// [x', y'] = [x, y] * | m11  m12 |
///                     | m21  m22 |
/// ```
///
/// Using an exact `2×2` integer matrix lets us:
/// 1. Apply EXIF orientation (`1..=8`) on the GPU at zero CPU/RAM cost.
/// 2. Compose user view-space `Rotate CW`, `Rotate CCW`, `Flip Horizontal`, and `Flip Vertical`
///    in screen space so flipping after rotating always mirrors along the visible screen axes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ViewTransform {
    pub m11: i8,
    pub m12: i8,
    pub m21: i8,
    pub m22: i8,
}

impl Default for ViewTransform {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl ViewTransform {
    pub const IDENTITY: Self = Self {
        m11: 1,
        m12: 0,
        m21: 0,
        m22: 1,
    };

    /// 90° clockwise in Y-down screen coordinates: `(x, y) -> (-y, x)`.
    pub const ROTATE_CW: Self = Self {
        m11: 0,
        m12: 1,
        m21: -1,
        m22: 0,
    };

    /// 90° counter-clockwise in Y-down screen coordinates: `(x, y) -> (y, -x)`.
    pub const ROTATE_CCW: Self = Self {
        m11: 0,
        m12: -1,
        m21: 1,
        m22: 0,
    };

    /// Horizontal mirror in screen space: `(x, y) -> (-x, y)`.
    pub const FLIP_H: Self = Self {
        m11: -1,
        m12: 0,
        m21: 0,
        m22: 1,
    };

    /// Vertical mirror in screen space: `(x, y) -> (x, -y)`.
    pub const FLIP_V: Self = Self {
        m11: 1,
        m12: 0,
        m21: 0,
        m22: -1,
    };

    /// Maps standard EXIF Orientation tag (`1..=8`) to a zero-cost GPU transform.
    pub const fn from_exif(orientation: u16) -> Self {
        match orientation {
            2 => Self::FLIP_H,
            3 => Self {
                m11: -1,
                m12: 0,
                m21: 0,
                m22: -1,
            },
            4 => Self::FLIP_V,
            // 5: Transpose (top-left <-> bottom-right): (x, y) -> (y, x)
            5 => Self {
                m11: 0,
                m12: 1,
                m21: 1,
                m22: 0,
            },
            // 6: Rotate 90° CW
            6 => Self::ROTATE_CW,
            // 7: Transverse (top-right <-> bottom-left): (x, y) -> (-y, -x)
            7 => Self {
                m11: 0,
                m12: -1,
                m21: -1,
                m22: 0,
            },
            // 8: Rotate 270° CW (90° CCW)
            8 => Self::ROTATE_CCW,
            _ => Self::IDENTITY,
        }
    }

    /// The EXIF Orientation tag that means this transform.
    pub fn to_exif(self) -> u16 {
        (1..=8).find(|&value| Self::from_exif(value) == self).unwrap_or(1)
    }

    /// What takes this transform back.
    pub const fn inverse(self) -> Self {
        Self { m11: self.m11, m12: self.m21, m21: self.m12, m22: self.m22 }
    }

    /// Composes `self` followed by `next` (`p' = (p * self) * next`).
    #[inline]
    pub const fn then(self, next: Self) -> Self {
        Self {
            m11: self.m11 * next.m11 + self.m12 * next.m21,
            m12: self.m11 * next.m12 + self.m12 * next.m22,
            m21: self.m21 * next.m11 + self.m22 * next.m21,
            m22: self.m21 * next.m12 + self.m22 * next.m22,
        }
    }

    pub fn rotate_cw(&mut self) {
        *self = self.then(Self::ROTATE_CW);
    }

    pub fn rotate_ccw(&mut self) {
        *self = self.then(Self::ROTATE_CCW);
    }

    pub fn toggle_flip_h(&mut self) {
        *self = self.then(Self::FLIP_H);
    }

    pub fn toggle_flip_v(&mut self) {
        *self = self.then(Self::FLIP_V);
    }

    #[inline]
    pub const fn swaps_axes(self) -> bool {
        self.m11 == 0
    }

    #[inline]
    pub const fn effective_dimensions(self, width: u32, height: u32) -> (u32, u32) {
        if self.swaps_axes() {
            (height, width)
        } else {
            (width, height)
        }
    }

    #[inline]
    pub const fn is_identity(self) -> bool {
        self.m11 == 1 && self.m12 == 0 && self.m21 == 0 && self.m22 == 1
    }
}

/// Infinite 2D freeform canvas camera operating in **physical screen pixels**.
///
/// - World coordinates have `(0, 0)` at the center of the oriented image, in image pixels.
/// - `zoom = 1.0` renders an exact `1:1` physical pixel-for-pixel match on any Windows DPI.
#[derive(Debug, Clone, Copy)]
pub struct CanvasCamera {
    /// World X coordinate currently centered in the viewport.
    pub center_x: f64,
    /// World Y coordinate currently centered in the viewport.
    pub center_y: f64,
    /// Physical scale factor (`1.0` = 100% physical 1:1 pixels).
    pub zoom: f64,
    /// Automatically re-fits on window resize or gallery toggle while true.
    pub fit_mode: bool,
}

impl Default for CanvasCamera {
    fn default() -> Self {
        Self {
            center_x: 0.0,
            center_y: 0.0,
            zoom: 1.0,
            fit_mode: true,
        }
    }
}

/// Canvas viewport bounds in **physical screen pixels**.
#[derive(Debug, Clone, Copy)]
pub struct ViewportRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl ViewportRect {
    #[inline]
    pub fn center(self) -> (f64, f64) {
        (
            f64::from(self.x) + f64::from(self.width) * 0.5,
            f64::from(self.y) + f64::from(self.height) * 0.5,
        )
    }
}

/// An image in a part of the window.
#[derive(Debug, Clone, Copy)]
pub struct ImageView {
    pub viewport: ViewportRect,
    pub camera: CanvasCamera,
    pub transform: ViewTransform,
    /// Of the pixels, before `transform`.
    pub size: (u32, u32),
    pub has_alpha: bool,
}

impl CanvasCamera {
    pub const MIN_ZOOM: f64 = 0.04;
    pub const MIN_FIT_ZOOM: f64 = 1e-4;
    pub const MAX_ZOOM: f64 = 256.0;

    /// Computes the maximum scale keeping the entire image visible inside `viewport`.
    pub fn fit_zoom(img_w: u32, img_h: u32, viewport: ViewportRect) -> f64 {
        if img_w == 0 || img_h == 0 || viewport.width <= 1.0 || viewport.height <= 1.0 {
            return 1.0;
        }
        let sx = f64::from(viewport.width) / f64::from(img_w);
        let sy = f64::from(viewport.height) / f64::from(img_h);
        sx.min(sy).clamp(Self::MIN_FIT_ZOOM, Self::MAX_ZOOM)
    }

    pub fn fit_to_viewport(&mut self, img_w: u32, img_h: u32, viewport: ViewportRect) {
        self.center_x = 0.0;
        self.center_y = 0.0;
        self.zoom = Self::fit_zoom(img_w, img_h, viewport);
        self.fit_mode = true;
    }

    pub fn set_100_percent(&mut self) {
        self.center_x = 0.0;
        self.center_y = 0.0;
        self.zoom = 1.0;
        self.fit_mode = false;
    }

    /// Unrestricted pan in physical screen pixels.
    pub fn pan_by(&mut self, delta_px_x: f64, delta_px_y: f64) {
        self.center_x -= delta_px_x / self.zoom;
        self.center_y -= delta_px_y / self.zoom;
        self.fit_mode = false;
    }

    /// Converts a physical screen-space point to world-space coordinates.
    pub fn screen_to_world(&self, screen_x: f64, screen_y: f64, viewport: ViewportRect) -> (f64, f64) {
        let (vcx, vcy) = viewport.center();
        let wx = self.center_x + (screen_x - vcx) / self.zoom;
        let wy = self.center_y + (screen_y - vcy) / self.zoom;
        (wx, wy)
    }

    /// Zooms by `factor` while keeping the world point under `(cursor_x, cursor_y)` stationary.
    pub fn zoom_at_cursor(
        &mut self,
        cursor_x: f64,
        cursor_y: f64,
        factor: f64,
        viewport: ViewportRect,
    ) {
        let min_zoom = Self::MIN_ZOOM.min(self.zoom);
        let new_zoom = (self.zoom * factor).clamp(min_zoom, Self::MAX_ZOOM);
        if (new_zoom - self.zoom).abs() <= f64::EPSILON {
            self.fit_mode = false;
            return;
        }
        let (wx, wy) = self.screen_to_world(cursor_x, cursor_y, viewport);
        let (vcx, vcy) = viewport.center();
        self.zoom = new_zoom;
        self.center_x = wx - (cursor_x - vcx) / new_zoom;
        self.center_y = wy - (cursor_y - vcy) / new_zoom;
        self.fit_mode = false;
    }

    /// Returns `(left, top, right, bottom)` of the oriented image in physical screen pixels.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn image_screen_bounds(
        &self,
        img_w: u32,
        img_h: u32,
        viewport: ViewportRect,
    ) -> (f32, f32, f32, f32) {
        let (vcx, vcy) = viewport.center();
        let half_w = f64::from(img_w) * 0.5;
        let half_h = f64::from(img_h) * 0.5;
        let left = vcx + (-half_w - self.center_x) * self.zoom;
        let top = vcy + (-half_h - self.center_y) * self.zoom;
        let right = vcx + (half_w - self.center_x) * self.zoom;
        let bottom = vcy + (half_h - self.center_y) * self.zoom;
        (left as f32, top as f32, right as f32, bottom as f32)
    }
}

/// Pure-Rust helper that bakes a D4 orientation/flip transform into a BGRA8 buffer
/// and un-premultiplies straight alpha when `has_alpha` is true.
pub fn bake_transform_and_unpremultiply(
    width: u32,
    height: u32,
    bgra: &[u8],
    has_alpha: bool,
    transform: ViewTransform,
) -> (u32, u32, Vec<u8>) {
    if width == 0 || height == 0 {
        return (0, 0, Vec::new());
    }
    let (out_w, out_h) = transform.effective_dimensions(width, height);
    let mut out = if transform.is_identity() {
        bgra.to_vec()
    } else {
        let mut rotated = vec![0u8; (out_w as usize) * (out_h as usize) * 4];
        let cx_in = (width as f32 - 1.0) * 0.5;
        let cy_in = (height as f32 - 1.0) * 0.5;
        let cx_out = (out_w as f32 - 1.0) * 0.5;
        let cy_out = (out_h as f32 - 1.0) * 0.5;
        let w = width as usize;
        let ow = out_w as usize;
        for sy in 0..height {
            let ry = sy as f32 - cy_in;
            for sx in 0..width {
                let rx = sx as f32 - cx_in;
                let nx = rx * f32::from(transform.m11) + ry * f32::from(transform.m21) + cx_out;
                let ny = rx * f32::from(transform.m12) + ry * f32::from(transform.m22) + cy_out;
                let dx = (nx.round() as i32).clamp(0, out_w as i32 - 1) as usize;
                let dy = (ny.round() as i32).clamp(0, out_h as i32 - 1) as usize;
                let src_off = ((sy as usize) * w + (sx as usize)) * 4;
                let dst_off = (dy * ow + dx) * 4;
                rotated[dst_off..dst_off + 4].copy_from_slice(&bgra[src_off..src_off + 4]);
            }
        }
        rotated
    };

    if has_alpha {
        for px in out.chunks_exact_mut(4) {
            let a = px[3] as u32;
            if a > 0 && a < 255 {
                px[0] = ((px[0] as u32 * 255 + a / 2) / a).min(255) as u8;
                px[1] = ((px[1] as u32 * 255 + a / 2) / a).min(255) as u8;
                px[2] = ((px[2] as u32 * 255 + a / 2) / a).min(255) as u8;
            }
        }
    }

    (out_w, out_h, out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apply_pt(vt: ViewTransform, x: i32, y: i32) -> (i32, i32) {
        (
            x * i32::from(vt.m11) + y * i32::from(vt.m21),
            x * i32::from(vt.m12) + y * i32::from(vt.m22),
        )
    }

    fn test_viewport() -> ViewportRect {
        ViewportRect {
            x: 0.0,
            y: 40.0,
            width: 1200.0,
            height: 700.0,
        }
    }

    #[test]
    fn fit_to_viewport_scales_maximally_without_clipping() {
        let vp = test_viewport();
        let mut cam = CanvasCamera::default();
        cam.fit_to_viewport(4000, 2000, vp);
        assert!((cam.zoom - 0.30).abs() < 1e-6);
        let (l, t, r, b) = cam.image_screen_bounds(4000, 2000, vp);
        assert!((l - 0.0).abs() < 1e-3);
        assert!((r - 1200.0).abs() < 1e-3);
        assert!(t >= vp.y - 1e-3);
        assert!(b <= vp.y + vp.height + 1e-3);
    }

    #[test]
    fn zoom_at_cursor_keeps_world_point_pinned() {
        let vp = test_viewport();
        let mut cam = CanvasCamera::default();
        cam.fit_to_viewport(1920, 1080, vp);

        let cursor = (842.0, 315.0);
        let before = cam.screen_to_world(cursor.0, cursor.1, vp);
        cam.zoom_at_cursor(cursor.0, cursor.1, 1.85, vp);
        let after = cam.screen_to_world(cursor.0, cursor.1, vp);

        assert!((before.0 - after.0).abs() < 1e-9);
        assert!((before.1 - after.1).abs() < 1e-9);
    }

    #[test]
    fn unrestricted_pan_and_zoom_out_clamps_to_4_percent() {
        let vp = test_viewport();
        let mut cam = CanvasCamera::default();
        cam.fit_to_viewport(1000, 1000, vp);
        for _ in 0..30 {
            cam.zoom_at_cursor(600.0, 390.0, 0.75, vp);
        }
        assert!((cam.zoom - CanvasCamera::MIN_ZOOM).abs() < 1e-12);
        assert!((cam.zoom - 0.04).abs() < 1e-12);

        cam.pan_by(5000.0, -3000.0);
        let (l, _, r, _) = cam.image_screen_bounds(1000, 1000, vp);
        assert!(l > vp.width && r > vp.width);
    }

    #[test]
    fn fit_zoom_allows_below_4_percent_and_zoom_out_does_not_jump_inward() {
        let vp = ViewportRect {
            x: 0.0,
            y: 0.0,
            width: 400.0,
            height: 400.0,
        };
        let mut cam = CanvasCamera::default();
        cam.fit_to_viewport(20_000, 1_000, vp);
        assert!((cam.zoom - 0.02).abs() < 1e-9);
        cam.zoom_at_cursor(200.0, 200.0, 0.75, vp);
        assert!((cam.zoom - 0.02).abs() < 1e-9);
        assert!(!cam.fit_mode);
        assert!((cam.center_x).abs() < 1e-12 && (cam.center_y).abs() < 1e-12);
    }

    #[test]
    fn flip_after_rotate_mirrors_in_screen_space() {
        // Point (10, 3) rotated 90° CW -> (-3, 10).
        // Flipping horizontally in screen space MUST mirror X -> (+3, 10), keeping Y unchanged!
        let mut vt = ViewTransform::IDENTITY;
        vt.rotate_cw();
        assert_eq!(apply_pt(vt, 10, 3), (-3, 10));
        vt.toggle_flip_h();
        assert_eq!(apply_pt(vt, 10, 3), (3, 10));
        // Flipping again returns to (-3, 10)
        vt.toggle_flip_h();
        assert_eq!(apply_pt(vt, 10, 3), (-3, 10));
    }

    #[test]
    fn exif_orientation_composes_with_user_transforms() {
        let exif6 = ViewTransform::from_exif(6); // 90° CW
        assert_eq!(exif6.effective_dimensions(4000, 3000), (3000, 4000));
        // Rotating CCW once cancels EXIF 6 back to identity!
        let combined = exif6.then(ViewTransform::ROTATE_CCW);
        assert!(combined.is_identity());
        assert_eq!(combined.effective_dimensions(4000, 3000), (4000, 3000));
    }

    #[test]
    fn bake_transform_rotates_cw_and_unpremultiplies_alpha() {
        // 2x1 image: left = semi-transparent red (premul R=100, A=128), right = opaque blue
        let bgra = vec![
            0, 0, 100, 128, // (0,0)
            255, 0, 0, 255, // (1,0)
        ];
        let (ow, oh, out) =
            bake_transform_and_unpremultiply(2, 1, &bgra, true, ViewTransform::ROTATE_CW);
        assert_eq!((ow, oh), (1, 2));
        // (0,0) rotated 90° CW -> (0,0) top; unpremul R ≈ 199..200
        assert!(out[2] >= 198 && out[2] <= 201, "expected unpremul R~199, got {}", out[2]);
        assert_eq!(out[3], 128);
        // (1,0) rotated 90° CW -> (0,1) bottom; opaque blue
        assert_eq!(&out[4..8], &[255, 0, 0, 255]);
    }
}

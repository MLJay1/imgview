/// Per-image temporary view-only transform (not persisted to disk).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ViewTransform {
    /// Clockwise quarter-turns in `{0, 1, 2, 3}`.
    pub quarter_turns: u8,
    pub flip_h: bool,
    pub flip_v: bool,
}

impl ViewTransform {
    pub fn rotate_cw(&mut self) {
        self.quarter_turns = (self.quarter_turns + 1) % 4;
    }

    pub fn rotate_ccw(&mut self) {
        self.quarter_turns = (self.quarter_turns + 3) % 4;
    }

    pub fn toggle_flip_h(&mut self) {
        self.flip_h = !self.flip_h;
    }

    pub fn toggle_flip_v(&mut self) {
        self.flip_v = !self.flip_v;
    }

    pub fn effective_dimensions(&self, width: u32, height: u32) -> (u32, u32) {
        if self.quarter_turns % 2 == 1 {
            (height, width)
        } else {
            (width, height)
        }
    }

    pub fn is_identity(&self) -> bool {
        self.quarter_turns == 0 && !self.flip_h && !self.flip_v
    }
}

/// Infinite 2D freeform canvas camera.
///
/// World coordinates have `(0, 0)` at the center of the transformed image,
/// in image pixels. Screen coordinates are in DIPs/pixels relative to the canvas
/// viewport's top-left corner.
#[derive(Debug, Clone, Copy)]
pub struct CanvasCamera {
    /// World X coordinate currently shown at the center of the viewport.
    pub center_x: f64,
    /// World Y coordinate currently shown at the center of the viewport.
    pub center_y: f64,
    /// Scale factor (`1.0` = 100% pixel-for-pixel).
    pub zoom: f64,
    /// True while automatically tracking fit-to-window on resize/toggle.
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

#[derive(Debug, Clone, Copy)]
pub struct ViewportRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl ViewportRect {
    pub fn center(self) -> (f64, f64) {
        (
            f64::from(self.x) + f64::from(self.width) * 0.5,
            f64::from(self.y) + f64::from(self.height) * 0.5,
        )
    }
}

impl CanvasCamera {
    pub const MIN_ZOOM: f64 = 1e-4;
    pub const MAX_ZOOM: f64 = 256.0;

    /// Computes the maximum scale that keeps the full image visible inside `viewport`.
    pub fn fit_zoom(img_w: u32, img_h: u32, viewport: ViewportRect) -> f64 {
        if img_w == 0 || img_h == 0 || viewport.width <= 1.0 || viewport.height <= 1.0 {
            return 1.0;
        }
        let sx = f64::from(viewport.width) / f64::from(img_w);
        let sy = f64::from(viewport.height) / f64::from(img_h);
        sx.min(sy).clamp(Self::MIN_ZOOM, Self::MAX_ZOOM)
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

    /// Unrestricted pan in screen pixels.
    pub fn pan_by(&mut self, delta_screen_x: f64, delta_screen_y: f64) {
        self.center_x -= delta_screen_x / self.zoom;
        self.center_y -= delta_screen_y / self.zoom;
        self.fit_mode = false;
    }

    /// Converts a screen-space point to world-space coordinates.
    pub fn screen_to_world(&self, screen_x: f64, screen_y: f64, viewport: ViewportRect) -> (f64, f64) {
        let (vcx, vcy) = viewport.center();
        let wx = self.center_x + (screen_x - vcx) / self.zoom;
        let wy = self.center_y + (screen_y - vcy) / self.zoom;
        (wx, wy)
    }

    /// Zooms by `factor` while keeping the world point under `(cursor_x, cursor_y)` stationary.
    pub fn zoom_at_cursor(&mut self, cursor_x: f64, cursor_y: f64, factor: f64, viewport: ViewportRect) {
        let (wx, wy) = self.screen_to_world(cursor_x, cursor_y, viewport);
        let new_zoom = (self.zoom * factor).clamp(Self::MIN_ZOOM, Self::MAX_ZOOM);
        let (vcx, vcy) = viewport.center();
        self.zoom = new_zoom;
        self.center_x = wx - (cursor_x - vcx) / new_zoom;
        self.center_y = wy - (cursor_y - vcy) / new_zoom;
        self.fit_mode = false;
    }

    /// Returns `(left, top, right, bottom)` of the transformed image in screen coordinates.
    pub fn image_screen_bounds(&self, img_w: u32, img_h: u32, viewport: ViewportRect) -> (f32, f32, f32, f32) {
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

#[cfg(test)]
mod tests {
    use super::*;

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
        // 1200/4000 = 0.30, 700/2000 = 0.35 -> min = 0.30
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
    fn unrestricted_pan_and_tiny_zoom_out_allowed() {
        let vp = test_viewport();
        let mut cam = CanvasCamera::default();
        cam.fit_to_viewport(1000, 1000, vp);
        // Zoom way out so image is tiny
        for _ in 0..30 {
            cam.zoom_at_cursor(600.0, 390.0, 0.75, vp);
        }
        assert!(cam.zoom < 0.01);

        // Pan completely off screen
        cam.pan_by(5000.0, -3000.0);
        let (l, _, r, _) = cam.image_screen_bounds(1000, 1000, vp);
        assert!(l > vp.width && r > vp.width);
    }

    #[test]
    fn view_transform_quarter_turns_swap_dimensions() {
        let mut vt = ViewTransform::default();
        assert_eq!(vt.effective_dimensions(1920, 1080), (1920, 1080));
        vt.rotate_cw();
        assert_eq!(vt.effective_dimensions(1920, 1080), (1080, 1920));
        vt.rotate_ccw();
        assert_eq!(vt.effective_dimensions(1920, 1080), (1920, 1080));
        vt.rotate_ccw();
        assert_eq!(vt.quarter_turns, 3);
        assert_eq!(vt.effective_dimensions(1920, 1080), (1080, 1920));
    }
}

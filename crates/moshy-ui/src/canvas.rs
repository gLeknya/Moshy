/// Minimum and maximum horizontal zoom (pixels per frame).
pub const MIN_ZOOM_X: f32 = 0.25;
pub const MAX_ZOOM_X: f32 = 80.0;

/// Minimum and maximum vertical zoom.
pub const MIN_ZOOM_Y: f32 = 0.25;
pub const MAX_ZOOM_Y: f32 = 4.0;

/// A single grid line in screen coordinates.
#[derive(Debug, Clone, PartialEq)]
pub struct GridLine {
    pub pos: f32,
    pub label: String,
    pub major: bool,
}

/// Generated adaptive vertical (frame) and horizontal (layer) grid lines for the current viewport.
#[derive(Debug, Clone, Default)]
pub struct GridLines {
    pub vertical: Vec<GridLine>,
    pub horizontal: Vec<GridLine>,
}

/// TouchDesigner-style infinite 2D canvas camera with independent X/Y zoom
/// (supporting `Ctrl+Wheel` X-only timeline zoom and uniform 2D zoom).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Camera2D {
    pub offset_x: f32,
    pub offset_y: f32,
    /// Horizontal scale: pixels per frame.
    pub zoom_x: f32,
    /// Vertical scale: pixels per world Y unit.
    pub zoom_y: f32,
}

impl Default for Camera2D {
    fn default() -> Self {
        Self {
            offset_x: 160.0,
            offset_y: 420.0,
            zoom_x: 12.0,
            zoom_y: 1.0,
        }
    }
}

impl Camera2D {
    pub fn world_to_screen(&self, wx: f32, wy: f32) -> (f32, f32) {
        (wx * self.zoom_x + self.offset_x, wy * self.zoom_y + self.offset_y)
    }

    pub fn screen_to_world(&self, sx: f32, sy: f32) -> (f32, f32) {
        (
            (sx - self.offset_x) / self.zoom_x.max(0.001),
            (sy - self.offset_y) / self.zoom_y.max(0.001),
        )
    }

    pub fn pan_by(&mut self, dx: f32, dy: f32) {
        self.offset_x += dx;
        self.offset_y += dy;
    }

    /// Zooms around `(cursor_x, cursor_y)` in screen space so the world point under the cursor stays fixed.
    pub fn zoom_around(&mut self, cursor_x: f32, cursor_y: f32, factor_x: f32, factor_y: f32) {
        let (wx, wy) = self.screen_to_world(cursor_x, cursor_y);
        self.zoom_x = (self.zoom_x * factor_x).clamp(MIN_ZOOM_X, MAX_ZOOM_X);
        self.zoom_y = (self.zoom_y * factor_y).clamp(MIN_ZOOM_Y, MAX_ZOOM_Y);
        self.offset_x = cursor_x - wx * self.zoom_x;
        self.offset_y = cursor_y - wy * self.zoom_y;
    }

    /// Handles mouse wheel zoom: `x_only` (`Ctrl+Wheel`) scales only the horizontal timeline axis.
    pub fn handle_wheel(&mut self, cursor_x: f32, cursor_y: f32, delta_y: f32, x_only: bool) {
        if delta_y.abs() < f32::EPSILON {
            return;
        }
        let step = if delta_y > 0.0 { 1.12 } else { 1.0 / 1.12 };
        if x_only {
            self.zoom_around(cursor_x, cursor_y, step, 1.0);
        } else {
            self.zoom_around(cursor_x, cursor_y, step, step);
        }
    }

    /// Returns target `(offset_x, offset_y)` so that `(frame = 0, layer = 0)` is centered
    /// in the viewport without altering `zoom_x` or `zoom_y`.
    pub fn center_origin_target(&self, viewport_w: f32, viewport_h: f32) -> (f32, f32) {
        (viewport_w * 0.5, viewport_h * 0.5)
    }

    /// Computes adaptive vertical (frame) and horizontal (layer) grid lines for the viewport.
    pub fn compute_grid_lines(&self, viewport_w: f32, viewport_h: f32) -> GridLines {
        let mut lines = GridLines::default();
        if viewport_w <= 0.0 || viewport_h <= 0.0 {
            return lines;
        }

        // Choose a clean frame step so vertical lines are spaced >= ~48 px apart.
        let candidate_steps = [1.0_f32, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0, 120.0, 300.0, 600.0, 1800.0];
        let min_px_spacing = 48.0;
        let frame_step = candidate_steps
            .iter()
            .copied()
            .find(|&s| s * self.zoom_x >= min_px_spacing)
            .unwrap_or(1800.0);

        let (start_wx, start_wy) = self.screen_to_world(0.0, 0.0);
        let (end_wx, end_wy) = self.screen_to_world(viewport_w, viewport_h);

        let first_frame = (start_wx / frame_step).floor() * frame_step;
        let mut wx = first_frame;
        let mut guard = 0usize;
        while wx <= end_wx && guard < 200 {
            let (sx, _) = self.world_to_screen(wx, 0.0);
            let frame_idx = wx.round() as i64;
            let major = frame_idx == 0 || (frame_idx % (frame_step as i64 * 5).max(1) == 0);
            lines.vertical.push(GridLine {
                pos: sx,
                label: if frame_idx >= 0 {
                    format!("{frame_idx}")
                } else {
                    String::new()
                },
                major,
            });
            wx += frame_step;
            guard += 1;
        }

        // Horizontal layer grid lines (world Y step = 64 units)
        let y_step = if 64.0 * self.zoom_y < 32.0 { 128.0 } else { 64.0 };
        let first_y = (start_wy / y_step).floor() * y_step;
        let mut wy = first_y;
        let mut y_guard = 0usize;
        while wy <= end_wy && y_guard < 200 {
            let (_, sy) = self.world_to_screen(0.0, wy);
            let major = (wy.round() as i64) == 0;
            lines.horizontal.push(GridLine {
                pos: sy,
                label: String::new(),
                major,
            });
            wy += y_step;
            y_guard += 1;
        }

        lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn world_screen_roundtrip_is_exact() {
        let cam = Camera2D {
            offset_x: 240.0,
            offset_y: 310.0,
            zoom_x: 15.0,
            zoom_y: 1.5,
        };
        let (sx, sy) = cam.world_to_screen(42.0, -120.0);
        let (wx, wy) = cam.screen_to_world(sx, sy);
        assert!((wx - 42.0).abs() < 1e-4);
        assert!((wy - (-120.0)).abs() < 1e-4);
    }

    #[test]
    fn ctrl_wheel_zooms_only_x_axis_and_preserves_cursor_world_x() {
        let mut cam = Camera2D::default();
        let cursor = (640.0, 360.0);
        let (wx_before, wy_before) = cam.screen_to_world(cursor.0, cursor.1);
        let zoom_y_before = cam.zoom_y;

        cam.handle_wheel(cursor.0, cursor.1, 120.0, true);

        let (wx_after, wy_after) = cam.screen_to_world(cursor.0, cursor.1);
        assert!((cam.zoom_y - zoom_y_before).abs() < 1e-6);
        assert!(cam.zoom_x > 12.0);
        assert!((wx_before - wx_after).abs() < 1e-3);
        assert!((wy_before - wy_after).abs() < 1e-3);
    }

    #[test]
    fn center_origin_target_preserves_zoom_and_centers_origin() {
        let mut cam = Camera2D {
            zoom_x: 24.0,
            ..Default::default()
        };
        cam.pan_by(500.0, -300.0);
        let (tx, ty) = cam.center_origin_target(1280.0, 720.0);
        cam.offset_x = tx;
        cam.offset_y = ty;

        let (sx, sy) = cam.world_to_screen(0.0, 0.0);
        assert!((sx - 640.0).abs() < 1e-3);
        assert!((sy - 360.0).abs() < 1e-3);
        assert!((cam.zoom_x - 24.0).abs() < 1e-6);
    }

    #[test]
    fn adaptive_grid_produces_bounded_lines() {
        let cam = Camera2D::default();
        let grid = cam.compute_grid_lines(1280.0, 720.0);
        assert!(!grid.vertical.is_empty());
        assert!(!grid.horizontal.is_empty());
        assert!(grid.vertical.len() < 100);
    }
}

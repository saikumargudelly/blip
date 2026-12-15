#[cfg(target_os = "macos")]
pub mod macos;
#[cfg(target_os = "windows")]
pub mod windows;

/// Axis-aligned screen work area bounds (in Cocoa points on macOS, physical pixels on Windows).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WorkArea {
    pub min_x: f64,
    pub min_y: f64,
    pub max_x: f64,
    pub max_y: f64,
}

impl WorkArea {
    pub fn contains_point(self, x: f64, y: f64) -> bool {
        x >= self.min_x && x <= self.max_x && y >= self.min_y && y <= self.max_y
    }
}

/// Clamps a panel origin `(desired_x, desired_y)` of size `(panel_w, panel_h)` so the panel
/// remains inside `area` without panicking if `area` is smaller than the panel.
pub fn clamp_origin_to_work_area(
    desired_x: f64,
    desired_y: f64,
    panel_w: f64,
    panel_h: f64,
    area: WorkArea,
) -> (f64, f64) {
    let max_x = (area.max_x - panel_w).max(area.min_x);
    let max_y = (area.max_y - panel_h).max(area.min_y);
    (
        desired_x.clamp(area.min_x, max_x),
        desired_y.clamp(area.min_y, max_y),
    )
}

/// Native OS window and focus controller invoked on the UI thread.
pub trait PlatformWindow: Send + Sync {
    /// Positions, sizes, and shows the panel near the cursor without breaking OS focus invariants.
    fn show_near_cursor(&self, panel_width: f32, panel_height: f32, pixels_per_point: f32);

    /// Hides the panel and, when `restore_focus` is true, restores focus to the prior window.
    /// Returns `true` if focus restoration/resign succeeded.
    fn hide_and_restore_focus(&self, restore_focus: bool) -> bool;

    /// Drops any recorded previous-foreground handle without activating it (e.g. on focus loss).
    fn clear_stored_foreground(&self) {}

    /// Resizes the native panel immediately when switching between picker and preferences views.
    fn set_panel_size(&self, _width: f32, _height: f32) {}

    /// Resizes and re-clamps the panel inside the active screen's work area so expanding
    /// near a screen edge shifts the window inward instead of overflowing off-screen.
    fn reclamp_to_screen(&self, _width: f32, _height: f32) {}

    /// Shows or hides the OS menu bar status item (macOS).
    fn set_status_item_visible(&self, _visible: bool) {}

    /// Returns `true` when the OS compositor is providing a hardware-accelerated blur backdrop.
    fn has_native_backdrop(&self) -> bool {
        true
    }
}

/// No-op `PlatformWindow` used in headless unit tests.
#[derive(Debug, Default)]
pub struct NoopPlatformWindow;

impl PlatformWindow for NoopPlatformWindow {
    fn show_near_cursor(&self, _panel_width: f32, _panel_height: f32, _pixels_per_point: f32) {}

    fn hide_and_restore_focus(&self, _restore_focus: bool) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_origin_keeps_panel_inside_work_area_and_handles_small_screens_without_panic() {
        let area = WorkArea {
            min_x: 0.0,
            min_y: 25.0,
            max_x: 1440.0,
            max_y: 900.0,
        };

        // Cursor near bottom-right corner clamps cleanly within work area.
        let (x, y) = clamp_origin_to_work_area(1380.0, 820.0, 480.0, 360.0, area);
        assert_eq!((x, y), (960.0, 540.0));

        // Cursor below/left of work area clamps to min bounds.
        let (x2, y2) = clamp_origin_to_work_area(-50.0, 10.0, 480.0, 360.0, area);
        assert_eq!((x2, y2), (0.0, 25.0));

        // Display smaller than panel must not panic; pins to min_x / min_y.
        let tiny = WorkArea {
            min_x: 100.0,
            min_y: 50.0,
            max_x: 400.0,
            max_y: 300.0,
        };
        let (x3, y3) = clamp_origin_to_work_area(250.0, 150.0, 480.0, 360.0, tiny);
        assert_eq!((x3, y3), (100.0, 50.0));

        // Negative secondary monitor coordinates clamp cleanly within negative bounds.
        let secondary = WorkArea {
            min_x: -1920.0,
            min_y: -1080.0,
            max_x: 0.0,
            max_y: 0.0,
        };
        let (x4, y4) = clamp_origin_to_work_area(-100.0, -100.0, 340.0, 520.0, secondary);
        assert_eq!((x4, y4), (-340.0, -520.0));
        let (x5, y5) = clamp_origin_to_work_area(-2000.0, -1200.0, 340.0, 520.0, secondary);
        assert_eq!((x5, y5), (-1920.0, -1080.0));
    }

    #[test]
    fn reclamp_keeps_expanded_panel_inside_right_screen_edge() {
        let area = WorkArea {
            min_x: 0.0,
            min_y: 25.0,
            max_x: 1440.0,
            max_y: 900.0,
        };
        // 480x360 panel flush against the right edge at x = 960, top at y = 900 (origin.y = 540).
        let left_x = 960.0;
        let top_y = 900.0;
        let new_w = 500.0;
        let new_h = 420.0;
        let (x, y) = clamp_origin_to_work_area(left_x, top_y - new_h, new_w, new_h, area);
        assert_eq!(x, 940.0);
        assert_eq!(y, 480.0);
        assert!(x + new_w <= area.max_x);
        assert!(y >= area.min_y);
        assert!(y + new_h <= area.max_y);
    }
}

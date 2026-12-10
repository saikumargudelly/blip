use std::sync::Mutex;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::Graphics::Dwm::{
    DwmExtendFrameIntoClientArea, DwmSetWindowAttribute, DWMSBT_TRANSIENTWINDOW,
    DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetForegroundWindow, GetWindowThreadProcessId, IsWindow, SetForegroundWindow,
    SetWindowPos, ShowWindow, HWND_TOPMOST, SWP_SHOWWINDOW, SW_HIDE, SW_SHOW,
};

use super::{clamp_origin_to_work_area, PlatformWindow, WorkArea};

const FOCUS_RESTORE_TIMEOUT: Duration = Duration::from_millis(100);

/// Windows focus record-and-restore controller for `HWND`-backed `eframe` windows
/// with Windows 11 DWM Acrylic & rounded corners.
pub struct WindowsPlatformWindow {
    own_hwnd: isize,
    stored_foreground: Mutex<Option<isize>>,
    native_backdrop: bool,
}

impl WindowsPlatformWindow {
    pub fn new(own_hwnd: isize) -> Self {
        let native_backdrop = Self::apply_dwm_acrylic(own_hwnd);
        Self {
            own_hwnd,
            stored_foreground: Mutex::new(None),
            native_backdrop,
        }
    }

    fn apply_dwm_acrylic(own_hwnd: isize) -> bool {
        if own_hwnd == 0 {
            return false;
        }
        let hwnd = HWND(own_hwnd);
        // SAFETY: `hwnd` is the live `eframe` root window; extending margins (-1) enables
        // Windows 11 `DWMSBT_TRANSIENTWINDOW` Acrylic and `DWMWCP_ROUND` corners cleanly,
        // falling back to `false` on Windows 10 where `DWMWA_SYSTEMBACKDROP_TYPE` is unsupported.
        unsafe {
            let margins = MARGINS {
                cxLeftWidth: -1,
                cxRightWidth: -1,
                cyTopHeight: -1,
                cyBottomHeight: -1,
            };
            let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);

            let corner_pref = DWMWCP_ROUND.0;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                (&raw const corner_pref).cast::<core::ffi::c_void>(),
                std::mem::size_of::<i32>() as u32,
            );

            let backdrop_type = DWMSBT_TRANSIENTWINDOW.0;
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_SYSTEMBACKDROP_TYPE,
                (&raw const backdrop_type).cast::<core::ffi::c_void>(),
                std::mem::size_of::<i32>() as u32,
            )
            .is_ok()
        }
    }

    /// Captures the currently focused external window `HWND` on hotkey trigger before
    /// Blip is shown.
    pub fn capture_foreground_on_hotkey(&self) {
        // SAFETY: `GetForegroundWindow` is safe to invoke from any thread.
        let fg = unsafe { GetForegroundWindow() };
        if fg.0 != 0 && fg.0 != self.own_hwnd {
            let mut guard = self
                .stored_foreground
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if guard.is_none() {
                *guard = Some(fg.0);
            }
        }
    }

    fn force_foreground(target_hwnd: isize) -> bool {
        if target_hwnd == 0 {
            return false;
        }
        let target = HWND(target_hwnd);
        // SAFETY: Win32 foreground/thread-input calls with guarded `fg_tid != 0 && fg_tid != cur_tid`.
        unsafe {
            if SetForegroundWindow(target).as_bool() {
                return true;
            }
            let fg = GetForegroundWindow();
            let fg_tid = if fg.0 != 0 {
                GetWindowThreadProcessId(fg, None)
            } else {
                0
            };
            let cur_tid = GetCurrentThreadId();
            let attached = fg.0 != 0
                && fg_tid != 0
                && fg_tid != cur_tid
                && AttachThreadInput(cur_tid, fg_tid, true).as_bool();
            let ok = SetForegroundWindow(target).as_bool();
            if attached {
                let _ = AttachThreadInput(cur_tid, fg_tid, false);
            }
            ok || GetForegroundWindow().0 == target_hwnd
        }
    }
}

impl PlatformWindow for WindowsPlatformWindow {
    fn has_native_backdrop(&self) -> bool {
        self.native_backdrop
    }

    fn show_near_cursor(&self, panel_width: f32, panel_height: f32, pixels_per_point: f32) {
        if self.own_hwnd == 0 {
            return;
        }
        let own = HWND(self.own_hwnd);
        let scale = f64::from(pixels_per_point.max(1.0));
        let w_phys = (f64::from(panel_width) * scale).round();
        let h_phys = (f64::from(panel_height) * scale).round();

        // SAFETY: `GetCursorPos` and `MonitorFromPoint`/`GetMonitorInfoW` operate on stack-allocated
        // Win32 structs with initialized `cbSize`.
        unsafe {
            let mut pt = POINT::default();
            if GetCursorPos(&mut pt).is_ok() {
                let hmon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
                let mut mi = MONITORINFO {
                    cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                if GetMonitorInfoW(hmon, &mut mi).as_bool() {
                    let area = WorkArea {
                        min_x: f64::from(mi.rcWork.left),
                        min_y: f64::from(mi.rcWork.top),
                        max_x: f64::from(mi.rcWork.right),
                        max_y: f64::from(mi.rcWork.bottom),
                    };
                    let logical_pt_x = f64::from(pt.x) / scale;
                    let logical_pt_y = f64::from(pt.y) / scale;
                    let logical_area = WorkArea {
                        min_x: area.min_x / scale,
                        min_y: area.min_y / scale,
                        max_x: area.max_x / scale,
                        max_y: area.max_y / scale,
                    };
                    let (lx, ly) = clamp_origin_to_work_area(
                        logical_pt_x,
                        logical_pt_y,
                        f64::from(panel_width),
                        f64::from(panel_height),
                        logical_area,
                    );
                    let _ = SetWindowPos(
                        own,
                        HWND_TOPMOST,
                        (lx * scale).round() as i32,
                        (ly * scale).round() as i32,
                        w_phys as i32,
                        h_phys as i32,
                        SWP_SHOWWINDOW,
                    );
                }
            }
            let _ = ShowWindow(own, SW_SHOW);
        }

        let _ = Self::force_foreground(self.own_hwnd);
    }

    fn hide_and_restore_focus(&self, restore_focus: bool) -> bool {
        if self.own_hwnd != 0 {
            // SAFETY: Valid owned `HWND`.
            unsafe {
                let _ = ShowWindow(HWND(self.own_hwnd), SW_HIDE);
            }
        }

        let prev = self
            .stored_foreground
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();

        if !restore_focus {
            return true;
        }

        let Some(target) = prev.filter(|&h| h != 0 && h != self.own_hwnd) else {
            return true;
        };

        // SAFETY: `IsWindow` checks target validity before attempting foreground restoration.
        if unsafe { !IsWindow(HWND(target)).as_bool() } {
            return false;
        }

        if !Self::force_foreground(target) {
            return false;
        }

        let deadline = Instant::now() + FOCUS_RESTORE_TIMEOUT;
        // SAFETY: `GetForegroundWindow` is safe to poll.
        while unsafe { GetForegroundWindow() }.0 != target && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        unsafe { GetForegroundWindow() }.0 == target
    }

    fn clear_stored_foreground(&self) {
        let mut guard = self
            .stored_foreground
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *guard = None;
    }
}

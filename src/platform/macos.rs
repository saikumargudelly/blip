use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use objc2::ffi::object_setClass;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject};
use objc2::{declare_class, msg_send, msg_send_id, mutability, ClassType, DeclaredClass};
use objc2_app_kit::{
    NSAutoresizingMaskOptions, NSColor, NSEvent, NSPanel, NSScreen, NSStatusWindowLevel, NSView,
    NSVisualEffectBlendingMode, NSVisualEffectMaterial, NSVisualEffectState, NSVisualEffectView,
    NSWindow, NSWindowCollectionBehavior, NSWindowOrderingMode, NSWindowStyleMask,
};
use objc2_foundation::{MainThreadMarker, NSPoint, NSSize};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

use super::{clamp_origin_to_work_area, PlatformWindow, WorkArea};

const KEY_RESIGN_TIMEOUT: Duration = Duration::from_millis(100);

declare_class!(
    /// Non-activating `NSPanel` subclass injected over `winit`'s `WinitWindow` so Blip
    /// receives keyboard input (`canBecomeKeyWindow == true`) without stealing active-app status.
    #[derive(Debug)]
    pub struct BlipPanel;

    unsafe impl ClassType for BlipPanel {
        type Super = NSPanel;
        type Mutability = mutability::MainThreadOnly;
        const NAME: &'static str = "BlipPanel";
    }

    impl DeclaredClass for BlipPanel {}

    unsafe impl BlipPanel {
        #[method(canBecomeKeyWindow)]
        fn can_become_key_window(&self) -> bool {
            true
        }

        #[method(canBecomeMainWindow)]
        fn can_become_main_window(&self) -> bool {
            false
        }
    }
);

/// macOS `NSPanel` handle wrapped for `PlatformWindow` dispatch (all AppKit calls are
/// asserted on the main thread via `MainThreadMarker::new()`).
pub struct MacOsPlatformWindow {
    window_ptr: usize,
    mutated: AtomicBool,
}

impl MacOsPlatformWindow {
    /// Extracts the underlying `NSWindow` from `cc.window_handle()`, mutates its Objective-C
    /// class to `BlipPanel`, and configures non-activating floating Liquid Glass attributes.
    pub fn install_from_creation_context(cc: &eframe::CreationContext<'_>) -> Result<Self, String> {
        let mtm = MainThreadMarker::new().ok_or_else(|| {
            "MacOsPlatformWindow must be initialized on the main thread".to_owned()
        })?;

        let raw_handle = cc
            .window_handle()
            .map_err(|err| format!("failed to get raw window handle: {err}"))?
            .as_raw();

        let ns_view_ptr = match raw_handle {
            RawWindowHandle::AppKit(appkit) => appkit.ns_view.as_ptr() as *const NSView,
            other => return Err(format!("expected AppKit window handle, got {other:?}")),
        };

        // SAFETY: `ns_view_ptr` is a valid `NSView` pointer owned by `winit` on the main thread
        // for the lifetime of the `eframe` event loop.
        let ns_view: &NSView = unsafe { &*ns_view_ptr };
        let ns_window: Retained<NSWindow> = ns_view
            .window()
            .ok_or_else(|| "NSView has no parent NSWindow".to_owned())?;

        let win_ptr: *mut NSWindow = Retained::as_ptr(&ns_window) as *mut NSWindow;
        let panel_cls: *const AnyClass = BlipPanel::class();

        // SAFETY: Verify `WinitWindow` and `BlipPanel` share identical Objective-C ivar layout
        // size (`NSWindow` and `NSPanel` are both 528 bytes on macOS) before mutating isa.
        unsafe {
            let current_cls =
                objc2::ffi::object_getClass(win_ptr as *const objc2::ffi::objc_object);
            let current_size = objc2::ffi::class_getInstanceSize(current_cls);
            let target_size =
                objc2::ffi::class_getInstanceSize(panel_cls as *const objc2::ffi::objc_class);
            if current_size != target_size {
                return Err(format!(
                    "instance size mismatch for object_setClass: WinitWindow={current_size}, BlipPanel={target_size}"
                ));
            }
            object_setClass(
                win_ptr as *mut objc2::ffi::objc_object,
                panel_cls as *const objc2::ffi::objc_class,
            );
        }

        // SAFETY: `win_ptr` is now a `BlipPanel` (`NSPanel` subclass) on the main thread.
        let panel: &NSPanel = unsafe { &*(win_ptr as *const NSPanel) };
        let style = panel.styleMask() | NSWindowStyleMask::NonactivatingPanel;
        panel.setStyleMask(style);
        // SAFETY: Configure non-activating floating behavior, window transparency, and native
        // `NSVisualEffectView` Popover blur strictly below `WinitView` so `winit`'s
        // `WindowDelegate::view()` invariant (`contentView == WinitView`) remains intact.
        unsafe {
            panel.setCollectionBehavior(
                NSWindowCollectionBehavior::CanJoinAllSpaces
                    | NSWindowCollectionBehavior::FullScreenAuxiliary,
            );
            panel.setLevel(NSStatusWindowLevel);
            panel.setHidesOnDeactivate(false);
            panel.setFloatingPanel(true);
            panel.setBecomesKeyOnlyIfNeeded(false);
            panel.setOpaque(false);
            let clear = NSColor::clearColor();
            panel.setBackgroundColor(Some(&clear));
            panel.setHasShadow(true);

            let frame = ns_view
                .superview()
                .map_or_else(|| ns_view.bounds(), |_| ns_view.frame());
            let effect_view =
                NSVisualEffectView::initWithFrame(mtm.alloc::<NSVisualEffectView>(), frame);
            effect_view.setMaterial(NSVisualEffectMaterial::Popover);
            effect_view.setBlendingMode(NSVisualEffectBlendingMode::BehindWindow);
            effect_view.setState(NSVisualEffectState::Active);
            effect_view.setAutoresizingMask(
                NSAutoresizingMaskOptions::NSViewWidthSizable
                    | NSAutoresizingMaskOptions::NSViewHeightSizable,
            );
            effect_view.setWantsLayer(true);
            let layer: Option<Retained<AnyObject>> = msg_send_id![&effect_view, layer];
            if let Some(ref layer) = layer {
                let radius = f64::from(crate::shell::GLASS_CORNER_RADIUS);
                let _: () = msg_send![layer, setCornerRadius: radius];
                let _: () = msg_send![layer, setMasksToBounds: true];
            }
            if let Some(superview) = ns_view.superview() {
                superview.addSubview_positioned_relativeTo(
                    &effect_view,
                    NSWindowOrderingMode::NSWindowBelow,
                    Some(ns_view),
                );
            } else {
                ns_view.addSubview_positioned_relativeTo(
                    &effect_view,
                    NSWindowOrderingMode::NSWindowBelow,
                    None,
                );
            }
            let _ = panel.makeFirstResponder(Some(ns_view));
        }

        Ok(Self {
            window_ptr: win_ptr as usize,
            mutated: AtomicBool::new(true),
        })
    }

    fn panel(&self) -> Option<&NSPanel> {
        let _mtm = MainThreadMarker::new()?;
        if !self.mutated.load(Ordering::Acquire) || self.window_ptr == 0 {
            return None;
        }
        // SAFETY: `window_ptr` was validated as `BlipPanel` (`NSPanel` subclass) on the main
        // thread and remains live for the duration of `eframe::run_native`.
        Some(unsafe { &*(self.window_ptr as *const NSPanel) })
    }
}

impl PlatformWindow for MacOsPlatformWindow {
    fn show_near_cursor(&self, panel_width: f32, panel_height: f32, _pixels_per_point: f32) {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let Some(panel) = self.panel() else {
            return;
        };

        let w = f64::from(panel_width);
        let h = f64::from(panel_height);

        // Resize synchronously on AppKit before `setFrameOrigin` so AppKit does not shift origin.
        panel.setContentSize(NSSize::new(w, h));
        // SAFETY: Recalculates window shadow after resizing from `1x1` idle size.
        unsafe {
            panel.invalidateShadow();
        }

        // SAFETY: `NSEvent::mouseLocation()` returns global Cocoa screen coordinates (bottom-left origin).
        let cursor = unsafe { NSEvent::mouseLocation() };
        let screens = NSScreen::screens(mtm);
        let mut target_visible_frame = None;
        for screen in screens.iter() {
            let f = screen.frame();
            let area = WorkArea {
                min_x: f.origin.x,
                min_y: f.origin.y,
                max_x: f.origin.x + f.size.width,
                max_y: f.origin.y + f.size.height,
            };
            if area.contains_point(cursor.x, cursor.y) {
                target_visible_frame = Some(screen.visibleFrame());
                break;
            }
        }
        let visible_frame =
            target_visible_frame.or_else(|| NSScreen::mainScreen(mtm).map(|s| s.visibleFrame()));

        if let Some(vf) = visible_frame {
            let area = WorkArea {
                min_x: vf.origin.x,
                min_y: vf.origin.y,
                max_x: vf.origin.x + vf.size.width,
                max_y: vf.origin.y + vf.size.height,
            };
            // Position panel's top-left near cursor in native Cocoa bottom-left coordinates.
            let (ox, oy) = clamp_origin_to_work_area(cursor.x, cursor.y - h, w, h, area);
            // SAFETY: `setFrameOrigin` receives native Cocoa coordinates directly without Y-flip.
            unsafe {
                panel.setFrameOrigin(NSPoint::new(ox, oy));
            }
        }

        // SAFETY: Non-activating summon: bring panel to front and make it key without activating NSApp.
        unsafe {
            panel.orderFrontRegardless();
            panel.makeKeyWindow();
        }
    }

    fn hide_and_restore_focus(&self, _restore_focus: bool) -> bool {
        let Some(panel) = self.panel() else {
            return false;
        };
        panel.orderOut(None);

        let deadline = Instant::now() + KEY_RESIGN_TIMEOUT;
        while panel.isKeyWindow() && Instant::now() < deadline {
            std::thread::yield_now();
        }
        !panel.isKeyWindow()
    }
}

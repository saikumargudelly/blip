use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool};
use objc2::{declare_class, msg_send, msg_send_id, mutability, sel, ClassType, DeclaredClass};
use objc2_app_kit::{
    NSAppearance, NSAppearanceCustomization, NSAutoresizingMaskOptions, NSBackingStoreType,
    NSColor, NSEvent, NSImage, NSPanel, NSScreen, NSStatusBar, NSStatusItem, NSStatusWindowLevel,
    NSVariableStatusItemLength, NSView, NSVisualEffectBlendingMode, NSVisualEffectMaterial,
    NSVisualEffectState, NSVisualEffectView, NSWindowCollectionBehavior, NSWindowStyleMask,
};
use objc2_foundation::{ns_string, MainThreadMarker, NSObject, NSPoint, NSRect, NSSize};

use crate::hotkey::{UiCommandSink, VisibilityState};

use super::{clamp_origin_to_work_area, PlatformWindow, WorkArea};

const KEY_RESIGN_TIMEOUT: Duration = Duration::from_millis(100);
const GLASS_CORNER_RADIUS: f64 = 12.0;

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

        #[method(performKeyEquivalent:)]
        fn perform_key_equivalent(&self, event: &NSEvent) -> Bool {
            let delegate: Option<Retained<AnyObject>> = unsafe { msg_send_id![self, delegate] };
            if let Some(del) = delegate {
                let responds: Bool =
                    unsafe { msg_send![&del, respondsToSelector: sel!(blipHandleKeyEquivalent:)] };
                if responds.as_bool() {
                    let handled: Bool =
                        unsafe { msg_send![&del, blipHandleKeyEquivalent: event] };
                    if handled.as_bool() {
                        return Bool::YES;
                    }
                }
            }
            unsafe { msg_send![super(self), performKeyEquivalent: event] }
        }
    }
);

struct StatusTargetIvars {
    visibility: Arc<VisibilityState>,
    sink: Arc<dyn UiCommandSink>,
}

declare_class!(
    /// Objective-C action target wired to the macOS menu bar `NSStatusItem` button.
    struct BlipStatusTarget;

    unsafe impl ClassType for BlipStatusTarget {
        type Super = NSObject;
        type Mutability = mutability::MainThreadOnly;
        const NAME: &'static str = "BlipStatusTarget";
    }

    impl DeclaredClass for BlipStatusTarget {
        type Ivars = StatusTargetIvars;
    }

    unsafe impl BlipStatusTarget {
        #[method(togglePanel:)]
        fn toggle_panel(&self, _sender: Option<&AnyObject>) {
            let next_visible = self.ivars().visibility.toggle();
            self.ivars().sink.set_panel_visible(next_visible);
        }
    }
);

impl BlipStatusTarget {
    fn new(
        mtm: MainThreadMarker,
        visibility: Arc<VisibilityState>,
        sink: Arc<dyn UiCommandSink>,
    ) -> Retained<Self> {
        let this = mtm
            .alloc::<Self>()
            .set_ivars(StatusTargetIvars { visibility, sink });
        // SAFETY: `NSObject::init` initializes the allocated `BlipStatusTarget`.
        unsafe { msg_send_id![super(this), init] }
    }
}

/// macOS `NSPanel` and `NSStatusItem` handle wrapped for `PlatformWindow` dispatch (all AppKit
/// calls are asserted on the main thread via `MainThreadMarker::new()`).
pub struct MacOsPlatformWindow {
    window_ptr: usize,
    status_item_ptr: usize,
    status_target_ptr: usize,
    mutated: AtomicBool,
}

impl Drop for MacOsPlatformWindow {
    fn drop(&mut self) {
        if MainThreadMarker::new().is_some() {
            if self.status_item_ptr != 0 {
                // SAFETY: Reclaims the retained `NSStatusItem` created on the main thread.
                let _ = unsafe { Retained::from_raw(self.status_item_ptr as *mut NSStatusItem) };
                self.status_item_ptr = 0;
            }
            if self.status_target_ptr != 0 {
                // SAFETY: Reclaims the retained `BlipStatusTarget` created on the main thread.
                let _ =
                    unsafe { Retained::from_raw(self.status_target_ptr as *mut BlipStatusTarget) };
                self.status_target_ptr = 0;
            }
        }
    }
}

impl MacOsPlatformWindow {
    /// Allocates a native non-activating `BlipPanel` (`NSPanel`) with `NSVisualEffectView`
    /// Liquid Glass backing and installs the macOS menu bar `NSStatusItem`.
    pub fn new_native(
        visibility: Arc<VisibilityState>,
        sink: Arc<dyn UiCommandSink>,
    ) -> Result<Self, String> {
        let mtm = MainThreadMarker::new().ok_or_else(|| {
            "MacOsPlatformWindow must be initialized on the main thread".to_owned()
        })?;

        let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(340.0, 520.0));
        let style = NSWindowStyleMask::Borderless
            | NSWindowStyleMask::NonactivatingPanel
            | NSWindowStyleMask::Resizable;
        // SAFETY: `BlipPanel` is a `NSPanel` subclass initialized on the main thread.
        let panel_retained: Retained<BlipPanel> = unsafe {
            msg_send_id![
                mtm.alloc::<BlipPanel>(),
                initWithContentRect: frame,
                styleMask: style,
                backing: NSBackingStoreType::NSBackingStoreBuffered,
                defer: false
            ]
        };
        let win_ptr = Retained::into_raw(panel_retained) as *mut NSPanel;
        // SAFETY: `win_ptr` is a live `BlipPanel` (`NSPanel`) retained for app lifetime.
        let panel: &NSPanel = unsafe { &*win_ptr };

        unsafe {
            panel.setCollectionBehavior(
                NSWindowCollectionBehavior::CanJoinAllSpaces
                    | NSWindowCollectionBehavior::FullScreenAuxiliary
                    | NSWindowCollectionBehavior::Transient,
            );
            panel.setLevel(NSStatusWindowLevel);
            panel.setHidesOnDeactivate(false);
            panel.setFloatingPanel(true);
            panel.setBecomesKeyOnlyIfNeeded(false);
            panel.setOpaque(false);
            let clear = NSColor::clearColor();
            panel.setBackgroundColor(Some(&clear));
            panel.setHasShadow(true);
            panel.setMinSize(NSSize::new(300.0, 360.0));
            panel.setMaxSize(NSSize::new(720.0, 900.0));
            panel.setMovable(true);
            panel.setMovableByWindowBackground(true);

            let content_rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(340.0, 520.0));
            let effect_view =
                NSVisualEffectView::initWithFrame(mtm.alloc::<NSVisualEffectView>(), content_rect);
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
                let _: () = msg_send![layer, setCornerRadius: GLASS_CORNER_RADIUS];
                let _: () = msg_send![layer, setMasksToBounds: true];
            }
            let effect_as_view: &NSView = &effect_view;
            panel.setContentView(Some(effect_as_view));
        }

        // SAFETY: Create and retain `NSStatusItem` + action target on the main thread.
        let status_target = BlipStatusTarget::new(mtm, visibility, sink);
        let status_bar = unsafe { NSStatusBar::systemStatusBar() };
        let status_item = unsafe { status_bar.statusItemWithLength(NSVariableStatusItemLength) };
        unsafe {
            if let Some(button) = status_item.button(mtm) {
                if let Some(image) = NSImage::imageWithSystemSymbolName_accessibilityDescription(
                    ns_string!("paperclip"),
                    None,
                ) {
                    image.setTemplate(true);
                    button.setImage(Some(&image));
                } else {
                    button.setTitle(ns_string!("Blip"));
                }
                button.setTarget(Some(&status_target));
                button.setAction(Some(sel!(togglePanel:)));
            }
        }

        Ok(Self {
            window_ptr: win_ptr as usize,
            status_item_ptr: Retained::into_raw(status_item) as usize,
            status_target_ptr: Retained::into_raw(status_target) as usize,
            mutated: AtomicBool::new(true),
        })
    }

    pub(crate) fn panel(&self) -> Option<&NSPanel> {
        let _mtm = MainThreadMarker::new()?;
        if !self.mutated.load(Ordering::Acquire) || self.window_ptr == 0 {
            return None;
        }
        // SAFETY: `window_ptr` was validated as `BlipPanel` (`NSPanel` subclass) on the main
        // thread and remains live for the duration of `eframe::run_native`.
        Some(unsafe { &*(self.window_ptr as *const NSPanel) })
    }

    pub(crate) fn apply_glass_theme(&self, theme: &str) {
        let Some(panel) = self.panel() else {
            return;
        };
        unsafe {
            match theme {
                "dark_hud" => {
                    let name = ns_string!("NSAppearanceNameVibrantDark");
                    let app = NSAppearance::appearanceNamed(name);
                    panel.setAppearance(app.as_deref());
                    if let Some(cv) = panel.contentView() {
                        let ev: &NSVisualEffectView =
                            &*(Retained::as_ptr(&cv) as *const NSVisualEffectView);
                        ev.setMaterial(NSVisualEffectMaterial::HUDWindow);
                    }
                }
                "light_popover" => {
                    let name = ns_string!("NSAppearanceNameVibrantLight");
                    let app = NSAppearance::appearanceNamed(name);
                    panel.setAppearance(app.as_deref());
                    if let Some(cv) = panel.contentView() {
                        let ev: &NSVisualEffectView =
                            &*(Retained::as_ptr(&cv) as *const NSVisualEffectView);
                        ev.setMaterial(NSVisualEffectMaterial::Popover);
                    }
                }
                _ => {
                    panel.setAppearance(None);
                    if let Some(cv) = panel.contentView() {
                        let ev: &NSVisualEffectView =
                            &*(Retained::as_ptr(&cv) as *const NSVisualEffectView);
                        ev.setMaterial(NSVisualEffectMaterial::Popover);
                    }
                }
            }
        }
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

    fn set_panel_size(&self, width: f32, height: f32) {
        self.reclamp_to_screen(width, height);
    }

    fn reclamp_to_screen(&self, width: f32, height: f32) {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let Some(panel) = self.panel() else {
            return;
        };

        let frame = panel.frame();
        let left_x = frame.origin.x;
        let top_y = frame.origin.y + frame.size.height;
        let w = f64::from(width);
        let h = f64::from(height);

        let visible_frame = panel
            .screen()
            .or_else(|| NSScreen::mainScreen(mtm))
            .map(|s| s.visibleFrame());

        if let Some(vf) = visible_frame {
            let area = WorkArea {
                min_x: vf.origin.x,
                min_y: vf.origin.y,
                max_x: vf.origin.x + vf.size.width,
                max_y: vf.origin.y + vf.size.height,
            };
            let (ox, oy) = clamp_origin_to_work_area(left_x, top_y - h, w, h, area);
            panel.setFrame_display(NSRect::new(NSPoint::new(ox, oy), NSSize::new(w, h)), true);
        } else {
            panel.setContentSize(NSSize::new(w, h));
        }

        // SAFETY: Re-syncs native shadow after programmatic resize between picker and preferences.
        unsafe {
            panel.invalidateShadow();
        }
    }

    fn set_status_item_visible(&self, visible: bool) {
        let Some(_mtm) = MainThreadMarker::new() else {
            return;
        };
        if self.status_item_ptr == 0 {
            return;
        }
        // SAFETY: `status_item_ptr` is a retained `NSStatusItem` accessed on the main thread.
        let status_item = unsafe { &*(self.status_item_ptr as *const NSStatusItem) };
        unsafe {
            status_item.setVisible(visible);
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
        crate::hotkey::release_idle_allocator_pages();
        !panel.isKeyWindow()
    }
}

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool};
use objc2::{
    class, declare_class, msg_send, msg_send_id, mutability, sel, ClassType, DeclaredClass,
};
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
const GLASS_CORNER_RADIUS: f64 = 20.0;

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGPathCreateWithRoundedRect(
        rect: NSRect,
        corner_width: f64,
        corner_height: f64,
        transform: *const c_void,
    ) -> *const c_void;
    fn CGPathRelease(path: *const c_void);
}

#[link(name = "QuartzCore", kind = "framework")]
extern "C" {}

pub(crate) unsafe fn apply_diagonal_glass_rim(
    layer: &AnyObject,
    bounds: NSRect,
    radius: f64,
    is_light: bool,
) {
    if bounds.size.width <= 2.0 || bounds.size.height <= 2.0 {
        return;
    }
    let Some(grad_cls) = AnyClass::get("CAGradientLayer") else {
        return;
    };
    let Some(shape_cls) = AnyClass::get("CAShapeLayer") else {
        return;
    };

    let sublayers: Option<Retained<objc2_foundation::NSArray<AnyObject>>> =
        msg_send_id![layer, sublayers];
    let mut existing: Option<*const AnyObject> = None;
    if let Some(subs) = sublayers {
        for sub in subs.iter() {
            let name: Option<Retained<objc2_foundation::NSString>> = msg_send_id![sub, name];
            if name.as_deref() == Some(ns_string!("blip_glass_rim")) {
                existing = Some(sub as *const AnyObject);
                break;
            }
        }
    }

    let _owned_grad: Option<Retained<AnyObject>>;
    let grad: &AnyObject = match existing {
        Some(ptr) => {
            _owned_grad = None;
            &*ptr
        }
        None => {
            let g: Retained<AnyObject> = msg_send_id![grad_cls, layer];
            let _: () = msg_send![&g, setName: ns_string!("blip_glass_rim")];
            let _: () = msg_send![&g, setStartPoint: NSPoint::new(0.0, 1.0)];
            let _: () = msg_send![&g, setEndPoint: NSPoint::new(1.0, 0.0)];

            let n0: Retained<AnyObject> = msg_send_id![class!(NSNumber), numberWithDouble: 0.0_f64];
            let n1: Retained<AnyObject> =
                msg_send_id![class!(NSNumber), numberWithDouble: 0.26_f64];
            let n2: Retained<AnyObject> =
                msg_send_id![class!(NSNumber), numberWithDouble: 0.50_f64];
            let n3: Retained<AnyObject> =
                msg_send_id![class!(NSNumber), numberWithDouble: 0.74_f64];
            let n4: Retained<AnyObject> = msg_send_id![class!(NSNumber), numberWithDouble: 1.0_f64];
            let loc_arr: [*const AnyObject; 5] = [
                Retained::as_ptr(&n0),
                Retained::as_ptr(&n1),
                Retained::as_ptr(&n2),
                Retained::as_ptr(&n3),
                Retained::as_ptr(&n4),
            ];
            let locs: Retained<AnyObject> = msg_send_id![
                class!(NSArray),
                arrayWithObjects: loc_arr.as_ptr(),
                count: loc_arr.len()
            ];
            let _: () = msg_send![&g, setLocations: &*locs];

            let mask: Retained<AnyObject> = msg_send_id![shape_cls, layer];
            let clear_cg: *const AnyObject = msg_send![&NSColor::clearColor(), CGColor];
            let white_cg: *const AnyObject = msg_send![&NSColor::whiteColor(), CGColor];
            let _: () = msg_send![&mask, setFillColor: clear_cg];
            let _: () = msg_send![&mask, setStrokeColor: white_cg];
            let _: () = msg_send![&mask, setLineWidth: 1.0_f64];
            let _: () = msg_send![&g, setMask: &*mask];
            let _: () = msg_send![layer, addSublayer: &*g];
            _owned_grad = Some(g);
            _owned_grad.as_deref().unwrap()
        }
    };

    let colors_vec = if is_light {
        [
            NSColor::colorWithCalibratedWhite_alpha(1.0, 0.85),
            NSColor::colorWithCalibratedWhite_alpha(1.0, 0.25),
            NSColor::colorWithCalibratedWhite_alpha(0.0, 0.06),
            NSColor::colorWithCalibratedWhite_alpha(1.0, 0.20),
            NSColor::colorWithCalibratedWhite_alpha(1.0, 0.65),
        ]
    } else {
        [
            NSColor::colorWithCalibratedWhite_alpha(1.0, 0.50),
            NSColor::colorWithCalibratedWhite_alpha(1.0, 0.10),
            NSColor::colorWithCalibratedWhite_alpha(1.0, 0.03),
            NSColor::colorWithCalibratedWhite_alpha(1.0, 0.08),
            NSColor::colorWithCalibratedWhite_alpha(1.0, 0.34),
        ]
    };
    let cg_arr: [*const AnyObject; 5] = [
        msg_send![&colors_vec[0], CGColor],
        msg_send![&colors_vec[1], CGColor],
        msg_send![&colors_vec[2], CGColor],
        msg_send![&colors_vec[3], CGColor],
        msg_send![&colors_vec[4], CGColor],
    ];
    let colors: Retained<AnyObject> = msg_send_id![
        class!(NSArray),
        arrayWithObjects: cg_arr.as_ptr(),
        count: cg_arr.len()
    ];
    let _: () = msg_send![grad, setColors: &*colors];
    let _: () = msg_send![grad, setFrame: bounds];
    let _: () = msg_send![grad, setZPosition: 100.0_f64];

    if let Some(mask) = msg_send_id![grad, mask] {
        let mask: Retained<AnyObject> = mask;
        let _: () = msg_send![&mask, setFrame: bounds];

        let w_key = ns_string!("blip_rim_w");
        let h_key = ns_string!("blip_rim_h");
        let r_key = ns_string!("blip_rim_r");
        let cached_w: Option<Retained<AnyObject>> = msg_send_id![&mask, valueForKey: w_key];
        let cached_h: Option<Retained<AnyObject>> = msg_send_id![&mask, valueForKey: h_key];
        let cached_r: Option<Retained<AnyObject>> = msg_send_id![&mask, valueForKey: r_key];
        let path_matches = match (cached_w, cached_h, cached_r) {
            (Some(w_obj), Some(h_obj), Some(r_obj)) => {
                let cw: f64 = msg_send![&*w_obj, doubleValue];
                let ch: f64 = msg_send![&*h_obj, doubleValue];
                let cr: f64 = msg_send![&*r_obj, doubleValue];
                (cw - bounds.size.width).abs() < 0.01
                    && (ch - bounds.size.height).abs() < 0.01
                    && (cr - radius).abs() < 0.01
            }
            _ => false,
        };

        if !path_matches {
            let inset = NSRect::new(
                NSPoint::new(0.5, 0.5),
                NSSize::new(
                    (bounds.size.width - 1.0).max(1.0),
                    (bounds.size.height - 1.0).max(1.0),
                ),
            );
            let r = (radius - 0.5)
                .max(1.0)
                .min(inset.size.width * 0.5)
                .min(inset.size.height * 0.5);
            let path = CGPathCreateWithRoundedRect(inset, r, r, core::ptr::null());
            if !path.is_null() {
                let _: () = msg_send![&mask, setPath: path];
                CGPathRelease(path);
                let nw: Retained<AnyObject> =
                    msg_send_id![class!(NSNumber), numberWithDouble: bounds.size.width];
                let nh: Retained<AnyObject> =
                    msg_send_id![class!(NSNumber), numberWithDouble: bounds.size.height];
                let nr: Retained<AnyObject> =
                    msg_send_id![class!(NSNumber), numberWithDouble: radius];
                let _: () = msg_send![&mask, setValue: &*nw, forKey: w_key];
                let _: () = msg_send![&mask, setValue: &*nh, forKey: h_key];
                let _: () = msg_send![&mask, setValue: &*nr, forKey: r_key];
            }
        }
    }
}

pub(crate) unsafe fn remove_diagonal_glass_rim(layer: &AnyObject) {
    let sublayers: Option<Retained<objc2_foundation::NSArray<AnyObject>>> =
        msg_send_id![layer, sublayers];
    if let Some(subs) = sublayers {
        for sub in subs.iter() {
            let name: Option<Retained<objc2_foundation::NSString>> = msg_send_id![sub, name];
            if name.as_deref() == Some(ns_string!("blip_glass_rim")) {
                let _: () = msg_send![sub, removeFromSuperlayer];
                break;
            }
        }
    }
}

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

        #[method(flagsChanged:)]
        fn flags_changed(&self, event: &NSEvent) {
            let delegate: Option<Retained<AnyObject>> = unsafe { msg_send_id![self, delegate] };
            if let Some(del) = delegate {
                let responds: Bool =
                    unsafe { msg_send![&del, respondsToSelector: sel!(blipHandleFlagsChanged:)] };
                if responds.as_bool() {
                    let _: () = unsafe { msg_send![&del, blipHandleFlagsChanged: event] };
                }
            }
            let _: () = unsafe { msg_send![super(self), flagsChanged: event] };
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
            effect_view.setMaterial(NSVisualEffectMaterial::UnderWindowBackground);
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
                let _: () = msg_send![layer, setCornerCurve: ns_string!("continuous")];
                let _: () = msg_send![layer, setMasksToBounds: true];
                apply_diagonal_glass_rim(layer, content_rect, GLASS_CORNER_RADIUS, false);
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
            let is_light = match theme {
                "dark_hud" => {
                    let name = ns_string!("NSAppearanceNameVibrantDark");
                    let app = NSAppearance::appearanceNamed(name);
                    panel.setAppearance(app.as_deref());
                    if let Some(cv) = panel.contentView() {
                        let ev: &NSVisualEffectView =
                            &*(Retained::as_ptr(&cv) as *const NSVisualEffectView);
                        ev.setMaterial(NSVisualEffectMaterial::UnderWindowBackground);
                    }
                    false
                }
                "light_popover" => {
                    let name = ns_string!("NSAppearanceNameVibrantLight");
                    let app = NSAppearance::appearanceNamed(name);
                    panel.setAppearance(app.as_deref());
                    if let Some(cv) = panel.contentView() {
                        let ev: &NSVisualEffectView =
                            &*(Retained::as_ptr(&cv) as *const NSVisualEffectView);
                        ev.setMaterial(NSVisualEffectMaterial::UnderWindowBackground);
                    }
                    true
                }
                _ => {
                    panel.setAppearance(None);
                    if let Some(cv) = panel.contentView() {
                        let ev: &NSVisualEffectView =
                            &*(Retained::as_ptr(&cv) as *const NSVisualEffectView);
                        ev.setMaterial(NSVisualEffectMaterial::UnderWindowBackground);
                    }
                    false
                }
            };
            if let Some(cv) = panel.contentView() {
                let layer: Option<Retained<AnyObject>> = msg_send_id![&*cv, layer];
                if let Some(ref layer) = layer {
                    apply_diagonal_glass_rim(layer, cv.bounds(), GLASS_CORNER_RADIUS, is_light);
                }
            }
        }
    }

    pub(crate) fn refresh_root_glass_rim(&self, is_light: bool) {
        let Some(panel) = self.panel() else {
            return;
        };
        unsafe {
            if let Some(cv) = panel.contentView() {
                let layer: Option<Retained<AnyObject>> = msg_send_id![&*cv, layer];
                if let Some(ref layer) = layer {
                    apply_diagonal_glass_rim(layer, cv.bounds(), GLASS_CORNER_RADIUS, is_light);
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
            if (frame.origin.x - ox).abs() <= 0.5
                && (frame.origin.y - oy).abs() <= 0.5
                && (frame.size.width - w).abs() <= 0.5
                && (frame.size.height - h).abs() <= 0.5
            {
                return;
            }
            panel.setFrame_display(NSRect::new(NSPoint::new(ox, oy), NSSize::new(w, h)), true);
        } else {
            if (frame.size.width - w).abs() <= 0.5 && (frame.size.height - h).abs() <= 0.5 {
                return;
            }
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

use std::cell::RefCell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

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

const GLASS_CORNER_RADIUS: f64 = 20.0;
const RIM_RETINA_SCALE: f64 = 2.0;
const MAX_RIM_CGIMAGE_CACHE: usize = 16;
const CG_IMAGE_ALPHA_PREMULTIPLIED_LAST: u32 = 1;

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGPathCreateWithRoundedRect(
        rect: NSRect,
        corner_width: f64,
        corner_height: f64,
        transform: *const c_void,
    ) -> *const c_void;
    fn CGPathRelease(path: *const c_void);
    fn CGColorSpaceCreateDeviceRGB() -> *const c_void;
    fn CGColorSpaceRelease(space: *const c_void);
    fn CGGradientCreateWithColorComponents(
        space: *const c_void,
        components: *const f64,
        locations: *const f64,
        count: usize,
    ) -> *const c_void;
    fn CGGradientRelease(gradient: *const c_void);
    fn CGBitmapContextCreate(
        data: *mut c_void,
        width: usize,
        height: usize,
        bits_per_component: usize,
        bytes_per_row: usize,
        space: *const c_void,
        bitmap_info: u32,
    ) -> *const c_void;
    fn CGBitmapContextCreateImage(context: *const c_void) -> *const c_void;
    fn CGContextRelease(c: *const c_void);
    fn CGContextScaleCTM(c: *const c_void, sx: f64, sy: f64);
    fn CGContextSetLineWidth(c: *const c_void, width: f64);
    fn CGContextAddPath(c: *const c_void, path: *const c_void);
    fn CGContextReplacePathWithStrokedPath(c: *const c_void);
    fn CGContextClip(c: *const c_void);
    fn CGContextDrawLinearGradient(
        c: *const c_void,
        gradient: *const c_void,
        start_point: NSPoint,
        end_point: NSPoint,
        options: u32,
    );
    fn CGImageRelease(image: *const c_void);
}

#[link(name = "QuartzCore", kind = "framework")]
extern "C" {}

#[derive(Clone, Copy, PartialEq, Eq)]
struct RimCacheKey {
    width_px: u32,
    height_px: u32,
    radius_px: u32,
    is_dark_theme: bool,
    is_accent: bool,
}

struct OwnedCgImage(*const c_void);

impl Drop for OwnedCgImage {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CGImageRelease(self.0) };
        }
    }
}

thread_local! {
    static RIM_CGIMAGE_CACHE: RefCell<Vec<(RimCacheKey, OwnedCgImage)>> =
        const { RefCell::new(Vec::new()) };
}

unsafe fn render_diagonal_rim_cgimage(
    width_pt: f64,
    height_pt: f64,
    radius_pt: f64,
    is_light: bool,
) -> *const c_void {
    let width_px = (width_pt * RIM_RETINA_SCALE).round().max(4.0) as usize;
    let height_px = (height_pt * RIM_RETINA_SCALE).round().max(4.0) as usize;
    let space = CGColorSpaceCreateDeviceRGB();
    if space.is_null() {
        return core::ptr::null();
    }
    let ctx = CGBitmapContextCreate(
        core::ptr::null_mut(),
        width_px,
        height_px,
        8,
        width_px * 4,
        space,
        CG_IMAGE_ALPHA_PREMULTIPLIED_LAST,
    );
    if ctx.is_null() {
        CGColorSpaceRelease(space);
        return core::ptr::null();
    }

    CGContextScaleCTM(ctx, RIM_RETINA_SCALE, RIM_RETINA_SCALE);

    let inset = NSRect::new(
        NSPoint::new(0.5, 0.5),
        NSSize::new((width_pt - 1.0).max(1.0), (height_pt - 1.0).max(1.0)),
    );
    let r = (radius_pt - 0.5)
        .max(1.0)
        .min(inset.size.width * 0.5)
        .min(inset.size.height * 0.5);
    let path = CGPathCreateWithRoundedRect(inset, r, r, core::ptr::null());
    if path.is_null() {
        CGContextRelease(ctx);
        CGColorSpaceRelease(space);
        return core::ptr::null();
    }

    CGContextAddPath(ctx, path);
    CGPathRelease(path);
    CGContextSetLineWidth(ctx, 1.0);
    CGContextReplacePathWithStrokedPath(ctx);
    CGContextClip(ctx);

    let components: [f64; 20] = if is_light {
        [
            1.0, 1.0, 1.0, 0.85, // 0.0
            1.0, 1.0, 1.0, 0.25, // 0.26
            0.0, 0.0, 0.0, 0.06, // 0.50
            1.0, 1.0, 1.0, 0.20, // 0.74
            1.0, 1.0, 1.0, 0.65, // 1.0
        ]
    } else {
        [
            1.0, 1.0, 1.0, 0.50, // 0.0
            1.0, 1.0, 1.0, 0.10, // 0.26
            1.0, 1.0, 1.0, 0.03, // 0.50
            1.0, 1.0, 1.0, 0.08, // 0.74
            1.0, 1.0, 1.0, 0.34, // 1.0
        ]
    };
    let locations: [f64; 5] = [0.0, 0.26, 0.50, 0.74, 1.0];
    let grad =
        CGGradientCreateWithColorComponents(space, components.as_ptr(), locations.as_ptr(), 5);
    if !grad.is_null() {
        // kCGGradientDrawsBeforeStartLocation (1) | kCGGradientDrawsAfterEndLocation (2)
        CGContextDrawLinearGradient(
            ctx,
            grad,
            NSPoint::new(0.0, height_pt),
            NSPoint::new(width_pt, 0.0),
            3,
        );
        CGGradientRelease(grad);
    }

    let img = CGBitmapContextCreateImage(ctx);
    CGContextRelease(ctx);
    CGColorSpaceRelease(space);
    img
}

unsafe fn cached_diagonal_rim_cgimage(
    width_pt: f64,
    height_pt: f64,
    radius_pt: f64,
    is_light: bool,
    is_accent: bool,
) -> *const c_void {
    let key = RimCacheKey {
        width_px: (width_pt * RIM_RETINA_SCALE).round().max(4.0) as u32,
        height_px: (height_pt * RIM_RETINA_SCALE).round().max(4.0) as u32,
        radius_px: (radius_pt * RIM_RETINA_SCALE).round().max(2.0) as u32,
        is_dark_theme: !is_light,
        is_accent,
    };
    RIM_CGIMAGE_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        if let Some(pos) = cache.iter().position(|(k, _)| *k == key) {
            let entry = cache.remove(pos);
            let ptr = entry.1 .0;
            cache.push(entry);
            return ptr;
        }
        let img = render_diagonal_rim_cgimage(width_pt, height_pt, radius_pt, is_light);
        if img.is_null() {
            return core::ptr::null();
        }
        if cache.len() >= MAX_RIM_CGIMAGE_CACHE {
            cache.remove(0);
        }
        cache.push((key, OwnedCgImage(img)));
        img
    })
}

pub(crate) unsafe fn apply_diagonal_glass_rim(
    layer: &AnyObject,
    bounds: NSRect,
    radius: f64,
    is_light: bool,
) {
    if bounds.size.width <= 2.0 || bounds.size.height <= 2.0 {
        return;
    }
    let Some(ca_cls) = AnyClass::get("CALayer") else {
        return;
    };
    let cg_image = cached_diagonal_rim_cgimage(
        bounds.size.width,
        bounds.size.height,
        radius,
        is_light,
        false,
    );
    if cg_image.is_null() {
        return;
    }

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

    let _owned_rim: Option<Retained<AnyObject>>;
    let rim: &AnyObject = match existing {
        Some(ptr) => {
            _owned_rim = None;
            &*ptr
        }
        None => {
            let r_layer: Retained<AnyObject> = msg_send_id![ca_cls, layer];
            let _: () = msg_send![&r_layer, setName: ns_string!("blip_glass_rim")];
            // kCALayerWidthSizable (2) | kCALayerHeightSizable (16)
            let _: () = msg_send![&r_layer, setAutoresizingMask: 18_u32];
            let _: () = msg_send![layer, addSublayer: &*r_layer];
            _owned_rim = Some(r_layer);
            _owned_rim.as_deref().unwrap()
        }
    };

    let cur_hidden: Bool = msg_send![rim, isHidden];
    let cur_contents: *const c_void = msg_send![rim, contents];
    let cur_frame: NSRect = msg_send![rim, frame];
    if !cur_hidden.as_bool()
        && cur_contents == cg_image
        && (cur_frame.size.width - bounds.size.width).abs() < 0.1
        && (cur_frame.size.height - bounds.size.height).abs() < 0.1
    {
        return;
    }

    let _: () = msg_send![class!(CATransaction), begin];
    let _: () = msg_send![class!(CATransaction), setDisableActions: Bool::YES];
    let _: () = msg_send![rim, setHidden: Bool::NO];
    let _: () = msg_send![rim, setFrame: bounds];
    let _: () = msg_send![rim, setZPosition: 100.0_f64];
    let _: () = msg_send![rim, setContentsScale: RIM_RETINA_SCALE];
    let _: () = msg_send![rim, setContents: cg_image];
    let _: () = msg_send![class!(CATransaction), commit];
}

pub(crate) unsafe fn hide_diagonal_glass_rim(layer: &AnyObject) {
    let sublayers: Option<Retained<objc2_foundation::NSArray<AnyObject>>> =
        msg_send_id![layer, sublayers];
    if let Some(subs) = sublayers {
        for sub in subs.iter() {
            let name: Option<Retained<objc2_foundation::NSString>> = msg_send_id![sub, name];
            if name.as_deref() == Some(ns_string!("blip_glass_rim")) {
                let hidden: Bool = msg_send![sub, isHidden];
                if !hidden.as_bool() {
                    let _: () = msg_send![class!(CATransaction), begin];
                    let _: () = msg_send![class!(CATransaction), setDisableActions: Bool::YES];
                    let _: () = msg_send![sub, setHidden: Bool::YES];
                    let _: () = msg_send![class!(CATransaction), commit];
                }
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
            effect_view.setState(NSVisualEffectState::Inactive);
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

    pub(crate) fn set_effect_active(&self, active: bool) {
        let Some(panel) = self.panel() else {
            return;
        };
        unsafe {
            if let Some(cv) = panel.contentView() {
                let is_vev: Bool = msg_send![&*cv, isKindOfClass: NSVisualEffectView::class()];
                if is_vev.as_bool() {
                    let ev: &NSVisualEffectView =
                        &*(Retained::as_ptr(&cv) as *const NSVisualEffectView);
                    ev.setState(if active {
                        NSVisualEffectState::Active
                    } else {
                        NSVisualEffectState::Inactive
                    });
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

        // SAFETY: Non-activating summon: activate glass blur, bring panel to front, and make key.
        self.set_effect_active(true);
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
        self.set_effect_active(false);
        panel.orderOut(None);
        crate::hotkey::release_idle_allocator_pages();
        !panel.isKeyWindow()
    }
}

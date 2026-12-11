use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::ffi::c_void;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use global_hotkey::hotkey::{HotKey, Modifiers};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, Sel};
use objc2::{
    class, declare_class, msg_send, msg_send_id, mutability, sel, ClassType, DeclaredClass,
};
use objc2_app_kit::{
    NSApplication, NSAutoresizingMaskOptions, NSButton, NSColor, NSEvent, NSEventModifierFlags,
    NSFocusRingType, NSFont, NSImage, NSImageView, NSPopUpButton, NSScrollView, NSStackView,
    NSSwitch, NSTableCellView, NSTableColumn, NSTableView, NSTableViewColumnAutoresizingStyle,
    NSTableViewSelectionHighlightStyle, NSTextAlignment, NSTextField, NSTrackingArea,
    NSTrackingAreaOptions, NSView,
};
use objc2_foundation::{
    ns_string, MainThreadMarker, NSIndexSet, NSInteger, NSNotification, NSObject, NSObjectProtocol,
    NSPoint, NSRect, NSSize, NSString,
};

use crate::classify::{classify_content, ContentBadge};
use crate::db::{default_db_path, AppConfig, ClipboardStore, EntryOrigin};
use crate::hotkey::{
    default_hotkey, format_hotkey_display, mac_keycode_to_code, parse_hotkey, serialize_hotkey,
    HotkeyRebinder, UiCommandSink, VisibilityState, CONFIG_KEY_GLOBAL_HOTKEY,
};
use crate::macos_settings::{
    build_settings_ui, make_hstack, make_label_ctrl, make_push_button, set_tab_bar_selection,
    SettingsRefs,
};
use crate::paste::{clear_os_clipboard, ClipboardWriter};
use crate::picker::PickerState;
use crate::platform::macos::MacOsPlatformWindow;
use crate::platform::PlatformWindow;
use crate::sync::{parse_slash_command, SlashCommand, SyncHandle};
use crate::watcher::SuppressionRegistry;

const DEFAULT_PANEL_WIDTH: f64 = 340.0;
const DEFAULT_PANEL_HEIGHT: f64 = 520.0;
const SETTINGS_PANEL_WIDTH: f64 = 340.0;
const SETTINGS_PANEL_HEIGHT: f64 = 520.0;
const MIN_PANEL_WIDTH: f64 = 300.0;
const MIN_PANEL_HEIGHT: f64 = 360.0;
const EMPTY_PANEL_HEIGHT: f64 = 180.0;
const HEADER_HEIGHT: f64 = 44.0;
const FOOTER_HEIGHT: f64 = 32.0;
use crate::ui_metrics::{COMPACT_ROW_HEIGHT, EXPANDED_ROW_HEIGHT, ROW_EXPAND_SECS};
const CONFIG_KEY_PINNED_HASHES: &str = "pinned_hashes";
const CONFIG_KEY_GLASS_THEME: &str = "glass_theme";
const CONFIG_KEY_HOVER_ACCORDION: &str = "hover_accordion";
const CONFIG_KEY_LAN_SYNC_ENABLED: &str = "lan_sync_enabled";
const CONFIG_KEY_DEVICE_NAME: &str = "device_name";
const HISTORY_RETENTION_OPTIONS: [usize; 4] = [100, 250, 500, 1000];

#[link(name = "System", kind = "framework")]
extern "C" {
    static _dispatch_main_q: c_void;
    fn dispatch_async_f(
        queue: *const c_void,
        context: *mut c_void,
        work: extern "C" fn(*mut c_void),
    );
}

#[derive(Default)]
pub struct MacOsWakeHub {
    controller_ptr: AtomicUsize,
}

impl MacOsWakeHub {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn set_controller(&self, ptr: usize) {
        self.controller_ptr.store(ptr, Ordering::Release);
    }

    pub fn wake_visibility(&self) {
        let ptr = self.controller_ptr.load(Ordering::Acquire);
        if ptr != 0 {
            extern "C" fn on_main(ctx: *mut c_void) {
                if ctx.is_null() {
                    return;
                }
                let ctrl = unsafe { &*(ctx as *const BlipAppKitController) };
                ctrl.sync_visibility_from_state();
            }
            unsafe {
                dispatch_async_f(&raw const _dispatch_main_q, ptr as *mut c_void, on_main);
            }
        }
    }

    pub fn wake_reload(&self) {
        let ptr = self.controller_ptr.load(Ordering::Acquire);
        if ptr != 0 {
            extern "C" fn on_main(ctx: *mut c_void) {
                if ctx.is_null() {
                    return;
                }
                let ctrl = unsafe { &*(ctx as *const BlipAppKitController) };
                ctrl.reload_from_store();
            }
            unsafe {
                dispatch_async_f(&raw const _dispatch_main_q, ptr as *mut c_void, on_main);
            }
        }
    }
}

pub struct MacOsWakeSink {
    hub: Arc<MacOsWakeHub>,
}

impl MacOsWakeSink {
    pub fn new(hub: Arc<MacOsWakeHub>) -> Self {
        Self { hub }
    }
}

impl UiCommandSink for MacOsWakeSink {
    fn set_panel_visible(&self, _visible: bool) {
        self.hub.wake_visibility();
    }
}

struct ArboardClipboardWriter;

impl ClipboardWriter for ArboardClipboardWriter {
    fn write_text(&self, text: &str) -> Result<(), String> {
        let mut clipboard =
            arboard::Clipboard::new().map_err(|e| format!("arboard init failed: {e}"))?;
        clipboard
            .set_text(text.to_owned())
            .map_err(|e| format!("arboard set_text failed: {e}"))
    }
}

type AutoLaunchSetter = Box<dyn Fn(bool) -> Result<(), String>>;

struct MacOsUiState {
    store: ClipboardStore,
    config: AppConfig,
    picker: PickerState,
    pinned_hashes: HashSet<String>,
    glass_theme: String,
    hover_accordion: bool,
    lan_sync_enabled: bool,
    device_name: String,
    active_settings_tab: usize,
    clear_confirm_until: Option<Instant>,
    suppression: Arc<SuppressionRegistry>,
    visibility: Arc<VisibilityState>,
    platform: Arc<MacOsPlatformWindow>,
    sync_handle: Option<SyncHandle>,
    auto_launch_setter: Option<AutoLaunchSetter>,
    hotkey_rebinder: Option<Box<dyn HotkeyRebinder>>,
    recording_shortcut: bool,
    query: String,
    hovered_row: Option<usize>,
    panel_visible: bool,
    show_preferences: bool,
    picker_size: (f64, f64),
    paste_in_flight: Arc<AtomicBool>,
    // Main header & list views
    brand_icon_ptr: usize,
    brand_label_ptr: usize,
    brand_sep_ptr: usize,
    search_icon_ptr: usize,
    search_field_ptr: usize,
    clear_btn_ptr: usize,
    gear_btn_ptr: usize,
    table_view_ptr: usize,
    scroll_view_ptr: usize,
    status_label_ptr: usize,
    empty_label_ptr: usize,
    footer_sep_ptr: usize,
    pair_btn_ptr: usize,
    thumb_cache: Vec<(i64, Retained<NSImage>)>,
    // Tabbed Settings refs
    settings: SettingsRefs,
    paired_peer_ids: Vec<String>,
    controller_ptr: usize,
}

const MAX_THUMB_CACHE: usize = 20;

impl MacOsUiState {
    fn get_or_load_thumb(&mut self, entry_id: i64) -> Option<Retained<NSImage>> {
        if let Some(pos) = self.thumb_cache.iter().position(|(id, _)| *id == entry_id) {
            let item = self.thumb_cache.remove(pos);
            let cloned = item.1.clone();
            self.thumb_cache.push(item);
            return Some(cloned);
        }
        let thumb_bytes = self.store.get_image_thumb(entry_id).ok().flatten()?;
        let ns_data = objc2_foundation::NSData::with_bytes(&thumb_bytes);
        let img: Option<Retained<NSImage>> =
            unsafe { msg_send_id![NSImage::alloc(), initWithData: &*ns_data] };
        let img = img?;
        if self.thumb_cache.len() >= MAX_THUMB_CACHE {
            self.thumb_cache.remove(0);
        }
        self.thumb_cache.push((entry_id, img.clone()));
        Some(img)
    }

    fn active_panel_size(&self) -> (f64, f64) {
        if self.show_preferences {
            (
                self.picker_size.0.max(SETTINGS_PANEL_WIDTH),
                self.picker_size.1.max(SETTINGS_PANEL_HEIGHT),
            )
        } else if self.picker.filtered_len() == 0 && self.query.is_empty() {
            (self.picker_size.0.max(MIN_PANEL_WIDTH), EMPTY_PANEL_HEIGHT)
        } else {
            (
                self.picker_size.0.max(MIN_PANEL_WIDTH),
                self.picker_size.1.max(MIN_PANEL_HEIGHT),
            )
        }
    }

    fn apply_panel_min_size(&self) {
        if let Some(panel) = self.platform.panel() {
            let min_h = if !self.show_preferences
                && self.picker.filtered_len() == 0
                && self.query.is_empty()
            {
                EMPTY_PANEL_HEIGHT
            } else {
                MIN_PANEL_HEIGHT
            };
            panel.setMinSize(NSSize::new(MIN_PANEL_WIDTH, min_h));
        }
    }

    fn toggle_pin_hash(&mut self, hash: &str) -> bool {
        let now_pinned = if self.pinned_hashes.remove(hash) {
            false
        } else {
            self.pinned_hashes.insert(hash.to_owned());
            true
        };
        let encoded: Vec<&str> = self.pinned_hashes.iter().map(String::as_str).collect();
        let _ = self
            .store
            .set_config(CONFIG_KEY_PINNED_HASHES, &encoded.join("\n"));
        now_pinned
    }

    fn sync_prefs_controls(&mut self, mtm: MainThreadMarker) {
        set_tab_bar_selection(&self.settings.tab_btn_ptrs, self.active_settings_tab);
        for (idx, &ptr) in self.settings.tab_views.iter().enumerate() {
            if ptr != 0 {
                let v = unsafe { &*(ptr as *const NSView) };
                v.setHidden(idx != self.active_settings_tab);
            }
        }
        if self.settings.launch_switch_ptr != 0 {
            let sw = unsafe { &*(self.settings.launch_switch_ptr as *const NSSwitch) };
            unsafe { sw.setState(if self.config.launch_at_login { 1 } else { 0 }) };
        }
        if self.settings.paste_auto_switch_ptr != 0 {
            let sw = unsafe { &*(self.settings.paste_auto_switch_ptr as *const NSSwitch) };
            unsafe {
                sw.setState(if self.config.paste_automatically {
                    1
                } else {
                    0
                })
            };
        }
        if self.settings.limit_popup_ptr != 0 {
            let pop = unsafe { &*(self.settings.limit_popup_ptr as *const NSPopUpButton) };
            let idx = HISTORY_RETENTION_OPTIONS
                .iter()
                .position(|&l| l >= self.config.history_limit)
                .unwrap_or(1);
            unsafe { pop.selectItemAtIndex(idx as isize) };
        }
        if self.settings.theme_popup_ptr != 0 {
            let pop = unsafe { &*(self.settings.theme_popup_ptr as *const NSPopUpButton) };
            let idx = match self.glass_theme.as_str() {
                "dark_hud" => 1,
                "light_popover" => 2,
                _ => 0,
            };
            unsafe { pop.selectItemAtIndex(idx) };
        }
        if self.settings.accordion_switch_ptr != 0 {
            let sw = unsafe { &*(self.settings.accordion_switch_ptr as *const NSSwitch) };
            unsafe { sw.setState(if self.hover_accordion { 1 } else { 0 }) };
        }
        if self.settings.lan_sync_switch_ptr != 0 {
            let sw = unsafe { &*(self.settings.lan_sync_switch_ptr as *const NSSwitch) };
            unsafe { sw.setState(if self.lan_sync_enabled { 1 } else { 0 }) };
        }
        if self.settings.lan_status_pill_ptr != 0 {
            let lbl = unsafe { &*(self.settings.lan_status_pill_ptr as *const NSTextField) };
            let txt = if self.lan_sync_enabled {
                "Active"
            } else {
                "Off"
            };
            unsafe { lbl.setStringValue(&NSString::from_str(txt)) };
        }
        if self.settings.device_name_field_ptr != 0 {
            let tf = unsafe { &*(self.settings.device_name_field_ptr as *const NSTextField) };
            unsafe { tf.setStringValue(&NSString::from_str(&self.device_name)) };
        }
        if self.settings.storage_summary_lbl_ptr != 0 {
            let lbl = unsafe { &*(self.settings.storage_summary_lbl_ptr as *const NSTextField) };
            let total = self.store.count().unwrap_or(self.picker.filtered_len());
            let pinned = self.pinned_hashes.len();
            let db_kb = default_db_path()
                .ok()
                .and_then(|p| std::fs::metadata(p).ok())
                .map(|m| (m.len() / 1024).max(1))
                .unwrap_or(0);
            let txt = format!("{total} items · {pinned} pinned · {db_kb} KB");
            unsafe { lbl.setStringValue(&NSString::from_str(&txt)) };
        }
        if self.settings.access_status_lbl_ptr != 0 {
            let granted = is_accessibility_trusted();
            let lbl = unsafe { &*(self.settings.access_status_lbl_ptr as *const NSTextField) };
            unsafe {
                lbl.setStringValue(&NSString::from_str(if granted {
                    "Granted"
                } else {
                    "Required"
                }));
            }
            if self.settings.access_open_btn_ptr != 0 {
                let btn = unsafe { &*(self.settings.access_open_btn_ptr as *const NSButton) };
                btn.setHidden(granted);
            }
        }
        if self.settings.clear_all_btn_ptr != 0 {
            let btn = unsafe { &*(self.settings.clear_all_btn_ptr as *const NSButton) };
            let confirming = self.clear_confirm_until.is_some_and(|t| Instant::now() < t);
            unsafe {
                btn.setTitle(&NSString::from_str(if confirming {
                    "Confirm Clear All"
                } else {
                    "Clear All History"
                }));
            }
        }
        self.rebuild_peers_list(mtm);
    }

    fn rebuild_peers_list(&mut self, mtm: MainThreadMarker) {
        if self.settings.peers_stack_ptr == 0 || self.controller_ptr == 0 {
            return;
        }
        let stack = unsafe { &*(self.settings.peers_stack_ptr as *const NSStackView) };
        let arranged = unsafe { stack.arrangedSubviews() };
        let count = arranged.len();
        for i in (1..count).rev() {
            let view = unsafe { arranged.objectAtIndex(i) };
            unsafe {
                stack.removeArrangedSubview(&view);
                view.removeFromSuperview();
            }
        }

        let peers = self.store.list_trusted_peers().unwrap_or_default();
        self.paired_peer_ids = peers.iter().map(|p| p.peer_id.clone()).collect();
        let sec_col = unsafe { NSColor::secondaryLabelColor() };
        let lbl_col = unsafe { NSColor::labelColor() };
        let ctrl = unsafe { &*(self.controller_ptr as *const BlipAppKitController) };

        if peers.is_empty() {
            let empty_lbl = make_label_ctrl(mtm, "No paired peers yet", 11.5, &sec_col);
            unsafe { stack.addArrangedSubview(&empty_lbl) };
            return;
        }

        let online_ids: HashSet<String> = self
            .sync_handle
            .as_ref()
            .map(|s| {
                s.discovered_peers()
                    .into_iter()
                    .map(|p| p.peer_id)
                    .collect()
            })
            .unwrap_or_default();

        for (idx, peer) in peers.iter().enumerate() {
            let row = make_hstack(mtm, 8.0);
            let dot = if online_ids.contains(&peer.peer_id) {
                "●"
            } else {
                "○"
            };
            let name = if peer.display_name.is_empty() {
                peer.peer_id.as_str()
            } else {
                peer.display_name.as_str()
            };
            let lbl = make_label_ctrl(mtm, &format!("{dot} {name}"), 12.0, &lbl_col);
            let rm_btn = make_push_button(mtm, "Remove", ctrl, sel!(removePeerClicked:));
            unsafe {
                rm_btn.setTag(idx as isize);
                row.addArrangedSubview(&lbl);
                row.addArrangedSubview(&rm_btn);
                stack.addArrangedSubview(&row);
            }
        }
    }

    fn sync_view_mode_visibility_ui(state: &Rc<RefCell<MacOsUiState>>, mtm: MainThreadMarker) {
        let (in_prefs, empty, ptrs) = {
            let st = state.borrow();
            (
                st.show_preferences,
                st.picker.filtered_len() == 0,
                [
                    (st.brand_icon_ptr, true),
                    (st.brand_label_ptr, true),
                    (st.brand_sep_ptr, true),
                    (st.search_icon_ptr, true),
                    (st.search_field_ptr, true),
                    (st.clear_btn_ptr, true),
                    (st.gear_btn_ptr, true),
                    (st.settings.header_back_btn_ptr, false),
                    (st.settings.prefs_title_ptr, false),
                    (st.settings.tab_bar_ptr, false),
                    (st.settings.tab_sep_ptr, false),
                    (st.scroll_view_ptr, true),
                    (st.empty_label_ptr, true),
                    (st.footer_sep_ptr, true),
                    (st.status_label_ptr, true),
                    (st.pair_btn_ptr, true),
                    (st.settings.prefs_scroll_ptr, false),
                ],
            )
        };
        let set_hidden = |ptr: usize, hidden: bool| {
            if ptr != 0 {
                let v = unsafe { &*(ptr as *const NSView) };
                v.setHidden(hidden);
            }
        };
        set_hidden(ptrs[0].0, in_prefs);
        set_hidden(ptrs[1].0, in_prefs);
        set_hidden(ptrs[2].0, in_prefs);
        set_hidden(ptrs[3].0, in_prefs);
        set_hidden(ptrs[4].0, in_prefs);
        set_hidden(ptrs[5].0, in_prefs);
        set_hidden(ptrs[6].0, in_prefs);
        set_hidden(ptrs[7].0, !in_prefs);
        set_hidden(ptrs[8].0, !in_prefs);
        set_hidden(ptrs[9].0, !in_prefs);
        set_hidden(ptrs[10].0, !in_prefs);
        set_hidden(ptrs[11].0, in_prefs || empty);
        set_hidden(ptrs[12].0, in_prefs || !empty);
        set_hidden(ptrs[13].0, in_prefs);
        set_hidden(ptrs[14].0, in_prefs);
        set_hidden(ptrs[15].0, in_prefs);
        set_hidden(ptrs[16].0, !in_prefs);
        if in_prefs {
            state.borrow_mut().sync_prefs_controls(mtm);
        }
    }

    fn reload_table_ui(state: &Rc<RefCell<MacOsUiState>>) {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let (tv_ptr, status_ptr, count, selected_idx, status_text) = {
            let st = state.borrow();
            st.apply_panel_min_size();
            let count = st.picker.filtered_len();
            let selected_idx = st.picker.selected_index();
            let status_text = if !st.lan_sync_enabled {
                "○ Sync Off".to_owned()
            } else {
                match st.sync_handle.as_ref().map(|s| s.discovered_peers().len()) {
                    Some(n) if n > 0 => {
                        format!("● {n} Peer{} Nearby", if n == 1 { "" } else { "s" })
                    }
                    _ => "○ Local Only".to_owned(),
                }
            };
            (
                st.table_view_ptr,
                st.status_label_ptr,
                count,
                selected_idx,
                status_text,
            )
        };
        MacOsUiState::sync_view_mode_visibility_ui(state, mtm);

        if status_ptr != 0 {
            let status_lbl = unsafe { &*(status_ptr as *const NSTextField) };
            unsafe { status_lbl.setStringValue(&NSString::from_str(&status_text)) };
        }
        if tv_ptr == 0 {
            return;
        }
        let tv = unsafe { &*(tv_ptr as *const NSTableView) };
        unsafe { tv.reloadData() };
        if count > 0 {
            let idx = selected_idx.min(count - 1);
            unsafe {
                let index_set = NSIndexSet::indexSetWithIndex(idx);
                tv.selectRowIndexes_byExtendingSelection(&index_set, false);
                tv.scrollRowToVisible(idx as isize);
            }
        }
    }
}

struct RowViewIvars {
    row_index: Cell<usize>,
    controller_ptr: Cell<usize>,
    tracking_ptr: Cell<usize>,
    actions_ptr: Cell<usize>,
}

declare_class!(
    struct BlipRowView;

    unsafe impl ClassType for BlipRowView {
        #[inherits(NSView)]
        type Super = NSTableCellView;
        type Mutability = mutability::MainThreadOnly;
        const NAME: &'static str = "BlipRowView";
    }

    impl DeclaredClass for BlipRowView {
        type Ivars = RowViewIvars;
    }

    unsafe impl BlipRowView {
        #[method(mouseDownCanMoveWindow)]
        fn mouse_down_can_move_window(&self) -> Bool {
            Bool::NO
        }

        #[method(acceptsFirstMouse:)]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> Bool {
            Bool::YES
        }

        #[method(hitTest:)]
        fn hit_test(&self, point: NSPoint) -> *mut NSView {
            let hit: *mut NSView = unsafe { msg_send![super(self), hitTest: point] };
            if hit.is_null() {
                return core::ptr::null_mut();
            }
            let act_ptr = self.ivars().actions_ptr.get();
            if act_ptr != 0 {
                let act_view = unsafe { &*(act_ptr as *const NSView) };
                let hit_ref = unsafe { &*hit };
                let in_actions: Bool = unsafe { msg_send![hit_ref, isDescendantOf: act_view] };
                if in_actions.as_bool() {
                    return hit;
                }
            }
            (self as *const Self as *mut Self).cast::<NSView>()
        }

        #[method(mouseDown:)]
        fn mouse_down(&self, _event: &NSEvent) {
            // Swallow mouseDown on the row so AppKit window-drag cannot hijack row clicks.
        }

        #[method(mouseUp:)]
        fn mouse_up(&self, event: &NSEvent) {
            let win_pt = unsafe { event.locationInWindow() };
            let local_pt = self.convertPoint_fromView(win_pt, None);
            let bounds = self.bounds();
            let inside = local_pt.x >= bounds.origin.x
                && local_pt.x <= bounds.origin.x + bounds.size.width
                && local_pt.y >= bounds.origin.y
                && local_pt.y <= bounds.origin.y + bounds.size.height;
            if !inside {
                return;
            }
            let ptr = self.ivars().controller_ptr.get();
            if ptr != 0 {
                let ctrl = unsafe { &*(ptr as *const BlipAppKitController) };
                ctrl.activate_row(self.ivars().row_index.get());
            }
        }

        #[method(updateTrackingAreas)]
        fn update_tracking_areas(&self) {
            unsafe {
                let _: () = msg_send![super(self), updateTrackingAreas];
            }
            let prev = self.ivars().tracking_ptr.get();
            if prev != 0 {
                let old_area = unsafe { &*(prev as *const NSTrackingArea) };
                unsafe { self.removeTrackingArea(old_area) };
                let _ = unsafe { Retained::from_raw(prev as *mut NSTrackingArea) };
                self.ivars().tracking_ptr.set(0);
            }
            let bounds = self.bounds();
            let options = NSTrackingAreaOptions::NSTrackingMouseEnteredAndExited
                | NSTrackingAreaOptions::NSTrackingActiveAlways
                | NSTrackingAreaOptions::NSTrackingInVisibleRect;
            let mtm = MainThreadMarker::from(self);
            let area = unsafe {
                NSTrackingArea::initWithRect_options_owner_userInfo(
                    mtm.alloc::<NSTrackingArea>(),
                    bounds,
                    options,
                    Some(self),
                    None,
                )
            };
            unsafe { self.addTrackingArea(&area) };
            self.ivars()
                .tracking_ptr
                .set(Retained::into_raw(area) as usize);
        }

        #[method(mouseEntered:)]
        fn mouse_entered(&self, _event: &NSEvent) {
            let act_ptr = self.ivars().actions_ptr.get();
            if act_ptr != 0 {
                let v = unsafe { &*(act_ptr as *const NSView) };
                v.setHidden(false);
            }
            let ptr = self.ivars().controller_ptr.get();
            if ptr != 0 {
                let ctrl = unsafe { &*(ptr as *const BlipAppKitController) };
                ctrl.set_hovered_row(Some(self.ivars().row_index.get()));
            }
        }

        #[method(mouseExited:)]
        fn mouse_exited(&self, _event: &NSEvent) {
            let act_ptr = self.ivars().actions_ptr.get();
            if act_ptr != 0 {
                let v = unsafe { &*(act_ptr as *const NSView) };
                v.setHidden(true);
            }
            let ptr = self.ivars().controller_ptr.get();
            if ptr != 0 {
                let ctrl = unsafe { &*(ptr as *const BlipAppKitController) };
                ctrl.clear_hovered_row_if(self.ivars().row_index.get());
            }
        }
    }
);

impl BlipRowView {
    fn new(
        mtm: MainThreadMarker,
        frame: NSRect,
        row: usize,
        controller_ptr: usize,
    ) -> Retained<Self> {
        let this = mtm.alloc::<Self>().set_ivars(RowViewIvars {
            row_index: Cell::new(row),
            controller_ptr: Cell::new(controller_ptr),
            tracking_ptr: Cell::new(0),
            actions_ptr: Cell::new(0),
        });
        unsafe { msg_send_id![super(this), initWithFrame: frame] }
    }
}

pub struct ControllerIvars {
    state: Rc<RefCell<MacOsUiState>>,
}

declare_class!(
    pub struct BlipAppKitController;

    unsafe impl ClassType for BlipAppKitController {
        type Super = NSObject;
        type Mutability = mutability::MainThreadOnly;
        const NAME: &'static str = "BlipAppKitController";
    }

    impl DeclaredClass for BlipAppKitController {
        type Ivars = ControllerIvars;
    }

    unsafe impl NSObjectProtocol for BlipAppKitController {}

    unsafe impl BlipAppKitController {
        #[method(windowDidResignKey:)]
        fn window_did_resign_key(&self, _notification: &NSNotification) {
            self.hide_panel(false);
        }

        #[method(windowDidResize:)]
        fn window_did_resize(&self, _notification: &NSNotification) {
            if let Ok(mut st) = self.ivars().state.try_borrow_mut() {
                if let Some(panel) = st.platform.panel() {
                    let size = panel.frame().size;
                    if size.width >= MIN_PANEL_WIDTH && size.height >= MIN_PANEL_HEIGHT {
                        st.picker_size = (size.width, size.height);
                    }
                }
            }
        }

        #[method(controlTextDidChange:)]
        fn control_text_did_change(&self, notification: &NSNotification) {
            let is_search = {
                let st = self.ivars().state.borrow();
                unsafe { notification.object() }
                    .is_some_and(|obj| Retained::as_ptr(&obj) as usize == st.search_field_ptr)
            };
            if is_search {
                self.on_search_changed();
            }
        }

        #[method(controlTextDidEndEditing:)]
        fn control_text_did_end_editing(&self, notification: &NSNotification) {
            let is_dev_name = {
                let Ok(st) = self.ivars().state.try_borrow() else {
                    return;
                };
                unsafe { notification.object() }.is_some_and(|obj| {
                    Retained::as_ptr(&obj) as usize == st.settings.device_name_field_ptr
                })
            };
            if is_dev_name {
                self.save_device_name();
            }
        }

        #[method(control:textView:doCommandBySelector:)]
        fn control_text_view_do_command(
            &self,
            control: &NSObject,
            _text_view: &NSObject,
            command_selector: Sel,
        ) -> Bool {
            let in_prefs = self.ivars().state.borrow().show_preferences;
            if command_selector == sel!(cancelOperation:) {
                if in_prefs {
                    self.set_preferences_open(false);
                } else {
                    self.hide_panel(true);
                }
                return Bool::YES;
            }
            if in_prefs {
                if command_selector == sel!(insertNewline:) {
                    let ctrl_ptr = control as *const NSObject as usize;
                    let (is_dev, is_join) = {
                        let st = self.ivars().state.borrow();
                        (
                            ctrl_ptr == st.settings.device_name_field_ptr,
                            ctrl_ptr == st.settings.join_code_field_ptr,
                        )
                    };
                    if is_dev {
                        self.save_device_name();
                        return Bool::YES;
                    }
                    if is_join {
                        self.join_peer_from_input();
                        return Bool::YES;
                    }
                }
                return Bool::NO;
            }
            if command_selector == sel!(moveUp:) {
                self.move_selection(-1);
                return Bool::YES;
            }
            if command_selector == sel!(moveDown:) {
                self.move_selection(1);
                return Bool::YES;
            }
            if command_selector == sel!(insertNewline:) {
                self.activate_selected();
                return Bool::YES;
            }
            Bool::NO
        }

        #[method(numberOfRowsInTableView:)]
        fn number_of_rows(&self, _table_view: &NSTableView) -> NSInteger {
            self.ivars().state.borrow().picker.filtered_len() as NSInteger
        }

        #[method(tableView:heightOfRow:)]
        fn height_of_row(&self, _table_view: &NSTableView, row: NSInteger) -> f64 {
            let st = self.ivars().state.borrow();
            if st.hover_accordion && st.hovered_row == Some(row as usize) {
                EXPANDED_ROW_HEIGHT
            } else {
                COMPACT_ROW_HEIGHT
            }
        }

        #[method_id(tableView:viewForTableColumn:row:)]
        fn view_for_table_column(
            &self,
            table_view: &NSTableView,
            _table_column: Option<&NSTableColumn>,
            row: NSInteger,
        ) -> Option<Retained<NSView>> {
            self.build_row_view(table_view, row as usize)
        }

        #[method(tableViewSelectionDidChange:)]
        fn table_selection_did_change(&self, _notification: &NSNotification) {
            let mut st = self.ivars().state.borrow_mut();
            if st.table_view_ptr != 0 {
                let tv = unsafe { &*(st.table_view_ptr as *const NSTableView) };
                let row = unsafe { tv.selectedRow() };
                if row >= 0 {
                    st.picker.set_selected(row as usize);
                }
            }
        }

        #[method(tableRowClicked:)]
        fn table_row_clicked(&self, _sender: Option<&AnyObject>) {
            let clicked_row = {
                let st = self.ivars().state.borrow();
                if st.table_view_ptr == 0 {
                    -1
                } else {
                    let tv = unsafe { &*(st.table_view_ptr as *const NSTableView) };
                    unsafe { tv.clickedRow() }
                }
            };
            if clicked_row >= 0 {
                self.ivars()
                    .state
                    .borrow_mut()
                    .picker
                    .set_selected(clicked_row as usize);
                self.activate_selected();
            }
        }

        #[method(rowPinClicked:)]
        fn row_pin_clicked(&self, sender: Option<&AnyObject>) {
            let Some(btn_obj) = sender else {
                return;
            };
            let btn = unsafe { &*(btn_obj as *const AnyObject as *const NSButton) };
            let row = unsafe { btn.tag() } as usize;
            let changed = {
                let mut st = self.ivars().state.borrow_mut();
                let hash_opt = st
                    .picker
                    .filtered_entries()
                    .nth(row)
                    .map(|(_, e)| e.content_hash.clone());
                if let Some(hash) = hash_opt {
                    st.toggle_pin_hash(&hash);
                    true
                } else {
                    false
                }
            };
            if changed {
                MacOsUiState::reload_table_ui(&self.ivars().state);
            }
        }

        #[method(rowDeleteClicked:)]
        fn row_delete_clicked(&self, sender: Option<&AnyObject>) {
            let Some(btn_obj) = sender else {
                return;
            };
            let btn = unsafe { &*(btn_obj as *const AnyObject as *const NSButton) };
            let row = unsafe { btn.tag() } as usize;
            self.delete_row_at(row);
        }

        #[method(clearHistoryClicked:)]
        fn clear_history_clicked(&self, _sender: Option<&AnyObject>) {
            let resize_target = {
                let mut st = self.ivars().state.borrow_mut();
                if st.store.clear_all().is_ok() {
                    st.picker.clear();
                    let _ = clear_os_clipboard();
                    st.hovered_row = None;
                    Some((Arc::clone(&st.platform), st.active_panel_size()))
                } else {
                    None
                }
            };
            if let Some((platform, (w, h))) = resize_target {
                MacOsUiState::reload_table_ui(&self.ivars().state);
                platform.reclamp_to_screen(w as f32, h as f32);
            }
        }

        #[method(togglePreferencesClicked:)]
        fn toggle_preferences_clicked(&self, _sender: Option<&AnyObject>) {
            let currently_open = self.ivars().state.borrow().show_preferences;
            self.set_preferences_open(!currently_open);
        }

        #[method(settingsTabButtonClicked:)]
        fn settings_tab_button_clicked(&self, sender: Option<&AnyObject>) {
            let Some(obj) = sender else { return };
            let btn = unsafe { &*(obj as *const AnyObject as *const NSButton) };
            let idx = (unsafe { btn.tag() }).clamp(0, 3) as usize;
            let mtm = MainThreadMarker::from(self);
            let mut st = self.ivars().state.borrow_mut();
            st.active_settings_tab = idx;
            st.clear_confirm_until = None;
            st.sync_prefs_controls(mtm);
        }

        #[method(pairDeviceClicked:)]
        fn pair_device_clicked(&self, _sender: Option<&AnyObject>) {
            let nearby_peer = {
                let st = self.ivars().state.borrow();
                st.sync_handle
                    .as_ref()
                    .and_then(|s| s.discovered_peers().into_iter().next())
            };
            if let Some(peer) = nearby_peer {
                let st = self.ivars().state.borrow();
                if let Some(ref sync) = st.sync_handle {
                    let _ = sync.start_pair_with_target(peer.peer_id, "000000".to_owned());
                }
                if st.status_label_ptr != 0 {
                    let lbl = unsafe { &*(st.status_label_ptr as *const NSTextField) };
                    unsafe { lbl.setStringValue(ns_string!("● Pairing…")) };
                }
                return;
            }
            {
                let mut st = self.ivars().state.borrow_mut();
                st.active_settings_tab = 2;
            }
            self.set_preferences_open(true);
            self.open_pairing_pin();
        }

        #[method(toggleLaunchAtLogin:)]
        fn toggle_launch_at_login(&self, sender: Option<&AnyObject>) {
            let Some(obj) = sender else { return };
            let sw = unsafe { &*(obj as *const AnyObject as *const NSSwitch) };
            let enabled = unsafe { sw.state() } != 0;
            let mut st = self.ivars().state.borrow_mut();
            st.config.launch_at_login = enabled;
            let _ = st.store.save_bool_config("launch_at_login", enabled);
            if let Some(ref setter) = st.auto_launch_setter {
                let _ = setter(enabled);
            }
        }

        #[method(togglePasteAuto:)]
        fn toggle_paste_auto(&self, sender: Option<&AnyObject>) {
            let Some(obj) = sender else { return };
            let sw = unsafe { &*(obj as *const AnyObject as *const NSSwitch) };
            let enabled = unsafe { sw.state() } != 0;
            let mut st = self.ivars().state.borrow_mut();
            st.config.paste_automatically = enabled;
            let _ = st.store.save_bool_config("paste_automatically", enabled);
        }

        #[method(changeHistoryLimitPopup:)]
        fn change_history_limit_popup(&self, sender: Option<&AnyObject>) {
            let Some(obj) = sender else { return };
            let pop = unsafe { &*(obj as *const AnyObject as *const NSPopUpButton) };
            let idx = (unsafe { pop.indexOfSelectedItem() }).clamp(0, 3) as usize;
            let limit = HISTORY_RETENTION_OPTIONS[idx];
            {
                let mut st = self.ivars().state.borrow_mut();
                st.config.history_limit = limit;
                if st.store.save_history_limit(limit).is_ok() {
                    st.picker.set_history_limit(limit);
                    let q = st.query.clone();
                    let MacOsUiState { picker, store, .. } = &mut *st;
                    let _ = picker.load_from_store(store, &q);
                }
            }
            MacOsUiState::reload_table_ui(&self.ivars().state);
        }

        #[method(changeGlassTheme:)]
        fn change_glass_theme(&self, sender: Option<&AnyObject>) {
            let Some(obj) = sender else { return };
            let pop = unsafe { &*(obj as *const AnyObject as *const NSPopUpButton) };
            let idx = unsafe { pop.indexOfSelectedItem() };
            let theme = match idx {
                1 => "dark_hud",
                2 => "light_popover",
                _ => "system",
            };
            let mut st = self.ivars().state.borrow_mut();
            st.glass_theme = theme.to_owned();
            let _ = st.store.set_config(CONFIG_KEY_GLASS_THEME, theme);
            st.platform.apply_glass_theme(theme);
        }

        #[method(toggleHoverAccordion:)]
        fn toggle_hover_accordion(&self, sender: Option<&AnyObject>) {
            let Some(obj) = sender else { return };
            let sw = unsafe { &*(obj as *const AnyObject as *const NSSwitch) };
            let enabled = unsafe { sw.state() } != 0;
            {
                let mut st = self.ivars().state.borrow_mut();
                st.hover_accordion = enabled;
                st.hovered_row = None;
                let _ = st.store.save_bool_config(CONFIG_KEY_HOVER_ACCORDION, enabled);
            }
            MacOsUiState::reload_table_ui(&self.ivars().state);
        }

        #[method(resetPanelSizeClicked:)]
        fn reset_panel_size_clicked(&self, _sender: Option<&AnyObject>) {
            let mut st = self.ivars().state.borrow_mut();
            st.picker_size = (DEFAULT_PANEL_WIDTH, DEFAULT_PANEL_HEIGHT);
        }

        #[method(toggleLanSync:)]
        fn toggle_lan_sync(&self, sender: Option<&AnyObject>) {
            let Some(obj) = sender else { return };
            let sw = unsafe { &*(obj as *const AnyObject as *const NSSwitch) };
            let enabled = unsafe { sw.state() } != 0;
            let mtm = MainThreadMarker::from(self);
            {
                let mut st = self.ivars().state.borrow_mut();
                st.lan_sync_enabled = enabled;
                let _ = st.store.save_bool_config(CONFIG_KEY_LAN_SYNC_ENABLED, enabled);
                st.sync_prefs_controls(mtm);
            }
        }

        #[method(generatePairPinClicked:)]
        fn generate_pair_pin_clicked(&self, _sender: Option<&AnyObject>) {
            self.open_pairing_pin();
        }

        #[method(connectPairClicked:)]
        fn connect_pair_clicked(&self, _sender: Option<&AnyObject>) {
            self.join_peer_from_input();
        }

        #[method(removePeerClicked:)]
        fn remove_peer_clicked(&self, sender: Option<&AnyObject>) {
            let Some(obj) = sender else { return };
            let btn = unsafe { &*(obj as *const AnyObject as *const NSButton) };
            let idx = unsafe { btn.tag() } as usize;
            let mtm = MainThreadMarker::from(self);
            let mut st = self.ivars().state.borrow_mut();
            if let Some(peer_id) = st.paired_peer_ids.get(idx).cloned() {
                let _ = st.store.remove_trusted_peer(&peer_id);
                st.sync_prefs_controls(mtm);
            }
        }

        #[method(openAccessibilityClicked:)]
        fn open_accessibility_clicked(&self, _sender: Option<&AnyObject>) {
            let _ = std::process::Command::new("open")
                .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility")
                .spawn();
        }

        #[method(clearUnpinnedClicked:)]
        fn clear_unpinned_clicked(&self, _sender: Option<&AnyObject>) {
            let mtm = MainThreadMarker::from(self);
            {
                let mut st = self.ivars().state.borrow_mut();
                let entries = st.store.list_recent(2000).unwrap_or_default();
                for entry in entries {
                    if !st.pinned_hashes.contains(&entry.content_hash) {
                        let _ = st.store.delete_by_id(entry.id);
                    }
                }
                let q = st.query.clone();
                let MacOsUiState { picker, store, .. } = &mut *st;
                let _ = picker.load_from_store(store, &q);
                st.sync_prefs_controls(mtm);
            }
            MacOsUiState::reload_table_ui(&self.ivars().state);
        }

        #[method(clearAllConfirmClicked:)]
        fn clear_all_confirm_clicked(&self, _sender: Option<&AnyObject>) {
            let mtm = MainThreadMarker::from(self);
            let cleared = {
                let mut st = self.ivars().state.borrow_mut();
                let is_confirming = st
                    .clear_confirm_until
                    .is_some_and(|t| Instant::now() < t);
                if is_confirming {
                    st.clear_confirm_until = None;
                    if st.store.clear_all().is_ok() {
                        st.picker.clear();
                        st.pinned_hashes.clear();
                        let _ = st.store.set_config(CONFIG_KEY_PINNED_HASHES, "");
                        let _ = clear_os_clipboard();
                    }
                    st.sync_prefs_controls(mtm);
                    true
                } else {
                    st.clear_confirm_until =
                        Some(Instant::now() + std::time::Duration::from_secs(3));
                    st.sync_prefs_controls(mtm);
                    false
                }
            };
            if cleared {
                MacOsUiState::reload_table_ui(&self.ivars().state);
            }
        }

        #[method(quitAppClicked:)]
        fn quit_app_clicked(&self, _sender: Option<&AnyObject>) {
            let mtm = MainThreadMarker::from(self);
            let app = NSApplication::sharedApplication(mtm);
            unsafe { app.terminate(None) };
        }

        #[method(shortcutPillClicked:)]
        fn shortcut_pill_clicked(&self, _sender: Option<&AnyObject>) {
            let recording = self.ivars().state.borrow().recording_shortcut;
            if recording {
                self.cancel_shortcut_recording();
                return;
            }
            self.ivars().state.borrow_mut().recording_shortcut = true;
            self.set_shortcut_pill_title("Press shortcut...");
            let platform = Arc::clone(&self.ivars().state.borrow().platform);
            if let Some(panel) = platform.panel() {
                let _ = panel.makeFirstResponder(None);
            }
        }

        #[method(shortcutResetClicked:)]
        fn shortcut_reset_clicked(&self, _sender: Option<&AnyObject>) {
            self.ivars().state.borrow_mut().recording_shortcut = false;
            match self.apply_shortcut(default_hotkey()) {
                Ok(()) => self.set_shortcut_pill_title(&format_hotkey_display(default_hotkey())),
                Err(_) => self.set_shortcut_pill_title("Unavailable"),
            }
        }

        #[method(blipHandleKeyEquivalent:)]
        fn blip_handle_key_equivalent(&self, event: &NSEvent) -> Bool {
            let flags = unsafe { event.modifierFlags() };
            let key_code = unsafe { event.keyCode() };
            let has_cmd = flags.contains(NSEventModifierFlags::NSEventModifierFlagCommand);
            let has_opt = flags.contains(NSEventModifierFlags::NSEventModifierFlagOption);

            if self.ivars().state.borrow().recording_shortcut {
                self.handle_shortcut_capture(event);
                return Bool::YES;
            }

            if has_cmd && key_code == 43 {
                let open = self.ivars().state.borrow().show_preferences;
                self.set_preferences_open(!open);
                return Bool::YES;
            }

            if self.ivars().state.borrow().show_preferences {
                return Bool::NO;
            }

            if (has_opt || has_cmd) && key_code == 51 {
                let idx = self.ivars().state.borrow().picker.selected_index();
                self.delete_row_at(idx);
                return Bool::YES;
            }

            if !has_cmd {
                return Bool::NO;
            }

            if key_code == 35 {
                let changed = {
                    let mut st = self.ivars().state.borrow_mut();
                    if let Some(hash) = st
                        .picker
                        .selected_entry()
                        .map(|e| e.content_hash.clone())
                    {
                        st.toggle_pin_hash(&hash);
                        true
                    } else {
                        false
                    }
                };
                if changed {
                    MacOsUiState::reload_table_ui(&self.ivars().state);
                }
                return Bool::YES;
            }

            if let Some(chars) = unsafe { event.charactersIgnoringModifiers() } {
                let s = chars.to_string();
                if let Some(ch) = s.chars().next() {
                    if let Some(digit) = ch.to_digit(10) {
                        if (1..=9).contains(&digit) {
                            let idx = (digit - 1) as usize;
                            let has_idx = {
                                let mut st = self.ivars().state.borrow_mut();
                                if idx < st.picker.filtered_len() {
                                    st.picker.set_selected(idx);
                                    true
                                } else {
                                    false
                                }
                            };
                            if has_idx {
                                self.activate_selected();
                                return Bool::YES;
                            }
                        }
                    }
                }
            }
            Bool::NO
        }
    }
);

impl BlipAppKitController {
    fn build_row_view(&self, table_view: &NSTableView, row_idx: usize) -> Option<Retained<NSView>> {
        let mtm = MainThreadMarker::from(self);
        let (
            entry_id,
            _entry_hash,
            entry_content,
            entry_copied_at_ms,
            entry_origin,
            entry_source_device,
            is_image,
            image_width,
            image_height,
            is_expanded,
            is_selected,
            is_pinned,
            controller_ptr,
            thumb_img,
        ) = {
            let mut st = self.ivars().state.borrow_mut();
            let is_expanded = st.hover_accordion && st.hovered_row == Some(row_idx);
            let is_selected = st.picker.selected_index() == row_idx;
            let controller_ptr = st.controller_ptr;
            let (_, entry) = st.picker.filtered_entries().nth(row_idx)?;
            let entry_id = entry.id;
            let entry_hash = entry.content_hash.clone();
            let entry_content = entry.content.clone();
            let entry_copied_at_ms = entry.copied_at_ms;
            let entry_origin = entry.origin.clone();
            let entry_source_device = entry.source_device.clone();
            let is_image = entry.is_image;
            let image_width = entry.image_width;
            let image_height = entry.image_height;
            let is_pinned = st.pinned_hashes.contains(&entry_hash);
            let thumb_img = if is_image {
                st.get_or_load_thumb(entry_id)
            } else {
                None
            };
            (
                entry_id,
                entry_hash,
                entry_content,
                entry_copied_at_ms,
                entry_origin,
                entry_source_device,
                is_image,
                image_width,
                image_height,
                is_expanded,
                is_selected,
                is_pinned,
                controller_ptr,
                thumb_img,
            )
        };
        let _ = entry_id;
        let width = table_view.bounds().size.width.max(280.0);
        let height = if is_expanded {
            EXPANDED_ROW_HEIGHT
        } else {
            COMPACT_ROW_HEIGHT
        };
        let cell = BlipRowView::new(
            mtm,
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(width, height)),
            row_idx,
            controller_ptr,
        );
        unsafe {
            cell.setWantsLayer(true);
            if is_expanded || is_selected {
                let bg = if is_expanded {
                    NSColor::colorWithCalibratedWhite_alpha(1.0, 0.08)
                } else {
                    NSColor::colorWithCalibratedWhite_alpha(1.0, 0.06)
                };
                let layer: Option<Retained<AnyObject>> = msg_send_id![&cell, layer];
                if let Some(layer) = layer {
                    let cg_color: *const c_void = msg_send![&bg, CGColor];
                    let _: () = msg_send![&layer, setBackgroundColor: cg_color];
                    let _: () = msg_send![&layer, setCornerRadius: 6.0_f64];
                }
            }
        }

        let badge = classify_content(&entry_content);
        let mut left_x = 8.0_f64;
        let top_y = height - COMPACT_ROW_HEIGHT;

        if is_image {
            if let Some(ref img) = thumb_img {
                let thumb_view: Retained<NSImageView> = unsafe {
                    msg_send_id![
                        mtm.alloc::<NSImageView>(),
                        initWithFrame: NSRect::new(
                            NSPoint::new(left_x, top_y + 4.0),
                            NSSize::new(20.0, 20.0),
                        )
                    ]
                };
                unsafe {
                    thumb_view.setImage(Some(img));
                    let _: () = msg_send![&thumb_view, setImageScaling: 3_usize];
                    thumb_view.setWantsLayer(true);
                    let t_layer: Option<Retained<AnyObject>> = msg_send_id![&thumb_view, layer];
                    if let Some(layer) = t_layer {
                        let _: () = msg_send![&layer, setCornerRadius: 4.0_f64];
                        let _: () = msg_send![&layer, setMasksToBounds: true];
                    }
                    cell.addSubview(&thumb_view);
                }
            }
            left_x += 26.0;
        } else if let ContentBadge::Color(c) = badge {
            let swatch = unsafe {
                NSView::initWithFrame(
                    mtm.alloc::<NSView>(),
                    NSRect::new(NSPoint::new(left_x, top_y + 9.0), NSSize::new(10.0, 10.0)),
                )
            };
            unsafe {
                swatch.setWantsLayer(true);
                let ns_col = NSColor::colorWithCalibratedRed_green_blue_alpha(
                    f64::from(c.0) / 255.0,
                    f64::from(c.1) / 255.0,
                    f64::from(c.2) / 255.0,
                    f64::from(c.3) / 255.0,
                );
                let layer: Option<Retained<AnyObject>> = msg_send_id![&swatch, layer];
                if let Some(layer) = layer {
                    let cg_color: *const c_void = msg_send![&ns_col, CGColor];
                    let _: () = msg_send![&layer, setBackgroundColor: cg_color];
                    let _: () = msg_send![&layer, setCornerRadius: 3.0_f64];
                }
                cell.addSubview(&swatch);
            }
            left_x += 16.0;
        }

        let mut right_x = width - 8.0;
        if row_idx < 9 {
            let hint = format!("⌘{}", row_idx + 1);
            let hint_w = 28.0;
            right_x -= hint_w;
            let col = unsafe { NSColor::tertiaryLabelColor() };
            let hint_lbl = make_label(
                mtm,
                &hint,
                NSRect::new(
                    NSPoint::new(right_x, top_y + 6.0),
                    NSSize::new(hint_w, 16.0),
                ),
                11.0,
                &col,
            );
            unsafe {
                hint_lbl.setAlignment(NSTextAlignment::Right);
                hint_lbl.setAutoresizingMask(NSAutoresizingMaskOptions::NSViewMinXMargin);
                cell.addSubview(&hint_lbl);
            }
            right_x -= 4.0;
        }

        let actions_w = 38.0;
        let actions_view = unsafe {
            NSView::initWithFrame(
                mtm.alloc::<NSView>(),
                NSRect::new(
                    NSPoint::new(right_x - actions_w, top_y + 4.0),
                    NSSize::new(actions_w, 20.0),
                ),
            )
        };
        actions_view.setHidden(!is_expanded);
        let pin_sym = if is_pinned { "pin.fill" } else { "pin" };
        let pin_btn = make_symbol_button(
            mtm,
            pin_sym,
            "Pin (⌘P)",
            NSRect::new(NSPoint::new(0.0, 1.0), NSSize::new(18.0, 18.0)),
            self,
            sel!(rowPinClicked:),
            row_idx as isize,
        );
        let del_btn = make_symbol_button(
            mtm,
            "trash",
            "Delete (⌥⌫)",
            NSRect::new(NSPoint::new(20.0, 1.0), NSSize::new(18.0, 18.0)),
            self,
            sel!(rowDeleteClicked:),
            row_idx as isize,
        );
        unsafe {
            actions_view.addSubview(&pin_btn);
            actions_view.addSubview(&del_btn);
            actions_view.setAutoresizingMask(NSAutoresizingMaskOptions::NSViewMinXMargin);
            cell.addSubview(&actions_view);
        }
        cell.ivars()
            .actions_ptr
            .set(Retained::as_ptr(&actions_view) as usize);
        if is_expanded {
            right_x -= actions_w + 4.0;
        }

        if is_pinned {
            let pin_w = 14.0;
            right_x -= pin_w;
            let col = unsafe { NSColor::systemYellowColor() };
            let pin_lbl = make_label(
                mtm,
                "★",
                NSRect::new(NSPoint::new(right_x, top_y + 6.0), NSSize::new(pin_w, 16.0)),
                11.0,
                &col,
            );
            unsafe {
                pin_lbl.setAlignment(NSTextAlignment::Center);
                pin_lbl.setAutoresizingMask(NSAutoresizingMaskOptions::NSViewMinXMargin);
                cell.addSubview(&pin_lbl);
            }
            right_x -= 4.0;
        }

        if !is_image && !matches!(badge, ContentBadge::Plain | ContentBadge::Color(_)) {
            let tag_str = badge.label();
            let tag_w = (tag_str.chars().count() as f64 * 6.0 + 8.0).min(62.0);
            right_x -= tag_w;
            let col = unsafe { NSColor::tertiaryLabelColor() };
            let tag_lbl = make_label(
                mtm,
                tag_str,
                NSRect::new(NSPoint::new(right_x, top_y + 6.0), NSSize::new(tag_w, 15.0)),
                9.5,
                &col,
            );
            unsafe {
                tag_lbl.setAlignment(NSTextAlignment::Right);
                tag_lbl.setAutoresizingMask(NSAutoresizingMaskOptions::NSViewMinXMargin);
                cell.addSubview(&tag_lbl);
            }
            right_x -= 4.0;
        }

        let dev_badge = entry_source_device
            .as_deref()
            .filter(|s| !s.is_empty())
            .or_else(|| (entry_origin == EntryOrigin::Remote.as_str()).then_some("LAN"));
        if let Some(dev) = dev_badge {
            let pill_w = (dev.chars().count() as f64 * 6.5 + 10.0).min(68.0);
            right_x -= pill_w;
            let col = unsafe { NSColor::secondaryLabelColor() };
            let dev_lbl = make_label(
                mtm,
                dev,
                NSRect::new(
                    NSPoint::new(right_x, top_y + 6.0),
                    NSSize::new(pill_w, 16.0),
                ),
                10.0,
                &col,
            );
            unsafe {
                dev_lbl.setAlignment(NSTextAlignment::Center);
                dev_lbl.setAutoresizingMask(NSAutoresizingMaskOptions::NSViewMinXMargin);
                cell.addSubview(&dev_lbl);
            }
            right_x -= 4.0;
        }

        let preview_owned;
        let preview: &str = if is_image {
            preview_owned = format!("Image · {image_width}×{image_height} PNG");
            &preview_owned
        } else {
            preview_owned = single_line_preview(&entry_content, 64).into_owned();
            &preview_owned
        };
        let preview_w = (right_x - left_x).max(40.0);
        let lbl_col = unsafe { NSColor::labelColor() };
        let preview_lbl = make_label(
            mtm,
            preview,
            NSRect::new(
                NSPoint::new(left_x, top_y + 5.0),
                NSSize::new(preview_w, 18.0),
            ),
            13.0,
            &lbl_col,
        );
        unsafe {
            if let Some(cell_obj) = preview_lbl.cell() {
                let _: () = msg_send![&cell_obj, setLineBreakMode: 4_usize];
            }
            preview_lbl.setAutoresizingMask(NSAutoresizingMaskOptions::NSViewWidthSizable);
            cell.addSubview(&preview_lbl);
        }

        if is_expanded {
            let sec_col = unsafe { NSColor::secondaryLabelColor() };
            let ter_col = unsafe { NSColor::tertiaryLabelColor() };
            let meta_label = if is_image {
                format!("Image · {image_width}×{image_height}")
            } else {
                badge.label().to_owned()
            };
            let badge_lbl = make_label(
                mtm,
                &meta_label,
                NSRect::new(NSPoint::new(8.0, top_y - 20.0), NSSize::new(140.0, 15.0)),
                10.0,
                &sec_col,
            );
            let age = format_relative_age(now_epoch_ms(), entry_copied_at_ms);
            let age_lbl = make_label(
                mtm,
                &age,
                NSRect::new(
                    NSPoint::new(width - 98.0, top_y - 20.0),
                    NSSize::new(90.0, 15.0),
                ),
                10.0,
                &ter_col,
            );
            unsafe {
                age_lbl.setAlignment(NSTextAlignment::Right);
                age_lbl.setAutoresizingMask(NSAutoresizingMaskOptions::NSViewMinXMargin);
                cell.addSubview(&badge_lbl);
                cell.addSubview(&age_lbl);
            }

            if is_image {
                if let Some(ref img) = thumb_img {
                    let img_preview: Retained<NSImageView> = unsafe {
                        msg_send_id![
                            mtm.alloc::<NSImageView>(),
                            initWithFrame: NSRect::new(
                                NSPoint::new(8.0, 22.0),
                                NSSize::new((width - 16.0).max(40.0), (top_y - 44.0).max(20.0)),
                            )
                        ]
                    };
                    unsafe {
                        img_preview.setImage(Some(img));
                        let _: () = msg_send![&img_preview, setImageScaling: 0_usize];
                        img_preview
                            .setAutoresizingMask(NSAutoresizingMaskOptions::NSViewWidthSizable);
                        cell.addSubview(&img_preview);
                    }
                }
            } else {
                let body_lbl = make_label(
                    mtm,
                    &entry_content,
                    NSRect::new(
                        NSPoint::new(8.0, 24.0),
                        NSSize::new((width - 16.0).max(40.0), (top_y - 46.0).max(20.0)),
                    ),
                    11.5,
                    &sec_col,
                );
                unsafe {
                    body_lbl.setMaximumNumberOfLines(4);
                    body_lbl.setAutoresizingMask(NSAutoresizingMaskOptions::NSViewWidthSizable);
                    if let Some(cell_obj) = body_lbl.cell() {
                        cell_obj.setWraps(true);
                        let _: () = msg_send![&cell_obj, setLineBreakMode: 4_usize];
                    }
                    cell.addSubview(&body_lbl);
                }
            }

            let paste_hint = make_label(
                mtm,
                "Press Enter to paste",
                NSRect::new(NSPoint::new(width - 148.0, 6.0), NSSize::new(140.0, 14.0)),
                10.0,
                &ter_col,
            );
            unsafe {
                paste_hint.setAlignment(NSTextAlignment::Right);
                paste_hint.setAutoresizingMask(NSAutoresizingMaskOptions::NSViewMinXMargin);
                cell.addSubview(&paste_hint);
            }
        }

        let cell_view: Retained<NSTableCellView> = Retained::into_super(cell);
        Some(Retained::into_super(cell_view))
    }

    fn set_shortcut_pill_title(&self, text: &str) {
        let ptr = self.ivars().state.borrow().settings.shortcut_btn_ptr;
        if ptr != 0 {
            let btn = unsafe { &*(ptr as *const NSButton) };
            unsafe { btn.setTitle(&NSString::from_str(text)) };
        }
    }

    fn cancel_shortcut_recording(&self) {
        let label = {
            let mut st = self.ivars().state.borrow_mut();
            if !st.recording_shortcut {
                return;
            }
            st.recording_shortcut = false;
            st.hotkey_rebinder
                .as_ref()
                .map(|r| format_hotkey_display(r.current_hotkey()))
        };
        if let Some(label) = label {
            self.set_shortcut_pill_title(&label);
        }
    }

    /// Rebinds the live global hotkey and persists it.
    fn apply_shortcut(&self, hotkey: HotKey) -> Result<(), String> {
        let mut guard = self.ivars().state.borrow_mut();
        let st = &mut *guard;
        let rebinder = st
            .hotkey_rebinder
            .as_mut()
            .ok_or_else(|| "hotkey rebinding unavailable".to_owned())?;
        rebinder.rebind(hotkey)?;
        st.store
            .set_config(CONFIG_KEY_GLOBAL_HOTKEY, &serialize_hotkey(hotkey))
    }

    fn handle_shortcut_capture(&self, event: &NSEvent) {
        let flags = unsafe { event.modifierFlags() };
        let key_code = unsafe { event.keyCode() };
        if key_code == 53 {
            self.cancel_shortcut_recording();
            return;
        }
        if !flags.contains(NSEventModifierFlags::NSEventModifierFlagCommand) {
            self.set_shortcut_pill_title("Needs \u{2318} + key");
            return;
        }
        let Some(code) = mac_keycode_to_code(key_code) else {
            self.set_shortcut_pill_title("Key not supported");
            return;
        };
        let mut mods = Modifiers::META;
        if flags.contains(NSEventModifierFlags::NSEventModifierFlagOption) {
            mods |= Modifiers::ALT;
        }
        if flags.contains(NSEventModifierFlags::NSEventModifierFlagControl) {
            mods |= Modifiers::CONTROL;
        }
        if flags.contains(NSEventModifierFlags::NSEventModifierFlagShift) {
            mods |= Modifiers::SHIFT;
        }
        let hotkey = HotKey::new(Some(mods), code);
        match self.apply_shortcut(hotkey) {
            Ok(()) => {
                self.ivars().state.borrow_mut().recording_shortcut = false;
                self.set_shortcut_pill_title(&format_hotkey_display(hotkey));
            }
            Err(_) => self.set_shortcut_pill_title("Unavailable - try another"),
        }
    }

    fn set_preferences_open(&self, open: bool) {
        self.cancel_shortcut_recording();
        let mtm = MainThreadMarker::from(self);
        let platform_pre = Arc::clone(&self.ivars().state.borrow().platform);
        if let Some(panel) = platform_pre.panel() {
            let _ = panel.makeFirstResponder(None);
        }
        let (platform, (w, h), search_ptr) = {
            let mut st = self.ivars().state.borrow_mut();
            if let Some(panel) = st.platform.panel() {
                let size = panel.frame().size;
                if size.width >= MIN_PANEL_WIDTH && size.height >= MIN_PANEL_HEIGHT {
                    st.picker_size = (size.width, size.height);
                }
            }
            st.show_preferences = open;
            st.clear_confirm_until = None;
            st.hovered_row = None;
            st.apply_panel_min_size();
            (
                Arc::clone(&st.platform),
                st.active_panel_size(),
                st.search_field_ptr,
            )
        };
        MacOsUiState::sync_view_mode_visibility_ui(&self.ivars().state, mtm);
        platform.reclamp_to_screen(w as f32, h as f32);
        if !open && search_ptr != 0 {
            let sf = unsafe { &*(search_ptr as *const NSTextField) };
            if let Some(panel) = platform.panel() {
                let _ = panel.makeFirstResponder(Some(sf));
            }
        }
    }

    fn delete_row_at(&self, row: usize) {
        let resize_target = {
            let mut st = self.ivars().state.borrow_mut();
            if row < st.picker.filtered_len() {
                st.picker.set_selected(row);
                let query = st.query.clone();
                let MacOsUiState { picker, store, .. } = &mut *st;
                if picker.delete_selected(store, &query).is_ok() {
                    st.hovered_row = None;
                    Some((Arc::clone(&st.platform), st.active_panel_size()))
                } else {
                    None
                }
            } else {
                None
            }
        };
        if let Some((platform, (w, h))) = resize_target {
            MacOsUiState::reload_table_ui(&self.ivars().state);
            platform.reclamp_to_screen(w as f32, h as f32);
        }
    }

    fn sync_visibility_from_state(&self) {
        let should_show = self.ivars().state.borrow().visibility.is_visible();
        let already_visible = self.ivars().state.borrow().panel_visible;
        if should_show && !already_visible {
            let (platform, (w, h), search_ptr) = {
                let mut st = self.ivars().state.borrow_mut();
                st.panel_visible = true;
                st.show_preferences = false;
                st.hovered_row = None;
                st.picker.set_selected(0);
                let query = st.query.clone();
                let MacOsUiState { picker, store, .. } = &mut *st;
                let _ = picker.load_from_store(store, &query);
                (
                    Arc::clone(&st.platform),
                    st.active_panel_size(),
                    st.search_field_ptr,
                )
            };
            MacOsUiState::reload_table_ui(&self.ivars().state);
            platform.show_near_cursor(w as f32, h as f32, 1.0);
            if search_ptr != 0 {
                let sf = unsafe { &*(search_ptr as *const NSTextField) };
                if let Some(panel) = platform.panel() {
                    let _ = panel.makeFirstResponder(Some(sf));
                }
            }
        } else if !should_show && already_visible {
            self.hide_panel(true);
        }
    }

    fn reload_from_store(&self) {
        let resize_target = {
            let mut st = self.ivars().state.borrow_mut();
            let query = st.query.clone();
            let MacOsUiState { picker, store, .. } = &mut *st;
            let _ = picker.load_from_store(store, &query);
            st.panel_visible
                .then(|| (Arc::clone(&st.platform), st.active_panel_size()))
        };
        MacOsUiState::reload_table_ui(&self.ivars().state);
        if let Some((platform, (w, h))) = resize_target {
            platform.reclamp_to_screen(w as f32, h as f32);
        }
    }

    fn hide_panel(&self, restore_focus: bool) {
        let platform = {
            let mut st = self.ivars().state.borrow_mut();
            let os_visible = st.platform.panel().is_some_and(|p| p.isVisible());
            if !st.panel_visible && !os_visible {
                return;
            }
            if let Some(panel) = st.platform.panel() {
                let size = panel.frame().size;
                if size.width >= MIN_PANEL_WIDTH && size.height >= MIN_PANEL_HEIGHT {
                    st.picker_size = (size.width, size.height);
                }
            }
            st.panel_visible = false;
            st.hovered_row = None;
            st.thumb_cache.clear();
            st.visibility.dismiss();
            Arc::clone(&st.platform)
        };
        let _ = platform.hide_and_restore_focus(restore_focus);
    }

    fn on_search_changed(&self) {
        let (platform, (w, h)) = {
            let mut st = self.ivars().state.borrow_mut();
            if st.search_field_ptr != 0 {
                let sf = unsafe { &*(st.search_field_ptr as *const NSTextField) };
                st.query = unsafe { sf.stringValue() }.to_string();
            }
            let query = st.query.clone();
            st.picker.refilter(&query);
            st.hovered_row = None;
            (Arc::clone(&st.platform), st.active_panel_size())
        };
        MacOsUiState::reload_table_ui(&self.ivars().state);
        platform.reclamp_to_screen(w as f32, h as f32);
    }

    fn move_selection(&self, delta: isize) {
        let (tv_ptr, idx) = {
            let mut st = self.ivars().state.borrow_mut();
            st.picker.move_selection(delta);
            let count = st.picker.filtered_len();
            (
                if count > 0 { st.table_view_ptr } else { 0 },
                st.picker.selected_index().min(count.saturating_sub(1)),
            )
        };
        if tv_ptr != 0 {
            let tv = unsafe { &*(tv_ptr as *const NSTableView) };
            unsafe {
                let index_set = NSIndexSet::indexSetWithIndex(idx);
                tv.selectRowIndexes_byExtendingSelection(&index_set, false);
                tv.scrollRowToVisible(idx as isize);
            }
        }
    }

    fn set_hovered_row(&self, row: Option<usize>) {
        let (tv_ptr, changed_indices) = {
            let mut st = self.ivars().state.borrow_mut();
            if !st.hover_accordion || st.hovered_row == row {
                return;
            }
            let prev = st.hovered_row;
            st.hovered_row = row;
            let mut changed = Vec::new();
            if let Some(p) = prev {
                if p < st.picker.filtered_len() {
                    changed.push(p);
                }
            }
            if let Some(n) = row {
                if n < st.picker.filtered_len() {
                    changed.push(n);
                }
            }
            (st.table_view_ptr, changed)
        };
        if tv_ptr != 0 && !changed_indices.is_empty() {
            let tv = unsafe { &*(tv_ptr as *const NSTableView) };
            unsafe {
                // Animate the row-height change natively (ease-in-out, shared duration).
                let _: () = msg_send![class!(NSAnimationContext), beginGrouping];
                let ctx: Retained<AnyObject> =
                    msg_send_id![class!(NSAnimationContext), currentContext];
                let _: () = msg_send![&ctx, setDuration: ROW_EXPAND_SECS];
                let _: () = msg_send![&ctx, setAllowsImplicitAnimation: true];
                let timing: Retained<AnyObject> = msg_send_id![
                    class!(CAMediaTimingFunction),
                    functionWithName: ns_string!("easeInEaseOut")
                ];
                let _: () = msg_send![&ctx, setTimingFunction: &*timing];
                for idx in changed_indices {
                    let set = NSIndexSet::indexSetWithIndex(idx);
                    tv.noteHeightOfRowsWithIndexesChanged(&set);
                    tv.reloadDataForRowIndexes_columnIndexes(
                        &set,
                        &NSIndexSet::indexSetWithIndex(0),
                    );
                }
                let _: () = msg_send![class!(NSAnimationContext), endGrouping];
            }
        }
    }

    fn clear_hovered_row_if(&self, row: usize) {
        let is_current = self.ivars().state.borrow().hovered_row == Some(row);
        if is_current {
            self.set_hovered_row(None);
        }
    }

    fn save_device_name(&self) {
        let mut st = self.ivars().state.borrow_mut();
        if st.settings.device_name_field_ptr != 0 {
            let tf = unsafe { &*(st.settings.device_name_field_ptr as *const NSTextField) };
            let name = unsafe { tf.stringValue() }.to_string().trim().to_owned();
            if !name.is_empty() {
                st.device_name = name.clone();
                let _ = st.store.set_config(CONFIG_KEY_DEVICE_NAME, &name);
            }
        }
    }

    fn join_peer_from_input(&self) {
        let st = self.ivars().state.borrow();
        if st.settings.join_code_field_ptr == 0 {
            return;
        }
        let tf = unsafe { &*(st.settings.join_code_field_ptr as *const NSTextField) };
        let raw = unsafe { tf.stringValue() }.to_string();
        let parts: Vec<&str> = raw.split_whitespace().collect();
        if let Some(ref sync) = st.sync_handle {
            let res = match parts.as_slice() {
                [target, pin] => {
                    sync.start_pair_with_target((*target).to_owned(), (*pin).to_owned())
                }
                [pin] => {
                    if let Some(peer) = sync.discovered_peers().into_iter().next() {
                        sync.start_pair_with_target(peer.peer_id, (*pin).to_owned())
                    } else {
                        Err("No nearby peer. Enter: <ip> <PIN>".to_owned())
                    }
                }
                _ => Err("Enter: <ip> <6-digit PIN>".to_owned()),
            };
            if st.settings.pair_code_lbl_ptr != 0 {
                let lbl = unsafe { &*(st.settings.pair_code_lbl_ptr as *const NSTextField) };
                let msg = match res {
                    Ok(()) => "Pairing…".to_owned(),
                    Err(e) => e,
                };
                unsafe { lbl.setStringValue(&NSString::from_str(&msg)) };
            }
        }
    }

    fn activate_row(&self, row: usize) {
        let valid = {
            let mut st = self.ivars().state.borrow_mut();
            if !st.panel_visible || row >= st.picker.filtered_len() {
                false
            } else {
                st.picker.set_selected(row);
                true
            }
        };
        if valid {
            self.activate_selected();
        }
    }

    fn activate_selected(&self) {
        let mut open_prefs = false;
        let action = {
            let mut st = self.ivars().state.borrow_mut();
            let q = st.query.clone();
            if q.trim() == "/settings" {
                st.query.clear();
                if st.search_field_ptr != 0 {
                    let sf = unsafe { &*(st.search_field_ptr as *const NSTextField) };
                    unsafe { sf.setStringValue(ns_string!("")) };
                }
                st.picker.refilter("");
                open_prefs = true;
                None
            } else if let Some(cmd) = parse_slash_command(&q) {
                if let Some(ref sync) = st.sync_handle {
                    match cmd {
                        SlashCommand::OpenPairingWindow => {
                            let _ = sync.open_pairing_window();
                        }
                        SlashCommand::PairWithPeer { target, pin } => {
                            let _ = sync.start_pair_with_target(target, pin);
                        }
                        SlashCommand::ListPeers => {}
                    }
                }
                st.query.clear();
                if st.search_field_ptr != 0 {
                    let sf = unsafe { &*(st.search_field_ptr as *const NSTextField) };
                    unsafe { sf.setStringValue(ns_string!("")) };
                }
                st.picker.refilter("");
                None
            } else {
                let Some((entry_id, is_image, payload)) = st
                    .picker
                    .selected_entry()
                    .map(|e| (e.id, e.is_image, e.content.clone()))
                else {
                    return;
                };
                let image_bytes = if is_image {
                    st.store.get_image_blob(entry_id).ok().flatten()
                } else {
                    None
                };
                if is_image && image_bytes.is_none() {
                    return;
                }
                st.panel_visible = false;
                st.hovered_row = None;
                st.thumb_cache.clear();
                st.visibility.dismiss();
                Some((
                    payload,
                    image_bytes,
                    st.config.paste_automatically,
                    Arc::clone(&st.platform),
                    Arc::clone(&st.suppression),
                    Arc::clone(&st.paste_in_flight),
                ))
            }
        };
        if open_prefs {
            self.set_preferences_open(true);
            return;
        }
        let Some((payload, image_bytes, paste_auto, platform, suppression, paste_in_flight)) =
            action
        else {
            MacOsUiState::reload_table_ui(&self.ivars().state);
            return;
        };

        if let Some(png_bytes) = image_bytes {
            suppression.suppress_bytes(&png_bytes);
            let _ = platform.hide_and_restore_focus(true);
            unsafe {
                let pb = objc2_app_kit::NSPasteboard::generalPasteboard();
                let next_count = pb.changeCount() + 1;
                suppression.suppress_change_count(next_count);
                pb.clearContents();
                let ns_data = objc2_foundation::NSData::with_bytes(&png_bytes);
                pb.setData_forType(Some(&ns_data), ns_string!("public.png"));
                suppression.suppress_change_count(pb.changeCount());
            }
            if paste_auto && !paste_in_flight.swap(true, Ordering::AcqRel) {
                struct NoopWriter;
                impl ClipboardWriter for NoopWriter {
                    fn write_text(&self, _text: &str) -> Result<(), String> {
                        Ok(())
                    }
                }
                std::thread::spawn(move || {
                    let _ = crate::paste::run_stages_3_to_5(
                        "",
                        &NoopWriter,
                        &crate::paste::OsModifierInspector,
                        &crate::paste::EnigoKeyInjector,
                        std::time::Duration::from_millis(200),
                        std::time::Duration::from_millis(10),
                    );
                    paste_in_flight.store(false, Ordering::Release);
                });
            }
            return;
        }
        // Always write selected text to the OS clipboard and hide the panel even if
        // focus-restore returns false or paste injection is skipped, so Cmd+V works.
        suppression.suppress_text(&payload);
        let _ = ArboardClipboardWriter.write_text(&payload);
        let restored = platform.hide_and_restore_focus(true);
        if !paste_auto || !restored {
            return;
        }
        if paste_in_flight.swap(true, Ordering::AcqRel) {
            return;
        }
        struct NoopWriter;
        impl ClipboardWriter for NoopWriter {
            fn write_text(&self, _text: &str) -> Result<(), String> {
                Ok(())
            }
        }
        std::thread::spawn(move || {
            let _ = crate::paste::run_stages_3_to_5(
                "",
                &NoopWriter,
                &crate::paste::OsModifierInspector,
                &crate::paste::EnigoKeyInjector,
                std::time::Duration::from_millis(200),
                std::time::Duration::from_millis(10),
            );
            paste_in_flight.store(false, Ordering::Release);
        });
    }

    fn open_pairing_pin(&self) {
        let st = self.ivars().state.borrow();
        if let Some(ref sync) = st.sync_handle {
            let (pin, _addr) = sync.open_pairing_window();
            if st.settings.pair_code_lbl_ptr != 0 {
                let lbl = unsafe { &*(st.settings.pair_code_lbl_ptr as *const NSTextField) };
                unsafe { lbl.setStringValue(&NSString::from_str(&pin)) };
            }
        }
    }
}

fn is_accessibility_trusted() -> bool {
    #[link(name = "ApplicationServices", kind = "framework")]
    extern "C" {
        fn AXIsProcessTrustedWithOptions(options: *const c_void) -> bool;
    }
    unsafe { AXIsProcessTrustedWithOptions(core::ptr::null()) }
}

fn make_label(
    mtm: MainThreadMarker,
    text: &str,
    frame: NSRect,
    size: f64,
    color: &NSColor,
) -> Retained<NSTextField> {
    let label = unsafe { NSTextField::initWithFrame(mtm.alloc::<NSTextField>(), frame) };
    unsafe {
        label.setBezeled(false);
        label.setDrawsBackground(false);
        label.setEditable(false);
        label.setSelectable(false);
        label.setStringValue(&NSString::from_str(text));
        label.setFont(Some(&NSFont::systemFontOfSize(size)));
        label.setTextColor(Some(color));
    }
    label
}

fn make_symbol_button(
    mtm: MainThreadMarker,
    symbol: &str,
    tooltip: &str,
    frame: NSRect,
    target: &BlipAppKitController,
    action: Sel,
    tag: isize,
) -> Retained<NSButton> {
    let btn = unsafe { NSButton::initWithFrame(mtm.alloc::<NSButton>(), frame) };
    unsafe {
        btn.setBordered(false);
        btn.setTag(tag);
        btn.setToolTip(Some(&NSString::from_str(tooltip)));
        if let Some(img) = NSImage::imageWithSystemSymbolName_accessibilityDescription(
            &NSString::from_str(symbol),
            None,
        ) {
            img.setTemplate(true);
            btn.setImage(Some(&img));
        }
        btn.setTarget(Some(target));
        btn.setAction(Some(action));
    }
    btn
}

fn single_line_preview(text: &str, max_chars: usize) -> std::borrow::Cow<'_, str> {
    if !text.contains(['\n', '\r', '\t']) && text.chars().nth(max_chars).is_none() {
        return std::borrow::Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(max_chars.min(text.len()));
    for (idx, ch) in text.chars().enumerate() {
        if idx >= max_chars {
            out.push('…');
            break;
        }
        match ch {
            '\n' | '\r' | '\t' => out.push(' '),
            _ => out.push(ch),
        }
    }
    std::borrow::Cow::Owned(out)
}

fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn format_relative_age(now_ms: i64, copied_at_ms: i64) -> String {
    let elapsed_secs = ((now_ms - copied_at_ms).max(0)) / 1000;
    if elapsed_secs < 60 {
        "just now".to_owned()
    } else if elapsed_secs < 3600 {
        format!("{}m ago", elapsed_secs / 60)
    } else if elapsed_secs < 86_400 {
        format!("{}h ago", elapsed_secs / 3600)
    } else {
        format!("{}d ago", elapsed_secs / 86_400)
    }
}

pub struct NativeUiParams<'a> {
    pub store: ClipboardStore,
    pub suppression: Arc<SuppressionRegistry>,
    pub visibility: Arc<VisibilityState>,
    pub platform: Arc<MacOsPlatformWindow>,
    pub wake_hub: &'a MacOsWakeHub,
    pub sync_handle: Option<SyncHandle>,
    pub auto_launch_setter: Option<AutoLaunchSetter>,
    pub hotkey_rebinder: Option<Box<dyn HotkeyRebinder>>,
}

pub fn build_native_appkit_ui(
    mtm: MainThreadMarker,
    params: NativeUiParams<'_>,
) -> Result<Retained<BlipAppKitController>, String> {
    let NativeUiParams {
        store,
        suppression,
        visibility,
        platform,
        wake_hub,
        sync_handle,
        auto_launch_setter,
        hotkey_rebinder,
    } = params;

    let config = store.load_app_config();
    let pinned_hashes: HashSet<String> = store
        .get_config(CONFIG_KEY_PINNED_HASHES)
        .ok()
        .flatten()
        .map(|raw| {
            raw.lines()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let glass_theme = store
        .get_config(CONFIG_KEY_GLASS_THEME)
        .ok()
        .flatten()
        .unwrap_or_else(|| "system".to_owned());
    let hover_accordion = store
        .get_config(CONFIG_KEY_HOVER_ACCORDION)
        .ok()
        .flatten()
        .map(|v| v != "false")
        .unwrap_or(true);
    let lan_sync_enabled = store
        .get_config(CONFIG_KEY_LAN_SYNC_ENABLED)
        .ok()
        .flatten()
        .map(|v| v != "false")
        .unwrap_or(true);
    let device_name = store
        .get_config(CONFIG_KEY_DEVICE_NAME)
        .ok()
        .flatten()
        .unwrap_or_else(|| "Mac".to_owned());
    let hotkey = store
        .get_config(CONFIG_KEY_GLOBAL_HOTKEY)
        .ok()
        .flatten()
        .and_then(|s| parse_hotkey(&s).ok())
        .unwrap_or_else(default_hotkey);
    let hotkey_display = format_hotkey_display(hotkey);

    platform.apply_glass_theme(&glass_theme);

    let mut picker = PickerState::new();
    picker.set_history_limit(config.history_limit);
    picker.set_search_mode(config.search_mode);
    let _ = picker.load_from_store(&store, "");

    let placeholder_refs = SettingsRefs {
        header_back_btn_ptr: 0,
        prefs_title_ptr: 0,
        tab_bar_ptr: 0,
        tab_sep_ptr: 0,
        tab_btn_ptrs: [0; 4],
        prefs_scroll_ptr: 0,
        tab_views: [0; 4],
        launch_switch_ptr: 0,
        paste_auto_switch_ptr: 0,
        limit_popup_ptr: 0,
        theme_popup_ptr: 0,
        accordion_switch_ptr: 0,
        lan_sync_switch_ptr: 0,
        lan_status_pill_ptr: 0,
        device_name_field_ptr: 0,
        pair_code_lbl_ptr: 0,
        join_code_field_ptr: 0,
        peers_stack_ptr: 0,
        storage_summary_lbl_ptr: 0,
        access_status_lbl_ptr: 0,
        access_open_btn_ptr: 0,
        clear_all_btn_ptr: 0,
        shortcut_btn_ptr: 0,
    };

    let state = Rc::new(RefCell::new(MacOsUiState {
        store,
        config,
        picker,
        pinned_hashes,
        glass_theme,
        hover_accordion,
        lan_sync_enabled,
        device_name,
        active_settings_tab: 0,
        clear_confirm_until: None,
        suppression,
        visibility,
        platform: Arc::clone(&platform),
        sync_handle,
        auto_launch_setter,
        hotkey_rebinder,
        recording_shortcut: false,
        query: String::new(),
        hovered_row: None,
        panel_visible: false,
        show_preferences: false,
        picker_size: (DEFAULT_PANEL_WIDTH, DEFAULT_PANEL_HEIGHT),
        paste_in_flight: Arc::new(AtomicBool::new(false)),
        brand_icon_ptr: 0,
        brand_label_ptr: 0,
        brand_sep_ptr: 0,
        search_icon_ptr: 0,
        search_field_ptr: 0,
        clear_btn_ptr: 0,
        gear_btn_ptr: 0,
        table_view_ptr: 0,
        scroll_view_ptr: 0,
        status_label_ptr: 0,
        empty_label_ptr: 0,
        footer_sep_ptr: 0,
        pair_btn_ptr: 0,
        thumb_cache: Vec::new(),
        settings: placeholder_refs,
        paired_peer_ids: Vec::new(),
        controller_ptr: 0,
    }));

    let this = mtm
        .alloc::<BlipAppKitController>()
        .set_ivars(ControllerIvars {
            state: Rc::clone(&state),
        });
    let controller: Retained<BlipAppKitController> = unsafe { msg_send_id![super(this), init] };
    let ctrl_ptr = Retained::as_ptr(&controller) as usize;
    state.borrow_mut().controller_ptr = ctrl_ptr;
    wake_hub.set_controller(ctrl_ptr);

    let panel = platform
        .panel()
        .ok_or_else(|| "MacOsPlatformWindow missing NSPanel".to_owned())?;
    unsafe {
        let del_obj: &AnyObject = &controller;
        let _: () = msg_send![panel, setDelegate: del_obj];
    }

    let content_view = panel
        .contentView()
        .ok_or_else(|| "NSPanel missing contentView".to_owned())?;

    let sec_col = unsafe { NSColor::secondaryLabelColor() };
    let lbl_col = unsafe { NSColor::labelColor() };
    let ter_col = unsafe { NSColor::tertiaryLabelColor() };

    let brand_icon: Retained<NSImageView> = unsafe {
        msg_send_id![
            mtm.alloc::<NSImageView>(),
            initWithFrame: NSRect::new(
                NSPoint::new(10.0, DEFAULT_PANEL_HEIGHT - 29.0),
                NSSize::new(14.0, 14.0),
            )
        ]
    };
    unsafe {
        if let Some(img) = NSImage::imageWithSystemSymbolName_accessibilityDescription(
            ns_string!("paperclip"),
            None,
        ) {
            img.setTemplate(true);
            brand_icon.setImage(Some(&img));
        }
        // NSImageScaleProportionallyUpOrDown = 3
        let _: () = msg_send![&brand_icon, setImageScaling: 3_usize];
        let _: () = msg_send![&brand_icon, setContentTintColor: &*sec_col];
        brand_icon.setAutoresizingMask(NSAutoresizingMaskOptions::NSViewMinYMargin);
        content_view.addSubview(&brand_icon);
    }

    let brand_label = make_label(
        mtm,
        "Blip",
        NSRect::new(
            NSPoint::new(27.0, DEFAULT_PANEL_HEIGHT - 32.5),
            NSSize::new(30.0, 20.0),
        ),
        13.5,
        &sec_col,
    );
    unsafe {
        brand_label.setFont(Some(&NSFont::boldSystemFontOfSize(13.5)));
        brand_label.setAutoresizingMask(NSAutoresizingMaskOptions::NSViewMinYMargin);
        content_view.addSubview(&brand_label);
    }

    let brand_sep = unsafe {
        NSView::initWithFrame(
            mtm.alloc::<NSView>(),
            NSRect::new(
                NSPoint::new(60.0, DEFAULT_PANEL_HEIGHT - 29.0),
                NSSize::new(1.0, 14.0),
            ),
        )
    };
    unsafe {
        brand_sep.setWantsLayer(true);
        let sep_col = NSColor::separatorColor();
        let sep_layer: Option<Retained<AnyObject>> = msg_send_id![&brand_sep, layer];
        if let Some(layer) = sep_layer {
            let cg_color: *const c_void = msg_send![&sep_col, CGColor];
            let _: () = msg_send![&layer, setBackgroundColor: cg_color];
        }
        brand_sep.setAutoresizingMask(NSAutoresizingMaskOptions::NSViewMinYMargin);
        content_view.addSubview(&brand_sep);
    }

    let search_icon = make_symbol_button(
        mtm,
        "magnifyingglass",
        "Search",
        NSRect::new(
            NSPoint::new(66.0, DEFAULT_PANEL_HEIGHT - 30.5),
            NSSize::new(16.0, 16.0),
        ),
        &controller,
        sel!(togglePreferencesClicked:),
        0,
    );
    unsafe {
        search_icon.setEnabled(false);
        search_icon.setAutoresizingMask(NSAutoresizingMaskOptions::NSViewMinYMargin);
        content_view.addSubview(&search_icon);
    }

    let search_field = unsafe {
        NSTextField::initWithFrame(
            mtm.alloc::<NSTextField>(),
            NSRect::new(
                NSPoint::new(85.0, DEFAULT_PANEL_HEIGHT - 34.5),
                NSSize::new(DEFAULT_PANEL_WIDTH - 143.0, 22.0),
            ),
        )
    };
    unsafe {
        search_field.setBezeled(false);
        search_field.setDrawsBackground(false);
        search_field.setFocusRingType(NSFocusRingType::None);
        search_field.setPlaceholderString(Some(ns_string!("Search or /pair, /peers...")));
        search_field.setFont(Some(&NSFont::systemFontOfSize(14.0)));
        search_field.setTextColor(Some(&lbl_col));
        search_field.setAutoresizingMask(
            NSAutoresizingMaskOptions::NSViewWidthSizable
                | NSAutoresizingMaskOptions::NSViewMinYMargin,
        );
        let del_obj: &AnyObject = &controller;
        let _: () = msg_send![&search_field, setDelegate: del_obj];
        content_view.addSubview(&search_field);
    }

    let clear_btn = make_symbol_button(
        mtm,
        "trash",
        "Clear clipboard & history",
        NSRect::new(
            NSPoint::new(DEFAULT_PANEL_WIDTH - 56.0, DEFAULT_PANEL_HEIGHT - 33.0),
            NSSize::new(22.0, 22.0),
        ),
        &controller,
        sel!(clearHistoryClicked:),
        0,
    );
    unsafe {
        clear_btn.setAutoresizingMask(
            NSAutoresizingMaskOptions::NSViewMinXMargin
                | NSAutoresizingMaskOptions::NSViewMinYMargin,
        );
        content_view.addSubview(&clear_btn);
    }

    let gear_btn = make_symbol_button(
        mtm,
        "gearshape",
        "Settings (⌘,)",
        NSRect::new(
            NSPoint::new(DEFAULT_PANEL_WIDTH - 30.0, DEFAULT_PANEL_HEIGHT - 33.0),
            NSSize::new(22.0, 22.0),
        ),
        &controller,
        sel!(togglePreferencesClicked:),
        0,
    );
    unsafe {
        gear_btn.setAutoresizingMask(
            NSAutoresizingMaskOptions::NSViewMinXMargin
                | NSAutoresizingMaskOptions::NSViewMinYMargin,
        );
        content_view.addSubview(&gear_btn);
    }

    let top_sep = unsafe {
        NSView::initWithFrame(
            mtm.alloc::<NSView>(),
            NSRect::new(
                NSPoint::new(0.0, DEFAULT_PANEL_HEIGHT - HEADER_HEIGHT),
                NSSize::new(DEFAULT_PANEL_WIDTH, 1.0),
            ),
        )
    };
    unsafe {
        top_sep.setWantsLayer(true);
        let sep_col = NSColor::separatorColor();
        let layer: Option<Retained<AnyObject>> = msg_send_id![&top_sep, layer];
        if let Some(layer) = layer {
            let cg_color: *const c_void = msg_send![&sep_col, CGColor];
            let _: () = msg_send![&layer, setBackgroundColor: cg_color];
        }
        top_sep.setAutoresizingMask(
            NSAutoresizingMaskOptions::NSViewWidthSizable
                | NSAutoresizingMaskOptions::NSViewMinYMargin,
        );
        content_view.addSubview(&top_sep);
    }

    let scroll_frame = NSRect::new(
        NSPoint::new(4.0, FOOTER_HEIGHT + 2.0),
        NSSize::new(
            DEFAULT_PANEL_WIDTH - 8.0,
            DEFAULT_PANEL_HEIGHT - HEADER_HEIGHT - FOOTER_HEIGHT - 4.0,
        ),
    );
    let scroll_view =
        unsafe { NSScrollView::initWithFrame(mtm.alloc::<NSScrollView>(), scroll_frame) };
    unsafe {
        scroll_view.setDrawsBackground(false);
        scroll_view.setHasVerticalScroller(true);
        scroll_view.setAutohidesScrollers(true);
        scroll_view.setAutoresizingMask(
            NSAutoresizingMaskOptions::NSViewWidthSizable
                | NSAutoresizingMaskOptions::NSViewHeightSizable,
        );
    }

    let table_view = unsafe {
        NSTableView::initWithFrame(
            mtm.alloc::<NSTableView>(),
            NSRect::new(NSPoint::new(0.0, 0.0), scroll_frame.size),
        )
    };
    let col: Retained<NSTableColumn> = unsafe {
        msg_send_id![mtm.alloc::<NSTableColumn>(), initWithIdentifier: ns_string!("main")]
    };
    unsafe {
        col.setWidth(scroll_frame.size.width);
        let _: () = msg_send![&col, setMinWidth: 100.0_f64];
        // NSTableColumnAutoresizingMask = 1
        let _: () = msg_send![&col, setResizingMask: 1_usize];
        table_view.addTableColumn(&col);
        let _: () = msg_send![&table_view, setHeaderView: core::ptr::null::<AnyObject>()];
        table_view.setBackgroundColor(&NSColor::clearColor());
        // NSTableViewStylePlain = 4: drop the automatic inset-style side padding
        let _: () = msg_send![&table_view, setStyle: 4_isize];
        table_view.setIntercellSpacing(NSSize::new(0.0, 4.0));
        table_view.setSelectionHighlightStyle(NSTableViewSelectionHighlightStyle::None);
        table_view.setColumnAutoresizingStyle(
            NSTableViewColumnAutoresizingStyle::NSTableViewUniformColumnAutoresizingStyle,
        );
        table_view.setTarget(Some(&controller));
        table_view.setAction(Some(sel!(tableRowClicked:)));
        let del_obj: &AnyObject = &controller;
        let _: () = msg_send![&table_view, setDataSource: del_obj];
        let _: () = msg_send![&table_view, setDelegate: del_obj];
        scroll_view.setDocumentView(Some(&table_view));
        content_view.addSubview(&scroll_view);
    }

    let empty_lbl = make_label(
        mtm,
        "Clipboard is empty",
        NSRect::new(
            NSPoint::new(12.0, FOOTER_HEIGHT + 40.0),
            NSSize::new(DEFAULT_PANEL_WIDTH - 24.0, 22.0),
        ),
        13.0,
        &ter_col,
    );
    unsafe {
        empty_lbl.setAlignment(NSTextAlignment::Center);
        empty_lbl.setAutoresizingMask(
            NSAutoresizingMaskOptions::NSViewWidthSizable
                | NSAutoresizingMaskOptions::NSViewMinYMargin
                | NSAutoresizingMaskOptions::NSViewMaxYMargin,
        );
        content_view.addSubview(&empty_lbl);
    }

    let bot_sep = unsafe {
        NSView::initWithFrame(
            mtm.alloc::<NSView>(),
            NSRect::new(
                NSPoint::new(0.0, FOOTER_HEIGHT),
                NSSize::new(DEFAULT_PANEL_WIDTH, 1.0),
            ),
        )
    };
    unsafe {
        bot_sep.setWantsLayer(true);
        let sep_col = NSColor::separatorColor();
        let layer: Option<Retained<AnyObject>> = msg_send_id![&bot_sep, layer];
        if let Some(layer) = layer {
            let cg_color: *const c_void = msg_send![&sep_col, CGColor];
            let _: () = msg_send![&layer, setBackgroundColor: cg_color];
        }
        bot_sep.setAutoresizingMask(
            NSAutoresizingMaskOptions::NSViewWidthSizable
                | NSAutoresizingMaskOptions::NSViewMaxYMargin,
        );
        content_view.addSubview(&bot_sep);
    }

    let status_label = make_label(
        mtm,
        "○ Local Only",
        NSRect::new(NSPoint::new(12.0, 7.0), NSSize::new(180.0, 16.0)),
        11.0,
        &sec_col,
    );
    unsafe {
        status_label.setAutoresizingMask(NSAutoresizingMaskOptions::NSViewMaxYMargin);
        content_view.addSubview(&status_label);
    }

    let pair_btn = unsafe {
        NSButton::initWithFrame(
            mtm.alloc::<NSButton>(),
            NSRect::new(
                NSPoint::new(DEFAULT_PANEL_WIDTH - 92.0, 5.0),
                NSSize::new(80.0, 20.0),
            ),
        )
    };
    unsafe {
        pair_btn.setBordered(false);
        pair_btn.setTitle(ns_string!("Pair Device"));
        pair_btn.setFont(Some(&NSFont::systemFontOfSize(11.0)));
        pair_btn.setTarget(Some(&controller));
        pair_btn.setAction(Some(sel!(pairDeviceClicked:)));
        pair_btn.setAutoresizingMask(
            NSAutoresizingMaskOptions::NSViewMinXMargin
                | NSAutoresizingMaskOptions::NSViewMaxYMargin,
        );
        content_view.addSubview(&pair_btn);
    }

    let settings = build_settings_ui(
        mtm,
        &content_view,
        &controller,
        DEFAULT_PANEL_WIDTH,
        DEFAULT_PANEL_HEIGHT,
        HEADER_HEIGHT,
        &hotkey_display,
    );

    {
        let mut st = state.borrow_mut();
        st.brand_icon_ptr = Retained::into_raw(brand_icon) as usize;
        st.brand_label_ptr = Retained::into_raw(brand_label) as usize;
        st.brand_sep_ptr = Retained::into_raw(brand_sep) as usize;
        st.search_icon_ptr = Retained::into_raw(search_icon) as usize;
        st.search_field_ptr = Retained::into_raw(search_field) as usize;
        st.clear_btn_ptr = Retained::into_raw(clear_btn) as usize;
        st.gear_btn_ptr = Retained::into_raw(gear_btn) as usize;
        st.table_view_ptr = Retained::into_raw(table_view) as usize;
        st.scroll_view_ptr = Retained::into_raw(scroll_view) as usize;
        st.status_label_ptr = Retained::into_raw(status_label) as usize;
        st.empty_label_ptr = Retained::into_raw(empty_lbl) as usize;
        st.footer_sep_ptr = Retained::into_raw(bot_sep) as usize;
        st.pair_btn_ptr = Retained::into_raw(pair_btn) as usize;
        st.settings = settings;
    }
    MacOsUiState::reload_table_ui(&state);

    Ok(controller)
}

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::ffi::c_void;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use global_hotkey::hotkey::{HotKey, Modifiers};
use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::{AnyObject, Bool, Sel};
use objc2::{
    class, declare_class, msg_send, msg_send_id, mutability, sel, ClassType, DeclaredClass,
};
use objc2_app_kit::{
    NSApplication, NSAutoresizingMaskOptions, NSButton, NSColor, NSEvent, NSEventModifierFlags,
    NSFocusRingType, NSFont, NSImage, NSImageView, NSPopUpButton, NSScrollView, NSStackView,
    NSSwitch, NSTableCellView, NSTableColumn, NSTableView, NSTableViewColumnAutoresizingStyle,
    NSTableViewSelectionHighlightStyle, NSTextAlignment, NSTextField, NSTextView, NSTrackingArea,
    NSTrackingAreaOptions, NSView,
};
use objc2_foundation::{
    ns_string, MainThreadMarker, NSIndexSet, NSInteger, NSNotification, NSObject, NSObjectProtocol,
    NSPoint, NSRect, NSSize, NSString, NSTimer,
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
use crate::picker::{
    bump_history_revision, reclaim_idle_memory, CycleReleaseOutcome, PickerState,
    PopupInteractionState, HISTORY_REVISION,
};
use crate::platform::macos::{
    apply_diagonal_glass_rim, remove_diagonal_glass_rim, MacOsPlatformWindow,
};
use crate::platform::PlatformWindow;
use crate::sync::{parse_slash_command, SlashCommand, SyncHandle};
use crate::watcher::{SuppressionRegistry, WatcherGuard};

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

    pub fn wake_cycle(&self) {
        let ptr = self.controller_ptr.load(Ordering::Acquire);
        if ptr != 0 {
            extern "C" fn on_main(ctx: *mut c_void) {
                if ctx.is_null() {
                    return;
                }
                let ctrl = unsafe { &*(ctx as *const BlipAppKitController) };
                ctrl.process_pending_cycle_taps();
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

    fn trigger_cycle_hotkey(&self) {
        self.hub.wake_cycle();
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
    interaction: PopupInteractionState,
    last_loaded_revision: u64,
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
    watcher: Option<Arc<WatcherGuard>>,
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
    edit_scroll_ptr: usize,
    edit_text_view_ptr: usize,
    status_label_ptr: usize,
    empty_label_ptr: usize,
    header_sep_ptr: usize,
    footer_sep_ptr: usize,
    pair_btn_ptr: usize,
    thumb_cache: Vec<(i64, Retained<NSImage>)>,
    pending_purge_timer: Option<Retained<NSTimer>>,
    // Tabbed Settings refs
    settings: SettingsRefs,
    paired_peer_ids: Vec<String>,
    controller_ptr: usize,
}

const MAX_THUMB_CACHE: usize = 20;

fn load_or_cache_thumb(
    thumb_cache: &mut Vec<(i64, Retained<NSImage>)>,
    store: &ClipboardStore,
    entry_id: i64,
) -> Option<Retained<NSImage>> {
    if let Some(pos) = thumb_cache.iter().position(|(id, _)| *id == entry_id) {
        let item = thumb_cache.remove(pos);
        let cloned = item.1.clone();
        thumb_cache.push(item);
        return Some(cloned);
    }
    autoreleasepool(|_| {
        let thumb_bytes = store.get_image_thumb(entry_id).ok().flatten()?;
        let ns_data = objc2_foundation::NSData::with_bytes(&thumb_bytes);
        let img: Option<Retained<NSImage>> =
            unsafe { msg_send_id![NSImage::alloc(), initWithData: &*ns_data] };
        let img = img?;
        if thumb_cache.len() >= MAX_THUMB_CACHE {
            thumb_cache.remove(0);
        }
        thumb_cache.push((entry_id, img.clone()));
        Some(img)
    })
}

impl MacOsUiState {
    fn cancel_pending_purge(&mut self) {
        if let Some(timer) = self.pending_purge_timer.take() {
            unsafe { timer.invalidate() };
        }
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
            unsafe { sw.setState(if self.config.auto_paste { 1 } else { 0 }) };
        }
        if self.settings.keychain_switch_ptr != 0 {
            let sw = unsafe { &*(self.settings.keychain_switch_ptr as *const NSSwitch) };
            unsafe { sw.setState(if self.config.use_keychain { 1 } else { 0 }) };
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
            let lbl = unsafe { &*(self.settings.access_status_lbl_ptr as *const NSTextField) };
            if !self.config.auto_paste {
                unsafe { lbl.setStringValue(ns_string!("Copy-Only")) };
                if self.settings.access_open_btn_ptr != 0 {
                    let btn = unsafe { &*(self.settings.access_open_btn_ptr as *const NSButton) };
                    btn.setHidden(true);
                }
            } else {
                let granted = is_accessibility_trusted();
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
        self.rebuild_excluded_apps_list(mtm);
    }

    fn rebuild_excluded_apps_list(&mut self, mtm: MainThreadMarker) {
        if self.settings.excluded_apps_stack_ptr == 0 || self.controller_ptr == 0 {
            return;
        }
        let stack = unsafe { &*(self.settings.excluded_apps_stack_ptr as *const NSStackView) };
        let arranged = unsafe { stack.arrangedSubviews() };
        let count = arranged.len();
        // Keep index 0 (header) and index 1 (input row); remove dynamic rows from index 2 onward.
        for i in (2..count).rev() {
            let view = unsafe { arranged.objectAtIndex(i) };
            unsafe {
                stack.removeArrangedSubview(&view);
                view.removeFromSuperview();
            }
        }

        let sec_col = unsafe { NSColor::secondaryLabelColor() };
        let lbl_col = unsafe { NSColor::labelColor() };
        let ctrl = unsafe { &*(self.controller_ptr as *const BlipAppKitController) };

        if self.config.excluded_apps.is_empty() {
            let empty_lbl = make_label_ctrl(mtm, "No excluded apps", 11.5, &sec_col);
            unsafe { stack.addArrangedSubview(&empty_lbl) };
            return;
        }

        for (idx, app_name) in self.config.excluded_apps.iter().enumerate() {
            let row = make_hstack(mtm, 8.0);
            let lbl = make_label_ctrl(mtm, app_name, 12.0, &lbl_col);
            let rm_btn = make_push_button(mtm, "Remove", ctrl, sel!(removeExcludedAppClicked:));
            unsafe {
                rm_btn.setTag(idx as isize);
                row.addArrangedSubview(&lbl);
                row.addArrangedSubview(&rm_btn);
                stack.addArrangedSubview(&row);
                row.widthAnchor()
                    .constraintEqualToAnchor(&stack.widthAnchor())
                    .setActive(true);
            }
        }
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
        let (in_prefs, is_editing, empty, edit_scroll_ptr, ptrs) = {
            let st = state.borrow();
            (
                st.show_preferences,
                st.interaction.is_editing(),
                st.picker.filtered_len() == 0,
                st.edit_scroll_ptr,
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
        set_hidden(ptrs[11].0, in_prefs || is_editing || empty);
        set_hidden(ptrs[12].0, in_prefs || is_editing || !empty);
        set_hidden(edit_scroll_ptr, in_prefs || !is_editing);
        set_hidden(ptrs[13].0, in_prefs);
        set_hidden(ptrs[14].0, in_prefs);
        set_hidden(ptrs[15].0, in_prefs || is_editing);
        set_hidden(ptrs[16].0, !in_prefs);
        if is_editing && ptrs[14].0 != 0 {
            let auto_paste = state.borrow().config.auto_paste;
            let lbl = unsafe { &*(ptrs[14].0 as *const NSTextField) };
            let edit_hint = if auto_paste {
                ns_string!("⌘↵ Paste · Esc Cancel")
            } else {
                ns_string!("⌘↵ Copy · Esc Cancel")
            };
            unsafe { lbl.setStringValue(edit_hint) };
        }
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
            let sync_part = if !st.lan_sync_enabled {
                "○ Sync Off".to_owned()
            } else {
                match st.sync_handle.as_ref().map(|s| s.discovered_peers().len()) {
                    Some(n) if n > 0 => {
                        format!("● {n} Peer{} Nearby", if n == 1 { "" } else { "s" })
                    }
                    _ => "○ Local Only".to_owned(),
                }
            };
            let status_text = format!("{sync_part} · {}", footer_action_hint(st.config.auto_paste));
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
    tracking_bounds: Cell<Option<NSRect>>,
    actions_ptr: Cell<usize>,
    thumb_ptr: Cell<usize>,
    swatch_ptr: Cell<usize>,
    hint_ptr: Cell<usize>,
    pin_btn_ptr: Cell<usize>,
    del_btn_ptr: Cell<usize>,
    pin_lbl_ptr: Cell<usize>,
    tag_lbl_ptr: Cell<usize>,
    dev_lbl_ptr: Cell<usize>,
    preview_lbl_ptr: Cell<usize>,
    badge_lbl_ptr: Cell<usize>,
    age_lbl_ptr: Cell<usize>,
    img_preview_ptr: Cell<usize>,
    body_lbl_ptr: Cell<usize>,
    paste_hint_ptr: Cell<usize>,
    cached_pin_icon: Cell<Option<bool>>,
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
            let bounds = self.bounds();
            if let Some(prev) = self.ivars().tracking_bounds.get() {
                if (bounds.origin.x - prev.origin.x).abs() < 0.1
                    && (bounds.origin.y - prev.origin.y).abs() < 0.1
                    && (bounds.size.width - prev.size.width).abs() < 0.1
                    && (bounds.size.height - prev.size.height).abs() < 0.1
                {
                    return;
                }
            }
            let existing = unsafe { self.trackingAreas() };
            for old in existing.iter() {
                unsafe { self.removeTrackingArea(old) };
            }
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
            // `NSView::addTrackingArea:` retains `area`; drop our `Retained` handle immediately.
            drop(area);
            self.ivars().tracking_bounds.set(Some(bounds));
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
        fn mouse_exited(&self, event: &NSEvent) {
            let act_ptr = self.ivars().actions_ptr.get();
            if act_ptr != 0 {
                let v = unsafe { &*(act_ptr as *const NSView) };
                v.setHidden(true);
            }
            let ptr = self.ivars().controller_ptr.get();
            if ptr != 0 {
                let ctrl = unsafe { &*(ptr as *const BlipAppKitController) };
                let win_pt = unsafe { event.locationInWindow() };
                ctrl.clear_hovered_row_if_outside(self.ivars().row_index.get(), win_pt);
            }
        }
    }
);

impl BlipRowView {
    fn new_pooled(
        mtm: MainThreadMarker,
        frame: NSRect,
        row: usize,
        controller_ptr: usize,
        target: &BlipAppKitController,
    ) -> Retained<Self> {
        let this = mtm.alloc::<Self>().set_ivars(RowViewIvars {
            row_index: Cell::new(row),
            controller_ptr: Cell::new(controller_ptr),
            tracking_bounds: Cell::new(None),
            actions_ptr: Cell::new(0),
            thumb_ptr: Cell::new(0),
            swatch_ptr: Cell::new(0),
            hint_ptr: Cell::new(0),
            pin_btn_ptr: Cell::new(0),
            del_btn_ptr: Cell::new(0),
            pin_lbl_ptr: Cell::new(0),
            tag_lbl_ptr: Cell::new(0),
            dev_lbl_ptr: Cell::new(0),
            preview_lbl_ptr: Cell::new(0),
            badge_lbl_ptr: Cell::new(0),
            age_lbl_ptr: Cell::new(0),
            img_preview_ptr: Cell::new(0),
            body_lbl_ptr: Cell::new(0),
            paste_hint_ptr: Cell::new(0),
            cached_pin_icon: Cell::new(None),
        });
        let cell: Retained<Self> = unsafe { msg_send_id![super(this), initWithFrame: frame] };
        unsafe {
            let _: () = msg_send![&*cell, setIdentifier: ns_string!("blip_row")];
        }

        let lbl_col = unsafe { NSColor::labelColor() };
        let sec_col = unsafe { NSColor::secondaryLabelColor() };
        let ter_col = unsafe { NSColor::tertiaryLabelColor() };
        let pin_col = unsafe { NSColor::systemYellowColor() };

        let thumb_view: Retained<NSImageView> = unsafe {
            msg_send_id![
                mtm.alloc::<NSImageView>(),
                initWithFrame: NSRect::new(NSPoint::new(8.0, 4.0), NSSize::new(20.0, 20.0))
            ]
        };
        unsafe {
            let _: () = msg_send![&thumb_view, setImageScaling: 3_usize];
            thumb_view.setWantsLayer(true);
            let t_layer: Option<Retained<AnyObject>> = msg_send_id![&thumb_view, layer];
            if let Some(layer) = t_layer {
                let _: () = msg_send![&layer, setCornerRadius: 4.0_f64];
                let _: () = msg_send![&layer, setMasksToBounds: true];
            }
            thumb_view.setHidden(true);
            cell.addSubview(&thumb_view);
        }
        cell.ivars()
            .thumb_ptr
            .set(Retained::as_ptr(&thumb_view) as usize);

        let swatch = unsafe {
            NSView::initWithFrame(
                mtm.alloc::<NSView>(),
                NSRect::new(NSPoint::new(8.0, 9.0), NSSize::new(10.0, 10.0)),
            )
        };
        unsafe {
            swatch.setWantsLayer(true);
            let layer: Option<Retained<AnyObject>> = msg_send_id![&swatch, layer];
            if let Some(layer) = layer {
                let _: () = msg_send![&layer, setCornerRadius: 3.0_f64];
            }
            swatch.setHidden(true);
            cell.addSubview(&swatch);
        }
        cell.ivars()
            .swatch_ptr
            .set(Retained::as_ptr(&swatch) as usize);

        let hint_lbl = make_label(
            mtm,
            "",
            NSRect::new(NSPoint::new(0.0, 6.0), NSSize::new(28.0, 16.0)),
            11.0,
            &ter_col,
        );
        unsafe {
            hint_lbl.setAlignment(NSTextAlignment::Right);
            hint_lbl.setAutoresizingMask(NSAutoresizingMaskOptions::NSViewMinXMargin);
            hint_lbl.setHidden(true);
            cell.addSubview(&hint_lbl);
        }
        cell.ivars()
            .hint_ptr
            .set(Retained::as_ptr(&hint_lbl) as usize);

        let actions_view = unsafe {
            NSView::initWithFrame(
                mtm.alloc::<NSView>(),
                NSRect::new(NSPoint::new(0.0, 4.0), NSSize::new(38.0, 20.0)),
            )
        };
        let pin_btn = make_symbol_button(
            mtm,
            "pin",
            "Pin (⌘P)",
            NSRect::new(NSPoint::new(0.0, 1.0), NSSize::new(18.0, 18.0)),
            target,
            sel!(rowPinClicked:),
            row as isize,
        );
        let del_btn = make_symbol_button(
            mtm,
            "trash",
            "Delete (⌥⌫)",
            NSRect::new(NSPoint::new(20.0, 1.0), NSSize::new(18.0, 18.0)),
            target,
            sel!(rowDeleteClicked:),
            row as isize,
        );
        unsafe {
            actions_view.addSubview(&pin_btn);
            actions_view.addSubview(&del_btn);
            actions_view.setAutoresizingMask(NSAutoresizingMaskOptions::NSViewMinXMargin);
            actions_view.setHidden(true);
            cell.addSubview(&actions_view);
        }
        cell.ivars()
            .actions_ptr
            .set(Retained::as_ptr(&actions_view) as usize);
        cell.ivars()
            .pin_btn_ptr
            .set(Retained::as_ptr(&pin_btn) as usize);
        cell.ivars()
            .del_btn_ptr
            .set(Retained::as_ptr(&del_btn) as usize);

        let pin_lbl = make_label(
            mtm,
            "",
            NSRect::new(NSPoint::new(0.0, 6.0), NSSize::new(14.0, 16.0)),
            11.0,
            &pin_col,
        );
        unsafe {
            pin_lbl.setStringValue(ns_string!("★"));
            pin_lbl.setAlignment(NSTextAlignment::Center);
            pin_lbl.setAutoresizingMask(NSAutoresizingMaskOptions::NSViewMinXMargin);
            pin_lbl.setHidden(true);
            cell.addSubview(&pin_lbl);
        }
        cell.ivars()
            .pin_lbl_ptr
            .set(Retained::as_ptr(&pin_lbl) as usize);

        let tag_lbl = make_label(
            mtm,
            "",
            NSRect::new(NSPoint::new(0.0, 6.0), NSSize::new(40.0, 15.0)),
            9.5,
            &ter_col,
        );
        unsafe {
            tag_lbl.setAlignment(NSTextAlignment::Right);
            tag_lbl.setAutoresizingMask(NSAutoresizingMaskOptions::NSViewMinXMargin);
            tag_lbl.setHidden(true);
            cell.addSubview(&tag_lbl);
        }
        cell.ivars()
            .tag_lbl_ptr
            .set(Retained::as_ptr(&tag_lbl) as usize);

        let dev_lbl = make_label(
            mtm,
            "",
            NSRect::new(NSPoint::new(0.0, 6.0), NSSize::new(40.0, 16.0)),
            10.0,
            &sec_col,
        );
        unsafe {
            dev_lbl.setAlignment(NSTextAlignment::Center);
            dev_lbl.setAutoresizingMask(NSAutoresizingMaskOptions::NSViewMinXMargin);
            dev_lbl.setHidden(true);
            cell.addSubview(&dev_lbl);
        }
        cell.ivars()
            .dev_lbl_ptr
            .set(Retained::as_ptr(&dev_lbl) as usize);

        let preview_lbl = make_label(
            mtm,
            "",
            NSRect::new(NSPoint::new(8.0, 5.0), NSSize::new(200.0, 18.0)),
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
        cell.ivars()
            .preview_lbl_ptr
            .set(Retained::as_ptr(&preview_lbl) as usize);

        let badge_lbl = make_label(
            mtm,
            "",
            NSRect::new(NSPoint::new(8.0, 0.0), NSSize::new(140.0, 15.0)),
            10.0,
            &sec_col,
        );
        badge_lbl.setHidden(true);
        unsafe { cell.addSubview(&badge_lbl) };
        cell.ivars()
            .badge_lbl_ptr
            .set(Retained::as_ptr(&badge_lbl) as usize);

        let age_lbl = make_label(
            mtm,
            "",
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(90.0, 15.0)),
            10.0,
            &ter_col,
        );
        unsafe {
            age_lbl.setAlignment(NSTextAlignment::Right);
            age_lbl.setAutoresizingMask(NSAutoresizingMaskOptions::NSViewMinXMargin);
            age_lbl.setHidden(true);
            cell.addSubview(&age_lbl);
        }
        cell.ivars()
            .age_lbl_ptr
            .set(Retained::as_ptr(&age_lbl) as usize);

        let img_preview: Retained<NSImageView> = unsafe {
            msg_send_id![
                mtm.alloc::<NSImageView>(),
                initWithFrame: NSRect::new(NSPoint::new(8.0, 22.0), NSSize::new(200.0, 80.0))
            ]
        };
        unsafe {
            let _: () = msg_send![&img_preview, setImageScaling: 0_usize];
            img_preview.setAutoresizingMask(NSAutoresizingMaskOptions::NSViewWidthSizable);
            img_preview.setHidden(true);
            cell.addSubview(&img_preview);
        }
        cell.ivars()
            .img_preview_ptr
            .set(Retained::as_ptr(&img_preview) as usize);

        let body_lbl = make_label(
            mtm,
            "",
            NSRect::new(NSPoint::new(8.0, 24.0), NSSize::new(200.0, 76.0)),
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
            body_lbl.setHidden(true);
            cell.addSubview(&body_lbl);
        }
        cell.ivars()
            .body_lbl_ptr
            .set(Retained::as_ptr(&body_lbl) as usize);

        let paste_hint = make_label(
            mtm,
            "",
            NSRect::new(NSPoint::new(0.0, 6.0), NSSize::new(140.0, 14.0)),
            10.0,
            &ter_col,
        );
        unsafe {
            paste_hint.setStringValue(ns_string!("Press Enter to paste"));
            paste_hint.setAlignment(NSTextAlignment::Right);
            paste_hint.setAutoresizingMask(NSAutoresizingMaskOptions::NSViewMinXMargin);
            paste_hint.setHidden(true);
            cell.addSubview(&paste_hint);
        }
        cell.ivars()
            .paste_hint_ptr
            .set(Retained::as_ptr(&paste_hint) as usize);

        cell
    }
}

fn shortcut_hint_ns(row_idx: usize) -> &'static NSString {
    match row_idx {
        0 => ns_string!("⌘1"),
        1 => ns_string!("⌘2"),
        2 => ns_string!("⌘3"),
        3 => ns_string!("⌘4"),
        4 => ns_string!("⌘5"),
        5 => ns_string!("⌘6"),
        6 => ns_string!("⌘7"),
        7 => ns_string!("⌘8"),
        8 => ns_string!("⌘9"),
        _ => ns_string!(""),
    }
}

fn badge_label_ns(badge: &ContentBadge) -> &'static NSString {
    match badge {
        ContentBadge::Plain => ns_string!("Plain Text"),
        ContentBadge::Url => ns_string!("URL"),
        ContentBadge::Color(_) => ns_string!("Color"),
        ContentBadge::Json => ns_string!("JSON"),
        ContentBadge::Multiline(_) => ns_string!("Multiline"),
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
                let is_light = st.glass_theme == "light_popover";
                if let Some(panel) = st.platform.panel() {
                    let size = panel.frame().size;
                    if size.width >= MIN_PANEL_WIDTH && size.height >= MIN_PANEL_HEIGHT {
                        st.picker_size = (size.width, size.height);
                    }
                }
                st.platform.refresh_root_glass_rim(is_light);
                if st.search_field_ptr != 0 {
                    let sf = unsafe { &*(st.search_field_ptr as *const NSView) };
                    unsafe { style_search_field_layer(sf, is_light) };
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
                    let (is_dev, is_join, is_excluded) = {
                        let st = self.ivars().state.borrow();
                        (
                            ctrl_ptr == st.settings.device_name_field_ptr,
                            ctrl_ptr == st.settings.join_code_field_ptr,
                            ctrl_ptr == st.settings.excluded_app_field_ptr,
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
                    if is_excluded {
                        self.add_excluded_app_from_input();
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
            if command_selector == sel!(moveUpAndModifySelection:) {
                self.move_and_toggle_queue(-1);
                return Bool::YES;
            }
            if command_selector == sel!(moveDownAndModifySelection:) {
                self.move_and_toggle_queue(1);
                return Bool::YES;
            }
            if command_selector == sel!(insertNewline:) {
                self.activate_selected();
                return Bool::YES;
            }
            Bool::NO
        }

        #[method(textView:doCommandBySelector:)]
        fn text_view_do_command(
            &self,
            _text_view: &NSObject,
            command_selector: Sel,
        ) -> Bool {
            if command_selector == sel!(cancelOperation:)
                && self.ivars().state.borrow().interaction.is_editing()
            {
                self.cancel_inline_edit();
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

        #[method(deferredIdlePurge:)]
        fn deferred_idle_purge(&self, _timer: Option<&NSTimer>) {
            let should_reclaim = autoreleasepool(|_| {
                let (should_reclaim, tv_ptr) = {
                    let mut st = self.ivars().state.borrow_mut();
                    st.pending_purge_timer = None;
                    if !st.panel_visible && !st.show_preferences {
                        st.thumb_cache.clear();
                        st.thumb_cache.shrink_to_fit();
                        st.picker.clear_for_idle();
                        st.store.checkpoint_wal_passive();
                        (true, st.table_view_ptr)
                    } else {
                        (false, 0)
                    }
                };
                if tv_ptr != 0 {
                    let tv = unsafe { &*(tv_ptr as *const NSTableView) };
                    unsafe { tv.reloadData() };
                }
                should_reclaim
            });
            if should_reclaim {
                unsafe {
                    let _ = NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(
                        0.2,
                        self,
                        sel!(reclaimIdleMemoryAfterDrain:),
                        None,
                        false,
                    );
                }
            }
        }

        #[method(reclaimIdleMemoryAfterDrain:)]
        fn reclaim_idle_memory_after_drain(&self, _timer: Option<&NSTimer>) {
            autoreleasepool(|_| {
                let still_idle = {
                    let st = self.ivars().state.borrow();
                    !st.panel_visible && !st.show_preferences
                };
                if still_idle {
                    reclaim_idle_memory();
                }
            });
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
            {
                let mut st = self.ivars().state.borrow_mut();
                st.config.auto_paste = enabled;
                st.config.paste_automatically = enabled;
                let _ = st.store.save_bool_config("auto_paste", enabled);
                let _ = st.store.save_bool_config("paste_automatically", enabled);
            }
            if enabled {
                let _ = request_accessibility_prompt();
            }
            if let Some(mtm) = MainThreadMarker::new() {
                self.ivars().state.borrow_mut().sync_prefs_controls(mtm);
            }
            MacOsUiState::reload_table_ui(&self.ivars().state);
        }

        #[method(toggleUseKeychain:)]
        fn toggle_use_keychain(&self, sender: Option<&AnyObject>) {
            let Some(obj) = sender else { return };
            let sw = unsafe { &*(obj as *const AnyObject as *const NSSwitch) };
            let enabled = unsafe { sw.state() } != 0;
            let db_dir = match default_db_path() {
                Ok(p) => p
                    .parent()
                    .map(std::path::Path::to_path_buf)
                    .unwrap_or_else(|| std::path::PathBuf::from(".")),
                Err(e) => {
                    unsafe { sw.setState(if enabled { 0 } else { 1 }) };
                    show_keychain_error_alert(&e);
                    return;
                }
            };
            let migration_result = if enabled {
                crate::storage::keystore::migrate_key_to_keychain(&db_dir)
            } else {
                crate::storage::keystore::migrate_key_to_local_file(&db_dir)
            };
            match migration_result {
                Ok(()) => {
                    let mut st = self.ivars().state.borrow_mut();
                    st.config.use_keychain = enabled;
                    let _ = st.store.save_bool_config("use_keychain", enabled);
                }
                Err(err) => {
                    unsafe { sw.setState(if enabled { 0 } else { 1 }) };
                    show_keychain_error_alert(&err);
                }
            }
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
            if st.search_field_ptr != 0 {
                let sf = unsafe { &*(st.search_field_ptr as *const NSView) };
                unsafe { style_search_field_layer(sf, theme == "light_popover") };
            }
            for sep_ptr in [st.header_sep_ptr, st.footer_sep_ptr] {
                if sep_ptr != 0 {
                    let sep = unsafe { &*(sep_ptr as *const NSView) };
                    unsafe { apply_glass_hairline(sep, theme == "light_popover") };
                }
            }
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

        #[method(addExcludedAppClicked:)]
        fn add_excluded_app_clicked(&self, _sender: Option<&AnyObject>) {
            self.add_excluded_app_from_input();
        }

        #[method(removeExcludedAppClicked:)]
        fn remove_excluded_app_clicked(&self, sender: Option<&AnyObject>) {
            let Some(obj) = sender else { return };
            let btn = unsafe { &*(obj as *const AnyObject as *const NSButton) };
            let idx = unsafe { btn.tag() } as usize;
            let mtm = MainThreadMarker::from(self);
            let mut st = self.ivars().state.borrow_mut();
            if idx < st.config.excluded_apps.len() {
                st.config.excluded_apps.remove(idx);
                let _ = st.store.save_excluded_apps(&st.config.excluded_apps);
                if let Some(ref watcher) = st.watcher {
                    watcher.set_excluded_apps(st.config.excluded_apps.clone());
                }
                st.rebuild_excluded_apps_list(mtm);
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

        #[method(blipHandleFlagsChanged:)]
        fn blip_handle_flags_changed(&self, event: &NSEvent) {
            let flags = unsafe { event.modifierFlags() };
            let cmd_held = flags.contains(NSEventModifierFlags::NSEventModifierFlagCommand);
            let shift_held = flags.contains(NSEventModifierFlags::NSEventModifierFlagShift);
            if !(cmd_held && shift_held) {
                self.handle_cycle_modifiers_released();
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

            if has_cmd
                && key_code == 14
                && !self.ivars().state.borrow().interaction.is_editing()
                && !self.ivars().state.borrow().interaction.is_cycling()
            {
                self.start_inline_edit();
                return Bool::YES;
            }

            if has_cmd
                && (key_code == 36 || key_code == 76)
                && self.ivars().state.borrow().interaction.is_editing()
            {
                self.commit_inline_edit_and_paste();
                return Bool::YES;
            }

            if self.ivars().state.borrow().interaction.is_editing() {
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
        let width = table_view.bounds().size.width.max(280.0);
        let controller_ptr = (self as *const Self) as usize;
        let reused: Option<Retained<NSView>> = unsafe {
            msg_send_id![table_view, makeViewWithIdentifier: ns_string!("blip_row"), owner: self]
        };
        let cell = match reused.and_then(|v| {
            let is_row: Bool = unsafe { msg_send![&*v, isKindOfClass: BlipRowView::class()] };
            if is_row.as_bool() {
                Some(unsafe { Retained::cast::<BlipRowView>(v) })
            } else {
                None
            }
        }) {
            Some(existing) => existing,
            None => BlipRowView::new_pooled(
                mtm,
                NSRect::new(
                    NSPoint::new(0.0, 0.0),
                    NSSize::new(width, COMPACT_ROW_HEIGHT),
                ),
                row_idx,
                controller_ptr,
                self,
            ),
        };

        {
            let mut st = self.ivars().state.borrow_mut();
            let MacOsUiState {
                ref picker,
                ref interaction,
                ref store,
                ref pinned_hashes,
                ref mut thumb_cache,
                ref glass_theme,
                ref config,
                hover_accordion,
                hovered_row,
                ..
            } = *st;
            let is_light = glass_theme == "light_popover";
            let is_expanded = hover_accordion && hovered_row == Some(row_idx);
            let is_selected = picker.selected_index() == row_idx;
            let (_, entry) = picker.filtered_entries().nth(row_idx)?;
            let queue_pos = interaction.queue_position(entry.id);
            let is_image = entry.is_image;
            let is_pinned = pinned_hashes.contains(&entry.content_hash);
            let thumb_img = if is_image {
                load_or_cache_thumb(thumb_cache, store, entry.id)
            } else {
                None
            };

            let height = if is_expanded {
                EXPANDED_ROW_HEIGHT
            } else {
                COMPACT_ROW_HEIGHT
            };
            cell.ivars().row_index.set(row_idx);
            cell.ivars().controller_ptr.set(controller_ptr);
            unsafe {
                cell.setFrame(NSRect::new(
                    NSPoint::new(0.0, 0.0),
                    NSSize::new(width, height),
                ));
                if is_expanded || is_selected {
                    cell.setWantsLayer(true);
                    let bg = if is_light {
                        NSColor::colorWithCalibratedWhite_alpha(1.0, 0.55)
                    } else {
                        NSColor::colorWithCalibratedWhite_alpha(1.0, 0.09)
                    };
                    let layer: Option<Retained<AnyObject>> = msg_send_id![&*cell, layer];
                    if let Some(layer) = layer {
                        let cg_color: *const c_void = msg_send![&bg, CGColor];
                        let _: () = msg_send![&layer, setBackgroundColor: cg_color];
                        let _: () = msg_send![&layer, setCornerRadius: 12.0_f64];
                        let _: () = msg_send![&layer, setCornerCurve: ns_string!("continuous")];
                        let _: () = msg_send![&layer, setBorderWidth: 0.0_f64];
                        apply_diagonal_glass_rim(
                            &layer,
                            NSRect::new(NSPoint::ZERO, NSSize::new(width, height)),
                            12.0,
                            is_light,
                        );
                    }
                } else {
                    let layer: Option<Retained<AnyObject>> = msg_send_id![&*cell, layer];
                    if let Some(layer) = layer {
                        remove_diagonal_glass_rim(&layer);
                        let clear: *const c_void = core::ptr::null();
                        let _: () = msg_send![&layer, setBackgroundColor: clear];
                        let _: () = msg_send![&layer, setBorderWidth: 0.0_f64];
                    }
                    cell.setWantsLayer(false);
                }
            }

            let badge = classify_content(&entry.content);
            let mut left_x = 8.0_f64;
            let top_y = height - COMPACT_ROW_HEIGHT;

            let thumb_view = unsafe { &*(cell.ivars().thumb_ptr.get() as *const NSImageView) };
            let swatch = unsafe { &*(cell.ivars().swatch_ptr.get() as *const NSView) };
            if is_image {
                swatch.setHidden(true);
                if let Some(ref img) = thumb_img {
                    unsafe {
                        thumb_view.setImage(Some(img));
                        thumb_view.setFrame(NSRect::new(
                            NSPoint::new(left_x, top_y + 4.0),
                            NSSize::new(20.0, 20.0),
                        ));
                    }
                    thumb_view.setHidden(false);
                } else {
                    unsafe { thumb_view.setImage(None) };
                    thumb_view.setHidden(true);
                }
                left_x += 26.0;
            } else {
                unsafe { thumb_view.setImage(None) };
                thumb_view.setHidden(true);
                if let ContentBadge::Color(c) = badge {
                    unsafe {
                        swatch.setFrame(NSRect::new(
                            NSPoint::new(left_x, top_y + 9.0),
                            NSSize::new(10.0, 10.0),
                        ));
                        let ns_col = NSColor::colorWithCalibratedRed_green_blue_alpha(
                            f64::from(c.0) / 255.0,
                            f64::from(c.1) / 255.0,
                            f64::from(c.2) / 255.0,
                            f64::from(c.3) / 255.0,
                        );
                        let layer: Option<Retained<AnyObject>> = msg_send_id![swatch, layer];
                        if let Some(layer) = layer {
                            let cg_color: *const c_void = msg_send![&ns_col, CGColor];
                            let _: () = msg_send![&layer, setBackgroundColor: cg_color];
                        }
                    }
                    swatch.setHidden(false);
                    left_x += 16.0;
                } else {
                    swatch.setHidden(true);
                }
            }

            let mut right_x = width - 8.0;
            let hint_lbl = unsafe { &*(cell.ivars().hint_ptr.get() as *const NSTextField) };
            if let Some(pos) = queue_pos {
                let hint_w = 28.0;
                right_x -= hint_w;
                unsafe {
                    hint_lbl.setStringValue(&NSString::from_str(&format!("#{}", pos + 1)));
                    hint_lbl.setFrame(NSRect::new(
                        NSPoint::new(right_x, top_y + 6.0),
                        NSSize::new(hint_w, 16.0),
                    ));
                }
                hint_lbl.setHidden(false);
                right_x -= 4.0;
            } else if row_idx < 9 {
                let hint_w = 28.0;
                right_x -= hint_w;
                unsafe {
                    hint_lbl.setStringValue(shortcut_hint_ns(row_idx));
                    hint_lbl.setFrame(NSRect::new(
                        NSPoint::new(right_x, top_y + 6.0),
                        NSSize::new(hint_w, 16.0),
                    ));
                }
                hint_lbl.setHidden(false);
                right_x -= 4.0;
            } else {
                hint_lbl.setHidden(true);
            }

            let actions_w = 38.0;
            let actions_view = unsafe { &*(cell.ivars().actions_ptr.get() as *const NSView) };
            let pin_btn = unsafe { &*(cell.ivars().pin_btn_ptr.get() as *const NSButton) };
            let del_btn = unsafe { &*(cell.ivars().del_btn_ptr.get() as *const NSButton) };
            unsafe {
                actions_view.setFrame(NSRect::new(
                    NSPoint::new(right_x - actions_w, top_y + 4.0),
                    NSSize::new(actions_w, 20.0),
                ));
                pin_btn.setTag(row_idx as isize);
                del_btn.setTag(row_idx as isize);
                if cell.ivars().cached_pin_icon.get() != Some(is_pinned) {
                    let sym = if is_pinned {
                        ns_string!("pin.fill")
                    } else {
                        ns_string!("pin")
                    };
                    if let Some(img) =
                        NSImage::imageWithSystemSymbolName_accessibilityDescription(sym, None)
                    {
                        img.setTemplate(true);
                        pin_btn.setImage(Some(&img));
                    }
                    cell.ivars().cached_pin_icon.set(Some(is_pinned));
                }
            }
            actions_view.setHidden(!is_expanded);
            if is_expanded {
                right_x -= actions_w + 4.0;
            }

            let pin_lbl = unsafe { &*(cell.ivars().pin_lbl_ptr.get() as *const NSTextField) };
            if is_pinned {
                let pin_w = 14.0;
                right_x -= pin_w;
                unsafe {
                    pin_lbl.setFrame(NSRect::new(
                        NSPoint::new(right_x, top_y + 6.0),
                        NSSize::new(pin_w, 16.0),
                    ));
                }
                pin_lbl.setHidden(false);
                right_x -= 4.0;
            } else {
                pin_lbl.setHidden(true);
            }

            let tag_lbl = unsafe { &*(cell.ivars().tag_lbl_ptr.get() as *const NSTextField) };
            if !is_image && !matches!(badge, ContentBadge::Plain | ContentBadge::Color(_)) {
                let tag_str = badge.label();
                let tag_w = (tag_str.chars().count() as f64 * 6.0 + 8.0).min(62.0);
                right_x -= tag_w;
                unsafe {
                    tag_lbl.setStringValue(badge_label_ns(&badge));
                    tag_lbl.setFrame(NSRect::new(
                        NSPoint::new(right_x, top_y + 6.0),
                        NSSize::new(tag_w, 15.0),
                    ));
                }
                tag_lbl.setHidden(false);
                right_x -= 4.0;
            } else {
                tag_lbl.setHidden(true);
            }

            let dev_lbl = unsafe { &*(cell.ivars().dev_lbl_ptr.get() as *const NSTextField) };
            let custom_dev = entry.source_device.as_deref().filter(|s| !s.is_empty());
            let is_remote_fallback =
                custom_dev.is_none() && entry.origin == EntryOrigin::Remote.as_str();
            if custom_dev.is_some() || is_remote_fallback {
                let char_len = custom_dev.map_or(3, |s| s.chars().count());
                let pill_w = (char_len as f64 * 6.5 + 10.0).min(68.0);
                right_x -= pill_w;
                unsafe {
                    match custom_dev {
                        Some(dev) => dev_lbl.setStringValue(&NSString::from_str(dev)),
                        None => dev_lbl.setStringValue(ns_string!("LAN")),
                    }
                    dev_lbl.setFrame(NSRect::new(
                        NSPoint::new(right_x, top_y + 6.0),
                        NSSize::new(pill_w, 16.0),
                    ));
                }
                dev_lbl.setHidden(false);
                right_x -= 4.0;
            } else {
                dev_lbl.setHidden(true);
            }

            let preview_lbl =
                unsafe { &*(cell.ivars().preview_lbl_ptr.get() as *const NSTextField) };
            let preview_w = (right_x - left_x).max(40.0);
            unsafe {
                if is_image {
                    let text = format!("Image · {}×{} PNG", entry.image_width, entry.image_height);
                    preview_lbl.setStringValue(&NSString::from_str(&text));
                } else {
                    let preview = single_line_preview(&entry.content, 64);
                    preview_lbl.setStringValue(&NSString::from_str(&preview));
                }
                preview_lbl.setFrame(NSRect::new(
                    NSPoint::new(left_x, top_y + 5.0),
                    NSSize::new(preview_w, 18.0),
                ));
            }

            let badge_lbl = unsafe { &*(cell.ivars().badge_lbl_ptr.get() as *const NSTextField) };
            let age_lbl = unsafe { &*(cell.ivars().age_lbl_ptr.get() as *const NSTextField) };
            let img_preview =
                unsafe { &*(cell.ivars().img_preview_ptr.get() as *const NSImageView) };
            let body_lbl = unsafe { &*(cell.ivars().body_lbl_ptr.get() as *const NSTextField) };
            let paste_hint = unsafe { &*(cell.ivars().paste_hint_ptr.get() as *const NSTextField) };

            if is_expanded {
                unsafe {
                    if is_image {
                        let meta_label =
                            format!("Image · {}×{}", entry.image_width, entry.image_height);
                        badge_lbl.setStringValue(&NSString::from_str(&meta_label));
                    } else {
                        badge_lbl.setStringValue(badge_label_ns(&badge));
                    }
                    badge_lbl.setFrame(NSRect::new(
                        NSPoint::new(8.0, top_y - 20.0),
                        NSSize::new(140.0, 15.0),
                    ));
                    let age = format_relative_age(now_epoch_ms(), entry.copied_at_ms);
                    age_lbl.setStringValue(&NSString::from_str(&age));
                    age_lbl.setFrame(NSRect::new(
                        NSPoint::new(width - 98.0, top_y - 20.0),
                        NSSize::new(90.0, 15.0),
                    ));
                    paste_hint
                        .setStringValue(&NSString::from_str(footer_action_hint(config.auto_paste)));
                    paste_hint.setFrame(NSRect::new(
                        NSPoint::new(width - 148.0, 6.0),
                        NSSize::new(140.0, 14.0),
                    ));
                }
                badge_lbl.setHidden(false);
                age_lbl.setHidden(false);
                paste_hint.setHidden(false);

                if is_image {
                    body_lbl.setHidden(true);
                    if let Some(ref img) = thumb_img {
                        unsafe {
                            img_preview.setImage(Some(img));
                            img_preview.setFrame(NSRect::new(
                                NSPoint::new(8.0, 22.0),
                                NSSize::new((width - 16.0).max(40.0), (top_y - 44.0).max(20.0)),
                            ));
                        }
                        img_preview.setHidden(false);
                    } else {
                        unsafe { img_preview.setImage(None) };
                        img_preview.setHidden(true);
                    }
                } else {
                    unsafe { img_preview.setImage(None) };
                    img_preview.setHidden(true);
                    let body_preview = preview_body_text(&entry.content);
                    unsafe {
                        body_lbl.setStringValue(&NSString::from_str(&body_preview));
                        body_lbl.setFrame(NSRect::new(
                            NSPoint::new(8.0, 24.0),
                            NSSize::new((width - 16.0).max(40.0), (top_y - 46.0).max(20.0)),
                        ));
                    }
                    body_lbl.setHidden(false);
                }
            } else {
                badge_lbl.setHidden(true);
                age_lbl.setHidden(true);
                unsafe { img_preview.setImage(None) };
                img_preview.setHidden(true);
                body_lbl.setHidden(true);
                paste_hint.setHidden(true);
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

    fn schedule_deferred_purge(&self) {
        let mut st = self.ivars().state.borrow_mut();
        st.cancel_pending_purge();
        let timer = unsafe {
            NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(
                45.0,
                self,
                sel!(deferredIdlePurge:),
                None,
                false,
            )
        };
        unsafe { timer.setTolerance(5.0) };
        st.pending_purge_timer = Some(timer);
    }

    fn set_preferences_open(&self, open: bool) {
        self.cancel_shortcut_recording();
        let mtm = MainThreadMarker::from(self);
        let platform_pre = Arc::clone(&self.ivars().state.borrow().platform);
        if let Some(panel) = platform_pre.panel() {
            let _ = panel.makeFirstResponder(None);
        }
        let (platform, (w, h), search_ptr, needs_build, hotkey_display) = {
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
            if open {
                st.cancel_pending_purge();
            } else {
                st.settings.teardown();
            }
            st.apply_panel_min_size();
            let needs_build = open && st.settings.prefs_scroll_ptr == 0;
            let hotkey_display = if needs_build {
                st.hotkey_rebinder
                    .as_ref()
                    .map(|r| format_hotkey_display(r.current_hotkey()))
                    .unwrap_or_else(|| format_hotkey_display(default_hotkey()))
            } else {
                String::new()
            };
            (
                Arc::clone(&st.platform),
                st.active_panel_size(),
                st.search_field_ptr,
                needs_build,
                hotkey_display,
            )
        };
        platform.reclamp_to_screen(w as f32, h as f32);
        if needs_build {
            if let Some(panel) = platform.panel() {
                if let Some(content_view) = panel.contentView() {
                    let cv_size = content_view.bounds().size;
                    let built = build_settings_ui(
                        mtm,
                        &content_view,
                        self,
                        cv_size.width,
                        cv_size.height,
                        HEADER_HEIGHT,
                        &hotkey_display,
                    );
                    self.ivars().state.borrow_mut().settings = built;
                }
            }
        }
        MacOsUiState::sync_view_mode_visibility_ui(&self.ivars().state, mtm);
        if !open {
            if search_ptr != 0 {
                let sf = unsafe { &*(search_ptr as *const NSTextField) };
                if let Some(panel) = platform.panel() {
                    let _ = panel.makeFirstResponder(Some(sf));
                }
            }
            self.schedule_deferred_purge();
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
            let ((platform, (w, h), search_ptr), needs_table_reload) = {
                let mut st = self.ivars().state.borrow_mut();
                st.cancel_pending_purge();
                st.panel_visible = true;
                st.show_preferences = false;
                st.hovered_row = None;
                st.picker.set_selected(0);
                let query = st.query.clone();
                let current_rev = HISTORY_REVISION.load(Ordering::Acquire);
                let skip_reload = query.trim().is_empty()
                    && st.last_loaded_revision == current_rev
                    && st.picker.has_entries();
                if !skip_reload {
                    let MacOsUiState { picker, store, .. } = &mut *st;
                    let _ = picker.load_from_store(store, &query);
                    st.last_loaded_revision = current_rev;
                }
                (
                    (
                        Arc::clone(&st.platform),
                        st.active_panel_size(),
                        st.search_field_ptr,
                    ),
                    !skip_reload,
                )
            };
            if needs_table_reload {
                MacOsUiState::reload_table_ui(&self.ivars().state);
            }
            platform.show_near_cursor(w as f32, h as f32, 1.0);
            if search_ptr != 0 {
                let sf = unsafe { &*(search_ptr as *const NSTextField) };
                if let Some(panel) = platform.panel() {
                    let _ = panel.makeFirstResponder(Some(sf));
                }
            }
            self.process_pending_cycle_taps();
        } else if !should_show && already_visible {
            self.hide_panel(true);
        }
    }

    fn process_pending_cycle_taps(&self) {
        let taps = self.ivars().state.borrow().visibility.take_cycle_taps();
        if taps == 0 {
            return;
        }
        let (tv_ptr, idx) = {
            let mut st = self.ivars().state.borrow_mut();
            let count = st.picker.filtered_len();
            let mut remaining = taps;
            if !st.interaction.is_cycling() {
                st.interaction.start_cycling();
                remaining = remaining.saturating_sub(1);
            }
            let mut idx = match st.interaction.mode {
                crate::picker::PopupMode::Cycling { index, .. } => index,
                crate::picker::PopupMode::Normal => 0,
            };
            for _ in 0..remaining {
                idx = st.interaction.step_cycle(count);
            }
            st.picker.set_selected_index(idx);
            (
                if count > 0 { st.table_view_ptr } else { 0 },
                st.picker.selected_index().min(count.saturating_sub(1)),
            )
        };
        if tv_ptr != 0 {
            let tv = unsafe { &*(tv_ptr as *const NSTableView) };
            unsafe {
                tv.reloadData();
                let index_set = NSIndexSet::indexSetWithIndex(idx);
                tv.selectRowIndexes_byExtendingSelection(&index_set, false);
                tv.scrollRowToVisible(idx as isize);
            }
        }
        let flags: NSEventModifierFlags = unsafe { msg_send![class!(NSEvent), modifierFlags] };
        let cmd_held = flags.contains(NSEventModifierFlags::NSEventModifierFlagCommand);
        let shift_held = flags.contains(NSEventModifierFlags::NSEventModifierFlagShift);
        if !(cmd_held && shift_held) {
            self.handle_cycle_modifiers_released();
        }
    }

    fn handle_cycle_modifiers_released(&self) {
        let outcome = self
            .ivars()
            .state
            .borrow_mut()
            .interaction
            .on_cycle_modifiers_released();
        match outcome {
            CycleReleaseOutcome::Noop | CycleReleaseOutcome::StayOpenNormal => {}
            CycleReleaseOutcome::PasteIndex(idx) => {
                {
                    let mut st = self.ivars().state.borrow_mut();
                    st.picker.set_selected_index(idx);
                }
                self.activate_selected();
            }
        }
    }

    fn reload_from_store(&self) {
        let resize_target = {
            let mut st = self.ivars().state.borrow_mut();
            let query = st.query.clone();
            let MacOsUiState { picker, store, .. } = &mut *st;
            let _ = picker.load_from_store(store, &query);
            st.last_loaded_revision = HISTORY_REVISION.load(Ordering::Acquire);
            st.panel_visible
                .then(|| (Arc::clone(&st.platform), st.active_panel_size()))
        };
        MacOsUiState::reload_table_ui(&self.ivars().state);
        if let Some((platform, (w, h))) = resize_target {
            platform.reclamp_to_screen(w as f32, h as f32);
        }
    }

    fn hide_panel(&self, restore_focus: bool) {
        objc2::rc::autoreleasepool(|_| {
            self.hide_panel_inner(restore_focus);
        });
    }

    fn hide_panel_inner(&self, restore_focus: bool) {
        let (platform, tv_ptr, edit_tv_ptr, edit_scroll_ptr, had_prefs, had_edit) = {
            let mut st = self.ivars().state.borrow_mut();
            let os_visible = st.platform.panel().is_some_and(|p| p.isVisible());
            if !st.panel_visible && !os_visible {
                return;
            }
            if let Some(panel) = st.platform.panel() {
                let _ = panel.makeFirstResponder(None);
                let size = panel.frame().size;
                if size.width >= MIN_PANEL_WIDTH && size.height >= MIN_PANEL_HEIGHT {
                    st.picker_size = (size.width, size.height);
                }
            }
            let had_prefs = st.show_preferences || st.settings.prefs_scroll_ptr != 0;
            let had_edit = st.interaction.is_editing();
            st.show_preferences = false;
            st.settings.teardown();
            st.panel_visible = false;
            st.hovered_row = None;
            st.thumb_cache.clear();
            st.thumb_cache.shrink_to_fit();
            st.interaction.reset();
            st.store.shrink_memory();
            st.visibility.dismiss();
            (
                Arc::clone(&st.platform),
                st.table_view_ptr,
                st.edit_text_view_ptr,
                st.edit_scroll_ptr,
                had_prefs,
                had_edit,
            )
        };
        if edit_tv_ptr != 0 {
            let etv = unsafe { &*(edit_tv_ptr as *const NSTextView) };
            unsafe { etv.setString(ns_string!("")) };
        }
        if edit_scroll_ptr != 0 {
            let es = unsafe { &*(edit_scroll_ptr as *const NSView) };
            es.setHidden(true);
        }
        if had_prefs || had_edit {
            if let Some(mtm) = MainThreadMarker::new() {
                MacOsUiState::sync_view_mode_visibility_ui(&self.ivars().state, mtm);
            }
        }
        let _ = platform.hide_and_restore_focus(restore_focus);
        if tv_ptr != 0 {
            let tv = unsafe { &*(tv_ptr as *const NSTableView) };
            unsafe { tv.reloadData() };
        }
        self.schedule_deferred_purge();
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

    fn move_and_toggle_queue(&self, delta: isize) {
        let (tv_ptr, idx) = {
            let mut st = self.ivars().state.borrow_mut();
            if st.interaction.is_cycling() {
                return;
            }
            st.picker.move_selection(delta);
            if let Some(entry_id) = st.picker.selected_entry().map(|e| e.id) {
                st.interaction.toggle_queue_id(entry_id);
            }
            let count = st.picker.filtered_len();
            (
                if count > 0 { st.table_view_ptr } else { 0 },
                st.picker.selected_index().min(count.saturating_sub(1)),
            )
        };
        if tv_ptr != 0 {
            let tv = unsafe { &*(tv_ptr as *const NSTableView) };
            unsafe {
                tv.reloadData();
                let index_set = NSIndexSet::indexSetWithIndex(idx);
                tv.selectRowIndexes_byExtendingSelection(&index_set, false);
                tv.scrollRowToVisible(idx as isize);
            }
        }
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
                tv.reloadData();
                let index_set = NSIndexSet::indexSetWithIndex(idx);
                tv.selectRowIndexes_byExtendingSelection(&index_set, false);
                tv.scrollRowToVisible(idx as isize);
            }
        }
        let flags: NSEventModifierFlags = unsafe { msg_send![class!(NSEvent), modifierFlags] };
        let cmd_held = flags.contains(NSEventModifierFlags::NSEventModifierFlagCommand);
        let shift_held = flags.contains(NSEventModifierFlags::NSEventModifierFlagShift);
        if !(cmd_held && shift_held) {
            self.handle_cycle_modifiers_released();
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

    fn clear_hovered_row_if_outside(&self, row: usize, win_pt: NSPoint) {
        let (is_current, tv_ptr) = {
            let st = self.ivars().state.borrow();
            (st.hovered_row == Some(row), st.table_view_ptr)
        };
        if !is_current {
            return;
        }
        if tv_ptr != 0 {
            let tv = unsafe { &*(tv_ptr as *const NSTableView) };
            let tv_pt = tv.convertPoint_fromView(win_pt, None);
            let target_row: NSInteger = unsafe { msg_send![tv, rowAtPoint: tv_pt] };
            let next_pt = NSPoint::new(tv_pt.x, tv_pt.y + 5.0);
            let gap_row: NSInteger = unsafe { msg_send![tv, rowAtPoint: next_pt] };
            if (target_row >= 0 && (target_row as usize) != row)
                || (gap_row >= 0 && (gap_row as usize) != row)
            {
                // Cursor moved onto another row (or across the 4pt gap); let its
                // mouseEntered: transition atomically so collapsing doesn't jump rows.
                return;
            }
        }
        self.set_hovered_row(None);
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

    fn add_excluded_app_from_input(&self) {
        let mtm = MainThreadMarker::from(self);
        let mut st = self.ivars().state.borrow_mut();
        if st.settings.excluded_app_field_ptr == 0 {
            return;
        }
        let tf = unsafe { &*(st.settings.excluded_app_field_ptr as *const NSTextField) };
        let raw = unsafe { tf.stringValue() }.to_string();
        let candidate = raw.trim().to_owned();
        if !candidate.is_empty()
            && !st
                .config
                .excluded_apps
                .iter()
                .any(|app| app.eq_ignore_ascii_case(&candidate))
        {
            st.config.excluded_apps.push(candidate);
            let _ = st.store.save_excluded_apps(&st.config.excluded_apps);
            if let Some(ref watcher) = st.watcher {
                watcher.set_excluded_apps(st.config.excluded_apps.clone());
            }
            st.rebuild_excluded_apps_list(mtm);
        }
        unsafe { tf.setStringValue(&NSString::from_str("")) };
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

    fn start_inline_edit(&self) {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let (platform, edit_tv_ptr, initial_text) = {
            let mut st = self.ivars().state.borrow_mut();
            let Some(entry) = st.picker.selected_entry().cloned() else {
                return;
            };
            if !st.interaction.try_start_edit_entry(&entry) {
                return;
            }
            (
                Arc::clone(&st.platform),
                st.edit_text_view_ptr,
                st.interaction.edit_buffer.clone(),
            )
        };
        if edit_tv_ptr != 0 {
            let etv = unsafe { &*(edit_tv_ptr as *const NSTextView) };
            unsafe { etv.setString(&NSString::from_str(&initial_text)) };
            MacOsUiState::sync_view_mode_visibility_ui(&self.ivars().state, mtm);
            if let Some(panel) = platform.panel() {
                let _ = panel.makeFirstResponder(Some(etv));
            }
        }
    }

    fn cancel_inline_edit(&self) {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let (platform, edit_tv_ptr, search_ptr) = {
            let mut st = self.ivars().state.borrow_mut();
            st.interaction.cancel_edit();
            (
                Arc::clone(&st.platform),
                st.edit_text_view_ptr,
                st.search_field_ptr,
            )
        };
        if edit_tv_ptr != 0 {
            let etv = unsafe { &*(edit_tv_ptr as *const NSTextView) };
            unsafe { etv.setString(ns_string!("")) };
        }
        MacOsUiState::sync_view_mode_visibility_ui(&self.ivars().state, mtm);
        MacOsUiState::reload_table_ui(&self.ivars().state);
        if search_ptr != 0 {
            let sf = unsafe { &*(search_ptr as *const NSTextField) };
            if let Some(panel) = platform.panel() {
                let _ = panel.makeFirstResponder(Some(sf));
            }
        }
    }

    fn commit_inline_edit_and_paste(&self) {
        let action = {
            let mut st = self.ivars().state.borrow_mut();
            let edit_tv_ptr = st.edit_text_view_ptr;
            let edited = if edit_tv_ptr != 0 {
                let etv = unsafe { &*(edit_tv_ptr as *const NSTextView) };
                let s = unsafe { etv.string() }.to_string();
                unsafe { etv.setString(ns_string!("")) };
                s
            } else {
                st.interaction.edit_buffer.clone()
            };
            st.interaction.cancel_edit();
            st.panel_visible = false;
            st.hovered_row = None;
            st.visibility.dismiss();
            if edited.is_empty() {
                let platform = Arc::clone(&st.platform);
                drop(st);
                let _ = platform.hide_and_restore_focus(true);
                if let Some(mtm) = MainThreadMarker::new() {
                    MacOsUiState::sync_view_mode_visibility_ui(&self.ivars().state, mtm);
                }
                return;
            }
            if st
                .store
                .insert_entry(&edited, now_epoch_ms(), EntryOrigin::Local)
                .is_ok()
            {
                bump_history_revision();
            }
            (
                edited,
                st.config.auto_paste,
                Arc::clone(&st.platform),
                Arc::clone(&st.suppression),
                Arc::clone(&st.paste_in_flight),
                st.table_view_ptr,
            )
        };
        if let Some(mtm) = MainThreadMarker::new() {
            MacOsUiState::sync_view_mode_visibility_ui(&self.ivars().state, mtm);
        }
        let (payload, paste_auto, platform, suppression, paste_in_flight, tv_ptr) = action;
        self.dispatch_text_paste(
            payload,
            paste_auto,
            platform,
            suppression,
            paste_in_flight,
            tv_ptr,
        );
    }

    fn dispatch_text_paste(
        &self,
        payload: String,
        paste_auto: bool,
        platform: Arc<MacOsPlatformWindow>,
        suppression: Arc<SuppressionRegistry>,
        paste_in_flight: Arc<AtomicBool>,
        tv_ptr: usize,
    ) {
        suppression.suppress_text(&payload);
        let _ = ArboardClipboardWriter.write_text(&payload);
        let restored = platform.hide_and_restore_focus(true);
        if tv_ptr != 0 {
            let tv = unsafe { &*(tv_ptr as *const NSTableView) };
            unsafe { tv.reloadData() };
        }
        let should_paste =
            paste_auto && should_synthesize_paste(paste_auto, restored, is_accessibility_trusted());
        if should_paste && !paste_in_flight.swap(true, Ordering::AcqRel) {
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
        self.schedule_deferred_purge();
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
            } else if !st.interaction.selected_queue.is_empty() {
                let joined = st
                    .picker
                    .build_multi_paste_payload(&st.interaction.selected_queue);
                st.interaction.reset();
                st.panel_visible = false;
                st.hovered_row = None;
                st.visibility.dismiss();
                let Some(payload) = joined else {
                    let platform = Arc::clone(&st.platform);
                    let tv_ptr = st.table_view_ptr;
                    drop(st);
                    let _ = platform.hide_and_restore_focus(true);
                    if tv_ptr != 0 {
                        let tv = unsafe { &*(tv_ptr as *const NSTableView) };
                        unsafe { tv.reloadData() };
                    }
                    return;
                };
                Some((
                    payload,
                    None,
                    st.config.auto_paste,
                    Arc::clone(&st.platform),
                    Arc::clone(&st.suppression),
                    Arc::clone(&st.paste_in_flight),
                    st.table_view_ptr,
                ))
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
                st.interaction.reset();
                st.panel_visible = false;
                st.hovered_row = None;
                st.visibility.dismiss();
                Some((
                    payload,
                    image_bytes,
                    st.config.auto_paste,
                    Arc::clone(&st.platform),
                    Arc::clone(&st.suppression),
                    Arc::clone(&st.paste_in_flight),
                    st.table_view_ptr,
                ))
            }
        };
        if open_prefs {
            self.set_preferences_open(true);
            return;
        }
        let Some((
            payload,
            image_bytes,
            paste_auto,
            platform,
            suppression,
            paste_in_flight,
            tv_ptr,
        )) = action
        else {
            MacOsUiState::reload_table_ui(&self.ivars().state);
            return;
        };

        if let Some(png_bytes) = image_bytes {
            suppression.suppress_bytes(&png_bytes);
            let _ = platform.hide_and_restore_focus(true);
            if tv_ptr != 0 {
                let tv = unsafe { &*(tv_ptr as *const NSTableView) };
                unsafe { tv.reloadData() };
            }
            autoreleasepool(|_| unsafe {
                let pb = objc2_app_kit::NSPasteboard::generalPasteboard();
                let next_count = pb.changeCount() + 1;
                suppression.suppress_change_count(next_count);
                pb.clearContents();
                let ns_data = objc2_foundation::NSData::with_bytes(&png_bytes);
                pb.setData_forType(Some(&ns_data), ns_string!("public.png"));
                suppression.suppress_change_count(pb.changeCount());
            });
            let should_paste =
                paste_auto && should_synthesize_paste(paste_auto, true, is_accessibility_trusted());
            if should_paste && !paste_in_flight.swap(true, Ordering::AcqRel) {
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
            self.schedule_deferred_purge();
            return;
        }
        self.dispatch_text_paste(
            payload,
            paste_auto,
            platform,
            suppression,
            paste_in_flight,
            tv_ptr,
        );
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

pub(crate) fn footer_action_hint(auto_paste: bool) -> &'static str {
    if auto_paste {
        "↵ Paste"
    } else {
        "↵ Copy"
    }
}

pub(crate) fn should_synthesize_paste(
    auto_paste: bool,
    focus_restored: bool,
    accessibility_trusted: bool,
) -> bool {
    auto_paste && focus_restored && accessibility_trusted
}

fn is_accessibility_trusted() -> bool {
    #[link(name = "ApplicationServices", kind = "framework")]
    extern "C" {
        fn AXIsProcessTrustedWithOptions(options: *const c_void) -> bool;
    }
    unsafe { AXIsProcessTrustedWithOptions(core::ptr::null()) }
}

fn request_accessibility_prompt() -> bool {
    #[link(name = "ApplicationServices", kind = "framework")]
    extern "C" {
        static kAXTrustedCheckOptionPrompt: *const c_void;
        fn AXIsProcessTrustedWithOptions(options: *const c_void) -> bool;
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        static kCFBooleanTrue: *const c_void;
        fn CFDictionaryCreate(
            allocator: *const c_void,
            keys: *const *const c_void,
            values: *const *const c_void,
            num_values: isize,
            key_callbacks: *const c_void,
            value_callbacks: *const c_void,
        ) -> *const c_void;
        fn CFRelease(cf: *const c_void);
    }
    unsafe {
        let keys = [kAXTrustedCheckOptionPrompt];
        let values = [kCFBooleanTrue];
        let dict = CFDictionaryCreate(
            core::ptr::null(),
            keys.as_ptr(),
            values.as_ptr(),
            1,
            core::ptr::null(),
            core::ptr::null(),
        );
        let trusted = AXIsProcessTrustedWithOptions(dict);
        if !dict.is_null() {
            CFRelease(dict);
        }
        trusted
    }
}

fn show_keychain_error_alert(message: &str) {
    let Some(alert_cls) = objc2::runtime::AnyClass::get("NSAlert") else {
        return;
    };
    unsafe {
        let alert: Retained<AnyObject> = msg_send_id![alert_cls, new];
        let _: () = msg_send![&alert, setMessageText: ns_string!("Keychain Migration Failed")];
        let _: () = msg_send![&alert, setInformativeText: &*NSString::from_str(message)];
        let _: isize = msg_send![&alert, runModal];
    }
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

fn preview_body_text(text: &str) -> std::borrow::Cow<'_, str> {
    const MAX_BYTES: usize = 512;
    const MAX_LINES: usize = 8;
    let mut line_count = 1usize;
    let mut cut_at: Option<usize> = None;
    for (idx, ch) in text.char_indices() {
        if idx + ch.len_utf8() > MAX_BYTES {
            cut_at = Some(idx);
            break;
        }
        if ch == '\n' {
            if line_count >= MAX_LINES {
                cut_at = Some(idx);
                break;
            }
            line_count += 1;
        }
    }
    match cut_at {
        None => std::borrow::Cow::Borrowed(text),
        Some(end) => {
            let mut out = String::with_capacity(end + 3);
            out.push_str(&text[..end]);
            out.push('…');
            std::borrow::Cow::Owned(out)
        }
    }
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
    pub watcher: Option<Arc<WatcherGuard>>,
    pub auto_launch_setter: Option<AutoLaunchSetter>,
    pub hotkey_rebinder: Option<Box<dyn HotkeyRebinder>>,
}

fn padded_text_field_cell_class() -> Option<&'static objc2::runtime::AnyClass> {
    if let Some(cls) = objc2::runtime::AnyClass::get("BlipPaddedTextFieldCell") {
        return Some(cls);
    }
    let super_cls = objc2::runtime::AnyClass::get("NSTextFieldCell")?;
    unsafe extern "C" fn drawing_rect_for_bounds(
        this: &AnyObject,
        _cmd: Sel,
        bounds: NSRect,
    ) -> NSRect {
        let super_cls = objc2::runtime::AnyClass::get("NSTextFieldCell").unwrap();
        let mut r: NSRect = msg_send![super(this, super_cls), drawingRectForBounds: bounds];
        r.origin.x += 8.0;
        r.origin.y += 1.5;
        r.size.width = (r.size.width - 16.0).max(10.0);
        r.size.height = (r.size.height - 1.5).max(10.0);
        r
    }
    unsafe extern "C" fn title_rect_for_bounds(
        this: &AnyObject,
        _cmd: Sel,
        bounds: NSRect,
    ) -> NSRect {
        let super_cls = objc2::runtime::AnyClass::get("NSTextFieldCell").unwrap();
        let mut r: NSRect = msg_send![super(this, super_cls), titleRectForBounds: bounds];
        r.origin.x += 8.0;
        r.origin.y += 1.5;
        r.size.width = (r.size.width - 16.0).max(10.0);
        r.size.height = (r.size.height - 1.5).max(10.0);
        r
    }
    unsafe extern "C" fn draw_interior_with_frame(
        this: &AnyObject,
        _cmd: Sel,
        mut cell_frame: NSRect,
        control_view: *const AnyObject,
    ) {
        let super_cls = objc2::runtime::AnyClass::get("NSTextFieldCell").unwrap();
        cell_frame.origin.x += 8.0;
        cell_frame.origin.y += 1.5;
        cell_frame.size.width = (cell_frame.size.width - 16.0).max(10.0);
        cell_frame.size.height = (cell_frame.size.height - 1.5).max(10.0);
        let _: () = msg_send![
            super(this, super_cls),
            drawInteriorWithFrame: cell_frame,
            inView: control_view
        ];
    }
    unsafe extern "C" fn edit_with_frame(
        this: &AnyObject,
        _cmd: Sel,
        mut rect: NSRect,
        control_view: *const AnyObject,
        text_obj: *const AnyObject,
        delegate: *const AnyObject,
        event: *const AnyObject,
    ) {
        let super_cls = objc2::runtime::AnyClass::get("NSTextFieldCell").unwrap();
        rect.origin.x += 8.0;
        rect.origin.y += 1.5;
        rect.size.width = (rect.size.width - 16.0).max(10.0);
        rect.size.height = (rect.size.height - 1.5).max(10.0);
        let _: () = msg_send![
            super(this, super_cls),
            editWithFrame: rect,
            inView: control_view,
            editor: text_obj,
            delegate: delegate,
            event: event
        ];
    }
    unsafe extern "C" fn select_with_frame(
        this: &AnyObject,
        _cmd: Sel,
        mut rect: NSRect,
        control_view: *const AnyObject,
        text_obj: *const AnyObject,
        delegate: *const AnyObject,
        sel_start: isize,
        sel_length: isize,
    ) {
        let super_cls = objc2::runtime::AnyClass::get("NSTextFieldCell").unwrap();
        rect.origin.x += 8.0;
        rect.origin.y += 1.5;
        rect.size.width = (rect.size.width - 16.0).max(10.0);
        rect.size.height = (rect.size.height - 1.5).max(10.0);
        let _: () = msg_send![
            super(this, super_cls),
            selectWithFrame: rect,
            inView: control_view,
            editor: text_obj,
            delegate: delegate,
            start: sel_start,
            length: sel_length
        ];
    }
    unsafe {
        let raw_super = (super_cls as *const objc2::runtime::AnyClass)
            .cast_mut()
            .cast();
        let cls_ptr =
            objc2::ffi::objc_allocateClassPair(raw_super, c"BlipPaddedTextFieldCell".as_ptr(), 0);
        if cls_ptr.is_null() {
            return None;
        }
        let enc = c"{CGRect={CGPoint=dd}{CGSize=dd}}@:{CGRect={CGPoint=dd}{CGSize=dd}}".as_ptr();
        let enc_draw_int = c"v@:{CGRect={CGPoint=dd}{CGSize=dd}}@".as_ptr();
        let enc_edit = c"v@:{CGRect={CGPoint=dd}{CGSize=dd}}@@@@".as_ptr();
        let enc_select = c"v@:{CGRect={CGPoint=dd}{CGSize=dd}}@@@qq".as_ptr();
        let imp_draw: unsafe extern "C" fn() = core::mem::transmute(
            drawing_rect_for_bounds as unsafe extern "C" fn(&AnyObject, Sel, NSRect) -> NSRect,
        );
        let imp_title: unsafe extern "C" fn() = core::mem::transmute(
            title_rect_for_bounds as unsafe extern "C" fn(&AnyObject, Sel, NSRect) -> NSRect,
        );
        let imp_draw_int: unsafe extern "C" fn() = core::mem::transmute(
            draw_interior_with_frame
                as unsafe extern "C" fn(&AnyObject, Sel, NSRect, *const AnyObject),
        );
        let imp_edit: unsafe extern "C" fn() = core::mem::transmute(
            edit_with_frame
                as unsafe extern "C" fn(
                    &AnyObject,
                    Sel,
                    NSRect,
                    *const AnyObject,
                    *const AnyObject,
                    *const AnyObject,
                    *const AnyObject,
                ),
        );
        let imp_select: unsafe extern "C" fn() = core::mem::transmute(
            select_with_frame
                as unsafe extern "C" fn(
                    &AnyObject,
                    Sel,
                    NSRect,
                    *const AnyObject,
                    *const AnyObject,
                    *const AnyObject,
                    isize,
                    isize,
                ),
        );
        let sel_draw: *const objc2::ffi::objc_selector =
            core::mem::transmute(sel!(drawingRectForBounds:));
        let sel_title: *const objc2::ffi::objc_selector =
            core::mem::transmute(sel!(titleRectForBounds:));
        let sel_draw_int: *const objc2::ffi::objc_selector =
            core::mem::transmute(sel!(drawInteriorWithFrame:inView:));
        let sel_edit: *const objc2::ffi::objc_selector =
            core::mem::transmute(sel!(editWithFrame:inView:editor:delegate:event:));
        let sel_select: *const objc2::ffi::objc_selector =
            core::mem::transmute(sel!(selectWithFrame:inView:editor:delegate:start:length:));
        objc2::ffi::class_addMethod(cls_ptr, sel_draw, Some(imp_draw), enc);
        objc2::ffi::class_addMethod(cls_ptr, sel_title, Some(imp_title), enc);
        objc2::ffi::class_addMethod(cls_ptr, sel_draw_int, Some(imp_draw_int), enc_draw_int);
        objc2::ffi::class_addMethod(cls_ptr, sel_edit, Some(imp_edit), enc_edit);
        objc2::ffi::class_addMethod(cls_ptr, sel_select, Some(imp_select), enc_select);
        objc2::ffi::objc_registerClassPair(cls_ptr);
    }
    objc2::runtime::AnyClass::get("BlipPaddedTextFieldCell")
}

unsafe fn style_search_field_layer(view: &NSView, is_light: bool) {
    view.setWantsLayer(true);
    let bounds = view.bounds();
    let radius = 8.0_f64;
    let layer: Option<Retained<AnyObject>> = msg_send_id![view, layer];
    if let Some(layer) = layer {
        let bg = if is_light {
            NSColor::colorWithCalibratedWhite_alpha(1.0, 0.45)
        } else {
            NSColor::colorWithCalibratedWhite_alpha(1.0, 0.06)
        };
        let bg_cg: *const c_void = msg_send![&bg, CGColor];
        let _: () = msg_send![&layer, setBackgroundColor: bg_cg];
        let _: () = msg_send![&layer, setBorderWidth: 0.0_f64];
        let _: () = msg_send![&layer, setCornerRadius: radius];
        let _: () = msg_send![&layer, setCornerCurve: ns_string!("continuous")];
        apply_diagonal_glass_rim(&layer, bounds, radius, is_light);
    }
}

unsafe fn apply_glass_hairline(view: &NSView, is_light: bool) {
    view.setWantsLayer(true);
    let layer: Option<Retained<AnyObject>> = msg_send_id![view, layer];
    if let Some(layer) = layer {
        let col = if is_light {
            NSColor::colorWithCalibratedWhite_alpha(0.0, 0.07)
        } else {
            NSColor::colorWithCalibratedWhite_alpha(1.0, 0.07)
        };
        let cg_color: *const c_void = msg_send![&col, CGColor];
        let _: () = msg_send![&layer, setBackgroundColor: cg_color];
    }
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
        watcher,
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
    let _hotkey_display = format_hotkey_display(hotkey);

    platform.apply_glass_theme(&glass_theme);

    let mut picker = PickerState::new();
    picker.set_history_limit(config.history_limit);
    picker.set_search_mode(config.search_mode);
    let _ = picker.load_from_store(&store, "");

    let placeholder_refs = SettingsRefs::empty();

    let state = Rc::new(RefCell::new(MacOsUiState {
        store,
        config,
        picker,
        interaction: PopupInteractionState::default(),
        last_loaded_revision: HISTORY_REVISION.load(Ordering::Acquire),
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
        watcher,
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
        edit_scroll_ptr: 0,
        edit_text_view_ptr: 0,
        status_label_ptr: 0,
        empty_label_ptr: 0,
        header_sep_ptr: 0,
        footer_sep_ptr: 0,
        pair_btn_ptr: 0,
        thumb_cache: Vec::new(),
        pending_purge_timer: None,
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
        if let Some(cell_cls) = padded_text_field_cell_class() {
            let alloc_c: objc2::rc::Allocated<AnyObject> = msg_send_id![cell_cls, alloc];
            let padded_cell: Retained<AnyObject> =
                msg_send_id![alloc_c, initTextCell: ns_string!("")];
            let _: () = msg_send![&*padded_cell, setEditable: true];
            let _: () = msg_send![&*padded_cell, setSelectable: true];
            let _: () = msg_send![&*padded_cell, setScrollable: true];
            let _: () = msg_send![&search_field, setCell: &*padded_cell];
        }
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
        style_search_field_layer(&search_field, state.borrow().glass_theme == "light_popover");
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
        apply_glass_hairline(&top_sep, state.borrow().glass_theme == "light_popover");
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

    let edit_scroll =
        unsafe { NSScrollView::initWithFrame(mtm.alloc::<NSScrollView>(), scroll_frame) };
    let edit_text_view = unsafe {
        NSTextView::initWithFrame(
            mtm.alloc::<NSTextView>(),
            NSRect::new(NSPoint::new(0.0, 0.0), scroll_frame.size),
        )
    };
    unsafe {
        edit_scroll.setDrawsBackground(false);
        edit_scroll.setHasVerticalScroller(true);
        edit_scroll.setAutohidesScrollers(true);
        edit_scroll.setAutoresizingMask(
            NSAutoresizingMaskOptions::NSViewWidthSizable
                | NSAutoresizingMaskOptions::NSViewHeightSizable,
        );
        edit_text_view.setEditable(true);
        edit_text_view.setSelectable(true);
        edit_text_view.setRichText(false);
        edit_text_view.setAllowsUndo(true);
        edit_text_view.setDrawsBackground(false);
        edit_text_view.setFont(Some(&NSFont::systemFontOfSize(13.0)));
        edit_text_view.setTextColor(Some(&NSColor::labelColor()));
        edit_text_view.setAutoresizingMask(NSAutoresizingMaskOptions::NSViewWidthSizable);
        let del_obj: &AnyObject = &controller;
        let _: () = msg_send![&edit_text_view, setDelegate: del_obj];
        edit_scroll.setDocumentView(Some(&edit_text_view));
        edit_scroll.setHidden(true);
        content_view.addSubview(&edit_scroll);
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
        apply_glass_hairline(&bot_sep, state.borrow().glass_theme == "light_popover");
        bot_sep.setAutoresizingMask(
            NSAutoresizingMaskOptions::NSViewWidthSizable
                | NSAutoresizingMaskOptions::NSViewMaxYMargin,
        );
        content_view.addSubview(&bot_sep);
    }

    let status_label = make_label(
        mtm,
        "○ Local Only · ↵ Copy",
        NSRect::new(NSPoint::new(12.0, 7.0), NSSize::new(240.0, 16.0)),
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
        st.edit_scroll_ptr = Retained::into_raw(edit_scroll) as usize;
        st.edit_text_view_ptr = Retained::into_raw(edit_text_view) as usize;
        st.status_label_ptr = Retained::into_raw(status_label) as usize;
        st.empty_label_ptr = Retained::into_raw(empty_lbl) as usize;
        st.header_sep_ptr = Retained::into_raw(top_sep) as usize;
        st.footer_sep_ptr = Retained::into_raw(bot_sep) as usize;
        st.pair_btn_ptr = Retained::into_raw(pair_btn) as usize;
    }
    MacOsUiState::reload_table_ui(&state);

    Ok(controller)
}

#[cfg(test)]
mod tests {
    use super::{footer_action_hint, preview_body_text, should_synthesize_paste};

    #[test]
    fn preview_body_text_caps_bytes_and_lines_on_utf8_boundary() {
        let short = "hello\nworld";
        assert_eq!(preview_body_text(short).as_ref(), short);

        let ten_lines = "1\n2\n3\n4\n5\n6\n7\n8\n9\n10";
        assert_eq!(
            preview_body_text(ten_lines).as_ref(),
            "1\n2\n3\n4\n5\n6\n7\n8…"
        );

        let multi_byte = "🦀".repeat(200);
        let truncated = preview_body_text(&multi_byte);
        assert!(truncated.ends_with('…'));
        assert!(truncated.len() <= 512 + '…'.len_utf8());
    }

    #[test]
    fn copy_only_vs_auto_paste_dispatch_and_footer_hint() {
        assert_eq!(footer_action_hint(false), "↵ Copy");
        assert_eq!(footer_action_hint(true), "↵ Paste");

        assert!(!should_synthesize_paste(false, true, true));
        assert!(!should_synthesize_paste(true, false, true));
        assert!(!should_synthesize_paste(true, true, false));
        assert!(should_synthesize_paste(true, true, true));
    }
}

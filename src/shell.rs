use std::collections::HashSet;
use std::sync::{atomic::AtomicBool, Arc};
use std::time::{Duration, Instant};

use crate::classify::{classify_content, ContentBadge};
use crate::db::{
    now_epoch_ms, AppConfig, ClipboardEntry, ClipboardStore, EntryOrigin, SearchMode, TrustedPeer,
};
use crate::hotkey::{
    default_hotkey, format_hotkey_display, hotkey_from_egui_chord, serialize_hotkey,
    HotkeyRebinder, UiCommandSink, VisibilityState, CONFIG_KEY_GLOBAL_HOTKEY,
};
use crate::paste::{
    clear_os_clipboard, spawn_paste_background, ArboardClipboardWriter, ClipboardWriter,
};
use crate::picker::{
    bump_history_revision, reclaim_idle_memory, CycleReleaseOutcome, PickerState,
    PopupInteractionState, PopupMode,
};
use crate::platform::PlatformWindow;
use crate::sync::{parse_slash_command, SlashCommand, SyncGuard, SyncHandle};
use crate::watcher::{SuppressionRegistry, WatcherGuard};
use global_hotkey::hotkey::HotKey;

pub const PANEL_WIDTH: f32 = 340.0;
pub const PANEL_HEIGHT: f32 = 520.0;
pub const PREFS_WIDTH: f32 = 340.0;
pub const PREFS_HEIGHT: f32 = 520.0;
const HIDDEN_IDLE_SIZE: [f32; 2] = [1.0, 1.0];
const OFFSCREEN_IDLE_POS: [f32; 2] = [-10_000.0, -10_000.0];
const SEARCH_INPUT_ID: &str = "blip_search_input";
const INLINE_EDIT_ID: &str = "blip_inline_edit_input";
pub const GLASS_CORNER_RADIUS: f32 = 20.0;
const ROW_CORNER_RADIUS: f32 = 12.0;
const FOOTER_HEIGHT: f32 = 28.0;

pub type PasteLauncher = Box<dyn Fn(String, Arc<AtomicBool>) + Send + Sync>;
pub type ClipboardClearer = Box<dyn Fn() -> Result<(), String> + Send + Sync>;
pub type AutoLaunchSetter = Box<dyn Fn(bool) -> Result<(), String> + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum PreferencesTab {
    #[default]
    General,
    Storage,
    Appearance,
    Ignore,
    LanSync,
}

struct GlassPalette {
    text_primary: egui::Color32,
    text_muted: egui::Color32,
    pill_stroke: egui::Color32,
}

impl GlassPalette {
    fn from_theme(dark_mode: bool) -> Self {
        if dark_mode {
            Self {
                text_primary: egui::Color32::from_white_alpha(238),
                text_muted: egui::Color32::from_white_alpha(135),
                pill_stroke: egui::Color32::from_white_alpha(24),
            }
        } else {
            Self {
                text_primary: egui::Color32::from_black_alpha(230),
                text_muted: egui::Color32::from_black_alpha(130),
                pill_stroke: egui::Color32::from_black_alpha(22),
            }
        }
    }
}

/// Returns the outer Liquid Glass `egui::Frame` for `CentralPanel`.
pub fn glass_panel_frame(dark_mode: bool, has_native_backdrop: bool) -> egui::Frame {
    let fill = if has_native_backdrop {
        if dark_mode {
            egui::Color32::from_rgba_unmultiplied(20, 22, 28, 150)
        } else {
            egui::Color32::from_rgba_unmultiplied(248, 250, 255, 170)
        }
    } else if dark_mode {
        egui::Color32::from_rgba_unmultiplied(20, 22, 28, 224)
    } else {
        egui::Color32::from_rgba_unmultiplied(245, 246, 250, 232)
    };
    let stroke = if has_native_backdrop {
        egui::Stroke::NONE
    } else {
        let rim = if dark_mode {
            egui::Color32::from_white_alpha(30)
        } else {
            egui::Color32::from_black_alpha(32)
        };
        egui::Stroke::new(1.0_f32, rim)
    };
    egui::Frame {
        fill,
        stroke,
        rounding: egui::Rounding::same(GLASS_CORNER_RADIUS),
        inner_margin: egui::Margin::same(12.0),
        ..Default::default()
    }
}

fn paint_diagonal_specular_rim(
    painter: &egui::Painter,
    rect: egui::Rect,
    radius: f32,
    dark_mode: bool,
) {
    let base_col = if dark_mode {
        egui::Color32::from_white_alpha(20)
    } else {
        egui::Color32::from_white_alpha(64)
    };
    painter.rect_stroke(
        rect,
        egui::Rounding::same(radius),
        egui::Stroke::new(1.0_f32, base_col),
    );
    let tl_col = if dark_mode {
        egui::Color32::from_white_alpha(128)
    } else {
        egui::Color32::from_white_alpha(217)
    };
    let br_col = if dark_mode {
        egui::Color32::from_white_alpha(87)
    } else {
        egui::Color32::from_white_alpha(166)
    };
    let span_x = (rect.width() * 0.34).min(120.0);
    let span_y = (rect.height() * 0.28).min(90.0);
    painter.hline(
        (rect.left() + radius)..=(rect.left() + radius + span_x).min(rect.right() - radius),
        rect.top() + 0.5,
        egui::Stroke::new(1.0_f32, tl_col),
    );
    painter.vline(
        rect.left() + 0.5,
        (rect.top() + radius)..=(rect.top() + radius + span_y).min(rect.bottom() - radius),
        egui::Stroke::new(1.0_f32, tl_col),
    );
    painter.hline(
        (rect.right() - radius - span_x).max(rect.left() + radius)..=(rect.right() - radius),
        rect.bottom() - 0.5,
        egui::Stroke::new(1.0_f32, br_col),
    );
    painter.vline(
        rect.right() - 0.5,
        (rect.bottom() - radius - span_y).max(rect.top() + radius)..=(rect.bottom() - radius),
        egui::Stroke::new(1.0_f32, br_col),
    );
}

/// Returns the frosted highlight fill for a picker list row, keeping keyboard selection
/// visually distinct from passive mouse hover.
pub fn glass_row_fill(dark_mode: bool, is_selected: bool, is_hovered: bool) -> egui::Color32 {
    match (dark_mode, is_selected, is_hovered) {
        (true, true, _) => egui::Color32::from_white_alpha(25),
        (true, false, true) => egui::Color32::from_white_alpha(12),
        (false, true, _) => egui::Color32::from_black_alpha(25),
        (false, false, true) => egui::Color32::from_black_alpha(12),
        (_, false, false) => egui::Color32::TRANSPARENT,
    }
}

/// Formats relative elapsed time since `copied_at_ms`, safely saturating on clock skew.
pub fn format_relative_age(now_ms: i64, copied_at_ms: i64) -> String {
    let elapsed_secs = now_ms.saturating_sub(copied_at_ms).max(0) / 1000;
    if elapsed_secs < 60 {
        "now".to_owned()
    } else if elapsed_secs < 3600 {
        format!("{}m", elapsed_secs / 60)
    } else if elapsed_secs < 86_400 {
        format!("{}h", elapsed_secs / 3600)
    } else {
        format!("{}d", elapsed_secs / 86_400)
    }
}

/// Builds Blip's `eframe::NativeOptions` enforcing the `glow` renderer, transparent
/// hidden borderless always-on-top tool-window geometry, and macOS `Accessory` policy.
pub fn build_native_options() -> eframe::NativeOptions {
    let viewport = egui::ViewportBuilder::default()
        .with_title("Blip")
        .with_visible(false)
        .with_transparent(true)
        .with_decorations(false)
        .with_active(true)
        .with_taskbar(false)
        .with_always_on_top()
        .with_inner_size(HIDDEN_IDLE_SIZE)
        .with_position(OFFSCREEN_IDLE_POS);

    let event_loop_builder: Option<eframe::EventLoopBuilderHook> = Some(Box::new(|builder| {
        #[cfg(target_os = "macos")]
        {
            use winit::platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS};
            builder.with_activation_policy(ActivationPolicy::Accessory);
            builder.with_activate_ignoring_other_apps(false);
            builder.with_default_menu(false);
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = builder;
        }
    }));

    eframe::NativeOptions {
        viewport,
        renderer: eframe::Renderer::Glow,
        depth_buffer: 0,
        stencil_buffer: 0,
        multisampling: 0,
        dithering: false,
        persist_window: false,
        event_loop_builder,
        ..Default::default()
    }
}

/// Core `eframe::App` shell coordinating hidden startup, hotkey wakeups,
/// platform window positioning/focus, `nucleo-matcher` picker, and 5-stage paste pipeline.
pub struct BlipApp {
    visibility: Arc<VisibilityState>,
    sink: Arc<dyn UiCommandSink>,
    platform: Arc<dyn PlatformWindow>,
    store: ClipboardStore,
    suppression: Arc<SuppressionRegistry>,
    watcher: Option<WatcherGuard>,
    sync_handle: Option<SyncHandle>,
    _sync_guard: Option<SyncGuard>,
    trusted_peer_ids: HashSet<String>,
    cached_trusted_peers: Vec<TrustedPeer>,
    cached_db_count: usize,
    picker: PickerState,
    interaction: PopupInteractionState,
    paste_in_flight: Arc<AtomicBool>,
    paste_launcher: PasteLauncher,
    clipboard_clearer: ClipboardClearer,
    auto_launch_setter: AutoLaunchSetter,
    hotkey_rebinder: Option<Box<dyn HotkeyRebinder>>,
    current_hotkey: HotKey,
    config: AppConfig,
    show_preferences: bool,
    prefs_tab: PreferencesTab,
    recording_hotkey: bool,
    recorded_hotkey_draft: Option<HotKey>,
    ignore_input: String,
    excluded_app_input: String,
    pair_target_input: String,
    pair_pin_input: String,
    query: String,
    status_banner: Option<String>,
    first_frame_settled: bool,
    was_visible: bool,
    summoned_generation: Option<u64>,
    pending_idle_trim_at: Option<Instant>,
}

impl BlipApp {
    pub fn new(
        visibility: Arc<VisibilityState>,
        sink: Arc<dyn UiCommandSink>,
        platform: Arc<dyn PlatformWindow>,
        store: ClipboardStore,
        suppression: Arc<SuppressionRegistry>,
        watcher: Option<WatcherGuard>,
    ) -> Self {
        Self::with_paste_launcher(
            visibility,
            sink,
            platform,
            store,
            suppression,
            watcher,
            Box::new(spawn_paste_background),
        )
    }

    pub fn with_sync(mut self, guard: SyncGuard) -> Self {
        self.sync_handle = Some(guard.handle());
        self._sync_guard = Some(guard);
        self
    }

    pub fn with_hotkey_rebinder(mut self, rebinder: Box<dyn HotkeyRebinder>) -> Self {
        self.current_hotkey = rebinder.current_hotkey();
        self.hotkey_rebinder = Some(rebinder);
        self
    }

    pub fn with_clipboard_clearer(mut self, clearer: ClipboardClearer) -> Self {
        self.clipboard_clearer = clearer;
        self
    }

    pub fn with_auto_launch_setter(mut self, setter: AutoLaunchSetter) -> Self {
        self.auto_launch_setter = setter;
        self
    }

    pub fn with_paste_launcher(
        visibility: Arc<VisibilityState>,
        sink: Arc<dyn UiCommandSink>,
        platform: Arc<dyn PlatformWindow>,
        store: ClipboardStore,
        suppression: Arc<SuppressionRegistry>,
        watcher: Option<WatcherGuard>,
        paste_launcher: PasteLauncher,
    ) -> Self {
        let config = store.load_app_config();
        let mut picker = PickerState::new();
        picker.set_search_mode(config.search_mode);
        picker.set_history_limit(config.history_limit);
        Self {
            visibility,
            sink,
            platform,
            store,
            suppression,
            watcher,
            sync_handle: None,
            _sync_guard: None,
            trusted_peer_ids: HashSet::new(),
            cached_trusted_peers: Vec::new(),
            cached_db_count: 0,
            picker,
            interaction: PopupInteractionState::default(),
            paste_in_flight: Arc::new(AtomicBool::new(false)),
            paste_launcher,
            clipboard_clearer: Box::new(clear_os_clipboard),
            auto_launch_setter: Box::new(|_| Ok(())),
            hotkey_rebinder: None,
            current_hotkey: default_hotkey(),
            config,
            show_preferences: false,
            prefs_tab: PreferencesTab::General,
            recording_hotkey: false,
            recorded_hotkey_draft: None,
            ignore_input: String::new(),
            excluded_app_input: String::new(),
            pair_target_input: String::new(),
            pair_pin_input: String::new(),
            query: String::new(),
            status_banner: None,
            first_frame_settled: false,
            was_visible: false,
            summoned_generation: None,
            pending_idle_trim_at: None,
        }
    }

    fn active_panel_dimensions(&self) -> (f32, f32) {
        if self.show_preferences {
            (PREFS_WIDTH, PREFS_HEIGHT)
        } else {
            (PANEL_WIDTH, PANEL_HEIGHT)
        }
    }

    fn clear_settings_transient_state(&mut self) {
        self.cached_trusted_peers = Vec::new();
        self.ignore_input = String::new();
        self.excluded_app_input = String::new();
        self.pair_target_input = String::new();
        self.pair_pin_input = String::new();
        self.recorded_hotkey_draft = None;
        self.recording_hotkey = false;
        self.status_banner = None;
    }

    fn set_preferences_open(&mut self, ctx: &egui::Context, open: bool) {
        let was_open = self.show_preferences;
        self.show_preferences = open;
        self.recording_hotkey = false;
        self.recorded_hotkey_draft = None;
        if open {
            self.pending_idle_trim_at = None;
            self.cached_db_count = self.store.count().unwrap_or(0);
            self.refresh_trusted_peers();
        } else {
            self.clear_settings_transient_state();
            if was_open {
                self.pending_idle_trim_at = Some(Instant::now() + Duration::from_millis(150));
            }
        }
        let (w, h) = ctx
            .input(|i| i.viewport().inner_rect.map(|r| (r.width(), r.height())))
            .filter(|(w, h)| *w >= 200.0 && *h >= 200.0)
            .unwrap_or_else(|| self.active_panel_dimensions());
        self.platform.reclamp_to_screen(w, h);
    }

    fn paste_or_copy_payload(&mut self, expected_generation: u64, payload: String) {
        self.suppression.suppress_text(&payload);
        if self.config.paste_automatically {
            if self.dismiss_from_ui(expected_generation, true) {
                (self.paste_launcher)(payload, Arc::clone(&self.paste_in_flight));
            } else if !cfg!(test) {
                // Ensure the selected item is on the OS clipboard for manual Ctrl+V
                // even if foreground restoration failed or timed out.
                let _ = ArboardClipboardWriter.write_text(&payload);
            }
        } else {
            if !cfg!(test) {
                let _ = ArboardClipboardWriter.write_text(&payload);
            }
            self.dismiss_from_ui(expected_generation, true);
        }
    }

    fn dismiss_from_ui(&mut self, expected_generation: u64, restore_focus: bool) -> bool {
        if self
            .visibility
            .dismiss_generation(Some(expected_generation))
        {
            self.was_visible = false;
            self.pending_idle_trim_at = Some(Instant::now() + Duration::from_millis(150));
            self.query = String::new();
            self.clear_settings_transient_state();
            self.picker.clear_for_idle();
            let restored = self.platform.hide_and_restore_focus(restore_focus);
            self.sink.set_panel_visible(false);
            return restored;
        }
        false
    }

    /// Executes one UI pass against `ctx` (invoked by `eframe::App::update` and directly in tests).
    pub fn step_ui(&mut self, ctx: &egui::Context) {
        let snap = self.visibility.snapshot();

        // `eframe 0.29.1` unconditionally calls `window.set_visible(true)` in `post_rendering`
        // on frame 1 before processing `viewport_output`. Hide immediately on frame 1 so Blip
        // stays invisible at startup.
        if !self.first_frame_settled {
            self.first_frame_settled = true;
            if !snap.visible {
                self.pending_idle_trim_at = Some(Instant::now() + Duration::from_millis(150));
                self.platform.hide_and_restore_focus(false);
                self.sink.set_panel_visible(false);
                return;
            }
        }

        if !snap.visible {
            if self.was_visible {
                // Hotkey-toggle hide occurred on background thread; perform main-thread OS hide & restore.
                self.was_visible = false;
                self.pending_idle_trim_at = Some(Instant::now() + Duration::from_millis(150));
                self.query = String::new();
                self.clear_settings_transient_state();
                self.interaction.reset();
                self.picker.clear_for_idle();
                self.platform.hide_and_restore_focus(true);
            }
            return;
        }

        self.was_visible = true;

        if self.summoned_generation != Some(snap.generation) {
            self.summoned_generation = Some(snap.generation);
            self.query.clear();
            self.status_banner = None;
            self.show_preferences = false;
            self.recording_hotkey = false;
            self.recorded_hotkey_draft = None;
            self.picker.set_selected(0);
            let _ = self.picker.load_from_store(&self.store, &self.query);
            self.cached_db_count = self.store.count().unwrap_or(0);
            self.refresh_trusted_peers();
            let (w, mut h) = ctx
                .input(|i| i.viewport().inner_rect.map(|r| (r.width(), r.height())))
                .filter(|(w, h)| *w >= 200.0 && *h >= 200.0)
                .unwrap_or_else(|| self.active_panel_dimensions());
            if self.picker.filtered_entries().next().is_none() {
                h = 180.0;
            } else if h < 220.0 {
                h = PANEL_HEIGHT;
            }
            self.platform.show_near_cursor(w, h, ctx.pixels_per_point());
        } else if self
            .sync_handle
            .as_ref()
            .is_some_and(SyncHandle::take_remote_dirty)
        {
            let _ = self.picker.load_from_store(&self.store, &self.query);
            self.cached_db_count = self.store.count().unwrap_or(0);
        }

        if let Some(msg) = self
            .sync_handle
            .as_ref()
            .and_then(SyncHandle::take_status_message)
        {
            self.status_banner = Some(msg);
            self.refresh_trusted_peers();
        }

        let cycle_taps = self.visibility.take_cycle_taps();
        if cycle_taps > 0 {
            let count = self.picker.filtered_len();
            let mut remaining = cycle_taps;
            if !self.interaction.is_cycling() {
                self.interaction.start_cycling();
                remaining = remaining.saturating_sub(1);
            }
            let mut idx = match self.interaction.mode {
                PopupMode::Cycling { index, .. } => index,
                PopupMode::Normal => 0,
            };
            for _ in 0..remaining {
                idx = self.interaction.step_cycle(count);
            }
            self.picker.set_selected_index(idx);
        }

        if self.interaction.is_cycling() {
            let mods = ctx.input(|i| i.modifiers);
            if !(mods.command && mods.shift) {
                if let CycleReleaseOutcome::PasteIndex(idx) =
                    self.interaction.on_cycle_modifiers_released()
                {
                    self.picker.set_selected_index(idx);
                    if let Some(payload) = self.picker.selected_entry().map(|e| e.content.clone()) {
                        self.paste_or_copy_payload(snap.generation, payload);
                        return;
                    }
                }
            }
        }

        let (
            escape_pressed,
            toggle_prefs_key,
            edit_key,
            commit_edit_key,
            up,
            down,
            shift_up,
            shift_down,
            delete_item,
            enter_pressed,
            quick_paste_idx,
            has_text_input,
            viewport_focused,
        ) = ctx.input_mut(|i| {
            let esc = i.consume_key(egui::Modifiers::NONE, egui::Key::Escape);
            let prefs_key = i.consume_key(egui::Modifiers::COMMAND, egui::Key::Comma);
            let edit_key = i.consume_key(egui::Modifiers::COMMAND, egui::Key::E);
            let commit_edit_key = i.consume_key(egui::Modifiers::COMMAND, egui::Key::Enter);
            let up = i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp)
                || i.consume_key(egui::Modifiers::CTRL, egui::Key::P);
            let down = i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown)
                || i.consume_key(egui::Modifiers::CTRL, egui::Key::N);
            let shift_up = i.consume_key(egui::Modifiers::SHIFT, egui::Key::ArrowUp);
            let shift_down = i.consume_key(egui::Modifiers::SHIFT, egui::Key::ArrowDown);
            #[cfg(target_os = "macos")]
            let del = i.consume_key(egui::Modifiers::MAC_CMD, egui::Key::Backspace)
                || i.consume_key(egui::Modifiers::COMMAND, egui::Key::Backspace);
            #[cfg(not(target_os = "macos"))]
            let del = i.consume_key(egui::Modifiers::CTRL, egui::Key::Delete);
            let enter = i.key_pressed(egui::Key::Enter) && !i.modifiers.shift && !i.modifiers.alt;

            const NUM_KEYS: [egui::Key; 9] = [
                egui::Key::Num1,
                egui::Key::Num2,
                egui::Key::Num3,
                egui::Key::Num4,
                egui::Key::Num5,
                egui::Key::Num6,
                egui::Key::Num7,
                egui::Key::Num8,
                egui::Key::Num9,
            ];
            let mut quick_idx = None;
            for (idx, key) in NUM_KEYS.into_iter().enumerate() {
                if i.consume_key(egui::Modifiers::COMMAND, key) {
                    quick_idx = Some(idx);
                    break;
                }
            }

            let typed = i.events.iter().any(|e| matches!(e, egui::Event::Text(_)));
            let focused = i.viewport().focused;
            (
                esc,
                prefs_key,
                edit_key,
                commit_edit_key,
                up,
                down,
                shift_up,
                shift_down,
                del,
                enter,
                quick_idx,
                typed,
                focused,
            )
        });

        if self.recording_hotkey {
            let (mods, keys_down) = ctx.input(|i| (i.modifiers, i.keys_down.clone()));
            if escape_pressed {
                self.recording_hotkey = false;
                return;
            }
            if let Some(captured) = hotkey_from_egui_chord(mods, &keys_down) {
                self.recorded_hotkey_draft = Some(captured);
                self.recording_hotkey = false;
            }
        } else {
            if toggle_prefs_key {
                self.set_preferences_open(ctx, !self.show_preferences);
            }
            if escape_pressed {
                if self.show_preferences {
                    self.set_preferences_open(ctx, false);
                    return;
                }
                if self.interaction.is_editing() {
                    self.interaction.cancel_edit();
                    return;
                }
                self.dismiss_from_ui(snap.generation, true);
                return;
            }

            match viewport_focused {
                Some(true) if !snap.armed_for_focus_loss => {
                    self.visibility.arm_focus_loss(snap.generation);
                }
                Some(false) if snap.armed_for_focus_loss => {
                    self.platform.clear_stored_foreground();
                    self.dismiss_from_ui(snap.generation, false);
                    return;
                }
                _ => {}
            }

            if !self.show_preferences {
                if self.interaction.is_editing() {
                    if commit_edit_key {
                        let edited = std::mem::take(&mut self.interaction.edit_buffer);
                        self.interaction.cancel_edit();
                        if !edited.is_empty() {
                            if self
                                .store
                                .insert_entry(&edited, now_epoch_ms(), EntryOrigin::Local)
                                .is_ok()
                            {
                                bump_history_revision();
                            }
                            self.paste_or_copy_payload(snap.generation, edited);
                        } else {
                            self.dismiss_from_ui(snap.generation, true);
                        }
                        return;
                    }
                } else {
                    if edit_key && !self.interaction.is_cycling() {
                        if let Some(entry) = self.picker.selected_entry().cloned() {
                            if self.interaction.try_start_edit_entry(&entry) {
                                ctx.memory_mut(|m| m.request_focus(egui::Id::new(INLINE_EDIT_ID)));
                            }
                        }
                    }
                    if up {
                        self.picker.move_selection(-1);
                    }
                    if down {
                        self.picker.move_selection(1);
                    }
                    if !self.interaction.is_cycling() {
                        if shift_up {
                            self.picker.move_selection(-1);
                            if let Some(id) = self.picker.selected_entry().map(|e| e.id) {
                                self.interaction.toggle_queue_id(id);
                            }
                        }
                        if shift_down {
                            self.picker.move_selection(1);
                            if let Some(id) = self.picker.selected_entry().map(|e| e.id) {
                                self.interaction.toggle_queue_id(id);
                            }
                        }
                    }
                    if delete_item {
                        let _ = self.picker.delete_selected(&self.store, &self.query);
                        self.cached_db_count = self.store.count().unwrap_or(0);
                    }

                    if self.config.show_quick_paste_numbers {
                        if let Some(idx) = quick_paste_idx {
                            let quick_payload = self
                                .picker
                                .filtered_entries()
                                .nth(idx)
                                .map(|(_, entry)| entry.content.clone());
                            if let Some(payload) = quick_payload {
                                self.paste_or_copy_payload(snap.generation, payload);
                                return;
                            }
                        }
                    }

                    if enter_pressed {
                        if let Some(cmd) = parse_slash_command(&self.query) {
                            self.handle_slash_command(cmd);
                            self.query.clear();
                            self.picker.refilter("");
                            return;
                        }
                        if !self.interaction.selected_queue.is_empty() {
                            let joined = self
                                .picker
                                .build_multi_paste_payload(&self.interaction.selected_queue);
                            self.interaction.reset();
                            if let Some(payload) = joined {
                                self.paste_or_copy_payload(snap.generation, payload);
                            } else {
                                self.dismiss_from_ui(snap.generation, true);
                            }
                            return;
                        }
                        if let Some(payload) =
                            self.picker.selected_entry().map(|e| e.content.clone())
                        {
                            self.paste_or_copy_payload(snap.generation, payload);
                            return;
                        }
                    }
                }
            }
        }

        let search_id = egui::Id::new(SEARCH_INPUT_ID);
        let dark_mode = ctx.style().visuals.dark_mode;
        let has_native_backdrop = self.platform.has_native_backdrop();
        let panel_frame = glass_panel_frame(dark_mode, has_native_backdrop);
        let palette = GlassPalette::from_theme(dark_mode);
        let sep_color = if dark_mode {
            egui::Color32::from_white_alpha(18)
        } else {
            egui::Color32::from_black_alpha(18)
        };
        let hint_color = if dark_mode {
            egui::Color32::from_white_alpha(100)
        } else {
            egui::Color32::from_black_alpha(100)
        };

        ctx.style_mut(|style| {
            style.text_styles.insert(
                egui::TextStyle::Body,
                egui::FontId::new(14.0, egui::FontFamily::Proportional),
            );
        });

        egui::CentralPanel::default()
            .frame(panel_frame)
            .show(ctx, |ui| {
                paint_diagonal_specular_rim(
                    ui.painter(),
                    ui.max_rect(),
                    GLASS_CORNER_RADIUS,
                    dark_mode,
                );
                ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
                ui.visuals_mut().widgets.noninteractive.bg_fill = egui::Color32::TRANSPARENT;
                #[cfg(target_os = "windows")]
                ui.add_space(24.0);

                let mut text_edit_rect = egui::Rect::NOTHING;
                let mut right_icons_left_x = f32::INFINITY;
                let mut toggle_prefs = false;
                let mut clear_clicked = false;
                let header_frame_resp = egui::Frame::none()
                    .inner_margin(egui::Margin::same(8.0))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            if self.show_preferences {
                                let back_svg = egui::Image::from_bytes(
                                    "bytes://arrow_left.svg",
                                    include_bytes!("../assets/arrow-left.svg"),
                                )
                                .fit_to_exact_size(egui::vec2(16.0, 16.0))
                                .tint(palette.text_primary);
                                let back_btn = ui
                                    .add(egui::Button::image(back_svg).frame(false))
                                    .on_hover_text("Back to clipboard")
                                    .on_hover_cursor(egui::CursorIcon::PointingHand);
                                ui.add_space(8.0);
                                let title_btn = ui
                                    .add(
                                        egui::Label::new(
                                            egui::RichText::new("Blip Preferences")
                                                .strong()
                                                .size(15.0)
                                                .color(palette.text_primary),
                                        )
                                        .selectable(false)
                                        .sense(egui::Sense::click()),
                                    )
                                    .on_hover_cursor(egui::CursorIcon::PointingHand);
                                if back_btn.clicked() || title_btn.clicked() {
                                    toggle_prefs = true;
                                }
                                text_edit_rect = back_btn.rect.union(title_btn.rect);

                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        let gear_svg = egui::Image::from_bytes(
                                            "bytes://gear.svg",
                                            include_bytes!("../assets/gear.svg"),
                                        )
                                        .fit_to_exact_size(egui::vec2(16.0, 16.0))
                                        .tint(palette.text_primary);
                                        let gear_btn = ui
                                            .add(egui::Button::image(gear_svg).frame(false))
                                            .on_hover_text("Close Preferences")
                                            .on_hover_cursor(egui::CursorIcon::PointingHand);
                                        if gear_btn.clicked() {
                                            toggle_prefs = true;
                                        }
                                        right_icons_left_x = gear_btn.rect.left();
                                    },
                                );
                            } else {
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new("Blip")
                                            .strong()
                                            .size(15.0)
                                            .color(palette.text_muted),
                                    )
                                    .selectable(false),
                                );
                                ui.add_space(6.0);
                                ui.label(
                                    egui::RichText::new("🔍")
                                        .size(15.0)
                                        .color(palette.text_muted),
                                );
                                ui.add_space(8.0);
                                let search_width = (ui.available_width() - 56.0).max(80.0);
                                let search_bg = if dark_mode {
                                    egui::Color32::from_white_alpha(15)
                                } else {
                                    egui::Color32::from_white_alpha(115)
                                };
                                let mut inner_resp: Option<egui::Response> = None;
                                let pill_frame = egui::Frame::none()
                                    .fill(search_bg)
                                    .rounding(egui::Rounding::same(8.0))
                                    .inner_margin(egui::Margin::symmetric(8.0, 3.0))
                                    .show(ui, |ui| {
                                        let resp = ui.add(
                                            egui::TextEdit::singleline(&mut self.query)
                                                .id(search_id)
                                                .frame(false)
                                                .font(egui::FontId::proportional(15.0))
                                                .text_color(palette.text_primary)
                                                .hint_text("Search or /pair, /peers…")
                                                .desired_width((search_width - 16.0).max(60.0)),
                                        );
                                        inner_resp = Some(resp);
                                    });
                                let response = inner_resp.expect("search TextEdit rendered");
                                text_edit_rect = pill_frame.response.rect;
                                paint_diagonal_specular_rim(
                                    ui.painter(),
                                    text_edit_rect,
                                    8.0,
                                    dark_mode,
                                );
                                if response.changed() {
                                    self.picker.refilter(&self.query);
                                }
                                if !self.recording_hotkey
                                    && !self.interaction.is_editing()
                                    && (!response.has_focus() || has_text_input)
                                {
                                    ui.memory_mut(|m| m.request_focus(search_id));
                                }

                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        let gear_svg = egui::Image::from_bytes(
                                            "bytes://gear.svg",
                                            include_bytes!("../assets/gear.svg"),
                                        )
                                        .fit_to_exact_size(egui::vec2(16.0, 16.0))
                                        .tint(palette.text_muted);
                                        let gear_btn = ui
                                            .add(egui::Button::image(gear_svg).frame(false))
                                            .on_hover_text("Preferences")
                                            .on_hover_cursor(egui::CursorIcon::PointingHand);
                                        if gear_btn.clicked() {
                                            toggle_prefs = true;
                                        }
                                        ui.add_space(6.0);
                                        let trash_svg = egui::Image::from_bytes(
                                            "bytes://trash.svg",
                                            include_bytes!("../assets/trash.svg"),
                                        )
                                        .fit_to_exact_size(egui::vec2(16.0, 16.0))
                                        .tint(palette.text_muted);
                                        let trash_btn = ui
                                            .add(egui::Button::image(trash_svg).frame(false))
                                            .on_hover_text("Clear clipboard & history")
                                            .on_hover_cursor(egui::CursorIcon::PointingHand);
                                        if trash_btn.clicked() {
                                            clear_clicked = true;
                                        }
                                        right_icons_left_x = trash_btn.rect.left();
                                    },
                                );
                            }
                        });
                    });

                if clear_clicked {
                    self.clear_clipboard_and_history();
                    let w = ctx
                        .input(|i| i.viewport().inner_rect.map(|r| r.width()))
                        .filter(|w| *w >= 200.0)
                        .unwrap_or(PANEL_WIDTH);
                    let empty_h = 180.0;
                    ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(w, empty_h)));
                    self.platform.reclamp_to_screen(w, empty_h);
                }
                if toggle_prefs {
                    self.set_preferences_open(ctx, !self.show_preferences);
                }
                if !self.show_preferences && self.picker.filtered_len() > 0 {
                    let cur_h = ctx
                        .input(|i| i.viewport().inner_rect.map(|r| r.height()))
                        .unwrap_or(PANEL_HEIGHT);
                    if cur_h < 240.0 {
                        let w = PANEL_WIDTH;
                        let h = PANEL_HEIGHT;
                        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(w, h)));
                        self.platform.reclamp_to_screen(w, h);
                    }
                }

                let header_rect = header_frame_resp.response.rect;
                let drag_right_edge = right_icons_left_x.min(header_rect.right());
                let drag_strips = [
                    egui::Rect::from_min_max(
                        header_rect.min,
                        egui::pos2(text_edit_rect.left(), header_rect.bottom()),
                    ),
                    egui::Rect::from_min_max(
                        egui::pos2(text_edit_rect.left(), header_rect.top()),
                        egui::pos2(drag_right_edge, text_edit_rect.top()),
                    ),
                    egui::Rect::from_min_max(
                        egui::pos2(text_edit_rect.left(), text_edit_rect.bottom()),
                        egui::pos2(drag_right_edge, header_rect.bottom()),
                    ),
                ];
                let drag_base_id = ui.id().with("header_drag");
                for (idx, strip) in drag_strips.into_iter().enumerate() {
                    if strip.is_positive() {
                        let header_response =
                            ui.interact(strip, drag_base_id.with(idx), egui::Sense::drag());
                        if header_response.dragged() {
                            ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
                            break;
                        }
                    }
                }

                ui.painter().hline(
                    ui.max_rect().x_range(),
                    ui.cursor().min.y,
                    egui::Stroke::new(1.0_f32, sep_color),
                );
                ui.add_space(4.0);

                if let Some(ref banner) = self.status_banner {
                    egui::Frame {
                        fill: glass_row_fill(dark_mode, true, false),
                        stroke: egui::Stroke::new(1.0_f32, palette.pill_stroke),
                        rounding: egui::Rounding::same(ROW_CORNER_RADIUS),
                        inner_margin: egui::Margin::symmetric(8.0, 5.0),
                        ..Default::default()
                    }
                    .show(ui, |ui| {
                        ui.label(
                            egui::RichText::new(banner)
                                .size(12.0)
                                .color(palette.text_primary),
                        );
                    });
                    ui.add_space(4.0);
                }

                let selected_idx = self.picker.selected_index();
                let footer_reserve = if self.config.show_sync_footer && !self.show_preferences {
                    FOOTER_HEIGHT + 8.0
                } else {
                    4.0
                };
                let list_height = (ui.available_height() - footer_reserve).max(40.0);
                let mut clicked_payload: Option<String> = None;

                if self.show_preferences {
                    self.render_preferences_body(ui, list_height, dark_mode, &palette);
                } else if self.interaction.is_editing() {
                    let edit_id = egui::Id::new(INLINE_EDIT_ID);
                    ui.allocate_ui(egui::vec2(ui.available_width(), list_height), |ui| {
                        let editor_h = (list_height - 24.0).max(40.0);
                        egui::ScrollArea::vertical()
                            .max_height(editor_h)
                            .show(ui, |ui| {
                                let resp = ui.add(
                                    egui::TextEdit::multiline(&mut self.interaction.edit_buffer)
                                        .id(edit_id)
                                        .font(egui::FontId::proportional(13.0))
                                        .desired_width(f32::INFINITY)
                                        .desired_rows(8),
                                );
                                if !resp.has_focus() {
                                    ui.memory_mut(|m| m.request_focus(edit_id));
                                }
                            });
                        ui.add_space(4.0);
                        #[cfg(target_os = "macos")]
                        let hint = "⌘↵ Paste · Esc Cancel";
                        #[cfg(not(target_os = "macos"))]
                        let hint = "Ctrl+↵ Paste · Esc Cancel";
                        ui.label(
                            egui::RichText::new(hint)
                                .size(11.5)
                                .color(palette.text_muted),
                        );
                    });
                } else if self.picker.filtered_entries().next().is_none() {
                    if let Some((w, h)) =
                        ctx.input(|i| i.viewport().inner_rect.map(|r| (r.width(), r.height())))
                    {
                        if h > 200.0 && self.query.is_empty() {
                            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(
                                w, 180.0,
                            )));
                            self.platform.reclamp_to_screen(w, 180.0);
                        }
                    }
                    let empty_color = if dark_mode {
                        egui::Color32::from_white_alpha(80)
                    } else {
                        egui::Color32::from_black_alpha(80)
                    };
                    ui.allocate_ui(egui::vec2(ui.available_width(), list_height), |ui| {
                        ui.centered_and_justified(|ui| {
                            ui.label(
                                egui::RichText::new("Clipboard is empty")
                                    .size(14.0)
                                    .color(empty_color),
                            );
                        });
                    });
                } else {
                    let pill_fill = if dark_mode {
                        egui::Color32::from_white_alpha(18)
                    } else {
                        egui::Color32::from_black_alpha(16)
                    };
                    let swatch_border = if dark_mode {
                        egui::Color32::from_white_alpha(60)
                    } else {
                        egui::Color32::from_black_alpha(60)
                    };

                    egui::ScrollArea::vertical()
                        .max_height(list_height)
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            ui.spacing_mut().item_spacing.y = 4.0;
                            let base_height = crate::ui_metrics::COMPACT_ROW_HEIGHT as f32;
                            let expanded_height = crate::ui_metrics::EXPANDED_ROW_HEIGHT as f32;
                            let hover_state_id = ui.id().with("active_hover_entry");
                            let anim_lock_id = ui.id().with("hover_anim_lock");
                            let prev_hover_id = ui.ctx().data(|d| {
                                d.get_temp::<Option<i64>>(hover_state_id).unwrap_or(None)
                            });
                            let was_animating = ui
                                .ctx()
                                .data(|d| d.get_temp::<bool>(anim_lock_id).unwrap_or(false));
                            let pointer_moved =
                                ui.ctx().input(|i| i.pointer.delta().length_sq() >= 1.0);
                            let mut next_hover_id: Option<i64> = None;
                            let mut next_animating = false;

                            for (row_idx, entry) in self.picker.filtered_entries() {
                                let is_selected = row_idx == selected_idx;
                                let badge = classify_content(&entry.content);
                                let device_badge = entry
                                    .source_device
                                    .as_deref()
                                    .filter(|s| !s.is_empty())
                                    .or_else(|| (entry.origin == "remote").then_some("LAN"));

                                let row_id = ui.id().with("accordion").with(entry.id);
                                let target_hovered = prev_hover_id == Some(entry.id);
                                let linear_anim = ui.ctx().animate_bool_with_time(
                                    row_id,
                                    target_hovered,
                                    crate::ui_metrics::ROW_EXPAND_SECS as f32,
                                );
                                if linear_anim > 0.0 && linear_anim < 1.0 {
                                    ui.ctx().request_repaint();
                                    next_animating = true;
                                }
                                let anim = linear_anim * linear_anim * (3.0 - 2.0 * linear_anim);

                                let current_height =
                                    base_height + ((expanded_height - base_height) * anim);
                                let (row_rect, resp) = ui.allocate_exact_size(
                                    egui::vec2(ui.available_width(), current_height),
                                    egui::Sense::click(),
                                );
                                let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
                                let is_hovered =
                                    resp.hovered() || ui.rect_contains_pointer(row_rect);
                                if is_hovered {
                                    next_hover_id = Some(entry.id);
                                }

                                if is_selected || anim > 0.01 {
                                    let card = row_rect.shrink2(egui::vec2(2.0, 0.0));
                                    let fill = if dark_mode {
                                        let a = if anim > 0.01 {
                                            (23.0 * anim).round().max(15.0) as u8
                                        } else {
                                            16
                                        };
                                        egui::Color32::from_white_alpha(a)
                                    } else {
                                        let a = if anim > 0.01 {
                                            (140.0 * anim).round().max(95.0) as u8
                                        } else {
                                            110
                                        };
                                        egui::Color32::from_white_alpha(a)
                                    };
                                    ui.painter().rect_filled(
                                        card,
                                        egui::Rounding::same(ROW_CORNER_RADIUS),
                                        fill,
                                    );
                                    paint_diagonal_specular_rim(
                                        ui.painter(),
                                        card,
                                        ROW_CORNER_RADIUS,
                                        dark_mode,
                                    );
                                }

                                let mut row_ui = ui.new_child(
                                    egui::UiBuilder::new()
                                        .max_rect(row_rect)
                                        .layout(egui::Layout::top_down(egui::Align::Min)),
                                );
                                row_ui.set_clip_rect(row_rect.intersect(ui.clip_rect()));

                                // --- DRAW BASE ROW ---
                                let rect = egui::Rect::from_min_size(
                                    row_rect.min,
                                    egui::vec2(row_rect.width(), base_height),
                                );

                                let preview = single_line_preview(&entry.content, 64);
                                let mut right_cursor_x = rect.right() - 8.0;
                                if let Some(qpos) = self.interaction.queue_position(entry.id) {
                                    let badge_galley = ui.painter().layout_no_wrap(
                                        format!("#{}", qpos + 1),
                                        egui::FontId::proportional(12.0),
                                        palette.text_primary,
                                    );
                                    let pos = egui::pos2(
                                        right_cursor_x - badge_galley.size().x,
                                        rect.center().y - badge_galley.size().y * 0.5,
                                    );
                                    right_cursor_x = pos.x - 8.0;
                                    ui.painter().galley(pos, badge_galley, palette.text_primary);
                                } else if self.config.show_quick_paste_numbers && row_idx < 9 {
                                    #[cfg(target_os = "macos")]
                                    let shortcut = format!("⌘ {}", row_idx + 1);
                                    #[cfg(not(target_os = "macos"))]
                                    let shortcut = format!("Ctrl {}", row_idx + 1);

                                    let shortcut_galley = ui.painter().layout_no_wrap(
                                        shortcut,
                                        egui::FontId::proportional(12.0),
                                        hint_color,
                                    );
                                    let pos = egui::pos2(
                                        right_cursor_x - shortcut_galley.size().x,
                                        rect.center().y - shortcut_galley.size().y * 0.5,
                                    );
                                    right_cursor_x = pos.x - 8.0;
                                    ui.painter().galley(pos, shortcut_galley, hint_color);
                                }

                                if let Some(dev) = device_badge {
                                    let dev_galley = ui.painter().layout_no_wrap(
                                        dev.to_owned(),
                                        egui::FontId::proportional(10.0),
                                        palette.text_primary,
                                    );
                                    let pill_w = dev_galley.size().x + 10.0;
                                    let pill_h = 16.0;
                                    let pill_rect = egui::Rect::from_min_size(
                                        egui::pos2(
                                            right_cursor_x - pill_w,
                                            rect.center().y - pill_h * 0.5,
                                        ),
                                        egui::vec2(pill_w, pill_h),
                                    );
                                    ui.painter().rect_filled(
                                        pill_rect,
                                        egui::Rounding::same(4.0),
                                        pill_fill,
                                    );
                                    let text_pos = egui::pos2(
                                        pill_rect.left() + 5.0,
                                        rect.center().y - dev_galley.size().y * 0.5,
                                    );
                                    ui.painter()
                                        .galley(text_pos, dev_galley, palette.text_primary);
                                    right_cursor_x = pill_rect.left() - 6.0;
                                }

                                let mut left_x = rect.left() + 8.0;
                                if let ContentBadge::Color(c) = badge {
                                    let swatch_color =
                                        egui::Color32::from_rgba_unmultiplied(c.0, c.1, c.2, c.3);
                                    let swatch_rect = egui::Rect::from_min_size(
                                        egui::pos2(left_x, rect.center().y - 5.0),
                                        egui::vec2(10.0, 10.0),
                                    );
                                    ui.painter().rect_filled(
                                        swatch_rect,
                                        egui::Rounding::same(3.0),
                                        swatch_color,
                                    );
                                    ui.painter().rect_stroke(
                                        swatch_rect,
                                        egui::Rounding::same(3.0),
                                        egui::Stroke::new(1.0_f32, swatch_border),
                                    );
                                    left_x += 16.0;
                                }

                                let max_text_width = (right_cursor_x - left_x).max(20.0);
                                let mut job = egui::text::LayoutJob::single_section(
                                    preview.into_owned(),
                                    egui::TextFormat {
                                        font_id: egui::FontId::proportional(14.0),
                                        color: palette.text_primary,
                                        ..Default::default()
                                    },
                                );
                                job.wrap = egui::epaint::text::TextWrapping {
                                    max_width: max_text_width,
                                    max_rows: 1,
                                    break_anywhere: true,
                                    overflow_character: Some('…'),
                                };
                                let text_galley = ui.painter().layout_job(job);
                                let text_pos = egui::pos2(
                                    left_x,
                                    rect.center().y - text_galley.size().y * 0.5,
                                );
                                ui.painter()
                                    .galley(text_pos, text_galley, palette.text_primary);

                                if anim > 0.01 {
                                    let details_rect = egui::Rect::from_min_max(
                                        row_rect.min + egui::vec2(8.0, base_height),
                                        row_rect.max - egui::vec2(8.0, 4.0),
                                    );
                                    if details_rect.height() > 2.0 {
                                        row_ui.allocate_new_ui(
                                            egui::UiBuilder::new().max_rect(details_rect),
                                            |exp_ui| {
                                                exp_ui.set_clip_rect(
                                                    details_rect.intersect(exp_ui.clip_rect()),
                                                );
                                                Self::render_expanded_details(
                                                    exp_ui,
                                                    entry,
                                                    badge,
                                                    dark_mode,
                                                    anim,
                                                    palette.text_primary,
                                                    palette.text_muted,
                                                );
                                            },
                                        );

                                        let hint_alpha = (120.0 * anim).round() as u8;
                                        let hint_color = if dark_mode {
                                            egui::Color32::from_white_alpha(hint_alpha)
                                        } else {
                                            egui::Color32::from_black_alpha(hint_alpha)
                                        };
                                        row_ui.painter().text(
                                            details_rect.right_bottom(),
                                            egui::Align2::RIGHT_BOTTOM,
                                            "Press Enter to paste",
                                            egui::FontId::proportional(11.0),
                                            hint_color,
                                        );
                                    }
                                }

                                let body_clicked = is_hovered
                                    && ui.ctx().input(|i| {
                                        i.pointer.primary_clicked()
                                            && i.pointer
                                                .interact_pos()
                                                .is_some_and(|p| row_rect.contains(p))
                                    });
                                if resp.clicked() || body_clicked {
                                    clicked_payload = Some(entry.content.clone());
                                }
                                if is_selected && (up || down) {
                                    resp.scroll_to_me(Some(egui::Align::Center));
                                }
                            }
                            let keep_locked =
                                was_animating && !pointer_moved && prev_hover_id.is_some();
                            let committed_hover = if keep_locked {
                                prev_hover_id
                            } else {
                                next_hover_id
                            };
                            ui.ctx().data_mut(|d| {
                                d.insert_temp(hover_state_id, committed_hover);
                                d.insert_temp(anim_lock_id, next_animating);
                            });
                        });
                }

                if let Some(payload) = clicked_payload {
                    self.paste_or_copy_payload(snap.generation, payload);
                    return;
                }

                if self.config.show_sync_footer && !self.show_preferences {
                    let active_peers = self.active_peer_count();
                    let mut pair_clicked = false;
                    ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
                        ui.add_space(4.0);
                        ui.allocate_ui_with_layout(
                            egui::vec2(ui.available_width(), 20.0),
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| {
                                ui.add_space(8.0);
                                let (dot_rect, _) = ui.allocate_exact_size(
                                    egui::vec2(8.0, 8.0),
                                    egui::Sense::hover(),
                                );
                                let dot_color = if active_peers > 0 {
                                    egui::Color32::from_rgb(74, 222, 128)
                                } else {
                                    hint_color
                                };
                                ui.painter()
                                    .circle_filled(dot_rect.center(), 3.5, dot_color);
                                ui.add_space(5.0);
                                let status_text = if active_peers == 1 {
                                    "1 Peer".to_owned()
                                } else if active_peers > 1 {
                                    format!("{active_peers} Peers")
                                } else {
                                    "Local Only".to_owned()
                                };
                                ui.label(
                                    egui::RichText::new(status_text)
                                        .size(11.5)
                                        .color(hint_color),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        ui.add_space(8.0);
                                        let pair_id = ui.id().with("pair_device_btn");
                                        let hovered = ui.ctx().memory(|m| {
                                            m.data.get_temp::<bool>(pair_id).unwrap_or(false)
                                        });
                                        let pair_color = if hovered {
                                            palette.text_primary
                                        } else {
                                            hint_color
                                        };
                                        let pair_text = egui::RichText::new("Pair Device")
                                            .size(11.5)
                                            .color(pair_color);
                                        let pair_btn = ui
                                            .add(
                                                egui::Label::new(pair_text)
                                                    .selectable(false)
                                                    .sense(egui::Sense::click()),
                                            )
                                            .on_hover_cursor(egui::CursorIcon::PointingHand);
                                        let is_hovered = pair_btn.hovered();
                                        ui.ctx().memory_mut(|m| {
                                            m.data.insert_temp(pair_id, is_hovered)
                                        });
                                        if pair_btn.clicked() {
                                            pair_clicked = true;
                                        }
                                    },
                                );
                            },
                        );

                        ui.add_space(4.0);
                        ui.painter().hline(
                            ui.max_rect().x_range(),
                            ui.cursor().min.y,
                            egui::Stroke::new(1.0_f32, sep_color),
                        );
                    });
                    if pair_clicked {
                        self.trigger_pair_device_prompt(ctx, search_id);
                    }
                }
            });
    }

    fn format_relative_age_verbose(now_ms: i64, copied_at_ms: i64) -> String {
        let elapsed_secs = now_ms.saturating_sub(copied_at_ms).max(0) / 1000;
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

    fn render_expanded_details(
        ui: &mut egui::Ui,
        entry: &ClipboardEntry,
        badge: ContentBadge,
        dark_mode: bool,
        anim: f32,
        text_primary: egui::Color32,
        text_muted: egui::Color32,
    ) {
        let pill_alpha = (18.0 * anim).round() as u8;
        let pill_fill = if dark_mode {
            egui::Color32::from_white_alpha(pill_alpha)
        } else {
            egui::Color32::from_black_alpha(pill_alpha)
        };
        let swatch_alpha = (60.0 * anim).round() as u8;
        let swatch_border = if dark_mode {
            egui::Color32::from_white_alpha(swatch_alpha)
        } else {
            egui::Color32::from_black_alpha(swatch_alpha)
        };
        let body_alpha = (200.0 * anim).round() as u8;
        let body_color = if dark_mode {
            egui::Color32::from_white_alpha(body_alpha)
        } else {
            egui::Color32::from_black_alpha(body_alpha)
        };
        let age = Self::format_relative_age_verbose(now_epoch_ms(), entry.copied_at_ms);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(6.0, 4.0);
            ui.horizontal(|ui| {
                egui::Frame {
                    fill: pill_fill,
                    rounding: egui::Rounding::same(4.0),
                    inner_margin: egui::Margin::symmetric(6.0, 2.0),
                    ..Default::default()
                }
                .show(ui, |ui| {
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(badge.label())
                                .size(10.0)
                                .color(text_primary.gamma_multiply(anim)),
                        )
                        .selectable(false),
                    );
                });

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(age)
                                .size(10.5)
                                .color(text_muted.gamma_multiply(anim)),
                        )
                        .selectable(false),
                    );
                });
            });

            if let ContentBadge::Color(c) = badge {
                let c = egui::Color32::from_rgba_unmultiplied(c.0, c.1, c.2, c.3);
                let (swatch_rect, _) = ui.allocate_exact_size(
                    egui::vec2(ui.available_width(), 20.0),
                    egui::Sense::hover(),
                );
                ui.painter().rect_filled(
                    swatch_rect,
                    egui::Rounding::same(4.0),
                    c.gamma_multiply(anim),
                );
                ui.painter().rect_stroke(
                    swatch_rect,
                    egui::Rounding::same(4.0),
                    egui::Stroke::new(1.0_f32, swatch_border),
                );
            }

            let scroll_max_h = (ui.available_height() - 22.0).clamp(1.0, 100.0 * anim);
            egui::ScrollArea::vertical()
                .id_salt(ui.id().with("accordion_body").with(entry.id))
                .max_height(scroll_max_h)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    let text = match badge {
                        ContentBadge::Json
                        | ContentBadge::Color(_)
                        | ContentBadge::Multiline(_) => egui::RichText::new(&entry.content)
                            .size(12.0)
                            .monospace()
                            .color(body_color),
                        ContentBadge::Url | ContentBadge::Plain => {
                            egui::RichText::new(&entry.content)
                                .size(12.0)
                                .color(body_color)
                        }
                    };
                    ui.add(egui::Label::new(text).wrap().selectable(false));
                });
        });
    }

    fn render_preferences_body(
        &mut self,
        ui: &mut egui::Ui,
        body_height: f32,
        dark_mode: bool,
        palette: &GlassPalette,
    ) {
        let active_pill = if dark_mode {
            egui::Color32::from_white_alpha(28)
        } else {
            egui::Color32::from_black_alpha(24)
        };
        let hover_pill = if dark_mode {
            egui::Color32::from_white_alpha(14)
        } else {
            egui::Color32::from_black_alpha(12)
        };
        let capsule_bg = if dark_mode {
            egui::Color32::from_white_alpha(16)
        } else {
            egui::Color32::from_black_alpha(14)
        };

        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), body_height),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                egui::Frame::none()
                    .inner_margin(egui::Margin::symmetric(8.0, 6.0))
                    .show(ui, |ui| {
                        let tabs: [(PreferencesTab, &str, &str, &[u8]); 4] = [
                            (
                                PreferencesTab::General,
                                "General",
                                "bytes://tab_gear.svg",
                                include_bytes!("../assets/gear.svg"),
                            ),
                            (
                                PreferencesTab::Appearance,
                                "Appearance",
                                "bytes://tab_sliders.svg",
                                include_bytes!("../assets/sliders.svg"),
                            ),
                            (
                                PreferencesTab::LanSync,
                                "LAN Sync",
                                "bytes://tab_wifi.svg",
                                include_bytes!("../assets/wifi.svg"),
                            ),
                            (
                                PreferencesTab::Storage,
                                "Storage",
                                "bytes://tab_db.svg",
                                include_bytes!("../assets/database.svg"),
                            ),
                        ];

                        ui.columns(4, |cols| {
                            for (idx, (tab, label, uri, bytes)) in tabs.into_iter().enumerate() {
                                let col_ui = &mut cols[idx];
                                let selected = self.prefs_tab == tab;
                                let (rect, resp) = col_ui.allocate_exact_size(
                                    egui::vec2(col_ui.available_width(), 48.0),
                                    egui::Sense::click(),
                                );
                                let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
                                if selected {
                                    col_ui.painter().rect_filled(
                                        rect.shrink2(egui::vec2(2.0, 0.0)),
                                        egui::Rounding::same(6.0),
                                        active_pill,
                                    );
                                } else if resp.hovered() {
                                    col_ui.painter().rect_filled(
                                        rect.shrink2(egui::vec2(2.0, 0.0)),
                                        egui::Rounding::same(6.0),
                                        hover_pill,
                                    );
                                }
                                let tint = if selected {
                                    palette.text_primary
                                } else {
                                    palette.text_muted
                                };
                                col_ui.allocate_new_ui(
                                    egui::UiBuilder::new().max_rect(rect),
                                    |ui| {
                                        ui.vertical_centered(|ui| {
                                            ui.add_space(6.0);
                                            ui.add(
                                                egui::Image::from_bytes(uri, bytes)
                                                    .fit_to_exact_size(egui::vec2(16.0, 16.0))
                                                    .tint(tint),
                                            );
                                            ui.add_space(4.0);
                                            ui.add(
                                                egui::Label::new(
                                                    egui::RichText::new(label)
                                                        .size(11.0)
                                                        .color(tint),
                                                )
                                                .selectable(false),
                                            );
                                        });
                                    },
                                );
                                if resp.clicked() {
                                    self.prefs_tab = tab;
                                    self.recording_hotkey = false;
                                }
                            }
                        });
                    });

                ui.painter().hline(
                    ui.max_rect().x_range(),
                    ui.cursor().min.y,
                    egui::Stroke::new(1.0_f32, palette.pill_stroke),
                );

                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing = egui::vec2(10.0, 10.0);
                        egui::Frame::none()
                            .inner_margin(egui::Margin::symmetric(14.0, 12.0))
                            .show(ui, |ui| match self.prefs_tab {
                                PreferencesTab::General => {
                                    self.render_general_tab(ui, capsule_bg, active_pill, palette);
                                }
                                PreferencesTab::Storage => {
                                    self.render_storage_tab(ui, active_pill, palette);
                                }
                                PreferencesTab::Appearance => {
                                    self.render_appearance_tab(ui, palette);
                                }
                                PreferencesTab::Ignore => {
                                    self.render_ignore_tab(ui, capsule_bg, palette);
                                }
                                PreferencesTab::LanSync => {
                                    self.render_lan_sync_tab(ui, capsule_bg, palette);
                                }
                            });
                    });
            },
        );
    }

    fn render_grid_label(ui: &mut egui::Ui, text: &str, palette: &GlassPalette) {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.set_min_width(105.0);
            ui.label(
                egui::RichText::new(text)
                    .size(12.5)
                    .color(palette.text_muted),
            );
        });
    }

    fn render_general_tab(
        &mut self,
        ui: &mut egui::Ui,
        capsule_bg: egui::Color32,
        active_pill: egui::Color32,
        palette: &GlassPalette,
    ) {
        egui::Grid::new("settings_form_grid")
            .num_columns(2)
            .spacing([14.0, 12.0])
            .show(ui, |ui| {
                Self::render_grid_label(ui, "Startup:", palette);
                let mut launch_login = self.config.launch_at_login;
                if ui
                    .checkbox(&mut launch_login, "Launch at login")
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .changed()
                {
                    self.config.launch_at_login = launch_login;
                    let _ = self.store.save_bool_config("launch_at_login", launch_login);
                    if let Err(err) = (self.auto_launch_setter)(launch_login) {
                        self.status_banner = Some(format!("Auto-launch error: {err}"));
                    }
                }
                ui.end_row();

                Self::render_grid_label(ui, "Open Blip:", palette);
                ui.horizontal(|ui| {
                    let displayed = self.recorded_hotkey_draft.unwrap_or(self.current_hotkey);
                    let capsule_text = if self.recording_hotkey {
                        "Press shortcut…".to_owned()
                    } else {
                        format_hotkey_display(displayed)
                    };
                    egui::Frame {
                        fill: capsule_bg,
                        stroke: egui::Stroke::new(1.0_f32, palette.pill_stroke),
                        rounding: egui::Rounding::same(10.0),
                        inner_margin: egui::Margin::symmetric(8.0, 3.0),
                        ..Default::default()
                    }
                    .show(ui, |ui| {
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(capsule_text)
                                    .size(12.0)
                                    .color(palette.text_primary),
                            )
                            .selectable(false),
                        );
                    });
                    if ui
                        .small_button(if self.recording_hotkey {
                            "Listening…"
                        } else {
                            "Record"
                        })
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked()
                    {
                        self.recording_hotkey = !self.recording_hotkey;
                    }
                    if let Some(draft) = self.recorded_hotkey_draft {
                        if ui
                            .small_button("Save")
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .clicked()
                        {
                            self.apply_new_hotkey(draft);
                        }
                    }
                    if ui
                        .small_button("×")
                        .on_hover_text("Reset shortcut to default")
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked()
                    {
                        self.apply_new_hotkey(default_hotkey());
                    }
                });
                ui.end_row();

                Self::render_grid_label(ui, "Delete Item:", palette);
                ui.horizontal(|ui| {
                    #[cfg(target_os = "macos")]
                    let del_label = "⌘ Delete";
                    #[cfg(not(target_os = "macos"))]
                    let del_label = "Ctrl+Del";
                    egui::Frame {
                        fill: capsule_bg,
                        stroke: egui::Stroke::new(1.0_f32, palette.pill_stroke),
                        rounding: egui::Rounding::same(10.0),
                        inner_margin: egui::Margin::symmetric(8.0, 3.0),
                        ..Default::default()
                    }
                    .show(ui, |ui| {
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(del_label)
                                    .size(12.0)
                                    .color(palette.text_primary),
                            )
                            .selectable(false),
                        );
                    });
                });
                ui.end_row();

                Self::render_grid_label(ui, "Search Mode:", palette);
                ui.horizontal(|ui| {
                    for (mode, label) in [
                        (SearchMode::Fuzzy, "Fuzzy"),
                        (SearchMode::Exact, "Exact"),
                        (SearchMode::StartsWith, "Starts with"),
                    ] {
                        let selected = self.config.search_mode == mode;
                        let btn = egui::Button::new(egui::RichText::new(label).size(12.0).color(
                            if selected {
                                palette.text_primary
                            } else {
                                palette.text_muted
                            },
                        ))
                        .fill(if selected {
                            active_pill
                        } else {
                            egui::Color32::TRANSPARENT
                        })
                        .rounding(egui::Rounding::same(5.0));
                        if ui
                            .add(btn)
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .clicked()
                        {
                            self.config.search_mode = mode;
                            let _ = self.store.save_search_mode(mode);
                            self.picker.set_search_mode(mode);
                            self.picker.refilter(&self.query);
                        }
                    }
                });
                ui.end_row();

                Self::render_grid_label(ui, "Behavior:", palette);
                ui.vertical(|ui| {
                    let mut paste_auto = self.config.paste_automatically;
                    if ui
                        .checkbox(&mut paste_auto, "Paste on Enter")
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .changed()
                    {
                        self.config.paste_automatically = paste_auto;
                        let _ = self
                            .store
                            .save_bool_config("paste_automatically", paste_auto);
                    }
                    let mut show_nums = self.config.show_quick_paste_numbers;
                    if ui
                        .checkbox(&mut show_nums, "Quick-paste (⌘1 - ⌘9)")
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .changed()
                    {
                        self.config.show_quick_paste_numbers = show_nums;
                        let _ = self
                            .store
                            .save_bool_config("show_quick_paste_numbers", show_nums);
                    }
                });
                ui.end_row();
            });
    }

    fn render_storage_tab(
        &mut self,
        ui: &mut egui::Ui,
        active_pill: egui::Color32,
        palette: &GlassPalette,
    ) {
        egui::Grid::new("settings_storage_grid")
            .num_columns(2)
            .spacing([14.0, 12.0])
            .show(ui, |ui| {
                Self::render_grid_label(ui, "History Limit:", palette);
                ui.horizontal(|ui| {
                    for limit in [50_usize, 100, 200, 500] {
                        let selected = self.config.history_limit == limit;
                        let btn = egui::Button::new(
                            egui::RichText::new(limit.to_string())
                                .size(12.0)
                                .color(if selected {
                                    palette.text_primary
                                } else {
                                    palette.text_muted
                                }),
                        )
                        .fill(if selected {
                            active_pill
                        } else {
                            egui::Color32::TRANSPARENT
                        })
                        .rounding(egui::Rounding::same(5.0));
                        if ui
                            .add(btn)
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .clicked()
                        {
                            self.config.history_limit = limit;
                            if self.store.save_history_limit(limit).is_ok() {
                                self.picker.set_history_limit(limit);
                                let _ = self.picker.load_from_store(&self.store, &self.query);
                                self.cached_db_count = self.store.count().unwrap_or(0);
                            }
                        }
                    }
                });
                ui.end_row();

                Self::render_grid_label(ui, "Database:", palette);
                ui.label(
                    egui::RichText::new(format!("{} stored items", self.cached_db_count))
                        .size(13.0)
                        .color(palette.text_primary),
                );
                ui.end_row();
            });
    }

    fn render_appearance_tab(&mut self, ui: &mut egui::Ui, palette: &GlassPalette) {
        egui::Grid::new("settings_appearance_grid")
            .num_columns(2)
            .spacing([14.0, 12.0])
            .show(ui, |ui| {
                Self::render_grid_label(ui, "Menu Bar:", palette);
                let mut show_menu = self.config.show_menu_bar_icon;
                if ui
                    .checkbox(&mut show_menu, "Show menu bar icon")
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .changed()
                {
                    self.config.show_menu_bar_icon = show_menu;
                    let _ = self.store.save_bool_config("show_menu_bar_icon", show_menu);
                    self.platform.set_status_item_visible(show_menu);
                }
                ui.end_row();

                Self::render_grid_label(ui, "Footer:", palette);
                let mut show_footer = self.config.show_sync_footer;
                if ui
                    .checkbox(&mut show_footer, "Show sync footer")
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .changed()
                {
                    self.config.show_sync_footer = show_footer;
                    let _ = self.store.save_bool_config("show_sync_footer", show_footer);
                }
                ui.end_row();
            });
    }

    fn render_ignore_tab(
        &mut self,
        ui: &mut egui::Ui,
        capsule_bg: egui::Color32,
        palette: &GlassPalette,
    ) {
        ui.label(
            egui::RichText::new(
                "Password managers (ConcealedType, TransientType, 1Password, and Windows ExcludeClipboardContentFromMonitorProcessing) are always blocked automatically.",
            )
            .size(12.0)
            .color(palette.text_muted),
        );
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.ignore_input)
                    .hint_text("Keyword or app bundle ID…")
                    .desired_width(260.0),
            );
            ui.add_space(6.0);
            if ui
                .button("Add")
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .clicked()
            {
                let candidate = self.ignore_input.trim().to_owned();
                if !candidate.is_empty()
                    && !self
                        .config
                        .ignored_keywords
                        .iter()
                        .any(|k| k.eq_ignore_ascii_case(&candidate))
                {
                    self.config.ignored_keywords.push(candidate);
                    let _ = self
                        .store
                        .save_ignored_keywords(&self.config.ignored_keywords);
                    if let Some(ref watcher) = self.watcher {
                        watcher.set_ignored_keywords(self.config.ignored_keywords.clone());
                    }
                }
                self.ignore_input.clear();
            }
        });
        ui.add_space(8.0);
        let mut remove_idx = None;
        for (idx, kw) in self.config.ignored_keywords.iter().enumerate() {
            egui::Frame {
                fill: capsule_bg,
                rounding: egui::Rounding::same(5.0),
                inner_margin: egui::Margin::symmetric(8.0, 4.0),
                ..Default::default()
            }
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(kw)
                            .size(12.5)
                            .color(palette.text_primary),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .small_button("Remove")
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .clicked()
                        {
                            remove_idx = Some(idx);
                        }
                    });
                });
            });
            ui.add_space(4.0);
        }
        if let Some(idx) = remove_idx {
            self.config.ignored_keywords.remove(idx);
            let _ = self
                .store
                .save_ignored_keywords(&self.config.ignored_keywords);
            if let Some(ref watcher) = self.watcher {
                watcher.set_ignored_keywords(self.config.ignored_keywords.clone());
            }
        }

        ui.add_space(12.0);
        ui.label(
            egui::RichText::new("Excluded Apps")
                .size(13.0)
                .strong()
                .color(palette.text_primary),
        );
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.excluded_app_input)
                    .hint_text("App name or executable…")
                    .desired_width(260.0),
            );
            ui.add_space(6.0);
            if ui
                .button("Add")
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .clicked()
            {
                let candidate = self.excluded_app_input.trim().to_owned();
                if !candidate.is_empty()
                    && !self
                        .config
                        .excluded_apps
                        .iter()
                        .any(|a| a.eq_ignore_ascii_case(&candidate))
                {
                    self.config.excluded_apps.push(candidate);
                    let _ = self.store.save_excluded_apps(&self.config.excluded_apps);
                    if let Some(ref watcher) = self.watcher {
                        watcher.set_excluded_apps(self.config.excluded_apps.clone());
                    }
                }
                self.excluded_app_input.clear();
            }
        });
        ui.add_space(8.0);
        let mut remove_app_idx = None;
        for (idx, app) in self.config.excluded_apps.iter().enumerate() {
            egui::Frame {
                fill: capsule_bg,
                rounding: egui::Rounding::same(5.0),
                inner_margin: egui::Margin::symmetric(8.0, 4.0),
                ..Default::default()
            }
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(app)
                            .size(12.5)
                            .color(palette.text_primary),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .small_button("Remove")
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .clicked()
                        {
                            remove_app_idx = Some(idx);
                        }
                    });
                });
            });
            ui.add_space(4.0);
        }
        if let Some(idx) = remove_app_idx {
            self.config.excluded_apps.remove(idx);
            let _ = self.store.save_excluded_apps(&self.config.excluded_apps);
            if let Some(ref watcher) = self.watcher {
                watcher.set_excluded_apps(self.config.excluded_apps.clone());
            }
        }
    }

    fn render_lan_sync_tab(
        &mut self,
        ui: &mut egui::Ui,
        capsule_bg: egui::Color32,
        palette: &GlassPalette,
    ) {
        let local_id = self
            .sync_handle
            .as_ref()
            .map_or("unavailable", SyncHandle::local_peer_id);
        ui.label(
            egui::RichText::new(format!(
                "Local Peer ID: {local_id}  ·  Active Peers: {}",
                self.active_peer_count()
            ))
            .size(12.5)
            .color(palette.text_primary),
        );
        ui.add_space(8.0);
        if ui
            .button("Generate Pairing PIN")
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .clicked()
        {
            self.handle_slash_command(SlashCommand::OpenPairingWindow);
        }
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.pair_target_input)
                    .hint_text("Target IP / host")
                    .desired_width(160.0),
            );
            ui.add_space(6.0);
            ui.add(
                egui::TextEdit::singleline(&mut self.pair_pin_input)
                    .hint_text("6-digit PIN")
                    .desired_width(100.0),
            );
            ui.add_space(6.0);
            if ui
                .button("Connect")
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .clicked()
            {
                let target = self.pair_target_input.trim().to_owned();
                let pin = self.pair_pin_input.trim().to_owned();
                if !target.is_empty() && !pin.is_empty() {
                    self.handle_slash_command(SlashCommand::PairWithPeer { target, pin });
                    self.pair_pin_input.clear();
                }
            }
        });
        ui.add_space(10.0);
        ui.label(
            egui::RichText::new("Paired Devices")
                .strong()
                .size(12.5)
                .color(palette.text_muted),
        );
        ui.add_space(4.0);
        if self.cached_trusted_peers.is_empty() {
            ui.label(
                egui::RichText::new("No paired devices yet.")
                    .size(12.0)
                    .color(palette.text_muted),
            );
        } else {
            let mut remove_peer_id = None;
            for peer in &self.cached_trusted_peers {
                egui::Frame {
                    fill: capsule_bg,
                    rounding: egui::Rounding::same(5.0),
                    inner_margin: egui::Margin::symmetric(8.0, 4.0),
                    ..Default::default()
                }
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(format!(
                                "{} ({})",
                                peer.display_name, peer.peer_id
                            ))
                            .size(12.0)
                            .color(palette.text_primary),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .small_button("Remove")
                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                .clicked()
                            {
                                remove_peer_id = Some(peer.peer_id.clone());
                            }
                        });
                    });
                });
                ui.add_space(4.0);
            }
            if let Some(peer_id) = remove_peer_id {
                let _ = self.store.remove_trusted_peer(&peer_id);
                self.refresh_trusted_peers();
            }
        }
    }

    fn apply_new_hotkey(&mut self, new_hotkey: HotKey) {
        if let Some(ref mut rebinder) = self.hotkey_rebinder {
            if let Err(err) = rebinder.rebind(new_hotkey) {
                self.status_banner = Some(format!("Hotkey update failed: {err}"));
                return;
            }
        }
        let encoded = serialize_hotkey(new_hotkey);
        if let Err(err) = self.store.set_config(CONFIG_KEY_GLOBAL_HOTKEY, &encoded) {
            self.status_banner = Some(format!("Failed to save hotkey: {err}"));
            return;
        }
        self.current_hotkey = new_hotkey;
        self.recorded_hotkey_draft = None;
        self.recording_hotkey = false;
        self.status_banner = Some(format!(
            "Shortcut set to {}",
            format_hotkey_display(new_hotkey)
        ));
    }

    fn clear_clipboard_and_history(&mut self) {
        if let Err(err) = self.store.clear_all() {
            self.status_banner = Some(format!("Failed to clear history: {err}"));
            return;
        }
        if let Err(err) = (self.clipboard_clearer)() {
            self.status_banner = Some(format!("Cleared history; OS clipboard error: {err}"));
        } else {
            self.status_banner = None;
        }
        self.picker.clear();
        self.query.clear();
    }

    fn refresh_trusted_peers(&mut self) {
        let peers = self.store.list_trusted_peers().unwrap_or_default();
        self.trusted_peer_ids = peers.iter().map(|p| p.peer_id.clone()).collect();
        self.cached_trusted_peers = peers;
    }

    fn active_peer_count(&self) -> usize {
        let Some(ref sync) = self.sync_handle else {
            return 0;
        };
        sync.discovered_peers()
            .into_iter()
            .filter(|peer| self.trusted_peer_ids.contains(&peer.peer_id))
            .count()
    }

    fn trigger_pair_device_prompt(&mut self, ctx: &egui::Context, search_id: egui::Id) {
        self.query = "/pair ".to_owned();
        self.picker.refilter(&self.query);
        self.handle_slash_command(SlashCommand::OpenPairingWindow);
        ctx.memory_mut(|m| m.request_focus(search_id));
        if let Some(mut state) = egui::TextEdit::load_state(ctx, search_id) {
            let ccursor = egui::text::CCursor::new(self.query.chars().count());
            state
                .cursor
                .set_char_range(Some(egui::text::CCursorRange::one(ccursor)));
            state.store(ctx, search_id);
        }
    }

    fn handle_slash_command(&mut self, cmd: SlashCommand) {
        let Some(ref sync) = self.sync_handle else {
            self.status_banner = Some("LAN sync unavailable".to_owned());
            return;
        };
        match cmd {
            SlashCommand::OpenPairingWindow => {
                let (name, pin) = sync.open_pairing_window();
                self.status_banner = Some(format!(
                    "Pairing open (60s) as '{name}' — run: /pair {name} {pin}"
                ));
            }
            SlashCommand::PairWithPeer { target, pin } => {
                self.status_banner = Some(match sync.start_pair_with_target(target, pin) {
                    Ok(()) => "Pairing in progress…".to_owned(),
                    Err(err) => format!("Pairing failed: {err}"),
                });
            }
            SlashCommand::ListPeers => {
                let trusted = self.store.list_trusted_peers().unwrap_or_default();
                let discovered = sync.discovered_peers();
                self.status_banner = Some(format!(
                    "Trusted: {} | Discovered on LAN: {}",
                    trusted
                        .iter()
                        .map(|p| p.display_name.as_str())
                        .collect::<Vec<_>>()
                        .join(", "),
                    discovered
                        .iter()
                        .map(|p| format!("{} ({})", p.display_name, p.addr))
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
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

impl eframe::App for BlipApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        egui::Color32::TRANSPARENT.to_normalized_gamma_f32()
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if let Some(deadline) = self.pending_idle_trim_at {
            let window_reopened = self.visibility.is_visible() && !self.was_visible;
            if window_reopened || self.show_preferences {
                self.pending_idle_trim_at = None;
            } else if Instant::now() >= deadline {
                self.pending_idle_trim_at = None;
                reclaim_idle_memory();
            }
        }
        let had_pending = self.pending_idle_trim_at.is_some();
        self.step_ui(ctx);
        if !had_pending && self.pending_idle_trim_at.is_some() {
            ctx.request_repaint_after(Duration::from_millis(160));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::db::EntryOrigin;
    use crate::hotkey::tests::RecordingSink;

    #[derive(Default)]
    struct RecordingPlatformWindow {
        events: Mutex<Vec<String>>,
        fail_restore: bool,
    }

    impl RecordingPlatformWindow {
        fn recorded(&self) -> Vec<String> {
            self.events
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
        }
    }

    impl PlatformWindow for RecordingPlatformWindow {
        fn show_near_cursor(&self, panel_width: f32, panel_height: f32, _pixels_per_point: f32) {
            self.events
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(format!("show:{panel_width}x{panel_height}"));
        }

        fn hide_and_restore_focus(&self, restore_focus: bool) -> bool {
            self.events
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(format!("hide:restore={restore_focus}"));
            !self.fail_restore
        }

        fn clear_stored_foreground(&self) {
            self.events
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push("clear_fg".to_owned());
        }
    }

    fn run_pass(
        app: &mut BlipApp,
        ctx: &egui::Context,
        raw_input: egui::RawInput,
    ) -> egui::FullOutput {
        ctx.run(raw_input, |ctx| {
            app.step_ui(ctx);
        })
    }

    fn key_event(key: egui::Key, modifiers: egui::Modifiers) -> egui::RawInput {
        let mut input = egui::RawInput::default();
        input.events.push(egui::Event::Key {
            key,
            physical_key: Some(key),
            pressed: true,
            repeat: false,
            modifiers,
        });
        input
    }

    #[test]
    fn native_options_enforce_glow_hidden_borderless_always_on_top_viewport() {
        let opts = build_native_options();
        assert_eq!(opts.renderer, eframe::Renderer::Glow);
        assert_eq!(opts.viewport.visible, Some(false));
        assert_eq!(opts.viewport.transparent, Some(true));
        assert_eq!(opts.viewport.decorations, Some(false));
        assert_eq!(opts.viewport.active, Some(true));
        assert_eq!(opts.viewport.taskbar, Some(false));
        assert_eq!(
            opts.viewport.window_level,
            Some(egui::WindowLevel::AlwaysOnTop)
        );
        assert_eq!(
            opts.viewport.inner_size,
            Some(egui::vec2(HIDDEN_IDLE_SIZE[0], HIDDEN_IDLE_SIZE[1]))
        );
        assert!(opts.event_loop_builder.is_some());
    }

    #[test]
    fn first_frame_reasserts_hidden_viewport_to_override_eframe_first_frame_show() {
        let visibility = Arc::new(VisibilityState::new());
        let sink = Arc::new(RecordingSink::default());
        let platform = Arc::new(RecordingPlatformWindow::default());
        let store = ClipboardStore::open_in_memory().unwrap();
        let suppression = Arc::new(SuppressionRegistry::new());
        let mut app = BlipApp::new(
            Arc::clone(&visibility),
            sink.clone(),
            platform.clone(),
            store,
            suppression,
            None,
        );
        let ctx = egui::Context::default();

        let _ = run_pass(&mut app, &ctx, egui::RawInput::default());
        assert!(!visibility.is_visible());
        assert_eq!(sink.recorded(), vec![false]);
        assert_eq!(platform.recorded(), vec!["hide:restore=false"]);
    }

    #[test]
    fn summon_positions_via_platform_window_and_requests_search_focus() {
        let visibility = Arc::new(VisibilityState::new());
        let sink = Arc::new(RecordingSink::default());
        let platform = Arc::new(RecordingPlatformWindow::default());
        let store = ClipboardStore::open_in_memory().unwrap();
        let suppression = Arc::new(SuppressionRegistry::new());
        let mut app = BlipApp::new(
            Arc::clone(&visibility),
            sink,
            platform.clone(),
            store,
            suppression,
            None,
        );
        let ctx = egui::Context::default();

        let _ = run_pass(&mut app, &ctx, egui::RawInput::default());
        assert!(visibility.toggle());
        let _ = run_pass(&mut app, &ctx, egui::RawInput::default());

        assert_eq!(
            platform.recorded(),
            vec!["hide:restore=false", "show:340x180"]
        );
        assert!(ctx.memory(|m| m.has_focus(egui::Id::new(SEARCH_INPUT_ID))));
    }

    #[test]
    fn escape_and_hotkey_toggle_restore_focus_while_focus_loss_does_not() {
        let visibility = Arc::new(VisibilityState::new());
        let sink = Arc::new(RecordingSink::default());
        let platform = Arc::new(RecordingPlatformWindow::default());
        let store = ClipboardStore::open_in_memory().unwrap();
        let suppression = Arc::new(SuppressionRegistry::new());
        let mut app = BlipApp::new(
            Arc::clone(&visibility),
            sink.clone(),
            platform.clone(),
            store,
            suppression,
            None,
        );
        let ctx = egui::Context::default();

        let _ = run_pass(&mut app, &ctx, egui::RawInput::default());

        // Session 1: summon, focus, then dismiss via Esc -> must restore focus (`restore=true`).
        assert!(visibility.toggle());
        let mut focused_in = egui::RawInput::default();
        focused_in
            .viewports
            .entry(egui::ViewportId::ROOT)
            .or_default()
            .focused = Some(true);
        let _ = run_pass(&mut app, &ctx, focused_in.clone());

        let _ = run_pass(
            &mut app,
            &ctx,
            key_event(egui::Key::Escape, egui::Modifiers::NONE),
        );
        assert!(!visibility.is_visible());

        // Session 2: summon with unfocused wakeup frame first -> must NOT self-dismiss until focus is observed.
        assert!(visibility.toggle());
        let mut unfocused_in = egui::RawInput::default();
        unfocused_in
            .viewports
            .entry(egui::ViewportId::ROOT)
            .or_default()
            .focused = Some(false);
        let _ = run_pass(&mut app, &ctx, unfocused_in.clone());
        assert!(
            visibility.is_visible(),
            "panel must NOT self-dismiss on unfocused wakeup frame"
        );

        // Once focus is acquired in Session 2, clicking outside (`focused = Some(false)`) -> must NOT restore prior hwnd (`restore=false`).
        let _ = run_pass(&mut app, &ctx, focused_in.clone());
        let _ = run_pass(&mut app, &ctx, unfocused_in);
        assert!(!visibility.is_visible());

        // Session 3: summon, then toggle closed via hotkey -> UI loop must run main-thread hide (`restore=true`).
        assert!(visibility.toggle());
        let _ = run_pass(&mut app, &ctx, focused_in);
        assert!(!visibility.toggle());
        let _ = run_pass(&mut app, &ctx, egui::RawInput::default());

        assert_eq!(
            platform.recorded(),
            vec![
                "hide:restore=false",
                "show:340x180",
                "hide:restore=true",
                "show:340x180",
                "clear_fg",
                "hide:restore=false",
                "show:340x180",
                "hide:restore=true",
            ]
        );
    }

    #[test]
    fn keyboard_navigation_selects_second_item_and_enter_triggers_suppression_hide_and_paste() {
        let visibility = Arc::new(VisibilityState::new());
        let sink = Arc::new(RecordingSink::default());
        let platform = Arc::new(RecordingPlatformWindow::default());
        let store = ClipboardStore::open_in_memory().unwrap();
        store
            .insert_entry("older-item", 100, EntryOrigin::Local)
            .unwrap();
        store
            .insert_entry("newer-item", 200, EntryOrigin::Local)
            .unwrap();
        let suppression = Arc::new(SuppressionRegistry::new());
        let pasted = Arc::new(Mutex::new(Vec::new()));
        let pasted_cb = Arc::clone(&pasted);

        let mut app = BlipApp::with_paste_launcher(
            Arc::clone(&visibility),
            sink,
            platform.clone(),
            store,
            Arc::clone(&suppression),
            None,
            Box::new(move |payload, _flag| {
                pasted_cb.lock().unwrap().push(payload);
            }),
        );
        let ctx = egui::Context::default();

        let _ = run_pass(&mut app, &ctx, egui::RawInput::default());
        assert!(visibility.toggle());
        let _ = run_pass(&mut app, &ctx, egui::RawInput::default());

        // Move selection down with Ctrl+N to "older-item", then hit Enter.
        let _ = run_pass(
            &mut app,
            &ctx,
            key_event(egui::Key::N, egui::Modifiers::CTRL),
        );
        let _ = run_pass(
            &mut app,
            &ctx,
            key_event(egui::Key::Enter, egui::Modifiers::NONE),
        );

        assert!(!visibility.is_visible());
        assert!(suppression.is_suppressed("older-item"));
        assert_eq!(*pasted.lock().unwrap(), vec!["older-item".to_owned()]);
        assert_eq!(
            platform.recorded(),
            vec!["hide:restore=false", "show:340x520", "hide:restore=true"]
        );
    }

    #[test]
    fn enter_aborts_paste_launcher_when_focus_restore_fails() {
        let visibility = Arc::new(VisibilityState::new());
        let sink = Arc::new(RecordingSink::default());
        let platform = Arc::new(RecordingPlatformWindow {
            events: Mutex::new(Vec::new()),
            fail_restore: true,
        });
        let store = ClipboardStore::open_in_memory().unwrap();
        store
            .insert_entry("only-item", 100, EntryOrigin::Local)
            .unwrap();
        let suppression = Arc::new(SuppressionRegistry::new());
        let pasted = Arc::new(Mutex::new(Vec::new()));
        let pasted_cb = Arc::clone(&pasted);

        let mut app = BlipApp::with_paste_launcher(
            Arc::clone(&visibility),
            sink,
            platform,
            store,
            suppression,
            None,
            Box::new(move |payload, _flag| {
                pasted_cb.lock().unwrap().push(payload);
            }),
        );
        let ctx = egui::Context::default();
        let _ = run_pass(&mut app, &ctx, egui::RawInput::default());
        assert!(visibility.toggle());
        let _ = run_pass(&mut app, &ctx, egui::RawInput::default());
        let _ = run_pass(
            &mut app,
            &ctx,
            key_event(egui::Key::Enter, egui::Modifiers::NONE),
        );

        assert!(!visibility.is_visible());
        assert!(pasted.lock().unwrap().is_empty());
    }

    #[test]
    fn clicking_row_dismisses_and_triggers_paste() {
        let visibility = Arc::new(VisibilityState::new());
        let sink = Arc::new(RecordingSink::default());
        let platform = Arc::new(RecordingPlatformWindow::default());
        let store = ClipboardStore::open_in_memory().unwrap();
        store
            .insert_entry("click-target", 100, EntryOrigin::Local)
            .unwrap();
        let suppression = Arc::new(SuppressionRegistry::new());
        let pasted = Arc::new(Mutex::new(Vec::new()));
        let pasted_cb = Arc::clone(&pasted);

        let mut app = BlipApp::with_paste_launcher(
            Arc::clone(&visibility),
            sink,
            platform,
            store,
            Arc::clone(&suppression),
            None,
            Box::new(move |payload, _flag| {
                pasted_cb.lock().unwrap().push(payload);
            }),
        );
        let ctx = egui::Context::default();
        let _ = run_pass(&mut app, &ctx, egui::RawInput::default());
        assert!(visibility.toggle());
        let _ = run_pass(&mut app, &ctx, egui::RawInput::default());

        // Simulate pointer press & release inside the first row (~y = 92 below header).
        let pos = egui::pos2(120.0, 92.0);
        let mut down = egui::RawInput::default();
        down.events.push(egui::Event::PointerMoved(pos));
        down.events.push(egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::NONE,
        });
        let _ = run_pass(&mut app, &ctx, down);

        let mut up = egui::RawInput::default();
        up.events.push(egui::Event::PointerMoved(pos));
        up.events.push(egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::NONE,
        });
        let _ = run_pass(&mut app, &ctx, up);

        assert!(!visibility.is_visible());
        assert!(suppression.is_suppressed("click-target"));
        assert_eq!(*pasted.lock().unwrap(), vec!["click-target".to_owned()]);
    }

    #[test]
    fn liquid_glass_frame_clear_color_and_relative_age_match_spec() {
        use eframe::App as _;

        let visibility = Arc::new(VisibilityState::new());
        let sink = Arc::new(RecordingSink::default());
        let platform = Arc::new(RecordingPlatformWindow::default());
        let store = ClipboardStore::open_in_memory().unwrap();
        let suppression = Arc::new(SuppressionRegistry::new());
        let app = BlipApp::new(visibility, sink, platform, store, suppression, None);
        assert_eq!(
            app.clear_color(&egui::Visuals::dark()),
            [0.0, 0.0, 0.0, 0.0]
        );

        let frame = glass_panel_frame(true, true);
        assert_eq!(frame.fill, egui::Color32::TRANSPARENT);
        assert_eq!(frame.rounding, egui::Rounding::same(12.0));
        assert_eq!(frame.inner_margin, egui::Margin::same(12.0));
        assert_eq!(frame.stroke, egui::Stroke::NONE);

        assert_eq!(
            glass_row_fill(true, true, false),
            egui::Color32::from_white_alpha(25)
        );
        assert_eq!(
            glass_row_fill(false, true, false),
            egui::Color32::from_black_alpha(25)
        );
        assert_eq!(format_relative_age(10_000, 10_000), "now");
        assert_eq!(format_relative_age(10_000, 20_000), "now");
        assert_eq!(format_relative_age(130_000, 10_000), "2m");
        assert_eq!(format_relative_age(7_210_000, 10_000), "2h");
    }

    #[test]
    fn pair_device_prompt_updates_query_focus_and_banner() {
        let visibility = Arc::new(VisibilityState::new());
        let sink = Arc::new(RecordingSink::default());
        let platform = Arc::new(RecordingPlatformWindow::default());
        let store = ClipboardStore::open_in_memory().unwrap();
        let suppression = Arc::new(SuppressionRegistry::new());
        let mut app = BlipApp::new(visibility.clone(), sink, platform, store, suppression, None);
        assert_eq!(app.active_peer_count(), 0);

        assert!(visibility.toggle());
        let ctx = egui::Context::default();
        let search_id = egui::Id::new(SEARCH_INPUT_ID);
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            app.step_ui(ctx);
            app.trigger_pair_device_prompt(ctx, search_id);
        });

        assert_eq!(app.query, "/pair ");
        assert_eq!(app.status_banner.as_deref(), Some("LAN sync unavailable"));
        assert!(ctx.memory(|m| m.has_focus(search_id)));
    }

    #[test]
    fn clear_clipboard_and_rebind_hotkey_update_store_picker_and_rebinder() {
        struct MockRebinder {
            current: HotKey,
            rebound: Arc<Mutex<Vec<HotKey>>>,
        }
        impl HotkeyRebinder for MockRebinder {
            fn current_hotkey(&self) -> HotKey {
                self.current
            }
            fn rebind(&mut self, new_hotkey: HotKey) -> Result<(), String> {
                self.current = new_hotkey;
                self.rebound
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(new_hotkey);
                Ok(())
            }
        }

        let visibility = Arc::new(VisibilityState::new());
        let sink = Arc::new(RecordingSink::default());
        let platform = Arc::new(RecordingPlatformWindow::default());
        let store = ClipboardStore::open_in_memory().unwrap();
        store
            .insert_entry("secret", 10, EntryOrigin::Local)
            .unwrap();
        let suppression = Arc::new(SuppressionRegistry::new());
        let cleared_os = Arc::new(AtomicBool::new(false));
        let cleared_flag = Arc::clone(&cleared_os);
        let rebound_log = Arc::new(Mutex::new(Vec::new()));

        let mut app = BlipApp::new(visibility.clone(), sink, platform, store, suppression, None)
            .with_clipboard_clearer(Box::new(move || {
                cleared_flag.store(true, std::sync::atomic::Ordering::SeqCst);
                Ok(())
            }))
            .with_hotkey_rebinder(Box::new(MockRebinder {
                current: default_hotkey(),
                rebound: Arc::clone(&rebound_log),
            }));

        app.picker.load_from_store(&app.store, "").unwrap();
        assert_eq!(app.picker.filtered_entries().count(), 1);

        app.clear_clipboard_and_history();
        assert!(cleared_os.load(std::sync::atomic::Ordering::SeqCst));
        assert_eq!(app.store.count().unwrap(), 0);
        assert_eq!(app.picker.filtered_entries().count(), 0);
        assert_eq!(app.status_banner, None);

        let new_hk = crate::hotkey::parse_hotkey("Alt+Shift+KeyB").unwrap();
        app.apply_new_hotkey(new_hk);
        assert_eq!(app.current_hotkey, new_hk);
        assert_eq!(
            *rebound_log.lock().unwrap_or_else(|e| e.into_inner()),
            vec![new_hk]
        );
        assert_eq!(
            app.store
                .get_config(CONFIG_KEY_GLOBAL_HOTKEY)
                .unwrap()
                .as_deref(),
            Some(serialize_hotkey(new_hk).as_str())
        );
    }

    #[test]
    fn live_preview_is_enabled_by_default_and_updates_on_keyboard_navigation() {
        let visibility = Arc::new(VisibilityState::new());
        let sink = Arc::new(RecordingSink::default());
        let platform = Arc::new(RecordingPlatformWindow::default());
        let store = ClipboardStore::open_in_memory().unwrap();
        store
            .insert_entry_from("{\"hello\": 1}", 100, EntryOrigin::Remote, Some("WorkMac"))
            .unwrap();
        store
            .insert_entry("https://example.com", 200, EntryOrigin::Local)
            .unwrap();
        let suppression = Arc::new(SuppressionRegistry::new());
        let mut app = BlipApp::new(visibility.clone(), sink, platform, store, suppression, None);

        assert_eq!(app.active_panel_dimensions(), (PANEL_WIDTH, PANEL_HEIGHT));
        assert!(visibility.toggle());
        let ctx = egui::Context::default();
        let down_input = egui::RawInput {
            events: vec![egui::Event::Key {
                key: egui::Key::ArrowDown,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
            ..Default::default()
        };
        let _ = ctx.run(down_input, |ctx| {
            app.step_ui(ctx);
        });
        assert_eq!(app.picker.selected_index(), 1);
        assert_eq!(
            app.picker.selected_entry().map(|e| e.content.as_str()),
            Some("{\"hello\": 1}")
        );
    }

    #[test]
    fn accordion_hover_expands_row_and_pushes_next_row_down() {
        let visibility = Arc::new(VisibilityState::new());
        let sink = Arc::new(RecordingSink::default());
        let platform = Arc::new(RecordingPlatformWindow::default());
        let store = ClipboardStore::open_in_memory().unwrap();
        store
            .insert_entry("second item\nline 2\nline 3", 100, EntryOrigin::Local)
            .unwrap();
        store
            .insert_entry(
                "first item\nline 2\nline 3\nline 4\nline 5\nline 6\nline 7\nline 8\nline 9",
                200,
                EntryOrigin::Local,
            )
            .unwrap();
        let suppression = Arc::new(SuppressionRegistry::new());
        let mut app = BlipApp::new(visibility.clone(), sink, platform, store, suppression, None);
        assert!(visibility.toggle());

        let ctx = egui::Context::default();
        // Frame 1: initial layout at t = 0.0
        let _ = ctx.run(
            egui::RawInput {
                time: Some(0.0),
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(PANEL_WIDTH, PANEL_HEIGHT),
                )),
                ..Default::default()
            },
            |ctx| app.step_ui(ctx),
        );

        // Hover over row 0 (y = 65 is inside first row below the ~48px search header)
        let _ = ctx.run(
            egui::RawInput {
                time: Some(0.05),
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(PANEL_WIDTH, PANEL_HEIGHT),
                )),
                events: vec![egui::Event::PointerMoved(egui::pos2(100.0, 65.0))],
                ..Default::default()
            },
            |ctx| app.step_ui(ctx),
        );

        // Advance time by 0.25s so 150ms animation completes
        let _ = ctx.run(
            egui::RawInput {
                time: Some(0.30),
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(PANEL_WIDTH, PANEL_HEIGHT),
                )),
                events: vec![egui::Event::PointerMoved(egui::pos2(100.0, 65.0))],
                ..Default::default()
            },
            |ctx| app.step_ui(ctx),
        );

        // Verify row 0 is expanded and row 1 is pushed below row 0 without overlap.
        let out = ctx.run(
            egui::RawInput {
                time: Some(0.35),
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(PANEL_WIDTH, PANEL_HEIGHT),
                )),
                events: vec![egui::Event::PointerMoved(egui::pos2(100.0, 180.0))],
                ..Default::default()
            },
            |ctx| app.step_ui(ctx),
        );
        // "Press Enter to paste" should be rendered inside row 0's expanded area (around y ~ 200),
        // and "second item" (row 1) must be positioned below row 0 (y >= 220), never overlapping.
        let mut press_enter_y = None;
        let mut second_item_y = None;
        for clipped in &out.shapes {
            if let egui::epaint::Shape::Text(text) = &clipped.shape {
                let s = text.galley.text();
                if s == "Press Enter to paste" {
                    press_enter_y = Some(text.pos.y);
                } else if s.starts_with("second item") {
                    second_item_y = Some(text.pos.y);
                }
            }
        }
        let press_y = press_enter_y.expect("expanded row 0 should render Press Enter to paste");
        let second_y = second_item_y.expect("row 1 should render second item");
        assert!(
            second_y > press_y + 10.0,
            "row 1 (y={second_y}) must be pushed below expanded row 0 footer (y={press_y})"
        );
    }
}

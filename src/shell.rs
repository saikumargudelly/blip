use std::sync::{atomic::AtomicBool, Arc};

use crate::db::ClipboardStore;
use crate::hotkey::{UiCommandSink, VisibilityState};
use crate::paste::spawn_paste_background;
use crate::picker::PickerState;
use crate::platform::PlatformWindow;
use crate::sync::{parse_slash_command, SlashCommand, SyncGuard, SyncHandle};
use crate::watcher::{SuppressionRegistry, WatcherGuard};

pub const PANEL_WIDTH: f32 = 480.0;
pub const PANEL_HEIGHT: f32 = 360.0;
const HIDDEN_IDLE_SIZE: [f32; 2] = [1.0, 1.0];
const OFFSCREEN_IDLE_POS: [f32; 2] = [-10_000.0, -10_000.0];
const SEARCH_INPUT_ID: &str = "blip_search_input";

pub type PasteLauncher = Box<dyn Fn(String, Arc<AtomicBool>) + Send + Sync>;

/// Builds Blip's `eframe::NativeOptions` enforcing the `glow` renderer, hidden borderless
/// always-on-top tool-window geometry, and macOS `Accessory` activation policy.
pub fn build_native_options() -> eframe::NativeOptions {
    let viewport = egui::ViewportBuilder::default()
        .with_title("Blip")
        .with_visible(false)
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
    _watcher: Option<WatcherGuard>,
    sync_handle: Option<SyncHandle>,
    _sync_guard: Option<SyncGuard>,
    picker: PickerState,
    paste_in_flight: Arc<AtomicBool>,
    paste_launcher: PasteLauncher,
    query: String,
    status_banner: Option<String>,
    first_frame_settled: bool,
    was_visible: bool,
    summoned_generation: Option<u64>,
    needs_idle_compact: bool,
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

    pub fn with_paste_launcher(
        visibility: Arc<VisibilityState>,
        sink: Arc<dyn UiCommandSink>,
        platform: Arc<dyn PlatformWindow>,
        store: ClipboardStore,
        suppression: Arc<SuppressionRegistry>,
        watcher: Option<WatcherGuard>,
        paste_launcher: PasteLauncher,
    ) -> Self {
        Self {
            visibility,
            sink,
            platform,
            store,
            suppression,
            _watcher: watcher,
            sync_handle: None,
            _sync_guard: None,
            picker: PickerState::new(),
            paste_in_flight: Arc::new(AtomicBool::new(false)),
            paste_launcher,
            query: String::new(),
            status_banner: None,
            first_frame_settled: false,
            was_visible: false,
            summoned_generation: None,
            needs_idle_compact: false,
        }
    }

    fn dismiss_from_ui(&mut self, expected_generation: u64, restore_focus: bool) -> bool {
        if self
            .visibility
            .dismiss_generation(Some(expected_generation))
        {
            self.was_visible = false;
            self.needs_idle_compact = true;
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
                self.needs_idle_compact = true;
                self.platform.hide_and_restore_focus(false);
                self.sink.set_panel_visible(false);
                return;
            }
        }

        if !snap.visible {
            if self.was_visible {
                // Hotkey-toggle hide occurred on background thread; perform main-thread OS hide & restore.
                self.was_visible = false;
                self.needs_idle_compact = true;
                self.picker.clear_for_idle();
                self.platform.hide_and_restore_focus(true);
            }
            if self.needs_idle_compact {
                self.needs_idle_compact = false;
                #[cfg(target_os = "macos")]
                crate::hotkey::release_idle_allocator_pages();
            }
            return;
        }

        self.was_visible = true;
        self.needs_idle_compact = true;

        if self.summoned_generation != Some(snap.generation) {
            self.summoned_generation = Some(snap.generation);
            self.query.clear();
            self.status_banner = None;
            self.picker.set_selected(0);
            let _ = self.picker.load_from_store(&self.store, &self.query);
            self.platform
                .show_near_cursor(PANEL_WIDTH, PANEL_HEIGHT, ctx.pixels_per_point());
        } else if self
            .sync_handle
            .as_ref()
            .is_some_and(SyncHandle::take_remote_dirty)
        {
            let _ = self.picker.load_from_store(&self.store, &self.query);
        }

        if let Some(msg) = self
            .sync_handle
            .as_ref()
            .and_then(SyncHandle::take_status_message)
        {
            self.status_banner = Some(msg);
        }

        let (
            escape_pressed,
            up,
            down,
            delete_item,
            enter_pressed,
            has_text_input,
            viewport_focused,
        ) = ctx.input_mut(|i| {
            let esc = i.consume_key(egui::Modifiers::NONE, egui::Key::Escape);
            let up = i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp)
                || i.consume_key(egui::Modifiers::CTRL, egui::Key::P);
            let down = i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown)
                || i.consume_key(egui::Modifiers::CTRL, egui::Key::N);
            #[cfg(target_os = "macos")]
            let del = i.consume_key(egui::Modifiers::MAC_CMD, egui::Key::Backspace)
                || i.consume_key(egui::Modifiers::COMMAND, egui::Key::Backspace);
            #[cfg(not(target_os = "macos"))]
            let del = i.consume_key(egui::Modifiers::CTRL, egui::Key::Delete);
            let enter = i.key_pressed(egui::Key::Enter) && !i.modifiers.shift && !i.modifiers.alt;
            let typed = i.events.iter().any(|e| matches!(e, egui::Event::Text(_)));
            let focused = i.viewport().focused;
            (esc, up, down, del, enter, typed, focused)
        });

        if escape_pressed {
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

        if up {
            self.picker.move_selection(-1);
        }
        if down {
            self.picker.move_selection(1);
        }
        if delete_item {
            let _ = self.picker.delete_selected(&self.store, &self.query);
        }

        if enter_pressed {
            if let Some(cmd) = parse_slash_command(&self.query) {
                self.handle_slash_command(cmd);
                self.query.clear();
                self.picker.refilter("");
                return;
            }
            if let Some(payload) = self.picker.selected_entry().map(|e| e.content.clone()) {
                self.suppression.suppress_text(&payload);
                if self.dismiss_from_ui(snap.generation, true) {
                    (self.paste_launcher)(payload, Arc::clone(&self.paste_in_flight));
                }
                return;
            }
        }

        let search_id = egui::Id::new(SEARCH_INPUT_ID);
        egui::CentralPanel::default().show(ctx, |ui| {
            let response = ui.add(
                egui::TextEdit::singleline(&mut self.query)
                    .id(search_id)
                    .hint_text("Filter history or /pair, /peers…")
                    .desired_width(f32::INFINITY),
            );
            if response.changed() {
                self.picker.refilter(&self.query);
            }
            if !response.has_focus() || has_text_input {
                ui.memory_mut(|m| m.request_focus(search_id));
            }
            if let Some(ref banner) = self.status_banner {
                ui.small(banner);
            }
            ui.separator();

            let selected_idx = self.picker.selected_index();
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    for (row_idx, entry) in self.picker.filtered_entries() {
                        let is_selected = row_idx == selected_idx;
                        let preview = single_line_preview(&entry.content, 80);
                        let row = ui.selectable_label(is_selected, preview);
                        if is_selected {
                            row.scroll_to_me(Some(egui::Align::Center));
                        }
                    }
                });
        });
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

fn single_line_preview(text: &str, max_chars: usize) -> String {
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
    out
}

impl eframe::App for BlipApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.step_ui(ctx);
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
            vec!["hide:restore=false", "show:480x360"]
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
                "show:480x360",
                "hide:restore=true",
                "show:480x360",
                "clear_fg",
                "hide:restore=false",
                "show:480x360",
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
            vec!["hide:restore=false", "show:480x360", "hide:restore=true"]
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
}

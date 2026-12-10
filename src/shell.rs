use std::sync::Arc;

use crate::hotkey::{UiCommandSink, VisibilityState};
use crate::platform::PlatformWindow;
use crate::watcher::WatcherGuard;

pub const PANEL_WIDTH: f32 = 480.0;
pub const PANEL_HEIGHT: f32 = 360.0;
const HIDDEN_IDLE_SIZE: [f32; 2] = [1.0, 1.0];
const OFFSCREEN_IDLE_POS: [f32; 2] = [-10_000.0, -10_000.0];
const SEARCH_INPUT_ID: &str = "blip_search_input";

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
/// platform window positioning/focus, and `Esc` / generation-guarded focus-loss dismissal.
pub struct BlipApp {
    visibility: Arc<VisibilityState>,
    sink: Arc<dyn UiCommandSink>,
    platform: Arc<dyn PlatformWindow>,
    _watcher: Option<WatcherGuard>,
    query: String,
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
        watcher: Option<WatcherGuard>,
    ) -> Self {
        Self {
            visibility,
            sink,
            platform,
            _watcher: watcher,
            query: String::new(),
            first_frame_settled: false,
            was_visible: false,
            summoned_generation: None,
            needs_idle_compact: false,
        }
    }

    fn dismiss_from_ui(&mut self, expected_generation: u64, restore_focus: bool) {
        if self
            .visibility
            .dismiss_generation(Some(expected_generation))
        {
            self.was_visible = false;
            self.needs_idle_compact = true;
            self.platform.hide_and_restore_focus(restore_focus);
            self.sink.set_panel_visible(false);
        }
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
            self.platform
                .show_near_cursor(PANEL_WIDTH, PANEL_HEIGHT, ctx.pixels_per_point());
        }

        let (escape_pressed, viewport_focused) =
            ctx.input(|i| (i.key_pressed(egui::Key::Escape), i.viewport().focused));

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

        let search_id = egui::Id::new(SEARCH_INPUT_ID);
        egui::CentralPanel::default().show(ctx, |ui| {
            let response = ui.add(
                egui::TextEdit::singleline(&mut self.query)
                    .id(search_id)
                    .hint_text("Type to filter clipboard history…")
                    .desired_width(f32::INFINITY),
            );
            if !response.has_focus() {
                ui.memory_mut(|m| m.request_focus(search_id));
            }
        });
    }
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
    use crate::hotkey::tests::RecordingSink;

    #[derive(Default)]
    struct RecordingPlatformWindow {
        events: Mutex<Vec<String>>,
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
            true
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
        let mut app = BlipApp::new(
            Arc::clone(&visibility),
            sink.clone(),
            platform.clone(),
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
        let mut app = BlipApp::new(Arc::clone(&visibility), sink, platform.clone(), None);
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
        let mut app = BlipApp::new(
            Arc::clone(&visibility),
            sink.clone(),
            platform.clone(),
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

        let mut esc_input = egui::RawInput::default();
        esc_input.events.push(egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: Some(egui::Key::Escape),
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        });
        let _ = run_pass(&mut app, &ctx, esc_input);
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
}

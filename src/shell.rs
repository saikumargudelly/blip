use std::sync::Arc;

use crate::hotkey::{UiCommandSink, VisibilityState};

pub const PANEL_WIDTH: f32 = 480.0;
pub const PANEL_HEIGHT: f32 = 360.0;
pub const DEFAULT_SUMMON_X: f32 = 240.0;
pub const DEFAULT_SUMMON_Y: f32 = 160.0;
const HIDDEN_IDLE_SIZE: [f32; 2] = [1.0, 1.0];
const OFFSCREEN_IDLE_POS: [f32; 2] = [-10_000.0, -10_000.0];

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
/// and `Esc` / generation-guarded focus-loss dismissal.
pub struct BlipApp {
    visibility: Arc<VisibilityState>,
    sink: Arc<dyn UiCommandSink>,
    first_frame_settled: bool,
    needs_idle_compact: bool,
}

impl BlipApp {
    pub fn new(visibility: Arc<VisibilityState>, sink: Arc<dyn UiCommandSink>) -> Self {
        Self {
            visibility,
            sink,
            first_frame_settled: false,
            needs_idle_compact: false,
        }
    }

    fn dismiss_from_ui(&mut self, expected_generation: u64) {
        if self
            .visibility
            .dismiss_generation(Some(expected_generation))
        {
            self.needs_idle_compact = true;
            self.sink.set_panel_visible(false);
        }
    }

    /// Executes one UI pass against `ctx` (invoked by `eframe::App::update` and directly in tests).
    pub fn step_ui(&mut self, ctx: &egui::Context) {
        let snap = self.visibility.snapshot();

        // `eframe 0.29.1` unconditionally calls `window.set_visible(true)` in `post_rendering`
        // on frame 1 before processing `viewport_output`. Emitting `Visible(false)` on frame 1
        // ensures Blip immediately returns to hidden state at startup.
        if !self.first_frame_settled {
            self.first_frame_settled = true;
            if !snap.visible {
                self.needs_idle_compact = true;
                self.sink.set_panel_visible(false);
                return;
            }
        }

        if !snap.visible {
            if self.needs_idle_compact {
                self.needs_idle_compact = false;
                #[cfg(target_os = "macos")]
                crate::hotkey::release_idle_allocator_pages();
            }
            return;
        }
        self.needs_idle_compact = true;

        let (escape_pressed, viewport_focused) =
            ctx.input(|i| (i.key_pressed(egui::Key::Escape), i.viewport().focused));

        if escape_pressed {
            self.dismiss_from_ui(snap.generation);
            return;
        }

        match viewport_focused {
            Some(true) if !snap.armed_for_focus_loss => {
                self.visibility.arm_focus_loss(snap.generation);
            }
            Some(false) if snap.armed_for_focus_loss => {
                self.dismiss_from_ui(snap.generation);
                return;
            }
            _ => {}
        }

        egui::CentralPanel::default().show(ctx, |ui| {
            ui.label("Blip");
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
    use super::*;
    use crate::hotkey::tests::RecordingSink;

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
        let mut app = BlipApp::new(Arc::clone(&visibility), sink.clone());
        let ctx = egui::Context::default();

        let _ = run_pass(&mut app, &ctx, egui::RawInput::default());
        assert!(!visibility.is_visible());
        assert_eq!(sink.recorded(), vec![false]);
    }

    #[test]
    fn escape_dismisses_visible_panel_and_dispatches_hide_to_sink() {
        let visibility = Arc::new(VisibilityState::new());
        let sink = Arc::new(RecordingSink::default());
        let mut app = BlipApp::new(Arc::clone(&visibility), sink.clone());
        let ctx = egui::Context::default();

        let _ = run_pass(&mut app, &ctx, egui::RawInput::default());
        assert!(visibility.toggle());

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
        assert_eq!(sink.recorded(), vec![false, false]);
    }

    #[test]
    fn focus_loss_does_not_self_dismiss_on_unfocused_wakeup_frame_until_focus_is_observed() {
        let visibility = Arc::new(VisibilityState::new());
        let sink = Arc::new(RecordingSink::default());
        let mut app = BlipApp::new(Arc::clone(&visibility), sink.clone());
        let ctx = egui::Context::default();

        let _ = run_pass(&mut app, &ctx, egui::RawInput::default());

        // Session 1: open, observe focus, then toggle closed via hotkey.
        assert!(visibility.toggle());
        let mut focused_in = egui::RawInput::default();
        focused_in
            .viewports
            .entry(egui::ViewportId::ROOT)
            .or_default()
            .focused = Some(true);
        let _ = run_pass(&mut app, &ctx, focused_in.clone());
        assert!(!visibility.toggle());

        // Session 2: open via hotkey; wakeup frame still reports `focused = Some(false)` before OS shows window.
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
        assert_eq!(sink.recorded(), vec![false]);

        // Once focus is acquired in Session 2, subsequent focus loss MUST dismiss the panel.
        let _ = run_pass(&mut app, &ctx, focused_in);
        let _ = run_pass(&mut app, &ctx, unfocused_in);
        assert!(!visibility.is_visible());
        assert_eq!(sink.recorded(), vec![false, false]);
    }
}

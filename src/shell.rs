use std::sync::Arc;

use crate::hotkey::{HotkeyWorkerGuard, VisibilityState};

pub const PANEL_WIDTH: f32 = 480.0;
pub const PANEL_HEIGHT: f32 = 360.0;
const OFFSCREEN_BOOT_POS: [f32; 2] = [-10_000.0, -10_000.0];
const DEFAULT_SUMMON_POS: [f32; 2] = [240.0, 160.0];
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
        .with_resizable(false)
        .with_inner_size([PANEL_WIDTH, PANEL_HEIGHT])
        .with_position(OFFSCREEN_BOOT_POS);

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
        event_loop_builder,
        ..Default::default()
    }
}

/// Core `eframe::App` shell coordinating hidden startup, hotkey wakeups, keyboard input focus,
/// and `Esc` / generation-guarded focus-loss dismissal.
pub struct BlipApp {
    visibility: Arc<VisibilityState>,
    query: String,
    first_frame_settled: bool,
    positioned_generation: Option<u64>,
    _hotkey_worker: Option<HotkeyWorkerGuard>,
}

impl BlipApp {
    pub fn new(visibility: Arc<VisibilityState>, hotkey_worker: Option<HotkeyWorkerGuard>) -> Self {
        Self {
            visibility,
            query: String::new(),
            first_frame_settled: false,
            positioned_generation: None,
            _hotkey_worker: hotkey_worker,
        }
    }

    pub fn visibility(&self) -> &Arc<VisibilityState> {
        &self.visibility
    }

    fn dismiss_from_ui(&self, ctx: &egui::Context, expected_generation: u64) {
        if self
            .visibility
            .dismiss_generation(Some(expected_generation))
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            ctx.request_repaint();
        }
    }

    /// Executes one UI pass against `ctx` (invoked by `eframe::App::update` and directly in tests).
    pub fn step_ui(&mut self, ctx: &egui::Context) {
        let snap = self.visibility.snapshot();

        // `eframe 0.29.1` unconditionally calls `window.set_visible(true)` in `post_rendering`
        // on frame 1 before processing `viewport_output`. Emitting `Visible(false)` on frame 1
        // while positioned offscreen ensures Blip stays hidden at startup without flashing.
        if !self.first_frame_settled {
            self.first_frame_settled = true;
            if !snap.visible {
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                return;
            }
        }

        if !snap.visible {
            return;
        }

        if self.positioned_generation != Some(snap.generation) {
            self.positioned_generation = Some(snap.generation);
            ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(egui::pos2(
                DEFAULT_SUMMON_POS[0],
                DEFAULT_SUMMON_POS[1],
            )));
        }

        let (escape_pressed, viewport_focused) =
            ctx.input(|i| (i.key_pressed(egui::Key::Escape), i.viewport().focused));

        if escape_pressed {
            self.dismiss_from_ui(ctx, snap.generation);
            return;
        }

        match viewport_focused {
            Some(true) if !snap.armed_for_focus_loss => {
                self.visibility.arm_focus_loss(snap.generation);
            }
            Some(false) if snap.armed_for_focus_loss => {
                self.dismiss_from_ui(ctx, snap.generation);
                return;
            }
            _ => {}
        }

        let search_id = egui::Id::new(SEARCH_INPUT_ID);
        egui::CentralPanel::default().show(ctx, |ui| {
            let response = ui.add(
                egui::TextEdit::singleline(&mut self.query)
                    .id(search_id)
                    .hint_text("Type to filter clipboard history… (Esc to close)")
                    .desired_width(f32::INFINITY),
            );
            if !response.has_focus() {
                ui.memory_mut(|m| m.request_focus(search_id));
            }
            ui.separator();
            ui.label("Blip shell ready — press Esc or hotkey to hide.");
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

    fn run_pass(
        app: &mut BlipApp,
        ctx: &egui::Context,
        raw_input: egui::RawInput,
    ) -> egui::FullOutput {
        ctx.run(raw_input, |ctx| {
            app.step_ui(ctx);
        })
    }

    fn root_commands(output: &egui::FullOutput) -> &[egui::ViewportCommand] {
        &output
            .viewport_output
            .get(&egui::ViewportId::ROOT)
            .expect("root viewport output present")
            .commands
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
            Some(egui::vec2(PANEL_WIDTH, PANEL_HEIGHT))
        );
        assert!(opts.event_loop_builder.is_some());
    }

    #[test]
    fn first_frame_reasserts_hidden_viewport_to_override_eframe_first_frame_show() {
        let visibility = Arc::new(VisibilityState::new());
        let mut app = BlipApp::new(Arc::clone(&visibility), None);
        let ctx = egui::Context::default();

        let out = run_pass(&mut app, &ctx, egui::RawInput::default());
        assert!(!visibility.is_visible());
        assert!(
            root_commands(&out).contains(&egui::ViewportCommand::Visible(false)),
            "expected first frame to emit Visible(false), got {:?}",
            root_commands(&out)
        );
    }

    #[test]
    fn summon_positions_panel_onscreen_and_autofocuses_search_input() {
        let visibility = Arc::new(VisibilityState::new());
        let mut app = BlipApp::new(Arc::clone(&visibility), None);
        let ctx = egui::Context::default();

        let _ = run_pass(&mut app, &ctx, egui::RawInput::default());
        assert!(visibility.toggle());

        let out = run_pass(&mut app, &ctx, egui::RawInput::default());
        assert!(
            root_commands(&out).contains(&egui::ViewportCommand::OuterPosition(egui::pos2(
                DEFAULT_SUMMON_POS[0],
                DEFAULT_SUMMON_POS[1],
            )))
        );
        assert!(ctx.memory(|m| m.has_focus(egui::Id::new(SEARCH_INPUT_ID))));
    }

    #[test]
    fn escape_dismisses_visible_panel_and_emits_visible_false() {
        let visibility = Arc::new(VisibilityState::new());
        let mut app = BlipApp::new(Arc::clone(&visibility), None);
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

        let out = run_pass(&mut app, &ctx, esc_input);
        assert!(!visibility.is_visible());
        assert!(root_commands(&out).contains(&egui::ViewportCommand::Visible(false)));
    }

    #[test]
    fn focus_loss_does_not_self_dismiss_on_unfocused_wakeup_frame_until_focus_is_observed() {
        let visibility = Arc::new(VisibilityState::new());
        let mut app = BlipApp::new(Arc::clone(&visibility), None);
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
        let wakeup_out = run_pass(&mut app, &ctx, unfocused_in.clone());
        assert!(
            visibility.is_visible(),
            "panel must NOT self-dismiss on unfocused wakeup frame"
        );
        assert!(!root_commands(&wakeup_out).contains(&egui::ViewportCommand::Visible(false)));

        // Once focus is acquired in Session 2, subsequent focus loss MUST dismiss the panel.
        let _ = run_pass(&mut app, &ctx, focused_in);
        let blur_out = run_pass(&mut app, &ctx, unfocused_in);
        assert!(!visibility.is_visible());
        assert!(root_commands(&blur_out).contains(&egui::ViewportCommand::Visible(false)));
    }
}

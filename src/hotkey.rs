#[cfg(target_os = "windows")]
use std::collections::HashSet;
use std::sync::{
    atomic::{AtomicU32, AtomicUsize, Ordering},
    mpsc::RecvError,
    Arc, Mutex,
};
use std::thread::{self, JoinHandle};

use global_hotkey::{
    hotkey::{Code, HotKey, Modifiers, CMD_OR_CTRL},
    GlobalHotKeyEvent, GlobalHotKeyEventReceiver, GlobalHotKeyManager, HotKeyState,
};

pub const CONFIG_KEY_GLOBAL_HOTKEY: &str = "global_hotkey";

#[cfg(target_os = "windows")]
use crate::platform::windows::WindowsPlatformWindow;

/// Immutable point-in-time snapshot of the panel's visibility and focus-arming generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VisibilitySnapshot {
    pub visible: bool,
    pub generation: u64,
    pub armed_for_focus_loss: bool,
}

/// Shared generation-tracked visibility controller synchronizing the background
/// hotkey listener thread and the `egui` UI update loop without split-brain races.
#[derive(Debug)]
pub struct VisibilityState {
    inner: Mutex<VisibilitySnapshot>,
    pending_cycle_taps: AtomicUsize,
}

impl Default for VisibilityState {
    fn default() -> Self {
        Self::new()
    }
}

impl VisibilityState {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(VisibilitySnapshot {
                visible: false,
                generation: 0,
                armed_for_focus_loss: false,
            }),
            pending_cycle_taps: AtomicUsize::new(0),
        }
    }

    pub fn push_cycle_tap(&self) {
        self.pending_cycle_taps.fetch_add(1, Ordering::AcqRel);
    }

    pub fn take_cycle_taps(&self) -> usize {
        self.pending_cycle_taps.swap(0, Ordering::AcqRel)
    }

    /// Shows the panel if currently hidden, returning `true` only when a `hidden -> visible`
    /// transition occurred.
    pub fn show(&self) -> bool {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.visible {
            return false;
        }
        guard.visible = true;
        guard.generation = guard.generation.wrapping_add(1);
        guard.armed_for_focus_loss = false;
        true
    }

    pub fn snapshot(&self) -> VisibilitySnapshot {
        *self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn is_visible(&self) -> bool {
        self.snapshot().visible
    }

    /// Atomically flips visibility, advances the session generation, and resets
    /// focus-loss arming so a newly summoned panel cannot self-dismiss on its wakeup frame.
    pub fn toggle(&self) -> bool {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.visible = !guard.visible;
        guard.generation = guard.generation.wrapping_add(1);
        guard.armed_for_focus_loss = false;
        guard.visible
    }

    /// Marks the current visible generation as having observed OS window focus,
    /// enabling subsequent focus-loss dismissal for this generation only.
    pub fn arm_focus_loss(&self, expected_generation: u64) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.visible && guard.generation == expected_generation {
            guard.armed_for_focus_loss = true;
        }
    }

    /// Dismisses the panel if currently visible (optionally constrained to `expected_generation`),
    /// returning `true` only when a `visible -> hidden` transition occurred.
    pub fn dismiss_generation(&self, expected_generation: Option<u64>) -> bool {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !guard.visible {
            return false;
        }
        if let Some(expected) = expected_generation {
            if guard.generation != expected {
                return false;
            }
        }
        guard.visible = false;
        guard.generation = guard.generation.wrapping_add(1);
        guard.armed_for_focus_loss = false;
        true
    }

    pub fn dismiss(&self) -> bool {
        self.dismiss_generation(None)
    }
}

/// Encapsulated Win32 top-level window handle used for non-blocking `ShowWindowAsync`
/// wakeups so `WM_PAINT` is never suppressed while the window is hidden.
#[cfg(target_os = "windows")]
#[derive(Debug, Clone, Copy)]
pub struct Win32WindowHandle(pub isize);

#[cfg(target_os = "windows")]
impl Win32WindowHandle {
    pub fn from_creation_context(cc: &eframe::CreationContext<'_>) -> Option<Self> {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let handle = cc.window_handle().ok()?;
        match handle.as_raw() {
            RawWindowHandle::Win32(win32) => Some(Self(win32.hwnd.get())),
            _ => None,
        }
    }

    fn set_visible_async(self, visible: bool) {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{ShowWindowAsync, SW_HIDE, SW_SHOW};
        // SAFETY: `self.0` is the live root Win32 `HWND` owned by `eframe` (`windows 0.57`
        // defines `pub struct HWND(pub isize)`). `ShowWindowAsync` posts asynchronously to the
        // window's owning message queue without blocking across threads.
        unsafe {
            let _ = ShowWindowAsync(HWND(self.0), if visible { SW_SHOW } else { SW_HIDE });
        }
    }
}

/// Seam through which both the hotkey listener and UI dismissal paths wake the UI loop.
pub trait UiCommandSink: Send + Sync {
    fn set_panel_visible(&self, visible: bool);
    fn trigger_cycle_hotkey(&self) {}
}

/// Production `UiCommandSink` backed by a cloned `egui::Context` (Windows).
#[cfg(target_os = "windows")]
pub struct EguiWakeSink {
    ctx: egui::Context,
    #[cfg(target_os = "windows")]
    win32_handle: Option<Win32WindowHandle>,
    #[cfg(target_os = "windows")]
    win32_platform: Option<Arc<WindowsPlatformWindow>>,
}

#[cfg(target_os = "windows")]
impl EguiWakeSink {
    pub fn from_creation_context(
        cc: &eframe::CreationContext<'_>,
        #[cfg(target_os = "windows")] win32_handle: Option<Win32WindowHandle>,
        #[cfg(target_os = "windows")] win32_platform: Option<Arc<WindowsPlatformWindow>>,
    ) -> Self {
        Self {
            ctx: cc.egui_ctx.clone(),
            #[cfg(target_os = "windows")]
            win32_handle,
            #[cfg(target_os = "windows")]
            win32_platform,
        }
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn release_idle_allocator_pages() {
    extern "C" {
        fn malloc_zone_pressure_relief(zone: *mut core::ffi::c_void, goal: usize) -> usize;
    }
    // SAFETY: Passing a null zone pointer instructs macOS libmalloc to release unused free
    // pages across all scalable malloc zones back to the OS kernel once hidden.
    unsafe {
        let _ = malloc_zone_pressure_relief(core::ptr::null_mut(), 0);
    }
}

#[cfg(target_os = "windows")]
impl UiCommandSink for EguiWakeSink {
    fn set_panel_visible(&self, visible: bool) {
        #[cfg(target_os = "windows")]
        {
            if visible {
                if let Some(ref platform) = self.win32_platform {
                    platform.capture_foreground_on_hotkey();
                }
            }
            if let Some(handle) = self.win32_handle {
                handle.set_visible_async(visible);
            }
        }

        if !visible {
            self.ctx
                .send_viewport_cmd(egui::ViewportCommand::Visible(false));
            #[cfg(target_os = "macos")]
            release_idle_allocator_pages();
        } else {
            #[cfg(not(target_os = "macos"))]
            self.ctx
                .send_viewport_cmd(egui::ViewportCommand::Visible(true));
        }

        self.ctx.request_repaint();
    }

    fn trigger_cycle_hotkey(&self) {
        self.ctx.request_repaint();
    }
}

/// Blocking source of global hotkey events.
pub trait HotkeyEventSource {
    fn recv(&self) -> Result<GlobalHotKeyEvent, RecvError>;
}

impl HotkeyEventSource for GlobalHotKeyEventReceiver {
    fn recv(&self) -> Result<GlobalHotKeyEvent, RecvError> {
        GlobalHotKeyEventReceiver::recv(self).map_err(|_| RecvError)
    }
}

/// Returns Blip's platform-default global shortcut (`Cmd+Option+V` on macOS, `Ctrl+Alt+V` on Windows).
pub fn default_hotkey() -> HotKey {
    HotKey::new(Some(CMD_OR_CTRL | Modifiers::ALT), Code::KeyV)
}

/// Returns the hold-to-cycle global shortcut (`Cmd+Shift+V` on macOS, `Ctrl+Shift+V` on Windows).
pub fn cycle_hotkey() -> HotKey {
    HotKey::new(Some(CMD_OR_CTRL | Modifiers::SHIFT), Code::KeyV)
}

/// Parses a persisted hotkey string (e.g., `"Meta+Shift+KeyV"` or `"Cmd+Option+V"`).
pub fn parse_hotkey(spec: &str) -> Result<HotKey, String> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return Err("hotkey string cannot be empty".to_owned());
    }
    trimmed
        .parse::<HotKey>()
        .map_err(|err| format!("invalid hotkey '{trimmed}': {err}"))
}

/// Serializes a `HotKey` into a canonical string accepted by `parse_hotkey`.
pub fn serialize_hotkey(hotkey: HotKey) -> String {
    let mut parts: Vec<&'static str> = Vec::new();
    if hotkey.mods.contains(Modifiers::META) || hotkey.mods.contains(Modifiers::SUPER) {
        parts.push("Super");
    }
    if hotkey.mods.contains(Modifiers::CONTROL) {
        parts.push("Control");
    }
    if hotkey.mods.contains(Modifiers::ALT) {
        parts.push("Alt");
    }
    if hotkey.mods.contains(Modifiers::SHIFT) {
        parts.push("Shift");
    }
    let code_str = hotkey.key.to_string();
    if parts.is_empty() {
        code_str
    } else {
        format!("{}+{code_str}", parts.join("+"))
    }
}

/// Formats a `HotKey` into a human-friendly platform label (e.g. `"Cmd+Option+V"`).
pub fn format_hotkey_display(hotkey: HotKey) -> String {
    let mut parts: Vec<String> = Vec::new();
    #[cfg(target_os = "macos")]
    {
        if hotkey.mods.contains(Modifiers::CONTROL) {
            parts.push("Ctrl".to_owned());
        }
        if hotkey.mods.contains(Modifiers::ALT) {
            parts.push("Option".to_owned());
        }
        if hotkey.mods.contains(Modifiers::SHIFT) {
            parts.push("Shift".to_owned());
        }
        if hotkey.mods.contains(Modifiers::META) || hotkey.mods.contains(Modifiers::SUPER) {
            parts.push("Cmd".to_owned());
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        if hotkey.mods.contains(Modifiers::CONTROL) {
            parts.push("Ctrl".to_owned());
        }
        if hotkey.mods.contains(Modifiers::ALT) {
            parts.push("Alt".to_owned());
        }
        if hotkey.mods.contains(Modifiers::SHIFT) {
            parts.push("Shift".to_owned());
        }
        if hotkey.mods.contains(Modifiers::META) || hotkey.mods.contains(Modifiers::SUPER) {
            parts.push("Win".to_owned());
        }
    }
    let raw = hotkey.key.to_string();
    let short = raw
        .strip_prefix("Key")
        .or_else(|| raw.strip_prefix("Digit"))
        .unwrap_or(&raw);
    parts.push(short.to_owned());
    parts.join("+")
}

/// Maps a macOS virtual key code (`NSEvent.keyCode`) to a global-shortcut `Code`.
///
/// Supports letters, digits, `F1`-`F12` and `Space`; other keys return `None`.
pub fn mac_keycode_to_code(key_code: u16) -> Option<Code> {
    Some(match key_code {
        0 => Code::KeyA,
        1 => Code::KeyS,
        2 => Code::KeyD,
        3 => Code::KeyF,
        4 => Code::KeyH,
        5 => Code::KeyG,
        6 => Code::KeyZ,
        7 => Code::KeyX,
        8 => Code::KeyC,
        9 => Code::KeyV,
        11 => Code::KeyB,
        12 => Code::KeyQ,
        13 => Code::KeyW,
        14 => Code::KeyE,
        15 => Code::KeyR,
        16 => Code::KeyY,
        17 => Code::KeyT,
        18 => Code::Digit1,
        19 => Code::Digit2,
        20 => Code::Digit3,
        21 => Code::Digit4,
        22 => Code::Digit6,
        23 => Code::Digit5,
        25 => Code::Digit9,
        26 => Code::Digit7,
        28 => Code::Digit8,
        29 => Code::Digit0,
        31 => Code::KeyO,
        32 => Code::KeyU,
        34 => Code::KeyI,
        35 => Code::KeyP,
        37 => Code::KeyL,
        38 => Code::KeyJ,
        40 => Code::KeyK,
        45 => Code::KeyN,
        46 => Code::KeyM,
        49 => Code::Space,
        96 => Code::F5,
        97 => Code::F6,
        98 => Code::F7,
        99 => Code::F3,
        100 => Code::F8,
        101 => Code::F9,
        103 => Code::F11,
        109 => Code::F10,
        111 => Code::F12,
        118 => Code::F4,
        120 => Code::F2,
        122 => Code::F1,
        _ => return None,
    })
}

/// Maps an `egui::Key` to a `global_hotkey::hotkey::Code` when supported for global shortcuts.
#[cfg(target_os = "windows")]
pub fn egui_key_to_code(key: egui::Key) -> Option<Code> {
    use egui::Key;
    match key {
        Key::A => Some(Code::KeyA),
        Key::B => Some(Code::KeyB),
        Key::C => Some(Code::KeyC),
        Key::D => Some(Code::KeyD),
        Key::E => Some(Code::KeyE),
        Key::F => Some(Code::KeyF),
        Key::G => Some(Code::KeyG),
        Key::H => Some(Code::KeyH),
        Key::I => Some(Code::KeyI),
        Key::J => Some(Code::KeyJ),
        Key::K => Some(Code::KeyK),
        Key::L => Some(Code::KeyL),
        Key::M => Some(Code::KeyM),
        Key::N => Some(Code::KeyN),
        Key::O => Some(Code::KeyO),
        Key::P => Some(Code::KeyP),
        Key::Q => Some(Code::KeyQ),
        Key::R => Some(Code::KeyR),
        Key::S => Some(Code::KeyS),
        Key::T => Some(Code::KeyT),
        Key::U => Some(Code::KeyU),
        Key::V => Some(Code::KeyV),
        Key::W => Some(Code::KeyW),
        Key::X => Some(Code::KeyX),
        Key::Y => Some(Code::KeyY),
        Key::Z => Some(Code::KeyZ),
        Key::Num0 => Some(Code::Digit0),
        Key::Num1 => Some(Code::Digit1),
        Key::Num2 => Some(Code::Digit2),
        Key::Num3 => Some(Code::Digit3),
        Key::Num4 => Some(Code::Digit4),
        Key::Num5 => Some(Code::Digit5),
        Key::Num6 => Some(Code::Digit6),
        Key::Num7 => Some(Code::Digit7),
        Key::Num8 => Some(Code::Digit8),
        Key::Num9 => Some(Code::Digit9),
        Key::F1 => Some(Code::F1),
        Key::F2 => Some(Code::F2),
        Key::F3 => Some(Code::F3),
        Key::F4 => Some(Code::F4),
        Key::F5 => Some(Code::F5),
        Key::F6 => Some(Code::F6),
        Key::F7 => Some(Code::F7),
        Key::F8 => Some(Code::F8),
        Key::F9 => Some(Code::F9),
        Key::F10 => Some(Code::F10),
        Key::F11 => Some(Code::F11),
        Key::F12 => Some(Code::F12),
        Key::Space => Some(Code::Space),
        Key::Minus => Some(Code::Minus),
        Key::Equals => Some(Code::Equal),
        Key::OpenBracket => Some(Code::BracketLeft),
        Key::CloseBracket => Some(Code::BracketRight),
        Key::Semicolon => Some(Code::Semicolon),
        Key::Quote => Some(Code::Quote),
        Key::Comma => Some(Code::Comma),
        Key::Period => Some(Code::Period),
        Key::Slash => Some(Code::Slash),
        Key::Backslash => Some(Code::Backslash),
        Key::Backtick => Some(Code::Backquote),
        _ => None,
    }
}

/// Converts held `egui` modifiers and key presses into a `HotKey` requiring at least one modifier.
#[cfg(target_os = "windows")]
pub fn hotkey_from_egui_chord(
    modifiers: egui::Modifiers,
    keys_down: &HashSet<egui::Key>,
) -> Option<HotKey> {
    let mut mods = Modifiers::empty();
    if modifiers.ctrl {
        mods |= Modifiers::CONTROL;
    }
    if modifiers.alt {
        mods |= Modifiers::ALT;
    }
    if modifiers.shift {
        mods |= Modifiers::SHIFT;
    }
    if modifiers.mac_cmd || modifiers.command && !modifiers.ctrl {
        mods |= Modifiers::SUPER;
    }
    if mods.is_empty() {
        return None;
    }

    let code = keys_down.iter().copied().find_map(egui_key_to_code)?;
    Some(HotKey::new(Some(mods), code))
}

/// Main-thread abstraction for dynamically rebinding the active global hotkey.
pub trait HotkeyRebinder {
    fn current_hotkey(&self) -> HotKey;
    fn rebind(&mut self, new_hotkey: HotKey) -> Result<(), String>;
}

/// Live `GlobalHotKeyManager` controller owned on the main thread by `BlipApp`.
pub struct LiveHotkeyRebinder {
    manager: GlobalHotKeyManager,
    current: HotKey,
    active_id: Arc<AtomicU32>,
}

impl LiveHotkeyRebinder {
    pub fn new(manager: GlobalHotKeyManager, current: HotKey, active_id: Arc<AtomicU32>) -> Self {
        Self {
            manager,
            current,
            active_id,
        }
    }
}

impl HotkeyRebinder for LiveHotkeyRebinder {
    fn current_hotkey(&self) -> HotKey {
        self.current
    }

    fn rebind(&mut self, new_hotkey: HotKey) -> Result<(), String> {
        if new_hotkey == self.current {
            return Ok(());
        }
        self.manager
            .unregister(self.current)
            .map_err(|err| format!("failed to unregister previous hotkey: {err}"))?;
        if let Err(err) = self.manager.register(new_hotkey) {
            let _ = self.manager.register(self.current);
            return Err(format!("failed to register new hotkey: {err}"));
        }
        self.current = new_hotkey;
        self.active_id.store(new_hotkey.id(), Ordering::Release);
        Ok(())
    }
}

/// Blocks on `receiver.recv()` until disconnected, toggling panel visibility on matching
/// `HotKeyState::Pressed` events and waking the UI via `sink`.
pub fn run_hotkey_loop<R>(
    receiver: &R,
    active_hotkey_id: &AtomicU32,
    visibility: &VisibilityState,
    sink: &dyn UiCommandSink,
) where
    R: HotkeyEventSource,
{
    run_hotkey_loop_with_cycle(receiver, active_hotkey_id, 0, visibility, sink);
}

/// Blocks on `receiver.recv()` until disconnected, handling both the primary toggle hotkey
/// and the optional hold-to-cycle hotkey (`cycle_hotkey_id`, `0` to disable).
pub fn run_hotkey_loop_with_cycle<R>(
    receiver: &R,
    active_hotkey_id: &AtomicU32,
    cycle_hotkey_id: u32,
    visibility: &VisibilityState,
    sink: &dyn UiCommandSink,
) where
    R: HotkeyEventSource,
{
    while let Ok(event) = receiver.recv() {
        if event.state != HotKeyState::Pressed {
            continue;
        }
        let expected_id = active_hotkey_id.load(Ordering::Acquire);
        if event.id == expected_id {
            let next_visible = visibility.toggle();
            sink.set_panel_visible(next_visible);
        } else if cycle_hotkey_id != 0 && event.id == cycle_hotkey_id {
            let newly_shown = visibility.show();
            visibility.push_cycle_tap();
            if newly_shown {
                sink.set_panel_visible(true);
            } else {
                sink.trigger_cycle_hotkey();
            }
        }
    }
}

/// Spawns the named `blip-hotkey` background thread blocking on `GlobalHotKeyEvent::receiver()`.
pub fn spawn_hotkey_thread(
    active_hotkey_id: Arc<AtomicU32>,
    visibility: Arc<VisibilityState>,
    sink: Arc<dyn UiCommandSink>,
) -> std::io::Result<JoinHandle<()>> {
    spawn_hotkey_thread_with_cycle(active_hotkey_id, 0, visibility, sink)
}

/// Spawns `blip-hotkey` with both primary toggle and hold-to-cycle hotkey handling.
pub fn spawn_hotkey_thread_with_cycle(
    active_hotkey_id: Arc<AtomicU32>,
    cycle_hotkey_id: u32,
    visibility: Arc<VisibilityState>,
    sink: Arc<dyn UiCommandSink>,
) -> std::io::Result<JoinHandle<()>> {
    thread::Builder::new()
        .name("blip-hotkey".to_owned())
        .spawn(move || {
            let receiver = GlobalHotKeyEvent::receiver();
            run_hotkey_loop_with_cycle(
                receiver,
                &active_hotkey_id,
                cycle_hotkey_id,
                &visibility,
                sink.as_ref(),
            );
        })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn mac_keycode_maps_letters_digits_and_rejects_modifiers() {
        assert_eq!(mac_keycode_to_code(9), Some(Code::KeyV));
        assert_eq!(mac_keycode_to_code(29), Some(Code::Digit0));
        assert_eq!(mac_keycode_to_code(122), Some(Code::F1));
        assert_eq!(mac_keycode_to_code(55), None);
    }

    #[test]
    fn custom_hotkey_round_trips_through_config_string() {
        let hk = HotKey::new(Some(Modifiers::META | Modifiers::SHIFT), Code::KeyK);
        assert_eq!(parse_hotkey(&serialize_hotkey(hk)).unwrap(), hk);
    }
    use std::sync::{mpsc, Condvar};
    use std::time::Duration;

    impl HotkeyEventSource for mpsc::Receiver<GlobalHotKeyEvent> {
        fn recv(&self) -> Result<GlobalHotKeyEvent, RecvError> {
            mpsc::Receiver::recv(self)
        }
    }

    #[derive(Default)]
    pub(crate) struct RecordingSink {
        commands: Mutex<Vec<bool>>,
        notify: Condvar,
    }

    impl RecordingSink {
        pub(crate) fn recorded(&self) -> Vec<bool> {
            self.commands
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
        }

        fn wait_for_len(&self, expected_len: usize) {
            let guard = self.commands.lock().unwrap_or_else(|e| e.into_inner());
            let (_guard, timeout_res) = self
                .notify
                .wait_timeout_while(guard, Duration::from_secs(2), |cmds| {
                    cmds.len() < expected_len
                })
                .unwrap_or_else(|e| e.into_inner());
            assert!(
                !timeout_res.timed_out(),
                "timed out waiting for {expected_len} sink commands"
            );
        }
    }

    impl UiCommandSink for RecordingSink {
        fn set_panel_visible(&self, visible: bool) {
            let mut guard = self.commands.lock().unwrap_or_else(|e| e.into_inner());
            guard.push(visible);
            self.notify.notify_all();
        }
    }

    #[test]
    fn default_hotkey_uses_platform_cmd_or_ctrl_alt_v() {
        let hk = default_hotkey();
        assert_eq!(hk.key, Code::KeyV);
        assert_eq!(hk.mods, CMD_OR_CTRL | Modifiers::ALT);
    }

    #[test]
    fn hotkey_loop_toggles_only_on_matching_pressed_events_and_syncs_with_ui_dismiss() {
        let hk = default_hotkey();
        let active_id = Arc::new(AtomicU32::new(hk.id()));
        let active_id_thread = Arc::clone(&active_id);
        let (tx, rx) = mpsc::channel();
        let visibility = Arc::new(VisibilityState::new());
        let sink = Arc::new(RecordingSink::default());

        let vis_thread = Arc::clone(&visibility);
        let sink_thread: Arc<dyn UiCommandSink> = sink.clone();
        let handle = std::thread::spawn(move || {
            run_hotkey_loop(&rx, &active_id_thread, &vis_thread, sink_thread.as_ref());
        });

        // 1. Unrelated hotkey ID must be ignored.
        tx.send(GlobalHotKeyEvent {
            id: hk.id().wrapping_add(1),
            state: HotKeyState::Pressed,
        })
        .unwrap();

        // 2. First matching press shows the panel; matching release must NOT hide it.
        tx.send(GlobalHotKeyEvent {
            id: hk.id(),
            state: HotKeyState::Pressed,
        })
        .unwrap();
        tx.send(GlobalHotKeyEvent {
            id: hk.id(),
            state: HotKeyState::Released,
        })
        .unwrap();

        sink.wait_for_len(1);
        assert!(visibility.is_visible());
        assert!(visibility.dismiss());
        assert!(!visibility.is_visible());

        // 3. After UI dismissal (`Esc`), next hotkey press must SHOW (`true`), not hide (`false`),
        //    and a subsequent press must HIDE (`false`).
        tx.send(GlobalHotKeyEvent {
            id: hk.id(),
            state: HotKeyState::Pressed,
        })
        .unwrap();
        tx.send(GlobalHotKeyEvent {
            id: hk.id(),
            state: HotKeyState::Pressed,
        })
        .unwrap();

        sink.wait_for_len(3);
        drop(tx);
        handle.join().unwrap();

        assert_eq!(sink.recorded(), vec![true, true, false]);
        assert!(!visibility.is_visible());
    }

    #[test]
    fn hotkey_serialize_parse_roundtrip() {
        let hk = default_hotkey();
        let encoded = serialize_hotkey(hk);
        let decoded = parse_hotkey(&encoded).expect("serialized hotkey must parse");
        assert_eq!(decoded, hk);
        assert!(format_hotkey_display(hk).ends_with("+V"));
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn hotkey_serialize_parse_roundtrip_and_egui_chord_capture() {
        let hk = default_hotkey();
        let encoded = serialize_hotkey(hk);
        let decoded = parse_hotkey(&encoded).expect("serialized hotkey must parse");
        assert_eq!(decoded, hk);
        assert!(format_hotkey_display(hk).ends_with("+V"));

        let mut keys = HashSet::new();
        keys.insert(egui::Key::B);
        // Rejects bare key without modifiers.
        assert_eq!(hotkey_from_egui_chord(egui::Modifiers::NONE, &keys), None);

        let mods = egui::Modifiers {
            alt: true,
            shift: true,
            ..Default::default()
        };
        let captured = hotkey_from_egui_chord(mods, &keys).expect("chord with modifiers");
        assert_eq!(captured.key, Code::KeyB);
        assert!(captured.mods.contains(Modifiers::ALT));
        assert!(captured.mods.contains(Modifiers::SHIFT));
    }
}

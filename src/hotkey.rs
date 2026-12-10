use std::sync::{mpsc::RecvError, Arc, Mutex};
use std::thread::{self, JoinHandle};

use global_hotkey::{
    hotkey::{Code, HotKey, Modifiers, CMD_OR_CTRL},
    GlobalHotKeyEvent, GlobalHotKeyEventReceiver, HotKeyState,
};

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
        }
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
}

/// Production `UiCommandSink` backed by a cloned `egui::Context`.
/// On macOS, native `NSPanel` visibility & positioning are driven on the main thread
/// by `MacOsPlatformWindow` inside `BlipApp::step_ui` (never via `ViewportCommand::Focus`
/// or `OuterPosition`, which would steal focus or overwrite `setFrameOrigin`).
pub struct EguiWakeSink {
    ctx: egui::Context,
    #[cfg(target_os = "windows")]
    win32_handle: Option<Win32WindowHandle>,
    #[cfg(target_os = "windows")]
    win32_platform: Option<Arc<WindowsPlatformWindow>>,
}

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

/// Blocks on `receiver.recv()` until disconnected, toggling panel visibility on matching
/// `HotKeyState::Pressed` events and waking the UI via `sink`.
pub fn run_hotkey_loop<R>(
    receiver: &R,
    expected_hotkey_id: u32,
    visibility: &VisibilityState,
    sink: &dyn UiCommandSink,
) where
    R: HotkeyEventSource,
{
    while let Ok(event) = receiver.recv() {
        if event.id == expected_hotkey_id && event.state == HotKeyState::Pressed {
            let next_visible = visibility.toggle();
            sink.set_panel_visible(next_visible);
        }
    }
}

/// Spawns the named `blip-hotkey` background thread blocking on `GlobalHotKeyEvent::receiver()`.
pub fn spawn_hotkey_thread(
    expected_hotkey_id: u32,
    visibility: Arc<VisibilityState>,
    sink: Arc<dyn UiCommandSink>,
) -> std::io::Result<JoinHandle<()>> {
    thread::Builder::new()
        .name("blip-hotkey".to_owned())
        .spawn(move || {
            let receiver = GlobalHotKeyEvent::receiver();
            run_hotkey_loop(receiver, expected_hotkey_id, &visibility, sink.as_ref());
        })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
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
        let (tx, rx) = mpsc::channel();
        let visibility = Arc::new(VisibilityState::new());
        let sink = Arc::new(RecordingSink::default());

        let vis_thread = Arc::clone(&visibility);
        let sink_thread: Arc<dyn UiCommandSink> = sink.clone();
        let handle = std::thread::spawn(move || {
            run_hotkey_loop(&rx, hk.id(), &vis_thread, sink_thread.as_ref());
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
}

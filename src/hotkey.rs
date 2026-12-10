use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc::RecvTimeoutError,
    Arc, Mutex,
};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use global_hotkey::{
    hotkey::{Code, HotKey, Modifiers, CMD_OR_CTRL},
    GlobalHotKeyEvent, GlobalHotKeyEventReceiver, HotKeyState,
};

const POLL_SHUTDOWN_INTERVAL: Duration = Duration::from_millis(200);

/// Shared generation-tracked visibility controller synchronizing the background
/// hotkey listener thread and the `egui` UI update loop without split-brain races.
#[derive(Debug)]
pub struct VisibilityState {
    inner: Mutex<VisibilityInner>,
}

#[derive(Debug, Clone, Copy)]
struct VisibilityInner {
    visible: bool,
    generation: u64,
    armed_for_focus_loss: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VisibilitySnapshot {
    pub visible: bool,
    pub generation: u64,
    pub armed_for_focus_loss: bool,
}

impl Default for VisibilityState {
    fn default() -> Self {
        Self::new()
    }
}

impl VisibilityState {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(VisibilityInner {
                visible: false,
                generation: 0,
                armed_for_focus_loss: false,
            }),
        }
    }

    pub fn snapshot(&self) -> VisibilitySnapshot {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        VisibilitySnapshot {
            visible: guard.visible,
            generation: guard.generation,
            armed_for_focus_loss: guard.armed_for_focus_loss,
        }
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

/// Seam through which the hotkey listener wakes and toggles the UI viewport.
pub trait UiCommandSink: Send + Sync {
    fn set_panel_visible(&self, visible: bool);
}

/// Production `UiCommandSink` backed by a cloned `egui::Context` (plus Win32 `HWND`
/// wakeup handling on Windows so `WM_PAINT` is never suppressed on a hidden window).
pub struct EguiWakeSink {
    ctx: egui::Context,
    #[cfg(target_os = "windows")]
    hwnd: Option<isize>,
}

impl EguiWakeSink {
    pub fn new(ctx: egui::Context, #[cfg(target_os = "windows")] hwnd: Option<isize>) -> Self {
        Self {
            ctx,
            #[cfg(target_os = "windows")]
            hwnd,
        }
    }
}

impl UiCommandSink for EguiWakeSink {
    fn set_panel_visible(&self, visible: bool) {
        #[cfg(target_os = "windows")]
        if let Some(raw_hwnd) = self.hwnd {
            use windows::Win32::Foundation::HWND;
            use windows::Win32::UI::WindowsAndMessaging::{ShowWindow, SW_HIDE, SW_SHOW};
            // SAFETY: `raw_hwnd` is the valid top-level Win32 window handle owned by `eframe`
            // for the lifetime of the event loop; `ShowWindow` is thread-safe across Win32 threads
            // and ensures `WS_VISIBLE` is set before `request_repaint()` posts `RDW_INTERNALPAINT`.
            unsafe {
                let _ = ShowWindow(
                    HWND(raw_hwnd as *mut core::ffi::c_void),
                    if visible { SW_SHOW } else { SW_HIDE },
                );
            }
        }

        if visible {
            self.ctx
                .send_viewport_cmd(egui::ViewportCommand::Visible(true));
        } else {
            self.ctx
                .send_viewport_cmd(egui::ViewportCommand::Visible(false));
        }
        self.ctx.request_repaint();
    }
}

/// Source of global hotkey events supporting bounded timeout polling for clean shutdown.
pub trait HotkeyEventSource {
    fn recv_timeout(&self, timeout: Duration) -> Result<GlobalHotKeyEvent, RecvTimeoutError>;
}

impl HotkeyEventSource for GlobalHotKeyEventReceiver {
    fn recv_timeout(&self, timeout: Duration) -> Result<GlobalHotKeyEvent, RecvTimeoutError> {
        GlobalHotKeyEventReceiver::recv_timeout(self, timeout).map_err(|err| match err {
            // In `global-hotkey 0.5`, the underlying channel is `crossbeam_channel::Receiver`.
            e if e.is_timeout() => RecvTimeoutError::Timeout,
            _ => RecvTimeoutError::Disconnected,
        })
    }
}

/// Returns Blip's platform-default global shortcut (`Cmd+Option+V` on macOS, `Ctrl+Alt+V` on Windows).
pub fn default_hotkey() -> HotKey {
    HotKey::new(Some(CMD_OR_CTRL | Modifiers::ALT), Code::KeyV)
}

/// Runs the blocking hotkey listener loop until the event source disconnects or `shutdown` is set.
pub fn run_hotkey_loop<R, S>(
    receiver: &R,
    expected_hotkey_id: u32,
    visibility: &VisibilityState,
    sink: &S,
    shutdown: &AtomicBool,
) where
    R: HotkeyEventSource,
    S: UiCommandSink,
{
    while !shutdown.load(Ordering::Acquire) {
        match receiver.recv_timeout(POLL_SHUTDOWN_INTERVAL) {
            Ok(event) => {
                if event.id == expected_hotkey_id && event.state == HotKeyState::Pressed {
                    let next_visible = visibility.toggle();
                    sink.set_panel_visible(next_visible);
                }
            }
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
}

/// RAII handle that signals and joins the background hotkey listener thread on drop.
pub struct HotkeyWorkerGuard {
    shutdown: Arc<AtomicBool>,
    join_handle: Option<JoinHandle<()>>,
}

impl HotkeyWorkerGuard {
    pub fn spawn<S>(
        expected_hotkey_id: u32,
        visibility: Arc<VisibilityState>,
        sink: S,
    ) -> std::io::Result<Self>
    where
        S: UiCommandSink + 'static,
    {
        let shutdown = Arc::new(AtomicBool::new(false));
        let shutdown_worker = Arc::clone(&shutdown);
        let join_handle = thread::Builder::new()
            .name("blip-hotkey".to_owned())
            .spawn(move || {
                let receiver = GlobalHotKeyEvent::receiver();
                run_hotkey_loop(
                    receiver,
                    expected_hotkey_id,
                    &visibility,
                    &sink,
                    &shutdown_worker,
                );
            })?;

        Ok(Self {
            shutdown,
            join_handle: Some(join_handle),
        })
    }
}

impl Drop for HotkeyWorkerGuard {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        if let Some(handle) = self.join_handle.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{mpsc, Condvar};

    impl HotkeyEventSource for mpsc::Receiver<GlobalHotKeyEvent> {
        fn recv_timeout(&self, timeout: Duration) -> Result<GlobalHotKeyEvent, RecvTimeoutError> {
            mpsc::Receiver::recv_timeout(self, timeout)
        }
    }

    #[derive(Default)]
    struct RecordingSink {
        commands: Mutex<Vec<bool>>,
        notify: Condvar,
    }

    impl RecordingSink {
        fn recorded(&self) -> Vec<bool> {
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
        let shutdown = Arc::new(AtomicBool::new(false));

        let vis_thread = Arc::clone(&visibility);
        let sink_thread = Arc::clone(&sink);
        let shutdown_thread = Arc::clone(&shutdown);
        let handle = std::thread::spawn(move || {
            run_hotkey_loop(
                &rx,
                hk.id(),
                &vis_thread,
                sink_thread.as_ref(),
                &shutdown_thread,
            );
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

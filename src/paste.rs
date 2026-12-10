use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use crate::platform::PlatformWindow;
use crate::watcher::SuppressionRegistry;

pub const MODIFIER_DRAIN_TIMEOUT: Duration = Duration::from_millis(200);
pub const MODIFIER_POLL_INTERVAL: Duration = Duration::from_millis(10);
const CLIPBOARD_WRITE_RETRIES: usize = 5;
const CLIPBOARD_WRITE_RETRY_DELAY: Duration = Duration::from_millis(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PasteOutcome {
    Injected { primary_was_held: bool },
    AbortedModifierDrainTimeout,
}

pub trait ClipboardWriter: Send + Sync {
    fn write_text(&self, text: &str) -> Result<(), String>;
}

pub trait ModifierInspector: Send + Sync {
    /// Returns `true` if `Shift`, `Option/Alt`, `Win` (or `Control` on macOS) is physically held.
    fn non_primary_modifiers_down(&self) -> bool;

    /// Returns `true` if `Cmd` (macOS) or `Ctrl` (Windows) is physically held.
    fn primary_paste_modifier_down(&self) -> bool;
}

pub trait KeyInjector: Send + Sync {
    fn inject_paste(&self, primary_already_held: bool) -> Result<(), String>;
}

/// Production `arboard` clipboard writer with bounded retry on transient OS lock contention.
pub struct ArboardClipboardWriter;

impl ClipboardWriter for ArboardClipboardWriter {
    fn write_text(&self, text: &str) -> Result<(), String> {
        let mut last_err = String::new();
        for attempt in 0..CLIPBOARD_WRITE_RETRIES {
            match arboard::Clipboard::new().and_then(|mut cb| cb.set_text(text.to_owned())) {
                Ok(()) => return Ok(()),
                Err(err) => {
                    last_err = err.to_string();
                    if attempt + 1 < CLIPBOARD_WRITE_RETRIES {
                        thread::sleep(CLIPBOARD_WRITE_RETRY_DELAY);
                    }
                }
            }
        }
        Err(format!("arboard set_text failed: {last_err}"))
    }
}

/// Clears the OS clipboard with bounded retry on transient lock contention.
pub fn clear_os_clipboard() -> Result<(), String> {
    let mut last_err = String::new();
    for attempt in 0..CLIPBOARD_WRITE_RETRIES {
        match arboard::Clipboard::new().and_then(|mut cb| cb.clear()) {
            Ok(()) => return Ok(()),
            Err(err) => {
                last_err = err.to_string();
                if attempt + 1 < CLIPBOARD_WRITE_RETRIES {
                    thread::sleep(CLIPBOARD_WRITE_RETRY_DELAY);
                }
            }
        }
    }
    Err(format!("arboard clear failed: {last_err}"))
}

/// Production physical modifier inspector (`CGEventSourceFlagsState` on macOS, `GetAsyncKeyState` on Windows).
pub struct OsModifierInspector;

impl ModifierInspector for OsModifierInspector {
    fn non_primary_modifiers_down(&self) -> bool {
        #[cfg(target_os = "macos")]
        {
            let flags = macos_event_flags();
            // Drain Shift (1<<17) and Option/Alt (1<<19) only; never drain Cmd (1<<20) or Ctrl (1<<18).
            (flags & ((1 << 17) | (1 << 19))) != 0
        }
        #[cfg(target_os = "windows")]
        {
            use windows::Win32::UI::Input::KeyboardAndMouse::{
                GetAsyncKeyState, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
            };
            // SAFETY: `GetAsyncKeyState` is safe to call from any thread; MSB (< 0) indicates pressed.
            unsafe {
                GetAsyncKeyState(i32::from(VK_SHIFT.0)) < 0
                    || GetAsyncKeyState(i32::from(VK_MENU.0)) < 0
                    || GetAsyncKeyState(i32::from(VK_LWIN.0)) < 0
                    || GetAsyncKeyState(i32::from(VK_RWIN.0)) < 0
            }
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            false
        }
    }

    fn primary_paste_modifier_down(&self) -> bool {
        #[cfg(target_os = "macos")]
        {
            // Command (1<<20).
            (macos_event_flags() & (1 << 20)) != 0
        }
        #[cfg(target_os = "windows")]
        {
            use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_CONTROL};
            // SAFETY: `GetAsyncKeyState` is safe to call from any thread; MSB (< 0) indicates pressed.
            unsafe { GetAsyncKeyState(i32::from(VK_CONTROL.0)) < 0 }
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            false
        }
    }
}

#[cfg(target_os = "macos")]
fn macos_event_flags() -> u64 {
    #[link(name = "ApplicationServices", kind = "framework")]
    extern "C" {
        fn CGEventSourceFlagsState(state_id: u32) -> u64;
    }
    const K_CG_EVENT_SOURCE_STATE_COMBINED_SESSION_STATE: u32 = 0;
    // SAFETY: `CGEventSourceFlagsState` is a pure C API returning the current HID modifier bitmask.
    unsafe { CGEventSourceFlagsState(K_CG_EVENT_SOURCE_STATE_COMBINED_SESSION_STATE) }
}

/// Production `enigo` keycode injector using raw `Key::Other(9)` (macOS) / `Key::Other(0x56)` (Windows).
pub struct EnigoKeyInjector;

impl KeyInjector for EnigoKeyInjector {
    fn inject_paste(&self, primary_already_held: bool) -> Result<(), String> {
        use enigo::{
            Direction::{Click, Press, Release},
            Enigo, Key, Keyboard, Settings,
        };
        let mut enigo = Enigo::new(&Settings::default())
            .map_err(|err| format!("failed to initialize enigo: {err}"))?;

        #[cfg(target_os = "macos")]
        let (primary_key, raw_v) = (Key::Meta, Key::Other(9));
        #[cfg(target_os = "windows")]
        let (primary_key, raw_v) = (Key::Control, Key::Other(0x56));
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        let (primary_key, raw_v) = (Key::Control, Key::Unicode('v'));

        if !primary_already_held {
            enigo
                .key(primary_key, Press)
                .map_err(|err| format!("enigo primary press failed: {err}"))?;
        }
        let click_res = enigo.key(raw_v, Click);
        if !primary_already_held {
            let _ = enigo.key(primary_key, Release);
        }
        click_res.map_err(|err| format!("enigo V click failed: {err}"))
    }
}

/// Executes Stages 1–2 synchronously on the caller (UI) thread and Stages 3–5 in the
/// single-flight background paste pipeline.
pub fn run_stages_1_and_2(
    payload: &str,
    suppression: &SuppressionRegistry,
    platform: &dyn PlatformWindow,
) -> bool {
    suppression.suppress_text(payload);
    platform.hide_and_restore_focus(true)
}

pub fn run_stages_3_to_5(
    payload: &str,
    writer: &dyn ClipboardWriter,
    modifiers: &dyn ModifierInspector,
    injector: &dyn KeyInjector,
    drain_timeout: Duration,
    poll_interval: Duration,
) -> Result<PasteOutcome, String> {
    // Stage 3: Write payload to OS clipboard via arboard.
    writer.write_text(payload)?;

    // Stage 4: Drain physical Shift, Option/Alt, Win (and Control on macOS) up to 200ms.
    let deadline = Instant::now() + drain_timeout;
    while modifiers.non_primary_modifiers_down() {
        if Instant::now() >= deadline {
            return Ok(PasteOutcome::AbortedModifierDrainTimeout);
        }
        thread::sleep(poll_interval);
    }

    // Stage 5: Conditional raw keycode injection respecting physical Cmd/Ctrl state.
    let primary_held = modifiers.primary_paste_modifier_down();
    injector.inject_paste(primary_held)?;
    Ok(PasteOutcome::Injected {
        primary_was_held: primary_held,
    })
}

/// Spawns Stages 3–5 on a background `blip-paste` thread guarded by a single-flight flag.
pub fn spawn_paste_background(payload: String, in_flight: Arc<AtomicBool>) {
    if in_flight
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    let _ = thread::Builder::new()
        .name("blip-paste".to_owned())
        .spawn(move || {
            let _ = run_stages_3_to_5(
                &payload,
                &ArboardClipboardWriter,
                &OsModifierInspector,
                &EnigoKeyInjector,
                MODIFIER_DRAIN_TIMEOUT,
                MODIFIER_POLL_INTERVAL,
            );
            in_flight.store(false, Ordering::Release);
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::sync::Mutex;

    struct FakePlatform {
        events: Mutex<Vec<&'static str>>,
        restore_ok: bool,
    }

    impl PlatformWindow for FakePlatform {
        fn show_near_cursor(&self, _w: f32, _h: f32, _ppp: f32) {}
        fn hide_and_restore_focus(&self, restore_focus: bool) -> bool {
            assert!(restore_focus);
            self.events.lock().unwrap().push("stage2:hide_restore");
            self.restore_ok
        }
    }

    struct FakeWriter {
        events: Arc<Mutex<Vec<&'static str>>>,
    }

    impl ClipboardWriter for FakeWriter {
        fn write_text(&self, _text: &str) -> Result<(), String> {
            self.events.lock().unwrap().push("stage3:write_clipboard");
            Ok(())
        }
    }

    struct FakeModifiers {
        events: Arc<Mutex<Vec<&'static str>>>,
        non_primary_polls_before_release: usize,
        polls: AtomicUsize,
        primary_held: bool,
    }

    impl ModifierInspector for FakeModifiers {
        fn non_primary_modifiers_down(&self) -> bool {
            let n = self.polls.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                self.events.lock().unwrap().push("stage4:drain_modifiers");
            }
            n < self.non_primary_polls_before_release
        }

        fn primary_paste_modifier_down(&self) -> bool {
            self.primary_held
        }
    }

    struct FakeInjector {
        events: Arc<Mutex<Vec<&'static str>>>,
        observed_primary_held: Mutex<Option<bool>>,
    }

    impl KeyInjector for FakeInjector {
        fn inject_paste(&self, primary_already_held: bool) -> Result<(), String> {
            *self.observed_primary_held.lock().unwrap() = Some(primary_already_held);
            self.events.lock().unwrap().push("stage5:inject_paste");
            Ok(())
        }
    }

    #[test]
    fn paste_pipeline_executes_strict_1_through_5_order_and_respects_held_primary_modifier() {
        let suppression = SuppressionRegistry::new();
        let platform = FakePlatform {
            events: Mutex::new(Vec::new()),
            restore_ok: true,
        };
        assert!(run_stages_1_and_2("hello-world", &suppression, &platform));
        assert!(suppression.is_suppressed("hello-world"));
        assert_eq!(
            *platform.events.lock().unwrap(),
            vec!["stage2:hide_restore"]
        );

        let events = Arc::new(Mutex::new(Vec::new()));
        let writer = FakeWriter {
            events: Arc::clone(&events),
        };
        let modifiers = FakeModifiers {
            events: Arc::clone(&events),
            non_primary_polls_before_release: 2,
            polls: AtomicUsize::new(0),
            primary_held: true,
        };
        let injector = FakeInjector {
            events: Arc::clone(&events),
            observed_primary_held: Mutex::new(None),
        };

        let outcome = run_stages_3_to_5(
            "hello-world",
            &writer,
            &modifiers,
            &injector,
            Duration::from_millis(100),
            Duration::from_millis(1),
        )
        .unwrap();

        assert_eq!(
            outcome,
            PasteOutcome::Injected {
                primary_was_held: true
            }
        );
        assert_eq!(*injector.observed_primary_held.lock().unwrap(), Some(true));
        assert_eq!(
            *events.lock().unwrap(),
            vec![
                "stage3:write_clipboard",
                "stage4:drain_modifiers",
                "stage5:inject_paste",
            ]
        );
    }

    #[test]
    fn paste_pipeline_aborts_injection_when_modifier_drain_times_out() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let writer = FakeWriter {
            events: Arc::clone(&events),
        };
        let modifiers = FakeModifiers {
            events: Arc::clone(&events),
            non_primary_polls_before_release: usize::MAX,
            polls: AtomicUsize::new(0),
            primary_held: false,
        };
        let injector = FakeInjector {
            events: Arc::clone(&events),
            observed_primary_held: Mutex::new(None),
        };

        let outcome = run_stages_3_to_5(
            "hello-world",
            &writer,
            &modifiers,
            &injector,
            Duration::from_millis(15),
            Duration::from_millis(2),
        )
        .unwrap();

        assert_eq!(outcome, PasteOutcome::AbortedModifierDrainTimeout);
        assert_eq!(*injector.observed_primary_held.lock().unwrap(), None);
        let _ = Instant::now();
    }

    #[test]
    fn paste_pipeline_aborts_on_stage2_focus_restore_failure_and_supports_released_primary() {
        let suppression = SuppressionRegistry::new();
        let failing_platform = FakePlatform {
            events: Mutex::new(Vec::new()),
            restore_ok: false,
        };
        assert!(!run_stages_1_and_2(
            "blocked-paste",
            &suppression,
            &failing_platform
        ));

        let events = Arc::new(Mutex::new(Vec::new()));
        let writer = FakeWriter {
            events: Arc::clone(&events),
        };
        let modifiers = FakeModifiers {
            events: Arc::clone(&events),
            non_primary_polls_before_release: 0,
            polls: AtomicUsize::new(0),
            primary_held: false,
        };
        let injector = FakeInjector {
            events: Arc::clone(&events),
            observed_primary_held: Mutex::new(None),
        };

        let outcome = run_stages_3_to_5(
            "released-primary",
            &writer,
            &modifiers,
            &injector,
            Duration::from_millis(50),
            Duration::from_millis(1),
        )
        .unwrap();

        assert_eq!(
            outcome,
            PasteOutcome::Injected {
                primary_was_held: false
            }
        );
        assert_eq!(*injector.observed_primary_held.lock().unwrap(), Some(false));
    }
}

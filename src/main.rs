#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::process::ExitCode;
use std::sync::Arc;

use blip::hotkey::{default_hotkey, EguiWakeSink, HotkeyWorkerGuard, VisibilityState};
use blip::shell::{build_native_options, BlipApp};
use global_hotkey::GlobalHotKeyManager;

#[cfg(target_os = "windows")]
fn extract_win32_hwnd(cc: &eframe::CreationContext<'_>) -> Option<isize> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let handle = cc.window_handle().ok()?;
    match handle.as_raw() {
        RawWindowHandle::Win32(win32) => Some(win32.hwnd.get()),
        _ => None,
    }
}

fn run() -> Result<(), String> {
    // Must be initialized and kept alive on the main thread (macOS & Win32 message-loop requirement).
    let hotkey_manager = GlobalHotKeyManager::new()
        .map_err(|err| format!("failed to initialize GlobalHotKeyManager: {err}"))?;
    let hotkey = default_hotkey();
    hotkey_manager.register(hotkey).map_err(|err| {
        format!(
            "failed to register global shortcut ({hotkey}): {err} (is another Blip instance running?)"
        )
    })?;

    let visibility = Arc::new(VisibilityState::new());
    let visibility_for_app = Arc::clone(&visibility);
    let hotkey_id = hotkey.id();
    let native_options = build_native_options();

    let run_result = eframe::run_native(
        "Blip",
        native_options,
        Box::new(move |cc| {
            let sink = EguiWakeSink::new(
                cc.egui_ctx.clone(),
                #[cfg(target_os = "windows")]
                extract_win32_hwnd(cc),
            );
            let worker =
                HotkeyWorkerGuard::spawn(hotkey_id, Arc::clone(&visibility_for_app), sink)?;
            Ok(Box::new(BlipApp::new(visibility_for_app, Some(worker))))
        }),
    )
    .map_err(|err| format!("eframe runtime error: {err}"));

    // Explicitly retain `hotkey_manager` until after the native event loop exits.
    drop(hotkey_manager);
    run_result
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("blip: {err}");
            ExitCode::FAILURE
        }
    }
}

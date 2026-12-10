#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::process::ExitCode;
use std::sync::Arc;

use blip::hotkey::{
    default_hotkey, spawn_hotkey_thread, EguiWakeSink, UiCommandSink, VisibilityState,
};
use blip::platform::PlatformWindow;
use blip::shell::{build_native_options, BlipApp};
use global_hotkey::GlobalHotKeyManager;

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
            #[cfg(target_os = "macos")]
            let (platform, sink): (Arc<dyn PlatformWindow>, Arc<dyn UiCommandSink>) = {
                let mac_panel = Arc::new(
                    blip::platform::macos::MacOsPlatformWindow::install_from_creation_context(cc)
                        .map_err(std::io::Error::other)?,
                );
                let sink = Arc::new(EguiWakeSink::from_creation_context(cc));
                (mac_panel, sink)
            };

            #[cfg(target_os = "windows")]
            let (platform, sink): (Arc<dyn PlatformWindow>, Arc<dyn UiCommandSink>) = {
                let win_handle = blip::hotkey::Win32WindowHandle::from_creation_context(cc);
                let win_platform = Arc::new(blip::platform::windows::WindowsPlatformWindow::new(
                    win_handle.map_or(0, |h| h.0),
                ));
                let sink = Arc::new(EguiWakeSink::from_creation_context(
                    cc,
                    win_handle,
                    Some(Arc::clone(&win_platform)),
                ));
                (win_platform, sink)
            };

            #[cfg(not(any(target_os = "macos", target_os = "windows")))]
            let (platform, sink): (Arc<dyn PlatformWindow>, Arc<dyn UiCommandSink>) = (
                Arc::new(blip::platform::NoopPlatformWindow),
                Arc::new(EguiWakeSink::from_creation_context(cc)),
            );

            let _hotkey_thread = spawn_hotkey_thread(
                hotkey_id,
                Arc::clone(&visibility_for_app),
                Arc::clone(&sink),
            )?;
            Ok(Box::new(BlipApp::new(visibility_for_app, sink, platform)))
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

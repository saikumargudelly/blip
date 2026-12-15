#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::env;
use std::process::ExitCode;
use std::sync::{atomic::AtomicU32, Arc};

use auto_launch::AutoLaunchBuilder;

use blip::db::{default_db_path, ClipboardStore};
#[cfg(target_os = "windows")]
use blip::hotkey::EguiWakeSink;
use blip::hotkey::{
    cycle_hotkey, default_hotkey, parse_hotkey, spawn_hotkey_thread_with_cycle, LiveHotkeyRebinder,
    UiCommandSink, VisibilityState, CONFIG_KEY_GLOBAL_HOTKEY,
};
use blip::platform::PlatformWindow;
#[cfg(target_os = "windows")]
use blip::shell::{build_native_options, BlipApp};
use blip::sync::SyncGuard;
use blip::watcher::{SuppressionRegistry, WatcherGuard};
use global_hotkey::GlobalHotKeyManager;

#[cfg(target_os = "windows")]
fn run() -> Result<(), String> {
    // Initialize SQLite schema upfront before launching background watchers.
    let db_path = default_db_path()?;
    let ui_store = ClipboardStore::open(&db_path)?;
    let initial_config = ui_store.load_app_config();
    let _ = set_auto_launch_enabled(initial_config.launch_at_login);
    let suppression = Arc::new(SuppressionRegistry::new());

    // Must be initialized and kept alive on the main thread (macOS & Win32 message-loop requirement).
    let hotkey_manager = GlobalHotKeyManager::new()
        .map_err(|err| format!("failed to initialize GlobalHotKeyManager: {err}"))?;
    let hotkey = ui_store
        .get_config(CONFIG_KEY_GLOBAL_HOTKEY)
        .ok()
        .flatten()
        .and_then(|spec| parse_hotkey(&spec).ok())
        .unwrap_or_else(default_hotkey);
    hotkey_manager.register(hotkey).map_err(|err| {
        format!(
            "failed to register global shortcut ({hotkey}): {err} (is another Blip instance running?)"
        )
    })?;
    let cycle_hk = cycle_hotkey();
    let cycle_hotkey_id = if cycle_hk != hotkey && hotkey_manager.register(cycle_hk).is_ok() {
        cycle_hk.id()
    } else {
        0
    };

    let active_hotkey_id = Arc::new(AtomicU32::new(hotkey.id()));
    let hotkey_rebinder =
        LiveHotkeyRebinder::new(hotkey_manager, hotkey, Arc::clone(&active_hotkey_id));
    let visibility = Arc::new(VisibilityState::new());
    let visibility_for_app = Arc::clone(&visibility);
    let native_options = build_native_options();

    eframe::run_native(
        "Blip",
        native_options,
        Box::new(move |cc| {
            egui_extras::install_image_loaders(&cc.egui_ctx);
            let ctx_for_sync = cc.egui_ctx.clone();
            let sync_guard = SyncGuard::start(
                db_path.clone(),
                Some(Arc::new(move || ctx_for_sync.request_repaint())),
            )
            .map_err(std::io::Error::other)?;
            let sync_handle = sync_guard.handle();

            let ctx_for_watcher = cc.egui_ctx.clone();
            let watcher_guard = WatcherGuard::start(
                db_path,
                Arc::clone(&suppression),
                Some(Arc::new(move |text| {
                    sync_handle.notify_local_copy(text.to_owned());
                    ctx_for_watcher.request_repaint();
                })),
            )
            .map_err(std::io::Error::other)?;

            #[cfg(target_os = "macos")]
            let (platform, sink): (Arc<dyn PlatformWindow>, Arc<dyn UiCommandSink>) = {
                let sink: Arc<dyn UiCommandSink> =
                    Arc::new(EguiWakeSink::from_creation_context(cc));
                let mac_panel = Arc::new(
                    blip::platform::macos::MacOsPlatformWindow::install_from_creation_context(
                        cc,
                        Arc::clone(&visibility_for_app),
                        Arc::clone(&sink),
                    )
                    .map_err(std::io::Error::other)?,
                );
                mac_panel.set_status_item_visible(initial_config.show_menu_bar_icon);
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

            let _hotkey_thread = spawn_hotkey_thread_with_cycle(
                Arc::clone(&active_hotkey_id),
                cycle_hotkey_id,
                Arc::clone(&visibility_for_app),
                Arc::clone(&sink),
            )?;
            Ok(Box::new(
                BlipApp::new(
                    visibility_for_app,
                    sink,
                    platform,
                    ui_store,
                    suppression,
                    Some(watcher_guard),
                )
                .with_sync(sync_guard)
                .with_hotkey_rebinder(Box::new(hotkey_rebinder))
                .with_auto_launch_setter(Box::new(set_auto_launch_enabled)),
            ))
        }),
    )
    .map_err(|err| format!("eframe runtime error: {err}"))
}

#[cfg(not(target_os = "windows"))]
fn run() -> Result<(), String> {
    let db_path = default_db_path()?;
    let ui_store = ClipboardStore::open(&db_path)?;
    let initial_config = ui_store.load_app_config();
    let _ = set_auto_launch_enabled(initial_config.launch_at_login);
    let suppression = Arc::new(SuppressionRegistry::new());

    let hotkey_manager = GlobalHotKeyManager::new()
        .map_err(|err| format!("failed to initialize GlobalHotKeyManager: {err}"))?;
    let hotkey = ui_store
        .get_config(CONFIG_KEY_GLOBAL_HOTKEY)
        .ok()
        .flatten()
        .and_then(|spec| parse_hotkey(&spec).ok())
        .unwrap_or_else(default_hotkey);
    hotkey_manager.register(hotkey).map_err(|err| {
        format!(
            "failed to register global shortcut ({hotkey}): {err} (is another Blip instance running?)"
        )
    })?;
    let cycle_hk = cycle_hotkey();
    let cycle_hotkey_id = if cycle_hk != hotkey && hotkey_manager.register(cycle_hk).is_ok() {
        cycle_hk.id()
    } else {
        0
    };

    let active_hotkey_id = Arc::new(AtomicU32::new(hotkey.id()));
    let hotkey_rebinder =
        LiveHotkeyRebinder::new(hotkey_manager, hotkey, Arc::clone(&active_hotkey_id));
    let visibility = Arc::new(VisibilityState::new());

    #[cfg(target_os = "macos")]
    {
        use blip::macos_ui::{build_native_appkit_ui, MacOsWakeHub, MacOsWakeSink, NativeUiParams};
        use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};
        use objc2_foundation::MainThreadMarker;

        let wake_hub = MacOsWakeHub::new();
        let sink: Arc<dyn UiCommandSink> = Arc::new(MacOsWakeSink::new(Arc::clone(&wake_hub)));

        let wake_for_sync = Arc::clone(&wake_hub);
        let sync_guard = SyncGuard::start(
            db_path.clone(),
            Some(Arc::new(move || wake_for_sync.wake_reload())),
        )?;
        let sync_handle = sync_guard.handle();

        let wake_for_watcher = Arc::clone(&wake_hub);
        let sync_for_watcher = sync_handle.clone();
        let watcher_guard = Arc::new(WatcherGuard::start(
            db_path,
            Arc::clone(&suppression),
            Some(Arc::new(move |text| {
                sync_for_watcher.notify_local_copy(text.to_owned());
                wake_for_watcher.wake_reload();
            })),
        )?);
        let _hotkey_thread = spawn_hotkey_thread_with_cycle(
            Arc::clone(&active_hotkey_id),
            cycle_hotkey_id,
            Arc::clone(&visibility),
            Arc::clone(&sink),
        )
        .map_err(|e| format!("failed to spawn hotkey thread: {e}"))?;

        let mtm = MainThreadMarker::new()
            .ok_or_else(|| "macOS run loop must start on main thread".to_owned())?;
        let app = NSApplication::sharedApplication(mtm);
        app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
        let mac_panel = Arc::new(blip::platform::macos::MacOsPlatformWindow::new_native(
            Arc::clone(&visibility),
            Arc::clone(&sink),
        )?);
        mac_panel.set_status_item_visible(initial_config.show_menu_bar_icon);

        let _controller = build_native_appkit_ui(
            mtm,
            NativeUiParams {
                store: ui_store,
                suppression,
                visibility,
                platform: mac_panel,
                wake_hub: &wake_hub,
                sync_handle: Some(sync_handle),
                watcher: Some(Arc::clone(&watcher_guard)),
                auto_launch_setter: Some(Box::new(set_auto_launch_enabled)),
                hotkey_rebinder: Some(Box::new(hotkey_rebinder)),
            },
        )?;

        unsafe {
            app.run();
        }
    }

    #[cfg(not(target_os = "macos"))]
    {
        let _ = (ui_store, suppression, visibility, hotkey_rebinder);
    }

    Ok(())
}

#[cfg(target_os = "macos")]
fn ensure_macos_accessibility_trusted() {
    #[link(name = "ApplicationServices", kind = "framework")]
    extern "C" {
        fn AXIsProcessTrustedWithOptions(options: *const core::ffi::c_void) -> bool;
    }

    // SAFETY: Passing NULL queries current Accessibility trust without spawning a duplicate
    // system prompt dialog.
    let trusted = unsafe { AXIsProcessTrustedWithOptions(core::ptr::null()) };
    if !trusted {
        let _ = std::process::Command::new("osascript")
            .args([
                "-e",
                "display alert \"Blip Requires Accessibility Access\" message \"Blip needs Accessibility permissions to simulate Cmd+V paste shortcuts. Grant access in System Settings -> Privacy & Security -> Accessibility, then relaunch Blip.\" as critical buttons {\"Open Settings\"} default button \"Open Settings\"",
            ])
            .status();
        let _ = std::process::Command::new("open")
            .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility")
            .status();
        std::process::exit(1);
    }
}

fn set_auto_launch_enabled(enabled: bool) -> Result<(), String> {
    let current_exe = env::current_exe().map_err(|e| format!("current_exe failed: {e}"))?;
    let app_name = "Blip";

    // macOS: resolve the path up to the .app bundle root when running as a bundle.
    #[cfg(target_os = "macos")]
    let app_path = current_exe
        .parent()
        .and_then(|p| p.parent())
        .and_then(|p| p.parent())
        .filter(|p| p.extension().is_some_and(|ext| ext == "app"))
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| current_exe.to_string_lossy().into_owned());

    // Windows & fallback: use the raw executable path.
    #[cfg(not(target_os = "macos"))]
    let app_path = current_exe.to_string_lossy().into_owned();

    let auto = AutoLaunchBuilder::new()
        .set_app_name(app_name)
        .set_app_path(&app_path)
        .set_use_launch_agent(true)
        .build()
        .map_err(|e| format!("AutoLaunchBuilder failed: {e}"))?;

    let is_enabled = auto
        .is_enabled()
        .map_err(|e| format!("auto-launch check failed: {e}"))?;
    if enabled && !is_enabled {
        auto.enable()
            .map_err(|e| format!("auto-launch enable failed: {e}"))?;
    } else if !enabled && is_enabled {
        auto.disable()
            .map_err(|e| format!("auto-launch disable failed: {e}"))?;
    }
    Ok(())
}

fn main() -> ExitCode {
    #[cfg(target_os = "macos")]
    ensure_macos_accessibility_trusted();

    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("blip: {err}");
            ExitCode::FAILURE
        }
    }
}

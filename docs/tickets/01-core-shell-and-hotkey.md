# 01: Core Cargo Manifest, Hidden `eframe` (`glow`) Shell, and Main/Background Hotkey Lifecycle

**What to build:** Initialize Blip's Cargo project with the approved cross-platform dependency manifest (`glow` renderer, zero `wgpu`/webview dependencies), configure the main-thread `GlobalHotKeyManager` (`Cmd+Option+V` on macOS, `Ctrl+Alt+V` on Windows) and macOS `Accessory` activation policy, launch a hidden borderless `480x360` always-on-top `eframe` window (`visible = false`, `taskbar = false`, `active = true`), and run a dedicated background hotkey `std::thread` that wakes `egui` (`ViewportCommand::Visible` + `request_repaint()`) on `HotKeyState::Pressed` while allowing clean dismissal via `Esc`, focus loss, or hotkey toggle.

**Blocked by:** None (can start immediately)

**Status:** claimed

- [ ] `Cargo.toml` compiles cleanly with `eframe` (`glow`, `default_fonts`, `default-features = false`) and all approved cross-platform dependencies, without `wgpu`, Tauri, Electron, or webviews.
- [ ] `GlobalHotKeyManager` is initialized and kept alive on the main thread; default shortcut resolves to `Cmd+Option+V` on macOS and `Ctrl+Alt+V` on Windows.
- [ ] Background `std::thread` listens on a `GlobalHotKeyEvent` receiver, ignores `HotKeyState::Released` and unrelated hotkey IDs, toggles shared visibility state on `HotKeyState::Pressed`, and dispatches `ViewportCommand::Visible(...)` + `request_repaint()` to the cloned `egui::Context`.
- [ ] `eframe` launches hidden (`visible = false`, `decorations = false`, `taskbar = false`, `active = true`, `always_on_top`, `[480.0, 360.0]`) and dismisses cleanly on `Esc` or focus loss while keeping visibility state synchronized with the hotkey thread.
- [ ] Unit tests at the `hotkey` and `shell` seams pass, `cargo clippy --all-targets -- -D warnings` and `cargo fmt --check` pass, and release build idle RSS on macOS measures `< 40 MB`.

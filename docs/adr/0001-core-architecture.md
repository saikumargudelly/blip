# ADR 0001: Native `eframe` (`glow`) Shell, Non-Activating Focus Model, and Bounded Local-First Architecture

- **Status:** Accepted (Windows); Superseded on macOS by [ADR 0002](0002-native-appkit-macos-ui.md)
- **Date:** 2026-12-10

## Context

Blip must run cross-platform on macOS and Windows with `< 40 MB` idle RSS, strictly keyboard-driven UX, secure clipboard monitoring (ignoring password-manager/transient markers and self-writes), reliable paste injection back into the previously focused window, and zero-cloud LAN sync.

## Decision

1. **UI & Renderer:** Build natively in Rust using `eframe` / `egui` (`0.29`) with `default-features = false` and `features = ["glow", "default_fonts"]`. Exclude `wgpu`, Tauri, Electron, and webviews to stay under the `40 MB` idle RAM ceiling.
2. **Lifecycle & Hotkey Threading:** Register `GlobalHotKeyManager` (`Cmd+Option+V` on macOS, `Ctrl+Alt+V` on Windows) on the main thread, and block on `GlobalHotKeyEvent::receiver()` in a dedicated `std::thread` holding a cloned `egui::Context` so events wake the UI even while the window is hidden (`egui` pauses `update()` when invisible).
3. **Platform Focus Preservation:**
   - **macOS:** Mutate the underlying `winit` `NSWindow` (`WinitWindow`, verified equal 528-byte instance size to `NSPanel`) via `object_setClass` to a custom `NSPanel` subclass overriding `canBecomeKeyWindow -> true`, styled with `NSWindowStyleMaskNonactivatingPanel`, `canJoinAllSpaces | fullScreenAuxiliary`, `NSStatusWindowLevel`, and `hidesOnDeactivate = false`. Position directly with native AppKit `setFrameOrigin`.
   - **Windows:** Record `GetForegroundWindow()` on hotkey press before showing Blip, position near `GetCursorPos()` clamped to monitor bounds, bring Blip forward (`AttachThreadInput` fallback), and restore `SetForegroundWindow(stored_hwnd)` prior to paste injection.
4. **Storage Bound:** Use bundled SQLite (`rusqlite`) capped strictly at 200 rows via SQL triggers / FIFO eviction.
5. **LAN Sync (Phase 2):** Use `mdns-sd` for link-local discovery, `spake2` for PIN-authenticated `ed25519-dalek` long-term key exchange, and `snow` (`Noise_XX`) over TCP with top-of-stack hash deduplication and zero re-broadcasting of incoming items.

## Consequences

- `eframe` `0.29` exposes raw handles through `raw_window_handle::HasWindowHandle` (`raw-window-handle` `0.6`), where AppKit yields `ns_view` (requiring `[ns_view window]` to obtain the `NSWindow`).
- Specific crate feature flags and cross-platform compatibility gaps found in primary docs (e.g., `objc2-app-kit` per-class feature gates, `windows` Win32 sub-features, `mdns-sd 0.4` Unix-only `nix` dependency) must be explicitly resolved in Phase 1 before locking `Cargo.toml`.

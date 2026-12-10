# 02: macOS Non-Activating `NSPanel` Injection and Windows Focus Record-and-Restore

**What to build:** Preserve target-application focus across macOS and Windows when summoning and dismissing the Blip **Panel**. On macOS, mutate the `winit` `NSWindow` into a custom `NSPanel` subclass (`canBecomeKeyWindow -> true`) with `NonactivatingPanel`, `canJoinAllSpaces | fullScreenAuxiliary`, `NSStatusWindowLevel`, `hidesOnDeactivate = false`, and native `setFrameOrigin` cursor-screen positioning. On Windows, record `GetForegroundWindow()` on hotkey press, position via `GetCursorPos() / pixels_per_point` clamped to monitor work area, foreground Blip (with `AttachThreadInput` fallback), focus the `egui` input, and restore `stored_hwnd` on dismiss.

**Blocked by:** 01: Core Cargo Manifest, Hidden `eframe` (`glow`) Shell, and Main/Background Hotkey Lifecycle

**Status:** ready-for-agent

- [ ] macOS `eframe` setup extracts `[ns_view window]` via `cc.window_handle()`, asserts `class_getInstanceSize` safety, mutates the window class via `object_setClass` to `BlipPanel` (`NSPanel` subclass returning `true` for `canBecomeKeyWindow`), and configures `NonactivatingPanel`, `CanJoinAllSpaces | FullScreenAuxiliary`, `NSStatusWindowLevel`, and `hidesOnDeactivate(false)`.
- [ ] macOS positioning uses native AppKit `setFrameOrigin` clamped to the cursor screen's `visibleFrame` with zero `egui` Y-flip math; dismissal calls `orderOut` and polls `isKeyWindow == false`.
- [ ] Windows hotkey wake records `GetForegroundWindow()`, computes monitor-clamped logical position from `GetCursorPos()` and `pixels_per_point`, shows and foregrounds Blip (using `AttachThreadInput` fallback if needed), and restores/polls `GetForegroundWindow() == stored_hwnd` (up to `100ms`) on hide.

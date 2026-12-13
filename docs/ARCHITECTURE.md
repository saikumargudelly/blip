# Blip Architecture (HLD + TDD)

## System Overview & Design Budgets

Blip is a pure-Rust, keyboard-driven clipboard manager and zero-cloud LAN sync utility targeting native OS responsiveness with minimal resource overhead:

- **Idle Footprint:** `< 40 MB` physical footprint (`~24 MB` measured idle `phys_footprint` on macOS; `~8.5 MB` cold RSS).
- **Binary Size:** `~3.3 MB` stripped release binary on macOS (`lto = "thin"`, `codegen-units = 1`, `panic = "abort"`).
- **Energy Impact:** `0.0–0.1` idle Energy Impact (adaptive watcher backoff + UDP probe backoff + zero-wakeup tray idle).
- **Zero Cloud / Zero Webviews:** No Electron, Tauri, or external servers.

---

## Module Map

| Module | Responsibility |
| :--- | :--- |
| `src/main.rs` | Entry point, platform bootstrap, global hotkey registration, watcher + sync startup |
| `src/picker.rs` | In-memory `PickerState` cache, `nucleo-matcher` filtering, `reclaim_idle_memory()` |
| `src/db.rs` | SQLite persistence (`WAL`), deduplication, retention limits, `entry_images` BLOB/thumb storage |
| `src/classify.rs` | Zero-dependency content classification (`Color`, `Url`, `Json`, `Multiline`, `Plain`) |
| `src/macos_ui.rs` | Native AppKit `NSPanel`, `NSVisualEffectView`, `NSTableView` cell pooling, `NSTimer` purge |
| `src/macos_settings.rs` | Lazy 4-tab AppKit Preferences UI (`General`, `Appearance`, `LAN Sync`, `Storage`) |
| `src/shell.rs` | Windows `eframe`/`egui` DWM Acrylic UI, tray lifecycle, deferred working-set trim |
| `src/watcher/*` | OS clipboard watchers (`NSPasteboard` poll on macOS; `WM_CLIPBOARDUPDATE` on Windows) |
| `src/sync/*` | mDNS + UDP `:4243` discovery, `SPAKE2` pairing, `Noise_XX` encrypted TCP sync |
| `src/paste.rs` | Focus restoration + modifier drain + `Cmd+V` / `Ctrl+V` injection pipeline |

```mermaid
flowchart LR
    OSClip["OS Clipboard (NSPasteboard / Win32)"] --> Watcher["src/watcher/* (Filter + Hash + Suppress)"]
    Watcher --> DB["src/db.rs (SQLite WAL + entry_images)"]
    Watcher --> SyncOut["src/sync/mod.rs (Noise_XX TCP)"]
    SyncIn["LAN Peer (Noise_XX TCP)"] --> DB
    DB --> Picker["src/picker.rs (nucleo-matcher)"]
    Picker --> MacUI["src/macos_ui.rs (AppKit NSPanel)"]
    Picker --> WinUI["src/shell.rs (egui + glow)"]
    MacUI --> Paste["src/paste.rs (Focus Restore + Paste)"]
    WinUI --> Paste
```

---

## Concurrency & Runtime Model

1. **Main UI Thread:**
   - **macOS:** Runs `NSApplication` main run loop. Background watcher/sync/hotkey events wake the main thread via `MacOsWakeHub` (main-queue dispatch) to update `MacOsUiState` and reload `NSTableView`.
   - **Windows:** Runs `eframe`/`egui` event loop (`ControlFlow::Wait` when hidden in tray).
2. **Clipboard Watcher Thread (`blip-watcher-macos` / `blip-watcher-windows`):**
   - Isolated `std::thread` that filters concealed/transient entries, hashes payloads before decoding, deduplicates against `SuppressionRegistry`, and writes to SQLite.
3. **`tokio` Async Runtime (`rt`, `net`, `time`, `sync`, `macros`, `io-util`):**
   - Drives mDNS (`_blip-sync._tcp.local.`), UDP beacon/pinhole task (`:4243`), TCP listener, and outbound `Noise_XX` sync streams.

---

## Memory & Energy Lifecycle

### macOS (`src/macos_ui.rs`, `src/macos_settings.rs`)
- **Non-Activating Panel:** Subclasses `NSPanel` (`Borderless | NonactivatingPanel | Resizable`) with `canBecomeKeyWindow = true` and `canBecomeMainWindow = false` so search input works without stealing focus from the active app.
- **`NSTableView` Cell Pooling & UI Caching:** `build_row_view` reuses cells via `makeViewWithIdentifier:owner:` (`"blip_row"`), restricts `setWantsLayer(true)` to expanded/selected rows, uses static `ns_string!` literals for badges and shortcuts, caches `CAShapeLayer` squircle mask paths across frames, and skips SQLite reloads when `HISTORY_REVISION` is unchanged.
- **Lazy Settings:** `SettingsRefs` starts empty; the 4-tab `NSStackView` tree is built only when Settings opens and torn down (`removeFromSuperview()` + `Retained::from_raw` release) on exit or panel hide.
- **Bounded Thumbnail Cache:** 20-item LRU cache of `<= 200 px` `NSImage` thumbnails decoded inside `objc2::rc::autoreleasepool` and cleared on hide.

### Windows (`src/shell.rs`, `src/watcher/windows.rs`)
- **Tray Lifecycle & Lazy Settings:** Closing Settings or hiding to the tray drops transient Settings buffers (`cached_trusted_peers`, inputs, banners) and clears `PickerState`.
- **Immediate Watcher Drop:** `handle_clipboard_update` drops temporary UTF-16 buffers immediately after SQLite ingestion.

### Unified Post-Drain Reclaim (`src/picker.rs`)
- `reclaim_idle_memory()` runs **~150 ms after** UI teardown so AppKit/CoreAnimation or `eframe`/`glow` finish draining transient objects first (cancelled if reopened before the deadline):
  - **macOS:** `NSTimer` (`0.15s`) calls `malloc_zone_pressure_relief(null, 0)`.
  - **Windows:** `BlipApp::update()` calls `HeapCompact(GetProcessHeap(), HEAP_FLAGS(0))` + `SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX)` without requesting another repaint.

### Adaptive Backoff
- **macOS Watcher (`src/watcher/macos.rs`):** Polls `changeCount` every `250 ms` (`MACOS_POLL_ACTIVE`), backing off to `750 ms` (`MACOS_POLL_IDLE`) after `40` unchanged polls.
- **Event-Driven LAN Sync (`src/sync/mod.rs`):**
  - **State 1 — Dormant / Local Only:** No repeating timers, mDNS advertiser/browser, or UDP `:4243` beacon broadcaster; parks only on `TcpListener::accept().await`.
  - **State 2 — Active Pairing Mode (`ActiveDiscovery`):** Starts mDNS + UDP `:4243` beacons (`1.5s` -> `~6s` after `20` empty probes) only when `/pair` or Settings → Devices opens, shutting down on pairing success or after a `60s` inactivity timeout.
  - **State 3 — Paired & Event-Driven:** Outbound `Noise_XX` clip delivery is triggered via `tokio::sync::mpsc` on new local text clips, with bounded exponential backoff (`5s` -> `30s` -> `2m`, max `3` attempts) for unreachable peers.

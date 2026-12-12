# QA Matrix & Performance Benchmarks

## Automated Test Suite

Run the full Rust verification suite before any release:

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

The `33` unit/integration tests cover:
- **`db` (`src/db.rs`):** Default DB path resolution, `WAL` + `busy_timeout`, deduplication & same-ms recency bump, `source_device` migration, `identity` & `trusted_peers` persistence, dynamic `history_limit`, `5 MiB` per-image cap, `100 MiB` FIFO eviction, and `ON DELETE CASCADE` cleanup.
- **`classify` (`src/classify.rs`):** Hex color parsing (`#RGB`–`#RRGGBBAA`), URL/JSON/Multiline/Plain detection.
- **`picker` (`src/picker.rs`):** `nucleo-matcher` fuzzy ranking, image keyword/dimension filtering (`"image"`, `"png"`, `"WxH"`), selection clamping, and SQLite delete sync.
- **`watcher` (`src/watcher/`):** `500 ms` `SuppressionRegistry` TTL, macOS concealed/transient/1Password type filtering, Windows `ExcludeClipboardContentFromMonitorProcessing` & `CanIncludeInClipboardHistory` filtering.
- **`paste` (`src/paste.rs`):** 5-stage focus-restore + modifier-drain + paste injection ordering and timeout handling.
- **`sync` (`src/sync/mod.rs`):** Slash-command parsing (`/pair`, `/peers`), target resolution, `SPAKE2` pairing + `Noise_XX` chunked sync + dedup, and idle stream timeout.

---

## Cross-Platform Manual QA Checklist

### macOS
- [ ] Summon/hide with `Cmd+Option+V` (or custom shortcut) without stealing focus from the active app.
- [ ] `Cmd+1`…`Cmd+9` and `Enter` paste text and PNG images into external apps.
- [ ] Hover-expand shows multiline preview / `<= 200 px` image thumbnail cleanly.
- [ ] Password manager copies (e.g., 1Password) are excluded from history.
- [ ] Preferences (`Cmd+,` or gear icon): all 4 tabs (`General`, `Appearance`, `LAN Sync`, `Storage`) render and tear down cleanly.
- [ ] Sleep/wake recovery: hotkey and clipboard watcher continue working after macOS sleep.
- [ ] Gatekeeper check on fresh `.dmg`: `xattr -cr /Applications/Blip.app` launches cleanly.

### Windows
- [ ] System tray lifecycle: starts hidden, toggles via `Ctrl+Alt+V` (or custom shortcut), hides to tray on `Esc` / focus loss.
- [ ] DWM Acrylic rendering and `Ctrl+1`…`Ctrl+9` / `Enter` paste injection.
- [ ] Working-set trim executes ~150 ms after hiding to tray without idle wakeups.

### Cross-OS LAN Sync (Mac ↔ Windows)
- [ ] Both devices discover each other on the same Wi-Fi (`1 Peer Nearby`).
- [ ] 1-tap **Pair Device** / `/pair <ip> <pin>` completes `SPAKE2` + `Noise_XX` handshake.
- [ ] Text clips sync bidirectionally without echo loops; image clips stay local-only.
- [ ] Unpair/re-pair and Wi-Fi toggle recover cleanly.

---

## Footprint & Energy Profiling Protocol

### macOS Measurement Commands
```bash
PID=$(pgrep -x blip)
ls -lh /Applications/Blip.app/Contents/MacOS/blip
ps -o pid,rss,%cpu,etime -p "$PID"
footprint "$PID"
heap -s "$PID" | head -n 30
```
- **Energy:** Check **Activity Monitor → Energy → Energy Impact / 12 hr Power** while idle.

### Windows Measurement
- Open **Task Manager → Details**, enable **Memory (active private working set)**, and verify working set after hiding to tray for >1 second.

### `v0.2.7` Reference Baseline (macOS `aarch64`)

| Metric | Measured Value | Budget Target |
| :--- | :---: | :---: |
| Mach-O Release Binary | `3.3 MB` | Minimal |
| Cold Idle `phys_footprint` | `24 MB` (peak `25 MB`) | `< 40 MB` |
| Cold Idle `RSS` | `~8.5 MB` | `< 40 MB` |
| Idle `%CPU` | `0.0%` | `< 0.5%` |

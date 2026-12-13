# Blip — Project Instructions

## Stack & Repo Map
- **Language & Runtime:** Rust (edition 2021), `tokio` (async LAN sync), `rusqlite` (bundled SQLite), `nucleo-matcher` (fuzzy filtering).
- **UI:** Native AppKit (`objc2`, `objc2-app-kit`, `objc2-foundation`) on macOS; `eframe`/`egui` + `winit` + `windows` on Windows.
- **Sync & Crypto:** `mdns-sd` discovery, `snow` (`Noise_XX`), `spake2`, `ed25519-dalek`, `blake2`.
- **Key Paths:**
  - `src/main.rs`, `src/lib.rs` — Entrypoints and module wiring.
  - `src/db.rs` — SQLite persistence, deduplication, and `entry_images` BLOB/thumbnail storage.
  - `src/picker.rs` — In-memory history cache, `nucleo-matcher` filtering, and `reclaim_idle_memory()`.
  - `src/macos_ui.rs`, `src/macos_settings.rs` — macOS `NSPanel`/`NSTableView` UI and lazy Settings.
  - `src/shell.rs` — Windows `eframe`/`egui` UI shell and tray lifecycle.
  - `src/watcher/`, `src/sync/`, `src/platform/` — Clipboard watchers, LAN sync, and OS abstractions.
  - `packaging/` — App bundle metadata, icons, and macOS `Info.plist.inc`.

## Commands
- **Fast check:** `cargo check --all-targets`
- **Format & lint:** `cargo fmt --check && cargo clippy --all-targets -- -D warnings`
- **Test:** `cargo test`
- **Dev run:** `cargo run`
- **Release build:** `cargo build --release` (thin LTO, `panic = "abort"`, stripped)

## Project-Specific Architectural Invariants
1. **Memory & Dependency Budget:** Keep idle RSS `< 40 MB` and dependencies minimal; never add new crates to `Cargo.toml` without explicit approval.
2. **Constraint Integrity:** Never weaken `CONSTRAINTS.md` or suppress lints (`#[allow(...)]`) to make checks pass.
3. **Platform Isolation:** Keep macOS AppKit (`objc2-*`) and Windows (`eframe`/`windows`) UI/platform code strictly behind `#[cfg(target_os = "...")]` boundaries.
4. **Idle Memory Reclamation:** Preserve `reclaim_idle_memory()` behavior in `src/picker.rs` and lazy initialization in `src/macos_settings.rs` so background RSS stays within budget.
5. **Sync & Crypto Boundaries:** Do not alter `Noise_XX` / `spake2` / `ed25519-dalek` handshake or `rusqlite` deduplication invariants without verifying `docs/DATA_AND_PROTOCOL.md`.

## Token & Edit Discipline
- Edit only files directly required for the task; avoid speculative refactors or unrelated comment changes.
- Inspect targeted files and symbol ranges (`rg -n` then bounded `read_file`) instead of scanning broad directories.
- Run `cargo check --all-targets` during iteration and `cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test` before finishing.

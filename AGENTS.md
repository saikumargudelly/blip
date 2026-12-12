# Blip Agent Instructions

## Hard Invariants
- Never weaken [CONSTRAINTS.md](./CONSTRAINTS.md) to make checks pass. Read it in full during `/plan`, `/system-design`, `/code-review`, or before adding dependencies / changing core architecture (not needed for trivial 1-file fixes).
- Keep idle RSS `< 40 MB` and dependencies minimal; do not add new crates without approval.

## Codebase Map
- `src/db.rs` — SQLite persistence, deduplication, and `entry_images` BLOB/thumbnail storage
- `src/picker.rs` — In-memory history cache, `nucleo-matcher` filtering, and `reclaim_idle_memory()`
- `src/macos_ui.rs` & `src/macos_settings.rs` — Native AppKit `NSPanel`/`NSTableView` UI and lazy Settings
- `src/shell.rs` — Windows `eframe`/`egui` UI shell and tray lifecycle
- `src/watcher/` & `src/sync/` — Platform clipboard watchers and mDNS/UDP + `Noise_XX` LAN sync

## Verification Tiers (Rust)
- **Tier 1 (During Iteration / After Edit Batch):** `cargo check --all-targets`
- **Tier 2 (Task End):** `cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test`
- **Tier 3 (Release / Perf Changes):** `cargo build --release` + verify idle RSS `< 40 MB`

## Reference Docs (Load Only When Needed)
- Terms: [GLOSSARY.md](./GLOSSARY.md) | Decisions: [docs/adr/](./docs/adr/) | Tickets: [docs/tickets/](./docs/tickets/)

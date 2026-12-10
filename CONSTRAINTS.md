# Constraints

Last reviewed: 2026-12-10

## Floor (always enforced, no setup required)

- No new lint or compiler suppression attributes (`#[allow(...)]`, `#![allow(...)]`) without documented justification and exception tracking
- No unimplemented stubs (`todo!()`, `unimplemented!()`, empty `Err(_) => {}` swallow blocks) in committed code
- No skipped (`#[ignore]`) or deleted tests without a reason in the commit message
- No secrets, private keys, or pairing PINs in source or logs
- Prohibited stacks/backends: NO Tauri, Electron, webviews, or `wgpu` (`eframe` must use the `glow` backend exclusively)
- This file does not get weakened to make a change pass

## Enforced with numbers

| Dimension | Rule | Checked by | Runs at |
|-----------|------|-----------|---------|
| Compile & Types | Zero compiler errors or warnings | `cargo check --all-targets` | every edit (Tier 1) |
| Lint | Zero Clippy warnings across targets | `cargo clippy --all-targets -- -D warnings` | task end (Tier 2) |
| Formatting | Zero formatting diffs | `cargo fmt --check` | task end (Tier 2) |
| Tests | 100% of unit & integration tests pass | `cargo test` | task end (Tier 2) |
| Release Build | Clean optimized binary build | `cargo build --release` | milestone / ship (Tier 3) |
| History Bound | Hard maximum of 200 items in SQLite | `cargo test db::` (SQLite trigger / eviction tests) | task end (Tier 2) |
| Idle Memory | Resident memory (RSS) < 40 MB when idle/hidden | macOS `ps -o rss= -p <pid>` smoke check (< 40960 KB) | milestone / ship (Tier 3) |

## Measured, not yet enforced

| Metric | Today | Direction |
|--------|-------|-----------|
| Release binary size | baseline pending initial build | track & minimize |
| Idle RSS (macOS `glow`) | baseline pending initial build | must stay < 40 MB |

## Exceptions

| ID | Rule | Path | Reason | Owner | Expires |
|----|------|------|--------|-------|---------|

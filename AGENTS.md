# Blip Agent Instructions

Read [CONSTRAINTS.md](./CONSTRAINTS.md) before writing code. Do not weaken it to make a change pass.

## Stack & Verification Tiers (Rust)
- **Tier 1 (Fast / Every Edit):** `cargo check --all-targets`
- **Tier 2 (Task End):** `cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test`
- **Tier 3 (Milestone / Release):** `cargo build --release` + idle RSS verification (`< 40 MB`)

## Domain Documentation
- Vocabulary lives in [GLOSSARY.md](./GLOSSARY.md).
- Architectural decisions live in [docs/adr/](./docs/adr/).
- Feature tickets live in [docs/tickets/](./docs/tickets/) (or GitHub Issues once a remote is configured).

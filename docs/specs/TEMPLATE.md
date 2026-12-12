# Feature Spec: `<Feature Name>` (`Planned (v0.3.0+)`)

## 1. Problem Statement & User Story
- **Problem:** What friction or missing capability does this solve?
- **User Story:** As a Blip user, I want `<action>` so that `<outcome>`.

## 2. Scope & Non-Goals
- **In Scope:**
  - Bullet list of concrete deliverables.
- **Non-Goals:**
  - Explicitly state what is deferred or out of scope.

## 3. Functional Behavior, Shortcuts & State Transitions (FDD)
- **Entry Point / Trigger:** (e.g., hotkey, slash command, row action, Preferences tab)
- **Keyboard Shortcuts:**
  - macOS: `<shortcut>`
  - Windows: `<shortcut>`
- **State Transitions:** Describe or diagram (`flowchart` / `stateDiagram-v2`) normal flow, cancellation (`Esc`), and error states.

## 4. Data, Protocol & Security Impact
- **SQLite (`src/db.rs`):** New tables, columns, migrations, or `config` keys (or `None`).
- **LAN Sync (`src/sync/`):** Wire protocol changes or local-only scope.
- **Privacy / Security:** Pasteboard exclusions, key handling, or permission requirements.

## 5. Memory & Energy Budget Check
- **Idle Footprint Impact:** Confirm `< 40 MB` `phys_footprint` / RSS is preserved.
- **Idle CPU / Energy:** Confirm zero polling regression and clean `reclaim_idle_memory()` teardown.
- **Dependencies:** Confirm zero new crates (or justify any addition against `CONSTRAINTS.md`).

## 6. Acceptance Criteria & Test Cases
- [ ] Unit tests in `src/<module>.rs`
- [ ] `cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test`
- [ ] Manual macOS + Windows verification

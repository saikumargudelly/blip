# 04: Keyboard-Driven `nucleo-matcher` Fuzzy Picker UI and 5-Stage Paste Simulation Pipeline

**What to build:** Render a fast, strictly keyboard-driven `egui` search and history picker backed by `nucleo-matcher` (auto-focused query input, `Up`/`Down` and `Ctrl+N`/`Ctrl+P` selection, `Cmd+Backspace`/`Ctrl+Delete` item deletion, `Esc` dismiss) and wire `Enter` to execute the strict 5-stage **Paste Pipeline**: (1) `500ms` hash suppression, (2) hide & verified focus restore, (3) `arboard` clipboard write, (4) `<= 200ms` physical **Modifier Drain** (`Shift`, `Option/Alt`, `Win` only — never `Cmd`/`Ctrl`, aborting on timeout), and (5) raw keycode paste injection via `enigo` (`Key::Other(9)` on macOS, `Key::Other(0x56)` on Windows, respecting whether `Cmd`/`Ctrl` is already physically held).

**Blocked by:** 02: macOS Non-Activating `NSPanel` Injection and Windows Focus Record-and-Restore, 03: Bounded 200-Item SQLite History Store and Secure OS Clipboard Watchers

**Status:** ready-for-agent

- [ ] Opening the **Panel** auto-focuses the search `TextEdit` (`request_focus`), fuzzy-ranks the 200 SQLite entries via `nucleo-matcher`, supports keyboard navigation and item deletion, and stays responsive under `< 40 MB` RSS.
- [ ] Pressing `Enter` executes Stages 1 -> 2 -> 3 -> 4 -> 5 in exact order and aborts Stage 5 injection if Stage 2 focus restore fails or Stage 4 modifier drain (`Shift`, `Option/Alt`, `Win`) exceeds `200ms`.
- [ ] Stage 5 inspects physical `Cmd`/`Ctrl` state and injects raw keycode `Key::Other(9)` (macOS) / `Key::Other(0x56)` (Windows), wrapping in `Key::Meta` / `Key::Control` press-release only when `Cmd`/`Ctrl` is not already physically held.

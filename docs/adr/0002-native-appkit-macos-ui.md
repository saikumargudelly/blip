# ADR 0002: Native AppKit UI on macOS & `egui` on Windows

- **Status:** Accepted
- **Context:** `eframe`/`egui` on macOS kept idle RSS and `Malloc Small` footprint elevated and lacked native `NSPanel` non-activating behavior and `NSVisualEffectView` Liquid Glass integration.
- **Decision:** Gate `eframe`/`egui` strictly to `#[cfg(target_os = "windows")]` and build Blip's macOS frontend directly in Rust over `objc2` + `objc2-app-kit` (`NSPanel`, `NSVisualEffectView`, `NSTableView` cell pooling, lazy Settings).
- **Consequences:** Drops macOS cold idle `phys_footprint` to `~24 MB` (`~8.5 MB` RSS) and release binary size to `~3.3 MB`, at the cost of maintaining two platform UI shells (`src/macos_ui.rs` and `src/shell.rs`) sharing `src/picker.rs` and `src/db.rs`.

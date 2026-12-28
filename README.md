<div align="center">

<img src="assets/blip-icon.svg" width="96" alt="Blip Logo" />

# Blip

**Ultra-lightweight, keyboard-driven clipboard manager & zero-cloud LAN sync for macOS and Windows.**

[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
[![Release](https://img.shields.io/github/v/release/saikumargudelly/blip?color=brightgreen)](https://github.com/saikumargudelly/blip/releases)
[![macOS](https://img.shields.io/badge/macOS-Apple%20Silicon-black?logo=apple)](https://github.com/saikumargudelly/blip/releases)
[![Windows](https://img.shields.io/badge/Windows-x64-0078D6?logo=windows)](https://github.com/saikumargudelly/blip/releases)

[Download Latest Release](https://github.com/saikumargudelly/blip/releases) · [Website](https://saikumargudelly.github.io/blip/) · [Report a Bug](https://github.com/saikumargudelly/blip/issues)

</div>

---

## Why Blip?

- **Sub-40 MB Footprint:** Built in pure Rust with native AppKit (`NSPanel` + `NSTableView` cell pooling) on macOS and `egui` (`glow`) on Windows—~**24 MB** idle physical footprint on macOS (~3.3 MB binary). Dismissing the popover tears down transient state and reclaims freed heap pages (`malloc_zone_pressure_relief` / `HeapCompact`) ~150 ms later. Zero Electron, zero Tauri, zero webviews.
- **Liquid Glass UI:** Native `NSVisualEffectView` on macOS and DWM Acrylic on Windows, with a compact vertical popover and smooth hover-triggered accordion previews.
- **100% Keyboard-Driven:** Summon from anywhere, fuzzy-search with `nucleo-matcher`, and paste directly into the active app without touching your mouse.
- **Smart Content Badges:** Automatic detection for **Hex Colors** (with live color swatches), **URLs**, **JSON**, and **Multiline** snippets.
- **Zero-Cloud Encrypted LAN Sync:** Automatically discovers devices on your local network via `mDNS`, pairs with a 6-digit `SPAKE2` PIN, and syncs clipboard history over `Noise_XX` (`ed25519-dalek`) TCP streams.
- **Privacy & Password Manager Safe:** Automatically ignores concealed/transient clipboard entries from 1Password, Bitwarden, and macOS/Windows password managers, plus custom ignore keywords in Preferences.

---

## Installation

### macOS (Apple Silicon)

1. Download **`Blip-macos-aarch64.dmg`** (or `Blip-macos-aarch64.zip`) from the [Releases](https://github.com/saikumargudelly/blip/releases) page.
2. Open the `.dmg` and drag **Blip.app** into **Applications**.
3. Because Blip is signed with a self-signed **`"Blip Release"`** certificate (without a paid Apple Developer account), macOS quarantines browser downloads on first launch. Allow it via **System Settings -> Privacy & Security -> Open Anyway**, or clear the quarantine flag with:
   ```bash
   xattr -rd com.apple.quarantine /Applications/Blip.app
   ```
4. On first launch, grant permission so Blip can simulate `Cmd+V` paste shortcuts:
   - **macOS 27.3+:** **System Settings -> Privacy & Security -> System & App Protection Override**, click **`+`** to add `/Applications/Blip.app`, and choose **Override System Protections**.
   - **macOS < 27.3:** **System Settings -> Privacy & Security -> Accessibility**.

### Windows (x64)

1. Download **`blip.exe`** from the [Releases](https://github.com/saikumargudelly/blip/releases) page.
2. Run `blip.exe` (auto-launch on login can be toggled in **Preferences -> General**).

---

## Shortcuts & Commands

| Action | macOS | Windows |
| :--- | :--- | :--- |
| **Summon / Hide Blip** | `Cmd + Option + V` *(customizable)* | `Ctrl + Alt + V` *(customizable)* |
| **Paste Selected Item** | `Enter` | `Enter` |
| **Quick-Paste Items 1–9** | `Cmd + 1` … `Cmd + 9` | `Ctrl + 1` … `Ctrl + 9` |
| **Navigate List** | `↑` / `↓` or `Ctrl + P` / `Ctrl + N` | `↑` / `↓` or `Ctrl + P` / `Ctrl + N` |
| **Delete Selected Item** | `Cmd + Backspace` | `Ctrl + Delete` |
| **Open Preferences** | `Cmd + ,` or Gear icon | `Ctrl + ,` or Gear icon |

---

## Zero-Cloud LAN Sync

Sync your clipboard across Macs and Windows PCs on the same Wi-Fi/LAN without any cloud server:

1. **On Device A:** Click **Pair Device** (or type `/pair` in the search bar and press `Enter`) to generate a 6-digit `SPAKE2` PIN.
2. **On Device B:** Type `/pair <ip> <pin>` (or use **Preferences -> LAN Sync**) and press `Enter` to exchange `ed25519` identity keys.
3. **Check Connected Peers:** Type `/peers` or open **Preferences -> LAN Sync**.

---

## Building from Source

```bash
# macOS .app + .dmg bundle
cargo install cargo-bundle
cargo bundle --release

# Windows binary
cargo build --release
```

---

## Reference Documentation

| Document | Description |
| :--- | :--- |
| [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) | High-level & technical design, module map, concurrency, and memory lifecycle |
| [docs/DATA_AND_PROTOCOL.md](docs/DATA_AND_PROTOCOL.md) | SQLite schema/ERD, retention caps, and LAN sync wire protocol |
| [docs/QA_BENCHMARKS.md](docs/QA_BENCHMARKS.md) | Automated test suite, cross-platform QA checklist, and footprint benchmarks |
| [SECURITY.md](SECURITY.md) | Vulnerability reporting, pasteboard privacy rules, and LAN sync threat model |
| [CONSTRAINTS.md](CONSTRAINTS.md) | Hard architectural and resource invariants |
| [GLOSSARY.md](GLOSSARY.md) | Domain terminology |
| [docs/adr/README.md](docs/adr/README.md) | Architecture Decision Records |

---

## License

MIT License — see [LICENSE](LICENSE) for details.

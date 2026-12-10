# Blip

An ultra-lightweight (`< 40 MB` idle RAM), Rust-powered, strictly keyboard-driven clipboard manager for macOS and Windows with zero-cloud, encrypted P2P LAN sync.

Built natively on `eframe` / `egui` using the `glow` OpenGL backend (no Electron, Tauri, webviews, or `wgpu`), backed by a 200-item bounded SQLite history store and password-manager-safe OS clipboard watchers.

---

## Keyboard Shortcuts

| Action | macOS | Windows |
|---|---|---|
| **Summon / Toggle Panel** | `Cmd + Option + V` | `Ctrl + Alt + V` |
| **Navigate History** | `Up` / `Down` or `Ctrl + P` / `Ctrl + N` | `Up` / `Down` or `Ctrl + P` / `Ctrl + N` |
| **Paste Selected Entry** | `Enter` | `Enter` |
| **Delete Selected Entry** | `Cmd + Backspace` | `Ctrl + Delete` |
| **Dismiss Without Pasting** | `Esc` (or click outside) | `Esc` (or click outside) |

> Typing anywhere inside the panel automatically routes keystrokes into the `nucleo-matcher` fuzzy search bar.

---

## LAN Sync Guide (Zero-Cloud P2P)

Blip discovers peers on your local network via link-local mDNS (`_blip-sync._tcp.local.`), pairs devices using a 6-digit **SPAKE2** PIN exchange to establish trusted **`ed25519-dalek`** identities, and transfers clipboard updates over encrypted **`Noise_XX`** (`snow`) TCP streams.

All pairing commands run directly from the search bar—no mouse or settings window required:

1. **On Machine A:** Summon Blip and type:
   ```text
   /pair
   ```
   Press `Enter`. Blip opens a 60-second pairing window and displays a generated 6-digit PIN along with Machine A's peer name.

2. **On Machine B:** Summon Blip and type:
   ```text
   /pair <ip-or-peer-name> <pin>
   ```
   Press `Enter` (for example: `/pair 192.168.1.42:51234 482910` or `/pair WorkMac 482910`). Both machines authenticate via SPAKE2 and persist each other's `ed25519` public keys in SQLite (`trusted_peers`).

3. **Verify Peers:** Type `/peers` and press `Enter` to view trusted and LAN-discovered `Noise_XX` peers.

---

## Installation

### Download Prebuilt Releases
1. Download the archive for your platform from the **GitHub Releases** page:
   - **macOS (Apple Silicon):** `Blip-macos-aarch64.zip` (extract `Blip.app` into `/Applications`)
   - **Windows (x64):** `blip.exe`
2. **macOS Accessibility Permissions:** On first launch, Blip checks `AXIsProcessTrustedWithOptions`. If Accessibility access has not been granted yet, Blip alerts you and opens **System Settings → Privacy & Security → Accessibility**. Toggle **Blip** on and relaunch so `Cmd + V` paste simulation works across apps.

### Build from Source
```bash
cargo build --release
```
To create the macOS `.app` bundle locally (`LSUIElement` accessory mode):
```bash
cargo install cargo-bundle --locked
cargo bundle --release
```

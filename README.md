# Blip

An ultra-lightweight (`< 40 MB` idle RAM), Rust-powered, keyboard-driven clipboard manager for macOS and Windows with OS-native Liquid Glass styling and zero-cloud, encrypted P2P LAN sync.

Built natively on `eframe` / `egui` using the `glow` OpenGL backend (no Electron, Tauri, webviews, or `wgpu`), backed by a configurable SQLite history store (default 200 items, `50`/`100`/`200`/`500` selectable) and password-manager-safe OS clipboard watchers.

---

## Keyboard Shortcuts & UI Controls

| Action | macOS | Windows |
|---|---|---|
| **Summon / Toggle Panel** | `Cmd + Option + V` (rebindable) *(or click Menu Bar paperclip)* | `Ctrl + Alt + V` (rebindable) |
| **Navigate History** | `Up` / `Down` or `Ctrl + P` / `Ctrl + N` | `Up` / `Down` or `Ctrl + P` / `Ctrl + N` |
| **Paste Selected Entry** | `Enter` | `Enter` |
| **Quick-Paste Top 9** | `Cmd + 1` .. `Cmd + 9` | `Ctrl + 1` .. `Ctrl + 9` |
| **Delete Selected Entry** | `Cmd + Backspace` | `Ctrl + Delete` |
| **Open / Close Preferences** | `Cmd + ,` *(or Gear icon)* | `Ctrl + ,` *(or Gear icon)* |
| **Clear Clipboard & History** | Header Trash icon | Header Trash icon |
| **Dismiss Without Pasting** | `Esc` (or click outside) | `Esc` (or click outside) |

> Typing anywhere inside the panel automatically routes keystrokes into the search bar (`Fuzzy`, `Exact`, or `Starts with` modes).

---

## Tabbed Preferences (`Cmd + ,` / `Ctrl + ,`)

- **General:** Toggle **Launch at login**, record a custom global summon shortcut, choose **Search Mode** (`Fuzzy`, `Exact`, `Starts with`), and configure auto-paste / quick-paste numbers.
- **Storage:** Set the SQLite history limit (`50`, `100`, `200`, `500`), inspect stored item count, or clear all history.
- **Appearance:** Show or hide the macOS menu bar icon and bottom sync status footer.
- **Ignore:** Password managers (`ConcealedType`, `TransientType`, 1Password, Windows `ExcludeClipboardContentFromMonitorProcessing`) are always blocked automatically; add custom ignored keywords or bundle IDs here.
- **LAN Sync:** View your local `Peer ID`, generate a 6-digit pairing PIN, connect to a peer by IP/host + PIN, or remove paired devices.

---

## LAN Sync Guide (Zero-Cloud P2P)

Blip discovers peers on your local network via link-local mDNS (`_blip-sync._tcp.local.`), pairs devices using a 6-digit **SPAKE2** PIN exchange to establish trusted **`ed25519-dalek`** identities, and transfers clipboard updates over encrypted **`Noise_XX`** (`snow`) TCP streams.

You can pair from the **Preferences -> LAN Sync** tab (or the bottom footer's **Pair Device** button), or directly from the search bar:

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

### Download Prebuilt Releases (`v0.1.0`+)
1. Download the archive for your platform from the **GitHub Releases** page (and verify against the `.sha256` checksums):
   - **macOS (Apple Silicon):** `Blip-macos-aarch64.dmg` (drag `Blip.app` into `Applications`) or `Blip-macos-aarch64.zip`
   - **Windows (x64):** `blip.exe`
2. **macOS Gatekeeper Quarantine (First Launch):** Because Blip is an independent open-source build without a paid Apple Developer ID certificate, macOS quarantines browser downloads on first launch. Clear quarantine with:
   ```bash
   xattr -dr com.apple.quarantine /Applications/Blip.app
   ```
   *(Or open **System Settings -> Privacy & Security -> Open Anyway**.)*
3. **macOS Accessibility Permissions:** On first launch, Blip checks `AXIsProcessTrustedWithOptions`. If Accessibility access has not been granted yet, Blip alerts you and opens **System Settings -> Privacy & Security -> Accessibility** (or **Device Control and Data Access**). Toggle **Blip** on and relaunch so `Cmd + V` paste simulation works across apps.

### Build from Source
```bash
cargo build --release
```
To create the macOS `.app` bundle locally (`LSUIElement` accessory mode):
```bash
cargo install cargo-bundle --locked
cargo bundle --release
```

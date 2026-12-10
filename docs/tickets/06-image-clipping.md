# Ticket 06: Image Clipping (Capture, Storage, Preview & Paste)

## Goal
Allow Blip to capture, store, preview, and paste image clips (screenshots, copied images) alongside text clips, while preserving the `< 40 MB` physical RAM ceiling and zero new external crates.

## Design (Aligned with Maccy + Blip Constraints)
1. **Storage (`src/db.rs`):**
   - Follow Maccy's single-database approach: add nullable columns to `entries` (`image_blob BLOB`, `image_width INTEGER`, `image_height INTEGER`) via safe `ALTER TABLE` migration.
   - Enforce a **5 MiB** (`5 * 1024 * 1024` bytes) max payload limit per image.
   - Because `image_blob` lives in `entries`, existing FIFO pruning (`history_limit`) and `clear_all()` / `delete_by_hash()` automatically evict image data with zero orphaned files.
   - **Memory Guard:** `HistoryEntry` in `PickerState` stores only metadata (`is_image: bool`, `image_width: u32`, `image_height: u32`, `content_hash`, `copied_at_ms`), **never** the raw `image_blob`. `ClipboardStore::get_image_blob(hash)` loads bytes on demand for visible thumbnails/expanded previews and paste.

2. **Capture (`src/watcher/macos.rs`, `src/watcher/windows.rs`, `src/watcher/mod.rs`):**
   - **macOS (`NSPasteboard`):** If text is absent and `public.png` or `public.tiff` is present (and no concealed/password-manager marker is set), read PNG bytes (converting TIFF via `NSBitmapImageRep` if needed), compute SHA-256 hash, check `SuppressionRegistry` (500 ms TTL), and insert into `ClipboardStore` if `<= 5 MiB`.
   - **Windows (`arboard`):** Fall back to `clipboard.get_image()` when `get_text()` is empty, encode/store raw RGBA or PNG bytes if `<= 5 MiB`.
   - **LAN Sync:** Image clips remain local-only in this phase (`origin = "local"`).

3. **UI & Preview (`src/macos_ui.rs`, `src/shell.rs`):**
   - **Compact Row (`28 pt`):** Render a `20×20` rounded thumbnail (`NSImage` on macOS) + `"Image · {W}×{H} PNG"` label.
   - **Expanded Hover Row (`148 pt`):** Render a larger crisp aspect-fit image preview (`~92 pt` tall) + `"Image · {W}×{H}"` metadata + `"Press Enter to paste"`.

4. **Paste (`src/paste.rs`, `src/macos_ui.rs`):**
   - Hash image bytes into `SuppressionRegistry` (500 ms TTL), hide panel, write PNG/image to OS clipboard (`NSPasteboard` on macOS, `arboard::Clipboard::set_image` on Windows), drain modifiers, and inject `Cmd+V` / `Ctrl+V`.

## Verification Plan
- Unit tests in `src/db.rs` for image insert, 5 MiB size limit rejection, deduplication by hash, and `get_image_blob`.
- `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`.
- Rebuild, ad-hoc sign, relaunch `/Applications/Blip.app`, and verify `phys_footprint < 40 MB`.

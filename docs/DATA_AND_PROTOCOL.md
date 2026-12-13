# Data Storage & LAN Sync Protocol

## Part A — SQLite Storage & ERD (`src/db.rs`)

### Database Location & Connection `PRAGMA`s
- **macOS:** `~/Library/Application Support/blip/blip.db`
- **Windows:** `%LOCALAPPDATA%\blip\blip.db`
- **Linux/Other:** `$XDG_DATA_HOME/blip/blip.db` (or `~/.local/share/blip/blip.db`)

Every SQLite connection initializes:
- `PRAGMA auto_vacuum = INCREMENTAL; VACUUM;` (migrated once if `auto_vacuum != 2`)
- `PRAGMA foreign_keys = ON;`
- `PRAGMA journal_mode = WAL;`
- `PRAGMA synchronous = NORMAL;`
- `PRAGMA busy_timeout = 2000;`
- `PRAGMA cache_size = -512;` (512 KiB page cache cap)
- `PRAGMA mmap_size = 0;` (memory-mapped I/O disabled to bound RSS)

### Schema & Entity-Relationship Diagram

```mermaid
erDiagram
    entries {
        INTEGER id PK
        TEXT content_hash UK
        TEXT content
        INTEGER copied_at_ms
        INTEGER seq
        TEXT origin
        TEXT source_device
    }
    entry_images {
        INTEGER entry_id PK,FK
        BLOB blob
        BLOB thumb
        INTEGER w
        INTEGER h
    }
    identity {
        INTEGER id PK
        BLOB public_key
        BLOB secret_key
    }
    trusted_peers {
        TEXT peer_id PK
        TEXT display_name
        BLOB public_key
        INTEGER paired_at_ms
    }
    config {
        TEXT key PK
        TEXT value
    }
    entries ||--o| entry_images : "ON DELETE CASCADE"
```

- **Indexes & Triggers:** `idx_entries_order ON entries(copied_at_ms DESC, seq DESC, id DESC)`; `trg_entries_limit_200` (legacy trigger dropped/replaced by dynamic retention pruning up to `history_limit`, e.g. `100`–`1000`).
- **Migrations:** `ALTER TABLE entries ADD COLUMN source_device TEXT` runs idempotently on open.

### Classification, Deduplication & Image Caps
- **Classification (`src/classify.rs`):** `classify_content()` detects `Color(Rgba)` (`#RGB`, `#RGBA`, `#RRGGBB`, `#RRGGBBAA`), `Url` (`http://`, `https://`), `Json` (stack-allocated `[u8; 64]` structural check), `Multiline(usize)`, and `Plain`.
- **Deduplication:** `content_hash` (`UNIQUE`) deduplicates identical clips; re-copying bumps `copied_at_ms` and `seq` to the top.
- **Text Priority:** When both non-empty text and image data exist on the clipboard (e.g., copying an image from a browser), text/URL takes priority.
- **Image Caps:** Per-image PNG cap of **5 MiB** (`5 * 1024 * 1024` bytes); total `entry_images` budget of **100 MiB** with FIFO eviction of oldest image entries followed by `PRAGMA incremental_vacuum(64);`. List queries `LEFT JOIN entry_images` selecting only `w`, `h`, and `is_image`—never `blob` or `thumb`.

---

## Part B — Zero-Cloud LAN Sync Wire Protocol (`src/sync/mod.rs`)

### 1. Discovery Layer (Active Pairing Mode Only)
- **Three-State Lifecycle:**
  1. **Dormant / Local Only:** No mDNS or UDP `:4243` beacon tasks run; only `TcpListener::accept().await` is parked.
  2. **Active Pairing Mode (`ActiveDiscovery`):** Starts mDNS (`_blip-sync._tcp.local.` via `mdns-sd`) and UDP `:4243` beacons when `/pair` or Settings → Devices opens, shutting down on pairing success or after a `60s` inactivity timeout.
  3. **Paired & Event-Driven:** Outbound `Noise_XX` clip delivery is triggered on-demand via `tokio::sync::mpsc`, retrying unreachable peers with bounded exponential backoff (`5s` -> `30s` -> `2m`, max `3` attempts).
- **UDP Pinhole Beacons (Port `4243`, while `ActiveDiscovery` is active):**
  - Broadcasts `BEACON|<peer_id>|<display_name>|<tcp_port>` to `255.255.255.255:4243` every `1.5s` (backing off to `~6s` after `20` empty probes with no peers).
  - Receivers reply directly to the sender's `SocketAddr` with `BEACON_ACK|<peer_id>|<display_name>|<tcp_port>` (stateful firewall pinhole reply, never echoed on `BEACON_ACK`).

### 2. Pairing & Transport Handshake

```mermaid
sequenceDiagram
    participant A as Initiator (Device A)
    participant B as Responder (Device B)
    Note over A,B: Discovery via mDNS (_blip-sync._tcp.local.) & UDP :4243
    A->>B: TCP Connect + MODE_PAIR (0x01)
    A<<->>B: SPAKE2 (Ed25519Group, 6-digit PIN, 60s TTL, max 5 attempts)
    A->>B: Ed25519 public_key (pinned in trusted_peers)
    B->>A: Ed25519 public_key (pinned in trusted_peers)
    Note over A,B: Subsequent Clip Sync
    A->>B: TCP Connect + MODE_SYNC (0x02)
    A<<->>B: Noise_XX_25519_ChaChaPoly_BLAKE2s (mutual Ed25519 auth)
    A->>B: Encrypted Clip Frame (chunked <= 32768 B, max <= 1 MiB + 4 KiB)
```

- **Sync Rules:**
  - Only text clips are synced; image clips (`entry_images`) remain local-only.
  - Echo suppression: `SuppressionRegistry` (500 ms TTL) + `origin = 'remote'` / `source_device` prevent sync loops.
  - Offline peers: Unreachable peers time out (`IO_TIMEOUT = 5s`, `STREAM_IDLE_TIMEOUT = 60s`) without blocking local clipboard capture.

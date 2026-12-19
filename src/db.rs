use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use blake2::{Blake2s256, Digest};
use rusqlite::{params, Connection};

pub const MAX_ENTRY_BYTES: usize = 1024 * 1024;
pub const MAX_IMAGE_BYTES: usize = 5 * 1024 * 1024;
pub const MAX_IMAGE_BUDGET_BYTES: usize = 100 * 1024 * 1024;
pub const MAX_HISTORY_ITEMS: usize = 200;
pub type IdentityKeypair = ([u8; 32], [u8; 32]);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SearchMode {
    #[default]
    Fuzzy,
    Exact,
    StartsWith,
}

impl SearchMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Fuzzy => "fuzzy",
            Self::Exact => "exact",
            Self::StartsWith => "starts_with",
        }
    }

    pub fn from_config_str(value: &str) -> Self {
        match value.trim() {
            "exact" => Self::Exact,
            "starts_with" => Self::StartsWith,
            _ => Self::Fuzzy,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppConfig {
    pub launch_at_login: bool,
    pub search_mode: SearchMode,
    pub auto_paste: bool,
    pub paste_automatically: bool,
    pub use_keychain: bool,
    pub show_quick_paste_numbers: bool,
    pub history_limit: usize,
    pub show_menu_bar_icon: bool,
    pub show_sync_footer: bool,
    pub ignored_keywords: Vec<String>,
    pub excluded_apps: Vec<String>,
}

impl Default for AppConfig {
    fn default() -> Self {
        let default_auto_paste = !cfg!(target_os = "macos");
        let default_use_keychain = !cfg!(target_os = "macos");
        Self {
            launch_at_login: true,
            search_mode: SearchMode::Fuzzy,
            auto_paste: default_auto_paste,
            paste_automatically: default_auto_paste,
            use_keychain: default_use_keychain,
            show_quick_paste_numbers: true,
            history_limit: MAX_HISTORY_ITEMS,
            show_menu_bar_icon: true,
            show_sync_footer: true,
            ignored_keywords: Vec::new(),
            excluded_apps: crate::privacy::default_excluded_apps(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryOrigin {
    Local,
    Remote,
}

impl EntryOrigin {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Remote => "remote",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedPeer {
    pub peer_id: String,
    pub display_name: String,
    pub public_key: [u8; 32],
    pub paired_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipboardEntry {
    pub id: i64,
    pub content_hash: String,
    pub content: String,
    pub copied_at_ms: i64,
    pub origin: String,
    pub source_device: Option<String>,
    pub is_image: bool,
    pub image_width: u32,
    pub image_height: u32,
}

/// Truncates a peer device display name to a concise 10-character badge label.
pub fn format_short_device_label(name: &str) -> String {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return "LAN".to_owned();
    }
    trimmed.chars().take(10).collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InsertOutcome {
    Inserted,
    SkippedEmpty,
    SkippedTooLarge,
}

/// Computes the deterministic BLAKE2s-256 hex digest of arbitrary bytes.
pub fn hash_bytes(bytes: &[u8]) -> String {
    let mut hasher = Blake2s256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Computes the deterministic BLAKE2s-256 hex digest of clipboard text.
pub fn hash_content(text: &str) -> String {
    hash_bytes(text.as_bytes())
}

/// Returns current UNIX epoch milliseconds.
pub fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Resolves the platform-native SQLite database path:
/// - macOS: `~/Library/Application Support/blip/blip.db`
/// - Windows: `%LOCALAPPDATA%\blip\blip.db`
pub fn default_db_path() -> Result<PathBuf, String> {
    #[cfg(target_os = "macos")]
    {
        let home = std::env::var_os("HOME")
            .ok_or_else(|| "HOME environment variable is not set".to_owned())?;
        Ok(PathBuf::from(home)
            .join("Library")
            .join("Application Support")
            .join("blip")
            .join("blip.db"))
    }
    #[cfg(target_os = "windows")]
    {
        let local_app_data = std::env::var_os("LOCALAPPDATA")
            .ok_or_else(|| "LOCALAPPDATA environment variable is not set".to_owned())?;
        Ok(PathBuf::from(local_app_data).join("blip").join("blip.db"))
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let data_home = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local").join("share"))
            })
            .ok_or_else(|| "HOME/XDG_DATA_HOME not set".to_owned())?;
        Ok(data_home.join("blip").join("blip.db"))
    }
}

/// Bounded 200-item SQLite clipboard history store.
pub struct ClipboardStore {
    conn: Connection,
}

impl ClipboardStore {
    pub fn open(path: &Path) -> Result<Self, String> {
        let hex_key = crate::storage::keystore::get_or_create_db_key_for_path(path)?;
        Self::open_with_key(path, &hex_key)
    }

    /// Opens a write-focused connection (used by the background clipboard watcher)
    /// with a 512 KB SQLite page cache and ~1 MB WAL autocheckpoint threshold.
    pub fn open_writer(path: &Path) -> Result<Self, String> {
        let store = Self::open(path)?;
        store
            .conn
            .execute_batch(
                "PRAGMA cache_size = -512;
                 PRAGMA wal_autocheckpoint = 256;",
            )
            .map_err(|e| format!("failed to configure writer pragmas: {e}"))?;
        store.shrink_memory();
        Ok(store)
    }

    pub fn open_with_key(path: &Path, hex_key: &str) -> Result<Self, String> {
        if !crate::storage::keystore::is_valid_hex_key(hex_key) {
            return Err("invalid SQLCipher database key format".to_owned());
        }
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("failed to create db directory: {e}"))?;
            }
        }
        if is_plaintext_sqlite(path)? {
            migrate_plaintext_to_sqlcipher(path, hex_key)?;
        }
        let conn = Connection::open(path).map_err(|e| format!("failed to open sqlite db: {e}"))?;
        apply_sqlcipher_pragmas(&conn, hex_key)?;
        Self::init_connection(conn)
    }

    pub fn open_in_memory() -> Result<Self, String> {
        let conn = Connection::open_in_memory()
            .map_err(|e| format!("failed to open in-memory sqlite db: {e}"))?;
        Self::init_connection(conn)
    }

    fn init_connection(conn: Connection) -> Result<Self, String> {
        let auto_vacuum: i64 = conn
            .query_row("PRAGMA auto_vacuum;", [], |r| r.get(0))
            .unwrap_or(0);
        if auto_vacuum != 2 {
            conn.execute_batch("PRAGMA auto_vacuum = INCREMENTAL; VACUUM;")
                .map_err(|e| format!("failed to enable incremental auto_vacuum: {e}"))?;
        }

        conn.execute_batch(
            "
            PRAGMA foreign_keys = ON;
            PRAGMA journal_mode = WAL;
            PRAGMA synchronous = NORMAL;
            PRAGMA busy_timeout = 2000;
            PRAGMA cache_size = -2000;
            PRAGMA mmap_size = 0;

            CREATE TABLE IF NOT EXISTS entries (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                content_hash TEXT NOT NULL UNIQUE,
                content TEXT NOT NULL,
                copied_at_ms INTEGER NOT NULL,
                seq INTEGER NOT NULL DEFAULT 0,
                origin TEXT NOT NULL DEFAULT 'local',
                source_device TEXT
            );

            CREATE INDEX IF NOT EXISTS idx_entries_order
                ON entries(copied_at_ms DESC, seq DESC, id DESC);

            DROP TRIGGER IF EXISTS trg_entries_limit_200;
            CREATE TRIGGER trg_entries_limit_200
            AFTER INSERT ON entries
            BEGIN
                DELETE FROM entries
                WHERE id NOT IN (
                    SELECT id FROM entries
                    ORDER BY copied_at_ms DESC, seq DESC, id DESC
                    LIMIT COALESCE(
                        (SELECT CAST(value AS INTEGER) FROM config WHERE key = 'history_limit'),
                        200
                    )
                );
            END;

            CREATE TABLE IF NOT EXISTS identity (
                id INTEGER PRIMARY KEY CHECK (id = 1),
                public_key BLOB NOT NULL,
                secret_key BLOB NOT NULL
            );

            CREATE TABLE IF NOT EXISTS trusted_peers (
                peer_id TEXT PRIMARY KEY,
                display_name TEXT NOT NULL,
                public_key BLOB NOT NULL,
                paired_at_ms INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS config (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS entry_images (
                entry_id INTEGER PRIMARY KEY REFERENCES entries(id) ON DELETE CASCADE,
                blob BLOB NOT NULL,
                thumb BLOB NOT NULL,
                w INTEGER NOT NULL,
                h INTEGER NOT NULL
            );
            ",
        )
        .map_err(|e| format!("failed to initialize sqlite schema: {e}"))?;

        if let Err(err) = conn.execute("ALTER TABLE entries ADD COLUMN source_device TEXT", []) {
            let msg = err.to_string();
            if !msg.contains("duplicate column name") {
                return Err(format!("failed to migrate entries.source_device: {msg}"));
            }
        }

        Ok(Self { conn })
    }

    pub fn insert_entry(
        &self,
        content: &str,
        copied_at_ms: i64,
        origin: EntryOrigin,
    ) -> Result<InsertOutcome, String> {
        self.insert_entry_from(content, copied_at_ms, origin, None)
    }

    pub fn insert_entry_from(
        &self,
        content: &str,
        copied_at_ms: i64,
        origin: EntryOrigin,
        source_device: Option<&str>,
    ) -> Result<InsertOutcome, String> {
        if content.is_empty() {
            return Ok(InsertOutcome::SkippedEmpty);
        }
        if content.len() > MAX_ENTRY_BYTES {
            return Ok(InsertOutcome::SkippedTooLarge);
        }

        let hash = hash_content(content);
        let next_seq: i64 = self
            .conn
            .query_row("SELECT COALESCE(MAX(seq), 0) + 1 FROM entries", [], |r| {
                r.get(0)
            })
            .map_err(|e| format!("failed to compute next seq: {e}"))?;

        let device_label = source_device.map(format_short_device_label);

        self.conn
            .execute(
                "INSERT INTO entries (content_hash, content, copied_at_ms, seq, origin, source_device)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(content_hash) DO UPDATE SET
                     copied_at_ms = excluded.copied_at_ms,
                     seq = excluded.seq,
                     origin = excluded.origin,
                     source_device = excluded.source_device",
                params![hash, content, copied_at_ms, next_seq, origin.as_str(), device_label],
            )
            .map_err(|e| format!("failed to insert clipboard entry: {e}"))?;

        crate::picker::bump_history_revision();
        Ok(InsertOutcome::Inserted)
    }

    pub fn list_recent(&self, limit: usize) -> Result<Vec<ClipboardEntry>, String> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT e.id, e.content_hash, e.content, e.copied_at_ms, e.origin, e.source_device,
                        ei.entry_id IS NOT NULL AS is_image, COALESCE(ei.w, 0), COALESCE(ei.h, 0)
                 FROM entries e
                 LEFT JOIN entry_images ei ON ei.entry_id = e.id
                 ORDER BY e.copied_at_ms DESC, e.seq DESC, e.id DESC
                 LIMIT ?1",
            )
            .map_err(|e| format!("failed to prepare list_recent: {e}"))?;

        let rows = stmt
            .query_map(params![limit as i64], |r| {
                let w: i64 = r.get(7)?;
                let h: i64 = r.get(8)?;
                Ok(ClipboardEntry {
                    id: r.get(0)?,
                    content_hash: r.get(1)?,
                    content: r.get(2)?,
                    copied_at_ms: r.get(3)?,
                    origin: r.get(4)?,
                    source_device: r.get(5)?,
                    is_image: r.get(6)?,
                    image_width: w.max(0) as u32,
                    image_height: h.max(0) as u32,
                })
            })
            .map_err(|e| format!("failed to query list_recent: {e}"))?;

        let mut items = Vec::new();
        for row in rows {
            items.push(row.map_err(|e| format!("failed to decode entry: {e}"))?);
        }
        Ok(items)
    }

    pub fn top_hash(&self) -> Result<Option<String>, String> {
        use rusqlite::OptionalExtension as _;
        self.conn
            .query_row(
                "SELECT content_hash FROM entries
                 ORDER BY copied_at_ms DESC, seq DESC, id DESC
                 LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| format!("failed to query top_hash: {e}"))
    }

    pub fn has_hash(&self, content_hash: &str) -> Result<bool, String> {
        let count: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM entries WHERE content_hash = ?1",
                params![content_hash],
                |r| r.get(0),
            )
            .map_err(|e| format!("failed to check hash: {e}"))?;
        Ok(count > 0)
    }

    pub fn insert_image_entry(
        &self,
        content_hash: &str,
        png_blob: &[u8],
        thumb_blob: &[u8],
        width: u32,
        height: u32,
        copied_at_ms: i64,
    ) -> Result<InsertOutcome, String> {
        if png_blob.is_empty() || thumb_blob.is_empty() {
            return Ok(InsertOutcome::SkippedEmpty);
        }
        if png_blob.len() > MAX_IMAGE_BYTES {
            return Ok(InsertOutcome::SkippedTooLarge);
        }

        let seq: i64 = self
            .conn
            .query_row("SELECT COALESCE(MAX(seq), 0) + 1 FROM entries", [], |r| {
                r.get(0)
            })
            .map_err(|e| format!("failed to compute next seq: {e}"))?;

        self.conn
            .execute(
                "INSERT INTO entries (content_hash, content, copied_at_ms, seq, origin, source_device)
                 VALUES (?1, '[Image]', ?2, ?3, 'local', NULL)
                 ON CONFLICT(content_hash) DO UPDATE SET
                     copied_at_ms = excluded.copied_at_ms,
                     seq = excluded.seq",
                params![content_hash, copied_at_ms, seq],
            )
            .map_err(|e| format!("failed to upsert image entry: {e}"))?;

        let entry_id: i64 = self
            .conn
            .query_row(
                "SELECT id FROM entries WHERE content_hash = ?1",
                params![content_hash],
                |r| r.get(0),
            )
            .map_err(|e| format!("failed to fetch image entry id: {e}"))?;

        self.conn
            .execute(
                "INSERT INTO entry_images (entry_id, blob, thumb, w, h)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(entry_id) DO UPDATE SET
                     blob = excluded.blob,
                     thumb = excluded.thumb,
                     w = excluded.w,
                     h = excluded.h",
                params![entry_id, png_blob, thumb_blob, width as i64, height as i64],
            )
            .map_err(|e| format!("failed to upsert entry_images: {e}"))?;

        self.enforce_image_budget(entry_id)?;
        crate::picker::bump_history_revision();
        Ok(InsertOutcome::Inserted)
    }

    fn enforce_image_budget(&self, keep_entry_id: i64) -> Result<(), String> {
        let mut evicted = false;
        loop {
            let total: i64 = self
                .conn
                .query_row(
                    "SELECT COALESCE(SUM(LENGTH(blob)), 0) FROM entry_images",
                    [],
                    |r| r.get(0),
                )
                .map_err(|e| format!("failed to sum image budget: {e}"))?;
            if (total as usize) <= MAX_IMAGE_BUDGET_BYTES {
                break;
            }
            use rusqlite::OptionalExtension as _;
            let oldest: Option<i64> = self
                .conn
                .query_row(
                    "SELECT e.id
                     FROM entries e
                     INNER JOIN entry_images ei ON ei.entry_id = e.id
                     WHERE e.id != ?1
                     ORDER BY e.copied_at_ms ASC, e.seq ASC, e.id ASC
                     LIMIT 1",
                    params![keep_entry_id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| format!("failed to find oldest image: {e}"))?;
            let Some(victim_id) = oldest else {
                break;
            };
            self.conn
                .execute("DELETE FROM entries WHERE id = ?1", params![victim_id])
                .map_err(|e| format!("failed to evict oldest image: {e}"))?;
            evicted = true;
        }
        if evicted {
            let _ = self.conn.execute_batch("PRAGMA incremental_vacuum(64);");
        }
        Ok(())
    }

    pub fn get_image_thumb(&self, entry_id: i64) -> Result<Option<Vec<u8>>, String> {
        use rusqlite::OptionalExtension as _;
        self.conn
            .query_row(
                "SELECT thumb FROM entry_images WHERE entry_id = ?1",
                params![entry_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| format!("failed to load image thumb: {e}"))
    }

    pub fn get_image_blob(&self, entry_id: i64) -> Result<Option<Vec<u8>>, String> {
        use rusqlite::OptionalExtension as _;
        self.conn
            .query_row(
                "SELECT blob FROM entry_images WHERE entry_id = ?1",
                params![entry_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| format!("failed to load image blob: {e}"))
    }

    pub fn count(&self) -> Result<usize, String> {
        let n: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM entries", [], |r| r.get(0))
            .map_err(|e| format!("count failed: {e}"))?;
        Ok(n as usize)
    }

    pub fn delete_by_id(&self, id: i64) -> Result<bool, String> {
        let rows = self
            .conn
            .execute("DELETE FROM entries WHERE id = ?1", params![id])
            .map_err(|e| format!("delete failed: {e}"))?;
        if rows > 0 {
            crate::picker::bump_history_revision();
        }
        Ok(rows > 0)
    }

    /// Removes all clipboard history items while leaving identity, trusted peers, and config intact.
    pub fn clear_all(&self) -> Result<(), String> {
        self.conn
            .execute("DELETE FROM entries", [])
            .map_err(|e| format!("clear_all failed: {e}"))?;
        let _ = self.conn.execute_batch("PRAGMA incremental_vacuum(64);");
        crate::picker::bump_history_revision();
        Ok(())
    }

    pub fn get_config(&self, key: &str) -> Result<Option<String>, String> {
        use rusqlite::OptionalExtension as _;
        self.conn
            .query_row(
                "SELECT value FROM config WHERE key = ?1",
                params![key],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| format!("failed to read config '{key}': {e}"))
    }

    pub fn set_config(&self, key: &str, value: &str) -> Result<(), String> {
        self.conn
            .execute(
                "INSERT INTO config (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![key, value],
            )
            .map_err(|e| format!("failed to write config '{key}': {e}"))?;
        Ok(())
    }

    /// Prunes history to keep at most `max_items` newest entries.
    pub fn prune_history(&self, max_items: usize) -> Result<(), String> {
        self.conn
            .execute(
                "DELETE FROM entries
                 WHERE id NOT IN (
                     SELECT id FROM entries
                     ORDER BY copied_at_ms DESC, seq DESC, id DESC
                     LIMIT ?1
                 )",
                params![max_items as i64],
            )
            .map_err(|e| format!("prune_history failed: {e}"))?;
        Ok(())
    }

    pub fn load_app_config(&self) -> AppConfig {
        let mut cfg = AppConfig::default();
        if let Ok(Some(v)) = self.get_config("launch_at_login") {
            cfg.launch_at_login = v != "false";
        }
        if let Ok(Some(v)) = self.get_config("search_mode") {
            cfg.search_mode = SearchMode::from_config_str(&v);
        }
        if let Ok(Some(v)) = self.get_config("auto_paste") {
            let enabled = v != "false";
            cfg.auto_paste = enabled;
            cfg.paste_automatically = enabled;
        } else if let Ok(Some(v)) = self.get_config("paste_automatically") {
            let enabled = v != "false";
            cfg.auto_paste = enabled;
            cfg.paste_automatically = enabled;
        }
        if let Ok(Some(v)) = self.get_config("use_keychain") {
            cfg.use_keychain = v == "true";
        }
        if let Ok(Some(v)) = self.get_config("show_quick_paste_numbers") {
            cfg.show_quick_paste_numbers = v != "false";
        }
        if let Ok(Some(v)) = self.get_config("history_limit") {
            if let Ok(limit) = v.trim().parse::<usize>() {
                if matches!(limit, 50 | 100 | 200 | 500) {
                    cfg.history_limit = limit;
                }
            }
        }
        if let Ok(Some(v)) = self.get_config("show_menu_bar_icon") {
            cfg.show_menu_bar_icon = v != "false";
        }
        if let Ok(Some(v)) = self.get_config("show_sync_footer") {
            cfg.show_sync_footer = v != "false";
        }
        if let Ok(Some(v)) = self.get_config("ignored_keywords") {
            cfg.ignored_keywords = v
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(ToOwned::to_owned)
                .collect();
        }
        if let Ok(Some(v)) = self.get_config("excluded_apps") {
            cfg.excluded_apps = v
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(ToOwned::to_owned)
                .collect();
        }
        cfg
    }

    pub fn save_bool_config(&self, key: &str, value: bool) -> Result<(), String> {
        self.set_config(key, if value { "true" } else { "false" })
    }

    pub fn save_search_mode(&self, mode: SearchMode) -> Result<(), String> {
        self.set_config("search_mode", mode.as_str())
    }

    pub fn save_history_limit(&self, limit: usize) -> Result<(), String> {
        self.set_config("history_limit", &limit.to_string())?;
        self.prune_history(limit)
    }

    pub fn save_ignored_keywords(&self, keywords: &[String]) -> Result<(), String> {
        let joined = keywords
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        self.set_config("ignored_keywords", &joined)
    }

    pub fn save_excluded_apps(&self, apps: &[String]) -> Result<(), String> {
        let joined = apps
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        self.set_config("excluded_apps", &joined)
    }

    pub fn save_identity(
        &self,
        public_key: &[u8; 32],
        secret_key: &[u8; 32],
    ) -> Result<(), String> {
        self.conn
            .execute(
                "INSERT INTO identity (id, public_key, secret_key) VALUES (1, ?1, ?2)
                 ON CONFLICT(id) DO UPDATE SET public_key = excluded.public_key, secret_key = excluded.secret_key",
                params![public_key.as_slice(), secret_key.as_slice()],
            )
            .map_err(|e| format!("failed to save identity: {e}"))?;
        Ok(())
    }

    pub fn load_identity(&self) -> Result<Option<IdentityKeypair>, String> {
        use rusqlite::OptionalExtension as _;
        self.conn
            .query_row(
                "SELECT public_key, secret_key FROM identity WHERE id = 1",
                [],
                |r| {
                    let pk: Vec<u8> = r.get(0)?;
                    let sk: Vec<u8> = r.get(1)?;
                    Ok((pk, sk))
                },
            )
            .optional()
            .map_err(|e| format!("failed to load identity: {e}"))?
            .map(|(pk, sk)| {
                let pk_arr: [u8; 32] = pk
                    .try_into()
                    .map_err(|_| "corrupt identity public_key length".to_owned())?;
                let sk_arr: [u8; 32] = sk
                    .try_into()
                    .map_err(|_| "corrupt identity secret_key length".to_owned())?;
                Ok((pk_arr, sk_arr))
            })
            .transpose()
    }

    pub fn upsert_trusted_peer(
        &self,
        peer_id: &str,
        display_name: &str,
        public_key: &[u8; 32],
        paired_at_ms: i64,
    ) -> Result<(), String> {
        self.conn
            .execute(
                "INSERT INTO trusted_peers (peer_id, display_name, public_key, paired_at_ms)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(peer_id) DO UPDATE SET
                     display_name = excluded.display_name,
                     public_key = excluded.public_key,
                     paired_at_ms = excluded.paired_at_ms",
                params![peer_id, display_name, public_key.as_slice(), paired_at_ms],
            )
            .map_err(|e| format!("failed to upsert trusted peer: {e}"))?;
        Ok(())
    }

    pub fn remove_trusted_peer(&self, peer_id: &str) -> Result<bool, String> {
        let rows = self
            .conn
            .execute(
                "DELETE FROM trusted_peers WHERE peer_id = ?1",
                params![peer_id],
            )
            .map_err(|e| format!("failed to remove trusted peer: {e}"))?;
        if rows > 0 {
            crate::picker::bump_history_revision();
        }
        Ok(rows > 0)
    }

    pub fn get_trusted_peer_name(&self, peer_id: &str) -> Result<Option<String>, String> {
        use rusqlite::OptionalExtension as _;
        self.conn
            .query_row(
                "SELECT display_name FROM trusted_peers WHERE peer_id = ?1",
                params![peer_id],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .map_err(|e| format!("failed to query trusted peer name: {e}"))
    }

    pub fn get_trusted_peer_key(&self, peer_id: &str) -> Result<Option<[u8; 32]>, String> {
        use rusqlite::OptionalExtension as _;
        self.conn
            .query_row(
                "SELECT public_key FROM trusted_peers WHERE peer_id = ?1",
                params![peer_id],
                |r| r.get::<_, Vec<u8>>(0),
            )
            .optional()
            .map_err(|e| format!("failed to query trusted peer: {e}"))?
            .map(|pk| {
                pk.try_into()
                    .map_err(|_| "corrupt peer public_key length".to_owned())
            })
            .transpose()
    }

    pub fn list_trusted_peers(&self) -> Result<Vec<TrustedPeer>, String> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT peer_id, display_name, public_key, paired_at_ms
                 FROM trusted_peers
                 ORDER BY paired_at_ms DESC",
            )
            .map_err(|e| format!("failed to prepare list_trusted_peers: {e}"))?;
        let rows = stmt
            .query_map([], |r| {
                let pk_vec: Vec<u8> = r.get(2)?;
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    pk_vec,
                    r.get::<_, i64>(3)?,
                ))
            })
            .map_err(|e| format!("failed to query trusted peers: {e}"))?;
        let mut peers = Vec::new();
        for row in rows {
            let (peer_id, display_name, pk_vec, paired_at_ms) =
                row.map_err(|e| format!("failed to decode trusted peer: {e}"))?;
            let public_key: [u8; 32] = pk_vec
                .try_into()
                .map_err(|_| "corrupt trusted peer public_key length".to_owned())?;
            peers.push(TrustedPeer {
                peer_id,
                display_name,
                public_key,
                paired_at_ms,
            });
        }
        Ok(peers)
    }

    pub fn pragma_journal_mode(&self) -> Result<String, String> {
        self.conn
            .query_row("PRAGMA journal_mode", [], |r| r.get(0))
            .map_err(|e| format!("pragma journal_mode failed: {e}"))
    }

    pub fn pragma_busy_timeout(&self) -> Result<i64, String> {
        self.conn
            .query_row("PRAGMA busy_timeout", [], |r| r.get(0))
            .map_err(|e| format!("pragma busy_timeout failed: {e}"))
    }

    /// Releases unused SQLite/SQLCipher page-cache memory back to the allocator.
    pub fn shrink_memory(&self) {
        let _ = self.conn.execute_batch("PRAGMA shrink_memory;");
    }

    /// Runs a non-blocking truncating WAL checkpoint and shrinks SQLite page-cache memory.
    /// Temporarily sets `busy_timeout` to 0 so a transient lock never stalls the UI thread.
    pub fn checkpoint_wal_passive(&self) {
        let _ = self.conn.busy_timeout(std::time::Duration::from_millis(0));
        let _ = self.conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
        let _ = self
            .conn
            .busy_timeout(std::time::Duration::from_millis(2000));
        self.shrink_memory();
    }
}

const SQLITE_PLAINTEXT_HEADER: &[u8; 16] = b"SQLite format 3\0";

fn apply_sqlcipher_pragmas(conn: &Connection, hex_key: &str) -> Result<(), String> {
    if !crate::storage::keystore::is_valid_hex_key(hex_key) {
        return Err("invalid SQLCipher database key format".to_owned());
    }
    let pragmas = format!(
        "PRAGMA key = \"x'{hex_key}'\";
         PRAGMA cipher_memory_security = ON;
         PRAGMA journal_mode = WAL;
         PRAGMA cache_size = -2000;"
    );
    conn.execute_batch(&pragmas)
        .map_err(|e| format!("failed to apply SQLCipher pragmas: {e}"))
}

fn is_plaintext_sqlite(path: &Path) -> Result<bool, String> {
    use std::io::Read as _;

    let Ok(meta) = std::fs::metadata(path) else {
        return Ok(false);
    };
    if meta.len() < SQLITE_PLAINTEXT_HEADER.len() as u64 {
        return Ok(false);
    }
    let mut file =
        std::fs::File::open(path).map_err(|e| format!("failed to inspect db header: {e}"))?;
    let mut header = [0u8; 16];
    file.read_exact(&mut header)
        .map_err(|e| format!("failed to read db header: {e}"))?;
    Ok(&header == SQLITE_PLAINTEXT_HEADER)
}

fn path_with_appended_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

fn remove_wal_sidecars(path: &Path) {
    let _ = std::fs::remove_file(path_with_appended_suffix(path, "-wal"));
    let _ = std::fs::remove_file(path_with_appended_suffix(path, "-shm"));
}

fn migrate_plaintext_to_sqlcipher(path: &Path, hex_key: &str) -> Result<(), String> {
    let tmp_path = path_with_appended_suffix(path, ".enc.tmp");
    let bak_path = path_with_appended_suffix(path, ".plaintext.bak");
    let _ = std::fs::remove_file(&tmp_path);
    remove_wal_sidecars(&tmp_path);

    {
        let plain_conn = Connection::open(path)
            .map_err(|e| format!("failed to open plaintext db for migration: {e}"))?;
        let tmp_str = tmp_path
            .to_str()
            .ok_or_else(|| "temporary encrypted db path is not valid UTF-8".to_owned())?;
        let attach_sql = format!("ATTACH DATABASE ?1 AS encrypted KEY \"x'{hex_key}'\";");
        plain_conn
            .execute(&attach_sql, params![tmp_str])
            .map_err(|e| format!("failed to attach temporary encrypted db: {e}"))?;
        plain_conn
            .execute_batch("SELECT sqlcipher_export('encrypted'); DETACH DATABASE encrypted;")
            .map_err(|e| {
                let _ = std::fs::remove_file(&tmp_path);
                format!("failed to export plaintext db to SQLCipher: {e}")
            })?;
    }

    {
        let verify_conn = Connection::open(&tmp_path)
            .map_err(|e| format!("failed to open migrated db for verification: {e}"))?;
        apply_sqlcipher_pragmas(&verify_conn, hex_key)?;
        let integrity: String = verify_conn
            .query_row("PRAGMA integrity_check;", [], |r| r.get(0))
            .map_err(|e| format!("migrated db integrity_check failed: {e}"))?;
        if integrity != "ok" {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(format!("migrated db failed integrity check: {integrity}"));
        }
    }

    std::fs::copy(path, &bak_path)
        .map_err(|e| format!("failed to create plaintext backup before swap: {e}"))?;
    remove_wal_sidecars(path);
    remove_wal_sidecars(&tmp_path);
    std::fs::rename(&tmp_path, path)
        .map_err(|e| format!("failed to swap encrypted db into place: {e}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_db_path_resolves_native_blip_db_location() {
        let path = default_db_path().expect("default_db_path succeeds");
        assert_eq!(path.file_name().and_then(|n| n.to_str()), Some("blip.db"));
        assert_eq!(
            path.parent()
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str()),
            Some("blip")
        );
    }

    #[test]
    fn store_enforces_wal_busy_timeout_and_200_item_trigger_limit() {
        let dir = std::env::temp_dir().join(format!("blip_db_test_{}", std::process::id()));
        let db_file = dir.join("nested").join("blip.db");
        let _ = std::fs::remove_dir_all(&dir);

        let store = ClipboardStore::open(&db_file).expect("open creates parent dirs and schema");
        assert_eq!(store.pragma_journal_mode().unwrap().to_lowercase(), "wal");
        assert_eq!(store.pragma_busy_timeout().unwrap(), 2000);

        for i in 0..250 {
            let outcome = store
                .insert_entry(&format!("item-{i:03}"), 1_000 + i, EntryOrigin::Local)
                .unwrap();
            assert_eq!(outcome, InsertOutcome::Inserted);
        }

        assert_eq!(store.count().unwrap(), MAX_HISTORY_ITEMS);
        let recent = store.list_recent(MAX_HISTORY_ITEMS).unwrap();
        assert_eq!(recent.len(), 200);
        assert_eq!(recent.first().unwrap().content, "item-249");
        assert_eq!(recent.last().unwrap().content, "item-050");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn store_deduplicates_by_hash_and_bumps_recopied_item_to_top_even_in_same_ms() {
        let store = ClipboardStore::open_in_memory().unwrap();
        store
            .insert_entry("alpha", 5_000, EntryOrigin::Local)
            .unwrap();
        store
            .insert_entry("beta", 5_000, EntryOrigin::Local)
            .unwrap();
        // Re-copy "alpha" in the exact same millisecond (5_000); must bump above "beta".
        store
            .insert_entry("alpha", 5_000, EntryOrigin::Local)
            .unwrap();

        let recent = store.list_recent(10).unwrap();
        assert_eq!(recent.len(), 2);
        assert_eq!(recent[0].content, "alpha");
        assert_eq!(recent[1].content, "beta");
        assert_eq!(store.top_hash().unwrap(), Some(hash_content("alpha")));
    }

    #[test]
    fn store_rejects_empty_and_over_1mib_payloads() {
        let store = ClipboardStore::open_in_memory().unwrap();
        assert_eq!(
            store.insert_entry("", 100, EntryOrigin::Local).unwrap(),
            InsertOutcome::SkippedEmpty
        );
        let oversized = "x".repeat(MAX_ENTRY_BYTES + 1);
        assert_eq!(
            store
                .insert_entry(&oversized, 100, EntryOrigin::Local)
                .unwrap(),
            InsertOutcome::SkippedTooLarge
        );
        let exact = "y".repeat(MAX_ENTRY_BYTES);
        assert_eq!(
            store.insert_entry(&exact, 100, EntryOrigin::Local).unwrap(),
            InsertOutcome::Inserted
        );
        assert_eq!(store.count().unwrap(), 1);
    }

    #[test]
    fn store_persists_identity_and_trusted_peer_keys() {
        let store = ClipboardStore::open_in_memory().unwrap();
        assert!(store.load_identity().unwrap().is_none());

        let pub_key = [7u8; 32];
        let sec_key = [9u8; 32];
        store.save_identity(&pub_key, &sec_key).unwrap();
        assert_eq!(store.load_identity().unwrap(), Some((pub_key, sec_key)));

        let peer_key = [3u8; 32];
        store
            .upsert_trusted_peer("peer-1", "MacBook", &peer_key, 1234)
            .unwrap();
        assert_eq!(
            store.get_trusted_peer_key("peer-1").unwrap(),
            Some(peer_key)
        );
        assert_eq!(store.get_trusted_peer_key("missing").unwrap(), None);
    }

    #[test]
    fn store_config_and_clear_all_work_as_expected() {
        let store = ClipboardStore::open_in_memory().unwrap();
        assert_eq!(store.get_config("global_hotkey").unwrap(), None);
        store
            .set_config("global_hotkey", "Meta+Shift+KeyV")
            .unwrap();
        assert_eq!(
            store.get_config("global_hotkey").unwrap().as_deref(),
            Some("Meta+Shift+KeyV")
        );
        store
            .set_config("global_hotkey", "Alt+Control+KeyV")
            .unwrap();
        assert_eq!(
            store.get_config("global_hotkey").unwrap().as_deref(),
            Some("Alt+Control+KeyV")
        );

        store.insert_entry("alpha", 1, EntryOrigin::Local).unwrap();
        store.insert_entry("beta", 2, EntryOrigin::Local).unwrap();
        assert_eq!(store.count().unwrap(), 2);

        store.clear_all().unwrap();
        assert_eq!(store.count().unwrap(), 0);
        // Config survives history clearing.
        assert_eq!(
            store.get_config("global_hotkey").unwrap().as_deref(),
            Some("Alt+Control+KeyV")
        );
    }

    #[test]
    fn store_app_config_dynamic_history_limit_and_remove_peer() {
        let store = ClipboardStore::open_in_memory().unwrap();
        let defaults = store.load_app_config();
        assert_eq!(defaults, AppConfig::default());

        for i in 0..70 {
            store
                .insert_entry(&format!("item-{i}"), i, EntryOrigin::Local)
                .unwrap();
        }
        assert_eq!(store.count().unwrap(), 70);
        store.save_history_limit(50).unwrap();
        assert_eq!(store.count().unwrap(), 50);

        store.save_search_mode(SearchMode::StartsWith).unwrap();
        store
            .save_bool_config("paste_automatically", false)
            .unwrap();
        store
            .save_ignored_keywords(&["secret-token".to_owned(), "com.1password".to_owned()])
            .unwrap();
        store
            .save_excluded_apps(&["1Password".to_owned(), "CustomVault".to_owned()])
            .unwrap();
        let loaded = store.load_app_config();
        assert_eq!(
            loaded.excluded_apps,
            vec!["1Password".to_owned(), "CustomVault".to_owned()]
        );
        store.save_excluded_apps(&[]).unwrap();
        assert!(store.load_app_config().excluded_apps.is_empty());
        assert_eq!(loaded.history_limit, 50);
        assert_eq!(loaded.search_mode, SearchMode::StartsWith);
        assert!(!loaded.paste_automatically);
        assert_eq!(
            loaded.ignored_keywords,
            vec!["secret-token".to_owned(), "com.1password".to_owned()]
        );

        let peer_key = [5u8; 32];
        store
            .upsert_trusted_peer("peer-x", "Studio", &peer_key, 100)
            .unwrap();
        assert!(store.remove_trusted_peer("peer-x").unwrap());
        assert_eq!(store.get_trusted_peer_key("peer-x").unwrap(), None);
    }

    #[test]
    fn store_migrates_legacy_entries_table_with_source_device() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "
            CREATE TABLE entries (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                content_hash TEXT NOT NULL UNIQUE,
                content TEXT NOT NULL,
                copied_at_ms INTEGER NOT NULL,
                seq INTEGER NOT NULL DEFAULT 0,
                origin TEXT NOT NULL DEFAULT 'local'
            );
            INSERT INTO entries (content_hash, content, copied_at_ms, seq, origin)
                VALUES ('h1', 'legacy-local', 100, 1, 'local');
            ",
        )
        .unwrap();

        let store = ClipboardStore::init_connection(conn).unwrap();
        store
            .insert_entry_from(
                "remote-clip",
                200,
                EntryOrigin::Remote,
                Some("WorkMacBookPro"),
            )
            .unwrap();
        let items = store.list_recent(10).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].content, "remote-clip");
        assert_eq!(items[0].source_device.as_deref(), Some("WorkMacBoo"));
        assert_eq!(items[1].content, "legacy-local");
        assert_eq!(items[1].source_device, None);
    }

    #[test]
    fn image_entries_enforce_5mib_cap_cascade_delete_and_100mib_budget() {
        let store = ClipboardStore::open_in_memory().unwrap();
        let fk: i64 = store
            .conn
            .query_row("PRAGMA foreign_keys;", [], |r| r.get(0))
            .unwrap();
        assert_eq!(fk, 1);

        let too_large = vec![0x89u8; MAX_IMAGE_BYTES + 1];
        assert_eq!(
            store
                .insert_image_entry("big", &too_large, b"thumb", 100, 100, 1000)
                .unwrap(),
            InsertOutcome::SkippedTooLarge
        );

        let blob = vec![1u8; 256];
        let thumb = vec![2u8; 32];
        assert_eq!(
            store
                .insert_image_entry("img1", &blob, &thumb, 1920, 1080, 1001)
                .unwrap(),
            InsertOutcome::Inserted
        );

        let items = store.list_recent(10).unwrap();
        assert_eq!(items.len(), 1);
        assert!(items[0].is_image);
        assert_eq!((items[0].image_width, items[0].image_height), (1920, 1080));
        assert_eq!(
            store.get_image_thumb(items[0].id).unwrap().as_deref(),
            Some(thumb.as_slice())
        );
        assert_eq!(
            store.get_image_blob(items[0].id).unwrap().as_deref(),
            Some(blob.as_slice())
        );

        // Cascade delete: deleting from entries removes entry_images row.
        store.clear_all().unwrap();
        let img_count: i64 = store
            .conn
            .query_row("SELECT COUNT(*) FROM entry_images", [], |r| r.get(0))
            .unwrap();
        assert_eq!(img_count, 0);

        // 100 MiB total budget FIFO eviction (insert 21 * 5 MiB = 105 MiB -> oldest evicted).
        let five_mib = vec![7u8; MAX_IMAGE_BYTES];
        for i in 0..21 {
            let hash = format!("img-{i}");
            assert_eq!(
                store
                    .insert_image_entry(&hash, &five_mib, b"t", 10, 10, 2000 + i as i64)
                    .unwrap(),
                InsertOutcome::Inserted
            );
        }
        let total_bytes: i64 = store
            .conn
            .query_row(
                "SELECT COALESCE(SUM(LENGTH(blob)), 0) FROM entry_images",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!((total_bytes as usize) <= MAX_IMAGE_BUDGET_BYTES);
        assert!(!store.has_hash("img-0").unwrap());
        assert!(store.has_hash("img-20").unwrap());
    }

    #[test]
    fn sqlcipher_migrates_plaintext_db_and_rejects_wrong_key() {
        let dir = std::env::temp_dir().join(format!("blip_sqlcipher_test_{}", std::process::id()));
        let db_file = dir.join("blip.db");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // Create a legacy plaintext SQLite database with existing data.
        {
            let plain_conn = Connection::open(&db_file).unwrap();
            let plain_store = ClipboardStore::init_connection(plain_conn).unwrap();
            plain_store
                .insert_entry("legacy-plaintext-clip", 42_000, EntryOrigin::Local)
                .unwrap();
            plain_store.set_config("device_name", "LegacyMac").unwrap();
        }
        assert!(is_plaintext_sqlite(&db_file).unwrap());

        // Opening with a key migrates the plaintext DB to SQLCipher and preserves data + backup.
        let key = crate::storage::keystore::generate_hex_key();
        {
            let enc_store = ClipboardStore::open_with_key(&db_file, &key).unwrap();
            assert!(!is_plaintext_sqlite(&db_file).unwrap());
            assert!(path_with_appended_suffix(&db_file, ".plaintext.bak").exists());
            let entries = enc_store.list_recent(10).unwrap();
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].content, "legacy-plaintext-clip");
            assert_eq!(
                enc_store.get_config("device_name").unwrap().as_deref(),
                Some("LegacyMac")
            );
            let cache_size: i64 = enc_store
                .conn
                .query_row("PRAGMA cache_size;", [], |r| r.get(0))
                .unwrap();
            assert_eq!(cache_size, -2000);
        }

        // Re-opening with the wrong key must fail; re-opening with the right key succeeds.
        let wrong_key = crate::storage::keystore::generate_hex_key();
        assert!(ClipboardStore::open_with_key(&db_file, &wrong_key).is_err());

        let reopened = ClipboardStore::open_with_key(&db_file, &key).unwrap();
        assert_eq!(reopened.count().unwrap(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn app_config_defaults_zero_prompt_on_macos() {
        let cfg = AppConfig::default();
        #[cfg(target_os = "macos")]
        {
            assert!(!cfg.auto_paste);
            assert!(!cfg.paste_automatically);
            assert!(!cfg.use_keychain);
        }
        #[cfg(not(target_os = "macos"))]
        {
            assert!(cfg.auto_paste);
            assert!(cfg.paste_automatically);
            assert!(cfg.use_keychain);
        }
    }
}

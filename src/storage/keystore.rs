use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use rand_core::{OsRng, RngCore};

pub const KEYRING_SERVICE: &str = "dev.blip.db_key";
pub const KEYRING_USER: &str = "local_history";
pub const LOCAL_KEY_FILENAME: &str = ".db.key";
const KEY_HEX_LEN: usize = 64;
const SQLITE_PLAINTEXT_HEADER: &[u8; 16] = b"SQLite format 3\0";

static CACHED_DB_KEY: OnceLock<String> = OnceLock::new();

/// Validates that a SQLCipher raw key string is a 64-character hexadecimal string.
pub fn is_valid_hex_key(key: &str) -> bool {
    key.len() == KEY_HEX_LEN && key.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Generates a random 32-byte key encoded as 64 lowercase hexadecimal characters.
pub fn generate_hex_key() -> String {
    let mut bytes = [0u8; 32];
    OsRng.fill_bytes(&mut bytes);
    let mut out = String::with_capacity(KEY_HEX_LEN);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Returns the path to the local key file (`<db_dir>/.db.key`).
pub fn local_key_path(db_dir: &Path) -> PathBuf {
    db_dir.join(LOCAL_KEY_FILENAME)
}

/// Reads and validates the 64-char hex key from `<db_dir>/.db.key`.
pub fn read_local_key_file(db_dir: &Path) -> Result<String, String> {
    let path = local_key_path(db_dir);
    let raw = fs::read_to_string(&path)
        .map_err(|e| format!("failed to read local db key file {}: {e}", path.display()))?;
    let trimmed = raw.trim().to_owned();
    if !is_valid_hex_key(&trimmed) {
        return Err(format!(
            "local db key file {} has invalid key format",
            path.display()
        ));
    }
    Ok(trimmed)
}

/// Writes a validated 64-char hex key to `<db_dir>/.db.key` with strict `0600` permissions on Unix.
pub fn write_local_key_file(db_dir: &Path, hex_key: &str) -> Result<PathBuf, String> {
    if !is_valid_hex_key(hex_key) {
        return Err("invalid SQLCipher database key format".to_owned());
    }
    if !db_dir.as_os_str().is_empty() {
        fs::create_dir_all(db_dir)
            .map_err(|e| format!("failed to create key directory {}: {e}", db_dir.display()))?;
    }
    let path = local_key_path(db_dir);

    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&path)
            .map_err(|e| format!("failed to create local db key file {}: {e}", path.display()))?;
        file.write_all(hex_key.as_bytes())
            .map_err(|e| format!("failed to write local db key file {}: {e}", path.display()))?;
        file.sync_all()
            .map_err(|e| format!("failed to sync local db key file {}: {e}", path.display()))?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("failed to set 0600 permissions on {}: {e}", path.display()))?;
    }

    #[cfg(not(unix))]
    {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)
            .map_err(|e| format!("failed to create local db key file {}: {e}", path.display()))?;
        file.write_all(hex_key.as_bytes())
            .map_err(|e| format!("failed to write local db key file {}: {e}", path.display()))?;
        file.sync_all()
            .map_err(|e| format!("failed to sync local db key file {}: {e}", path.display()))?;
    }

    Ok(path)
}

/// Returns `true` if `db_path` already exists on disk with a non-plaintext (encrypted) header.
pub fn is_existing_encrypted_db(db_path: &Path) -> bool {
    use std::io::Read as _;
    let Ok(meta) = fs::metadata(db_path) else {
        return false;
    };
    if meta.len() < SQLITE_PLAINTEXT_HEADER.len() as u64 {
        return false;
    }
    let Ok(mut file) = fs::File::open(db_path) else {
        return false;
    };
    let mut header = [0u8; 16];
    if file.read_exact(&mut header).is_err() {
        return false;
    }
    &header != SQLITE_PLAINTEXT_HEADER
}

#[cfg(not(test))]
fn read_keychain_key() -> Result<Option<String>, String> {
    let entry = keyring::Entry::new(KEYRING_SERVICE, KEYRING_USER)
        .map_err(|e| format!("failed to open OS keychain entry: {e}"))?;
    match entry.get_password() {
        Ok(existing) => {
            let trimmed = existing.trim().to_owned();
            if !is_valid_hex_key(&trimmed) {
                return Err(
                    "OS keychain entry for dev.blip.db_key has invalid key format".to_owned(),
                );
            }
            Ok(Some(trimmed))
        }
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(e) => Err(format!("failed to read db key from OS keychain: {e}")),
    }
}

#[cfg(not(test))]
fn write_keychain_key(hex_key: &str) -> Result<(), String> {
    let entry = keyring::Entry::new(KEYRING_SERVICE, KEYRING_USER)
        .map_err(|e| format!("failed to open OS keychain entry: {e}"))?;
    entry
        .set_password(hex_key)
        .map_err(|e| format!("failed to store db key in OS keychain: {e}"))?;
    let verified = entry
        .get_password()
        .map_err(|e| format!("failed to verify db key in OS keychain: {e}"))?;
    if verified.trim() != hex_key {
        return Err("OS keychain read-back verification mismatch".to_owned());
    }
    Ok(())
}

/// Retrieves or creates the local SQLCipher database key for `db_path`.
///
/// On macOS, defaults to `<db_dir>/.db.key` (`0600`) without touching macOS Keychain.
/// If `.db.key` does not exist and `db_path` already exists as an encrypted database,
/// falls back to reading the existing Keychain entry for backward compatibility and
/// Keychain opt-in installs.
pub fn get_or_create_db_key_for_path(db_path: &Path) -> Result<String, String> {
    if let Some(cached) = CACHED_DB_KEY.get() {
        return Ok(cached.clone());
    }

    #[cfg(test)]
    let key = {
        let _ = db_path;
        generate_hex_key()
    };

    #[cfg(all(not(test), target_os = "macos"))]
    let key = {
        let db_dir = db_path.parent().unwrap_or_else(|| Path::new("."));
        let key_file = local_key_path(db_dir);
        if key_file.exists() {
            read_local_key_file(db_dir)?
        } else if is_existing_encrypted_db(db_path) {
            match read_keychain_key()? {
                Some(existing) => existing,
                None => {
                    return Err(
                        "encrypted blip.db exists but neither .db.key nor Keychain key was found"
                            .to_owned(),
                    );
                }
            }
        } else {
            let generated = generate_hex_key();
            write_local_key_file(db_dir, &generated)?;
            generated
        }
    };

    #[cfg(all(not(test), not(target_os = "macos")))]
    let key = {
        let _ = db_path;
        match read_keychain_key()? {
            Some(existing) => existing,
            None => {
                let generated = generate_hex_key();
                write_keychain_key(&generated)?;
                generated
            }
        }
    };

    let _ = CACHED_DB_KEY.set(key.clone());
    Ok(CACHED_DB_KEY.get().cloned().unwrap_or(key))
}

/// Retrieves the local SQLCipher database key from the OS keychain, or generates and stores
/// a new 256-bit key if none exists yet.
pub fn get_or_create_db_key() -> Result<String, String> {
    if let Some(cached) = CACHED_DB_KEY.get() {
        return Ok(cached.clone());
    }

    #[cfg(test)]
    let key = generate_hex_key();

    #[cfg(not(test))]
    let key = match read_keychain_key()? {
        Some(existing) => existing,
        None => {
            let generated = generate_hex_key();
            write_keychain_key(&generated)?;
            generated
        }
    };

    let _ = CACHED_DB_KEY.set(key.clone());
    Ok(CACHED_DB_KEY.get().cloned().unwrap_or(key))
}

/// Moves the existing 64-char hex key from `<db_dir>/.db.key` into macOS Keychain
/// without re-encrypting `blip.db`. Deletes `.db.key` only after Keychain write +
/// read-back verification succeeds.
pub fn migrate_key_to_keychain(db_dir: &Path) -> Result<(), String> {
    let hex_key = if let Some(cached) = CACHED_DB_KEY.get() {
        cached.clone()
    } else {
        read_local_key_file(db_dir)?
    };
    if !is_valid_hex_key(&hex_key) {
        return Err("invalid SQLCipher database key format".to_owned());
    }

    #[cfg(not(test))]
    write_keychain_key(&hex_key)?;

    let key_file = local_key_path(db_dir);
    if key_file.exists() {
        fs::remove_file(&key_file).map_err(|e| {
            format!(
                "key migrated to Keychain, but failed to remove {}: {e}",
                key_file.display()
            )
        })?;
    }
    Ok(())
}

/// Moves the existing 64-char hex key from macOS Keychain to `<db_dir>/.db.key` (`0600`)
/// without re-encrypting `blip.db`. Removes the Keychain entry only after local file
/// write + read-back verification succeeds.
pub fn migrate_key_to_local_file(db_dir: &Path) -> Result<(), String> {
    let hex_key = if let Some(cached) = CACHED_DB_KEY.get() {
        cached.clone()
    } else {
        #[cfg(not(test))]
        {
            read_keychain_key()?
                .ok_or_else(|| "no database key found in OS keychain to migrate".to_owned())?
        }
        #[cfg(test)]
        {
            return Err("no cached key available in test mode".to_owned());
        }
    };

    write_local_key_file(db_dir, &hex_key)?;
    let verified = read_local_key_file(db_dir)?;
    if verified != hex_key {
        return Err("local key file read-back verification mismatch".to_owned());
    }

    #[cfg(not(test))]
    {
        if let Ok(entry) = keyring::Entry::new(KEYRING_SERVICE, KEYRING_USER) {
            let _ = entry.delete_credential();
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_key_is_valid_64_char_hex_and_unique() {
        let k1 = generate_hex_key();
        let k2 = generate_hex_key();
        assert!(is_valid_hex_key(&k1));
        assert!(is_valid_hex_key(&k2));
        assert_ne!(k1, k2);
        assert!(!is_valid_hex_key("too-short"));
        assert!(!is_valid_hex_key(&"z".repeat(64)));
    }

    #[test]
    fn local_key_file_creates_with_0600_permissions_and_reads_back() {
        let dir = std::env::temp_dir().join(format!(
            "blip-keystore-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let key = generate_hex_key();
        let path = write_local_key_file(&dir, &key).expect("write local key file");
        assert_eq!(path, local_key_path(&dir));

        let read_back = read_local_key_file(&dir).expect("read local key file");
        assert_eq!(read_back, key);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "local key file must have 0600 permissions");
        }

        let _ = fs::remove_dir_all(&dir);
    }
}

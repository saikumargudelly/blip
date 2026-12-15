use std::sync::OnceLock;

use rand_core::{OsRng, RngCore};

pub const KEYRING_SERVICE: &str = "dev.blip.db_key";
pub const KEYRING_USER: &str = "local_history";
const KEY_HEX_LEN: usize = 64;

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

/// Retrieves the local SQLCipher database key from the OS keychain, or generates and stores
/// a new 256-bit key if none exists yet.
pub fn get_or_create_db_key() -> Result<String, String> {
    if let Some(cached) = CACHED_DB_KEY.get() {
        return Ok(cached.clone());
    }

    #[cfg(test)]
    let key = generate_hex_key();

    #[cfg(not(test))]
    let key = {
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
                trimmed
            }
            Err(keyring::Error::NoEntry) => {
                let generated = generate_hex_key();
                entry
                    .set_password(&generated)
                    .map_err(|e| format!("failed to store db key in OS keychain: {e}"))?;
                generated
            }
            Err(e) => {
                return Err(format!("failed to read db key from OS keychain: {e}"));
            }
        }
    };

    let _ = CACHED_DB_KEY.set(key.clone());
    Ok(CACHED_DB_KEY.get().cloned().unwrap_or(key))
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
}

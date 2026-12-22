//! Persisted local settings: notification app filter and remote-lock policy.
//!
//! Kept in `settings.json` with `0600` permissions. The optional lock PIN is
//! never persisted or kept in memory in plaintext: only a salted PBKDF2-HMAC-
//! SHA256 hash is stored and verification compares the derived value in
//! constant time. Writes are atomic; callers only mutate through methods so
//! disk and memory never diverge on save failure.

use std::num::NonZeroU32;
use std::path::{Path, PathBuf};

use ring::pbkdf2;
use serde::{Deserialize, Serialize};
use zeroize::Zeroize;

use crate::actions::validate_lock_pin;
use crate::error::{Error, Result};
use crate::notification::validate_app;
use crate::util::{b64_decode, b64_encode, random_bytes, read_json_if_exists, write_atomic};

/// PBKDF2-HMAC-SHA256 work factor for new PIN hashes.
const PBKDF2_ITERATIONS: u32 = 100_000;
/// Upper bound accepted from an on-disk hash record to avoid pathological
/// verification cost if the settings file is corrupted or tampered with.
const MAX_STORED_ITERATIONS: u32 = 2_000_000;
const PIN_SALT_LEN: usize = 16;
const PIN_HASH_LEN: usize = 32;

/// Salted PBKDF2 hash record as stored in `settings.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct LockPinHash {
    iterations: u32,
    salt: String,
    hash: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct SettingsFile {
    version: u32,
    #[serde(default)]
    blocked_notification_apps: Vec<String>,
    /// Legacy plaintext PIN field, read only for migration and never written.
    #[serde(default, rename = "lock_pin", skip_serializing_if = "Option::is_none")]
    legacy_lock_pin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    lock_pin_hash: Option<LockPinHash>,
    #[serde(default)]
    lock_requires_confirmation: bool,
}

/// In-memory settings backed by a JSON file.
pub struct SettingsStore {
    path: PathBuf,
    settings: SettingsFile,
}

impl SettingsStore {
    pub fn load(path: &Path) -> Result<Self> {
        let mut settings = read_json_if_exists(path)?.unwrap_or_else(|| SettingsFile {
            version: 1,
            ..SettingsFile::default()
        });
        // Migrate plaintext PINs from older versions: hash valid ones and
        // rewrite the file without the plaintext field. Invalid legacy values
        // cannot satisfy the current policy and are cleared.
        let mut migrated = false;
        if let Some(mut legacy_pin) = settings.legacy_lock_pin.take() {
            if validate_lock_pin(&legacy_pin).is_ok() {
                settings.lock_pin_hash = Some(hash_lock_pin(&legacy_pin));
            }
            legacy_pin.zeroize();
            migrated = true;
        }
        if migrated {
            let json = serde_json::to_vec_pretty(&settings)
                .map_err(|e| Error::Internal(format!("serialize settings: {e}")))?;
            write_atomic(path, &json, 0o600)?;
        }
        Ok(Self {
            path: path.to_path_buf(),
            settings,
        })
    }

    pub fn blocked_notification_apps(&self) -> &[String] {
        &self.settings.blocked_notification_apps
    }

    pub fn is_notification_app_blocked(&self, app: &str) -> bool {
        self.settings
            .blocked_notification_apps
            .iter()
            .any(|blocked| blocked == app)
    }

    /// Add or remove an app from the sender-side notification block list.
    /// Returns true when the list actually changed.
    pub fn set_notification_app_blocked(&mut self, app: &str, blocked: bool) -> Result<bool> {
        validate_app(app)?;
        let present = self.is_notification_app_blocked(app);
        if present == blocked {
            return Ok(false);
        }
        let mut next = self.settings.clone();
        if blocked {
            next.blocked_notification_apps.push(app.to_string());
            next.blocked_notification_apps.sort();
        } else {
            next.blocked_notification_apps.retain(|item| item != app);
        }
        self.commit(next)?;
        Ok(true)
    }

    pub fn has_lock_pin(&self) -> bool {
        self.settings.lock_pin_hash.is_some()
    }

    /// Validate and hash a new PIN (or clear it). Returns true when the stored
    /// hash changed.
    pub fn set_lock_pin(&mut self, pin: Option<&str>) -> Result<bool> {
        let next_hash = match pin {
            Some(pin) => {
                validate_lock_pin(pin)?;
                Some(hash_lock_pin(pin))
            }
            None => None,
        };
        if self.settings.lock_pin_hash == next_hash {
            return Ok(false);
        }
        let mut next = self.settings.clone();
        next.lock_pin_hash = next_hash;
        self.commit(next)?;
        Ok(true)
    }

    /// Verify a candidate PIN against the stored salted hash in constant time.
    pub fn verify_lock_pin(&self, pin: &str) -> bool {
        let Some(record) = &self.settings.lock_pin_hash else {
            return false;
        };
        if validate_lock_pin(pin).is_err() {
            return false;
        }
        verify_lock_pin_hash(record, pin)
    }

    pub fn lock_requires_confirmation(&self) -> bool {
        self.settings.lock_requires_confirmation
    }

    pub fn set_lock_requires_confirmation(&mut self, enabled: bool) -> Result<()> {
        if self.settings.lock_requires_confirmation == enabled {
            return Ok(());
        }
        let mut next = self.settings.clone();
        next.lock_requires_confirmation = enabled;
        self.commit(next)
    }

    /// Persist `next` first and only then swap it into memory, so a failed
    /// write never leaves memory diverged from disk.
    fn commit(&mut self, next: SettingsFile) -> Result<()> {
        let json = serde_json::to_vec_pretty(&next)
            .map_err(|e| Error::Internal(format!("serialize settings: {e}")))?;
        write_atomic(&self.path, &json, 0o600)?;
        self.settings = next;
        Ok(())
    }
}

fn hash_lock_pin(pin: &str) -> LockPinHash {
    let salt = random_bytes(PIN_SALT_LEN);
    let mut derived = vec![0u8; PIN_HASH_LEN];
    let iterations = NonZeroU32::new(PBKDF2_ITERATIONS).expect("nonzero iterations");
    pbkdf2::derive(
        pbkdf2::PBKDF2_HMAC_SHA256,
        iterations,
        &salt,
        pin.as_bytes(),
        &mut derived,
    );
    LockPinHash {
        iterations: PBKDF2_ITERATIONS,
        salt: b64_encode(&salt),
        hash: b64_encode(&derived),
    }
}

fn verify_lock_pin_hash(record: &LockPinHash, pin: &str) -> bool {
    if record.iterations == 0 || record.iterations > MAX_STORED_ITERATIONS {
        return false;
    }
    let Some(iterations) = NonZeroU32::new(record.iterations) else {
        return false;
    };
    let Ok(salt) = b64_decode(&record.salt) else {
        return false;
    };
    let Ok(expected) = b64_decode(&record.hash) else {
        return false;
    };
    if salt.len() != PIN_SALT_LEN || expected.len() != PIN_HASH_LEN {
        return false;
    }
    pbkdf2::verify(
        pbkdf2::PBKDF2_HMAC_SHA256,
        iterations,
        &salt,
        pin.as_bytes(),
        &expected,
    )
    .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::random_device_id;

    #[test]
    fn persists_filter_and_lock_policy() {
        let dir = std::env::temp_dir().join(format!("mghub-settings-{}", random_device_id()));
        let path = dir.join("settings.json");
        let mut store = SettingsStore::load(&path).unwrap();
        assert!(store.set_notification_app_blocked("com.example.chat", true).unwrap());
        assert!(!store.set_notification_app_blocked("com.example.chat", true).unwrap());
        assert!(store.set_lock_pin(Some("4821")).unwrap());
        store.set_lock_requires_confirmation(true).unwrap();

        let reloaded = SettingsStore::load(&path).unwrap();
        assert!(reloaded.is_notification_app_blocked("com.example.chat"));
        assert!(reloaded.has_lock_pin());
        assert!(reloaded.verify_lock_pin("4821"));
        assert!(!reloaded.verify_lock_pin("4822"));
        assert!(reloaded.lock_requires_confirmation());

        let raw = std::fs::read_to_string(&path).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert!(parsed.get("lock_pin").is_none());
        assert!(parsed.get("lock_pin_hash").is_some());
        assert!(!raw.contains("\"4821\""));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn migrates_legacy_plaintext_pin_to_hash() {
        let dir = std::env::temp_dir().join(format!("mghub-settings-{}", random_device_id()));
        let path = dir.join("settings.json");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            &path,
            r#"{"version":1,"blocked_notification_apps":[],"lock_pin":"4821","lock_requires_confirmation":false}"#,
        )
        .unwrap();
        let store = SettingsStore::load(&path).unwrap();
        assert!(store.has_lock_pin());
        assert!(store.verify_lock_pin("4821"));
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(!raw.contains("\"lock_pin\""));
        assert!(!raw.contains("\"4821\""));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn failed_save_does_not_mutate_memory() {
        let dir = std::env::temp_dir().join(format!("mghub-settings-{}", random_device_id()));
        let path = dir.join("settings.json");
        let mut store = SettingsStore::load(&path).unwrap();
        // Make the destination impossible to rename over (a directory).
        std::fs::create_dir_all(&path).unwrap();

        assert!(store.set_notification_app_blocked("com.example.chat", true).is_err());
        assert!(!store.is_notification_app_blocked("com.example.chat"));
        assert!(store.set_lock_pin(Some("4821")).is_err());
        assert!(!store.has_lock_pin());
        assert!(store.set_lock_requires_confirmation(true).is_err());
        assert!(!store.lock_requires_confirmation());

        std::fs::remove_dir_all(&dir).unwrap();
    }
}

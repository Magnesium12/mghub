//! Persisted local settings: notification app filter and remote-lock policy.
//!
//! Kept in `settings.json` with `0600` permissions because it can store the
//! optional lock PIN. Writes are atomic; callers only mutate through methods
//! so disk and memory never diverge on save failure.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::notification::validate_app;
use crate::util::{read_json_if_exists, write_atomic};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct SettingsFile {
    version: u32,
    #[serde(default)]
    blocked_notification_apps: Vec<String>,
    #[serde(default)]
    lock_pin: Option<String>,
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
        let settings = read_json_if_exists(path)?.unwrap_or_else(|| SettingsFile {
            version: 1,
            ..SettingsFile::default()
        });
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

    pub fn lock_pin(&self) -> Option<&str> {
        self.settings.lock_pin.as_deref()
    }

    pub fn set_lock_pin(&mut self, pin: Option<&str>) -> Result<()> {
        let next_pin = pin.map(str::to_string);
        if self.settings.lock_pin == next_pin {
            return Ok(());
        }
        let mut next = self.settings.clone();
        next.lock_pin = next_pin;
        self.commit(next)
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
        store.set_lock_pin(Some("4821")).unwrap();
        store.set_lock_requires_confirmation(true).unwrap();

        let reloaded = SettingsStore::load(&path).unwrap();
        assert!(reloaded.is_notification_app_blocked("com.example.chat"));
        assert_eq!(reloaded.lock_pin(), Some("4821"));
        assert!(reloaded.lock_requires_confirmation());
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
        assert_eq!(store.lock_pin(), None);
        assert!(store.set_lock_requires_confirmation(true).is_err());
        assert!(!store.lock_requires_confirmation());

        std::fs::remove_dir_all(&dir).unwrap();
    }
}

//! Trust store: devices the user has paired with, plus their per-feature permissions.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::util::{now_unix, read_json_if_exists, write_atomic};

// Feature permission bits. Capabilities a peer may use on this device are
// decided per feature; the defaults enable the everyday features and leave
// remote lock and clipboard sync opt-in.
pub const PERM_FILES: u32 = 1 << 0;
pub const PERM_CLIPBOARD: u32 = 1 << 1;
pub const PERM_NOTIFY: u32 = 1 << 2;
pub const PERM_LOCK: u32 = 1 << 3;
pub const PERM_AUDIO: u32 = 1 << 4;
pub const PERM_FIND: u32 = 1 << 5;
pub const PERM_URL: u32 = 1 << 6;
pub const PERM_STATUS: u32 = 1 << 7;
/// Permission for a peer to send screen/video frames to this device.
pub const PERM_SCREEN: u32 = 1 << 8;

pub const PERM_ALL: u32 = PERM_FILES
    | PERM_CLIPBOARD
    | PERM_NOTIFY
    | PERM_LOCK
    | PERM_AUDIO
    | PERM_FIND
    | PERM_URL
    | PERM_STATUS
    | PERM_SCREEN;

/// Permissions granted to a newly paired device.
// Clipboard is opt-in per peer because clipboard contents are sensitive; the
// user enables it from the device row after pairing.
pub const PERM_DEFAULT: u32 = PERM_ALL & !(PERM_LOCK | PERM_CLIPBOARD);

/// A paired device.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct TrustedDevice {
    pub id: String,
    pub name: String,
    /// Pinned public key of the peer.
    pub pin: String,
    pub permissions: u32,
    pub paired_at: u64,
}

#[derive(Serialize, Deserialize, Default)]
struct TrustFile {
    version: u32,
    devices: Vec<TrustedDevice>,
}

/// JSON-backed list of paired devices. Small enough to keep entirely in memory.
pub struct TrustStore {
    path: PathBuf,
    devices: Vec<TrustedDevice>,
}

impl TrustStore {
    /// Load the trust store from `path` (an empty store if the file does not exist yet).
    pub fn load(path: &Path) -> Result<Self> {
        let file: TrustFile = read_json_if_exists(path)?.unwrap_or(TrustFile {
            version: 1,
            devices: Vec::new(),
        });
        Ok(Self {
            path: path.to_path_buf(),
            devices: file.devices,
        })
    }

    pub fn list(&self) -> &[TrustedDevice] {
        &self.devices
    }

    pub fn get_by_id(&self, id: &str) -> Option<&TrustedDevice> {
        self.devices.iter().find(|d| d.id == id)
    }

    pub fn get_by_pin(&self, pin: &str) -> Option<&TrustedDevice> {
        self.devices.iter().find(|d| d.pin == pin)
    }

    /// Add or replace a device. A device id or pin can only be trusted once;
    /// re-pairing replaces the previous record.
    pub fn insert(&mut self, device: TrustedDevice) -> Result<()> {
        self.devices
            .retain(|d| d.id != device.id && d.pin != device.pin);
        self.devices.push(device);
        self.devices.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
        self.save()
    }

    /// Grant or revoke one feature permission for a paired device. Returns
    /// whether the bit changed so the caller can decide to republish state.
    pub fn set_permission(&mut self, id: &str, permission: u32, enabled: bool) -> Result<bool> {
        let Some(device) = self.devices.iter_mut().find(|d| d.id == id) else {
            return Err(Error::InvalidInput("device is not paired".into()));
        };
        let before = device.permissions;
        if enabled {
            device.permissions |= permission;
        } else {
            device.permissions &= !permission;
        }
        if device.permissions == before {
            return Ok(false);
        }
        self.save()?;
        Ok(true)
    }

    /// Remove a device by id. Returns true if it was present.
    pub fn remove(&mut self, id: &str) -> Result<bool> {
        let before = self.devices.len();
        self.devices.retain(|d| d.id != id);
        let removed = self.devices.len() != before;
        if removed {
            self.save()?;
        }
        Ok(removed)
    }

    fn save(&self) -> Result<()> {
        let file = TrustFile {
            version: 1,
            devices: self.devices.clone(),
        };
        let json = serde_json::to_vec_pretty(&file)
            .map_err(|e| Error::Internal(format!("serialize trust store: {e}")))?;
        write_atomic(&self.path, &json, 0o600)
    }
}

impl TrustedDevice {
    pub fn new(id: String, name: String, pin: String) -> Self {
        Self {
            id,
            name,
            pin,
            permissions: PERM_DEFAULT,
            paired_at: now_unix(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::random_device_id;

    #[test]
    fn clipboard_permission_defaults_off_and_toggles() {
        let dir = std::env::temp_dir().join(format!("mghub-trust-{}", random_device_id()));
        let path = dir.join("trust.json");
        let mut store = TrustStore::load(&path).unwrap();
        store
            .insert(TrustedDevice::new("peer1".into(), "Phone".into(), "pin1".into()))
            .unwrap();
        let device = store.get_by_id("peer1").unwrap();
        assert_eq!(device.permissions & PERM_CLIPBOARD, 0);
        assert!(store.set_permission("peer1", PERM_CLIPBOARD, true).unwrap());
        assert!(!store.set_permission("peer1", PERM_CLIPBOARD, true).unwrap());
        assert_ne!(
            TrustStore::load(&path)
                .unwrap()
                .get_by_id("peer1")
                .unwrap()
                .permissions
                & PERM_CLIPBOARD,
            0
        );
        assert!(store.set_permission("missing", PERM_CLIPBOARD, true).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn persists_and_forgets_devices() {
        let dir = std::env::temp_dir().join(format!("mghub-trust-{}", random_device_id()));
        let path = dir.join("trust.json");

        let mut store = TrustStore::load(&path).unwrap();
        assert!(store.list().is_empty());
        store
            .insert(TrustedDevice::new("peer1".into(), "Phone".into(), "pin1".into()))
            .unwrap();

        let mut reloaded = TrustStore::load(&path).unwrap();
        assert_eq!(reloaded.list().len(), 1);
        assert_eq!(reloaded.get_by_pin("pin1").unwrap().id, "peer1");
        assert!(reloaded.remove("peer1").unwrap());
        assert!(TrustStore::load(&path).unwrap().list().is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

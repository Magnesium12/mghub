//! Trust store: devices the user has paired with, plus their per-feature permissions.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::discovery as discovery_cfg;
use crate::error::{Error, Result};
use crate::util::{
    now_unix, read_json_if_exists, validate_device_id, validate_device_name, write_atomic,
};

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
    /// Addresses this device previously authenticated from, used to gate
    /// automatic discovery-triggered redials.
    #[serde(default)]
    pub known_addrs: Vec<String>,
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

    /// Add a device after validating its id and name.
    ///
    /// Existing ids and pins are never silently replaced: a different key
    /// claiming a trusted device id (or reusing its pin under another id) is
    /// rejected. Users must explicitly forget a device before pairing it again.
    pub fn insert(&mut self, device: TrustedDevice) -> Result<()> {
        validate_device_id(&device.id)?;
        validate_device_name(&device.name)?;
        if let Some(existing) = self.devices.iter().find(|d| d.id == device.id) {
            if existing.pin != device.pin {
                return Err(Error::InvalidInput(
                    "a different device with this id is already paired".into(),
                ));
            }
        }
        if self
            .devices
            .iter()
            .any(|d| d.pin == device.pin && d.id != device.id)
        {
            return Err(Error::InvalidInput(
                "this device key is already paired under another id".into(),
            ));
        }
        self.devices.retain(|d| d.id != device.id);
        self.devices.push(device);
        self.devices.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
        self.save()
    }

    /// Whether `addr` is an address this device previously connected from.
    pub fn is_known_address(&self, id: &str, addr: SocketAddr) -> bool {
        self.get_by_id(id).is_some_and(|device| {
            device
                .known_addrs
                .iter()
                .any(|known| known.parse::<SocketAddr>().ok() == Some(addr))
        })
    }

    /// Remember an authenticated address for a paired device (bounded, most
    /// recent last), persisting it for automatic reconnection. Returns whether
    /// the stored address list changed.
    pub fn remember_address(&mut self, id: &str, addr: SocketAddr) -> Result<bool> {
        let Some(device) = self.devices.iter_mut().find(|d| d.id == id) else {
            return Ok(false);
        };
        if device
            .known_addrs
            .iter()
            .any(|known| known.parse::<SocketAddr>().ok() == Some(addr))
        {
            return Ok(false);
        }
        device.known_addrs.push(addr.to_string());
        if device.known_addrs.len() > discovery_cfg::MAX_KNOWN_ADDRS_PER_PEER {
            let excess = device.known_addrs.len() - discovery_cfg::MAX_KNOWN_ADDRS_PER_PEER;
            device.known_addrs.drain(..excess);
        }
        self.save()?;
        Ok(true)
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
            known_addrs: Vec::new(),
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
    fn rejects_invalid_or_replacement_devices() {
        let dir = std::env::temp_dir().join(format!("mghub-trust-{}", random_device_id()));
        let path = dir.join("trust.json");
        let mut store = TrustStore::load(&path).unwrap();
        store
            .insert(TrustedDevice::new("peer1".into(), "Phone".into(), "pin1".into()))
            .unwrap();
        // Same id with a different key must not silently replace the record.
        assert!(store
            .insert(TrustedDevice::new("peer1".into(), "Attacker".into(), "pin2".into()))
            .is_err());
        assert_eq!(store.get_by_id("peer1").unwrap().pin, "pin1");
        // Same key under another id must not replace the record either.
        assert!(store
            .insert(TrustedDevice::new("peer2".into(), "Phone".into(), "pin1".into()))
            .is_err());
        // Invalid ids and names are rejected before persistence.
        assert!(store
            .insert(TrustedDevice::new("bad id".into(), "Phone".into(), "pin3".into()))
            .is_err());
        assert!(store
            .insert(TrustedDevice::new("peer3".into(), "bad\nname".into(), "pin3".into()))
            .is_err());
        assert_eq!(store.list().len(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn remembers_bounded_known_addresses() {
        let dir = std::env::temp_dir().join(format!("mghub-trust-{}", random_device_id()));
        let path = dir.join("trust.json");
        let mut store = TrustStore::load(&path).unwrap();
        store
            .insert(TrustedDevice::new("peer1".into(), "Phone".into(), "pin1".into()))
            .unwrap();
        let first: SocketAddr = "192.168.1.2:45870".parse().unwrap();
        assert!(!store.is_known_address("peer1", first));
        assert!(store.remember_address("peer1", first).unwrap());
        assert!(!store.remember_address("peer1", first).unwrap());
        assert!(store.is_known_address("peer1", first));
        assert!(!store.is_known_address("peer1", "192.168.1.3:45870".parse().unwrap()));
        for n in 0..10u16 {
            let addr = format!("192.168.1.{}:45870", n + 10).parse().unwrap();
            store.remember_address("peer1", addr).unwrap();
        }
        let reloaded = TrustStore::load(&path).unwrap();
        assert_eq!(
            reloaded.get_by_id("peer1").unwrap().known_addrs.len(),
            discovery_cfg::MAX_KNOWN_ADDRS_PER_PEER
        );
        // The oldest entries were evicted; the latest one is still known.
        assert!(!reloaded.is_known_address("peer1", first));
        assert!(reloaded.is_known_address("peer1", "192.168.1.19:45870".parse().unwrap()));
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

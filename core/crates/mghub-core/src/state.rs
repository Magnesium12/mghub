//! UI-facing state snapshot. UIs (and the FFI layer) only read this; the
//! engine publishes a fresh snapshot on every relevant change.

use serde::{Deserialize, Serialize};

/// A device shown in the UI — either a paired device or a nearby unpaired one.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeviceView {
    pub id: String,
    pub name: String,
    pub pin: String,
    /// True while an authenticated control connection to the device is open.
    pub online: bool,
    pub address: Option<String>,
    pub port: u16,
    /// True for devices in the trust store, false for discovered strangers.
    pub paired: bool,
    pub permissions: u32,
}

/// The active pairing interaction, if any.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PairingUi {
    /// We are the host: show the QR code / paste string and wait.
    Offer { payload: String, expires_in: u32 },
    /// We are the host: a device asked to pair; compare the code and decide.
    Incoming { peer_id: String, peer_name: String, code: String },
    /// We are joining: the host answered; confirm the code if `can_confirm`.
    Joining { peer_id: String, peer_name: String, code: String, can_confirm: bool },
}

/// Complete UI state of the node.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct NodeState {
    pub self_id: String,
    pub self_name: String,
    pub self_pin: String,
    pub listen_port: u16,
    /// Paired devices, whether online or not.
    pub devices: Vec<DeviceView>,
    /// Discovered devices that are not paired yet.
    pub nearby: Vec<DeviceView>,
    pub pairing: Option<PairingUi>,
    /// Transient user-facing message (pairing failures etc.).
    pub notice: Option<String>,
}

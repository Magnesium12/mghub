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

/// Direction of a file transfer relative to this device.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TransferDirection {
    /// This device offers and sends the file.
    Send,
    /// A peer offered the file and this device receives it.
    Receive,
}

/// Lifecycle of a file transfer as shown in the UI.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TransferStatus {
    /// Offer sent/received; waiting for the receiver to accept or decline.
    Pending,
    /// Accepted; waiting for or streaming file data.
    Active,
    /// All bytes arrived and the SHA-256 checksum matched.
    Completed,
    /// The transfer failed (I/O, protocol, checksum, disconnect).
    Failed,
    /// The user or peer cancelled/declined the transfer.
    Cancelled,
}

/// A file transfer shown in the UI.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct TransferView {
    pub id: String,
    pub peer_id: String,
    pub peer_name: String,
    pub file_name: String,
    pub file_size: u64,
    pub bytes_transferred: u64,
    pub direction: TransferDirection,
    pub status: TransferStatus,
    /// Human-readable failure reason, when `status` is `Failed` or cancelled
    /// by a peer with a reason.
    pub error: Option<String>,
    /// Source path on the sender or final destination on the receiver.
    pub path: Option<String>,
    /// Verified SHA-256 hex digest once the transfer completed.
    pub sha256: Option<String>,
}

/// Latest clipboard text accepted from a paired peer. `revision` increases on
/// every accepted update so UIs can react even when the text repeats.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ClipboardView {
    pub text: String,
    pub peer_id: String,
    pub peer_name: String,
    pub received_at: u64,
    pub revision: u64,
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
    /// Current/recent file transfers (active, pending or finished recently).
    pub transfers: Vec<TransferView>,
    /// Most recent clipboard text received from a peer, if any.
    pub clipboard: Option<ClipboardView>,
    pub pairing: Option<PairingUi>,
    /// Transient user-facing message (pairing failures etc.).
    pub notice: Option<String>,
}

//! UI-facing state snapshot. UIs (and the FFI layer) only read this; the
//! engine publishes a fresh snapshot on every relevant change.

use serde::{Deserialize, Serialize};

/// Battery/charging/network snapshot pushed by a peer in presence updates.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeviceStatus {
    /// Battery percentage, 0–100, when the device reports a battery.
    pub battery_percent: Option<u8>,
    pub charging: bool,
    /// Short label such as `wifi`, `ethernet`, `cellular` or `offline`.
    pub network: Option<String>,
}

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
    /// Latest presence status received while the peer is connected.
    pub status: Option<DeviceStatus>,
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

/// A notification forwarded by a paired peer.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct NotificationView {
    /// Monotonic revision; changes on every accepted notification.
    pub revision: u64,
    /// Package/app identifier used by the sender's per-app filter.
    pub app: String,
    /// Human-readable application label for display.
    pub app_name: String,
    pub title: String,
    pub body: String,
    pub peer_id: String,
    pub peer_name: String,
    pub received_at: u64,
}

/// A pending remote-lock command waiting for local confirmation.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct LockPromptView {
    pub peer_id: String,
    pub peer_name: String,
    pub requested_at: u64,
}

/// An approved remote-lock command for the platform adapter to execute.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct LockRequestView {
    pub revision: u64,
    pub peer_id: String,
    pub peer_name: String,
    pub requested_at: u64,
}

/// A find/ring request from a paired peer.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct FindRequestView {
    pub revision: u64,
    pub peer_id: String,
    pub peer_name: String,
    pub requested_at: u64,
}

/// A URL a peer asked this device to open.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct OpenUrlView {
    pub revision: u64,
    pub peer_id: String,
    pub peer_name: String,
    pub url: String,
    pub received_at: u64,
}

/// Kind of one-way media stream (shared with the wire protocol).
pub use crate::protocol::StreamKind;

/// Direction of a media stream relative to this device.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum StreamDirection {
    /// This device captures and sends media to a peer.
    Send,
    /// A peer sends media to this device.
    Receive,
}

/// Lifecycle of a media stream.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum StreamStatus {
    /// Request sent / awaiting the peer's answer (or data connection).
    Pending,
    /// Media is actively flowing.
    Active,
    /// Stopped normally by either side.
    Ended,
    /// Failed because of a network error, rejection or permission denial.
    Failed,
}

/// A media stream shown in the UI (audio cast or screen stream).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct StreamView {
    pub id: String,
    pub peer_id: String,
    pub peer_name: String,
    pub kind: StreamKind,
    pub direction: StreamDirection,
    pub status: StreamStatus,
    /// Human-readable failure reason, when `status` is `Failed`.
    pub error: Option<String>,
    /// Video source dimensions, when known.
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// Audio channel count, when known.
    pub channels: Option<u8>,
    /// Audio sample rate in Hz, when known.
    pub sample_rate: Option<u32>,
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
    /// Most recent notification forwarded by a peer, if any.
    pub notification: Option<NotificationView>,
    /// Remote lock waiting for the local user's confirmation, if enabled.
    pub lock_prompt: Option<LockPromptView>,
    /// Most recent approved remote lock command.
    pub lock_request: Option<LockRequestView>,
    /// Most recent find/ring request.
    pub find_request: Option<FindRequestView>,
    /// Most recent URL open request.
    pub open_url: Option<OpenUrlView>,
    /// Active and recently finished audio/video streams.
    pub streams: Vec<StreamView>,
    /// This device's own status as last pushed to peers.
    pub self_status: Option<DeviceStatus>,
    /// App identifiers blocked from notification forwarding on this device.
    pub blocked_notification_apps: Vec<String>,
    /// True when incoming remote-lock commands require local confirmation.
    pub lock_requires_confirmation: bool,
    /// True when this device requires a PIN for incoming remote-lock commands.
    pub has_lock_pin: bool,
    pub pairing: Option<PairingUi>,
    /// Transient user-facing message (pairing failures etc.).
    pub notice: Option<String>,
}

//! UniFFI surface for mghub.
//!
//! UIs on Android (Kotlin) and iOS (Swift) drive the Rust core only through
//! [`MghubNode`]. The object owns a private Tokio runtime, exposes a handful of
//! async operations and pushes full [`HubState`] snapshots to a
//! [`StateListener`] callback whenever something changes.
//!
//! Keeping this layer thin: all protocol, crypto and state logic lives in
//! `mghub-core`; this file only mirrors types across the FFI boundary.

use std::sync::{Arc, Mutex};

use mghub_core::state::{
    self as core_state, ClipboardView, DeviceStatus, DeviceView, FindRequestView,
    LockPromptView, LockRequestView, NodeState, NotificationView, OpenUrlView, PairingUi,
    StreamDirection as CoreStreamDirection, StreamStatus as CoreStreamStatus,
    StreamView as CoreStreamView,
};
use mghub_core::config::engine as engine_config;
use mghub_core::streaming::{MediaFrame, MediaListener as CoreMediaListener};
use mghub_core::{Node, NodeConfig};
use tokio::runtime::Runtime;
use tokio::task::JoinHandle;

uniffi::setup_scaffolding!();

// ---------------------------------------------------------------------------
// Mirrored types
// ---------------------------------------------------------------------------

/// Flat error type crossing the FFI boundary.
#[derive(Debug, thiserror::Error, uniffi::Error)]
#[uniffi(flat_error)]
pub enum MghubError {
    #[error("{message}")]
    Failure { message: String },
}

impl From<mghub_core::Error> for MghubError {
    fn from(err: mghub_core::Error) -> Self {
        MghubError::Failure {
            message: err.to_string(),
        }
    }
}

/// Battery/charging/network status reported by a peer or this device.
#[derive(Clone, Debug, uniffi::Record)]
pub struct DeviceStatusInfo {
    pub battery_percent: Option<u8>,
    pub charging: bool,
    pub network: Option<String>,
}

impl From<&DeviceStatus> for DeviceStatusInfo {
    fn from(v: &DeviceStatus) -> Self {
        Self {
            battery_percent: v.battery_percent,
            charging: v.charging,
            network: v.network.clone(),
        }
    }
}

/// A device in the paired or nearby list.
#[derive(Clone, Debug, uniffi::Record)]
pub struct DeviceInfo {
    pub id: String,
    pub name: String,
    pub pin: String,
    pub online: bool,
    pub address: Option<String>,
    pub port: u16,
    pub paired: bool,
    pub permissions: u32,
    pub status: Option<DeviceStatusInfo>,
}

impl From<&DeviceView> for DeviceInfo {
    fn from(v: &DeviceView) -> Self {
        Self {
            id: v.id.clone(),
            name: v.name.clone(),
            pin: v.pin.clone(),
            online: v.online,
            address: v.address.clone(),
            port: v.port,
            paired: v.paired,
            permissions: v.permissions,
            status: v.status.as_ref().map(DeviceStatusInfo::from),
        }
    }
}

/// Active pairing interaction, mirrored for the UI.
#[derive(Clone, Debug, uniffi::Enum)]
pub enum PairingState {
    /// Host is showing a QR code and waiting for a joiner.
    Offer { payload: String, expires_in: u32 },
    /// Host must accept or reject a joiner showing the same `code`.
    Incoming {
        peer_id: String,
        peer_name: String,
        code: String,
    },
    /// Joiner compares `code` and confirms when `can_confirm` is true.
    Joining {
        peer_id: String,
        peer_name: String,
        code: String,
        can_confirm: bool,
    },
}

impl From<&PairingUi> for PairingState {
    fn from(ui: &PairingUi) -> Self {
        match ui {
            PairingUi::Offer {
                payload,
                expires_in,
            } => PairingState::Offer {
                payload: payload.clone(),
                expires_in: *expires_in,
            },
            PairingUi::Incoming {
                peer_id,
                peer_name,
                code,
            } => PairingState::Incoming {
                peer_id: peer_id.clone(),
                peer_name: peer_name.clone(),
                code: code.clone(),
            },
            PairingUi::Joining {
                peer_id,
                peer_name,
                code,
                can_confirm,
            } => PairingState::Joining {
                peer_id: peer_id.clone(),
                peer_name: peer_name.clone(),
                code: code.clone(),
                can_confirm: *can_confirm,
            },
        }
    }
}

/// Direction of a file transfer relative to this device.
#[derive(Clone, Copy, Debug, uniffi::Enum)]
pub enum TransferDirection {
    Send,
    Receive,
}

/// Lifecycle of a file transfer.
#[derive(Clone, Copy, Debug, uniffi::Enum)]
pub enum TransferStatus {
    Pending,
    Active,
    Completed,
    Failed,
    Cancelled,
}

/// A file transfer shown in the UI (pending offer, active progress or result).
#[derive(Clone, Debug, uniffi::Record)]
pub struct TransferInfo {
    pub id: String,
    pub peer_id: String,
    pub peer_name: String,
    pub file_name: String,
    pub file_size: u64,
    pub bytes_transferred: u64,
    pub direction: TransferDirection,
    pub status: TransferStatus,
    pub error: Option<String>,
    /// Source path on the sender or destination path on the receiver.
    pub path: Option<String>,
    /// Verified SHA-256 hex digest once completed.
    pub sha256: Option<String>,
}

impl From<&core_state::TransferView> for TransferInfo {
    fn from(v: &core_state::TransferView) -> Self {
        Self {
            id: v.id.clone(),
            peer_id: v.peer_id.clone(),
            peer_name: v.peer_name.clone(),
            file_name: v.file_name.clone(),
            file_size: v.file_size,
            bytes_transferred: v.bytes_transferred,
            direction: match v.direction {
                core_state::TransferDirection::Send => TransferDirection::Send,
                core_state::TransferDirection::Receive => TransferDirection::Receive,
            },
            status: match v.status {
                core_state::TransferStatus::Pending => TransferStatus::Pending,
                core_state::TransferStatus::Active => TransferStatus::Active,
                core_state::TransferStatus::Completed => TransferStatus::Completed,
                core_state::TransferStatus::Failed => TransferStatus::Failed,
                core_state::TransferStatus::Cancelled => TransferStatus::Cancelled,
            },
            error: v.error.clone(),
            path: v.path.clone(),
            sha256: v.sha256.clone(),
        }
    }
}

/// Kind of one-way media stream.
#[derive(Clone, Copy, Debug, uniffi::Enum)]
pub enum StreamKind {
    /// Opus-encoded audio at 48 kHz / 20 ms frames.
    Audio,
    /// JPEG-encoded screen frames.
    Video,
}

/// Direction of a media stream relative to this device.
#[derive(Clone, Copy, Debug, uniffi::Enum)]
pub enum StreamDirection {
    Send,
    Receive,
}

/// Lifecycle of a media stream.
#[derive(Clone, Copy, Debug, uniffi::Enum)]
pub enum StreamStatus {
    Pending,
    Active,
    Ended,
    Failed,
}

/// An audio or screen stream shown in the UI.
#[derive(Clone, Debug, uniffi::Record)]
pub struct StreamInfo {
    pub id: String,
    pub peer_id: String,
    pub peer_name: String,
    pub kind: StreamKind,
    pub direction: StreamDirection,
    pub status: StreamStatus,
    /// Human-readable failure reason, when `status` is failed.
    pub error: Option<String>,
    /// Video source dimensions, when known.
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// Audio channel count, when known.
    pub channels: Option<u8>,
    /// Audio sample rate in Hz, when known.
    pub sample_rate: Option<u32>,
}

impl From<&CoreStreamView> for StreamInfo {
    fn from(v: &CoreStreamView) -> Self {
        Self {
            id: v.id.clone(),
            peer_id: v.peer_id.clone(),
            peer_name: v.peer_name.clone(),
            kind: match v.kind {
                core_state::StreamKind::Audio => StreamKind::Audio,
                core_state::StreamKind::Video => StreamKind::Video,
            },
            direction: match v.direction {
                CoreStreamDirection::Send => StreamDirection::Send,
                CoreStreamDirection::Receive => StreamDirection::Receive,
            },
            status: match v.status {
                CoreStreamStatus::Pending => StreamStatus::Pending,
                CoreStreamStatus::Active => StreamStatus::Active,
                CoreStreamStatus::Ended => StreamStatus::Ended,
                CoreStreamStatus::Failed => StreamStatus::Failed,
            },
            error: v.error.clone(),
            width: v.width,
            height: v.height,
            channels: v.channels,
            sample_rate: v.sample_rate,
        }
    }
}

/// Latest clipboard text received from a paired peer.
#[derive(Clone, Debug, uniffi::Record)]
pub struct ClipboardInfo {
    pub text: String,
    pub peer_id: String,
    pub peer_name: String,
    pub received_at: u64,
    /// Monotonic revision; changes whenever a new clipboard update arrives.
    pub revision: u64,
}

impl From<&ClipboardView> for ClipboardInfo {
    fn from(v: &ClipboardView) -> Self {
        Self {
            text: v.text.clone(),
            peer_id: v.peer_id.clone(),
            peer_name: v.peer_name.clone(),
            received_at: v.received_at,
            revision: v.revision,
        }
    }
}

/// A notification forwarded by a paired peer.
#[derive(Clone, Debug, uniffi::Record)]
pub struct NotificationInfo {
    pub revision: u64,
    pub app: String,
    pub app_name: String,
    pub title: String,
    pub body: String,
    pub peer_id: String,
    pub peer_name: String,
    pub received_at: u64,
}

impl From<&NotificationView> for NotificationInfo {
    fn from(v: &NotificationView) -> Self {
        Self {
            revision: v.revision,
            app: v.app.clone(),
            app_name: v.app_name.clone(),
            title: v.title.clone(),
            body: v.body.clone(),
            peer_id: v.peer_id.clone(),
            peer_name: v.peer_name.clone(),
            received_at: v.received_at,
        }
    }
}

/// Remote lock waiting for local user confirmation.
#[derive(Clone, Debug, uniffi::Record)]
pub struct LockPromptInfo {
    pub peer_id: String,
    pub peer_name: String,
    pub requested_at: u64,
}

impl From<&LockPromptView> for LockPromptInfo {
    fn from(v: &LockPromptView) -> Self {
        Self {
            peer_id: v.peer_id.clone(),
            peer_name: v.peer_name.clone(),
            requested_at: v.requested_at,
        }
    }
}

/// Approved remote-lock event for the platform adapter.
#[derive(Clone, Debug, uniffi::Record)]
pub struct LockRequestInfo {
    pub revision: u64,
    pub peer_id: String,
    pub peer_name: String,
    pub requested_at: u64,
}

impl From<&LockRequestView> for LockRequestInfo {
    fn from(v: &LockRequestView) -> Self {
        Self {
            revision: v.revision,
            peer_id: v.peer_id.clone(),
            peer_name: v.peer_name.clone(),
            requested_at: v.requested_at,
        }
    }
}

/// Find/ring request from a paired peer.
#[derive(Clone, Debug, uniffi::Record)]
pub struct FindRequestInfo {
    pub revision: u64,
    pub peer_id: String,
    pub peer_name: String,
    pub requested_at: u64,
}

impl From<&FindRequestView> for FindRequestInfo {
    fn from(v: &FindRequestView) -> Self {
        Self {
            revision: v.revision,
            peer_id: v.peer_id.clone(),
            peer_name: v.peer_name.clone(),
            requested_at: v.requested_at,
        }
    }
}

/// Open-URL request from a paired peer.
#[derive(Clone, Debug, uniffi::Record)]
pub struct OpenUrlInfo {
    pub revision: u64,
    pub peer_id: String,
    pub peer_name: String,
    pub url: String,
    pub received_at: u64,
}

impl From<&OpenUrlView> for OpenUrlInfo {
    fn from(v: &OpenUrlView) -> Self {
        Self {
            revision: v.revision,
            peer_id: v.peer_id.clone(),
            peer_name: v.peer_name.clone(),
            url: v.url.clone(),
            received_at: v.received_at,
        }
    }
}

/// Complete UI state snapshot.
#[derive(Clone, Debug, Default, uniffi::Record)]
pub struct HubState {
    pub self_id: String,
    pub self_name: String,
    pub self_pin: String,
    pub listen_port: u16,
    pub devices: Vec<DeviceInfo>,
    pub nearby: Vec<DeviceInfo>,
    pub transfers: Vec<TransferInfo>,
    /// Active and recently finished audio/video streams.
    pub streams: Vec<StreamInfo>,
    pub clipboard: Option<ClipboardInfo>,
    pub notification: Option<NotificationInfo>,
    pub lock_prompt: Option<LockPromptInfo>,
    pub lock_request: Option<LockRequestInfo>,
    pub find_request: Option<FindRequestInfo>,
    pub open_url: Option<OpenUrlInfo>,
    pub self_status: Option<DeviceStatusInfo>,
    pub blocked_notification_apps: Vec<String>,
    pub lock_requires_confirmation: bool,
    pub has_lock_pin: bool,
    pub pairing: Option<PairingState>,
    pub notice: Option<String>,
}

impl From<&NodeState> for HubState {
    fn from(s: &NodeState) -> Self {
        Self {
            self_id: s.self_id.clone(),
            self_name: s.self_name.clone(),
            self_pin: s.self_pin.clone(),
            listen_port: s.listen_port,
            devices: s.devices.iter().map(DeviceInfo::from).collect(),
            nearby: s.nearby.iter().map(DeviceInfo::from).collect(),
            transfers: s.transfers.iter().map(TransferInfo::from).collect(),
            streams: s.streams.iter().map(StreamInfo::from).collect(),
            clipboard: s.clipboard.as_ref().map(ClipboardInfo::from),
            notification: s.notification.as_ref().map(NotificationInfo::from),
            lock_prompt: s.lock_prompt.as_ref().map(LockPromptInfo::from),
            lock_request: s.lock_request.as_ref().map(LockRequestInfo::from),
            find_request: s.find_request.as_ref().map(FindRequestInfo::from),
            open_url: s.open_url.as_ref().map(OpenUrlInfo::from),
            self_status: s.self_status.as_ref().map(DeviceStatusInfo::from),
            blocked_notification_apps: s.blocked_notification_apps.clone(),
            lock_requires_confirmation: s.lock_requires_confirmation,
            has_lock_pin: s.has_lock_pin,
            pairing: s.pairing.as_ref().map(PairingState::from),
            notice: s.notice.clone(),
        }
    }
}

/// QR code bitmap: `size x size` modules in row-major order, `1` = dark.
#[derive(Clone, Debug, uniffi::Record)]
pub struct QrCode {
    pub size: u32,
    pub modules: Vec<u8>,
}

/// Render `text` (a pairing URI) as a QR matrix. UIs draw it directly on a
/// Canvas/View; no QR library is needed on the platform side.
#[uniffi::export]
pub fn qr_matrix(text: String) -> Result<QrCode, MghubError> {
    let matrix = mghub_core::qr::encode(&text)?;
    let modules = (0..matrix.size)
        .flat_map(|y| (0..matrix.size).map(move |x| (x, y)))
        .map(|(x, y)| u8::from(matrix.is_dark(x, y)))
        .collect();
    Ok(QrCode {
        size: matrix.size as u32,
        modules,
    })
}

// ---------------------------------------------------------------------------
// State listener callback interface
// ---------------------------------------------------------------------------

/// Implemented on the platform side (Kotlin/Swift) to receive state updates.
/// `on_state` is invoked from a background thread with a complete snapshot.
#[uniffi::export(with_foreign)]
pub trait StateListener: Send + Sync {
    fn on_state(&self, state: HubState);
}

/// Implemented on the platform side to play back decoded audio and present
/// received screen frames. Callbacks arrive on a core worker thread; they must
/// enqueue quickly and never block on audio-device or UI I/O.
#[uniffi::export(with_foreign)]
pub trait MediaListener: Send + Sync {
    /// One decoded 20 ms frame of interleaved PCM16 little-endian audio.
    fn on_audio_frame(&self, stream_id: String, pcm: Vec<u8>, sample_rate: u32, channels: u8);
    /// One JPEG screen frame with its pixel dimensions.
    fn on_video_frame(&self, stream_id: String, jpeg: Vec<u8>, width: u32, height: u32);
}

/// Bridges the foreign callback object into the core `MediaListener` trait.
struct FfiMediaListener(Arc<dyn MediaListener>);

impl CoreMediaListener for FfiMediaListener {
    fn on_audio_frame(&self, stream_id: &str, pcm: Vec<u8>, sample_rate: u32, channels: u8) {
        self.0
            .on_audio_frame(stream_id.to_string(), pcm, sample_rate, channels);
    }

    fn on_video_frame(&self, stream_id: &str, jpeg: Vec<u8>, width: u32, height: u32) {
        self.0
            .on_video_frame(stream_id.to_string(), jpeg, width, height);
    }
}

// ---------------------------------------------------------------------------
// Node object
// ---------------------------------------------------------------------------

/// A running mghub node. Create one with [`MghubNode::new`], attach a listener
/// with [`MghubNode::set_listener`], and call [`MghubNode::shutdown`] when the
/// owning service stops.
#[derive(uniffi::Object)]
pub struct MghubNode {
    node: Mutex<Option<Arc<Node>>>,
    /// Wrapped in Option so `Drop` can consume it for a non-blocking shutdown.
    runtime: Option<Runtime>,
    listener_task: Mutex<Option<JoinHandle<()>>>,
}

#[uniffi::export(async_runtime = "tokio")]
impl MghubNode {
    /// Load (or create) the device identity in `data_dir` and start listening.
    /// Safe to call from any thread.
    #[uniffi::constructor]
    pub fn new(
        data_dir: String,
        device_name: String,
        enable_mdns: bool,
    ) -> Result<Arc<Self>, MghubError> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(engine_config::RUNTIME_WORKER_THREADS)
            .thread_name("mghub")
            .enable_all()
            .build()
            .map_err(|e| MghubError::Failure {
                message: format!("cannot start runtime: {e}"),
            })?;

        // Run the async start on a plain thread: callers may themselves be
        // inside a Tokio (or runBlocking) context where `block_on` would panic.
        let handle = runtime.handle().clone();
        let mut config = NodeConfig::new(data_dir, device_name);
        config.enable_mdns = enable_mdns;
        let node = std::thread::spawn(move || handle.block_on(Node::start(config)))
            .join()
            .map_err(|_| MghubError::Failure {
                message: "node start thread panicked".into(),
            })?
            .map_err(MghubError::from)?;

        Ok(Arc::new(Self {
            node: Mutex::new(Some(Arc::new(node))),
            runtime: Some(runtime),
            listener_task: Mutex::new(None),
        }))
    }

    /// Latest state snapshot (also pushed to the listener after changes).
    /// Returns an empty snapshot if the node has been shut down.
    pub fn state(&self) -> HubState {
        match self.require_node() {
            Ok(node) => HubState::from(&node.state()),
            Err(_) => HubState::default(),
        }
    }

    /// Install (or replace) the state listener. The current state is delivered
    /// immediately, then every change is pushed as a fresh snapshot. Does
    /// nothing if the node has been shut down.
    pub fn set_listener(&self, listener: Arc<dyn StateListener>) {
        let Ok(node) = self.require_node() else {
            return;
        };
        let Some(runtime) = self.runtime() else {
            return;
        };
        let mut rx = node.subscribe();

        // Deliver the current state synchronously so the UI starts populated.
        let current = rx.borrow_and_update().clone();
        listener.on_state(HubState::from(&current));

        let task = runtime.spawn(async move {
            loop {
                if rx.changed().await.is_err() {
                    break;
                }
                let snapshot = rx.borrow_and_update().clone();
                listener.on_state(HubState::from(&snapshot));
            }
        });

        let previous = self
            .listener_task
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .replace(task);
        if let Some(previous) = previous {
            previous.abort();
        }
    }

    // ----- pairing ----------------------------------------------------------

    /// Start hosting a pairing session; returns the `mghub://pair?...` URI to
    /// show as a QR code. The session is valid for 60 seconds.
    pub async fn begin_pairing(&self) -> Result<String, MghubError> {
        let node = self.require_node()?;
        Ok(node.begin_pairing().await?)
    }

    /// Cancel the active host/join pairing interaction.
    pub fn cancel_pairing(&self) {
        if let Ok(node) = self.require_node() {
            node.cancel_pairing();
        }
    }

    /// Answer the current pairing prompt (accept/reject or confirm code).
    pub fn confirm_pairing(&self, accept: bool) {
        if let Ok(node) = self.require_node() {
            node.confirm_pairing(accept);
        }
    }

    /// Join a host from a scanned or pasted pairing URI.
    pub async fn pair_with_payload(&self, payload: String) -> Result<(), MghubError> {
        let node = self.require_node()?;
        Ok(node.pair_with_payload(&payload).await?)
    }

    /// Join a host by address (`host:port`), requiring code confirmation.
    pub async fn pair_manual(&self, addr: String) -> Result<(), MghubError> {
        let node = self.require_node()?;
        Ok(node.pair_manual(&addr).await?)
    }

    // ----- files -----------------------------------------------------------

    /// Offer a local file (`path`) to a paired, online device. Returns the new
    /// transfer id; follow the `transfers` list in state for progress/result.
    pub async fn send_file(&self, device_id: String, path: String) -> Result<String, MghubError> {
        let node = self.require_node()?;
        Ok(node
            .send_file(&device_id, std::path::Path::new(&path))
            .await?)
    }

    /// Accept or decline a pending incoming transfer offer. On acceptance,
    /// `save_dir` is the destination folder (platform staging folder or a
    /// user-chosen folder); `None` uses the core's default incoming folder.
    pub async fn respond_transfer(
        &self,
        transfer_id: String,
        accept: bool,
        save_dir: Option<String>,
    ) -> Result<(), MghubError> {
        let node = self.require_node()?;
        Ok(node
            .respond_transfer(&transfer_id, accept, save_dir.map(Into::into))
            .await?)
    }

    /// Cancel a pending or active transfer and notify the peer.
    pub fn cancel_transfer(&self, transfer_id: String) {
        if let Ok(node) = self.require_node() {
            node.cancel_transfer(&transfer_id);
        }
    }

    // ----- audio / screen streams -----------------------------------------

    /// Install (or replace) the platform media listener that plays decoded
    /// audio and consumes received screen frames.
    pub fn set_media_listener(&self, listener: Arc<dyn MediaListener>) {
        if let Ok(node) = self.require_node() {
            node.set_media_listener(Arc::new(FfiMediaListener(listener)));
        }
    }

    /// Request a one-way audio or screen stream to a paired online device.
    /// Returns the new stream id immediately; acceptance arrives in state.
    pub async fn start_stream(
        &self,
        device_id: String,
        kind: StreamKind,
        channels: Option<u8>,
        sample_rate: Option<u32>,
        width: Option<u32>,
        height: Option<u32>,
    ) -> Result<String, MghubError> {
        let node = self.require_node()?;
        let core_kind = match kind {
            StreamKind::Audio => mghub_core::protocol::StreamKind::Audio,
            StreamKind::Video => mghub_core::protocol::StreamKind::Video,
        };
        Ok(node
            .start_stream(
                &device_id,
                core_kind,
                channels,
                sample_rate,
                width,
                height,
            )
            .await?)
    }

    /// Stop a pending or active stream and notify the peer.
    pub fn stop_stream(&self, stream_id: String) {
        if let Ok(node) = self.require_node() {
            node.stop_stream(&stream_id);
        }
    }

    /// Queue captured PCM16 little-endian audio (48 kHz) for an outgoing stream.
    pub fn push_audio_frame(&self, stream_id: String, pcm: Vec<u8>) -> Result<(), MghubError> {
        self.require_node()?
            .send_media_frame(&stream_id, MediaFrame::Audio(pcm))?;
        Ok(())
    }

    /// Queue one JPEG screen frame for an outgoing video stream.
    pub fn push_video_frame(
        &self,
        stream_id: String,
        jpeg: Vec<u8>,
        width: u32,
        height: u32,
    ) -> Result<(), MghubError> {
        self.require_node()?.send_media_frame(
            &stream_id,
            MediaFrame::Video {
                jpeg,
                width,
                height,
            },
        )?;
        Ok(())
    }

    // ----- clipboard -------------------------------------------------------

    /// Broadcast clipboard text to online paired peers. Returns how many
    /// control connections accepted it; receivers enforce their own per-peer
    /// clipboard permission.
    pub async fn send_clipboard(&self, text: String) -> Result<u32, MghubError> {
        let node = self.require_node()?;
        Ok(node.send_clipboard(&text).await? as u32)
    }

    /// Grant or revoke clipboard sync for one paired device.
    pub async fn set_clipboard_enabled(
        &self,
        device_id: String,
        enabled: bool,
    ) -> Result<(), MghubError> {
        let node = self.require_node()?;
        Ok(node.set_clipboard_enabled(&device_id, enabled).await?)
    }

    // ----- notifications ---------------------------------------------------

    /// Broadcast a notification through the core's per-app filter and per-peer
    /// permission gating. Returns how many peer connections accepted it.
    pub async fn send_notification(
        &self,
        app: String,
        app_name: String,
        title: String,
        body: String,
    ) -> Result<u32, MghubError> {
        let node = self.require_node()?;
        Ok(node
            .send_notification(&app, &app_name, &title, &body)
            .await? as u32)
    }

    /// Block or unblock a sender-side app identifier from notification forwarding.
    pub async fn set_notification_app_blocked(
        &self,
        app: String,
        blocked: bool,
    ) -> Result<(), MghubError> {
        let node = self.require_node()?;
        Ok(node.set_notification_app_blocked(&app, blocked).await?)
    }

    // ----- remote actions / presence --------------------------------------

    /// Ask a paired online device to lock its screen (optional target PIN).
    pub async fn send_lock(
        &self,
        device_id: String,
        pin: Option<String>,
    ) -> Result<(), MghubError> {
        let node = self.require_node()?;
        Ok(node.send_lock(&device_id, pin.as_deref()).await?)
    }

    /// Approve or decline a remote lock waiting for local confirmation.
    pub fn respond_lock_request(&self, accept: bool) {
        if let Ok(node) = self.require_node() {
            node.respond_lock_request(accept);
        }
    }

    /// Configure the optional PIN required for incoming remote lock commands.
    pub async fn set_lock_pin(&self, pin: Option<String>) -> Result<(), MghubError> {
        let node = self.require_node()?;
        Ok(node.set_lock_pin(pin.as_deref()).await?)
    }

    /// Require local confirmation before executing incoming remote lock.
    pub async fn set_lock_requires_confirmation(&self, enabled: bool) -> Result<(), MghubError> {
        let node = self.require_node()?;
        Ok(node.set_lock_requires_confirmation(enabled).await?)
    }

    /// Ask a paired online device to ring / show a full-screen alert.
    pub async fn send_find(&self, device_id: String) -> Result<(), MghubError> {
        let node = self.require_node()?;
        Ok(node.send_find(&device_id).await?)
    }

    /// Ask a paired online device to open an HTTP(S) URL.
    pub async fn send_url(&self, device_id: String, url: String) -> Result<(), MghubError> {
        let node = self.require_node()?;
        Ok(node.send_url(&device_id, &url).await?)
    }

    /// Push this device's battery/charging/network status to online peers.
    pub async fn set_local_status(
        &self,
        battery_percent: Option<u8>,
        charging: bool,
        network: Option<String>,
    ) -> Result<(), MghubError> {
        let node = self.require_node()?;
        Ok(node
            .set_local_status(Some(DeviceStatus {
                battery_percent,
                charging,
                network,
            }))
            .await?)
    }

    /// Grant or revoke any known per-feature permission for one paired device.
    pub async fn set_permission(
        &self,
        device_id: String,
        permission: u32,
        enabled: bool,
    ) -> Result<(), MghubError> {
        let node = self.require_node()?;
        Ok(node.set_permission(&device_id, permission, enabled).await?)
    }

    // ----- devices / misc ---------------------------------------------------

    /// Forget a paired device and close its connection.
    pub fn forget_device(&self, device_id: String) {
        if let Ok(node) = self.require_node() {
            node.forget_device(&device_id);
        }
    }

    /// Dismiss the transient notice.
    pub fn clear_notice(&self) {
        if let Ok(node) = self.require_node() {
            node.clear_notice();
        }
    }

    /// Stop the node, close connections and shut discovery down.
    pub async fn shutdown(&self) {
        let Some(runtime) = self.runtime() else {
            return;
        };
        let Some(node) = self.node.lock().unwrap_or_else(|e| e.into_inner()).take() else {
            return;
        };
        let (done_tx, done_rx) = tokio::sync::oneshot::channel();
        runtime.spawn(async move {
            node.shutdown().await;
            let _ = done_tx.send(());
        });
        let _ = done_rx.await;

        let task = self
            .listener_task
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(task) = task {
            task.abort();
        }
    }
}

impl MghubNode {
    fn runtime(&self) -> Option<&Runtime> {
        self.runtime.as_ref()
    }

    fn require_node(&self) -> Result<Arc<Node>, MghubError> {
        self.node
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .ok_or_else(|| MghubError::Failure {
                message: "mghub node is shut down".into(),
            })
    }
}

impl Drop for MghubNode {
    fn drop(&mut self) {
        if let Some(task) = self
            .listener_task
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            task.abort();
        }
        // Do not block the garbage collector / finalizer thread on shutdown;
        // background tasks are cancelled when the runtime is dropped.
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

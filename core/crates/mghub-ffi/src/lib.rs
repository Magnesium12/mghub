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

use mghub_core::state::{self as core_state, ClipboardView, DeviceView, NodeState, PairingUi};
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

/// Complete UI state snapshot.
#[derive(Clone, Debug, uniffi::Record)]
pub struct HubState {
    pub self_id: String,
    pub self_name: String,
    pub self_pin: String,
    pub listen_port: u16,
    pub devices: Vec<DeviceInfo>,
    pub nearby: Vec<DeviceInfo>,
    pub transfers: Vec<TransferInfo>,
    pub clipboard: Option<ClipboardInfo>,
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
            clipboard: s.clipboard.as_ref().map(ClipboardInfo::from),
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
            .worker_threads(2)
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
    pub fn state(&self) -> HubState {
        let node = self.require_node();
        HubState::from(&node.state())
    }

    /// Install (or replace) the state listener. The current state is delivered
    /// immediately, then every change is pushed as a fresh snapshot.
    pub fn set_listener(&self, listener: Arc<dyn StateListener>) {
        let node = self.require_node();
        let mut rx = node.subscribe();

        // Deliver the current state synchronously so the UI starts populated.
        let current = rx.borrow_and_update().clone();
        listener.on_state(HubState::from(&current));

        let task = self.runtime().spawn(async move {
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
        let node = self.require_node();
        Ok(node.begin_pairing().await?)
    }

    /// Cancel the active host/join pairing interaction.
    pub fn cancel_pairing(&self) {
        self.require_node().cancel_pairing();
    }

    /// Answer the current pairing prompt (accept/reject or confirm code).
    pub fn confirm_pairing(&self, accept: bool) {
        self.require_node().confirm_pairing(accept);
    }

    /// Join a host from a scanned or pasted pairing URI.
    pub async fn pair_with_payload(&self, payload: String) -> Result<(), MghubError> {
        let node = self.require_node();
        Ok(node.pair_with_payload(&payload).await?)
    }

    /// Join a host by address (`host:port`), requiring code confirmation.
    pub async fn pair_manual(&self, addr: String) -> Result<(), MghubError> {
        let node = self.require_node();
        Ok(node.pair_manual(&addr).await?)
    }

    // ----- files -----------------------------------------------------------

    /// Offer a local file (`path`) to a paired, online device. Returns the new
    /// transfer id; follow the `transfers` list in state for progress/result.
    pub async fn send_file(&self, device_id: String, path: String) -> Result<String, MghubError> {
        let node = self.require_node();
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
        let node = self.require_node();
        Ok(node
            .respond_transfer(&transfer_id, accept, save_dir.map(Into::into))
            .await?)
    }

    /// Cancel a pending or active transfer and notify the peer.
    pub fn cancel_transfer(&self, transfer_id: String) {
        self.require_node().cancel_transfer(&transfer_id);
    }

    // ----- clipboard -------------------------------------------------------

    /// Broadcast clipboard text to online paired peers. Returns how many
    /// control connections accepted it; receivers enforce their own per-peer
    /// clipboard permission.
    pub async fn send_clipboard(&self, text: String) -> Result<u32, MghubError> {
        let node = self.require_node();
        Ok(node.send_clipboard(&text).await? as u32)
    }

    /// Grant or revoke clipboard sync for one paired device.
    pub async fn set_clipboard_enabled(
        &self,
        device_id: String,
        enabled: bool,
    ) -> Result<(), MghubError> {
        let node = self.require_node();
        Ok(node.set_clipboard_enabled(&device_id, enabled).await?)
    }

    // ----- devices / misc ---------------------------------------------------

    /// Forget a paired device and close its connection.
    pub fn forget_device(&self, device_id: String) {
        self.require_node().forget_device(&device_id);
    }

    /// Dismiss the transient notice.
    pub fn clear_notice(&self) {
        self.require_node().clear_notice();
    }

    /// Stop the node, close connections and shut discovery down.
    pub async fn shutdown(&self) {
        let Some(node) = self.node.lock().unwrap_or_else(|e| e.into_inner()).take() else {
            return;
        };
        let (done_tx, done_rx) = tokio::sync::oneshot::channel();
        self.runtime().spawn(async move {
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
    fn runtime(&self) -> &Runtime {
        self.runtime.as_ref().expect("mghub runtime already stopped")
    }

    fn require_node(&self) -> Arc<Node> {
        self.node
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .expect("mghub node already shut down")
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

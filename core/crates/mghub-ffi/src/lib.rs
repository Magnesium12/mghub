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

use mghub_core::state::{DeviceView, NodeState, PairingUi};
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

/// Complete UI state snapshot.
#[derive(Clone, Debug, uniffi::Record)]
pub struct HubState {
    pub self_id: String,
    pub self_name: String,
    pub self_pin: String,
    pub listen_port: u16,
    pub devices: Vec<DeviceInfo>,
    pub nearby: Vec<DeviceInfo>,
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

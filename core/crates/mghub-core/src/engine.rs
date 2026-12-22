//! The node engine.
//!
//! A [`Node`] is an actor: one supervisor task owns all mutable state (trust
//! store, open connections, pairing sessions) and reacts to three event sources:
//!
//! * commands from the UI via [`Node`] methods,
//! * connection events from per-connection TLS pumps (raw, already encrypted
//!   frames — nothing is trusted until the sender's certificate pin is known),
//! * discovery events from mDNS.
//!
//! Every state change is published as a [`NodeState`] snapshot on a watch
//! channel that UIs subscribe to.
//!
//! Connection lifecycle:
//! 1. TLS handshake completes; the pump reports `ConnOpened` with the peer pin.
//! 2. Both sides send `Hello`. A trusted pin (from the trust store) upgrades the
//!    connection to a control connection once the device id matches.
//! 3. Unknown pins are only tolerated while this node has an active pairing
//!    session; they must follow the `PairRequest` -> `PairChallenge` ->
//!    `PairConfirm` exchange and both users must accept before the peer is
//!    added to the trust store and the connection is upgraded.
//!
//! File transfers are orchestrated in [`file_transfer`]: they use dedicated
//! data connections, but their state is still owned and published by this
//! supervisor so UIs never have to combine two sources of truth.

mod actions;
mod clipboard;
mod file_transfer;
mod notifications;
mod status;
mod streaming;

use std::collections::{HashMap, HashSet, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rustls::ClientConfig;
use tokio::io::AsyncWrite;
use tokio::net::TcpListener;
use tokio::sync::{mpsc, oneshot, watch, Mutex, OwnedSemaphorePermit, Semaphore};
use tokio::task::JoinHandle;
use tokio::time::timeout;
use tokio_rustls::TlsAcceptor;

use self::actions::ActionState;
use self::clipboard::ClipboardState;
use self::file_transfer::{TransferOutcome, TransferStore};
use self::notifications::NotificationState;
use self::status::StatusState;
use self::streaming::{StreamOutcome, StreamStore};
use crate::config::discovery as discovery_cfg;
use crate::config::engine as engine_cfg;
use crate::config::stream as stream_cfg;
use crate::discovery::{Discovery, DiscoveryEvent};
use crate::error::{Error, Result};
use crate::identity::DeviceIdentity;
use crate::pairing::{
    derive_sas, new_nonce, validate_host, validate_nonce, PairingPayload,
};
use crate::protocol::{
    read_message, read_message_with_len, write_message, Hello, Message, PairChallenge, PairRequest,
    StreamKind, PROTOCOL_VERSION,
};
use crate::settings::SettingsStore;
use crate::state::{DeviceStatus, DeviceView, NodeState, PairingUi, StreamStatus};
use crate::streaming::{MediaDispatch, MediaFrame, MediaListener, MediaSinks};
use crate::transport::{self, SecureConnection};
use crate::trust::{TrustStore, TrustedDevice, PERM_ALL};
use crate::util::{
    b64_decode, is_auto_dial_addr, now_unix, sanitize_display_name, validate_device_id,
    validate_device_name,
};

/// How long a host waits for a joiner after showing its code.
const PAIRING_WINDOW: Duration = engine_cfg::PAIRING_WINDOW;
/// How long a joiner waits for the pairing exchange to finish.
const JOIN_WINDOW: Duration = engine_cfg::JOIN_WINDOW;
/// TLS handshake timeout for outbound connections.
const HANDSHAKE_TIMEOUT: Duration = engine_cfg::HANDSHAKE_TIMEOUT;
/// TLS handshake timeout for inbound connections.
const INBOUND_HANDSHAKE_TIMEOUT: Duration = engine_cfg::INBOUND_HANDSHAKE_TIMEOUT;
/// Untrusted inbound connections must send their first frame within this.
const UNTRUSTED_HANDSHAKE_TIMEOUT: Duration = engine_cfg::UNTRUSTED_HANDSHAKE_TIMEOUT;
/// Unknown inbound connections must send `Hello` + `PairRequest` within this.
const INBOUND_UNKNOWN_TTL: Duration = engine_cfg::INBOUND_UNKNOWN_TTL;
/// Control connections receive a ping every this many 1-second ticks.
const PING_INTERVAL_TICKS: u32 = engine_cfg::PING_INTERVAL_TICKS;
/// A trusted peer with no traffic for this long is considered gone.
const PEER_TIMEOUT: Duration = engine_cfg::PEER_TIMEOUT;
/// Minimum spacing between automatic redial attempts to an offline peer.
const REDIAL_INTERVAL: Duration = engine_cfg::REDIAL_INTERVAL;
/// User-facing notices disappear after this long.
const NOTICE_TTL: Duration = engine_cfg::NOTICE_TTL;
/// Unknown inbound connections tolerated per IP per window.
const RATE_LIMIT_MAX: usize = engine_cfg::RATE_LIMIT_MAX;
const RATE_LIMIT_WINDOW: Duration = engine_cfg::RATE_LIMIT_WINDOW;
/// Maximum simultaneous inbound connections from one IP address.
const MAX_INBOUND_CONNECTIONS_PER_IP: usize = engine_cfg::MAX_INBOUND_CONNECTIONS_PER_IP;
/// Maximum inbound handshakes per IP per window.
const MAX_INBOUND_HANDSHAKES_PER_IP: usize = engine_cfg::MAX_INBOUND_HANDSHAKES_PER_IP;
/// Maximum inbound connections waiting for authentication in the supervisor.
const MAX_PENDING_INBOUND_CONNECTIONS: usize = engine_cfg::MAX_PENDING_INBOUND_CONNECTIONS;
/// Maximum pending inbound connections from untrusted keys during pairing.
const MAX_PENDING_UNKNOWN_CONNECTIONS: usize = engine_cfg::MAX_PENDING_UNKNOWN_CONNECTIONS;
/// Maximum time a single control frame write may take before closing.
const CONNECTION_WRITE_TIMEOUT: Duration = engine_cfg::CONNECTION_WRITE_TIMEOUT;
/// Window for per-connection inbound message/byte rate limits.
const CONNECTION_RATE_WINDOW: Duration = engine_cfg::CONNECTION_RATE_WINDOW;
const MAX_CONNECTION_MESSAGES_PER_WINDOW: usize =
    engine_cfg::MAX_CONNECTION_MESSAGES_PER_WINDOW;
const MAX_CONNECTION_CONTROL_MESSAGES_PER_WINDOW: usize =
    engine_cfg::MAX_CONNECTION_CONTROL_MESSAGES_PER_WINDOW;
const MAX_CONNECTION_BULK_MESSAGES_PER_WINDOW: usize =
    engine_cfg::MAX_CONNECTION_BULK_MESSAGES_PER_WINDOW;
const MAX_CONNECTION_BYTES_PER_WINDOW: usize = engine_cfg::MAX_CONNECTION_BYTES_PER_WINDOW;

/// Connection ids are unique for the lifetime of the process.
static NEXT_CONN_ID: AtomicU64 = AtomicU64::new(1);

/// Configuration for [`Node::start`].
#[derive(Clone, Debug)]
pub struct NodeConfig {
    /// Directory holding `identity.json`, `trust.json` and future state.
    pub data_dir: PathBuf,
    /// Friendly name used when creating a new identity.
    pub device_name: String,
    /// Whether to advertise and browse via mDNS.
    pub enable_mdns: bool,
}

impl NodeConfig {
    pub fn new(data_dir: impl Into<PathBuf>, device_name: impl Into<String>) -> Self {
        Self {
            data_dir: data_dir.into(),
            device_name: device_name.into(),
            enable_mdns: true,
        }
    }
}

/// Why an outbound connection was opened.
#[derive(Clone, Debug)]
enum DialPurpose {
    /// Reconnect to a device we already trust, expecting a specific device id.
    Trusted { device_id: String },
    /// Pairing attempt; `expected_pin`/`payload_nonce` come from a QR payload.
    Pair {
        expected_pin: Option<String>,
        payload_nonce: Option<String>,
        auto: bool,
    },
}

impl DialPurpose {
    fn trusted_device(&self) -> Option<String> {
        match self {
            DialPurpose::Trusted { device_id } => Some(device_id.clone()),
            DialPurpose::Pair { .. } => None,
        }
    }
}

/// Events delivered to the supervisor.
enum EngineEvent {
    ConnOpened {
        conn_id: u64,
        pin: String,
        addr: SocketAddr,
        inbound: bool,
        purpose: Option<DialPurpose>,
        tx: mpsc::Sender<Message>,
    },
    ConnMessage {
        conn_id: u64,
        msg: Message,
    },
    ConnClosed {
        conn_id: u64,
    },
    DialFailed {
        device_id: Option<String>,
        /// True when this dial was part of a pairing attempt, so the UI can
        /// surface the failure instead of silently returning to the chooser.
        pairing: bool,
        addr: SocketAddr,
        error: String,
    },
    Discovery(DiscoveryEvent),
    /// Inbound dedicated data connection whose first frame was `TransferOpen`.
    TransferData {
        transfer_id: String,
        conn: SecureConnection,
    },
    /// A streaming task sent/received `bytes` of file data so far.
    TransferProgress {
        transfer_id: String,
        bytes: u64,
    },
    /// A streaming task reached a final state (completed or failed).
    TransferFinished {
        transfer_id: String,
        outcome: TransferOutcome,
    },
    /// Inbound dedicated media connection whose first frame was `StreamOpen`.
    StreamData {
        stream_id: String,
        conn: SecureConnection,
    },
    /// A media stream task ended or failed.
    StreamFinished {
        stream_id: String,
        outcome: StreamOutcome,
    },
}

/// Envelope for queued supervisor events. Connection pumps attach a permit
/// from their per-connection budget so one peer cannot occupy the whole global
/// event queue; the permit is released once the supervisor handles the event.
struct QueuedEvent {
    event: EngineEvent,
    _permit: Option<OwnedSemaphorePermit>,
}

/// Bounded sender used by every producer that reports into the supervisor.
#[derive(Clone)]
pub(in crate::engine) struct EventTx {
    tx: mpsc::Sender<QueuedEvent>,
}

impl EventTx {
    fn channel(capacity: usize) -> (Self, mpsc::Receiver<QueuedEvent>) {
        let (tx, rx) = mpsc::channel(capacity);
        (Self { tx }, rx)
    }

    /// Send an event, waiting for queue capacity when the supervisor is busy.
    /// Returns `false` if the supervisor has stopped.
    pub(in crate::engine) async fn send(&self, event: EngineEvent) -> bool {
        self.tx
            .send(QueuedEvent {
                event,
                _permit: None,
            })
            .await
            .is_ok()
    }

    /// Send a connection event while holding one of the connection's event
    /// queue permits until the supervisor handles it.
    async fn send_with_budget(&self, event: EngineEvent, budget: &Arc<Semaphore>) -> bool {
        let Ok(permit) = budget.clone().acquire_owned().await else {
            return false;
        };
        self.tx
            .send(QueuedEvent {
                event,
                _permit: Some(permit),
            })
            .await
            .is_ok()
    }

    /// Non-blocking send for coalescible events such as transfer progress.
    pub(in crate::engine) fn try_send(&self, event: EngineEvent) -> bool {
        self.tx
            .try_send(QueuedEvent {
                event,
                _permit: None,
            })
            .is_ok()
    }
}

/// Per-connection inbound frame limiter. It caps total frames, general control
/// frames, bulk payload frames and total CBOR bytes per time window.
struct ConnectionRateLimiter {
    window_start: Instant,
    total: usize,
    control: usize,
    bulk: usize,
    bytes: usize,
}

impl ConnectionRateLimiter {
    fn new(now: Instant) -> Self {
        Self {
            window_start: now,
            total: 0,
            control: 0,
            bulk: 0,
            bytes: 0,
        }
    }

    fn allow(&mut self, now: Instant, msg: &Message, frame_len: usize) -> bool {
        if now.duration_since(self.window_start) >= CONNECTION_RATE_WINDOW {
            *self = Self::new(now);
        }
        self.total = self.total.saturating_add(1);
        self.bytes = self.bytes.saturating_add(frame_len.saturating_add(4));
        if matches!(
            msg,
            Message::ClipboardText(_)
                | Message::NotificationPosted(_)
                | Message::TransferOffer(_)
                | Message::OpenUrl(_)
        ) {
            self.bulk = self.bulk.saturating_add(1);
        } else if !matches!(msg, Message::Ping(_) | Message::Pong(_)) {
            self.control = self.control.saturating_add(1);
        }
        self.total <= MAX_CONNECTION_MESSAGES_PER_WINDOW
            && self.control <= MAX_CONNECTION_CONTROL_MESSAGES_PER_WINDOW
            && self.bulk <= MAX_CONNECTION_BULK_MESSAGES_PER_WINDOW
            && self.bytes <= MAX_CONNECTION_BYTES_PER_WINDOW
    }
}

/// Queue one control message on a bounded per-connection writer queue.
pub(in crate::engine) fn try_send_control(
    tx: &mpsc::Sender<Message>,
    message: Message,
) -> Result<()> {
    match tx.try_send(message) {
        Ok(()) => Ok(()),
        Err(mpsc::error::TrySendError::Full(_)) => {
            Err(Error::Internal("control connection is busy".into()))
        }
        Err(mpsc::error::TrySendError::Closed(_)) => {
            Err(Error::Internal("control connection is closed".into()))
        }
    }
}

/// Write one control frame with a hard deadline so a peer that stops reading
/// cannot pin the connection pump forever.
async fn write_control_message<W: AsyncWrite + Unpin>(
    writer: &mut W,
    message: &Message,
    limit: Duration,
) -> Result<()> {
    timeout(limit, write_message(writer, message))
        .await
        .map_err(|_| Error::Timeout)?
}

/// Commands sent by [`Node`] methods to the supervisor.
enum Command {
    BeginPairing {
        reply: oneshot::Sender<Result<String>>,
    },
    CancelPairing,
    ConfirmPairing {
        accept: bool,
    },
    PairWithPayload {
        payload: String,
        reply: oneshot::Sender<Result<()>>,
    },
    PairManual {
        addr: String,
        reply: oneshot::Sender<Result<()>>,
    },
    ForgetDevice {
        device_id: String,
    },
    SendFile {
        device_id: String,
        path: PathBuf,
        reply: oneshot::Sender<Result<String>>,
    },
    RespondTransfer {
        transfer_id: String,
        accept: bool,
        save_dir: Option<PathBuf>,
        reply: oneshot::Sender<Result<()>>,
    },
    CancelTransfer {
        transfer_id: String,
    },
    StartStream {
        device_id: String,
        kind: StreamKind,
        channels: Option<u8>,
        sample_rate: Option<u32>,
        width: Option<u32>,
        height: Option<u32>,
        reply: oneshot::Sender<Result<String>>,
    },
    StopStream {
        stream_id: String,
    },
    SendClipboard {
        text: String,
        reply: oneshot::Sender<Result<usize>>,
    },
    SetClipboardEnabled {
        device_id: String,
        enabled: bool,
        reply: oneshot::Sender<Result<()>>,
    },
    SetPermission {
        device_id: String,
        permission: u32,
        enabled: bool,
        reply: oneshot::Sender<Result<()>>,
    },
    SendNotification {
        app: String,
        app_name: String,
        title: String,
        body: String,
        reply: oneshot::Sender<Result<usize>>,
    },
    SetNotificationAppBlocked {
        app: String,
        blocked: bool,
        reply: oneshot::Sender<Result<()>>,
    },
    SendLock {
        device_id: String,
        pin: Option<String>,
        reply: oneshot::Sender<Result<()>>,
    },
    RespondLockRequest {
        accept: bool,
    },
    SetLockPin {
        pin: Option<String>,
        reply: oneshot::Sender<Result<()>>,
    },
    SetLockRequiresConfirmation {
        enabled: bool,
        reply: oneshot::Sender<Result<()>>,
    },
    SendFind {
        device_id: String,
        reply: oneshot::Sender<Result<()>>,
    },
    SendUrl {
        device_id: String,
        url: String,
        reply: oneshot::Sender<Result<()>>,
    },
    SetLocalStatus {
        status: Option<DeviceStatus>,
        reply: oneshot::Sender<Result<()>>,
    },
    ClearNotice,
    Shutdown {
        reply: oneshot::Sender<()>,
    },
}

/// What a non-trusted connection is currently doing.
#[derive(Clone, Debug)]
enum PendingKind {
    /// Outbound dial to a trusted device, or inbound from a trusted pin:
    /// waiting for `Hello` to confirm the device id.
    AwaitTrustedHello { device_id: String },
    /// Inbound connection from an unknown key while a pairing session is open.
    InboundUnknown,
    /// Host side of pairing: challenge sent, waiting for the joiner's decision.
    HostPairing {
        peer_id: String,
        peer_name: String,
        code: String,
        nonce: String,
        local: Option<bool>,
        peer: Option<bool>,
    },
    /// Joiner side of pairing.
    JoinPairing {
        expected_pin: Option<String>,
        payload_nonce: Option<String>,
        auto: bool,
        deadline: Instant,
        peer_id: Option<String>,
        peer_name: Option<String>,
        nonce: Option<String>,
        code: Option<String>,
        local: Option<bool>,
        peer: Option<bool>,
    },
}

struct PendingConn {
    id: u64,
    tx: mpsc::Sender<Message>,
    pin: String,
    addr: SocketAddr,
    inbound: bool,
    created: Instant,
    last_seen: Instant,
    hello: Option<Hello>,
    kind: PendingKind,
}

struct TrustedConn {
    conn_id: u64,
    tx: mpsc::Sender<Message>,
    addr: SocketAddr,
    /// Peer's listening port from its `Hello`, used to dial dedicated streams.
    listen_port: u16,
    /// Optional features advertised by the peer in its `Hello`.
    capabilities: u32,
    name: String,
    /// Latest battery/network status reported by the peer while connected.
    status: Option<DeviceStatus>,
    last_seen: Instant,
}

struct DiscoveredPeer {
    device_id: String,
    name: String,
    pin: String,
    addr: IpAddr,
    port: u16,
    seen_at: Instant,
}

struct HostSession {
    nonce: String,
    payload: String,
    expires_at: Instant,
}

/// Handle to a running mghub node. Cheap to hold; all methods message the
/// supervisor task and return immediately (the `async` ones await the
/// supervisor's acknowledgement).
pub struct Node {
    cmd_tx: mpsc::Sender<Command>,
    state_rx: watch::Receiver<NodeState>,
    media_dispatch: Arc<MediaDispatch>,
    media_sinks: Arc<MediaSinks>,
    supervisor: Mutex<Option<JoinHandle<()>>>,
}

impl Node {
    /// Load identity and trust store from `config.data_dir`, bind a listener
    /// and start discovery. Returns once the node is ready to accept peers.
    pub async fn start(config: NodeConfig) -> Result<Self> {
        std::fs::create_dir_all(&config.data_dir)?;
        let data_dir = config.data_dir.clone();

        let identity = Arc::new(DeviceIdentity::load_or_create(
            &config.data_dir,
            &config.device_name,
        )?);
        let trust = TrustStore::load(&config.data_dir.join("trust.json"))?;
        let settings = SettingsStore::load(&config.data_dir.join("settings.json"))?;

        let acceptor = TlsAcceptor::from(Arc::new(identity.server_config()?));
        let client_config = Arc::new(identity.client_config()?);

        let listener = bind_listener().await?;
        let listen_port = listener.local_addr()?.port();

        let (state_tx, state_rx) = watch::channel(NodeState {
            self_id: identity.device_id.clone(),
            self_name: identity.name.clone(),
            self_pin: identity.pin.clone(),
            listen_port,
            devices: trust
                .list()
                .iter()
                .map(|d| DeviceView {
                    id: d.id.clone(),
                    name: sanitize_display_name(&d.name),
                    pin: d.pin.clone(),
                    online: false,
                    address: None,
                    port: 0,
                    paired: true,
                    permissions: d.permissions,
                    status: None,
                })
                .collect(),
            nearby: Vec::new(),
            transfers: Vec::new(),
            clipboard: None,
            notification: None,
            lock_prompt: None,
            lock_request: None,
            find_request: None,
            open_url: None,
            streams: Vec::new(),
            self_status: None,
            blocked_notification_apps: settings.blocked_notification_apps().to_vec(),
            lock_requires_confirmation: settings.lock_requires_confirmation(),
            has_lock_pin: settings.has_lock_pin(),
            pairing: None,
            notice: None,
        });

        let (ev_tx, ev_rx) = EventTx::channel(engine_cfg::EVENT_CHANNEL_CAPACITY);
        let (cmd_tx, cmd_rx) = mpsc::channel(engine_cfg::COMMAND_CHANNEL_CAPACITY);

        // Shared admission control for inbound connections: global and per-IP
        // concurrency caps, handshake quotas, and early pin/pairing checks.
        let inbound_gate = InboundGate::new(trust.list().iter().map(|d| d.pin.clone()));

        // Accept loop: handshake every inbound connection and start its pump.
        {
            let ev_tx = ev_tx.clone();
            tokio::spawn(accept_loop(listener, acceptor, ev_tx, inbound_gate.clone()));
        }

        // mDNS discovery (optional): forward discovery events into the engine.
        let discovery = if config.enable_mdns {
            let (disc_tx, mut disc_rx) =
                mpsc::channel(engine_cfg::DISCOVERY_CHANNEL_CAPACITY);
            let forward_tx = ev_tx.clone();
            tokio::spawn(async move {
                while let Some(ev) = disc_rx.recv().await {
                    if !forward_tx.send(EngineEvent::Discovery(ev)).await {
                        break;
                    }
                }
            });
            Discovery::start(
                &identity.device_id,
                &identity.name,
                &identity.pin,
                listen_port,
                disc_tx,
            )
        } else {
            None
        };

        let media_dispatch = Arc::new(MediaDispatch::default());
        let media_sinks = Arc::new(MediaSinks::new());
        let supervisor = Supervisor {
            identity,
            trust,
            settings,
            data_dir,
            listen_port,
            state_tx,
            ev_tx,
            client_config,
            pending: HashMap::new(),
            trusted: HashMap::new(),
            discovered: HashMap::new(),
            transfers: TransferStore::new(),
            streams: StreamStore::new(),
            media_dispatch: media_dispatch.clone(),
            media_sinks: media_sinks.clone(),
            clipboard: ClipboardState::new(),
            notifications: NotificationState::new(),
            status: StatusState::new(),
            actions: ActionState::new(),
            host_session: None,
            active_host_conn: None,
            active_join_conn: None,
            notice: None,
            dial_attempts: HashMap::new(),
            dial_attempts_by_ip: HashMap::new(),
            inbound_gate,
            discovery,
            tick_count: 0,
        };
        let handle = tokio::spawn(supervisor.run(cmd_rx, ev_rx));

        Ok(Self {
            cmd_tx,
            state_rx,
            media_dispatch,
            media_sinks,
            supervisor: Mutex::new(Some(handle)),
        })
    }

    /// Latest state snapshot.
    pub fn state(&self) -> NodeState {
        self.state_rx.borrow().clone()
    }

    /// Subscribe to state changes (the initial value is the current state).
    pub fn subscribe(&self) -> watch::Receiver<NodeState> {
        self.state_rx.clone()
    }

    /// Start a pairing session as host. Returns the `mghub://pair?...` URI to
    /// display as a QR code; the session expires after 60 seconds.
    pub async fn begin_pairing(&self) -> Result<String> {
        let (reply, rx) = oneshot::channel();
        self.send(Command::BeginPairing { reply }).await?;
        rx.await.map_err(|_| stopped())?
    }

    /// Cancel any host or join pairing interaction in progress.
    pub fn cancel_pairing(&self) {
        self.send_now(Command::CancelPairing);
    }

    /// Answer a pairing prompt: on the host this accepts/rejects the incoming
    /// request; on the joiner it confirms/rejects the SAS code.
    pub fn confirm_pairing(&self, accept: bool) {
        self.send_now(Command::ConfirmPairing { accept });
    }

    /// Join a host using a scanned or pasted pairing URI.
    pub async fn pair_with_payload(&self, payload: &str) -> Result<()> {
        let (reply, rx) = oneshot::channel();
        self.send(Command::PairWithPayload {
            payload: payload.to_string(),
            reply,
        })
        .await?;
        rx.await.map_err(|_| stopped())?
    }

    /// Join a host without a QR code: dial `host:port` and compare the code.
    pub async fn pair_manual(&self, addr: &str) -> Result<()> {
        let (reply, rx) = oneshot::channel();
        self.send(Command::PairManual {
            addr: addr.to_string(),
            reply,
        })
        .await?;
        rx.await.map_err(|_| stopped())?
    }

    /// Remove a paired device from the trust store and drop its connection.
    pub fn forget_device(&self, device_id: &str) {
        self.send_now(Command::ForgetDevice {
            device_id: device_id.to_string(),
        });
    }

    /// Dismiss the current notice.
    pub fn clear_notice(&self) {
        self.send_now(Command::ClearNotice);
    }

    /// Cancel a pending or active transfer and tell the peer.
    pub fn cancel_transfer(&self, transfer_id: &str) {
        self.send_now(Command::CancelTransfer {
            transfer_id: transfer_id.to_string(),
        });
    }

    /// Offer a local file to a paired, online device. Returns the new transfer
    /// id immediately; the receiver's acceptance arrives as a state update.
    pub async fn send_file(&self, device_id: &str, path: &Path) -> Result<String> {
        let (reply, rx) = oneshot::channel();
        self.send(Command::SendFile {
            device_id: device_id.to_string(),
            path: path.to_path_buf(),
            reply,
        })
        .await?;
        rx.await.map_err(|_| stopped())?
    }

    /// Accept or decline a pending incoming file offer. On acceptance
    /// `save_dir` is the destination folder; `None` uses `<data_dir>/incoming`.
    pub async fn respond_transfer(
        &self,
        transfer_id: &str,
        accept: bool,
        save_dir: Option<PathBuf>,
    ) -> Result<()> {
        let (reply, rx) = oneshot::channel();
        self.send(Command::RespondTransfer {
            transfer_id: transfer_id.to_string(),
            accept,
            save_dir,
            reply,
        })
        .await?;
        rx.await.map_err(|_| stopped())?
    }

    /// Validate and broadcast clipboard text to all paired online peers.
    /// Returns the number of peer connections it was queued on. Receivers
    /// apply their own per-peer clipboard permission.
    pub async fn send_clipboard(&self, text: &str) -> Result<usize> {
        let (reply, rx) = oneshot::channel();
        self.send(Command::SendClipboard {
            text: text.to_string(),
            reply,
        })
        .await?;
        rx.await.map_err(|_| stopped())?
    }

    /// Opt a paired device in or out of clipboard sync. Persisted in the
    /// trust store and enforced for incoming clipboard messages.
    pub async fn set_clipboard_enabled(&self, device_id: &str, enabled: bool) -> Result<()> {
        let (reply, rx) = oneshot::channel();
        self.send(Command::SetClipboardEnabled {
            device_id: device_id.to_string(),
            enabled,
            reply,
        })
        .await?;
        rx.await.map_err(|_| stopped())?
    }

    /// Grant or revoke any known feature permission for one paired device.
    pub async fn set_permission(
        &self,
        device_id: &str,
        permission: u32,
        enabled: bool,
    ) -> Result<()> {
        let (reply, rx) = oneshot::channel();
        self.send(Command::SetPermission {
            device_id: device_id.to_string(),
            permission,
            enabled,
            reply,
        })
        .await?;
        rx.await.map_err(|_| stopped())?
    }

    // ----- notifications ---------------------------------------------------

    /// Validate, filter and broadcast a notification to paired online peers.
    pub async fn send_notification(
        &self,
        app: &str,
        app_name: &str,
        title: &str,
        body: &str,
    ) -> Result<usize> {
        let (reply, rx) = oneshot::channel();
        self.send(Command::SendNotification {
            app: app.to_string(),
            app_name: app_name.to_string(),
            title: title.to_string(),
            body: body.to_string(),
            reply,
        })
        .await?;
        rx.await.map_err(|_| stopped())?
    }

    /// Block or unblock a sender-side app identifier from forwarding.
    pub async fn set_notification_app_blocked(&self, app: &str, blocked: bool) -> Result<()> {
        let (reply, rx) = oneshot::channel();
        self.send(Command::SetNotificationAppBlocked {
            app: app.to_string(),
            blocked,
            reply,
        })
        .await?;
        rx.await.map_err(|_| stopped())?
    }

    // ----- remote lock / find / open URL ----------------------------------

    /// Ask a paired online device to lock its screen, optionally with its PIN.
    pub async fn send_lock(&self, device_id: &str, pin: Option<&str>) -> Result<()> {
        let (reply, rx) = oneshot::channel();
        self.send(Command::SendLock {
            device_id: device_id.to_string(),
            pin: pin.map(str::to_string),
            reply,
        })
        .await?;
        rx.await.map_err(|_| stopped())?
    }

    /// Approve or decline a remote lock waiting for local confirmation.
    pub fn respond_lock_request(&self, accept: bool) {
        self.send_now(Command::RespondLockRequest { accept });
    }

    /// Configure the optional PIN required for incoming remote lock commands.
    pub async fn set_lock_pin(&self, pin: Option<&str>) -> Result<()> {
        let (reply, rx) = oneshot::channel();
        self.send(Command::SetLockPin {
            pin: pin.map(str::to_string),
            reply,
        })
        .await?;
        rx.await.map_err(|_| stopped())?
    }

    /// Require local confirmation before executing an incoming remote lock.
    pub async fn set_lock_requires_confirmation(&self, enabled: bool) -> Result<()> {
        let (reply, rx) = oneshot::channel();
        self.send(Command::SetLockRequiresConfirmation { enabled, reply })
            .await?;
        rx.await.map_err(|_| stopped())?
    }

    /// Ask a paired online device to ring / show a full-screen alert.
    pub async fn send_find(&self, device_id: &str) -> Result<()> {
        let (reply, rx) = oneshot::channel();
        self.send(Command::SendFind {
            device_id: device_id.to_string(),
            reply,
        })
        .await?;
        rx.await.map_err(|_| stopped())?
    }

    /// Ask a paired online device to open an HTTP(S) URL.
    pub async fn send_url(&self, device_id: &str, url: &str) -> Result<()> {
        let (reply, rx) = oneshot::channel();
        self.send(Command::SendUrl {
            device_id: device_id.to_string(),
            url: url.to_string(),
            reply,
        })
        .await?;
        rx.await.map_err(|_| stopped())?
    }

    /// Publish this device's battery/network status to online paired peers.
    pub async fn set_local_status(&self, status: Option<DeviceStatus>) -> Result<()> {
        let (reply, rx) = oneshot::channel();
        self.send(Command::SetLocalStatus { status, reply })
            .await?;
        rx.await.map_err(|_| stopped())?
    }

    /// Request a one-way media stream to a paired online device. Returns the
    /// new stream id immediately; the peer's acceptance arrives as a state update.
    pub async fn start_stream(
        &self,
        device_id: &str,
        kind: StreamKind,
        channels: Option<u8>,
        sample_rate: Option<u32>,
        width: Option<u32>,
        height: Option<u32>,
    ) -> Result<String> {
        let (reply, rx) = oneshot::channel();
        self.send(Command::StartStream {
            device_id: device_id.to_string(),
            kind,
            channels,
            sample_rate,
            width,
            height,
            reply,
        })
        .await?;
        rx.await.map_err(|_| stopped())?
    }

    /// Stop an active or pending stream and notify the peer.
    pub fn stop_stream(&self, stream_id: &str) {
        self.send_now(Command::StopStream {
            stream_id: stream_id.to_string(),
        });
    }

    /// Queue one captured media frame for an active outgoing stream.
    pub fn send_media_frame(&self, stream_id: &str, frame: MediaFrame) -> Result<()> {
        self.media_sinks.send(stream_id, frame)
    }

    /// Install the platform adapter that plays decoded audio / renders video.
    pub fn set_media_listener(&self, listener: Arc<dyn MediaListener>) {
        self.media_dispatch.set_listener(listener);
    }

    /// Stop the node: closes all connections and shuts discovery down.
    /// Idempotent; further calls after the first do nothing.
    pub async fn shutdown(&self) {
        let (reply, rx) = oneshot::channel();
        if self.cmd_tx.send(Command::Shutdown { reply }).await.is_ok() {
            let _ = rx.await;
        }
        if let Some(handle) = self.supervisor.lock().await.take() {
            let _ = handle.await;
        }
    }

    async fn send(&self, cmd: Command) -> Result<()> {
        self.cmd_tx.send(cmd).await.map_err(|_| stopped())
    }

    /// Best-effort non-blocking command enqueue for synchronous UI methods.
    fn send_now(&self, cmd: Command) {
        if self.cmd_tx.try_send(cmd).is_err() {
            tracing::debug!("command queue is full or node stopped; dropping command");
        }
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        // If the handle is dropped without shutdown, abort the supervisor.
        if let Ok(mut guard) = self.supervisor.try_lock() {
            if let Some(handle) = guard.take() {
                handle.abort();
            }
        }
    }
}

fn stopped() -> Error {
    Error::Internal("node stopped".into())
}

// ---------------------------------------------------------------------------
// Connection pumps
// ---------------------------------------------------------------------------

/// Result of admitting an inbound connection before any TLS work starts.
struct InboundPermit {
    gate: Arc<InboundGate>,
    ip: IpAddr,
    _slot: OwnedSemaphorePermit,
}

impl Drop for InboundPermit {
    fn drop(&mut self) {
        let mut state = self.gate.state.lock().unwrap_or_else(|e| e.into_inner());
        let remove = if let Some(active) = state.active_per_ip.get_mut(&self.ip) {
            *active = active.saturating_sub(1);
            *active == 0
        } else {
            false
        };
        if remove {
            state.active_per_ip.remove(&self.ip);
        }
    }
}

struct InboundGateState {
    active_per_ip: HashMap<IpAddr, usize>,
    accepted_per_ip: HashMap<IpAddr, VecDeque<Instant>>,
    unknown_per_ip: HashMap<IpAddr, VecDeque<Instant>>,
    trusted_pins: HashSet<String>,
}

/// Shared admission control for inbound connections. The accept loop consults
/// it synchronously after `accept()` so hostile peers cannot spawn unbounded
/// handshake tasks, and the supervisor updates its pairing/trust state.
struct InboundGate {
    slots: Arc<Semaphore>,
    pairing_active: AtomicBool,
    state: std::sync::Mutex<InboundGateState>,
}

impl InboundGate {
    fn new(trusted_pins: impl IntoIterator<Item = String>) -> Arc<Self> {
        Arc::new(Self {
            slots: Arc::new(Semaphore::new(engine_cfg::MAX_INBOUND_CONNECTIONS)),
            pairing_active: AtomicBool::new(false),
            state: std::sync::Mutex::new(InboundGateState {
                active_per_ip: HashMap::new(),
                accepted_per_ip: HashMap::new(),
                unknown_per_ip: HashMap::new(),
                trusted_pins: trusted_pins.into_iter().collect(),
            }),
        })
    }

    /// Admit one inbound connection from `ip`, or return `None` immediately if
    /// the global cap, per-IP concurrency cap, or per-IP handshake quota is hit.
    fn try_admit(self: &Arc<Self>, ip: IpAddr) -> Option<InboundPermit> {
        let slot = self.slots.clone().try_acquire_owned().ok()?;
        let now = Instant::now();
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());

        let active = state.active_per_ip.get(&ip).copied().unwrap_or(0);
        if active >= MAX_INBOUND_CONNECTIONS_PER_IP {
            return None;
        }

        let mut recent = state.accepted_per_ip.remove(&ip).unwrap_or_default();
        while recent
            .front()
            .is_some_and(|t| now.duration_since(*t) >= RATE_LIMIT_WINDOW)
        {
            recent.pop_front();
        }
        if recent.len() >= MAX_INBOUND_HANDSHAKES_PER_IP {
            state.accepted_per_ip.insert(ip, recent);
            return None;
        }
        recent.push_back(now);
        state.accepted_per_ip.insert(ip, recent);
        state.active_per_ip.insert(ip, active + 1);

        Some(InboundPermit {
            gate: self.clone(),
            ip,
            _slot: slot,
        })
    }

    /// Count one unknown-key handshake from `ip` against the pairing
    /// brute-force quota.
    fn allow_unknown(&self, ip: IpAddr) -> bool {
        let now = Instant::now();
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let recent = state.unknown_per_ip.entry(ip).or_default();
        while recent
            .front()
            .is_some_and(|t| now.duration_since(*t) >= RATE_LIMIT_WINDOW)
        {
            recent.pop_front();
        }
        if recent.len() >= RATE_LIMIT_MAX {
            return false;
        }
        recent.push_back(now);
        true
    }

    fn is_trusted_pin(&self, pin: &str) -> bool {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.trusted_pins.contains(pin)
    }

    fn replace_trusted_pins(&self, pins: impl IntoIterator<Item = String>) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.trusted_pins = pins.into_iter().collect();
    }

    fn set_pairing_active(&self, active: bool) {
        self.pairing_active.store(active, Ordering::Release);
    }

    fn is_pairing_active(&self) -> bool {
        self.pairing_active.load(Ordering::Acquire)
    }

    /// Drop expired rate-limit entries so the per-IP maps stay bounded over time.
    fn prune(&self, now: Instant) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        for recent in state.accepted_per_ip.values_mut() {
            while recent
                .front()
                .is_some_and(|t| now.duration_since(*t) >= RATE_LIMIT_WINDOW)
            {
                recent.pop_front();
            }
        }
        state.accepted_per_ip.retain(|_, recent| !recent.is_empty());
        for recent in state.unknown_per_ip.values_mut() {
            while recent
                .front()
                .is_some_and(|t| now.duration_since(*t) >= RATE_LIMIT_WINDOW)
            {
                recent.pop_front();
            }
        }
        state.unknown_per_ip.retain(|_, recent| !recent.is_empty());
    }
}

/// Spawn the read/write pump for a freshly handshaken connection and report it
/// to the supervisor. `initial` is a message already read before handing the
/// stream over (inbound control connections pre-read `Hello` to tell them apart
/// from transfer data connections). The returned sender is how the supervisor
/// writes to it; dropping all senders closes the connection.
fn spawn_connection(
    conn: SecureConnection,
    inbound: bool,
    purpose: Option<DialPurpose>,
    initial: Option<Message>,
    ev_tx: EventTx,
    inbound_permit: Option<InboundPermit>,
) -> mpsc::Sender<Message> {
    let conn_id = NEXT_CONN_ID.fetch_add(1, Ordering::Relaxed);
    let (tx, mut rx) = mpsc::channel(engine_cfg::CONNECTION_OUTGOING_CAPACITY);
    let task_tx = tx.clone();
    let addr = conn.remote_addr;
    let pin = conn.peer_pin.clone();

    tokio::spawn(async move {
        let _inbound_permit = inbound_permit;
        let event_budget = Arc::new(Semaphore::new(
            engine_cfg::CONNECTION_EVENT_QUEUE_CAPACITY,
        ));
        // Report the connection first so the supervisor always sees ConnOpened
        // before anything the pump reads (both come from this task, in order).
        let opened = EngineEvent::ConnOpened {
            conn_id,
            pin,
            addr,
            inbound,
            purpose,
            tx: task_tx,
        };
        if !ev_tx.send(opened).await {
            return;
        }
        if let Some(initial) = initial {
            if !ev_tx
                .send_with_budget(EngineEvent::ConnMessage { conn_id, msg: initial }, &event_budget)
                .await
            {
                return;
            }
        }

        let (mut reader, mut writer) = tokio::io::split(conn);
        let read_loop = async {
            let mut limiter = ConnectionRateLimiter::new(Instant::now());
            loop {
                match read_message_with_len(&mut reader).await {
                    Ok((msg, frame_len)) => {
                        if !limiter.allow(Instant::now(), &msg, frame_len) {
                            tracing::debug!(
                                "closing conn {conn_id}: inbound message rate limit exceeded"
                            );
                            break;
                        }
                        if !ev_tx
                            .send_with_budget(
                                EngineEvent::ConnMessage { conn_id, msg },
                                &event_budget,
                            )
                            .await
                        {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        };
        let write_loop = async {
            while let Some(msg) = rx.recv().await {
                match write_control_message(&mut writer, &msg, CONNECTION_WRITE_TIMEOUT).await {
                    Ok(()) => {}
                    Err(Error::Timeout) => {
                        tracing::debug!("conn {conn_id} write timed out");
                        break;
                    }
                    Err(e) => {
                        tracing::debug!("conn {conn_id} write failed: {e}");
                        break;
                    }
                }
            }
        };
        tokio::select! {
            _ = read_loop => {}
            _ = write_loop => {}
        }
        let _ = ev_tx.send(EngineEvent::ConnClosed { conn_id }).await;
    });

    tx
}

/// Accept inbound TCP connections forever, enforcing admission limits before
/// spawning any TLS handshake work.
async fn accept_loop(
    listener: TcpListener,
    acceptor: TlsAcceptor,
    ev_tx: EventTx,
    gate: Arc<InboundGate>,
) {
    loop {
        let (tcp, addr) = match listener.accept().await {
            Ok(pair) => pair,
            Err(e) => {
                // Typically EMFILE/ENFILE; back off briefly instead of spinning.
                tracing::warn!("accept failed: {e}");
                tokio::time::sleep(engine_cfg::ACCEPT_ERROR_BACKOFF).await;
                continue;
            }
        };
        let Some(permit) = gate.try_admit(addr.ip()) else {
            tracing::debug!("inbound connection from {} rejected by admission limits", addr.ip());
            drop(tcp);
            continue;
        };
        let acceptor = acceptor.clone();
        let ev_tx = ev_tx.clone();
        let gate = gate.clone();
        tokio::spawn(async move {
            match timeout(INBOUND_HANDSHAKE_TIMEOUT, transport::accept(&acceptor, tcp)).await {
                Ok(Ok(mut conn)) => {
                    // Pin lookup happens immediately after the TLS handshake,
                    // before the first application frame is read. Unknown keys
                    // are rejected unless a pairing session is open and they
                    // remain within the per-IP pairing quota.
                    let trusted = gate.is_trusted_pin(&conn.peer_pin);
                    if !trusted {
                        if !gate.is_pairing_active() {
                            tracing::debug!(
                                "inbound connection from {addr}: unknown key while no pairing session is active"
                            );
                            return;
                        }
                        if !gate.allow_unknown(addr.ip()) {
                            tracing::debug!(
                                "inbound connection from {addr}: pairing attempt rate limit exceeded"
                            );
                            return;
                        }
                    }
                    let first_frame_timeout = if trusted {
                        INBOUND_HANDSHAKE_TIMEOUT
                    } else {
                        UNTRUSTED_HANDSHAKE_TIMEOUT
                    };
                    // Every inbound connection identifies itself with its first
                    // frame: `Hello` starts a control connection, `TransferOpen`
                    // claims a dedicated file-data transfer connection.
                    match timeout(first_frame_timeout, read_message(&mut conn)).await {
                        Ok(Ok(Message::Hello(hello))) => {
                            let _tx = spawn_connection(
                                conn,
                                true,
                                None,
                                Some(Message::Hello(hello)),
                                ev_tx,
                                Some(permit),
                            );
                        }
                        Ok(Ok(Message::TransferOpen(open))) => {
                            let _ = ev_tx
                                .send(EngineEvent::TransferData {
                                    transfer_id: open.transfer_id,
                                    conn,
                                })
                                .await;
                        }
                        Ok(Ok(Message::StreamOpen(open))) => {
                            let _ = ev_tx
                                .send(EngineEvent::StreamData {
                                    stream_id: open.stream_id,
                                    conn,
                                })
                                .await;
                        }
                        Ok(Ok(_)) => {
                            tracing::debug!("inbound connection from {addr}: unexpected first message")
                        }
                        Ok(Err(e)) => {
                            tracing::debug!("inbound first frame from {addr} failed: {e}")
                        }
                        Err(_) => tracing::debug!("inbound first frame from {addr} timed out"),
                    }
                }
                Ok(Err(e)) => tracing::debug!("inbound handshake from {addr} failed: {e}"),
                Err(_) => tracing::debug!("inbound handshake from {addr} timed out"),
            }
        });
    }
}

/// Dial a peer in the background. `reply` (if any) is resolved as soon as the
/// TLS connection is up, or with the dial error.
fn spawn_dial(
    client_config: Arc<ClientConfig>,
    addr: SocketAddr,
    purpose: DialPurpose,
    ev_tx: EventTx,
    reply: Option<oneshot::Sender<Result<()>>>,
) {
    tokio::spawn(async move {
        let outcome = match timeout(HANDSHAKE_TIMEOUT, transport::connect(&client_config, addr)).await {
            Ok(Ok(conn)) => {
                let _tx = spawn_connection(conn, false, Some(purpose), None, ev_tx, None);
                if let Some(reply) = reply {
                    let _ = reply.send(Ok(()));
                }
                return;
            }
            Ok(Err(e)) => e,
            Err(_) => Error::Timeout,
        };
        tracing::debug!("dial to {addr} failed: {outcome}");
        let pairing = matches!(purpose, DialPurpose::Pair { .. });
        let _ = ev_tx
            .send(EngineEvent::DialFailed {
                device_id: purpose.trusted_device(),
                pairing,
                addr,
                error: outcome.to_string(),
            })
            .await;
        if let Some(reply) = reply {
            let _ = reply.send(Err(outcome));
        }
    });
}

// ---------------------------------------------------------------------------
// Supervisor
// ---------------------------------------------------------------------------

struct Supervisor {
    identity: Arc<DeviceIdentity>,
    trust: TrustStore,
    /// Persisted local settings (notification filter, remote lock policy).
    settings: SettingsStore,
    /// Node data directory (default destination for received files).
    data_dir: PathBuf,
    listen_port: u16,
    state_tx: watch::Sender<NodeState>,
    ev_tx: EventTx,
    client_config: Arc<ClientConfig>,
    /// Connections that are not trusted (yet), keyed by connection id.
    pending: HashMap<u64, PendingConn>,
    /// Authenticated control connections, keyed by peer device id.
    trusted: HashMap<String, TrustedConn>,
    /// Devices currently announced over mDNS, keyed by device id.
    discovered: HashMap<String, DiscoveredPeer>,
    /// File transfers (pending, active and recently finished).
    transfers: TransferStore,
    /// Latest received clipboard text and echo-suppression state.
    clipboard: ClipboardState,
    /// Latest accepted notification and revision.
    notifications: NotificationState,
    /// Local presence status and last-pushed snapshot.
    status: StatusState,
    /// Incoming/approved lock, find and open-URL events.
    actions: ActionState,
    host_session: Option<HostSession>,
    active_host_conn: Option<u64>,
    active_join_conn: Option<u64>,
    notice: Option<(String, Instant)>,
    /// Last automatic dial time per device id (throttles redials).
    dial_attempts: HashMap<String, Instant>,
    /// Last automatic dial time per destination IP (caps discovery-triggered dials).
    dial_attempts_by_ip: HashMap<IpAddr, Instant>,
    /// Shared inbound admission control enforced by the accept loop.
    inbound_gate: Arc<InboundGate>,
    discovery: Option<Discovery>,
    tick_count: u32,
    /// Media streaming state.
    streams: StreamStore,
    media_dispatch: Arc<MediaDispatch>,
    media_sinks: Arc<MediaSinks>,
}

impl Supervisor {
    async fn run(
        mut self,
        mut cmd_rx: mpsc::Receiver<Command>,
        mut ev_rx: mpsc::Receiver<QueuedEvent>,
    ) {
        let mut tick = tokio::time::interval(engine_cfg::TICK_INTERVAL);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        loop {
            tokio::select! {
                cmd = cmd_rx.recv() => match cmd {
                    Some(Command::Shutdown { reply }) => {
                        let _ = reply.send(());
                        break;
                    }
                    Some(cmd) => self.handle_command(cmd).await,
                    None => break,
                },
                ev = ev_rx.recv() => match ev {
                    Some(ev) => {
                        let QueuedEvent { event, _permit } = ev;
                        self.handle_event(event);
                        drop(_permit);
                    }
                    None => break,
                },
                _ = tick.tick() => self.on_tick(),
            }
        }

        // Dropping the writer senders closes every connection; abort any
        // running transfer tasks and shut the mDNS daemon down.
        self.pending.clear();
        self.trusted.clear();
        self.transfers.cancel_all();
        self.cancel_streams();
        self.discovery.take();
    }

    // ----- state publishing ------------------------------------------------

    fn build_state(&self) -> NodeState {
        let devices = self
            .trust
            .list()
            .iter()
            .map(|d| {
                let conn = self.trusted.get(&d.id);
                let discovered = self.discovered.get(&d.id);
                DeviceView {
                    id: d.id.clone(),
                    name: sanitize_display_name(
                        conn.map(|c| c.name.as_str()).unwrap_or(d.name.as_str()),
                    ),
                    pin: d.pin.clone(),
                    online: conn.is_some(),
                    address: conn
                        .map(|c| c.addr.ip().to_string())
                        .or_else(|| discovered.map(|p| p.addr.to_string())),
                    port: discovered.map(|p| p.port).unwrap_or(0),
                    paired: true,
                    permissions: d.permissions,
                    status: conn.and_then(|c| c.status.clone()),
                }
            })
            .collect();

        let mut nearby: Vec<DeviceView> = self
            .discovered
            .values()
            .filter(|p| self.trust.get_by_id(&p.device_id).is_none())
            .map(|p| DeviceView {
                id: p.device_id.clone(),
                name: sanitize_display_name(&p.name),
                pin: p.pin.clone(),
                online: true,
                address: Some(p.addr.to_string()),
                port: p.port,
                paired: false,
                permissions: 0,
                status: None,
            })
            .collect();
        nearby.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));

        NodeState {
            self_id: self.identity.device_id.clone(),
            self_name: self.identity.name.clone(),
            self_pin: self.identity.pin.clone(),
            listen_port: self.listen_port,
            devices,
            nearby,
            transfers: self.transfers.views(),
            streams: self.streams.views(),
            clipboard: self.clipboard.view(),
            notification: self.notifications.view(),
            lock_prompt: self.actions.lock_prompt(),
            lock_request: self.actions.lock_request(),
            find_request: self.actions.find_request(),
            open_url: self.actions.open_url(),
            self_status: self.status.local_view(),
            blocked_notification_apps: self.settings.blocked_notification_apps().to_vec(),
            lock_requires_confirmation: self.settings.lock_requires_confirmation(),
            has_lock_pin: self.settings.has_lock_pin(),
            pairing: self.pairing_ui(),
            notice: self.notice.as_ref().map(|(msg, _)| msg.clone()),
        }
    }

    /// Pairing UI is derived entirely from live session/pending state.
    fn pairing_ui(&self) -> Option<PairingUi> {
        if let Some(session) = &self.host_session {
            if let Some(conn) = self.active_host_conn.and_then(|id| self.pending.get(&id)) {
                if let PendingKind::HostPairing {
                    peer_id,
                    peer_name,
                    code,
                    ..
                } = &conn.kind
                {
                    return Some(PairingUi::Incoming {
                        peer_id: peer_id.clone(),
                        peer_name: sanitize_display_name(peer_name),
                        code: code.clone(),
                    });
                }
            }
            let remaining = session
                .expires_at
                .saturating_duration_since(Instant::now())
                .as_secs() as u32;
            return Some(PairingUi::Offer {
                payload: session.payload.clone(),
                expires_in: remaining,
            });
        }

        if let Some(conn) = self.active_join_conn.and_then(|id| self.pending.get(&id)) {
            if let PendingKind::JoinPairing {
                peer_id: Some(peer_id),
                peer_name: Some(peer_name),
                code: Some(code),
                local,
                ..
            } = &conn.kind
            {
                return Some(PairingUi::Joining {
                    peer_id: peer_id.clone(),
                    peer_name: peer_name.clone(),
                    code: code.clone(),
                    can_confirm: local.is_none(),
                });
            }
        }
        None
    }

    fn publish(&self) {
        let _ = self.state_tx.send(self.build_state());
    }

    /// Set a transient user-facing notice and publish.
    fn warn(&mut self, message: impl Into<String>) {
        self.notice = Some((message.into(), Instant::now() + NOTICE_TTL));
        self.publish();
    }

    /// Replace the host pairing session and keep the accept loop's early
    /// unknown-peer gate in sync.
    fn set_host_session(&mut self, session: Option<HostSession>) {
        self.host_session = session;
        self.inbound_gate
            .set_pairing_active(self.host_session.is_some());
    }

    /// Refresh the accept loop's trusted pin set after a trust-store change.
    fn refresh_trusted_pins(&self) {
        self.inbound_gate
            .replace_trusted_pins(self.trust.list().iter().map(|d| d.pin.clone()));
    }

    // ----- shared command helpers -----------------------------------------

    /// Send one message to every currently connected trusted peer. Returns
    /// how many control connections accepted it.
    pub(super) fn broadcast_to_trusted(&self, message: &Message) -> usize {
        let mut sent = 0usize;
        for conn in self.trusted.values() {
            match conn.tx.try_send(message.clone()) {
                Ok(()) => sent += 1,
                Err(mpsc::error::TrySendError::Full(_)) => {
                    tracing::debug!("control queue full; skipping broadcast message");
                }
                Err(mpsc::error::TrySendError::Closed(_)) => {}
            }
        }
        sent
    }

    /// Queue one message on a specific online trusted peer.
    pub(super) fn send_to_trusted(&self, device_id: &str, message: &Message) -> Result<()> {
        let Some(conn) = self.trusted.get(device_id) else {
            return Err(Error::InvalidInput("device is not online".into()));
        };
        try_send_control(&conn.tx, message.clone())
    }

    /// Whether the peer's live trust record grants `permission` on this device.
    pub(super) fn peer_has_permission(&self, peer_id: &str, permission: u32) -> bool {
        self.trust
            .get_by_id(peer_id)
            .is_some_and(|record| record.permissions & permission != 0)
    }

    /// Grant/revoke one known permission bit, persisted in the trust store.
    pub(super) fn set_permission(
        &mut self,
        device_id: &str,
        permission: u32,
        enabled: bool,
    ) -> Result<()> {
        if permission == 0 || permission & !PERM_ALL != 0 {
            return Err(Error::InvalidInput("unknown permission".into()));
        }
        if self.trust.set_permission(device_id, permission, enabled)? {
            self.publish();
        }
        Ok(())
    }

    // ----- commands --------------------------------------------------------

    async fn handle_command(&mut self, cmd: Command) {
        match cmd {
            Command::BeginPairing { reply } => {
                // A new session replaces any pairing interaction in progress.
                self.abort_pairing();
                let session = self.new_host_session();
                let uri = session.payload.clone();
                self.set_host_session(Some(session));
                let _ = reply.send(Ok(uri));
                self.publish();
            }
            Command::CancelPairing => {
                self.abort_pairing();
                self.notice = None;
                self.publish();
            }
            Command::ConfirmPairing { accept } => self.confirm_pairing(accept),
            Command::PairWithPayload { payload, reply } => {
                let result = self.start_pair_with_payload(&payload).await;
                let _ = reply.send(result);
            }
            Command::PairManual { addr, reply } => {
                let result = self.start_pair_manual(&addr).await;
                let _ = reply.send(result);
            }
            Command::ForgetDevice { device_id } => {
                if let Err(e) = self.trust.remove(&device_id) {
                    self.warn(format!("Could not update trust store: {e}"));
                    return;
                }
                self.refresh_trusted_pins();
                // Cancel local transfers/streams and tell the peer before
                // dropping its control connection.
                self.cancel_transfers_for_peer(&device_id, "Device forgotten", true);
                self.stop_streams_for_peer(
                    &device_id,
                    StreamStatus::Ended,
                    Some("Device forgotten"),
                    true,
                );
                // Dropping the sender closes the control connection.
                self.trusted.remove(&device_id);
                self.publish();
            }
            Command::SendFile {
                device_id,
                path,
                reply,
            } => {
                let result = self.start_send_file(&device_id, path);
                let _ = reply.send(result);
            }
            Command::RespondTransfer {
                transfer_id,
                accept,
                save_dir,
                reply,
            } => {
                let result = self.respond_transfer(&transfer_id, accept, save_dir);
                let _ = reply.send(result);
            }
            Command::CancelTransfer { transfer_id } => {
                self.cancel_transfer_with_reason(&transfer_id, "Cancelled", true, None);
            }
            Command::SendClipboard { text, reply } => {
                let result = self.send_clipboard(text);
                let _ = reply.send(result);
            }
            Command::SetClipboardEnabled {
                device_id,
                enabled,
                reply,
            } => {
                let result = self.set_clipboard_enabled(&device_id, enabled);
                let _ = reply.send(result);
            }
            Command::SetPermission {
                device_id,
                permission,
                enabled,
                reply,
            } => {
                let result = self.set_permission(&device_id, permission, enabled);
                let _ = reply.send(result);
            }
            Command::SendNotification {
                app,
                app_name,
                title,
                body,
                reply,
            } => {
                let result = self.send_notification(app, app_name, title, body);
                let _ = reply.send(result);
            }
            Command::SetNotificationAppBlocked { app, blocked, reply } => {
                let result = self.set_notification_app_blocked(&app, blocked);
                let _ = reply.send(result);
            }
            Command::SendLock {
                device_id,
                pin,
                reply,
            } => {
                let result = self.send_lock(&device_id, pin);
                let _ = reply.send(result);
            }
            Command::RespondLockRequest { accept } => self.respond_lock_request(accept),
            Command::SetLockPin { pin, reply } => {
                let result = self.set_lock_pin(pin);
                let _ = reply.send(result);
            }
            Command::SetLockRequiresConfirmation { enabled, reply } => {
                let result = self.set_lock_requires_confirmation(enabled);
                let _ = reply.send(result);
            }
            Command::SendFind { device_id, reply } => {
                let result = self.send_find(&device_id);
                let _ = reply.send(result);
            }
            Command::SendUrl {
                device_id,
                url,
                reply,
            } => {
                let result = self.send_url(&device_id, &url);
                let _ = reply.send(result);
            }
            Command::SetLocalStatus { status, reply } => {
                let result = self.set_local_status(status);
                let _ = reply.send(result);
            }
            Command::ClearNotice => {
                self.notice = None;
                self.publish();
            }
            Command::StartStream {
                device_id,
                kind,
                channels,
                sample_rate,
                width,
                height,
                reply,
            } => {
                let result = self.start_stream(
                    &device_id,
                    kind,
                    channels,
                    sample_rate,
                    width,
                    height,
                );
                let _ = reply.send(result);
            }
            Command::StopStream { stream_id } => {
                self.stop_stream_with_reason(&stream_id, true);
            }
            Command::Shutdown { .. } => {}
        }
    }

    fn new_host_session(&self) -> HostSession {
        let nonce = new_nonce();
        let payload = PairingPayload {
            device_id: self.identity.device_id.clone(),
            pin: self.identity.pin.clone(),
            nonce: nonce.clone(),
            host: best_local_ipv4().map(|ip| ip.to_string()),
            port: self.listen_port,
            name: self.identity.name.clone(),
        };
        HostSession {
            nonce,
            payload: payload.to_uri(),
            expires_at: Instant::now() + PAIRING_WINDOW,
        }
    }

    /// Cancel any pairing session / pending pairing connections.
    fn abort_pairing(&mut self) {
        self.set_host_session(None);
        self.close_host_pending();
        if let Some(id) = self.active_join_conn.take() {
            self.pending.remove(&id);
        }
    }

    /// Close pending connections that belong to the host side of pairing.
    fn close_host_pending(&mut self) {
        let ids: Vec<u64> = self
            .pending
            .iter()
            .filter(|(_, c)| {
                matches!(
                    c.kind,
                    PendingKind::HostPairing { .. } | PendingKind::InboundUnknown
                )
            })
            .map(|(id, _)| *id)
            .collect();
        for id in ids {
            self.pending.remove(&id);
        }
        self.active_host_conn = None;
    }

    async fn start_pair_with_payload(&mut self, payload_uri: &str) -> Result<()> {
        let payload = PairingPayload::parse(payload_uri)?;
        if payload.device_id == self.identity.device_id || payload.pin == self.identity.pin {
            return Err(Error::InvalidInput("cannot pair a device with itself".into()));
        }
        // The QR normally carries the address; if it does not, fall back to
        // a matching device seen over mDNS.
        let target = match &payload.host {
            Some(host) => (host.clone(), payload.port),
            None => self
                .discovered
                .values()
                .find(|p| p.device_id == payload.device_id && p.pin == payload.pin)
                .map(|p| (p.addr.to_string(), p.port))
                .ok_or_else(|| {
                    Error::InvalidInput(
                        "pairing code has no address; enter the device's host:port manually".into(),
                    )
                })?,
        };
        validate_host(&target.0)?;
        let host = target
            .0
            .trim()
            .strip_prefix('[')
            .and_then(|h| h.strip_suffix(']'))
            .unwrap_or(target.0.trim());
        let addr = timeout(
            engine_cfg::RESOLVE_TIMEOUT,
            tokio::net::lookup_host((host, target.1)),
        )
        .await
        .map_err(|_| Error::Timeout)?
        .map_err(|e| Error::InvalidInput(format!("invalid host {host:?}: {e}")))?
        .next()
        .ok_or_else(|| Error::InvalidInput(format!("cannot resolve {host:?}")))?;
        self.abort_pairing();
        self.notice = None;
        spawn_dial(
            self.client_config.clone(),
            addr,
            DialPurpose::Pair {
                expected_pin: Some(payload.pin),
                payload_nonce: Some(payload.nonce),
                auto: true,
            },
            self.ev_tx.clone(),
            None,
        );
        self.publish();
        Ok(())
    }

    async fn start_pair_manual(&mut self, addr_text: &str) -> Result<()> {
        // Accept "host:port" and "[v6]:port". lookup_host rejects a missing port.
        let addr = timeout(
            engine_cfg::RESOLVE_TIMEOUT,
            tokio::net::lookup_host(addr_text.trim()),
        )
        .await
        .map_err(|_| Error::Timeout)?
        .map_err(|e| Error::InvalidInput(format!("invalid address {addr_text:?}: {e}")))?
        .next()
        .ok_or_else(|| Error::InvalidInput(format!("cannot resolve {addr_text:?}")))?;

        self.abort_pairing();
        self.notice = None;
        spawn_dial(
            self.client_config.clone(),
            addr,
            DialPurpose::Pair {
                expected_pin: None,
                payload_nonce: None,
                auto: false,
            },
            self.ev_tx.clone(),
            None,
        );
        self.publish();
        Ok(())
    }

    /// The user answered a pairing prompt (host accept/reject, or joiner code confirm).
    fn confirm_pairing(&mut self, accept: bool) {
        // Host side: decide on the incoming request.
        if let Some(conn_id) = self.active_host_conn {
            if !self
                .pending
                .get(&conn_id)
                .is_some_and(|c| matches!(c.kind, PendingKind::HostPairing { .. }))
            {
                return;
            }
            let Some(mut conn) = self.pending.remove(&conn_id) else {
                return;
            };
            let PendingKind::HostPairing {
                peer_id,
                peer_name,
                code,
                nonce,
                peer,
                ..
            } = conn.kind.clone()
            else {
                self.pending.insert(conn_id, conn);
                return;
            };

            if !accept {
                self.active_host_conn = None;
                self.set_host_session(None);
                self.close_host_pending();
                let _ = conn.tx.try_send(Message::PairConfirm { accepted: false });
                // `conn` (and its sender) is dropped here, closing the connection.
                self.warn("Pairing request declined");
                return;
            }

            let _ = conn.tx.try_send(Message::PairConfirm { accepted: true });
            if peer == Some(true) {
                self.finish_pairing(conn, peer_id, peer_name);
            } else {
                // Wait for the joiner's own confirmation.
                conn.kind = PendingKind::HostPairing {
                    peer_id,
                    peer_name,
                    code,
                    nonce,
                    local: Some(true),
                    peer,
                };
                self.pending.insert(conn_id, conn);
                self.publish();
            }
            return;
        }

        // Joiner side: confirm the SAS comparison.
        if let Some(conn_id) = self.active_join_conn {
            // Keep the pending connection (and active_join_conn) intact until
            // the challenge has produced a code the user can actually confirm.
            if !self.pending.get(&conn_id).is_some_and(|c| {
                matches!(
                    &c.kind,
                    PendingKind::JoinPairing { code: Some(_), .. }
                )
            }) {
                return;
            }
            let Some(mut conn) = self.pending.remove(&conn_id) else {
                return;
            };
            let PendingKind::JoinPairing {
                expected_pin,
                payload_nonce,
                auto,
                deadline,
                peer_id,
                peer_name,
                nonce,
                code,
                peer,
                ..
            } = conn.kind.clone()
            else {
                self.pending.insert(conn_id, conn);
                return;
            };
            let Some(code) = code else {
                self.pending.insert(conn_id, conn);
                return;
            };

            if !accept {
                self.active_join_conn = None;
                let _ = conn.tx.try_send(Message::PairConfirm { accepted: false });
                self.warn("Pairing cancelled");
                return;
            }

            let _ = conn.tx.try_send(Message::PairConfirm { accepted: true });
            if peer == Some(true) {
                if let (Some(peer_id), Some(peer_name)) = (peer_id, peer_name) {
                    self.finish_pairing(conn, peer_id, peer_name);
                }
            } else {
                conn.kind = PendingKind::JoinPairing {
                    expected_pin,
                    payload_nonce,
                    auto,
                    deadline,
                    peer_id,
                    peer_name,
                    nonce,
                    code: Some(code),
                    local: Some(true),
                    peer,
                };
                self.pending.insert(conn_id, conn);
                self.publish();
            }
        }
    }

    // ----- engine events ---------------------------------------------------

    fn handle_event(&mut self, ev: EngineEvent) {
        match ev {
            EngineEvent::ConnOpened {
                conn_id,
                pin,
                addr,
                inbound,
                purpose,
                tx,
            } => self.on_conn_opened(conn_id, pin, addr, inbound, purpose, tx),
            EngineEvent::ConnMessage { conn_id, msg } => self.on_conn_message(conn_id, msg),
            EngineEvent::ConnClosed { conn_id } => self.on_conn_closed(conn_id),
            EngineEvent::DialFailed {
                device_id,
                pairing,
                addr,
                error,
            } => {
                tracing::debug!(
                    "dial failed (device={:?}, addr={addr}): {error}",
                    device_id
                );
                if pairing {
                    self.active_join_conn = None;
                    self.warn(format!("Could not connect to {addr}: {error}"));
                }
            }
            EngineEvent::Discovery(ev) => self.on_discovery(ev),
            EngineEvent::TransferData { transfer_id, conn } => {
                self.on_transfer_data(transfer_id, conn)
            }
            EngineEvent::TransferProgress { transfer_id, bytes } => {
                self.on_transfer_progress(&transfer_id, bytes)
            }
            EngineEvent::TransferFinished {
                transfer_id,
                outcome,
            } => self.on_transfer_finished(transfer_id, outcome),
            EngineEvent::StreamData { stream_id, conn } => {
                self.on_stream_data(stream_id, conn)
            }
            EngineEvent::StreamFinished {
                stream_id,
                outcome,
            } => self.on_stream_finished(stream_id, outcome),
        }
    }

    fn on_conn_opened(
        &mut self,
        conn_id: u64,
        pin: String,
        addr: SocketAddr,
        inbound: bool,
        purpose: Option<DialPurpose>,
        tx: mpsc::Sender<Message>,
    ) {
        let trusted_record = self.trust.get_by_pin(&pin).cloned();

        if !inbound {
            if let Some(DialPurpose::Trusted { device_id }) = &purpose {
                // Outbound control connections must present the pinned key of
                // the trusted device; the TLS verifier alone accepts any key.
                let pin_matches = self
                    .trust
                    .get_by_id(device_id)
                    .is_some_and(|record| record.pin == pin);
                if !pin_matches {
                    tracing::warn!(
                        "refusing control connection to {device_id}: peer key mismatch"
                    );
                    return;
                }
            }
        }

        let kind = if inbound {
            let pending_inbound = self.pending.values().filter(|c| c.inbound).count();
            if pending_inbound >= MAX_PENDING_INBOUND_CONNECTIONS {
                tracing::debug!(
                    "rejecting inbound conn {conn_id} from {addr}: pending inbound limit reached"
                );
                return;
            }
            match &trusted_record {
                Some(record) => PendingKind::AwaitTrustedHello {
                    device_id: record.id.clone(),
                },
                None => {
                    // Strangers are only welcome while we are actually pairing.
                    if self.host_session.is_none() {
                        return;
                    }
                    let pending_unknown = self
                        .pending
                        .values()
                        .filter(|c| {
                            c.inbound
                                && matches!(
                                    &c.kind,
                                    PendingKind::InboundUnknown | PendingKind::HostPairing { .. }
                                )
                        })
                        .count();
                    if pending_unknown >= MAX_PENDING_UNKNOWN_CONNECTIONS {
                        tracing::debug!(
                            "rejecting unknown inbound conn {conn_id} from {addr}: pending pairing limit reached"
                        );
                        return;
                    }
                    PendingKind::InboundUnknown
                }
            }
        } else {
            match purpose {
                Some(DialPurpose::Trusted { device_id }) => {
                    PendingKind::AwaitTrustedHello { device_id }
                }
                Some(DialPurpose::Pair {
                    expected_pin,
                    payload_nonce,
                    auto,
                }) => {
                    self.active_join_conn = Some(conn_id);
                    PendingKind::JoinPairing {
                        expected_pin,
                        payload_nonce,
                        auto,
                        deadline: Instant::now() + JOIN_WINDOW,
                        peer_id: None,
                        peer_name: None,
                        nonce: None,
                        code: None,
                        local: None,
                        peer: None,
                    }
                }
                None => return,
            }
        };

        // Every connection starts with our Hello.
        let hello = Message::Hello(Hello {
            device_id: self.identity.device_id.clone(),
            name: self.identity.name.clone(),
            proto: PROTOCOL_VERSION,
            listen_port: self.listen_port,
            capabilities: stream_cfg::CAPABILITIES,
        });
        if try_send_control(&tx, hello).is_err() {
            return;
        }

        tracing::debug!("conn {conn_id} opened from {addr} (inbound={inbound})");
        let is_join = matches!(&kind, PendingKind::JoinPairing { .. });
        let now = Instant::now();
        self.pending.insert(
            conn_id,
            PendingConn {
                id: conn_id,
                tx: tx.clone(),
                pin: pin.clone(),
                addr,
                inbound,
                created: now,
                last_seen: now,
                hello: None,
                kind,
            },
        );

        if is_join
            && try_send_control(
                &tx,
                Message::PairRequest(PairRequest {
                    device_id: self.identity.device_id.clone(),
                    name: self.identity.name.clone(),
                }),
            )
            .is_err()
        {
            self.pending.remove(&conn_id);
            return;
        }
        self.publish();
    }

    fn on_conn_message(&mut self, conn_id: u64, msg: Message) {
        // Already-trusted control connection?
        let trusted_peer = self
            .trusted
            .iter()
            .find(|(_, conn)| conn.conn_id == conn_id)
            .map(|(peer_id, _)| peer_id.clone());
        if let Some(peer_id) = trusted_peer {
            if let Some(conn) = self.trusted.get_mut(&peer_id) {
                conn.last_seen = Instant::now();
            }
            self.handle_trusted_message(peer_id, msg);
            return;
        }

        let Some(mut conn) = self.pending.remove(&conn_id) else {
            return;
        };
        tracing::debug!("conn {conn_id} message: {msg:?}");
        conn.last_seen = Instant::now();
        if let Some(conn) = self.handle_pending_message(conn, msg) {
            self.pending.insert(conn_id, conn);
        }
        // Publish only after the connection is back in (or gone from) the map:
        // pairing UI and online flags are derived from it, so publishing inside
        // the handler would show stale state.
        self.publish();
    }

    /// Dispatch a control message arriving on an authenticated peer connection.
    fn handle_trusted_message(&mut self, peer_id: String, msg: Message) {
        match msg {
            Message::Ping(value) => {
                if let Some(conn) = self.trusted.get(&peer_id) {
                    let _ = conn.tx.try_send(Message::Pong(value));
                }
            }
            Message::Pong(_) | Message::Hello(_) => {}
            Message::ClipboardText(text) => self.on_clipboard_text(&peer_id, text),
            Message::NotificationPosted(notification) => {
                self.on_notification_posted(&peer_id, notification)
            }
            Message::LockCommand(command) => self.on_lock_command(&peer_id, command),
            Message::FindDevice => self.on_find_device(&peer_id),
            Message::OpenUrl(request) => self.on_open_url(&peer_id, request),
            Message::StatusUpdate(status) => self.on_status_update(&peer_id, status),
            Message::TransferOffer(offer) => self.on_transfer_offer(&peer_id, offer),
            Message::TransferResponse(response) => self.on_transfer_response(&peer_id, response),
            Message::TransferCancel(cancel) => {
                self.cancel_transfer_with_reason(
                    &cancel.transfer_id,
                    "Cancelled by peer",
                    false,
                    Some(&peer_id),
                );
            }
            Message::StreamRequest(request) => self.on_stream_request(&peer_id, request),
            Message::StreamResponse(response) => self.on_stream_response(&peer_id, response),
            Message::StreamStop(stop) => self.on_stream_stop(&peer_id, stop),
            // Data-stream-only or pairing messages never belong on an
            // established trusted control connection.
            other => tracing::debug!("control message from {peer_id} ignored: {other:?}"),
        }
    }

    /// Process one message on a non-trusted connection.
    /// Returns `Some(conn)` to keep it pending, `None` if it was promoted or closed.
    fn handle_pending_message(&mut self, mut conn: PendingConn, msg: Message) -> Option<PendingConn> {
        // Hello is expected first on every connection, in every pending state.
        if let Message::Hello(hello) = &msg {
            if hello.proto > PROTOCOL_VERSION
                || hello.device_id == self.identity.device_id
                || validate_device_id(&hello.device_id).is_err()
                || validate_device_name(&hello.name).is_err()
            {
                tracing::debug!("conn {}: invalid Hello rejected", conn.id);
                return None;
            }
            if conn.hello.is_none() {
                conn.hello = Some(hello.clone());
            }
            if let PendingKind::AwaitTrustedHello { device_id } = &conn.kind {
                // The pinned key must belong to the device id stored with it.
                if *device_id != hello.device_id {
                    tracing::debug!("conn {}: hello device id mismatch", conn.id);
                    return None;
                }
                let peer_id = hello.device_id.clone();
                let peer_name = hello.name.clone();
                let listen_port = hello.listen_port;
                let capabilities = hello.capabilities;
                let (id, pin, addr, inbound) = (conn.id, conn.pin.clone(), conn.addr, conn.inbound);
                self.promote(
                    id,
                    &pin,
                    addr,
                    listen_port,
                    capabilities,
                    conn.tx,
                    inbound,
                    &peer_id,
                    &peer_name,
                );
                return None;
            }
            return Some(conn);
        }

        match conn.kind.clone() {
            PendingKind::AwaitTrustedHello { .. } => None, // must greet first
            PendingKind::InboundUnknown => self.handle_inbound_unknown(conn, msg),
            PendingKind::HostPairing {
                peer_id,
                peer_name,
                code,
                nonce,
                local,
                peer: _,
            } => match msg {
                Message::PairConfirm { accepted } => {
                    if !accepted {
                        let _ = conn.tx.try_send(Message::PairConfirm { accepted: false });
                        self.active_host_conn = None;
                        self.set_host_session(None);
                        self.close_host_pending();
                        self.warn("Pairing was declined by the other device");
                        return None;
                    }
                    if local == Some(true) {
                        self.finish_pairing(conn, peer_id, peer_name);
                    } else {
                        conn.kind = PendingKind::HostPairing {
                            peer_id,
                            peer_name,
                            code,
                            nonce,
                            local,
                            peer: Some(true),
                        };
                        return Some(conn);
                    }
                    None
                }
                _ => Some(conn),
            },
            PendingKind::JoinPairing {
                expected_pin,
                payload_nonce,
                auto,
                deadline,
                peer_id,
                peer_name,
                nonce,
                code,
                local,
                peer,
            } => match msg {
                Message::PairChallenge(challenge) => {
                    if peer_id.is_some() {
                        return Some(conn); // ignore duplicate challenges
                    }
                    if challenge.device_id == self.identity.device_id
                        || validate_device_id(&challenge.device_id).is_err()
                        || validate_device_name(&challenge.name).is_err()
                        || validate_nonce(&challenge.nonce).is_err()
                    {
                        tracing::debug!("conn {}: invalid PairChallenge rejected", conn.id);
                        return None;
                    }
                    // A QR payload pins the host's key and nonce: verify both.
                    if let Some(expected) = &expected_pin {
                        if &conn.pin != expected {
                            self.warn("Pairing failed: that device does not match the QR code");
                            return None;
                        }
                    }
                    if let Some(expected) = &payload_nonce {
                        if &challenge.nonce != expected {
                            self.warn("Pairing failed: pairing session mismatch");
                            return None;
                        }
                    }
                    let Ok(derived) = derive_sas(&challenge.nonce, &self.identity.pin, &conn.pin)
                    else {
                        return None;
                    };
                    // Scanning the QR already proves the host's identity, so a QR
                    // join confirms automatically; manual joins ask the user.
                    let local = if auto {
                        let _ = conn.tx.try_send(Message::PairConfirm { accepted: true });
                        Some(true)
                    } else {
                        None
                    };
                    conn.kind = PendingKind::JoinPairing {
                        expected_pin,
                        payload_nonce,
                        auto,
                        deadline,
                        peer_id: Some(challenge.device_id),
                        peer_name: Some(challenge.name),
                        nonce: Some(challenge.nonce),
                        code: Some(derived),
                        local,
                        peer,
                    };
                    Some(conn)
                }
                Message::PairConfirm { accepted } => {
                    let Some(pid) = peer_id.clone() else {
                        return None;
                    };
                    if !accepted {
                        self.active_join_conn = None;
                        self.warn("Pairing was declined by the other device");
                        return None;
                    }
                    if local == Some(true) {
                        let pname = peer_name.unwrap_or_else(|| "Device".into());
                        self.finish_pairing(conn, pid, pname);
                        None
                    } else {
                        conn.kind = PendingKind::JoinPairing {
                            expected_pin,
                            payload_nonce,
                            auto,
                            deadline,
                            peer_id,
                            peer_name,
                            nonce,
                            code,
                            local,
                            peer: Some(true),
                        };
                        Some(conn)
                    }
                }
                _ => Some(conn),
            },
        }
    }

    /// Messages from an unknown inbound peer while a host pairing session is open.
    fn handle_inbound_unknown(&mut self, mut conn: PendingConn, msg: Message) -> Option<PendingConn> {
        let Message::PairRequest(request) = msg else {
            tracing::debug!("conn {}: ignoring message before PairRequest", conn.id);
            return Some(conn);
        };
        // The request must come after Hello and match it.
        let Some(hello) = &conn.hello else {
            return None;
        };
        if request.device_id != hello.device_id
            || validate_device_id(&request.device_id).is_err()
            || validate_device_name(&request.name).is_err()
        {
            tracing::debug!("conn {}: invalid PairRequest rejected", conn.id);
            return None;
        }
        tracing::debug!(
            "conn {}: PairRequest from {} (hello_seen={})",
            conn.id,
            sanitize_display_name(&request.name),
            conn.hello.is_some()
        );
        let Some(session) = &self.host_session else {
            return None;
        };
        if Instant::now() >= session.expires_at {
            return None;
        }
        let Ok(code) = derive_sas(&session.nonce, &self.identity.pin, &conn.pin) else {
            return None;
        };

        let nonce = session.nonce.clone();
        let peer_id = request.device_id;
        let peer_name = hello.name.clone();
        conn.kind = PendingKind::HostPairing {
            peer_id,
            peer_name,
            code,
            nonce: nonce.clone(),
            local: None,
            peer: None,
        };
        self.active_host_conn = Some(conn.id);
        let _ = conn.tx.try_send(Message::PairChallenge(PairChallenge {
            device_id: self.identity.device_id.clone(),
            name: self.identity.name.clone(),
            nonce,
        }));
        Some(conn)
    }

    fn on_conn_closed(&mut self, conn_id: u64) {
        tracing::debug!("conn {conn_id} closed");
        let mut dirty = false;

        if let Some(conn) = self.pending.remove(&conn_id) {
            dirty = true;
            if self.active_host_conn == Some(conn_id) {
                // The joiner went away before finishing.
                self.active_host_conn = None;
            }
            if self.active_join_conn == Some(conn_id) {
                self.active_join_conn = None;
                if matches!(conn.kind, PendingKind::JoinPairing { local: Some(true), .. } | PendingKind::JoinPairing { code: Some(_), .. })
                    && self.notice.is_none()
                {
                    self.notice = Some(("Pairing did not complete".into(), Instant::now() + NOTICE_TTL));
                }
            }
        }

        if let Some(peer_id) = self
            .trusted
            .iter()
            .find(|(_, c)| c.conn_id == conn_id)
            .map(|(id, _)| id.clone())
        {
            self.trusted.remove(&peer_id);
            self.fail_pending_for_peer(&peer_id, "Device disconnected");
            self.stop_streams_for_peer(
                &peer_id,
                StreamStatus::Failed,
                Some("Device disconnected"),
                false,
            );
            dirty = true;
        }

        if dirty {
            self.publish();
        }
    }

    fn on_discovery(&mut self, ev: DiscoveryEvent) {
        match ev {
            DiscoveryEvent::Resolved {
                device_id,
                name,
                pin,
                addr,
                port,
            } => {
                if device_id == self.identity.device_id {
                    return;
                }
                if port == 0
                    || validate_device_id(&device_id).is_err()
                    || validate_device_name(&name).is_err()
                    || !b64_decode(&pin).is_ok_and(|bytes| bytes.len() == 32)
                {
                    tracing::debug!("ignoring invalid discovery record");
                    return;
                }
                if let Some(record) = self.trust.get_by_id(&device_id) {
                    if record.pin != pin {
                        tracing::debug!(
                            "ignoring discovery record for trusted device {device_id}: pin mismatch"
                        );
                        return;
                    }
                }
                let now = Instant::now();
                if !self.discovered.contains_key(&device_id)
                    && self.discovered.len() >= discovery_cfg::MAX_DISCOVERED_PEERS
                {
                    if let Some(oldest) = self
                        .discovered
                        .iter()
                        .min_by_key(|(_, peer)| peer.seen_at)
                        .map(|(id, _)| id.clone())
                    {
                        self.discovered.remove(&oldest);
                    }
                }
                self.discovered.insert(
                    device_id.clone(),
                    DiscoveredPeer {
                        device_id: device_id.clone(),
                        name,
                        pin,
                        addr,
                        port,
                        seen_at: now,
                    },
                );
                self.publish();

                // Automatically reconnect to paired devices we can see.
                if self.trust.get_by_id(&device_id).is_some()
                    && !self.trusted.contains_key(&device_id)
                {
                    self.maybe_dial_trusted(&device_id, addr, port);
                }
            }
            DiscoveryEvent::Removed { device_id } => {
                if self.discovered.remove(&device_id).is_some() {
                    self.publish();
                }
            }
        }
    }

    /// Redial a trusted device seen in discovery when its advertised pin
    /// matches, the destination is a routable LAN address we previously
    /// authenticated with, and per-device/per-IP rate limits allow it.
    fn maybe_dial_trusted(&mut self, device_id: &str, addr: IpAddr, port: u16) {
        let Some(record) = self.trust.get_by_id(device_id) else {
            return;
        };
        let Some(peer) = self.discovered.get(device_id) else {
            return;
        };
        if record.pin != peer.pin {
            tracing::debug!("not auto-dialing {device_id}: discovery pin mismatch");
            return;
        }
        if port == 0 || !is_auto_dial_addr(addr) {
            tracing::debug!("not auto-dialing {device_id}: unsafe destination {addr}:{port}");
            return;
        }
        let target = SocketAddr::new(addr, port);
        if !self.trust.is_known_address(device_id, target) {
            tracing::debug!(
                "not auto-dialing trusted device {device_id} at new address {target}"
            );
            return;
        }
        let now = Instant::now();
        if self
            .dial_attempts
            .get(device_id)
            .is_some_and(|last| now.duration_since(*last) < REDIAL_INTERVAL)
        {
            return;
        }
        if self
            .dial_attempts_by_ip
            .get(&addr)
            .is_some_and(|last| now.duration_since(*last) < discovery_cfg::DIAL_MIN_INTERVAL_PER_IP)
        {
            return;
        }
        self.dial_attempts.insert(device_id.to_string(), now);
        self.dial_attempts_by_ip.insert(addr, now);
        spawn_dial(
            self.client_config.clone(),
            target,
            DialPurpose::Trusted {
                device_id: device_id.to_string(),
            },
            self.ev_tx.clone(),
            None,
        );
    }

    // ----- pairing completion / trust --------------------------------------

    /// Both sides accepted: persist the peer and upgrade the connection.
    fn finish_pairing(&mut self, conn: PendingConn, peer_id: String, peer_name: String) {
        if let Err(e) = validate_device_id(&peer_id)
            .and_then(|_| validate_device_name(&peer_name))
        {
            tracing::warn!("refusing to persist paired device: {e}");
            self.abort_pairing();
            self.warn("Pairing failed: invalid device details");
            return;
        }
        let record = TrustedDevice::new(peer_id.clone(), peer_name.clone(), conn.pin.clone());
        if let Err(e) = self.trust.insert(record) {
            self.set_host_session(None);
            self.active_host_conn = None;
            self.active_join_conn = None;
            self.warn(format!("Could not save paired device: {e}"));
            return;
        }
        self.refresh_trusted_pins();
        self.set_host_session(None);
        self.active_host_conn = None;
        self.active_join_conn = None;
        self.notice = None;
        let listen_port = conn.hello.as_ref().map(|h| h.listen_port).unwrap_or(0);
        let capabilities = conn.hello.as_ref().map(|h| h.capabilities).unwrap_or(0);
        let (id, pin, addr, inbound) = (conn.id, conn.pin.clone(), conn.addr, conn.inbound);
        self.promote(
            id,
            &pin,
            addr,
            listen_port,
            capabilities,
            conn.tx,
            inbound,
            &peer_id,
            &peer_name,
        );
        self.publish();
    }

    /// Install a connection as the trusted control connection for `peer_id`.
    ///
    /// Two devices may dial each other at the same time; both sides resolve the
    /// duplicate with the same rule: the connection dialed by the device with
    /// the lexicographically smaller device id wins.
    fn promote(
        &mut self,
        conn_id: u64,
        pin: &str,
        addr: SocketAddr,
        listen_port: u16,
        capabilities: u32,
        tx: mpsc::Sender<Message>,
        inbound: bool,
        peer_id: &str,
        peer_name: &str,
    ) {
        // Never promote a connection to a trusted peer unless its certificate
        // key matches the pinned key in the trust store.
        let pin_matches = self
            .trust
            .get_by_id(peer_id)
            .is_some_and(|record| record.pin == pin);
        if !pin_matches {
            tracing::warn!("refusing to promote {peer_id}: peer key mismatch");
            return;
        }
        if let Some(existing) = self.trusted.get(peer_id) {
            if existing.conn_id == conn_id {
                return;
            }
            let keep_new = if inbound {
                peer_id < self.identity.device_id.as_str()
            } else {
                self.identity.device_id.as_str() < peer_id
            };
            if !keep_new {
                return; // dropping `tx` closes the duplicate
            }
        }
        let old = self.trusted.insert(
            peer_id.to_string(),
            TrustedConn {
                conn_id,
                tx,
                addr,
                listen_port,
                capabilities,
                name: peer_name.to_string(),
                status: None,
                last_seen: Instant::now(),
            },
        );
        drop(old); // closes the connection it replaced, if any
        self.dial_attempts.remove(peer_id);
        let known_addr = SocketAddr::new(
            addr.ip(),
            if listen_port != 0 {
                listen_port
            } else {
                addr.port()
            },
        );
        if let Err(e) = self.trust.remember_address(peer_id, known_addr) {
            tracing::warn!("could not remember address for {peer_id}: {e}");
        }
        // Presence: send our latest status as soon as the peer reconnects.
        if let (Some(status), Some(conn)) = (self.status.local_view(), self.trusted.get(peer_id)) {
            let _ = conn.tx.try_send(Message::StatusUpdate(status));
        }
    }

    // ----- periodic maintenance --------------------------------------------

    fn on_tick(&mut self) {
        self.tick_count = self.tick_count.wrapping_add(1);
        let now = Instant::now();
        let mut dirty = false;

        // Forget stale discovery records and old dial-rate-limit history.
        let discovered_before = self.discovered.len();
        self.discovered
            .retain(|_, peer| now.duration_since(peer.seen_at) <= discovery_cfg::DISCOVERED_TTL);
        if self.discovered.len() != discovered_before {
            dirty = true;
        }
        self.dial_attempts
            .retain(|_, last| now.duration_since(*last) <= REDIAL_INTERVAL * 4);
        self.dial_attempts_by_ip
            .retain(|_, last| now.duration_since(*last) <= discovery_cfg::DIAL_MIN_INTERVAL_PER_IP * 4);

        // Host pairing window closes once the countdown reaches zero; while
        // it is open, republish every tick so UIs can show the countdown.
        let host_expired = self
            .host_session
            .as_ref()
            .is_some_and(|session| now >= session.expires_at);
        if host_expired {
            self.set_host_session(None);
            self.close_host_pending();
            dirty = true;
        } else if self.host_session.is_some() {
            dirty = true;
        }

        // Expire abandoned pending connections.
        let expired: Vec<u64> = self
            .pending
            .iter()
            .filter(|(_, c)| match &c.kind {
                PendingKind::JoinPairing { deadline, .. } => now >= *deadline,
                PendingKind::InboundUnknown => now.duration_since(c.created) > INBOUND_UNKNOWN_TTL,
                PendingKind::AwaitTrustedHello { .. } => {
                    now.duration_since(c.created) > HANDSHAKE_TIMEOUT
                }
                PendingKind::HostPairing { .. } => false,
            })
            .map(|(id, _)| *id)
            .collect();
        for id in expired {
            let was_join = self
                .pending
                .get(&id)
                .map(|c| matches!(c.kind, PendingKind::JoinPairing { .. }))
                .unwrap_or(false);
            self.pending.remove(&id);
            if self.active_join_conn == Some(id) {
                self.active_join_conn = None;
                if was_join {
                    self.notice = Some(("Pairing timed out".into(), now + NOTICE_TTL));
                }
            }
            if self.active_host_conn == Some(id) {
                self.active_host_conn = None;
            }
            dirty = true;
        }

        // Heartbeat and dead-peer detection.
        if self.tick_count % PING_INTERVAL_TICKS == 0 {
            let stamp = now_unix() * 1000;
            for conn in self.trusted.values() {
                let _ = conn.tx.try_send(Message::Ping(stamp));
            }
        }
        let stale: Vec<String> = self
            .trusted
            .iter()
            .filter(|(_, c)| now.duration_since(c.last_seen) > PEER_TIMEOUT)
            .map(|(id, _)| id.clone())
            .collect();
        for peer_id in stale {
            self.trusted.remove(&peer_id);
            self.fail_pending_for_peer(&peer_id, "Device disconnected");
            self.stop_streams_for_peer(
                &peer_id,
                StreamStatus::Failed,
                Some("Device disconnected"),
                false,
            );
            dirty = true;
        }

        // Reconnect paired devices that are offline and visible on the LAN.
        let candidates: Vec<(String, IpAddr, u16)> = self
            .trust
            .list()
            .iter()
            .filter(|d| !self.trusted.contains_key(&d.id))
            .filter_map(|d| {
                let peer = self.discovered.get(&d.id)?;
                Some((d.id.clone(), peer.addr, peer.port))
            })
            .collect();
        for (id, ip, port) in candidates {
            self.maybe_dial_trusted(&id, ip, port);
        }

        // Forget stale inbound admission/rate-limit history.
        self.inbound_gate.prune(now);

        // Expire unanswered offers and prune finished transfers after their
        // UI display TTL.
        if self.expire_pending_transfers(now) {
            dirty = true;
        }
        if self.transfers.prune(now) {
            dirty = true;
        }

        // Fail stream requests that never got an answer and prune old rows.
        if self.expire_pending_streams(now) {
            dirty = true;
        }
        if self.prune_streams(now) {
            dirty = true;
        }

        // Notices fade out.
        if let Some((_, until)) = &self.notice {
            if now >= *until {
                self.notice = None;
                dirty = true;
            }
        }

        if dirty {
            self.publish();
        }
    }
}

/// Bind the preferred port range first so firewalls can allow a narrow range;
/// fall back to an OS-assigned ephemeral port if all preferred ports are busy.
async fn bind_listener() -> Result<TcpListener> {
    let start = engine_cfg::LISTEN_PORT_START;
    let end = start + engine_cfg::LISTEN_PORT_COUNT;
    for port in start..end {
        match TcpListener::bind(("0.0.0.0", port)).await {
            Ok(listener) => return Ok(listener),
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => continue,
            Err(e) => return Err(e.into()),
        }
    }
    Ok(TcpListener::bind(("0.0.0.0", 0)).await?)
}

/// Resolve `host` + `port` to a socket address (IPv4/IPv6 literal or hostname).
/// Best guess of this machine's LAN IPv4 address, used in pairing payloads.
fn best_local_ipv4() -> Option<IpAddr> {
    let interfaces = if_addrs::get_if_addrs().ok()?;
    let mut fallback = None;
    for iface in interfaces {
        let IpAddr::V4(ip) = iface.ip() else { continue };
        if ip.is_loopback() || ip.is_link_local() {
            continue;
        }
        let octets = ip.octets();
        let is_private = octets[0] == 10
            || (octets[0] == 172 && (16..=31).contains(&octets[1]))
            || (octets[0] == 192 && octets[1] == 168);
        if is_private {
            return Some(IpAddr::V4(ip));
        }
        fallback.get_or_insert(IpAddr::V4(ip));
    }
    fallback
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    fn test_ip(last: u8) -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(10, 0, 0, last))
    }

    #[test]
    fn inbound_gate_bounds_per_ip_connections_and_handshakes() {
        let gate = InboundGate::new(Vec::new());
        let ip = test_ip(1);
        let mut permits = Vec::new();
        for _ in 0..MAX_INBOUND_CONNECTIONS_PER_IP {
            permits.push(gate.try_admit(ip).expect("within per-IP connection cap"));
        }
        assert!(gate.try_admit(ip).is_none(), "per-IP concurrent cap");
        let other = gate.try_admit(test_ip(2)).expect("other IPs unaffected");
        permits.clear();

        let mut admitted = MAX_INBOUND_CONNECTIONS_PER_IP;
        while admitted < MAX_INBOUND_HANDSHAKES_PER_IP {
            let permit = gate.try_admit(ip).expect("within per-IP handshake quota");
            drop(permit);
            admitted += 1;
        }
        assert!(gate.try_admit(ip).is_none(), "per-IP handshake quota");

        gate.prune(Instant::now() + RATE_LIMIT_WINDOW + Duration::from_secs(1));
        assert!(
            gate.try_admit(ip).is_some(),
            "handshake quota recovers after window"
        );
        drop(other);
    }

    #[test]
    fn inbound_gate_bounds_global_connections() {
        let gate = InboundGate::new(Vec::new());
        let mut permits = Vec::new();
        for i in 0..engine_cfg::MAX_INBOUND_CONNECTIONS {
            let ip = IpAddr::V4(Ipv4Addr::from((i as u32) + 1));
            permits.push(gate.try_admit(ip).expect("within global cap"));
        }
        assert!(gate.try_admit(test_ip(200)).is_none(), "global cap");
        drop(permits.pop());
        assert!(gate.try_admit(test_ip(200)).is_some(), "slot released");
    }

    #[test]
    fn inbound_gate_tracks_trusted_pins_pairing_and_unknown_quota() {
        let gate = InboundGate::new(["pin-a".to_string()]);
        assert!(gate.is_trusted_pin("pin-a"));
        assert!(!gate.is_trusted_pin("pin-b"));
        gate.replace_trusted_pins(["pin-b".to_string()]);
        assert!(!gate.is_trusted_pin("pin-a"));
        assert!(gate.is_trusted_pin("pin-b"));

        assert!(!gate.is_pairing_active());
        gate.set_pairing_active(true);
        assert!(gate.is_pairing_active());
        gate.set_pairing_active(false);
        assert!(!gate.is_pairing_active());

        let ip = test_ip(9);
        for _ in 0..RATE_LIMIT_MAX {
            assert!(gate.allow_unknown(ip));
        }
        assert!(!gate.allow_unknown(ip), "unknown pairing quota");
        assert!(gate.allow_unknown(test_ip(10)), "other IPs unaffected");
        gate.prune(Instant::now() + RATE_LIMIT_WINDOW + Duration::from_secs(1));
        assert!(
            gate.allow_unknown(ip),
            "unknown pairing quota recovers after window"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn bounded_event_queue_applies_global_backpressure() {
        let (ev_tx, mut ev_rx) = EventTx::channel(2);
        assert!(ev_tx.send(EngineEvent::ConnClosed { conn_id: 1 }).await);
        assert!(ev_tx.send(EngineEvent::ConnClosed { conn_id: 2 }).await);
        assert!(
            timeout(
                Duration::from_millis(10),
                ev_tx.send(EngineEvent::ConnClosed { conn_id: 3 })
            )
            .await
            .is_err(),
            "third event must wait while the bounded queue is full"
        );

        drop(ev_rx.recv().await.unwrap());
        assert!(
            timeout(
                Duration::from_millis(10),
                ev_tx.send(EngineEvent::ConnClosed { conn_id: 3 })
            )
            .await
            .is_ok(),
            "draining one queue slot unblocks the sender"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn per_connection_event_budget_limits_queued_events() {
        let (ev_tx, mut ev_rx) = EventTx::channel(8);
        let budget = Arc::new(Semaphore::new(2));
        for conn_id in 1..=2 {
            assert!(
                ev_tx
                    .send_with_budget(EngineEvent::ConnClosed { conn_id }, &budget)
                    .await
            );
        }
        assert!(
            timeout(
                Duration::from_millis(10),
                ev_tx.send_with_budget(EngineEvent::ConnClosed { conn_id: 3 }, &budget)
            )
            .await
            .is_err(),
            "one connection cannot exceed its queued-event budget"
        );

        // The supervisor releases the permit only after handling the event.
        let first = ev_rx.recv().await.unwrap();
        drop(first);
        assert!(
            timeout(
                Duration::from_millis(10),
                ev_tx.send_with_budget(EngineEvent::ConnClosed { conn_id: 3 }, &budget)
            )
            .await
            .is_ok(),
            "handling an event frees that connection's permit"
        );
    }

    #[test]
    fn connection_rate_limiter_enforces_type_and_byte_limits() {
        let start = Instant::now();
        let ping = Message::Ping(1);

        let mut total = ConnectionRateLimiter::new(start);
        for _ in 0..MAX_CONNECTION_MESSAGES_PER_WINDOW {
            assert!(total.allow(start, &ping, 1));
        }
        assert!(!total.allow(start, &ping, 1), "total frame cap");
        assert!(
            total.allow(start + CONNECTION_RATE_WINDOW, &ping, 1),
            "window reset"
        );

        let bulk = Message::ClipboardText(crate::protocol::ClipboardText {
            text: "hello".into(),
        });
        let mut bulk_limiter = ConnectionRateLimiter::new(start);
        for _ in 0..MAX_CONNECTION_BULK_MESSAGES_PER_WINDOW {
            assert!(bulk_limiter.allow(start, &bulk, 1));
        }
        assert!(
            !bulk_limiter.allow(start, &bulk, 1),
            "bulk payload message cap"
        );

        let control = Message::FindDevice;
        let mut control_limiter = ConnectionRateLimiter::new(start);
        for _ in 0..MAX_CONNECTION_CONTROL_MESSAGES_PER_WINDOW {
            assert!(control_limiter.allow(start, &control, 1));
        }
        assert!(
            !control_limiter.allow(start, &control, 1),
            "general control message cap"
        );

        let mut byte_limiter = ConnectionRateLimiter::new(start);
        assert!(
            !byte_limiter.allow(start, &ping, MAX_CONNECTION_BYTES_PER_WINDOW),
            "per-window byte cap"
        );
    }

    #[test]
    fn control_send_reports_busy_when_bounded_queue_is_full() {
        let (tx, _rx) = mpsc::channel(1);
        try_send_control(&tx, Message::Ping(1)).unwrap();
        assert!(matches!(
            try_send_control(&tx, Message::Ping(2)),
            Err(Error::Internal(_))
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn control_write_times_out_when_peer_stops_reading() {
        let (mut writer, _reader) = tokio::io::duplex(1);
        let result = write_control_message(
            &mut writer,
            &Message::Ping(1),
            CONNECTION_WRITE_TIMEOUT,
        )
        .await;
        assert!(matches!(result, Err(Error::Timeout)));
    }
}

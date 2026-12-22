//! Centralized timing, capacity and policy defaults for `mghub-core`.
//!
//! Protocol wire limits stay next to their encoders (for example
//! [`crate::protocol::MAX_FRAME_LEN`] and [`crate::streaming`] codec constants)
//! while orchestration timing and queue capacities live here so every layer
//! uses the same values and tests can reason about them in one place.

pub mod engine {
    use std::time::Duration;

    /// How long a host waits for a joiner after showing its code.
    pub const PAIRING_WINDOW: Duration = Duration::from_secs(60);
    /// How long a joiner waits for the pairing exchange to finish.
    pub const JOIN_WINDOW: Duration = Duration::from_secs(90);
    /// TLS handshake timeout for outbound connections.
    pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(8);
    /// TLS handshake timeout for inbound connections.
    pub const INBOUND_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
    /// Untrusted inbound connections must send their first frame within this.
    pub const UNTRUSTED_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(3);
    /// Maximum number of inbound connections admitted at once across all peers.
    pub const MAX_INBOUND_CONNECTIONS: usize = 128;
    /// Maximum simultaneous inbound connections admitted from one IP address.
    pub const MAX_INBOUND_CONNECTIONS_PER_IP: usize = 8;
    /// Maximum inbound connections admitted per IP within `RATE_LIMIT_WINDOW`.
    pub const MAX_INBOUND_HANDSHAKES_PER_IP: usize = 30;
    /// Maximum inbound connections waiting for authentication in the supervisor.
    pub const MAX_PENDING_INBOUND_CONNECTIONS: usize = 64;
    /// Maximum pending inbound connections from untrusted keys during pairing.
    pub const MAX_PENDING_UNKNOWN_CONNECTIONS: usize = 16;
    /// Unknown inbound connections must send `Hello` + `PairRequest` within this.
    pub const INBOUND_UNKNOWN_TTL: Duration = Duration::from_secs(15);
    /// Control connections receive a ping every this many 1-second ticks.
    pub const PING_INTERVAL_TICKS: u32 = 10;
    /// A trusted peer with no traffic for this long is considered gone.
    pub const PEER_TIMEOUT: Duration = Duration::from_secs(30);
    /// Minimum spacing between automatic redial attempts to an offline peer.
    pub const REDIAL_INTERVAL: Duration = Duration::from_secs(3);
    /// User-facing notices disappear after this long.
    pub const NOTICE_TTL: Duration = Duration::from_secs(8);
    /// Initial delay after a failed remote lock PIN attempt.
    pub const LOCK_BACKOFF_BASE: Duration = Duration::from_millis(100);
    /// Maximum delay between remote lock PIN attempts after repeated failures.
    pub const LOCK_BACKOFF_MAX: Duration = Duration::from_secs(30);
    /// Unknown inbound connections tolerated per IP per window.
    pub const RATE_LIMIT_MAX: usize = 10;
    pub const RATE_LIMIT_WINDOW: Duration = Duration::from_secs(60);
    /// Global capacity of the supervisor event queue.
    pub const EVENT_CHANNEL_CAPACITY: usize = 64;
    /// Maximum queued events from one connection. The supervisor releases a
    /// permit only after handling the event, so a single peer cannot crowd out
    /// all other events in the global queue.
    pub const CONNECTION_EVENT_QUEUE_CAPACITY: usize = 8;
    /// Capacity of the command queue from UI/platform callers to the supervisor.
    pub const COMMAND_CHANNEL_CAPACITY: usize = 128;
    /// Capacity of the mDNS discovery event queue.
    pub const DISCOVERY_CHANNEL_CAPACITY: usize = 64;
    /// Capacity of each connection's outgoing message queue.
    pub const CONNECTION_OUTGOING_CAPACITY: usize = 32;
    /// Maximum time a single control frame write may take before the
    /// connection is treated as stalled and closed.
    pub const CONNECTION_WRITE_TIMEOUT: Duration = Duration::from_secs(5);
    /// Window for per-connection inbound message/byte rate limits.
    pub const CONNECTION_RATE_WINDOW: Duration = Duration::from_secs(10);
    /// Total inbound control frames accepted per connection per window.
    pub const MAX_CONNECTION_MESSAGES_PER_WINDOW: usize = 240;
    /// General control frames accepted per connection per window.
    pub const MAX_CONNECTION_CONTROL_MESSAGES_PER_WINDOW: usize = 120;
    /// Larger payload frames (clipboard, notification, transfer offer, URL)
    /// accepted per connection per window.
    pub const MAX_CONNECTION_BULK_MESSAGES_PER_WINDOW: usize = 30;
    /// Total CBOR payload bytes accepted per connection per window.
    pub const MAX_CONNECTION_BYTES_PER_WINDOW: usize = 4 * 1024 * 1024;
    /// Supervisor maintenance tick interval.
    pub const TICK_INTERVAL: Duration = Duration::from_secs(1);
    /// Manual pairing address resolution timeout.
    pub const RESOLVE_TIMEOUT: Duration = Duration::from_secs(3);
    /// Backoff after an `accept()` error (for example file descriptor exhaustion).
    pub const ACCEPT_ERROR_BACKOFF: Duration = Duration::from_millis(200);
    /// Preferred inbound TCP port range (inclusive start, count). Using a small
    /// stable range lets firewall rules stay narrow; falls back to an ephemeral
    /// port when every preferred port is already in use.
    pub const LISTEN_PORT_START: u16 = 45870;
    pub const LISTEN_PORT_COUNT: u16 = 10;
    /// Number of worker threads for the desktop/Android node runtime wrappers.
    pub const RUNTIME_WORKER_THREADS: usize = 2;
}

pub mod transfer {
    use std::time::Duration;

    /// How long a receiver waits for the sender's data connection after accepting.
    pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
    /// Maximum time one network chunk read/write (or trailer) may take before
    /// the transfer is failed as stalled.
    pub const IO_TIMEOUT: Duration = Duration::from_secs(15);
    /// Finished/failed/cancelled transfers stay visible in UI state this long.
    pub const TERMINAL_TTL: Duration = Duration::from_secs(60);
    /// Minimum spacing between progress state publications per transfer.
    pub const PROGRESS_PUBLISH_INTERVAL: Duration = Duration::from_millis(100);
    /// Maximum accepted file-name length in bytes (typical filesystem limit).
    pub const MAX_FILE_NAME_LEN: usize = 255;
    /// Maximum accepted transfer identifier length in bytes.
    pub const MAX_TRANSFER_ID_LEN: usize = 128;
    /// Maximum accepted size of a single file (16 GiB).
    pub const MAX_FILE_SIZE: u64 = 16 * 1024 * 1024 * 1024;
    /// Free space that must remain available on the destination filesystem
    /// after a receive completes.
    pub const DISK_SPACE_MARGIN: u64 = 64 * 1024 * 1024;
    /// Lifetime of an unanswered file offer before it expires.
    pub const PENDING_TTL: Duration = Duration::from_secs(120);
    /// Maximum unanswered file offers retained per peer.
    pub const MAX_PENDING_OFFERS_PER_PEER: usize = 8;
    /// Maximum unanswered file offers retained across all peers.
    pub const MAX_PENDING_OFFERS: usize = 64;
    /// Maximum number of collision suffixes tried before falling back to a token.
    pub const MAX_COLLISION_SUFFIX: u32 = 10_000;
}

pub mod pairing {
    /// Maximum accepted pairing URI length in bytes.
    pub const MAX_URI_LEN: usize = 2048;
    /// Maximum accepted pairing host length in bytes.
    pub const MAX_HOST_LEN: usize = 255;
}

pub mod discovery {
    use std::time::Duration;

    /// Maximum mDNS records tracked by the browse thread.
    pub const MAX_KNOWN_RECORDS: usize = 128;
    /// Lifetime of an mDNS record without a refresh.
    pub const RECORD_TTL: Duration = Duration::from_secs(180);
    /// Maximum discovered peers retained by the supervisor.
    pub const MAX_DISCOVERED_PEERS: usize = 64;
    /// Lifetime of a discovered peer without a refresh.
    pub const DISCOVERED_TTL: Duration = Duration::from_secs(120);
    /// Minimum interval between discovery-triggered dials to one IP address.
    pub const DIAL_MIN_INTERVAL_PER_IP: Duration = Duration::from_secs(3);
    /// Maximum number of known addresses remembered per trusted device.
    pub const MAX_KNOWN_ADDRS_PER_PEER: usize = 4;
}

pub mod stream {
    use std::time::Duration;

    /// How long a receiver waits for the sender's media connection.
    pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
    /// Maximum time one media frame/packet write may take before the stream
    /// is failed as stalled.
    pub const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
    /// Maximum silence on a receiving media connection before the stream is
    /// failed and cleaned up.
    pub const IDLE_TIMEOUT: Duration = Duration::from_secs(10);
    /// How long a sender waits for the peer's `StreamResponse`.
    pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
    /// Finished/failed streams stay visible in UI state this long.
    pub const FINISHED_TTL: Duration = Duration::from_secs(60);
    /// Maximum terminal stream rows retained in state.
    pub const MAX_TERMINAL_ENTRIES: usize = 16;
    /// Bounded queue between the media reader task and the playback tick.
    pub const PACKET_CHANNEL_CAPACITY: usize = 64;
    /// Bounded capture-frame queue per outgoing stream.
    pub const SINK_CHANNEL_CAPACITY: usize = 32;
    /// Window for per-stream inbound media rate/bandwidth limits.
    pub const RECEIVE_RATE_WINDOW: Duration = Duration::from_secs(1);
    /// Maximum inbound Opus packets decoded per stream per window.
    pub const MAX_RECEIVE_AUDIO_PACKETS_PER_WINDOW: usize = 200;
    /// Maximum inbound Opus payload bytes accepted per stream per window.
    pub const MAX_RECEIVE_AUDIO_BYTES_PER_WINDOW: usize = 512 * 1024;
    /// Maximum inbound screen frames accepted per stream per window.
    pub const MAX_RECEIVE_VIDEO_FRAMES_PER_WINDOW: usize = 60;
    /// Maximum inbound screen payload bytes accepted per stream per window.
    pub const MAX_RECEIVE_VIDEO_BYTES_PER_WINDOW: usize = 32 * 1024 * 1024;
    /// Maximum frames queued for platform media callbacks.
    pub const MAX_QUEUED_FRAMES: usize = 32;
    /// Maximum aggregate payload bytes queued for platform media callbacks.
    pub const MAX_QUEUED_FRAME_BYTES: usize = 16 * 1024 * 1024;
    /// Audio channels negotiated when a caller does not specify one.
    pub const DEFAULT_AUDIO_CHANNELS: u8 = 2;
    /// Opus channel bounds accepted by the core.
    pub const MIN_AUDIO_CHANNELS: u8 = 1;
    pub const MAX_AUDIO_CHANNELS: u8 = 2;
    /// Codec identifiers used in `StreamRequest`.
    pub const AUDIO_CODEC: &str = "opus";
    pub const VIDEO_CODEC: &str = "jpeg";
    /// Maximum stream identifier length in bytes.
    pub const MAX_STREAM_ID_LEN: usize = 64;
    /// Wire header sizes for media frames.
    pub const AUDIO_HEADER_BYTES: usize = 6;
    pub const VIDEO_HEADER_BYTES: usize = 12;
    /// Capabilities advertised in `Hello` for the media features.
    pub const CAPABILITIES: u32 =
        crate::protocol::CAP_AUDIO_CAST | crate::protocol::CAP_SCREEN_CAST;
}

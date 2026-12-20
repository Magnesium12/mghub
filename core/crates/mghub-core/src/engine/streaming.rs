//! Supervisor-side audio/screen streaming orchestration.
//!
//! Like file transfers, media bytes travel on a **dedicated** pinned TLS
//! connection. The control connection only carries the small negotiation
//! handshake (`StreamRequest` -> `StreamResponse` -> `StreamStop`). Incoming
//! media receives are accepted automatically when the peer holds the matching
//! permission bit (`PERM_AUDIO` / `PERM_SCREEN`); capture consent is enforced
//! by the sender's platform adapter.
//!
//! Invariants:
//! - The receive task and its data-connection hand-off slot are installed
//!   *before* the accepting `StreamResponse` is sent, so a fast sender can
//!   never beat us to the hand-off.
//! - Inbound data connections are matched by stream id *and* pinned key.
//! - Media frames flow directly between platform adapters and the per-stream
//!   tasks through [`MediaSinks`] / [`MediaDispatch`]; they never enter the
//!   serializable state snapshot.

mod stream;

use std::net::SocketAddr;
use std::time::Instant;

use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use self::stream::{run_receive_task, run_send_task};
use super::{Supervisor, TrustedConn};
use crate::config::stream as cfg;
use crate::error::{Error, Result};
use crate::protocol::{
    Message, StreamKind, StreamRequest, StreamResponse, StreamStop, CAP_AUDIO_CAST, CAP_SCREEN_CAST,
};
use crate::state::{StreamDirection, StreamStatus, StreamView};
use crate::streaming::{
    validate_stream_id, validate_video_dimensions, AudioCodecParams, MediaSinks,
};
use crate::transport::SecureConnection;
use crate::trust::{PERM_AUDIO, PERM_SCREEN};
use crate::util::random_device_id;

/// Final/terminal state reported by a stream task.
pub(super) enum StreamOutcome {
    /// Connection closed cleanly / capture ended.
    Ended,
    /// Network, protocol or codec failure.
    Failed(String),
}

/// Snapshot of the peer tied to a stream.
#[derive(Clone, Debug)]
struct StreamPeer {
    id: String,
    name: String,
    pin: String,
}

struct StreamEntry {
    id: String,
    peer: StreamPeer,
    kind: StreamKind,
    direction: StreamDirection,
    status: StreamStatus,
    error: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
    channels: Option<u8>,
    sample_rate: Option<u32>,
    created_at: Instant,
    finished_at: Option<Instant>,
    task: Option<JoinHandle<()>>,
    recv_conn_tx: Option<oneshot::Sender<SecureConnection>>,
}

impl StreamEntry {
    fn is_live(&self) -> bool {
        matches!(self.status, StreamStatus::Pending | StreamStatus::Active)
    }

    fn view(&self) -> StreamView {
        StreamView {
            id: self.id.clone(),
            peer_id: self.peer.id.clone(),
            peer_name: self.peer.name.clone(),
            kind: self.kind,
            direction: self.direction,
            status: self.status,
            error: self.error.clone(),
            width: self.width,
            height: self.height,
            channels: self.channels,
            sample_rate: self.sample_rate,
        }
    }
}

/// Stream table owned by the supervisor.
pub(crate) struct StreamStore {
    entries: Vec<StreamEntry>,
}

impl StreamStore {
    pub(crate) fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    pub(super) fn views(&self) -> Vec<StreamView> {
        self.entries.iter().map(StreamEntry::view).collect()
    }

    fn get(&self, id: &str) -> Option<&StreamEntry> {
        self.entries.iter().find(|e| e.id == id)
    }

    fn get_mut(&mut self, id: &str) -> Option<&mut StreamEntry> {
        self.entries.iter_mut().find(|e| e.id == id)
    }

    fn insert(&mut self, entry: StreamEntry) {
        self.entries.push(entry);
    }

    fn contains(&self, id: &str) -> bool {
        self.get(id).is_some()
    }

    fn has_live(&self, peer_id: &str, kind: StreamKind, direction: StreamDirection) -> bool {
        self.entries.iter().any(|e| {
            e.is_live()
                && e.peer.id == peer_id
                && e.kind == kind
                && e.direction == direction
        })
    }

    fn live_ids_for_peer(&self, peer_id: &str) -> Vec<String> {
        self.entries
            .iter()
            .filter(|e| e.is_live() && e.peer.id == peer_id)
            .map(|e| e.id.clone())
            .collect()
    }

    fn pending_ids(&self, now: Instant) -> Vec<String> {
        self.entries
            .iter()
            .filter(|e| {
                e.status == StreamStatus::Pending
                    && now.duration_since(e.created_at) >= cfg::REQUEST_TIMEOUT
            })
            .map(|e| e.id.clone())
            .collect()
    }

    /// Drop terminal rows after the UI display TTL and cap history length.
    fn prune(&mut self, now: Instant) -> bool {
        let before = self.entries.len();
        self.entries.retain(|e| {
            e.is_live()
                || e.finished_at
                    .is_some_and(|at| now.duration_since(at) < cfg::FINISHED_TTL)
        });
        // Bound retained terminal history.
        let terminal = self.entries.iter().filter(|e| !e.is_live()).count();
        if terminal > cfg::MAX_TERMINAL_ENTRIES {
            let mut to_drop = terminal - cfg::MAX_TERMINAL_ENTRIES;
            self.entries.retain(|e| {
                if !e.is_live() && to_drop > 0 {
                    to_drop -= 1;
                    false
                } else {
                    true
                }
            });
        }
        self.entries.len() != before
    }

    /// Abort every running task and clear all rows (shutdown).
    fn cancel_all(&mut self, sinks: &MediaSinks) {
        for entry in self.entries.drain(..) {
            sinks.unregister(&entry.id);
            if let Some(task) = entry.task {
                task.abort();
            }
        }
    }
}

impl Supervisor {
    /// Validate a user-initiated stream request and send it to an online peer.
    pub(super) fn start_stream(
        &mut self,
        device_id: &str,
        kind: StreamKind,
        channels: Option<u8>,
        sample_rate: Option<u32>,
        width: Option<u32>,
        height: Option<u32>,
    ) -> Result<String> {
        let record = self
            .trust
            .get_by_id(device_id)
            .ok_or_else(|| Error::InvalidInput("device is not paired".into()))?;
        let control = self
            .trusted
            .get(device_id)
            .ok_or_else(|| Error::InvalidInput("device is offline".into()))?;
        let capability = match kind {
            StreamKind::Audio => CAP_AUDIO_CAST,
            StreamKind::Video => CAP_SCREEN_CAST,
        };
        if control.capabilities & capability == 0 {
            return Err(Error::InvalidInput(
                "device does not support this media stream".into(),
            ));
        }
        let peer = StreamPeer {
            id: record.id.clone(),
            name: control.name.clone(),
            pin: record.pin.clone(),
        };
        let control_tx = control.tx.clone();
        let stream_id = random_device_id();

        let (request, channels, sample_rate, width, height) = match kind {
            StreamKind::Audio => {
                if self
                    .streams
                    .has_live(device_id, StreamKind::Audio, StreamDirection::Send)
                {
                    return Err(Error::InvalidInput(
                        "an audio stream to this device is already active".into(),
                    ));
                }
                let channels = channels.unwrap_or(cfg::DEFAULT_AUDIO_CHANNELS);
                let params = AudioCodecParams::try_new(channels)?;
                if let Some(rate) = sample_rate {
                    if rate != params.sample_rate {
                        return Err(Error::InvalidInput(format!(
                            "audio sample rate must be {}",
                            params.sample_rate
                        )));
                    }
                }
                (
                    StreamRequest {
                        stream_id: stream_id.clone(),
                        kind,
                        codec: cfg::AUDIO_CODEC.into(),
                        channels: Some(channels),
                        sample_rate: Some(params.sample_rate),
                        width: None,
                        height: None,
                    },
                    Some(channels),
                    Some(params.sample_rate),
                    None,
                    None,
                )
            }
            StreamKind::Video => {
                if self
                    .streams
                    .has_live(device_id, StreamKind::Video, StreamDirection::Send)
                {
                    return Err(Error::InvalidInput(
                        "a screen stream to this device is already active".into(),
                    ));
                }
                let width = width.unwrap_or(0);
                let height = height.unwrap_or(0);
                validate_video_dimensions(width, height)?;
                (
                    StreamRequest {
                        stream_id: stream_id.clone(),
                        kind,
                        codec: cfg::VIDEO_CODEC.into(),
                        channels: None,
                        sample_rate: None,
                        width: Some(width),
                        height: Some(height),
                    },
                    None,
                    None,
                    Some(width),
                    Some(height),
                )
            }
        };

        control_tx
            .send(Message::StreamRequest(request))
            .map_err(|_| Error::Internal("control connection is closed".into()))?;

        self.streams.insert(StreamEntry {
            id: stream_id.clone(),
            peer,
            kind,
            direction: StreamDirection::Send,
            status: StreamStatus::Pending,
            error: None,
            width,
            height,
            channels,
            sample_rate,
            created_at: Instant::now(),
            finished_at: None,
            task: None,
            recv_conn_tx: None,
        });
        self.publish();
        Ok(stream_id)
    }

    /// Locally stop a pending/active stream, optionally telling the peer.
    pub(super) fn stop_stream_with_reason(
        &mut self,
        stream_id: &str,
        notify_peer: bool,
    ) -> bool {
        let Some(entry) = self.streams.get(stream_id) else {
            return false;
        };
        if !entry.is_live() {
            return false;
        }
        let peer_id = entry.peer.id.clone();
        if notify_peer {
            self.send_stream_stop(&peer_id, stream_id);
        }
        if self.finish_stream(stream_id, StreamStatus::Ended, None) {
            self.publish();
            true
        } else {
            false
        }
    }

    /// Stop/fail every live stream with `peer_id` (disconnect or forget).
    pub(super) fn stop_streams_for_peer(
        &mut self,
        peer_id: &str,
        status: StreamStatus,
        reason: Option<&str>,
        notify_peer: bool,
    ) -> bool {
        let ids = self.streams.live_ids_for_peer(peer_id);
        let mut changed = false;
        for id in ids {
            if notify_peer {
                self.send_stream_stop(peer_id, &id);
            }
            changed |= self.finish_stream(&id, status, reason.map(str::to_string));
        }
        changed
    }

    /// Abort all stream tasks on node shutdown.
    pub(super) fn cancel_streams(&mut self) {
        self.streams.cancel_all(&self.media_sinks);
    }

    /// Common terminal transition: abort task, release sink and record state.
    fn finish_stream(
        &mut self,
        stream_id: &str,
        status: StreamStatus,
        error: Option<String>,
    ) -> bool {
        self.media_sinks.unregister(stream_id);
        let Some(entry) = self.streams.get_mut(stream_id) else {
            return false;
        };
        if !entry.is_live() {
            return false;
        }
        if let Some(task) = entry.task.take() {
            task.abort();
        }
        entry.recv_conn_tx = None;
        entry.status = status;
        entry.error = error;
        entry.finished_at = Some(Instant::now());
        true
    }

    fn send_stream_stop(&self, peer_id: &str, stream_id: &str) {
        if let Some(tx) = self.trusted.get(peer_id).map(|c| c.tx.clone()) {
            let _ = tx.send(Message::StreamStop(StreamStop {
                stream_id: stream_id.to_string(),
            }));
        }
    }

    // ----- incoming control messages --------------------------------------

    pub(super) fn on_stream_request(&mut self, peer_id: &str, request: StreamRequest) {
        let Some((control_tx, capabilities)) = self
            .trusted
            .get(peer_id)
            .map(|c| (c.tx.clone(), c.capabilities))
        else {
            return;
        };
        let control = &control_tx;
        let reject = |reason: &str, control: &mpsc::UnboundedSender<Message>| {
            tracing::debug!("declining stream {} from {peer_id}: {reason}", request.stream_id);
            let _ = control.send(Message::StreamResponse(StreamResponse {
                stream_id: request.stream_id.clone(),
                accepted: false,
            }));
        };

        if validate_stream_id(&request.stream_id).is_err() {
            reject("invalid stream id", &control);
            return;
        }
        if self.streams.contains(&request.stream_id) {
            reject("duplicate stream id", &control);
            return;
        }
        let permission = match request.kind {
            StreamKind::Audio => PERM_AUDIO,
            StreamKind::Video => PERM_SCREEN,
        };
        let capability = match request.kind {
            StreamKind::Audio => CAP_AUDIO_CAST,
            StreamKind::Video => CAP_SCREEN_CAST,
        };
        if capabilities & capability == 0 {
            reject("peer lacks media capability", control);
            return;
        }
        if !self.peer_has_permission(peer_id, permission) {
            reject("peer lacks permission", &control);
            return;
        }
        if self
            .streams
            .has_live(peer_id, request.kind, StreamDirection::Receive)
        {
            reject("a stream of this kind is already active", &control);
            return;
        }

        let (channels, sample_rate, width, height) = match request.kind {
            StreamKind::Audio => {
                if request.codec != cfg::AUDIO_CODEC {
                    reject("unsupported audio codec", &control);
                    return;
                }
                let channels = request.channels.unwrap_or(cfg::DEFAULT_AUDIO_CHANNELS);
                let sample_rate = request
                    .sample_rate
                    .unwrap_or(crate::streaming::OPUS_SAMPLE_RATE);
                let params = AudioCodecParams {
                    channels,
                    sample_rate,
                };
                if params.validate().is_err() {
                    reject("invalid audio parameters", &control);
                    return;
                }
                (Some(channels), Some(sample_rate), None, None)
            }
            StreamKind::Video => {
                if request.codec != cfg::VIDEO_CODEC {
                    reject("unsupported video codec", &control);
                    return;
                }
                let Some(width) = request.width else {
                    reject("missing video dimensions", &control);
                    return;
                };
                let Some(height) = request.height else {
                    reject("missing video dimensions", &control);
                    return;
                };
                if validate_video_dimensions(width, height).is_err() {
                    reject("invalid video dimensions", &control);
                    return;
                }
                (None, None, Some(width), Some(height))
            }
        };

        let Some(record) = self.trust.get_by_id(peer_id) else {
            reject("device is not paired", &control);
            return;
        };
        let Some(peer_conn) = self.trusted.get(peer_id) else {
            return;
        };
        let peer = StreamPeer {
            id: record.id.clone(),
            name: peer_conn.name.clone(),
            pin: record.pin.clone(),
        };

        // Install the receive task and connection slot before accepting.
        let (conn_tx, conn_rx) = oneshot::channel();
        let task = tokio::spawn(run_receive_task(
            conn_rx,
            request.stream_id.clone(),
            request.kind,
            channels,
            self.ev_tx.clone(),
            self.media_dispatch.clone(),
        ));
        self.streams.insert(StreamEntry {
            id: request.stream_id.clone(),
            peer,
            kind: request.kind,
            direction: StreamDirection::Receive,
            status: StreamStatus::Active,
            error: None,
            width,
            height,
            channels,
            sample_rate,
            created_at: Instant::now(),
            finished_at: None,
            task: Some(task),
            recv_conn_tx: Some(conn_tx),
        });

        if control
            .send(Message::StreamResponse(StreamResponse {
                stream_id: request.stream_id.clone(),
                accepted: true,
            }))
            .is_err()
        {
            self.finish_stream(
                &request.stream_id,
                StreamStatus::Failed,
                Some("Control connection closed".into()),
            );
        }
        self.publish();
    }

    pub(super) fn on_stream_response(&mut self, peer_id: &str, response: StreamResponse) {
        let Some(entry) = self.streams.get(&response.stream_id) else {
            tracing::debug!("ignoring stream response for {}", response.stream_id);
            return;
        };
        if entry.direction != StreamDirection::Send
            || entry.peer.id != peer_id
            || entry.status != StreamStatus::Pending
        {
            return;
        }
        if !response.accepted {
            if self.finish_stream(
                &response.stream_id,
                StreamStatus::Failed,
                Some("Declined by device".into()),
            ) {
                self.publish();
            }
            return;
        }

        let Some(control) = self.trusted.get(peer_id) else {
            if self.finish_stream(
                &response.stream_id,
                StreamStatus::Failed,
                Some("Device disconnected".into()),
            ) {
                self.publish();
            }
            return;
        };
        let addr = stream_data_addr(control);
        let (kind, channels, expected_pin) = match self.streams.get(&response.stream_id) {
            Some(entry) => (entry.kind, entry.channels, entry.peer.pin.clone()),
            None => return,
        };

        let frames_rx = self.media_sinks.register(&response.stream_id);
        let task = tokio::spawn(run_send_task(
            self.client_config.clone(),
            addr,
            expected_pin,
            response.stream_id.clone(),
            kind,
            channels,
            self.ev_tx.clone(),
            frames_rx,
        ));
        if let Some(entry) = self.streams.get_mut(&response.stream_id) {
            entry.status = StreamStatus::Active;
            entry.error = None;
            entry.task = Some(task);
        }
        self.publish();
    }

    pub(super) fn on_stream_stop(&mut self, peer_id: &str, stop: StreamStop) {
        let Some(entry) = self.streams.get(&stop.stream_id) else {
            return;
        };
        if entry.peer.id != peer_id || !entry.is_live() {
            return;
        }
        if self.finish_stream(&stop.stream_id, StreamStatus::Ended, None) {
            self.publish();
        }
    }

    // ----- dedicated media data connections / task outcomes ---------------

    /// Inbound media connection claimed a stream: verify pinned key and hand
    /// the TLS stream to its waiting receive task.
    pub(super) fn on_stream_data(&mut self, stream_id: String, conn: SecureConnection) {
        let slot = {
            let Some(entry) = self.streams.get_mut(&stream_id) else {
                tracing::debug!("media connection for unknown stream {stream_id}");
                return;
            };
            if entry.direction != StreamDirection::Receive
                || entry.status != StreamStatus::Active
                || entry.peer.pin != conn.peer_pin
            {
                tracing::debug!("unexpected media connection for stream {stream_id}");
                return;
            }
            entry.recv_conn_tx.take()
        };
        if let Some(slot) = slot {
            if slot.send(conn).is_err() {
                tracing::debug!("receive task already gone for stream {stream_id}");
            }
        } else {
            tracing::debug!("duplicate media connection for stream {stream_id}");
        }
    }

    pub(super) fn on_stream_finished(&mut self, stream_id: String, outcome: StreamOutcome) {
        let Some(entry) = self.streams.get(&stream_id) else {
            return;
        };
        if !entry.is_live() {
            return;
        }
        let peer_id = entry.peer.id.clone();
        let (status, error) = match outcome {
            StreamOutcome::Ended => (StreamStatus::Ended, None),
            StreamOutcome::Failed(reason) => (StreamStatus::Failed, Some(reason)),
        };
        // Best-effort peer notification so the far side stops a hung stream.
        self.send_stream_stop(&peer_id, &stream_id);
        if self.finish_stream(&stream_id, status, error) {
            self.publish();
        }
    }

    // ----- periodic maintenance -------------------------------------------

    pub(super) fn expire_pending_streams(&mut self, now: Instant) -> bool {
        let ids = self.streams.pending_ids(now);
        let mut changed = false;
        for id in ids {
            if self.finish_stream(
                &id,
                StreamStatus::Failed,
                Some("No response from device".into()),
            ) {
                changed = true;
            }
        }
        changed
    }

    pub(super) fn prune_streams(&mut self, now: Instant) -> bool {
        self.streams.prune(now)
    }
}

/// Data-connection address for a peer, matching the file-transfer rule.
fn stream_data_addr(control: &TrustedConn) -> SocketAddr {
    let port = if control.listen_port != 0 {
        control.listen_port
    } else {
        control.addr.port()
    };
    SocketAddr::new(control.addr.ip(), port)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::trust::TrustedDevice;

    fn test_entry(id: &str, status: StreamStatus, created_at: Instant, finished_at: Option<Instant>) -> StreamEntry {
        StreamEntry {
            id: id.to_string(),
            peer: StreamPeer {
                id: "peer".into(),
                name: "Peer".into(),
                pin: "pin".into(),
            },
            kind: StreamKind::Audio,
            direction: StreamDirection::Send,
            status,
            error: None,
            width: None,
            height: None,
            channels: Some(2),
            sample_rate: Some(48_000),
            created_at,
            finished_at,
            task: None,
            recv_conn_tx: None,
        }
    }

    #[test]
    fn store_tracks_live_streams_and_pending_expiry() {
        let store_timeout = cfg::REQUEST_TIMEOUT;
        let now = Instant::now();
        let stale_created = now - store_timeout - std::time::Duration::from_secs(1);
        let mut store = StreamStore::new();
        store.insert(test_entry("stale", StreamStatus::Pending, stale_created, None));
        store.insert(test_entry("fresh", StreamStatus::Pending, now, None));
        store.insert(test_entry(
            "done",
            StreamStatus::Ended,
            now,
            Some(now),
        ));

        assert!(store.contains("stale"));
        assert!(store.has_live("peer", StreamKind::Audio, StreamDirection::Send));
        assert!(!store.has_live("peer", StreamKind::Video, StreamDirection::Send));
        assert_eq!(store.live_ids_for_peer("peer"), vec!["stale", "fresh"]);
        assert_eq!(store.pending_ids(now), vec!["stale"]);
        assert_eq!(store.views().len(), 3);
    }

    #[test]
    fn store_prunes_expired_and_bounds_terminal_history() {
        let now = Instant::now();
        let old = cfg::FINISHED_TTL + std::time::Duration::from_secs(1);
        let mut store = StreamStore::new();
        store.insert(test_entry("live", StreamStatus::Active, now, None));
        store.insert(test_entry(
            "expired",
            StreamStatus::Ended,
            now - old,
            Some(now - old),
        ));
        for index in 0..cfg::MAX_TERMINAL_ENTRIES + 5 {
            store.insert(test_entry(
                &format!("done-{index}"),
                StreamStatus::Ended,
                now,
                Some(now),
            ));
        }

        assert!(store.prune(now));
        assert!(!store.prune(now));
        let views = store.views();
        assert_eq!(views.len(), 1 + cfg::MAX_TERMINAL_ENTRIES);
        assert!(views.iter().any(|view| view.id == "live"));
        assert!(views.iter().all(|view| view.id != "expired"));
        // Oldest terminal rows are dropped first.
        assert!(views.iter().all(|view| view.id != "done-0"));
        assert!(views.iter().any(|view| view.id == format!("done-{}", cfg::MAX_TERMINAL_ENTRIES + 4)));
    }

    #[tokio::test]
    async fn cancel_all_cleans_sinks_and_tasks() {
        let sinks = MediaSinks::new();
        let mut store = StreamStore::new();
        let mut entry = test_entry("s", StreamStatus::Active, Instant::now(), None);
        let rx = sinks.register("s");
        drop(rx);
        entry.task = Some(tokio::spawn(async {
            std::future::pending::<()>().await;
        }));
        store.insert(entry);
        store.cancel_all(&sinks);
        assert!(store.views().is_empty());
        assert!(sinks.send("s", crate::streaming::MediaFrame::Audio(vec![1])).is_err());
    }

    #[test]
    fn trusted_device_permission_defaults_include_media() {
        let device = TrustedDevice::new("id".into(), "Peer".into(), "pin".into());
        assert_ne!(device.permissions & PERM_AUDIO, 0);
        assert_ne!(device.permissions & PERM_SCREEN, 0);
    }
}

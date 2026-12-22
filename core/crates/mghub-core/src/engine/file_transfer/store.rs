//! In-memory transfer table and entry lifecycle.
//!
//! This file contains no networking or Tokio tasks: it is the data model the
//! supervisor mutates while applying commands and engine events.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Instant;

use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use crate::config::transfer as cfg;
use crate::error::{Error, Result};
use crate::protocol::TransferOffer;
use crate::state::{TransferDirection, TransferStatus, TransferView};
use crate::transfer;
use crate::transport::SecureConnection;

use super::TRANSFER_TERMINAL_TTL;

/// An unanswered offer that expired and was marked cancelled.
pub(super) struct ExpiredPending {
    pub(super) id: String,
    pub(super) peer_id: String,
    /// Incoming offers should be declined on the wire so the sender can stop
    /// waiting; outgoing offers only need local cleanup.
    pub(super) incoming: bool,
}

/// Peer metadata captured when a transfer starts. Keeping it owned means a
/// transfer can finish rendering correctly even after the trust record changes.
pub(super) struct TransferPeer {
    pub(super) id: String,
    pub(super) name: String,
    /// Pinned key of the peer; inbound data connections must present it.
    pub(super) pin: String,
}

impl TransferPeer {
    pub(super) fn new(id: String, name: String, pin: String) -> Self {
        Self { id, name, pin }
    }
}

/// Mutable lifecycle fields of a transfer, kept separate from its immutable
/// identity so terminal-state transitions stay in one place.
pub(super) struct TransferLifecycle {
    pub(super) bytes_transferred: u64,
    pub(super) status: TransferStatus,
    pub(super) error: Option<String>,
    pub(super) sha256: Option<String>,
    /// Set when the transfer reaches a terminal state; drives TTL pruning.
    pub(super) finished_at: Option<Instant>,
    /// Creation time, used to expire unanswered offers.
    pub(super) created_at: Instant,
}

impl TransferLifecycle {
    pub(super) fn pending() -> Self {
        Self {
            bytes_transferred: 0,
            status: TransferStatus::Pending,
            error: None,
            sha256: None,
            finished_at: None,
            created_at: Instant::now(),
        }
    }

    pub(super) fn is_live(&self) -> bool {
        matches!(
            self.status,
            TransferStatus::Pending | TransferStatus::Active
        )
    }

    pub(super) fn is_terminal(&self) -> bool {
        self.finished_at.is_some()
    }

    /// Mark a transfer finished. Returns `false` if it was already terminal so
    /// callers never overwrite a completed result with a late failure.
    pub(super) fn finish(&mut self, status: TransferStatus, error: Option<String>) -> bool {
        if self.is_terminal() {
            return false;
        }
        self.status = status;
        self.error = error;
        self.finished_at = Some(Instant::now());
        true
    }

    pub(super) fn should_keep(&self, now: Instant) -> bool {
        self.finished_at
            .map_or(true, |finished| now.duration_since(finished) <= TRANSFER_TERMINAL_TTL)
    }

    pub(super) fn pending_expired(&self, now: Instant) -> bool {
        self.status == TransferStatus::Pending
            && now.duration_since(self.created_at) > cfg::PENDING_TTL
    }
}

/// One transfer tracked by the supervisor, from offer until TTL pruning.
pub(super) struct TransferEntry {
    pub(super) id: String,
    pub(super) peer: TransferPeer,
    pub(super) file_name: String,
    pub(super) file_size: u64,
    pub(super) direction: TransferDirection,
    /// Source path on the sender, final destination on the receiver.
    pub(super) local_path: Option<PathBuf>,
    /// Monotonic insertion order for stable UI lists.
    pub(super) created_seq: u64,
    pub(super) lifecycle: TransferLifecycle,
    /// Running send/receive stream task (aborted on cancel).
    pub(super) task: Option<JoinHandle<()>>,
    /// Receiver side: hand-off slot for the authenticated data connection.
    pub(super) recv_conn_tx: Option<oneshot::Sender<SecureConnection>>,
}

impl TransferEntry {
    pub(super) fn outgoing(id: String, peer: TransferPeer, file: OutgoingFile) -> Self {
        Self {
            id,
            peer,
            file_name: file.file_name,
            file_size: file.file_size,
            direction: TransferDirection::Send,
            local_path: Some(file.path),
            created_seq: 0,
            lifecycle: TransferLifecycle::pending(),
            task: None,
            recv_conn_tx: None,
        }
    }

    pub(super) fn incoming(offer: TransferOffer, peer: TransferPeer) -> Self {
        Self {
            id: offer.transfer_id,
            peer,
            file_name: offer.file_name,
            file_size: offer.file_size,
            direction: TransferDirection::Receive,
            local_path: None,
            created_seq: 0,
            lifecycle: TransferLifecycle::pending(),
            task: None,
            recv_conn_tx: None,
        }
    }

    fn view(&self) -> TransferView {
        TransferView {
            id: self.id.clone(),
            peer_id: self.peer.id.clone(),
            peer_name: self.peer.name.clone(),
            file_name: self.file_name.clone(),
            file_size: self.file_size,
            bytes_transferred: self.lifecycle.bytes_transferred,
            direction: self.direction,
            status: self.lifecycle.status,
            error: self.lifecycle.error.clone(),
            path: self
                .local_path
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned()),
            sha256: self.lifecycle.sha256.clone(),
        }
    }
}

/// All transfer state owned by the supervisor.
///
/// Keeping insertion ordering here (instead of a second supervisor field) makes
/// it impossible for the sequence counter and the map to drift apart.
pub(crate) struct TransferStore {
    entries: HashMap<String, TransferEntry>,
    next_seq: u64,
}

impl TransferStore {
    pub(crate) fn new() -> Self {
        Self {
            entries: HashMap::new(),
            next_seq: 0,
        }
    }

    /// Insert a new entry, assigning its stable UI ordering.
    pub(super) fn insert(&mut self, mut entry: TransferEntry) {
        self.next_seq += 1;
        entry.created_seq = self.next_seq;
        self.entries.insert(entry.id.clone(), entry);
    }

    pub(super) fn get(&self, id: &str) -> Option<&TransferEntry> {
        self.entries.get(id)
    }

    pub(super) fn get_mut(&mut self, id: &str) -> Option<&mut TransferEntry> {
        self.entries.get_mut(id)
    }

    pub(super) fn contains(&self, id: &str) -> bool {
        self.entries.contains_key(id)
    }

    /// Snapshot in insertion order; UIs render newest first themselves.
    pub(crate) fn views(&self) -> Vec<TransferView> {
        let mut entries: Vec<&TransferEntry> = self.entries.values().collect();
        entries.sort_by_key(|entry| entry.created_seq);
        entries.into_iter().map(TransferEntry::view).collect()
    }

    /// Abort every stream task and drop hand-off slots. Used only at shutdown,
    /// where dropping the connection senders closes any remaining TLS streams.
    pub(crate) fn cancel_all(&mut self) {
        for (_, entry) in self.entries.drain() {
            if let Some(task) = entry.task {
                task.abort();
            }
        }
    }

    /// Drop terminal entries after their UI display window. Returns whether the
    /// table changed so the caller knows to republish state.
    pub(crate) fn prune(&mut self, now: Instant) -> bool {
        let before = self.entries.len();
        self.entries.retain(|_, entry| entry.lifecycle.should_keep(now));
        self.entries.len() != before
    }

    /// Expire unanswered offers older than `PENDING_TTL`, marking them
    /// cancelled so they remain visible for the terminal display window.
    pub(super) fn expire_pending(&mut self, now: Instant) -> Vec<ExpiredPending> {
        let mut expired = Vec::new();
        for entry in self.entries.values_mut() {
            if entry.lifecycle.pending_expired(now) {
                entry
                    .lifecycle
                    .finish(TransferStatus::Cancelled, Some("Offer expired".into()));
                expired.push(ExpiredPending {
                    id: entry.id.clone(),
                    peer_id: entry.peer.id.clone(),
                    incoming: entry.direction == TransferDirection::Receive,
                });
            }
        }
        expired
    }

    /// Number of pending offers in the table (both directions).
    pub(super) fn pending_count(&self) -> usize {
        self.entries
            .values()
            .filter(|entry| entry.lifecycle.status == TransferStatus::Pending)
            .count()
    }

    /// Number of pending offers associated with one peer.
    pub(super) fn pending_count_for_peer(&self, peer_id: &str) -> usize {
        self.entries
            .values()
            .filter(|entry| {
                entry.peer.id == peer_id && entry.lifecycle.status == TransferStatus::Pending
            })
            .count()
    }

    /// Paths reserved by in-flight receives so two simultaneous transfers
    /// cannot race to the same final filename. Terminal entries are skipped:
    /// a completed file is already covered by the `exists()` check, while a
    /// failed/cancelled file never appeared on disk.
    pub(super) fn reserved_receive_paths(&self) -> Vec<PathBuf> {
        self.entries
            .values()
            .filter(|entry| {
                entry.direction == TransferDirection::Receive && entry.lifecycle.is_live()
            })
            .filter_map(|entry| entry.local_path.clone())
            .collect()
    }

    pub(super) fn live_ids_for_peer(&self, peer_id: &str) -> Vec<String> {
        self.entries
            .iter()
            .filter(|(_, entry)| entry.peer.id == peer_id && entry.lifecycle.is_live())
            .map(|(id, _)| id.clone())
            .collect()
    }

    pub(super) fn pending_ids_for_peer(&self, peer_id: &str) -> Vec<String> {
        self.entries
            .iter()
            .filter(|(_, entry)| {
                entry.peer.id == peer_id && entry.lifecycle.status == TransferStatus::Pending
            })
            .map(|(id, _)| id.clone())
            .collect()
    }
}

/// A local file that passed send-side validation.
pub(super) struct OutgoingFile {
    pub(super) path: PathBuf,
    pub(super) file_name: String,
    pub(super) file_size: u64,
}

impl OutgoingFile {
    /// Validate path/name/size before the peer ever sees an offer. The receiver
    /// repeats the name checks, but failing early keeps obvious mistakes local.
    pub(super) fn inspect(path: PathBuf) -> Result<Self> {
        let metadata = std::fs::metadata(&path)
            .map_err(|e| Error::InvalidInput(format!("cannot read {}: {e}", path.display())))?;
        if !metadata.is_file() {
            return Err(Error::InvalidInput(format!(
                "{} is not a regular file",
                path.display()
            )));
        }
        transfer::validate_file_size(metadata.len())?;
        let file_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| Error::InvalidInput("file name is not valid UTF-8".into()))?
            .to_string();
        transfer::validate_file_name(&file_name)?;
        Ok(Self {
            path,
            file_name,
            file_size: metadata.len(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn incoming(id: &str, peer_id: &str) -> TransferEntry {
        TransferEntry::incoming(
            TransferOffer {
                transfer_id: id.into(),
                file_name: "file.txt".into(),
                file_size: 10,
            },
            TransferPeer::new(peer_id.into(), "Peer".into(), "pin".into()),
        )
    }

    #[test]
    fn pending_offers_expire_and_are_pruned_after_terminal_ttl() {
        let mut store = TransferStore::new();
        store.insert(incoming("t1", "peer-a"));
        store.insert(incoming("t2", "peer-a"));
        store.insert(incoming("t3", "peer-b"));
        assert_eq!(store.pending_count(), 3);
        assert_eq!(store.pending_count_for_peer("peer-a"), 2);
        assert_eq!(store.pending_count_for_peer("peer-b"), 1);

        assert!(store.expire_pending(Instant::now()).is_empty());
        let now = Instant::now() + cfg::PENDING_TTL + Duration::from_secs(1);
        let expired = store.expire_pending(now);
        assert_eq!(expired.len(), 3);
        assert!(expired.iter().all(|offer| offer.incoming));
        assert_eq!(store.pending_count(), 0);

        let entry = store.get("t1").unwrap();
        assert_eq!(entry.lifecycle.status, TransferStatus::Cancelled);
        assert_eq!(entry.lifecycle.error.as_deref(), Some("Offer expired"));

        // Expired offers stay visible for the terminal display window.
        assert!(!store.prune(Instant::now()));
        assert!(store.prune(Instant::now() + TRANSFER_TERMINAL_TTL + Duration::from_secs(1)));
        assert!(store.get("t1").is_none());
    }
}


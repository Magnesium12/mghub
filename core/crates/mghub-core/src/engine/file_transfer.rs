//! Supervisor-side file-transfer orchestration.
//!
//! File bytes never travel on the control connection: every accepted transfer
//! gets its own pinned TLS connection. That keeps a multi-gigabyte file from
//! delaying pairing, heartbeats or other control messages, and lets either side
//! cancel a stream by dropping just that connection.
//!
//! The wire format itself (chunks, trailer, partial files) lives in
//! [`crate::transfer`]. The data model and stream tasks live in the `store` and
//! `stream` submodules; this file wires them into the supervisor's commands and
//! engine events.
//!
//! Invariants worth preserving when editing:
//! - The receive task and its data-connection hand-off slot are installed
//!   *before* the acceptance response is sent. A fast sender may dial as soon
//!   as it sees that response, so the slot must already exist.
//! - An inbound data connection is matched by transfer id *and* pinned key.
//!   Anything else is dropped before it can touch the filesystem.
//! - Terminal entries stay in the table for [`TRANSFER_TERMINAL_TTL`] so the UI
//!   can show "completed"/"failed" instead of the row disappearing instantly.

mod store;
mod stream;

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use tokio::sync::{mpsc, oneshot};

use self::store::{OutgoingFile, TransferEntry, TransferPeer};
use self::stream::{run_receive_task, run_send_task};
use super::{try_send_control, Supervisor, TrustedConn};
use crate::config::transfer as cfg;
use crate::error::{Error, Result};
use crate::protocol::{Message, TransferCancel, TransferOffer, TransferResponse};
use crate::state::{TransferDirection, TransferStatus};
use crate::transfer;
use crate::transport::SecureConnection;
use crate::trust::PERM_FILES;

pub(crate) use self::store::TransferStore;

/// How long a receiver waits for the sender's data connection after accepting.
pub(super) const TRANSFER_CONNECT_TIMEOUT: Duration = cfg::CONNECT_TIMEOUT;
/// Finished/failed/cancelled transfers stay visible in UI state this long.
pub(super) const TRANSFER_TERMINAL_TTL: Duration = cfg::TERMINAL_TTL;
/// Minimum spacing between progress state publications per transfer.
pub(super) const PROGRESS_PUBLISH_INTERVAL: Duration = cfg::PROGRESS_PUBLISH_INTERVAL;

/// Final result reported by a background stream task.
pub(super) enum TransferOutcome {
    Completed { sha256: String },
    Failed(String),
}

/// Snapshot of a pending incoming offer, used to answer it after validation.
struct PendingIncoming {
    id: String,
    peer_id: String,
    file_name: String,
    file_size: u64,
}

/// Control channel plus peer metadata for a trusted, connected device.
struct PeerControl {
    tx: mpsc::Sender<Message>,
    peer: TransferPeer,
}

impl Supervisor {
    // ----- commands --------------------------------------------------------

    /// Validate a send request and send `TransferOffer` on the peer's control
    /// connection. The data connection is only opened after the receiver
    /// answers with an accepting `TransferResponse`.
    pub(super) fn start_send_file(&mut self, device_id: &str, path: PathBuf) -> Result<String> {
        let peer_control = self.peer_control(device_id)?;
        let file = OutgoingFile::inspect(path)?;

        let transfer_id = crate::util::random_device_id();
        try_send_control(
            &peer_control.tx,
            Message::TransferOffer(TransferOffer {
                transfer_id: transfer_id.clone(),
                file_name: file.file_name.clone(),
                file_size: file.file_size,
            }),
        )?;

        self.transfers.insert(TransferEntry::outgoing(
            transfer_id.clone(),
            peer_control.peer,
            file,
        ));
        self.publish();
        Ok(transfer_id)
    }

    /// Apply the local user's answer to an incoming file offer.
    pub(super) fn respond_transfer(
        &mut self,
        transfer_id: &str,
        accept: bool,
        save_dir: Option<PathBuf>,
    ) -> Result<()> {
        let pending = self.pending_incoming(transfer_id)?;
        let Some(control_tx) = self.trusted.get(&pending.peer_id).map(|c| c.tx.clone()) else {
            // The peer disconnected while the offer awaited the user.
            self.fail_transfer(transfer_id, "Device disconnected".into());
            return Err(Error::Closed);
        };

        if accept {
            self.accept_incoming(pending, control_tx, save_dir)
        } else {
            self.decline_incoming(pending.id, control_tx)
        }
    }

    // ----- cancellation ----------------------------------------------------

    /// Cancel a pending/active transfer locally (aborting its task closes any
    /// data stream and drops partial files) and optionally notify the peer.
    pub(super) fn cancel_transfer_with_reason(
        &mut self,
        transfer_id: &str,
        reason: &str,
        notify_peer: bool,
        from_peer_id: Option<&str>,
    ) -> bool {
        let Some(entry) = self.transfers.get(transfer_id) else {
            return false;
        };
        if !entry.lifecycle.is_live() {
            return false;
        }
        if !cancel_owned_by(&entry.peer.id, from_peer_id) {
            tracing::debug!(
                "ignoring cancel for transfer {transfer_id}: sender {} does not own it",
                from_peer_id.unwrap_or_default()
            );
            return false;
        }
        let peer_id = entry.peer.id.clone();
        if notify_peer {
            self.send_transfer_cancel(&peer_id, transfer_id);
        }
        if self.finish_transfer(transfer_id, TransferStatus::Cancelled, Some(reason.to_string())) {
            self.publish();
            return true;
        }
        false
    }

    /// Cancel all pending/active transfers with `peer_id` (used before
    /// dropping the peer's control connection or forgetting the device).
    pub(super) fn cancel_transfers_for_peer(
        &mut self,
        peer_id: &str,
        reason: &str,
        notify_peer: bool,
    ) {
        let ids = self.transfers.live_ids_for_peer(peer_id);
        if ids.is_empty() {
            return;
        }
        if notify_peer {
            for id in &ids {
                self.send_transfer_cancel(peer_id, id);
            }
        }
        for id in ids {
            self.finish_transfer(&id, TransferStatus::Cancelled, Some(reason.to_string()));
        }
    }

    /// Pending offers die with the peer's control connection. Active data
    /// streams are on their own TLS connection and may still complete.
    pub(super) fn fail_pending_for_peer(&mut self, peer_id: &str, reason: &str) -> bool {
        let ids = self.transfers.pending_ids_for_peer(peer_id);
        let mut changed = false;
        for id in ids {
            changed |= self.finish_transfer(&id, TransferStatus::Failed, Some(reason.to_string()));
        }
        changed
    }

    /// Mark a transfer failed, aborting its stream task and publishing state.
    fn fail_transfer(&mut self, transfer_id: &str, reason: String) {
        if self.finish_transfer(transfer_id, TransferStatus::Failed, Some(reason)) {
            self.publish();
        }
    }

    /// Common terminal transition: abort any stream task, drop the data
    /// hand-off slot and update lifecycle fields. Does not publish so callers
    /// can batch several transitions into one state snapshot.
    fn finish_transfer(
        &mut self,
        transfer_id: &str,
        status: TransferStatus,
        error: Option<String>,
    ) -> bool {
        let Some(entry) = self.transfers.get_mut(transfer_id) else {
            return false;
        };
        if entry.lifecycle.is_terminal() {
            return false;
        }
        if let Some(task) = entry.task.take() {
            task.abort();
        }
        entry.recv_conn_tx = None;
        entry.lifecycle.finish(status, error)
    }

    fn send_transfer_cancel(&self, peer_id: &str, transfer_id: &str) {
        if let Some(tx) = self.trusted.get(peer_id).map(|c| c.tx.clone()) {
            let _ = tx.try_send(Message::TransferCancel(TransferCancel {
                transfer_id: transfer_id.to_string(),
            }));
        }
    }

    // ----- incoming messages ----------------------------------------------

    pub(super) fn on_transfer_offer(&mut self, peer_id: &str, offer: TransferOffer) {
        let Some(control) = self.peer_control(peer_id).ok() else {
            return;
        };

        // Rejections always answer the sender so its pending offer cannot hang.
        if let Some(reason) = self.offer_rejection(peer_id, &offer) {
            tracing::debug!(
                "declining transfer {} from {peer_id}: {reason}",
                offer.transfer_id
            );
            let _ = control.tx.try_send(Message::TransferResponse(TransferResponse {
                transfer_id: offer.transfer_id,
                accepted: false,
            }));
            return;
        }

        self.transfers
            .insert(TransferEntry::incoming(offer, control.peer));
        self.publish();
    }

    /// Validate an offer before it becomes visible to the local user. Every
    /// failure path returns a short reason for logs; the wire response is just
    /// `accepted: false`.
    fn offer_rejection(&self, peer_id: &str, offer: &TransferOffer) -> Option<&'static str> {
        let permissions = self
            .trust
            .get_by_id(peer_id)
            .map(|record| record.permissions)
            .unwrap_or(0);
        validate_offer(
            offer,
            permissions,
            self.transfers.contains(&offer.transfer_id),
            self.transfers.pending_count(),
            self.transfers.pending_count_for_peer(peer_id),
        )
    }

    /// Expire unanswered offers so a peer cannot leave pending entries in the
    /// table forever. Incoming offers are declined on the wire as well.
    pub(super) fn expire_pending_transfers(&mut self, now: Instant) -> bool {
        let expired = self.transfers.expire_pending(now);
        if expired.is_empty() {
            return false;
        }
        for offer in expired {
            if offer.incoming {
                if let Some(tx) = self.trusted.get(&offer.peer_id).map(|c| c.tx.clone()) {
                    let _ = tx.try_send(Message::TransferResponse(TransferResponse {
                        transfer_id: offer.id,
                        accepted: false,
                    }));
                }
            }
        }
        true
    }

    pub(super) fn on_transfer_response(&mut self, peer_id: &str, response: TransferResponse) {
        if !self.is_pending_outgoing(&response.transfer_id, peer_id) {
            tracing::debug!("ignoring transfer response for {}", response.transfer_id);
            return;
        }
        if !response.accepted {
            if self.finish_transfer(
                &response.transfer_id,
                TransferStatus::Cancelled,
                Some("Declined by peer".into()),
            ) {
                self.publish();
            }
            return;
        }
        self.start_outgoing_stream(&response.transfer_id, peer_id);
    }

    fn is_pending_outgoing(&self, transfer_id: &str, peer_id: &str) -> bool {
        self.transfers.get(transfer_id).is_some_and(|entry| {
            entry.direction == TransferDirection::Send
                && entry.peer.id == peer_id
                && entry.lifecycle.status == TransferStatus::Pending
        })
    }

    /// The receiver accepted: dial the dedicated data connection and start
    /// streaming. The control connection's source port is ephemeral when the
    /// peer dialed us, so use the listen port advertised in its `Hello`.
    fn start_outgoing_stream(&mut self, transfer_id: &str, peer_id: &str) {
        let Some(control) = self.trusted.get(peer_id) else {
            self.fail_transfer(transfer_id, "Device disconnected".into());
            return;
        };
        let addr = data_addr(control);
        let Some(entry) = self.transfers.get(transfer_id) else {
            return;
        };
        let expected_pin = entry.peer.pin.clone();
        let Some(file_path) = entry.local_path.clone() else {
            self.fail_transfer(transfer_id, "Missing source file".into());
            return;
        };
        let file_size = entry.file_size;

        let task = tokio::spawn(run_send_task(
            self.client_config.clone(),
            addr,
            expected_pin,
            transfer_id.to_string(),
            file_path,
            file_size,
            self.ev_tx.clone(),
        ));
        if let Some(entry) = self.transfers.get_mut(transfer_id) {
            entry.lifecycle.status = TransferStatus::Active;
            entry.task = Some(task);
        }
        self.publish();
    }

    // ----- inbound data connections / progress ----------------------------

    /// Inbound data connection claimed a transfer: verify the pinned key and
    /// hand the stream to the waiting receive task.
    pub(super) fn on_transfer_data(&mut self, transfer_id: String, conn: SecureConnection) {
        let Some(slot) = self.take_data_slot(&transfer_id, &conn.peer_pin) else {
            return;
        };
        if slot.send(conn).is_err() {
            tracing::debug!("receive task already gone for transfer {transfer_id}");
        }
    }

    fn take_data_slot(
        &mut self,
        transfer_id: &str,
        peer_pin: &str,
    ) -> Option<oneshot::Sender<SecureConnection>> {
        let Some(entry) = self.transfers.get_mut(transfer_id) else {
            tracing::debug!("transfer data connection for unknown transfer {transfer_id}");
            return None;
        };
        if entry.direction != TransferDirection::Receive
            || entry.lifecycle.status != TransferStatus::Active
        {
            tracing::debug!("unexpected data connection for transfer {transfer_id}");
            return None;
        }
        if entry.peer.pin != peer_pin {
            tracing::warn!("transfer data connection pin mismatch for {transfer_id}");
            return None;
        }
        let slot = entry.recv_conn_tx.take();
        if slot.is_none() {
            tracing::debug!("duplicate data connection for transfer {transfer_id}");
        }
        slot
    }

    /// Apply a throttled progress update from a stream task. Progress only
    /// moves forward and never exceeds the declared file size.
    pub(super) fn on_transfer_progress(&mut self, transfer_id: &str, bytes: u64) {
        let changed = self.transfers.get_mut(transfer_id).is_some_and(|entry| {
            if entry.lifecycle.status == TransferStatus::Active
                && bytes > entry.lifecycle.bytes_transferred
            {
                entry.lifecycle.bytes_transferred = bytes.min(entry.file_size);
                true
            } else {
                false
            }
        });
        if changed {
            self.publish();
        }
    }

    /// Record the final result of a stream task. Late events for a transfer
    /// that was already cancelled are ignored by the lifecycle guard.
    pub(super) fn on_transfer_finished(&mut self, transfer_id: String, outcome: TransferOutcome) {
        match outcome {
            TransferOutcome::Completed { sha256 } => {
                if self.complete_transfer(&transfer_id, sha256) {
                    self.publish();
                }
            }
            TransferOutcome::Failed(reason) => self.fail_transfer(&transfer_id, reason),
        }
    }

    fn complete_transfer(&mut self, transfer_id: &str, sha256: String) -> bool {
        let Some(entry) = self.transfers.get_mut(transfer_id) else {
            return false;
        };
        if entry.lifecycle.is_terminal() {
            return false;
        }
        entry.task = None;
        entry.recv_conn_tx = None;
        entry.lifecycle.bytes_transferred = entry.file_size;
        entry.lifecycle.sha256 = Some(sha256);
        entry.lifecycle.finish(TransferStatus::Completed, None)
    }

    // ----- accept / decline helpers ---------------------------------------

    fn pending_incoming(&self, transfer_id: &str) -> Result<PendingIncoming> {
        let Some(entry) = self.transfers.get(transfer_id) else {
            return Err(Error::InvalidInput("unknown transfer".into()));
        };
        if entry.direction != TransferDirection::Receive {
            return Err(Error::InvalidInput(
                "only incoming offers can be accepted or declined".into(),
            ));
        }
        if entry.lifecycle.status != TransferStatus::Pending {
            return Err(Error::InvalidInput("transfer is no longer pending".into()));
        }
        Ok(PendingIncoming {
            id: entry.id.clone(),
            peer_id: entry.peer.id.clone(),
            file_name: entry.file_name.clone(),
            file_size: entry.file_size,
        })
    }

    fn decline_incoming(
        &mut self,
        transfer_id: String,
        control_tx: mpsc::Sender<Message>,
    ) -> Result<()> {
        let _ = control_tx.try_send(Message::TransferResponse(TransferResponse {
            transfer_id: transfer_id.clone(),
            accepted: false,
        }));
        if self.finish_transfer(&transfer_id, TransferStatus::Cancelled, Some("Declined".into())) {
            self.publish();
        }
        Ok(())
    }

    fn accept_incoming(
        &mut self,
        pending: PendingIncoming,
        control_tx: mpsc::Sender<Message>,
        save_dir: Option<PathBuf>,
    ) -> Result<()> {
        let final_path = self.receive_destination(save_dir, &pending.file_name)?;
        let space_dir = final_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        if let Err(error) = transfer::ensure_free_space(space_dir, pending.file_size) {
            let _ = control_tx.try_send(Message::TransferResponse(TransferResponse {
                transfer_id: pending.id.clone(),
                accepted: false,
            }));
            self.fail_transfer(&pending.id, error.to_string());
            return Err(error);
        }

        // Install the hand-off slot and receive task BEFORE acknowledging, so
        // the sender's data connection can never arrive before we can accept it.
        let (conn_tx, conn_rx) = oneshot::channel();
        let task = tokio::spawn(run_receive_task(
            conn_rx,
            pending.id.clone(),
            pending.file_size,
            final_path.clone(),
            self.ev_tx.clone(),
        ));
        if let Some(entry) = self.transfers.get_mut(&pending.id) {
            entry.lifecycle.status = TransferStatus::Active;
            entry.local_path = Some(final_path);
            entry.recv_conn_tx = Some(conn_tx);
            entry.task = Some(task);
        }

        if let Err(error) = try_send_control(
            &control_tx,
            Message::TransferResponse(TransferResponse {
                transfer_id: pending.id.clone(),
                accepted: true,
            }),
        ) {
            self.fail_transfer(&pending.id, error.to_string());
            return Err(error);
        }
        self.publish();
        Ok(())
    }

    /// Resolve the destination folder, create it and pick a non-colliding file
    /// name. Paths reserved by other active receives are avoided so two
    /// simultaneous transfers cannot race to the same final name.
    fn receive_destination(
        &self,
        save_dir: Option<PathBuf>,
        file_name: &str,
    ) -> Result<PathBuf> {
        // The UI may pass a user-chosen folder; headless/platform callers use
        // `<data_dir>/incoming` so received files have a predictable home.
        let dir = save_dir.unwrap_or_else(|| self.data_dir.join("incoming"));
        std::fs::create_dir_all(&dir)
            .map_err(|e| Error::InvalidInput(format!("cannot create {}: {e}", dir.display())))?;
        let metadata = std::fs::metadata(&dir)
            .map_err(|e| Error::InvalidInput(format!("cannot use {}: {e}", dir.display())))?;
        if !metadata.is_dir() {
            return Err(Error::InvalidInput(format!(
                "{} is not a directory",
                dir.display()
            )));
        }
        let reserved = self.transfers.reserved_receive_paths();
        Ok(transfer::pick_destination(&dir, file_name, &reserved))
    }

    /// Trusted record plus live control connection for `device_id`. The record
    /// supplies the pinned key; the live connection supplies the write channel.
    fn peer_control(&self, device_id: &str) -> Result<PeerControl> {
        let record = self
            .trust
            .get_by_id(device_id)
            .ok_or_else(|| Error::InvalidInput("device is not paired".into()))?;
        let control = self
            .trusted
            .get(device_id)
            .ok_or_else(|| Error::InvalidInput("device is offline".into()))?;
        Ok(PeerControl {
            tx: control.tx.clone(),
            peer: TransferPeer::new(record.id.clone(), control.name.clone(), record.pin.clone()),
        })
    }
}

/// Local cancellation (`from_peer_id == None`) may cancel any transfer;
/// peer-originated cancellation may only cancel a transfer owned by that peer.
fn cancel_owned_by(owner_peer_id: &str, from_peer_id: Option<&str>) -> bool {
    match from_peer_id {
        Some(peer_id) => peer_id == owner_peer_id,
        None => true,
    }
}

/// Validate a peer offer against limits and the peer's current permissions.
/// Every failure path returns a short reason for logs; the wire response is
/// just `accepted: false`.
fn validate_offer(
    offer: &TransferOffer,
    permissions: u32,
    duplicate: bool,
    pending_total: usize,
    pending_for_peer: usize,
) -> Option<&'static str> {
    if permissions & PERM_FILES == 0 {
        return Some("peer lacks file permission");
    }
    if let Err(e) = transfer::validate_transfer_id(&offer.transfer_id) {
        tracing::debug!("invalid transfer id: {e}");
        return Some("invalid transfer id");
    }
    if duplicate {
        return Some("duplicate transfer id");
    }
    if let Err(e) = transfer::validate_file_name(&offer.file_name) {
        tracing::debug!("invalid file name: {e}");
        return Some("invalid file name");
    }
    if transfer::validate_file_size(offer.file_size).is_err() {
        return Some("file too large");
    }
    if pending_for_peer >= cfg::MAX_PENDING_OFFERS_PER_PEER {
        return Some("too many pending offers from peer");
    }
    if pending_total >= cfg::MAX_PENDING_OFFERS {
        return Some("too many pending offers");
    }
    None
}

/// Data-connection address for a peer. Prefer the advertised listen port; the
/// fallback only exists for old peers that did not send one.
fn data_addr(control: &TrustedConn) -> SocketAddr {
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

    fn offer(file_size: u64) -> TransferOffer {
        TransferOffer {
            transfer_id: "transfer-1".into(),
            file_name: "file.bin".into(),
            file_size,
        }
    }

    #[test]
    fn peer_cancel_requires_transfer_ownership() {
        assert!(cancel_owned_by("peer-a", None));
        assert!(cancel_owned_by("peer-a", Some("peer-a")));
        assert!(!cancel_owned_by("peer-a", Some("peer-b")));
    }

    #[test]
    fn validate_offer_rejects_oversize_and_excess_pending() {
        assert!(validate_offer(&offer(10), PERM_FILES, false, 0, 0).is_none());
        assert_eq!(
            validate_offer(&offer(cfg::MAX_FILE_SIZE + 1), PERM_FILES, false, 0, 0),
            Some("file too large")
        );
        assert_eq!(
            validate_offer(&offer(10), PERM_FILES, false, 0, cfg::MAX_PENDING_OFFERS_PER_PEER),
            Some("too many pending offers from peer")
        );
        assert_eq!(
            validate_offer(&offer(10), PERM_FILES, false, cfg::MAX_PENDING_OFFERS, 0),
            Some("too many pending offers")
        );
        assert_eq!(
            validate_offer(&offer(10), 0, false, 0, 0),
            Some("peer lacks file permission")
        );
    }
}


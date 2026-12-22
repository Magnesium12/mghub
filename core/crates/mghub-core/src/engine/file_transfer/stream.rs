//! Background send/receive tasks and throttled progress reporting.
//!
//! These tasks own only one transfer's TLS connection and report coarse events
//! back to the supervisor; all shared state stays inside `TransferStore`.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use rustls::ClientConfig;
use tokio::io::AsyncWriteExt as _;
use tokio::sync::oneshot;
use tokio::time::timeout;

use super::super::{EngineEvent, EventTx, CONNECTION_WRITE_TIMEOUT, HANDSHAKE_TIMEOUT};
use super::{TransferOutcome, PROGRESS_PUBLISH_INTERVAL, TRANSFER_CONNECT_TIMEOUT};
use crate::error::{Error, Result};
use crate::protocol::{write_message, Message, TransferOpen};
use crate::transfer;
use crate::transport::{self, SecureConnection};

/// Rate-limits transfer progress events so a fast LAN transfer does not flood
/// the state channel with one update per 1 MiB chunk.
struct ProgressReporter {
    ev_tx: EventTx,
    transfer_id: String,
    last_emit: Option<Instant>,
}

impl ProgressReporter {
    fn new(ev_tx: EventTx, transfer_id: String) -> Self {
        Self {
            ev_tx,
            transfer_id,
            last_emit: None,
        }
    }

    fn report(&mut self, bytes: u64, total: u64) {
        let now = Instant::now();
        // Always publish the final byte so the UI reaches 100% even if the
        // transfer finishes inside one throttling window.
        let due = bytes == total
            || self
                .last_emit
                .map_or(true, |last| now.duration_since(last) >= PROGRESS_PUBLISH_INTERVAL);
        if due {
            self.last_emit = Some(now);
            let _ = self.ev_tx.try_send(EngineEvent::TransferProgress {
                transfer_id: self.transfer_id.clone(),
                bytes,
            });
        }
    }
}

/// Sender task: dial a dedicated TLS connection, claim it with `TransferOpen`,
/// stream the file and report progress/final state to the supervisor.
pub(super) async fn run_send_task(
    client_config: Arc<ClientConfig>,
    addr: SocketAddr,
    expected_pin: String,
    transfer_id: String,
    path: PathBuf,
    file_size: u64,
    ev_tx: EventTx,
) {
    let result = async {
        let mut conn = timeout(HANDSHAKE_TIMEOUT, transport::connect(&client_config, addr))
            .await
            .map_err(|_| Error::Timeout)??;
        if conn.peer_pin != expected_pin {
            return Err(Error::Certificate(
                "data connection peer key mismatch".into(),
            ));
        }
        timeout(
            CONNECTION_WRITE_TIMEOUT,
            write_message(
                &mut conn,
                &Message::TransferOpen(TransferOpen {
                    transfer_id: transfer_id.clone(),
                }),
            ),
        )
        .await
        .map_err(|_| Error::Timeout)??;

        let mut reporter = ProgressReporter::new(ev_tx.clone(), transfer_id.clone());
        let hash = transfer::send_file_over(&mut conn, &transfer_id, &path, file_size, |bytes| {
            reporter.report(bytes, file_size)
        })
        .await?;
        // Best-effort TLS close; the receiver already has the checksum trailer.
        let _ = timeout(CONNECTION_WRITE_TIMEOUT, conn.shutdown()).await;
        Ok::<String, Error>(hash)
    }
    .await;

    report_outcome(ev_tx, transfer_id, result).await;
}

/// Receiver task: wait for the authenticated data connection (handed over by
/// the supervisor after `TransferOpen`), then stream into the destination.
pub(super) async fn run_receive_task(
    conn_rx: oneshot::Receiver<SecureConnection>,
    transfer_id: String,
    file_size: u64,
    final_path: PathBuf,
    ev_tx: EventTx,
) {
    let result = async {
        let mut conn = timeout(TRANSFER_CONNECT_TIMEOUT, conn_rx)
            .await
            .map_err(|_| Error::Timeout)?
            .map_err(|_| Error::Closed)?;
        let mut reporter = ProgressReporter::new(ev_tx.clone(), transfer_id.clone());
        let hash = transfer::receive_file_over(
            &mut conn,
            &transfer_id,
            file_size,
            &final_path,
            |bytes| reporter.report(bytes, file_size),
        )
        .await?;
        let _ = timeout(CONNECTION_WRITE_TIMEOUT, conn.shutdown()).await;
        Ok::<String, Error>(hash)
    }
    .await;

    report_outcome(ev_tx, transfer_id, result).await;
}

/// Convert a stream task result into the supervisor event both tasks share.
async fn report_outcome(ev_tx: EventTx, transfer_id: String, result: Result<String>) {
    let outcome = match result {
        Ok(sha256) => TransferOutcome::Completed { sha256 },
        Err(error) => TransferOutcome::Failed(error.to_string()),
    };
    let _ = ev_tx
        .send(EngineEvent::TransferFinished {
            transfer_id,
            outcome,
        })
        .await;
}

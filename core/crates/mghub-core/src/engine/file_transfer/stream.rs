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
use tokio::sync::{mpsc, oneshot};
use tokio::time::timeout;

use super::super::{
    try_send_control, EngineEvent, EventTx, CONNECTION_WRITE_TIMEOUT, HANDSHAKE_TIMEOUT,
};
use super::{TransferOutcome, PROGRESS_PUBLISH_INTERVAL, TRANSFER_CONNECT_TIMEOUT};
use crate::error::{Error, Result};
use crate::protocol::{write_message, Message, TransferOpen, TransferResponse};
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

    report_send_outcome(ev_tx, transfer_id, result).await;
}

/// Receiver task arguments. Destination preparation (directory creation, name
/// selection and free-space check) happens inside the task on the blocking
/// pool so the supervisor actor never performs blocking filesystem I/O.
pub(super) struct ReceiveTask {
    pub(super) conn_rx: oneshot::Receiver<SecureConnection>,
    pub(super) transfer_id: String,
    pub(super) file_name: String,
    pub(super) file_size: u64,
    pub(super) save_dir: Option<PathBuf>,
    pub(super) data_dir: PathBuf,
    pub(super) reserved: Vec<PathBuf>,
    pub(super) control_tx: mpsc::Sender<Message>,
    pub(super) ev_tx: EventTx,
    pub(super) reply: oneshot::Sender<Result<()>>,
}

/// Receiver task: prepare the destination, acknowledge the offer, wait for
/// the authenticated data connection handed over by the supervisor, then
/// stream into the destination without blocking Tokio workers.
pub(super) async fn run_receive_task(req: ReceiveTask) {
    let ReceiveTask {
        conn_rx,
        transfer_id,
        file_name,
        file_size,
        save_dir,
        data_dir,
        reserved,
        control_tx,
        ev_tx,
        reply,
    } = req;

    // Prepare destination and verify free space off the async workers before
    // accepting the offer, so the sender only opens its data connection once
    // the receiver is ready (or gets an immediate decline on failure).
    let prepared = tokio::task::spawn_blocking(move || {
        transfer::prepare_destination(
            &data_dir,
            save_dir.as_deref(),
            &file_name,
            &reserved,
            file_size,
        )
    })
    .await
    .map_err(|error| {
        Error::Internal(format!("destination preparation task failed: {error}"))
    })
    .and_then(|result| result);

    let final_path = match prepared {
        Ok(path) => path,
        Err(error) => {
            let _ = try_send_control(
                &control_tx,
                Message::TransferResponse(TransferResponse {
                    transfer_id: transfer_id.clone(),
                    accepted: false,
                }),
            );
            let message = error.to_string();
            let _ = reply.send(Err(error));
            send_failure(ev_tx, transfer_id, message).await;
            return;
        }
    };

    if let Err(error) = try_send_control(
        &control_tx,
        Message::TransferResponse(TransferResponse {
            transfer_id: transfer_id.clone(),
            accepted: true,
        }),
    ) {
        let message = error.to_string();
        let _ = reply.send(Err(error));
        send_failure(ev_tx, transfer_id, message).await;
        return;
    }
    let _ = reply.send(Ok(()));

    let result = async {
        let mut conn = timeout(TRANSFER_CONNECT_TIMEOUT, conn_rx)
            .await
            .map_err(|_| Error::Timeout)?
            .map_err(|_| Error::Closed)?;
        let mut reporter = ProgressReporter::new(ev_tx.clone(), transfer_id.clone());
        let received = transfer::receive_file_over(
            &mut conn,
            &transfer_id,
            file_size,
            &final_path,
            |bytes| reporter.report(bytes, file_size),
        )
        .await?;
        let _ = timeout(CONNECTION_WRITE_TIMEOUT, conn.shutdown()).await;
        Ok::<transfer::ReceivedFile, Error>(received)
    }
    .await;

    report_receive_outcome(ev_tx, transfer_id, result).await;
}

async fn send_failure(ev_tx: EventTx, transfer_id: String, error: String) {
    let _ = ev_tx
        .send(EngineEvent::TransferFinished {
            transfer_id,
            outcome: TransferOutcome::Failed(error),
        })
        .await;
}

async fn report_send_outcome(ev_tx: EventTx, transfer_id: String, result: Result<String>) {
    let outcome = match result {
        Ok(sha256) => TransferOutcome::Completed {
            sha256,
            path: None,
        },
        Err(error) => TransferOutcome::Failed(error.to_string()),
    };
    let _ = ev_tx
        .send(EngineEvent::TransferFinished {
            transfer_id,
            outcome,
        })
        .await;
}

async fn report_receive_outcome(
    ev_tx: EventTx,
    transfer_id: String,
    result: Result<transfer::ReceivedFile>,
) {
    let outcome = match result {
        Ok(received) => TransferOutcome::Completed {
            sha256: received.sha256,
            path: Some(received.path),
        },
        Err(error) => TransferOutcome::Failed(error.to_string()),
    };
    let _ = ev_tx
        .send(EngineEvent::TransferFinished {
            transfer_id,
            outcome,
        })
        .await;
}

//! Background media send/receive tasks.
//!
//! Each task owns one dedicated TLS connection and reports only terminal
//! outcomes back to the supervisor. Platform media flows through bounded
//! channels (`mpsc` for outgoing capture, [`MediaDispatch`] callbacks for
//! received frames), keeping the supervisor free of large buffers.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rustls::ClientConfig;
use tokio::io::AsyncWriteExt as _;
use tokio::sync::{mpsc, oneshot};
use tokio::time::{timeout, MissedTickBehavior};

use super::super::{EngineEvent, HANDSHAKE_TIMEOUT};
use super::StreamOutcome;
use crate::config::stream as cfg;
use crate::error::{Error, Result};
use crate::protocol::{write_message, Message, StreamKind, StreamOpen};
use crate::streaming::{
    read_audio_packet, read_video_frame, write_audio_packet, write_video_frame, AudioDecoder,
    AudioEncoder, JitterBuffer, JitterPop, MediaDispatch, MediaFrame, AUDIO_MAX_BUFFERED_PACKETS,
    AUDIO_PREFILL_PACKETS, AUDIO_PREFILL_WAIT_MS, OPUS_FRAME_MS, OPUS_SAMPLE_RATE,
};
use crate::transport::{self, SecureConnection};

/// Sender task: dial the peer, claim the stream with `StreamOpen`, then encode
/// (audio) or frame (video) capture media until the stream is stopped.
pub(super) async fn run_send_task(
    client_config: Arc<ClientConfig>,
    addr: SocketAddr,
    expected_pin: String,
    stream_id: String,
    kind: StreamKind,
    channels: Option<u8>,
    ev_tx: mpsc::UnboundedSender<EngineEvent>,
    mut frames_rx: mpsc::Receiver<MediaFrame>,
) {
    let result = async {
        let mut conn = timeout(HANDSHAKE_TIMEOUT, transport::connect(&client_config, addr))
            .await
            .map_err(|_| Error::Timeout)??;
        if conn.peer_pin != expected_pin {
            return Err(Error::Certificate(
                "media connection peer key mismatch".into(),
            ));
        }
        write_message(
            &mut conn,
            &Message::StreamOpen(StreamOpen {
                stream_id: stream_id.clone(),
            }),
        )
        .await?;

        let mut seq: u32 = 0;
        match kind {
            StreamKind::Audio => {
                let mut encoder = AudioEncoder::new(channels.unwrap_or(cfg::DEFAULT_AUDIO_CHANNELS))?;
                while let Some(frame) = frames_rx.recv().await {
                    let MediaFrame::Audio(pcm) = frame else {
                        continue;
                    };
                    for packet in encoder.push_pcm(&pcm)? {
                        write_audio_packet(&mut conn, seq, &packet).await?;
                        seq = seq.wrapping_add(1);
                    }
                }
            }
            StreamKind::Video => {
                while let Some(frame) = frames_rx.recv().await {
                    let MediaFrame::Video {
                        jpeg,
                        width,
                        height,
                    } = frame
                    else {
                        continue;
                    };
                    write_video_frame(&mut conn, seq, width, height, &jpeg).await?;
                    seq = seq.wrapping_add(1);
                }
            }
        }
        let _ = conn.shutdown().await;
        Ok::<(), Error>(())
    }
    .await;
    report_outcome(ev_tx, stream_id, result);
}

/// Receiver task: wait for the authenticated media connection handed over by
/// the supervisor, then decode audio (with jitter buffering) or forward JPEG
/// frames to the platform listener.
pub(super) async fn run_receive_task(
    conn_rx: oneshot::Receiver<SecureConnection>,
    stream_id: String,
    kind: StreamKind,
    channels: Option<u8>,
    ev_tx: mpsc::UnboundedSender<EngineEvent>,
    dispatch: Arc<MediaDispatch>,
) {
    let result = async {
        let conn = timeout(cfg::CONNECT_TIMEOUT, conn_rx)
            .await
            .map_err(|_| Error::Timeout)?
            .map_err(|_| Error::Closed)?;
        match kind {
            StreamKind::Audio => {
                receive_audio(
                    conn,
                    &stream_id,
                    channels.unwrap_or(cfg::DEFAULT_AUDIO_CHANNELS),
                    dispatch,
                )
                .await
            }
            StreamKind::Video => receive_video(conn, &stream_id, dispatch).await,
        }
    }
    .await;
    report_outcome(ev_tx, stream_id, result);
}

async fn receive_audio(
    mut conn: SecureConnection,
    stream_id: &str,
    channels: u8,
    dispatch: Arc<MediaDispatch>,
) -> Result<()> {
    let mut decoder = AudioDecoder::new(channels)?;
    let mut jitter = JitterBuffer::new(AUDIO_PREFILL_PACKETS, AUDIO_MAX_BUFFERED_PACKETS);

    // Read packets on a helper task so the 20 ms playback tick can never
    // cancel a partially-read frame on the TLS stream.
    let (packet_tx, mut packet_rx) =
        mpsc::channel::<Result<(u32, Vec<u8>)>>(cfg::PACKET_CHANNEL_CAPACITY);
    let reader = tokio::spawn(async move {
        loop {
            match read_audio_packet(&mut conn).await {
                Ok(packet) => {
                    if packet_tx.send(Ok(packet)).await.is_err() {
                        break;
                    }
                }
                Err(error) => {
                    let _ = packet_tx.send(Err(error)).await;
                    break;
                }
            }
        }
    });

    let result = async {
        let mut tick = tokio::time::interval(Duration::from_millis(OPUS_FRAME_MS as u64));
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        tick.tick().await; // consume the immediate first tick
        let mut started = false;
        let mut first_packet_at: Option<Instant> = None;

        loop {
            tokio::select! {
                incoming = packet_rx.recv() => match incoming {
                    Some(Ok((seq, packet))) => {
                        if first_packet_at.is_none() {
                            first_packet_at = Some(Instant::now());
                        }
                        jitter.push(seq, packet);
                    }
                    Some(Err(Error::Closed)) | None => return Ok(()),
                    Some(Err(error)) => return Err(error),
                },
                _ = tick.tick() => {
                    if !started && !jitter.is_empty() {
                        let waited = first_packet_at
                            .is_some_and(|at| at.elapsed() >= Duration::from_millis(AUDIO_PREFILL_WAIT_MS));
                        if jitter.is_prefilled() || waited {
                            started = true;
                        }
                    }
                    if !started {
                        continue;
                    }
                    let mut pcm = Vec::new();
                    match jitter.pop() {
                        JitterPop::Packet(packet) => decoder.decode_packet(&packet, &mut pcm)?,
                        JitterPop::Gap => decoder.conceal(&mut pcm)?,
                        JitterPop::Empty => continue,
                    }
                    dispatch.audio_frame(stream_id, pcm, OPUS_SAMPLE_RATE, channels);
                }
            }
        }
    }
    .await;
    reader.abort();
    result
}

async fn receive_video(
    mut conn: SecureConnection,
    stream_id: &str,
    dispatch: Arc<MediaDispatch>,
) -> Result<()> {
    loop {
        match read_video_frame(&mut conn).await {
            Ok((_seq, width, height, jpeg)) => {
                dispatch.video_frame(stream_id, jpeg, width, height);
            }
            Err(Error::Closed) => return Ok(()),
            Err(error) => return Err(error),
        }
    }
}

/// Convert a task result into the supervisor event.
fn report_outcome(
    ev_tx: mpsc::UnboundedSender<EngineEvent>,
    stream_id: String,
    result: Result<()>,
) {
    let outcome = match result {
        Ok(()) | Err(Error::Closed) => StreamOutcome::Ended,
        Err(error) => StreamOutcome::Failed(error.to_string()),
    };
    let _ = ev_tx.send(EngineEvent::StreamFinished { stream_id, outcome });
}

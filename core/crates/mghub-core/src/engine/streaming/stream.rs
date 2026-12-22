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
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt as _};
use tokio::sync::{mpsc, oneshot};
use tokio::time::{timeout, MissedTickBehavior};

use super::super::{EngineEvent, EventTx, CONNECTION_WRITE_TIMEOUT, HANDSHAKE_TIMEOUT};
use super::StreamOutcome;
use crate::config::stream as cfg;
use crate::error::{Error, Result};
use crate::protocol::{write_message, Message, StreamKind, StreamOpen};
use crate::streaming::{
    read_audio_packet, read_video_frame, write_audio_packet, write_video_frame, AudioDecoder,
    AudioEncoder, JitterBuffer, JitterPop, MediaDispatch, MediaFrame, AUDIO_MAX_BUFFERED_PACKETS,
    AUDIO_PREFILL_PACKETS, AUDIO_PREFILL_WAIT_MS, OPUS_FRAME_MS, OPUS_SAMPLE_RATE,
};

/// Fixed-window receive budget for one media stream, bounding packet/frame
/// counts and payload bytes accepted from a peer.
struct ReceiveBudget {
    window_start: Instant,
    window: Duration,
    frames: usize,
    bytes: usize,
    max_frames: usize,
    max_bytes: usize,
}

impl ReceiveBudget {
    fn new(
        window: Duration,
        max_frames: usize,
        max_bytes: usize,
        now: Instant,
    ) -> Self {
        Self {
            window_start: now,
            window,
            frames: 0,
            bytes: 0,
            max_frames,
            max_bytes,
        }
    }

    fn allow(&mut self, now: Instant, bytes: usize) -> bool {
        if now.duration_since(self.window_start) >= self.window {
            self.window_start = now;
            self.frames = 0;
            self.bytes = 0;
        }
        if self.frames >= self.max_frames
            || self.bytes.saturating_add(bytes) > self.max_bytes
        {
            return false;
        }
        self.frames += 1;
        self.bytes += bytes;
        true
    }
}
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
    ev_tx: EventTx,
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
        timeout(
            CONNECTION_WRITE_TIMEOUT,
            write_message(
                &mut conn,
                &Message::StreamOpen(StreamOpen {
                    stream_id: stream_id.clone(),
                }),
            ),
        )
        .await
        .map_err(|_| Error::Timeout)??;

        let mut seq: u32 = 0;
        match kind {
            StreamKind::Audio => {
                let mut encoder = AudioEncoder::new(channels.unwrap_or(cfg::DEFAULT_AUDIO_CHANNELS))?;
                while let Some(frame) = frames_rx.recv().await {
                    let MediaFrame::Audio(pcm) = frame else {
                        continue;
                    };
                    for packet in encoder.push_pcm(&pcm)? {
                        write_audio_with_timeout(&mut conn, seq, &packet, cfg::WRITE_TIMEOUT)
                            .await?;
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
                    write_video_with_timeout(
                        &mut conn,
                        seq,
                        width,
                        height,
                        &jpeg,
                        cfg::WRITE_TIMEOUT,
                    )
                    .await?;
                    seq = seq.wrapping_add(1);
                }
            }
        }
        let _ = timeout(CONNECTION_WRITE_TIMEOUT, conn.shutdown()).await;
        Ok::<(), Error>(())
    }
    .await;
    report_outcome(ev_tx, stream_id, result).await;
}

/// Receiver task: wait for the authenticated media connection handed over by
/// the supervisor, then decode audio (with jitter buffering) or forward JPEG
/// frames to the platform listener.
pub(super) async fn run_receive_task(
    conn_rx: oneshot::Receiver<SecureConnection>,
    stream_id: String,
    kind: StreamKind,
    channels: Option<u8>,
    ev_tx: EventTx,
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
    report_outcome(ev_tx, stream_id, result).await;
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
        let mut budget = ReceiveBudget::new(
            cfg::RECEIVE_RATE_WINDOW,
            cfg::MAX_RECEIVE_AUDIO_PACKETS_PER_WINDOW,
            cfg::MAX_RECEIVE_AUDIO_BYTES_PER_WINDOW,
            Instant::now(),
        );
        loop {
            match read_audio_with_timeout(&mut conn, cfg::IDLE_TIMEOUT).await {
                Ok(packet) => {
                    let bytes = cfg::AUDIO_HEADER_BYTES + packet.1.len();
                    if !budget.allow(Instant::now(), bytes) {
                        let _ = packet_tx
                            .send(Err(Error::Protocol(
                                "audio stream exceeded receive rate limit".into(),
                            )))
                            .await;
                        break;
                    }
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
        let mut last_packet_at: Option<Instant> = None;

        loop {
            tokio::select! {
                incoming = packet_rx.recv() => match incoming {
                    Some(Ok((seq, packet))) => {
                        let now = Instant::now();
                        if first_packet_at.is_none() {
                            first_packet_at = Some(now);
                        }
                        last_packet_at = Some(now);
                        jitter.push(seq, packet);
                    }
                    Some(Err(Error::Closed)) | None => return Ok(()),
                    Some(Err(error)) => return Err(error),
                },
                _ = tick.tick() => {
                    if started
                        && last_packet_at
                            .is_some_and(|at| at.elapsed() >= cfg::IDLE_TIMEOUT)
                    {
                        return Err(Error::Timeout);
                    }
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
    receive_video_loop(&mut conn, stream_id, &dispatch, cfg::IDLE_TIMEOUT).await
}

async fn receive_video_loop<R: AsyncRead + Unpin>(
    reader: &mut R,
    stream_id: &str,
    dispatch: &MediaDispatch,
    idle_limit: Duration,
) -> Result<()> {
    let mut budget = ReceiveBudget::new(
        cfg::RECEIVE_RATE_WINDOW,
        cfg::MAX_RECEIVE_VIDEO_FRAMES_PER_WINDOW,
        cfg::MAX_RECEIVE_VIDEO_BYTES_PER_WINDOW,
        Instant::now(),
    );
    loop {
        match read_video_with_timeout(reader, idle_limit).await {
            Ok((_seq, width, height, jpeg)) => {
                let bytes = cfg::VIDEO_HEADER_BYTES + jpeg.len();
                if !budget.allow(Instant::now(), bytes) {
                    return Err(Error::Protocol(
                        "video stream exceeded receive rate limit".into(),
                    ));
                }
                dispatch.video_frame(stream_id, jpeg, width, height);
            }
            Err(Error::Closed) => return Ok(()),
            Err(error) => return Err(error),
        }
    }
}

async fn write_audio_with_timeout<W: AsyncWrite + Unpin>(
    writer: &mut W,
    seq: u32,
    packet: &[u8],
    limit: Duration,
) -> Result<()> {
    timeout(limit, write_audio_packet(writer, seq, packet))
        .await
        .map_err(|_| Error::Timeout)?
}

async fn write_video_with_timeout<W: AsyncWrite + Unpin>(
    writer: &mut W,
    seq: u32,
    width: u32,
    height: u32,
    jpeg: &[u8],
    limit: Duration,
) -> Result<()> {
    timeout(limit, write_video_frame(writer, seq, width, height, jpeg))
        .await
        .map_err(|_| Error::Timeout)?
}

async fn read_audio_with_timeout<R: AsyncRead + Unpin>(
    reader: &mut R,
    limit: Duration,
) -> Result<(u32, Vec<u8>)> {
    timeout(limit, read_audio_packet(reader))
        .await
        .map_err(|_| Error::Timeout)?
}

async fn read_video_with_timeout<R: AsyncRead + Unpin>(
    reader: &mut R,
    limit: Duration,
) -> Result<(u32, u32, u32, Vec<u8>)> {
    timeout(limit, read_video_frame(reader))
        .await
        .map_err(|_| Error::Timeout)?
}

/// Convert a task result into the supervisor event.
async fn report_outcome(ev_tx: EventTx, stream_id: String, result: Result<()>) {
    let outcome = match result {
        Ok(()) | Err(Error::Closed) => StreamOutcome::Ended,
        Err(error) => StreamOutcome::Failed(error.to_string()),
    };
    let _ = ev_tx
        .send(EngineEvent::StreamFinished { stream_id, outcome })
        .await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::duplex;

    #[tokio::test(start_paused = true)]
    async fn media_reads_time_out_on_idle_connections() {
        let (_writer, mut reader) = duplex(64);
        let audio = read_audio_with_timeout(&mut reader, cfg::IDLE_TIMEOUT).await;
        assert!(matches!(audio, Err(Error::Timeout)));
        let video = read_video_with_timeout(&mut reader, cfg::IDLE_TIMEOUT).await;
        assert!(matches!(video, Err(Error::Timeout)));

        let dispatch = MediaDispatch::default();
        let idle = receive_video_loop(&mut reader, "s", &dispatch, cfg::IDLE_TIMEOUT).await;
        assert!(matches!(idle, Err(Error::Timeout)));
    }

    #[test]
    fn receive_budget_enforces_window_frame_and_byte_limits() {
        use std::time::Instant;
        let start = Instant::now();
        let mut frames = ReceiveBudget::new(Duration::from_secs(1), 2, 1000, start);
        assert!(frames.allow(start, 10));
        assert!(frames.allow(start, 10));
        assert!(!frames.allow(start, 10));
        assert!(frames.allow(start + Duration::from_secs(1), 10));

        let mut bytes = ReceiveBudget::new(Duration::from_secs(1), 100, 20, start);
        assert!(bytes.allow(start, 15));
        assert!(!bytes.allow(start, 6));
        assert!(bytes.allow(start, 5));
        assert!(!bytes.allow(start, 1));
        assert!(bytes.allow(start + Duration::from_secs(1), 20));
    }

    #[tokio::test(start_paused = true)]
    async fn media_writes_time_out_when_peer_stops_reading() {
        let (mut writer, _reader) = duplex(1);
        let audio = write_audio_with_timeout(&mut writer, 0, &[1, 2, 3], cfg::WRITE_TIMEOUT).await;
        assert!(matches!(audio, Err(Error::Timeout)));

        let (mut writer, _reader) = duplex(1);
        let video =
            write_video_with_timeout(&mut writer, 0, 64, 64, &[0xff, 0xd8], cfg::WRITE_TIMEOUT)
                .await;
        assert!(matches!(video, Err(Error::Timeout)));
    }
}

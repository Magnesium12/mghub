//! # Media Stream Framing and Codec Helpers
//!
//! This module provides the framing, encoding, and decoding infrastructure for
//! bidirectional audio and screen (video) media streaming over dedicated TLS
//! connections.
//!
//! ## Audio Streaming
//!
//! - **Codec**: Opus at 48 kHz, 20 ms frames
//! - **Framing**: `u32 seq | u16 len | Opus payload`
//! - **Jitter buffer**: Bounded reorder/loss buffer with configurable prefill
//!   and max-buffered limits to absorb network jitter while bounding latency.
//!
//! ## Video Streaming
//!
//! - **Codec**: Platform-encoded JPEG frames
//! - **Framing**: `u32 seq | u16 width | u16 height | u32 len | JPEG bytes`
//! - **Transport**: Raw JPEG bytes, dimensions validated before sending.
//!
//! ## Invariants
//!
//! - Audio and screen media travel over their own dedicated pinned TLS stream,
//!   never the control connection.
//! - After [`crate::protocol::StreamOpen`], both directions use tiny fixed binary
//!   headers followed by raw payload bytes.
//! - The [`MediaDispatch`] trait delivers decoded frames to platform adapters.
//! - Media frames flow through [`MediaSinks`] for outgoing streams; received
//!   frames are delivered via [`MediaListener`] callbacks.
//!
//! ## Key Types
//!
//! - [`AudioCodecParams`] - Audio codec configuration (channels, sample rate)
//! - [`AudioEncoder`] - Stateful Opus encoder for 20 ms frames
//! - [`AudioDecoder`] - Stateful Opus decoder with loss-concealment
//! - [`JitterBuffer`] - Bounded reorder/jitter buffer keyed by sequence number
//! - [`MediaFrame`] - Enumerates `Audio(PCM16LE)` or `Video(JPEG)` frames
//! - [`MediaSinks`] - Map of stream IDs to bounded capture frame channels
//! - [`MediaListener`] - Platform adapter callbacks for incoming frames

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Condvar, Mutex};

use opus_rs::{Application, OpusDecoder, OpusEncoder};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};
use tokio::sync::mpsc;

use crate::config::stream as cfg;
use crate::error::{Error, Result};

/// Opus operates at 48 kHz with 20 ms frames for audio casting.
pub const OPUS_SAMPLE_RATE: u32 = 48_000;
pub const OPUS_FRAME_MS: u32 = 20;
/// Samples per channel in one 20 ms frame at 48 kHz.
pub const OPUS_SAMPLES_PER_FRAME: usize = 960;
/// Safe upper bound for a single compressed 20 ms Opus packet.
pub const OPUS_MAX_PACKET_BYTES: usize = 4000;
/// Largest screen frame accepted from a peer or capture adapter.
pub const VIDEO_MAX_FRAME_BYTES: usize = 8 * 1024 * 1024;
/// Largest accepted screen width or height.
pub const VIDEO_MAX_DIMENSION: u32 = 8192;
/// Packets buffered before playback starts (~60 ms).
pub const AUDIO_PREFILL_PACKETS: usize = 3;
/// Hard cap on buffered packets (~500 ms) to bound latency.
pub const AUDIO_MAX_BUFFERED_PACKETS: usize = 25;
/// How long playback waits for more packets before starting with fewer.
pub const AUDIO_PREFILL_WAIT_MS: u64 = 120;

/// Opus audio parameters negotiated in `StreamRequest`.
///
/// Defines the channel count and sample rate for audio streaming. The sample
/// rate is always `OPUS_SAMPLE_RATE` (48 kHz); only the channel count (1 or 2)
/// may be configured.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioCodecParams {
    /// Number of audio channels (1 = mono, 2 = stereo). Must be 1 or 2.
    pub channels: u8,
    /// Audio sample rate in Hz. Always `OPUS_SAMPLE_RATE` (48_000).
    pub sample_rate: u32,
}

impl AudioCodecParams {
    /// Create new audio codec params with the given channel count.
    ///
    /// The sample rate is automatically set to `OPUS_SAMPLE_RATE` (48 kHz).
    ///
    /// # Panics
    ///
    /// Panics if `channels` is not 1 or 2.
    ///
    /// # Example
    ///
    /// ```
    /// use mghub_core::streaming::AudioCodecParams;
    ///
    /// let params = AudioCodecParams::new(2);
    /// assert_eq!(params.channels, 2);
    /// assert_eq!(params.sample_rate, 48_000);
    /// ```
    pub fn new(channels: u8) -> Self {
        assert!(
            (cfg::MIN_AUDIO_CHANNELS..=cfg::MAX_AUDIO_CHANNELS).contains(&channels),
            "audio channels must be 1 or 2"
        );
        Self {
            channels,
            sample_rate: OPUS_SAMPLE_RATE,
        }
    }

    /// Fallible constructor for channel counts arriving from peers or UI.
    pub fn try_new(channels: u8) -> Result<Self> {
        let params = Self {
            channels,
            sample_rate: OPUS_SAMPLE_RATE,
        };
        params.validate()?;
        Ok(params)
    }

    /// Reject unsupported channel counts and sample rates.
    ///
    /// Ensures channels is 1 or 2 and sample rate matches `OPUS_SAMPLE_RATE`.
    ///
    /// Since `new()` already asserts the constraints via `panic!`, this
    /// function always returns `Ok(())` for params created via `new()`.
    /// Returns `Error::InvalidInput` if called on params not created via `new()`.
    pub fn validate(&self) -> Result<()> {
        if !(cfg::MIN_AUDIO_CHANNELS..=cfg::MAX_AUDIO_CHANNELS).contains(&self.channels) {
            return Err(Error::InvalidInput("audio channels must be 1 or 2".into()));
        }
        if self.sample_rate != OPUS_SAMPLE_RATE {
            return Err(Error::InvalidInput(format!(
                "audio sample rate must be {OPUS_SAMPLE_RATE}"
            )));
        }
        Ok(())
    }

    /// Bytes of PCM16 little-endian data in one 20 ms frame.
    ///
    /// Computed as `OPUS_SAMPLES_PER_FRAME * channels * 2` (16-bit PCM).
    pub fn frame_bytes(&self) -> usize {
        OPUS_SAMPLES_PER_FRAME * self.channels as usize * 2
    }
}

/// Validate a stream identifier used to correlate control messages and the
/// dedicated data connection.
pub fn validate_stream_id(id: &str) -> Result<()> {
    if id.is_empty() || id.len() > cfg::MAX_STREAM_ID_LEN {
        return Err(Error::InvalidInput("invalid stream id".into()));
    }
    if !id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(Error::InvalidInput("invalid stream id".into()));
    }
    Ok(())
}

/// Convert interleaved PCM16 little-endian bytes into `i16` samples.
pub fn pcm_le_to_i16(bytes: &[u8]) -> Vec<i16> {
    bytes
        .chunks_exact(2)
        .map(|pair| i16::from_le_bytes([pair[0], pair[1]]))
        .collect()
}

/// Convert interleaved `i16` samples into PCM16 little-endian bytes.
pub fn pcm_i16_to_le(samples: &[i16]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(samples.len() * 2);
    for sample in samples {
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    bytes
}

/// Stateful Opus encoder fed with arbitrary PCM16LE chunks.
pub struct AudioEncoder {
    inner: OpusEncoder,
    params: AudioCodecParams,
    pending: Vec<u8>,
}

impl AudioEncoder {
    pub fn new(channels: u8) -> Result<Self> {
        let params = AudioCodecParams::try_new(channels)?;
        let inner = OpusEncoder::new(
            params.sample_rate as i32,
            params.channels as usize,
            Application::Audio,
        )
        .map_err(|e| Error::Internal(format!("opus encoder init failed: {e}")))?;
        Ok(Self {
            inner,
            params,
            pending: Vec::with_capacity(params.frame_bytes() * 2),
        })
    }

    /// Feed captured PCM16 little-endian bytes and return any complete encoded
    /// 20 ms packets produced. Partial frames are buffered until the next call.
    pub fn push_pcm(&mut self, pcm: &[u8]) -> Result<Vec<Vec<u8>>> {
        let frame_bytes = self.params.frame_bytes();
        self.pending.extend_from_slice(pcm);
        let mut packets = Vec::new();
        let mut out = vec![0u8; OPUS_MAX_PACKET_BYTES];
        while self.pending.len() >= frame_bytes {
            let samples: Vec<i16> = pcm_le_to_i16(&self.pending[..frame_bytes]);
            let written = self
                .inner
                .encode_i16(&samples, OPUS_SAMPLES_PER_FRAME, &mut out)
                .map_err(|e| Error::Internal(format!("opus encode failed: {e}")))?;
            packets.push(out[..written].to_vec());
            self.pending.drain(..frame_bytes);
        }
        Ok(packets)
    }
}

/// Stateful Opus decoder producing interleaved PCM16LE bytes.
pub struct AudioDecoder {
    inner: OpusDecoder,
    params: AudioCodecParams,
}

impl AudioDecoder {
    pub fn new(channels: u8) -> Result<Self> {
        let params = AudioCodecParams::try_new(channels)?;
        let inner = OpusDecoder::new(params.sample_rate as i32, params.channels as usize)
            .map_err(|e| Error::Internal(format!("opus decoder init failed: {e}")))?;
        Ok(Self { inner, params })
    }

    /// Decode one Opus packet into interleaved PCM16LE bytes.
    pub fn decode_packet(&mut self, packet: &[u8], out: &mut Vec<u8>) -> Result<()> {
        self.decode_inner(packet, out)
    }

    /// Conceal a lost frame (Opus packet-loss concealment) as PCM16LE bytes.
    pub fn conceal(&mut self, out: &mut Vec<u8>) -> Result<()> {
        self.decode_inner(&[], out)
    }

    fn decode_inner(&mut self, packet: &[u8], out: &mut Vec<u8>) -> Result<()> {
        let total_samples = OPUS_SAMPLES_PER_FRAME * self.params.channels as usize;
        let mut pcm = vec![0.0f32; total_samples];
        let decoded = self
            .inner
            .decode(packet, OPUS_SAMPLES_PER_FRAME, &mut pcm)
            .map_err(|e| Error::Protocol(format!("opus decode failed: {e}")))?;
        out.reserve(decoded * self.params.channels as usize * 2);
        for sample in &pcm[..decoded * self.params.channels as usize] {
            let clamped = (sample * 32767.0).clamp(-32768.0, 32767.0) as i16;
            out.extend_from_slice(&clamped.to_le_bytes());
        }
        Ok(())
    }
}

/// Result of a jitter-buffer pop.
#[derive(Debug, PartialEq, Eq)]
pub enum JitterPop {
    /// Next in-order packet.
    Packet(Vec<u8>),
    /// The next sequence number was lost; conceal one frame and retry.
    Gap,
    /// No packets are buffered.
    Empty,
}

/// Small bounded reorder/jitter buffer keyed by stream sequence number.
pub struct JitterBuffer {
    next_seq: Option<u32>,
    packets: BTreeMap<u32, Vec<u8>>,
    max_packets: usize,
    prefill: usize,
}

impl JitterBuffer {
    pub fn new(prefill: usize, max_packets: usize) -> Self {
        Self {
            next_seq: None,
            packets: BTreeMap::new(),
            max_packets: max_packets.max(1),
            prefill,
        }
    }

    /// Insert a packet, dropping duplicates/late packets and bounding memory.
    /// Returns true if the packet was stored.
    pub fn push(&mut self, seq: u32, packet: Vec<u8>) -> bool {
        if let Some(next) = self.next_seq {
            // Ignore late packets (signed wrap-aware comparison).
            if (seq.wrapping_sub(next) as i32) < 0 {
                return false;
            }
        }
        if self.packets.contains_key(&seq) {
            return false;
        }
        while self.packets.len() >= self.max_packets {
            let Some(&oldest) = self.packets.keys().next() else {
                break;
            };
            self.packets.remove(&oldest);
            // If we had to drop the oldest, keep `next_seq` consistent so the
            // playback cursor skips over it.
            if self.next_seq == Some(oldest) {
                self.next_seq = Some(oldest.wrapping_add(1));
            }
        }
        self.packets.insert(seq, packet);
        true
    }

    pub fn len(&self) -> usize {
        self.packets.len()
    }

    pub fn is_empty(&self) -> bool {
        self.packets.is_empty()
    }

    /// True once enough packets are buffered to start playback.
    pub fn is_prefilled(&self) -> bool {
        self.packets.len() >= self.prefill
    }

    /// Pop the next in-order packet, or report a gap/empty buffer.
    pub fn pop(&mut self) -> JitterPop {
        if self.packets.is_empty() {
            return JitterPop::Empty;
        }
        let next = match self.next_seq {
            Some(next) => next,
            None => {
                let first = *self.packets.keys().next().expect("non-empty");
                self.next_seq = Some(first);
                first
            }
        };
        if let Some(packet) = self.packets.remove(&next) {
            self.next_seq = Some(next.wrapping_add(1));
            return JitterPop::Packet(packet);
        }
        // Lost packet: jump forward to the oldest buffered packet and let the
        // caller conceal one frame before delivering it.
        let oldest = *self.packets.keys().next().expect("non-empty");
        self.next_seq = Some(oldest);
        JitterPop::Gap
    }
}

// ---------------------------------------------------------------------------
// Binary stream framing
// ---------------------------------------------------------------------------

/// Write an audio packet: `seq: u32 BE | len: u16 BE | payload`.
pub async fn write_audio_packet<W: AsyncWrite + Unpin>(
    writer: &mut W,
    seq: u32,
    packet: &[u8],
) -> Result<()> {
    if packet.is_empty() || packet.len() > OPUS_MAX_PACKET_BYTES || packet.len() > u16::MAX as usize
    {
        return Err(Error::Protocol("invalid audio packet length".into()));
    }
    writer.write_all(&seq.to_be_bytes()).await?;
    writer
        .write_all(&(packet.len() as u16).to_be_bytes())
        .await?;
    writer.write_all(packet).await?;
    writer.flush().await?;
    Ok(())
}

/// Read an audio packet written by [`write_audio_packet`].
pub async fn read_audio_packet<R: AsyncRead + Unpin>(reader: &mut R) -> Result<(u32, Vec<u8>)> {
    let mut header = [0u8; cfg::AUDIO_HEADER_BYTES];
    read_exact_or_closed(reader, &mut header).await?;
    let seq = u32::from_be_bytes([header[0], header[1], header[2], header[3]]);
    let len = u16::from_be_bytes([header[4], header[5]]) as usize;
    if len == 0 || len > OPUS_MAX_PACKET_BYTES {
        return Err(Error::Protocol(format!("invalid audio packet length {len}")));
    }
    let mut packet = vec![0u8; len];
    read_exact_or_closed(reader, &mut packet).await?;
    Ok((seq, packet))
}

/// Validate screen dimensions independently of any frame payload.
pub fn validate_video_dimensions(width: u32, height: u32) -> Result<()> {
    if width == 0 || height == 0 || width > VIDEO_MAX_DIMENSION || height > VIDEO_MAX_DIMENSION {
        return Err(Error::InvalidInput(format!(
            "invalid video dimensions {width}x{height}"
        )));
    }
    Ok(())
}

/// Validate screen-frame dimensions and payload size before sending.
pub fn validate_video_frame(width: u32, height: u32, len: usize) -> Result<()> {
    validate_video_dimensions(width, height)?;
    if len == 0 || len > VIDEO_MAX_FRAME_BYTES {
        return Err(Error::InvalidInput(format!(
            "invalid video frame size {len}"
        )));
    }
    Ok(())
}

/// Write a video frame: `seq: u32 BE | width: u16 BE | height: u16 BE | len: u32 BE | JPEG`.
pub async fn write_video_frame<W: AsyncWrite + Unpin>(
    writer: &mut W,
    seq: u32,
    width: u32,
    height: u32,
    jpeg: &[u8],
) -> Result<()> {
    validate_video_frame(width, height, jpeg.len())?;
    writer.write_all(&seq.to_be_bytes()).await?;
    writer.write_all(&(width as u16).to_be_bytes()).await?;
    writer.write_all(&(height as u16).to_be_bytes()).await?;
    writer.write_all(&(jpeg.len() as u32).to_be_bytes()).await?;
    writer.write_all(jpeg).await?;
    writer.flush().await?;
    Ok(())
}

/// Read a video frame written by [`write_video_frame`].
pub async fn read_video_frame<R: AsyncRead + Unpin>(
    reader: &mut R,
) -> Result<(u32, u32, u32, Vec<u8>)> {
    let mut header = [0u8; cfg::VIDEO_HEADER_BYTES];
    read_exact_or_closed(reader, &mut header).await?;
    let seq = u32::from_be_bytes([header[0], header[1], header[2], header[3]]);
    let width = u16::from_be_bytes([header[4], header[5]]) as u32;
    let height = u16::from_be_bytes([header[6], header[7]]) as u32;
    let len = u32::from_be_bytes([header[8], header[9], header[10], header[11]]) as usize;
    validate_video_frame(width, height, len)?;
    let mut jpeg = vec![0u8; len];
    read_exact_or_closed(reader, &mut jpeg).await?;
    Ok((seq, width, height, jpeg))
}

async fn read_exact_or_closed<R: AsyncRead + Unpin>(reader: &mut R, buf: &mut [u8]) -> Result<()> {
    match reader.read_exact(buf).await {
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => Err(Error::Closed),
        Err(e) => Err(e.into()),
    }
}

// ---------------------------------------------------------------------------
// Platform media boundary
// ---------------------------------------------------------------------------

/// Decoded/encoded media handed from the core to a platform adapter.
///
/// Callbacks run on a dedicated dispatcher thread fed by a bounded queue, so
/// receive tasks never invoke platform code inline. Implementations should
/// still return quickly and avoid blocking on UI or audio-device I/O.
pub trait MediaListener: Send + Sync {
    /// A decoded 20 ms audio frame as interleaved PCM16 little-endian bytes.
    fn on_audio_frame(&self, stream_id: &str, pcm: Vec<u8>, sample_rate: u32, channels: u8);
    /// One JPEG screen frame with its pixel dimensions.
    fn on_video_frame(&self, stream_id: &str, jpeg: Vec<u8>, width: u32, height: u32);
}

enum PendingFrame {
    Audio {
        stream_id: String,
        pcm: Vec<u8>,
        sample_rate: u32,
        channels: u8,
    },
    Video {
        stream_id: String,
        jpeg: Vec<u8>,
        width: u32,
        height: u32,
    },
}

impl PendingFrame {
    fn bytes(&self) -> usize {
        match self {
            PendingFrame::Audio { pcm, .. } => pcm.len(),
            PendingFrame::Video { jpeg, .. } => jpeg.len(),
        }
    }

    fn deliver(self, listener: &dyn MediaListener) {
        match self {
            PendingFrame::Audio {
                stream_id,
                pcm,
                sample_rate,
                channels,
            } => listener.on_audio_frame(&stream_id, pcm, sample_rate, channels),
            PendingFrame::Video {
                stream_id,
                jpeg,
                width,
                height,
            } => listener.on_video_frame(&stream_id, jpeg, width, height),
        }
    }
}

struct DispatchState {
    listener: Option<Arc<dyn MediaListener>>,
    queue: VecDeque<PendingFrame>,
    queued_bytes: usize,
    closed: bool,
}

struct DispatchInner {
    state: Mutex<DispatchState>,
    ready: Condvar,
}

/// Thread-safe slot holding the active platform media listener and a bounded
/// queue that decouples media receive tasks from platform callbacks.
pub struct MediaDispatch {
    inner: Arc<DispatchInner>,
}

impl MediaDispatch {
    pub fn new() -> Self {
        let inner = Arc::new(DispatchInner {
            state: Mutex::new(DispatchState {
                listener: None,
                queue: VecDeque::new(),
                queued_bytes: 0,
                closed: false,
            }),
            ready: Condvar::new(),
        });
        let worker = Arc::clone(&inner);
        if let Err(error) = std::thread::Builder::new()
            .name("mghub-media".into())
            .spawn(move || dispatch_worker(worker))
        {
            tracing::warn!("failed to start media dispatch thread: {error}");
            let mut state = inner.state.lock().unwrap_or_else(|e| e.into_inner());
            state.closed = true;
        }
        Self { inner }
    }

    pub fn set_listener(&self, listener: Arc<dyn MediaListener>) {
        let mut state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        state.listener = Some(listener);
    }

    fn enqueue(&self, frame: PendingFrame) -> bool {
        let bytes = frame.bytes();
        let mut state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.closed || state.listener.is_none() {
            return false;
        }
        if state.queue.len() >= cfg::MAX_QUEUED_FRAMES
            || state.queued_bytes.saturating_add(bytes) > cfg::MAX_QUEUED_FRAME_BYTES
        {
            tracing::debug!("dropping inbound media frame: platform queue saturated");
            return false;
        }
        state.queued_bytes += bytes;
        state.queue.push_back(frame);
        self.inner.ready.notify_one();
        true
    }

    /// Queue one decoded audio frame for the platform listener. Returns false
    /// when there is no listener or the bounded queue is saturated.
    pub fn audio_frame(
        &self,
        stream_id: &str,
        pcm: Vec<u8>,
        sample_rate: u32,
        channels: u8,
    ) -> bool {
        self.enqueue(PendingFrame::Audio {
            stream_id: stream_id.to_string(),
            pcm,
            sample_rate,
            channels,
        })
    }

    /// Queue one screen frame for the platform listener. Returns false when
    /// there is no listener or the bounded queue is saturated.
    pub fn video_frame(
        &self,
        stream_id: &str,
        jpeg: Vec<u8>,
        width: u32,
        height: u32,
    ) -> bool {
        self.enqueue(PendingFrame::Video {
            stream_id: stream_id.to_string(),
            jpeg,
            width,
            height,
        })
    }
}

impl Default for MediaDispatch {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for MediaDispatch {
    fn drop(&mut self) {
        let mut state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        state.closed = true;
        state.queue.clear();
        state.queued_bytes = 0;
        self.inner.ready.notify_all();
    }
}

fn dispatch_worker(inner: Arc<DispatchInner>) {
    loop {
        let (frame, listener) = {
            let mut state = inner.state.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if state.closed {
                    return;
                }
                if let Some(frame) = state.queue.pop_front() {
                    state.queued_bytes = state.queued_bytes.saturating_sub(frame.bytes());
                    break (frame, state.listener.clone());
                }
                state = inner.ready.wait(state).unwrap_or_else(|e| e.into_inner());
            }
        };
        if let Some(listener) = listener {
            frame.deliver(listener.as_ref());
        }
    }
}

/// One frame pushed by a platform capture adapter into an outgoing stream.
pub enum MediaFrame {
    /// Raw PCM16 little-endian bytes captured at 48 kHz.
    Audio(Vec<u8>),
    /// JPEG screen frame.
    Video {
        jpeg: Vec<u8>,
        width: u32,
        height: u32,
    },
}

/// Map of active outgoing stream ids to capture-frame queues. Bounded so a
/// slow network never blocks realtime capture.
pub struct MediaSinks {
    sinks: Mutex<std::collections::HashMap<String, mpsc::Sender<MediaFrame>>>,
}

impl MediaSinks {
    pub fn new() -> Self {
        Self {
            sinks: Mutex::new(std::collections::HashMap::new()),
        }
    }

    /// Register a new outgoing stream queue and return its receiver.
    pub fn register(&self, stream_id: &str) -> mpsc::Receiver<MediaFrame> {
        let (tx, rx) = mpsc::channel(cfg::SINK_CHANNEL_CAPACITY);
        self.sinks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(stream_id.to_string(), tx);
        rx
    }

    pub fn unregister(&self, stream_id: &str) {
        self.sinks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(stream_id);
    }

    /// Queue one frame for an active outgoing stream. Returns `InvalidInput`
    /// when the stream is not active; a full queue drops the frame.
    pub fn send(&self, stream_id: &str, frame: MediaFrame) -> Result<()> {
        let sender = {
            let guard = self.sinks.lock().unwrap_or_else(|e| e.into_inner());
            guard.get(stream_id).cloned()
        };
        let Some(sender) = sender else {
            return Err(Error::InvalidInput("stream is not active".into()));
        };
        match sender.try_send(frame) {
            Ok(()) | Err(mpsc::error::TrySendError::Full(_)) => Ok(()),
            Err(mpsc::error::TrySendError::Closed(_)) => {
                Err(Error::Closed)
            }
        }
    }
}

impl Default for MediaSinks {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::duplex;

    #[test]
    fn jitter_buffer_orders_and_skips_gaps() {
        let mut buffer = JitterBuffer::new(2, 8);
        assert!(buffer.push(2, vec![2]));
        assert!(buffer.push(1, vec![1]));
        assert!(!buffer.push(1, vec![9]));
        assert_eq!(buffer.pop(), JitterPop::Packet(vec![1]));
        assert_eq!(buffer.pop(), JitterPop::Packet(vec![2]));
        assert!(buffer.push(4, vec![4]));
        assert_eq!(buffer.pop(), JitterPop::Gap);
        assert_eq!(buffer.pop(), JitterPop::Packet(vec![4]));
        assert_eq!(buffer.pop(), JitterPop::Empty);
    }

    #[tokio::test]
    async fn audio_and_video_frames_roundtrip() {
        let (mut a, mut b) = duplex(64 * 1024);
        write_audio_packet(&mut a, 7, &[1, 2, 3]).await.unwrap();
        assert_eq!(read_audio_packet(&mut b).await.unwrap(), (7, vec![1, 2, 3]));
        write_video_frame(&mut a, 9, 640, 480, &[0xff, 0xd8])
            .await
            .unwrap();
        assert_eq!(
            read_video_frame(&mut b).await.unwrap(),
            (9, 640, 480, vec![0xff, 0xd8])
        );
    }

    #[test]
    fn validates_stream_ids_dimensions_and_codec_params() {
        assert!(validate_stream_id("abc-123_X").is_ok());
        assert!(validate_stream_id("").is_err());
        assert!(validate_stream_id(&"a".repeat(cfg::MAX_STREAM_ID_LEN + 1)).is_err());
        assert!(validate_stream_id("has space").is_err());
        assert!(validate_stream_id("slash/id").is_err());

        assert!(AudioCodecParams::try_new(1).is_ok());
        assert!(AudioCodecParams::try_new(2).is_ok());
        assert!(AudioCodecParams::try_new(0).is_err());
        assert!(AudioCodecParams::try_new(3).is_err());
        assert_eq!(AudioCodecParams::new(2).frame_bytes(), 960 * 2 * 2);
        let bad_rate = AudioCodecParams {
            channels: 2,
            sample_rate: 44_100,
        };
        assert!(bad_rate.validate().is_err());

        assert!(validate_video_dimensions(640, 480).is_ok());
        assert!(validate_video_dimensions(0, 480).is_err());
        assert!(validate_video_dimensions(640, 0).is_err());
        assert!(validate_video_dimensions(VIDEO_MAX_DIMENSION + 1, 480).is_err());
        assert!(validate_video_frame(640, 480, 10).is_ok());
        assert!(validate_video_frame(640, 480, 0).is_err());
        assert!(validate_video_frame(0, 480, 10).is_err());
        assert!(validate_video_frame(640, 480, VIDEO_MAX_FRAME_BYTES + 1).is_err());
    }

    #[test]
    fn jitter_buffer_bounds_memory_and_tracks_prefill() {
        let mut buffer = JitterBuffer::new(3, 3);
        assert!(!buffer.is_prefilled());
        assert_eq!(buffer.pop(), JitterPop::Empty);
        assert!(buffer.push(10, vec![10]));
        assert!(buffer.push(11, vec![11]));
        assert_eq!(buffer.len(), 2);
        assert!(!buffer.is_prefilled());
        assert!(buffer.push(12, vec![12]));
        assert!(buffer.is_prefilled());
        // Inserting a fourth packet evicts the oldest while preserving order.
        assert!(buffer.push(13, vec![13]));
        assert_eq!(buffer.len(), 3);
        assert_eq!(buffer.pop(), JitterPop::Packet(vec![11]));
        assert_eq!(buffer.pop(), JitterPop::Packet(vec![12]));
        assert_eq!(buffer.pop(), JitterPop::Packet(vec![13]));
        assert_eq!(buffer.pop(), JitterPop::Empty);
        // Late/duplicate packets are ignored once the cursor moved on.
        assert!(!buffer.push(11, vec![99]));
    }

    #[test]
    fn pcm_conversion_roundtrips_and_encoder_buffers_partial_frames() {
        let samples = vec![-32768i16, -1, 0, 1, 32767];
        let bytes = pcm_i16_to_le(&samples);
        assert_eq!(pcm_le_to_i16(&bytes), samples);
        // Odd trailing byte is ignored by the converter.
        assert_eq!(pcm_le_to_i16(&[1, 0, 2, 0, 3]), vec![1, 2]);

        let mut encoder = AudioEncoder::new(2).unwrap();
        let frame_bytes = AudioCodecParams::new(2).frame_bytes();
        let pcm = vec![0x11u8; frame_bytes];
        let half = frame_bytes / 2;
        assert!(encoder.push_pcm(&pcm[..half]).unwrap().is_empty());
        let packets = encoder.push_pcm(&pcm[half..]).unwrap();
        assert_eq!(packets.len(), 1);
        let mut decoder = AudioDecoder::new(2).unwrap();
        let mut out = Vec::new();
        decoder.decode_packet(&packets[0], &mut out).unwrap();
        assert_eq!(out.len(), frame_bytes);
        // Packet loss concealment also yields one full frame.
        let mut conceal = Vec::new();
        decoder.conceal(&mut conceal).unwrap();
        assert_eq!(conceal.len(), frame_bytes);
    }

    #[test]
    fn media_sinks_bound_registration_and_dispatch_listener() {
        struct Recorder {
            audio: Mutex<Vec<(String, Vec<u8>, u32, u8)>>,
            video: Mutex<Vec<(String, Vec<u8>, u32, u32)>>,
        }
        impl MediaListener for Recorder {
            fn on_audio_frame(&self, stream_id: &str, pcm: Vec<u8>, sample_rate: u32, channels: u8) {
                self.audio.lock().unwrap().push((
                    stream_id.to_string(),
                    pcm,
                    sample_rate,
                    channels,
                ));
            }
            fn on_video_frame(&self, stream_id: &str, jpeg: Vec<u8>, width: u32, height: u32) {
                self.video.lock().unwrap().push((
                    stream_id.to_string(),
                    jpeg,
                    width,
                    height,
                ));
            }
        }

        let sinks = MediaSinks::new();
        assert!(sinks.send("missing", MediaFrame::Audio(vec![1])).is_err());
        let mut rx = sinks.register("stream-1");
        assert!(sinks.send("stream-1", MediaFrame::Audio(vec![1, 2])).is_ok());
        assert!(matches!(rx.try_recv().unwrap(), MediaFrame::Audio(data) if data == vec![1, 2]));
        // A full queue drops frames instead of blocking capture.
        for _ in 0..cfg::SINK_CHANNEL_CAPACITY + 4 {
            assert!(sinks.send("stream-1", MediaFrame::Audio(vec![3])).is_ok());
        }
        sinks.unregister("stream-1");
        assert!(sinks.send("stream-1", MediaFrame::Audio(vec![4])).is_err());
        // Receiver end observes channel closure after unregistration.
        let mut queued = 0;
        while rx.try_recv().is_ok() {
            queued += 1;
        }
        assert!(queued <= cfg::SINK_CHANNEL_CAPACITY);
        assert!(rx.try_recv().is_err());

        let dispatch = MediaDispatch::default();
        let recorder = Arc::new(Recorder {
            audio: Mutex::new(Vec::new()),
            video: Mutex::new(Vec::new()),
        });
        dispatch.set_listener(recorder.clone());
        assert!(dispatch.audio_frame("s", vec![7], OPUS_SAMPLE_RATE, 2));
        assert!(dispatch.video_frame("v", vec![0xff, 0xd8], 320, 240));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            if recorder.audio.lock().unwrap().len() == 1
                && recorder.video.lock().unwrap().len() == 1
            {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "media not dispatched");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let audio = recorder.audio.lock().unwrap();
        assert_eq!(audio.len(), 1);
        assert_eq!(audio[0].0, "s");
        assert_eq!(audio[0].1, vec![7]);
        assert_eq!(audio[0].2, OPUS_SAMPLE_RATE);
        assert_eq!(audio[0].3, 2);
        let video = recorder.video.lock().unwrap();
        assert_eq!(video.len(), 1);
        assert_eq!(video[0].1, vec![0xff, 0xd8]);
        assert_eq!((video[0].2, video[0].3), (320, 240));
        drop(audio);
        drop(video);

        // A blocked platform callback fills the queue; further frames are
        // bounded by count/bytes and dropped instead of blocking the receiver.
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        struct BlockingListener {
            gate: Arc<(Mutex<bool>, Condvar)>,
            entered: std::sync::mpsc::Sender<()>,
        }
        impl MediaListener for BlockingListener {
            fn on_audio_frame(
                &self,
                _stream_id: &str,
                _pcm: Vec<u8>,
                _sample_rate: u32,
                _channels: u8,
            ) {
            }
            fn on_video_frame(
                &self,
                _stream_id: &str,
                _jpeg: Vec<u8>,
                _width: u32,
                _height: u32,
            ) {
                let _ = self.entered.send(());
                let (lock, cv) = &*self.gate;
                let mut released = lock.lock().unwrap();
                while !*released {
                    released = cv.wait(released).unwrap();
                }
            }
        }
        let blocked = MediaDispatch::new();
        blocked.set_listener(Arc::new(BlockingListener {
            gate: gate.clone(),
            entered: entered_tx,
        }));
        assert!(blocked.video_frame("v", vec![1u8; 1024], 64, 64));
        entered_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("listener callback did not start");
        let mut accepted = 0;
        let mut dropped = false;
        for _ in 0..cfg::MAX_QUEUED_FRAMES + 8 {
            let frame = vec![2u8; 1024];
            if blocked.video_frame("v", frame, 64, 64) {
                accepted += 1;
            } else {
                dropped = true;
                break;
            }
        }
        assert!(accepted > 0);
        assert!(dropped, "queue should reject frames once saturated");
        *gate.0.lock().unwrap() = true;
        gate.1.notify_all();
    }

    #[test]
    fn opus_roundtrip_encodes_and_decodes_frames() {
        let mut encoder = AudioEncoder::new(1).unwrap();
        let frame_bytes = AudioCodecParams::new(1).frame_bytes();
        // A constant low-amplitude tone keeps the encoder away from silence.
        let samples: Vec<i16> = (0..OPUS_SAMPLES_PER_FRAME)
            .map(|i| (((i as f32 * 440.0 * 2.0 * std::f32::consts::PI) / 48_000.0).sin() * 4000.0) as i16)
            .collect();
        let pcm = pcm_i16_to_le(&samples);
        assert_eq!(pcm.len(), frame_bytes);
        let packets = encoder.push_pcm(&pcm).unwrap();
        assert_eq!(packets.len(), 1);
        let mut decoder = AudioDecoder::new(1).unwrap();
        let mut out = Vec::new();
        decoder.decode_packet(&packets[0], &mut out).unwrap();
        assert_eq!(out.len(), frame_bytes);
    }

    #[tokio::test]
    async fn framing_rejects_bad_headers_and_handles_eof() {
        let (mut a, mut b) = duplex(1024);
        // Zero-length audio packet header is invalid.
        a.write_all(&[0, 0, 0, 1, 0, 0]).await.unwrap();
        assert!(matches!(
            read_audio_packet(&mut b).await,
            Err(Error::Protocol(_))
        ));

        // Oversized audio length is rejected before reading payload.
        let (mut a, mut b) = duplex(1024);
        let len = (OPUS_MAX_PACKET_BYTES as u16 + 1).to_be_bytes();
        a.write_all(&[0, 0, 0, 2, len[0], len[1]]).await.unwrap();
        assert!(matches!(
            read_audio_packet(&mut b).await,
            Err(Error::Protocol(_))
        ));

        // Truncated frame reports Closed (clean EOF) rather than a bogus packet.
        let (mut a, mut b) = duplex(1024);
        a.write_all(&[0, 0]).await.unwrap();
        drop(a);
        assert!(matches!(
            read_video_frame(&mut b).await,
            Err(Error::Closed)
        ));

        // Writers validate payloads before emitting bytes.
        let (mut a, _b) = duplex(1024);
        assert!(write_audio_packet(&mut a, 1, &[]).await.is_err());
        assert!(write_video_frame(&mut a, 1, 0, 10, &[1]).await.is_err());
    }
}

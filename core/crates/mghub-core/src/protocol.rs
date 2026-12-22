//! Wire protocol: length-prefixed CBOR frames carrying control messages.
//!
//! Frame layout: `u32` big-endian payload length, followed by the CBOR-encoded
//! [`Message`]. Control frames are tiny; the 1 MiB cap bounds memory use by a
//! misbehaving peer. Bulk data (files, audio) will use dedicated connections
//! with raw chunk streams, never this framing.

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};

use crate::error::{Error, Result};
use crate::state::DeviceStatus;

pub const PROTOCOL_VERSION: u32 = 3;

/// Largest control frame we are willing to read or write.
pub const MAX_FRAME_LEN: usize = 1024 * 1024;

/// Optional capabilities advertised in [`Hello::capabilities`].
pub const CAP_AUDIO_CAST: u32 = 1 << 0;
pub const CAP_SCREEN_CAST: u32 = 1 << 1;

/// Sent immediately on every connection, before any trust decision.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    pub device_id: String,
    pub name: String,
    pub proto: u32,
    pub listen_port: u16,
    /// Bitmask of optional features the device supports (reserved for later milestones).
    pub capabilities: u32,
}

/// Joiner -> host: "I would like to pair with you."
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairRequest {
    pub device_id: String,
    pub name: String,
}

/// Host -> joiner: carries the nonce both sides need to derive the SAS code.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairChallenge {
    pub device_id: String,
    pub name: String,
    pub nonce: String,
}

/// Sent first on a dedicated transfer data connection to claim a transfer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferOpen {
    pub transfer_id: String,
}

/// Sender offers a file to a paired peer. The receiver must answer with a
/// [`TransferResponse`] before the sender opens the data connection.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferOffer {
    pub transfer_id: String,
    pub file_name: String,
    pub file_size: u64,
}

/// Receiver's answer to a [`TransferOffer`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferResponse {
    pub transfer_id: String,
    pub accepted: bool,
}

/// Either side cancels a pending or active transfer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferCancel {
    pub transfer_id: String,
}

/// One clipboard update relayed from a paired device. The core enforces the
/// 64 KiB cap and per-peer `PERM_CLIPBOARD`; platform adapters only apply it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipboardText {
    pub text: String,
}

/// A notification forwarded from a paired device. `app` is the stable
/// package/app identifier used by the sender's per-app filter; `app_name` is
/// the display label.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotificationPosted {
    pub app: String,
    pub app_name: String,
    pub title: String,
    pub body: String,
}

/// Remote lock command, optionally carrying the target's configured PIN.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockCommand {
    pub pin: Option<String>,
}

/// Ask the target device to open a validated HTTP(S) URL.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenUrl {
    pub url: String,
}

/// Kind of one-way media stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamKind {
    /// Opus-encoded audio (48 kHz, 20 ms frames).
    Audio,
    /// JPEG-encoded screen frames.
    Video,
}

/// Sender asks a paired peer to receive a media stream. The receiver answers
/// with [`StreamResponse`]; when accepted the sender opens a dedicated TLS
/// connection with [`StreamOpen`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamRequest {
    pub stream_id: String,
    pub kind: StreamKind,
    /// Codec name: `opus` for audio, `jpeg` for video.
    pub codec: String,
    /// Audio channel count (1 or 2) for `StreamKind::Audio`.
    pub channels: Option<u8>,
    /// Audio sample rate in Hz for `StreamKind::Audio`.
    pub sample_rate: Option<u32>,
    /// Source dimensions for `StreamKind::Video`.
    pub width: Option<u32>,
    pub height: Option<u32>,
}

/// Receiver's answer to a [`StreamRequest`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamResponse {
    pub stream_id: String,
    pub accepted: bool,
}

/// Either side ends a media stream (or rejects a pending request).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamStop {
    pub stream_id: String,
}

/// First frame on a dedicated media-stream TLS connection.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamOpen {
    pub stream_id: String,
}

/// Trailer sent on the data connection after all file chunks: carries the
/// sender's SHA-256 so the receiver can verify what it wrote.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferComplete {
    pub transfer_id: String,
    pub sha256: String,
}

/// Every control message that can travel on a connection.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Message {
    Hello(Hello),
    Ping(u64),
    Pong(u64),
    PairRequest(PairRequest),
    PairChallenge(PairChallenge),
    /// A side's user decision. The device is trusted only once each side has
    /// both sent and received `accepted: true`.
    PairConfirm { accepted: bool },
    /// First frame on a dedicated file-data connection.
    TransferOpen(TransferOpen),
    TransferOffer(TransferOffer),
    TransferResponse(TransferResponse),
    TransferCancel(TransferCancel),
    TransferComplete(TransferComplete),
    /// Plain-text clipboard sync; ignored unless the receiver granted
    /// `PERM_CLIPBOARD` to the sending peer.
    ClipboardText(ClipboardText),
    /// Notification forwarded from a paired peer, gated by `PERM_NOTIFY`.
    NotificationPosted(NotificationPosted),
    /// Remote lock request, gated by `PERM_LOCK`.
    LockCommand(LockCommand),
    /// Find/ring request, gated by `PERM_FIND`.
    FindDevice,
    /// Open URL request, gated by `PERM_URL`.
    OpenUrl(OpenUrl),
    /// Presence update carrying battery/network status, gated by `PERM_STATUS`.
    StatusUpdate(DeviceStatus),
    /// Ask a paired peer to receive a media stream, gated by `PERM_AUDIO`
    /// (audio) or `PERM_SCREEN` (video).
    StreamRequest(StreamRequest),
    /// Receiver's answer to a [`StreamRequest`].
    StreamResponse(StreamResponse),
    /// Either side ends a media stream.
    StreamStop(StreamStop),
    /// First frame on a dedicated media-stream connection.
    StreamOpen(StreamOpen),
}

/// Encode and write one framed message.
pub async fn write_message<W: AsyncWrite + Unpin>(writer: &mut W, msg: &Message) -> Result<()> {
    let mut body = Vec::with_capacity(128);
    ciborium::into_writer(msg, &mut body)
        .map_err(|e| Error::Protocol(format!("encode failed: {e}")))?;
    if body.len() > MAX_FRAME_LEN {
        return Err(Error::Protocol("frame too large".into()));
    }
    writer.write_all(&(body.len() as u32).to_be_bytes()).await?;
    writer.write_all(&body).await?;
    writer.flush().await?;
    Ok(())
}

/// Read one framed message. Returns [`Error::Closed`] on a clean EOF.
pub async fn read_message<R: AsyncRead + Unpin>(reader: &mut R) -> Result<Message> {
    Ok(read_message_with_len(reader).await?.0)
}

/// Read one framed message and return its CBOR payload length as well.
/// Callers use the length to account for bytes against connection rate limits.
pub(crate) async fn read_message_with_len<R: AsyncRead + Unpin>(
    reader: &mut R,
) -> Result<(Message, usize)> {
    let mut len_buf = [0u8; 4];
    match reader.read_exact(&mut len_buf).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Err(Error::Closed),
        Err(e) => return Err(e.into()),
    }
    let len = u32::from_be_bytes(len_buf) as usize;
    if len == 0 || len > MAX_FRAME_LEN {
        return Err(Error::Protocol(format!("invalid frame length {len}")));
    }
    let mut body = vec![0u8; len];
    reader.read_exact(&mut body).await.map_err(|e| {
        if e.kind() == std::io::ErrorKind::UnexpectedEof {
            Error::Closed
        } else {
            e.into()
        }
    })?;
    let message = ciborium::from_reader(body.as_slice())
        .map_err(|e| Error::Protocol(format!("decode failed: {e}")))?;
    Ok((message, len))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::duplex;

    #[tokio::test]
    async fn frame_roundtrip() {
        let (mut a, mut b) = duplex(4096);
        let msg = Message::PairConfirm { accepted: true };
        write_message(&mut a, &msg).await.unwrap();
        assert_eq!(read_message(&mut b).await.unwrap(), msg);
    }

    #[tokio::test]
    async fn rejects_oversized_frame() {
        let (mut a, mut b) = duplex(64);
        a.write_all(&(MAX_FRAME_LEN as u32 + 1).to_be_bytes()).await.unwrap();
        assert!(matches!(read_message(&mut b).await, Err(Error::Protocol(_))));
    }
}

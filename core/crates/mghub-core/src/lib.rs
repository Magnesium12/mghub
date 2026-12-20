//! # mghub-core
//!
//! Platform-independent core of mghub: a local-network device hub where every
//! byte stays on the LAN and every connection is encrypted end to end.
//!
//! The two entry points are [`Node`] (the running node, driven by UIs through
//! [`NodeState`] snapshots) and the platform adapter traits that later
//! milestones implement outside this crate.
//!
//! Module map:
//! * [`identity`]  — device keypair, self-signed certificate, pinned public key
//! * [`trust`]     — paired devices and their per-feature permissions
//! * [`pairing`]   — pairing URI payload and the 6-digit short authentication string
//! * [`qr`]        — QR matrix generation for pairing payloads
//! * [`protocol`]  — framed CBOR control messages
//! * [`clipboard`] — clipboard text limits shared by platform adapters
//! * [`notification`] — notification payload limits shared by adapters
//! * [`actions`]   — remote lock/find/open-URL input validation
//! * [`settings`]  — persisted local feature settings (filters, lock pin)
//! * [`transfer`]  — streaming file chunks, SHA-256 checksums and safe paths
//! * [`streaming`] — Opus audio/screen-stream codecs, framing and jitter buffer
//! * [`transport`] — TLS 1.3 streams with pinned-key peer reports
//! * [`discovery`] — mDNS/DNS-SD presence
//! * [`engine`]    — the supervisor actor tying everything together
//! * [`state`]     — serializable UI state snapshot

pub mod actions;
pub mod clipboard;
pub mod config;
pub mod discovery;
pub mod engine;
pub mod error;
pub mod identity;
pub mod notification;
pub mod pairing;
pub mod protocol;
pub mod qr;
pub mod settings;
pub mod state;
pub mod streaming;
pub mod transfer;
pub mod transport;
pub mod trust;
pub mod util;

pub use engine::{Node, NodeConfig};
pub use error::{Error, Result};
pub use state::{DeviceStatus, DeviceView, NodeState, PairingUi};
pub use trust::TrustedDevice;

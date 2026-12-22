//! Supervisor-side clipboard state and message handling.
//!
//! Clipboard text travels on the peer's authenticated control connection. The
//! engine keeps only the most recent received value (no history file) because
//! the OS clipboard is the durable destination; UIs mirror this snapshot to
//! show incoming text and trigger notification/clipboard adapters.
//!
//! Permission model: `PERM_CLIPBOARD` is granted per peer and defaults off.
//! Receiving checks the sender's live trust record, so revoking the toggle
//! takes effect on the next message without reconnecting.

use super::Supervisor;
use crate::error::Result;
use crate::protocol::{ClipboardText, Message};
use crate::state::ClipboardView;
use crate::trust::{PERM_CLIPBOARD, TrustedDevice};
use crate::util::now_unix;

/// Bounded in-memory clipboard state owned by the supervisor.
pub(super) struct ClipboardState {
    latest: Option<ClipboardView>,
    revision: u64,
    /// Text most recently sent by this device. An immediate echo from a peer
    /// (for example after writing our clipboard into the OS) is ignored once
    /// so clipboard adapters cannot bounce the same value back and forth.
    last_sent: Option<String>,
}

impl ClipboardState {
    pub(super) fn new() -> Self {
        Self {
            latest: None,
            revision: 0,
            last_sent: None,
        }
    }

    pub(super) fn view(&self) -> Option<ClipboardView> {
        self.latest.clone()
    }

    pub(super) fn mark_sent(&mut self, text: &str) {
        self.last_sent = Some(text.to_string());
    }

    /// Record an accepted incoming value. Returns true when published state
    /// changed (callers republish only then).
    fn receive(&mut self, peer: TrustedDevice, text: String) -> bool {
        if self.last_sent.as_deref() == Some(text.as_str()) {
            self.last_sent = None;
            tracing::debug!("ignoring echoed clipboard text from {}", peer.id);
            return false;
        }
        self.last_sent = None;
        self.revision = self.revision.saturating_add(1);
        self.latest = Some(ClipboardView {
            text,
            peer_id: peer.id,
            peer_name: peer.name,
            received_at: now_unix(),
            revision: self.revision,
        });
        true
    }
}

impl Supervisor {
    /// Validate and broadcast clipboard text to every paired peer that is
    /// currently online. Returns how many control connections accepted it.
    /// Receivers independently enforce their own per-peer permission bit.
    pub(super) fn send_clipboard(&mut self, text: String) -> Result<usize> {
        crate::clipboard::validate_text(&text)?;
        let message = Message::ClipboardText(ClipboardText { text: text.clone() });
        let peers: Vec<String> = self.trusted.keys().cloned().collect();
        let mut sent = 0usize;
        for peer_id in peers {
            let Some(tx) = self.trusted.get(&peer_id).map(|conn| conn.tx.clone()) else {
                continue;
            };
            if tx.try_send(message.clone()).is_ok() {
                sent += 1;
            }
        }
        if sent > 0 {
            self.clipboard.mark_sent(&text);
        }
        Ok(sent)
    }

    /// Toggle clipboard sync permission for a paired device and persist it.
    pub(super) fn set_clipboard_enabled(&mut self, device_id: &str, enabled: bool) -> Result<()> {
        if self
            .trust
            .set_permission(device_id, PERM_CLIPBOARD, enabled)?
        {
            self.publish();
        }
        Ok(())
    }

    /// Handle a `ClipboardText` frame from an authenticated control peer.
    pub(super) fn on_clipboard_text(&mut self, peer_id: &str, message: ClipboardText) {
        let Some(record) = self.trust.get_by_id(peer_id).cloned() else {
            return;
        };
        if record.permissions & PERM_CLIPBOARD == 0 {
            tracing::debug!("ignoring clipboard text from {peer_id}: permission disabled");
            return;
        }
        if let Err(error) = crate::clipboard::validate_text(&message.text) {
            tracing::debug!("invalid clipboard text from {peer_id}: {error}");
            return;
        }
        if self.clipboard.receive(record, message.text) {
            self.publish();
        }
    }
}

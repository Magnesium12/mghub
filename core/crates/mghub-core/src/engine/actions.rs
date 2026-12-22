//! Supervisor-side remote lock, find/ring and open-URL actions.
//!
//! UI actions are events with monotonic revisions: platform adapters react to
//! a revision change once, while state snapshots stay serializable. Incoming
//! commands are gated by the sender's live trust record permissions. Remote
//! lock optionally requires the target's configured PIN and/or local
//! confirmation before it is approved for the platform adapter.

use std::collections::HashMap;
use std::time::Instant;

use zeroize::Zeroize;

use super::Supervisor;
use crate::actions::{validate_lock_pin, validate_url};
use crate::config::engine as engine_cfg;
use crate::error::Result;
use crate::protocol::{LockCommand, Message, OpenUrl};
use crate::state::{FindRequestView, LockPromptView, LockRequestView, OpenUrlView};
use crate::trust::{PERM_FIND, PERM_LOCK, PERM_URL};
use crate::util::now_unix;

/// Wrapper that zeroizes a PIN string when it leaves scope.
struct ZeroizingPin(Option<String>);

impl ZeroizingPin {
    fn as_deref(&self) -> Option<&str> {
        self.0.as_deref()
    }
}

impl Drop for ZeroizingPin {
    fn drop(&mut self) {
        if let Some(pin) = self.0.as_mut() {
            pin.zeroize();
        }
    }
}

struct LockAttempt {
    failures: u32,
    retry_after: Instant,
}

/// Incoming action events retained for platform adapters.
pub(super) struct ActionState {
    lock_prompt: Option<LockPromptView>,
    lock_request: Option<LockRequestView>,
    find_request: Option<FindRequestView>,
    open_url: Option<OpenUrlView>,
    lock_revision: u64,
    find_revision: u64,
    url_revision: u64,
    /// Per-peer failed remote-lock PIN attempts and next allowed attempt time.
    lock_attempts: HashMap<String, LockAttempt>,
}

impl ActionState {
    pub(super) fn new() -> Self {
        Self {
            lock_prompt: None,
            lock_request: None,
            find_request: None,
            open_url: None,
            lock_revision: 0,
            find_revision: 0,
            url_revision: 0,
            lock_attempts: HashMap::new(),
        }
    }

    fn lock_backoff_until(&self, peer_id: &str, now: Instant) -> bool {
        self.lock_attempts
            .get(peer_id)
            .is_some_and(|attempt| now < attempt.retry_after)
    }

    fn record_lock_failure(&mut self, peer_id: &str, now: Instant) {
        let failures = self
            .lock_attempts
            .get(peer_id)
            .map(|attempt| attempt.failures)
            .unwrap_or(0)
            .saturating_add(1);
        let shift = failures.saturating_sub(1).min(16);
        let multiplier = 1u32.checked_shl(shift).unwrap_or(u32::MAX);
        let delay = engine_cfg::LOCK_BACKOFF_BASE
            .saturating_mul(multiplier)
            .min(engine_cfg::LOCK_BACKOFF_MAX);
        self.lock_attempts.insert(
            peer_id.to_string(),
            LockAttempt {
                failures,
                retry_after: now + delay,
            },
        );
    }

    fn clear_lock_failures(&mut self, peer_id: &str) {
        self.lock_attempts.remove(peer_id);
    }

    pub(super) fn lock_prompt(&self) -> Option<LockPromptView> {
        self.lock_prompt.clone()
    }

    pub(super) fn lock_request(&self) -> Option<LockRequestView> {
        self.lock_request.clone()
    }

    pub(super) fn find_request(&self) -> Option<FindRequestView> {
        self.find_request.clone()
    }

    pub(super) fn open_url(&self) -> Option<OpenUrlView> {
        self.open_url.clone()
    }

    fn approve_lock(&mut self, prompt: &LockPromptView) {
        self.lock_revision = self.lock_revision.saturating_add(1);
        self.lock_request = Some(LockRequestView {
            revision: self.lock_revision,
            peer_id: prompt.peer_id.clone(),
            peer_name: prompt.peer_name.clone(),
            requested_at: prompt.requested_at,
        });
    }
}

impl Supervisor {
    // ----- outgoing commands ----------------------------------------------

    pub(super) fn send_lock(&mut self, device_id: &str, pin: Option<String>) -> Result<()> {
        let pin = ZeroizingPin(pin);
        if let Some(pin) = pin.as_deref() {
            validate_lock_pin(pin)?;
        }
        let mut command = LockCommand {
            pin: pin.as_deref().map(str::to_string),
        };
        let result = self.send_to_trusted(device_id, &Message::LockCommand(command.clone()));
        if let Some(pin) = command.pin.as_mut() {
            pin.zeroize();
        }
        result
    }

    pub(super) fn send_find(&mut self, device_id: &str) -> Result<()> {
        self.send_to_trusted(device_id, &Message::FindDevice)
    }

    pub(super) fn send_url(&mut self, device_id: &str, url: &str) -> Result<()> {
        validate_url(url)?;
        self.send_to_trusted(
            device_id,
            &Message::OpenUrl(OpenUrl {
                url: url.to_string(),
            }),
        )
    }

    // ----- local lock policy ----------------------------------------------

    pub(super) fn set_lock_pin(&mut self, pin: Option<String>) -> Result<()> {
        let pin = ZeroizingPin(pin);
        if let Some(pin) = pin.as_deref() {
            validate_lock_pin(pin)?;
        }
        let changed = self.settings.set_lock_pin(pin.as_deref())?;
        if changed {
            self.publish();
        }
        Ok(())
    }

    pub(super) fn set_lock_requires_confirmation(&mut self, enabled: bool) -> Result<()> {
        let changed = self.settings.lock_requires_confirmation() != enabled;
        self.settings.set_lock_requires_confirmation(enabled)?;
        if changed {
            self.publish();
        }
        Ok(())
    }

    /// Answer a pending remote-lock confirmation prompt. Rejection clears the
    /// prompt without executing; acceptance publishes a new lock event.
    pub(super) fn respond_lock_request(&mut self, accept: bool) {
        let Some(prompt) = self.actions.lock_prompt.take() else {
            return;
        };
        if accept {
            self.actions.approve_lock(&prompt);
        }
        self.publish();
    }

    // ----- incoming peer messages -----------------------------------------

    pub(super) fn on_lock_command(&mut self, peer_id: &str, mut command: LockCommand) {
        let candidate = ZeroizingPin(command.pin.take());
        let Some(record) = self.trust.get_by_id(peer_id).cloned() else {
            return;
        };
        if record.permissions & PERM_LOCK == 0 {
            tracing::debug!("ignoring lock command from {peer_id}: permission disabled");
            return;
        }
        let now = Instant::now();
        if self.actions.lock_backoff_until(peer_id, now) {
            tracing::debug!("rejecting lock command from {peer_id}: PIN backoff active");
            return;
        }
        if self.settings.has_lock_pin() {
            let verified = candidate
                .as_deref()
                .is_some_and(|pin| self.settings.verify_lock_pin(pin));
            if !verified {
                self.actions.record_lock_failure(peer_id, now);
                tracing::debug!("rejecting lock command from {peer_id}: wrong PIN");
                return;
            }
        }
        self.actions.clear_lock_failures(peer_id);
        let peer_name = self
            .trusted
            .get(peer_id)
            .map(|conn| conn.name.clone())
            .unwrap_or(record.name);
        let prompt = LockPromptView {
            peer_id: peer_id.to_string(),
            peer_name,
            requested_at: now_unix(),
        };
        if self.settings.lock_requires_confirmation() {
            self.actions.lock_prompt = Some(prompt);
            self.publish();
            return;
        }
        self.actions.lock_prompt = None;
        self.actions.approve_lock(&prompt);
        self.publish();
    }

    pub(super) fn on_find_device(&mut self, peer_id: &str) {
        if !self.peer_has_permission(peer_id, PERM_FIND) {
            tracing::debug!("ignoring find request from {peer_id}: permission disabled");
            return;
        }
        let Some(record) = self.trust.get_by_id(peer_id) else {
            return;
        };
        let peer_name = self
            .trusted
            .get(peer_id)
            .map(|conn| conn.name.clone())
            .unwrap_or_else(|| record.name.clone());
        self.actions.find_revision = self.actions.find_revision.saturating_add(1);
        self.actions.find_request = Some(FindRequestView {
            revision: self.actions.find_revision,
            peer_id: peer_id.to_string(),
            peer_name,
            requested_at: now_unix(),
        });
        self.publish();
    }

    pub(super) fn on_open_url(&mut self, peer_id: &str, request: OpenUrl) {
        if !self.peer_has_permission(peer_id, PERM_URL) {
            tracing::debug!("ignoring open-url from {peer_id}: permission disabled");
            return;
        }
        if let Err(error) = validate_url(&request.url) {
            tracing::debug!("invalid URL from {peer_id}: {error}");
            return;
        }
        let Some(record) = self.trust.get_by_id(peer_id) else {
            return;
        };
        let peer_name = self
            .trusted
            .get(peer_id)
            .map(|conn| conn.name.clone())
            .unwrap_or_else(|| record.name.clone());
        self.actions.url_revision = self.actions.url_revision.saturating_add(1);
        self.actions.open_url = Some(OpenUrlView {
            revision: self.actions.url_revision,
            peer_id: peer_id.to_string(),
            peer_name,
            url: request.url,
            received_at: now_unix(),
        });
        self.publish();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn lock_failures_back_off_exponentially_and_reset() {
        let mut actions = ActionState::new();
        let start = Instant::now();
        assert!(!actions.lock_backoff_until("peer-a", start));

        actions.record_lock_failure("peer-a", start);
        assert!(actions.lock_backoff_until("peer-a", start));
        assert!(actions.lock_backoff_until(
            "peer-a",
            start + engine_cfg::LOCK_BACKOFF_BASE - Duration::from_millis(1)
        ));
        assert!(!actions.lock_backoff_until(
            "peer-a",
            start + engine_cfg::LOCK_BACKOFF_BASE
        ));
        // Other peers are unaffected.
        assert!(!actions.lock_backoff_until("peer-b", start));

        let second = start + engine_cfg::LOCK_BACKOFF_BASE;
        actions.record_lock_failure("peer-a", second);
        assert!(actions.lock_backoff_until(
            "peer-a",
            second + engine_cfg::LOCK_BACKOFF_BASE
        ));
        assert!(!actions.lock_backoff_until(
            "peer-a",
            second + engine_cfg::LOCK_BACKOFF_BASE * 2
        ));

        actions.clear_lock_failures("peer-a");
        assert!(!actions.lock_backoff_until("peer-a", second));
    }
}


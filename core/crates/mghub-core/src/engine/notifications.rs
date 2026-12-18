//! Supervisor-side notification forwarding state and per-app filter.
//!
//! Senders keep a persisted block list of app identifiers; receivers enforce
//! per-peer `PERM_NOTIFY` and publish only the most recent accepted
//! notification so platform adapters (Android local notification, Linux
//! `org.freedesktop.Notifications`) can post it without retaining history.

use super::Supervisor;
use crate::error::Result;
use crate::notification::{validate_app, validate_payload};
use crate::protocol::{Message, NotificationPosted};
use crate::state::NotificationView;
use crate::trust::{PERM_NOTIFY, TrustedDevice};
use crate::util::now_unix;

/// Latest forwarded notification and its monotonic revision.
pub(super) struct NotificationState {
    latest: Option<NotificationView>,
    revision: u64,
}

impl NotificationState {
    pub(super) fn new() -> Self {
        Self {
            latest: None,
            revision: 0,
        }
    }

    pub(super) fn view(&self) -> Option<NotificationView> {
        self.latest.clone()
    }

    fn receive(
        &mut self,
        peer: TrustedDevice,
        app: String,
        app_name: String,
        title: String,
        body: String,
    ) -> bool {
        self.revision = self.revision.saturating_add(1);
        let app_name = if app_name.trim().is_empty() {
            app.clone()
        } else {
            app_name
        };
        self.latest = Some(NotificationView {
            revision: self.revision,
            app,
            app_name,
            title,
            body,
            peer_id: peer.id,
            peer_name: peer.name,
            received_at: now_unix(),
        });
        true
    }
}

impl Supervisor {
    /// Validate, filter and broadcast a notification to online paired peers.
    /// Returns how many control connections accepted it. Receivers enforce
    /// their own per-peer notification permission.
    pub(super) fn send_notification(
        &mut self,
        app: String,
        app_name: String,
        title: String,
        body: String,
    ) -> Result<usize> {
        validate_payload(&app, &app_name, &title, &body)?;
        // Filtering happens in the core so every sender adapter shares the
        // same persisted per-app block list.
        if self.settings.is_notification_app_blocked(&app) {
            return Ok(0);
        }
        let message = Message::NotificationPosted(NotificationPosted {
            app,
            app_name,
            title,
            body,
        });
        Ok(self.broadcast_to_trusted(&message))
    }

    /// Persist a per-app notification block-list change.
    pub(super) fn set_notification_app_blocked(&mut self, app: &str, blocked: bool) -> Result<()> {
        validate_app(app)?;
        if self.settings.set_notification_app_blocked(app, blocked)? {
            self.publish();
        }
        Ok(())
    }

    /// Handle a forwarded notification from an authenticated control peer.
    pub(super) fn on_notification_posted(&mut self, peer_id: &str, message: NotificationPosted) {
        let Some(record) = self.trust.get_by_id(peer_id).cloned() else {
            return;
        };
        if record.permissions & PERM_NOTIFY == 0 {
            tracing::debug!("ignoring notification from {peer_id}: permission disabled");
            return;
        }
        if let Err(error) = validate_payload(
            &message.app,
            &message.app_name,
            &message.title,
            &message.body,
        ) {
            tracing::debug!("invalid notification from {peer_id}: {error}");
            return;
        }
        if self.notifications.receive(
            record,
            message.app,
            message.app_name,
            message.title,
            message.body,
        ) {
            self.publish();
        }
    }
}

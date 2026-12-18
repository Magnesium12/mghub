//! Presence status state: local status broadcast and peer status updates.
//!
//! Platform adapters report battery/charging/network snapshots locally via
//! [`Supervisor::set_local_status`]; the supervisor pushes them to connected
//! peers and stores the latest per-connection status for the device list.

use super::Supervisor;
use crate::actions::validate_status;
use crate::error::Result;
use crate::protocol::Message;
use crate::state::DeviceStatus;
use crate::trust::PERM_STATUS;

/// Local status as last reported by the platform adapter.
pub(super) struct StatusState {
    local: Option<DeviceStatus>,
}

impl StatusState {
    pub(super) fn new() -> Self {
        Self { local: None }
    }

    pub(super) fn local_view(&self) -> Option<DeviceStatus> {
        self.local.clone()
    }
}

impl Supervisor {
    /// Store and broadcast this device's status. Passing the same value is a
    /// no-op so pollers do not generate needless traffic or snapshots.
    pub(super) fn set_local_status(&mut self, status: Option<DeviceStatus>) -> Result<()> {
        if let Some(value) = &status {
            validate_status(value)?;
        }
        if self.status.local == status {
            return Ok(());
        }
        self.status.local = status.clone();
        if let Some(value) = status {
            self.broadcast_to_trusted(&Message::StatusUpdate(value));
        }
        self.publish();
        Ok(())
    }

    /// Apply a status update from an authenticated peer, gated by the
    /// sender's `PERM_STATUS` permission on this device.
    pub(super) fn on_status_update(&mut self, peer_id: &str, status: DeviceStatus) {
        if !self.peer_has_permission(peer_id, PERM_STATUS) {
            tracing::debug!("ignoring status from {peer_id}: permission disabled");
            return;
        }
        if let Err(error) = validate_status(&status) {
            tracing::debug!("invalid status from {peer_id}: {error}");
            return;
        }
        let Some(conn) = self.trusted.get_mut(peer_id) else {
            return;
        };
        if conn.status.as_ref() == Some(&status) {
            return;
        }
        conn.status = Some(status);
        self.publish();
    }
}

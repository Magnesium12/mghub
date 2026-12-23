//! Linux notification receiver: shows notifications forwarded by peers.
//!
//! The core publishes the latest accepted notification with a monotonic
//! revision. This adapter watches that revision and calls
//! `org.freedesktop.Notifications.Notify` on the session bus through zbus,
//! falling back to `notify-send` when the D-Bus call is unavailable.

use std::collections::HashMap;
use std::sync::mpsc;
use std::sync::Arc;
use std::thread;

use mghub_core::notification::{preview, sanitize_display_text};
use mghub_core::state::NotificationView;
use mghub_core::Node;

use crate::commands;
use crate::config::adapters;

/// Start forwarding core notification revisions to the desktop.
pub fn start(node: Arc<Node>, rt: tokio::runtime::Handle) {
    let (tx, rx) = mpsc::channel::<NotificationView>();
    rt.spawn(async move {
        let mut watch = node.subscribe();
        let mut last_revision = watch
            .borrow_and_update()
            .notification
            .as_ref()
            .map(|note| note.revision)
            .unwrap_or(0);
        loop {
            if watch.changed().await.is_err() {
                break;
            }
            let snapshot = watch.borrow_and_update().clone();
            if let Some(note) = snapshot.notification {
                if note.revision > last_revision {
                    last_revision = note.revision;
                    if tx.send(note).is_err() {
                        break;
                    }
                }
            }
        }
    });

    // zbus blocking calls live on their own thread so the UI/tokio loop never
    // stalls if the session bus is slow.
    let _ = thread::Builder::new()
        .name("mghub-notifications".into())
        .spawn(move || run_notifier(rx));
}

fn run_notifier(rx: mpsc::Receiver<NotificationView>) {
    while let Ok(note) = rx.recv() {
        let (summary, body) = format_notification(&note);
        if let Err(error) = show_via_zbus(&summary, &body) {
            tracing::debug!("D-Bus notification failed ({error}); trying notify-send");
            if let Some(mut command) = commands::command("notify-send") {
                let _ = command
                    .arg("--")
                    .arg(&summary)
                    .arg(&body)
                    .spawn();
            }
        }
    }
}

fn format_notification(note: &NotificationView) -> (String, String) {
    let app = if note.app_name.trim().is_empty() {
        note.app.as_str()
    } else {
        note.app_name.as_str()
    };
    let summary = if note.title.trim().is_empty() {
        format!("{app} · from {}", note.peer_name)
    } else {
        format!("{app}: {}", preview(&note.title, adapters::NOTIFICATION_TITLE_PREVIEW))
    };
    let body = if note.body.trim().is_empty() {
        format!("From {}", note.peer_name)
    } else {
        format!("{} · from {}", preview(&note.body, adapters::NOTIFICATION_BODY_PREVIEW), note.peer_name)
    };
    (sanitize_display_text(&summary), sanitize_display_text(&body))
}

fn show_via_zbus(summary: &str, body: &str) -> zbus::Result<()> {
    let connection = zbus::blocking::Connection::session()?;
    let proxy = zbus::blocking::Proxy::new(
        &connection,
        "org.freedesktop.Notifications",
        "/org/freedesktop/Notifications",
        "org.freedesktop.Notifications",
    )?;
    let hints = HashMap::<&str, zbus::zvariant::Value<'_>>::new();
    let _: u32 = proxy.call(
        "Notify",
        &(
            "mghub",
            0u32,
            "",
            summary,
            body,
            Vec::<&str>::new(),
            hints,
            -1i32,
        ),
    )?;
    Ok(())
}

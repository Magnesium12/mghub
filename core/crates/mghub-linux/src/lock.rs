//! Linux remote-lock adapter.
//!
//! Reacts once per `lock_request.revision` snapshot. Tries systemd-logind's
//! `LockSessions` over the system bus first, then the freedesktop
//! ScreenSaver session interface, then CLI fallbacks. All paths are
//! best-effort because desktop/compositor setups differ.

use std::sync::Arc;

use mghub_core::Node;

use crate::commands;

/// Start watching remote lock requests from the core.
pub fn start(node: Arc<Node>, rt: tokio::runtime::Handle) {
    rt.spawn(async move {
        let mut watch = node.subscribe();
        let mut last_revision = watch
            .borrow_and_update()
            .lock_request
            .as_ref()
            .map(|lock| lock.revision)
            .unwrap_or(0);
        loop {
            if watch.changed().await.is_err() {
                break;
            }
            let snapshot = watch.borrow_and_update().clone();
            let Some(request) = snapshot.lock_request else {
                continue;
            };
            if request.revision <= last_revision {
                continue;
            }
            last_revision = request.revision;
            let peer = request.peer_name.clone();
            tokio::task::spawn_blocking(move || {
                if !perform_lock() {
                    tracing::debug!("remote lock from {peer} could not lock this session");
                }
            })
            .await
            .ok();
        }
    });
}

/// Lock the current session through logind, ScreenSaver or a CLI fallback.
pub fn perform_lock() -> bool {
    if lock_via_logind() {
        return true;
    }
    if lock_via_screensaver() {
        return true;
    }
    if command_succeeds("loginctl", &["lock-session"]) {
        return true;
    }
    command_succeeds("xdg-screensaver", &["lock"])
}

fn lock_via_logind() -> bool {
    let Ok(connection) = zbus::blocking::Connection::system() else {
        return false;
    };
    let Ok(proxy) = zbus::blocking::Proxy::new(
        &connection,
        "org.freedesktop.login1",
        "/org/freedesktop/login1",
        "org.freedesktop.login1.Manager",
    ) else {
        return false;
    };
    proxy.call_noreply("LockSessions", &()).is_ok()
}

fn lock_via_screensaver() -> bool {
    let Ok(connection) = zbus::blocking::Connection::session() else {
        return false;
    };
    let Ok(proxy) = zbus::blocking::Proxy::new(
        &connection,
        "org.freedesktop.ScreenSaver",
        "/org/freedesktop/ScreenSaver",
        "org.freedesktop.ScreenSaver",
    ) else {
        return false;
    };
    matches!(proxy.call::<_, _, bool>("Lock", &()), Ok(true))
}

fn command_succeeds(program: &str, args: &[&str]) -> bool {
    let Some(mut command) = commands::command(program) else {
        return false;
    };
    command
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

//! Linux system-clipboard bridge.
//!
//! X11 uses `arboard` directly for both reading and writing. Wayland relies on
//! the `wl-clipboard` tools (`wl-paste --watch` for changes, `wl-copy` for
//! writes); both are best-effort because compositor support and installed
//! tools vary.
//!
//! The bridge is intentionally one-way per event and suppresses echoes: when
//! a remote value is written to the OS clipboard we remember it, so the local
//! watcher does not immediately broadcast it back to the peer.

use std::io::{BufRead, BufReader, Read as _, Write as _};
use std::process::Stdio;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::thread;

use base64::Engine as _;
use mghub_core::clipboard::{validate_text, MAX_CLIPBOARD_BYTES};
use mghub_core::Node;

use crate::commands;
use crate::config::adapters;

/// How often X11 polls the clipboard for local changes.
const X11_POLL_INTERVAL: std::time::Duration = adapters::CLIPBOARD_X11_POLL_INTERVAL;

/// Maximum base64 line length the Wayland watcher will buffer before
/// discarding the rest of that line. Matches `MAX_CLIPBOARD_BYTES` encoded.
const WAYLAND_WATCH_MAX_LINE: usize = ((MAX_CLIPBOARD_BYTES + 2) / 3) * 4;

enum BridgeEvent {
    /// New clipboard text produced locally and ready to send to peers.
    Local(String),
    /// Clipboard text received from a peer and to be written locally.
    Remote(String),
}

/// Start watching the system clipboard and applying peer updates.
///
/// Failures to initialize a platform backend are logged rather than fatal:
/// clipboard sync is an optional feature and must not keep the app from
/// starting (for example on a headless or unsupported compositor).
pub fn start(node: Arc<Node>, rt: tokio::runtime::Handle) {
    let (tx, rx) = mpsc::channel::<BridgeEvent>();
    spawn_state_watcher(node.clone(), rt.clone(), tx.clone());

    let result = if is_wayland() {
        spawn_wayland_backend(rx, tx, node, rt)
    } else {
        spawn_x11_backend(rx, node, rt)
    };
    if let Err(error) = result {
        tracing::debug!("clipboard bridge unavailable: {error}");
    }
}

/// Forward newly received clipboard revisions from core state to the backend.
fn spawn_state_watcher(
    node: Arc<Node>,
    rt: tokio::runtime::Handle,
    tx: Sender<BridgeEvent>,
) {
    rt.spawn(async move {
        let mut rx = node.subscribe();
        let mut last_revision = rx
            .borrow_and_update()
            .clipboard
            .as_ref()
            .map(|clip| clip.revision)
            .unwrap_or(0);
        loop {
            if rx.changed().await.is_err() {
                break;
            }
            let snapshot = rx.borrow_and_update().clone();
            if let Some(clipboard) = snapshot.clipboard {
                if clipboard.revision > last_revision {
                    last_revision = clipboard.revision;
                    if tx.send(BridgeEvent::Remote(clipboard.text)).is_err() {
                        break;
                    }
                }
            }
        }
    });
}

fn is_wayland() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
}

fn forward_to_core(node: &Arc<Node>, rt: &tokio::runtime::Handle, text: String) {
    if validate_text(&text).is_err() {
        return;
    }
    let node = node.clone();
    rt.spawn(async move {
        if let Err(error) = node.send_clipboard(&text).await {
            tracing::debug!("clipboard send failed: {error}");
        }
    });
}

// ---------------------------------------------------------------------------
// X11 (arboard)
// ---------------------------------------------------------------------------

fn spawn_x11_backend(
    rx: mpsc::Receiver<BridgeEvent>,
    node: Arc<Node>,
    rt: tokio::runtime::Handle,
) -> Result<(), String> {
    let mut clipboard = arboard::Clipboard::new()
        .map_err(|e| format!("arboard unavailable: {e}"))?;
    thread::Builder::new()
        .name("mghub-clipboard-x11".into())
        .spawn(move || run_x11(rx, node, rt, &mut clipboard))
        .map_err(|e| e.to_string())?;
    Ok(())
}

fn run_x11(
    rx: mpsc::Receiver<BridgeEvent>,
    node: Arc<Node>,
    rt: tokio::runtime::Handle,
    clipboard: &mut arboard::Clipboard,
) {
    // Treat whatever was already on the clipboard at startup as the baseline
    // rather than syncing old content. Keeping an empty baseline (Some(""))
    // means the first copy after starting with an empty clipboard still syncs.
    let mut last_text: Option<String> = clipboard.get_text().ok();
    loop {
        match rx.recv_timeout(X11_POLL_INTERVAL) {
            Ok(BridgeEvent::Remote(text)) => {
                apply_x11(clipboard, &text, &mut last_text);
                // Drain any queued updates before polling so the newest wins.
                while let Ok(BridgeEvent::Remote(text)) = rx.try_recv() {
                    apply_x11(clipboard, &text, &mut last_text);
                }
            }
            Ok(BridgeEvent::Local(_)) => {}
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }

        match clipboard.get_text() {
            Ok(text) if !text.is_empty() => {
                if last_text.as_deref() != Some(text.as_str()) {
                    last_text = Some(text.clone());
                    forward_to_core(&node, &rt, text);
                }
            }
            Ok(_) => {}
            Err(error) => tracing::trace!("clipboard read failed: {error}"),
        }
    }
}

fn apply_x11(clipboard: &mut arboard::Clipboard, text: &str, last_text: &mut Option<String>) {
    // Record before writing so the next poll treats the value as ours.
    *last_text = Some(text.to_string());
    if let Err(error) = clipboard.set_text(text.to_owned()) {
        tracing::debug!("clipboard write failed: {error}");
    }
}

// ---------------------------------------------------------------------------
// Wayland (wl-paste --watch / wl-copy)
// ---------------------------------------------------------------------------

fn spawn_wayland_backend(
    rx: mpsc::Receiver<BridgeEvent>,
    tx: Sender<BridgeEvent>,
    node: Arc<Node>,
    rt: tokio::runtime::Handle,
) -> Result<(), String> {
    // The watcher is optional: without wl-paste we can still apply incoming
    // text through wl-copy.
    if let Err(error) = spawn_wayland_watcher(tx) {
        tracing::debug!("wl-paste watcher unavailable: {error}");
    }
    thread::Builder::new()
        .name("mghub-clipboard-wayland".into())
        .spawn(move || run_wayland(rx, node, rt))
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// Run `wl-paste --watch` and emit one decoded line per clipboard change.
///
/// The watch command base64-encodes stdin and prints a newline, giving us a
/// delimiter even when the copied text contains newlines or binary data.
fn spawn_wayland_watcher(tx: Sender<BridgeEvent>) -> Result<(), String> {
    let mut command =
        commands::command("wl-paste").ok_or_else(|| "trusted wl-paste was not found".to_string())?;
    let mut child = command
        .args(["--watch", "sh", "-c", "base64 -w0; echo"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("cannot start wl-paste: {e}"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "wl-paste produced no stdout".to_string())?;
    thread::Builder::new()
        .name("mghub-clipboard-wl-paste".into())
        .spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut line = Vec::new();
            loop {
                match read_bounded_line(&mut reader, WAYLAND_WATCH_MAX_LINE, &mut line) {
                    Ok(BoundedLine::Line) => {}
                    // Oversized selections are discarded without buffering.
                    Ok(BoundedLine::TooLong) => continue,
                    Ok(BoundedLine::Eof) | Err(_) => break,
                }
                let Ok(encoded) = std::str::from_utf8(&line) else {
                    continue;
                };
                let Ok(bytes) =
                    base64::engine::general_purpose::STANDARD.decode(encoded.trim())
                else {
                    continue;
                };
                if bytes.len() > MAX_CLIPBOARD_BYTES {
                    continue;
                }
                let Ok(text) = String::from_utf8(bytes) else {
                    continue;
                };
                if tx.send(BridgeEvent::Local(text)).is_err() {
                    break;
                }
            }
            let _ = child.kill();
            let _ = child.wait();
        })
        .map_err(|e| e.to_string())?;
    Ok(())
}

enum BoundedLine {
    Line,
    TooLong,
    Eof,
}

/// Read one newline-delimited record without ever buffering more than
/// `max_len` bytes. Bytes past the cap are consumed and discarded until the
/// delimiter so the child pipe cannot fill and block the watcher.
fn read_bounded_line<R: BufRead>(
    reader: &mut R,
    max_len: usize,
    out: &mut Vec<u8>,
) -> std::io::Result<BoundedLine> {
    out.clear();
    let mut too_long = false;
    loop {
        let buf = reader.fill_buf()?;
        if buf.is_empty() {
            if too_long {
                return Ok(BoundedLine::TooLong);
            }
            if out.is_empty() {
                return Ok(BoundedLine::Eof);
            }
            return Ok(BoundedLine::Line);
        }
        if let Some(pos) = buf.iter().position(|&b| b == b'\n') {
            if !too_long {
                if out.len().saturating_add(pos) > max_len {
                    too_long = true;
                    out.clear();
                } else {
                    out.extend_from_slice(&buf[..pos]);
                }
            }
            reader.consume(pos + 1);
            return Ok(if too_long {
                BoundedLine::TooLong
            } else {
                BoundedLine::Line
            });
        }
        let len = buf.len();
        if !too_long {
            if out.len().saturating_add(len) > max_len {
                too_long = true;
                out.clear();
            } else {
                out.extend_from_slice(buf);
            }
        }
        reader.consume(len);
    }
}

fn run_wayland(
    rx: mpsc::Receiver<BridgeEvent>,
    node: Arc<Node>,
    rt: tokio::runtime::Handle,
) {
    // Read the current selection once so startup content is not broadcast as
    // a fresh copy. If wl-paste is unavailable this stays None and the watcher
    // is unavailable too.
    let mut last_text = read_wayland_text();
    while let Ok(event) = rx.recv() {
        match event {
            BridgeEvent::Remote(text) => {
                // Remember the value before wl-copy so the watcher sees it as
                // our own write and does not echo it back to the peer.
                last_text = Some(text.clone());
                if let Err(error) = write_wayland(&text) {
                    tracing::debug!("wl-copy failed: {error}");
                }
            }
            BridgeEvent::Local(text) => {
                if last_text.as_deref() == Some(text.as_str()) {
                    continue;
                }
                last_text = Some(text.clone());
                forward_to_core(&node, &rt, text);
            }
        }
    }
}

/// Read the current Wayland selection synchronously, if `wl-paste` works.
/// Reads are capped at `MAX_CLIPBOARD_BYTES`; oversized selections are
/// discarded and the child is killed rather than buffered.
fn read_wayland_text() -> Option<String> {
    let mut child = commands::command("wl-paste")?
        .arg("--no-newline")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let stdout = child.stdout.take()?;
    let mut buf = Vec::new();
    let mut reader = stdout.take((MAX_CLIPBOARD_BYTES as u64).saturating_add(1));
    let read_result = reader.read_to_end(&mut buf);
    drop(reader);
    if read_result.is_err() || buf.len() > MAX_CLIPBOARD_BYTES {
        let _ = child.kill();
        let _ = child.wait();
        return None;
    }
    let status = child.wait().ok()?;
    if !status.success() {
        return None;
    }
    String::from_utf8(buf).ok()
}

fn write_wayland(text: &str) -> std::io::Result<()> {
    let mut command = commands::command("wl-copy").ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::NotFound, "trusted wl-copy was not found")
    })?;
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(text.as_bytes())?;
    }
    // wl-copy forks a background server for the selection and exits.
    let status = child.wait()?;
    if status.success() {
        Ok(())
    } else {
        Err(std::io::Error::other(format!("wl-copy exited with {status}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn bounded_line_reader_caps_and_recovers() {
        let mut data = Vec::new();
        data.extend_from_slice(b"short\n");
        data.extend(std::iter::repeat(b'A').take(100));
        data.extend_from_slice(b"\nafter\n");
        data.extend_from_slice(b"tail");
        let mut reader = BufReader::new(Cursor::new(data));
        let mut out = Vec::new();

        assert!(matches!(
            read_bounded_line(&mut reader, 8, &mut out),
            Ok(BoundedLine::Line)
        ));
        assert_eq!(out, b"short");

        assert!(matches!(
            read_bounded_line(&mut reader, 8, &mut out),
            Ok(BoundedLine::TooLong)
        ));
        assert!(out.is_empty());

        assert!(matches!(
            read_bounded_line(&mut reader, 8, &mut out),
            Ok(BoundedLine::Line)
        ));
        assert_eq!(out, b"after");

        assert!(matches!(
            read_bounded_line(&mut reader, 8, &mut out),
            Ok(BoundedLine::Line)
        ));
        assert_eq!(out, b"tail");

        assert!(matches!(
            read_bounded_line(&mut reader, 8, &mut out),
            Ok(BoundedLine::Eof)
        ));
    }
}

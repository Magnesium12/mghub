//! Notification payload validation and text previews shared by adapters.
//!
//! Forwarded notifications are bounded before they cross the wire or reach
//! platform notification daemons. The app identifier is kept separate from
//! its display label so per-app filters stay stable even if a label changes.

use crate::error::{Error, Result};

pub const MAX_APP_ID_BYTES: usize = 256;
pub const MAX_APP_NAME_BYTES: usize = 128;
pub const MAX_TITLE_BYTES: usize = 1024;
pub const MAX_BODY_BYTES: usize = 4096;

/// Validate a notification app identifier (package name / stable app id).
pub fn validate_app(app: &str) -> Result<()> {
    let trimmed = app.trim();
    if trimmed.is_empty() {
        return Err(Error::InvalidInput("notification app is empty".into()));
    }
    if app.as_bytes().len() > MAX_APP_ID_BYTES {
        return Err(Error::InvalidInput("notification app is too long".into()));
    }
    if app.chars().any(|c| c == '\0' || c.is_control()) {
        return Err(Error::InvalidInput(
            "notification app contains control characters".into(),
        ));
    }
    Ok(())
}

/// Validate one notification payload before forwarding or publishing it.
pub fn validate_payload(app: &str, app_name: &str, title: &str, body: &str) -> Result<()> {
    validate_app(app)?;
    if app_name.len() > MAX_APP_NAME_BYTES {
        return Err(Error::InvalidInput("notification app name is too long".into()));
    }
    if title.len() > MAX_TITLE_BYTES {
        return Err(Error::InvalidInput("notification title is too long".into()));
    }
    if body.len() > MAX_BODY_BYTES {
        return Err(Error::InvalidInput("notification body is too long".into()));
    }
    if app_name.contains('\0') || title.contains('\0') || body.contains('\0') {
        return Err(Error::InvalidInput(
            "notification contains a NUL character".into(),
        ));
    }
    if title.trim().is_empty() && body.trim().is_empty() {
        return Err(Error::InvalidInput("notification has no content".into()));
    }
    Ok(())
}

/// Collapse whitespace and truncate by characters for notification previews.
pub fn preview(text: &str, max_chars: usize) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= max_chars {
        return collapsed;
    }
    let keep = max_chars.saturating_sub(1);
    let mut out: String = collapsed.chars().take(keep).collect();
    out.push('…');
    out
}

/// Strip control/format characters and collapse whitespace for notification
/// display. Escape sequences become spaces so terminal-like rendering and
/// bidirectional overrides cannot corrupt or spoof peer-supplied text.
pub fn sanitize_display_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut pending_space = false;
    for ch in text.chars() {
        if ch.is_control() || crate::util::is_format_char(ch) || ch.is_whitespace() {
            pending_space = !out.is_empty();
            continue;
        }
        if pending_space {
            out.push(' ');
            pending_space = false;
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_payloads_and_caps_sizes() {
        assert!(validate_payload("com.example.app", "Example", "Title", "Body").is_ok());
        assert!(validate_payload("", "Example", "Title", "Body").is_err());
        assert!(validate_payload("app", "Example", " ", "").is_err());
        assert!(validate_payload("app", "Example", "x".repeat(MAX_TITLE_BYTES + 1).as_str(), "body").is_err());
        assert!(validate_payload("app", "Example", "title", "x".repeat(MAX_BODY_BYTES + 1).as_str()).is_err());
    }

    #[test]
    fn preview_collapses_whitespace_and_truncates() {
        assert_eq!(preview("hello \n  world", 40), "hello world");
        let shortened = preview("abcdefghij", 5);
        assert_eq!(shortened, "abcd…");
    }

    #[test]
    fn sanitize_strips_control_and_format_characters() {
        assert_eq!(
            sanitize_display_text("bad\x1b[31m red\u{202e} text\nnext"),
            "bad [31m red text next"
        );
        assert_eq!(sanitize_display_text("\x07\x1b  ok  "), "ok");
        assert_eq!(sanitize_display_text("-flag"), "-flag");
    }
}

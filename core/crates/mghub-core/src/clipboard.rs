//! Clipboard payload constraints.
//!
//! Clipboard text travels on the authenticated control connection as a single
//! CBOR message. The 64 KiB cap keeps snapshots and UI state bounded while
//! still allowing normal multi-paragraph text. Validation lives in the core so
//! every platform adapter applies the same limit and error messages.

use crate::error::{Error, Result};

/// Maximum UTF-8 payload size accepted for clipboard sync (64 KiB).
pub const MAX_CLIPBOARD_BYTES: usize = 64 * 1024;

/// Reject empty or oversized clipboard text before it enters state or the wire.
pub fn validate_text(text: &str) -> Result<()> {
    if text.is_empty() {
        return Err(Error::InvalidInput("clipboard text is empty".into()));
    }
    if text.len() > MAX_CLIPBOARD_BYTES {
        return Err(Error::InvalidInput(format!(
            "clipboard text is {} bytes; limit is {MAX_CLIPBOARD_BYTES}",
            text.len()
        )));
    }
    Ok(())
}

/// One-line excerpt for notifications and compact UI rows.
///
/// Collapsing whitespace first avoids pasting multi-line content into places
/// where a single-line preview is expected (Android notifications, subtitles).
pub fn preview(text: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut count = 0usize;
    let mut last_space = false;
    for ch in text.chars() {
        let ch = if ch.is_whitespace() { ' ' } else { ch };
        if ch == ' ' && last_space {
            continue;
        }
        last_space = ch == ' ';
        if count >= max_chars {
            out.push('…');
            break;
        }
        out.push(ch);
        count += 1;
    }
    out.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enforces_clipboard_size_cap() {
        assert!(validate_text("").is_err());
        assert!(validate_text("hello").is_ok());
        // The limit is measured in UTF-8 bytes, not characters.
        let exact = "a".repeat(MAX_CLIPBOARD_BYTES);
        assert!(validate_text(&exact).is_ok());
        let too_big = "a".repeat(MAX_CLIPBOARD_BYTES + 1);
        assert!(validate_text(&too_big).is_err());
    }

    #[test]
    fn preview_collapses_whitespace_and_truncates() {
        assert_eq!(preview("a\n\n b\tc", 20), "a b c");
        assert_eq!(preview("abcdef", 3), "abc…");
    }
}

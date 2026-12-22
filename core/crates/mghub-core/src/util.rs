//! Small shared helpers: base64, randomness, time, atomic file writes.

use std::io::Write as _;
use std::net::IpAddr;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use rand::RngCore as _;

use crate::error::{Error, Result};

/// Base64url (no padding) — the encoding used for pins, nonces and fingerprints.
pub fn b64_encode(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

pub fn b64_decode(text: &str) -> Result<Vec<u8>> {
    URL_SAFE_NO_PAD
        .decode(text)
        .map_err(|e| Error::InvalidInput(format!("bad base64: {e}")))
}

/// Cryptographically secure random bytes from the OS.
pub fn random_bytes(len: usize) -> Vec<u8> {
    let mut buf = vec![0u8; len];
    rand::rngs::OsRng.fill_bytes(&mut buf);
    buf
}

/// A 256-bit random token, base64url encoded (43 characters).
pub fn random_token() -> String {
    b64_encode(&random_bytes(32))
}

/// Random device id: 16 bytes as 32 lowercase hex characters.
pub fn random_device_id() -> String {
    random_bytes(16).iter().map(|b| format!("{b:02x}")).collect()
}

/// Maximum accepted device identifier length in bytes.
pub const MAX_DEVICE_ID_LEN: usize = 64;
/// Maximum accepted device display-name length in bytes.
pub const MAX_DEVICE_NAME_LEN: usize = 128;

/// Validate a peer-supplied device id before storage or display.
///
/// Generated ids are 32 lowercase hex characters, but older/manual ids up to
/// 64 characters of ASCII alphanumerics, `-` and `_` are also accepted.
pub fn validate_device_id(id: &str) -> Result<()> {
    if id.is_empty()
        || id.len() > MAX_DEVICE_ID_LEN
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(Error::InvalidInput("invalid device id".into()));
    }
    Ok(())
}

/// Unicode format characters (category Cf) that can spoof or reorder text.
pub(crate) fn is_format_char(c: char) -> bool {
    matches!(
        c as u32,
        0x00AD
            | 0x061C
            | 0x180E
            | 0x200B..=0x200F
            | 0x202A..=0x202E
            | 0x2060..=0x206F
            | 0xFEFF
            | 0xFFF9..=0xFFFB
            | 0x13430..=0x1343F
            | 0x1BCA0..=0x1BCA3
            | 0x1D173..=0x1D17A
            | 0xE0001
            | 0xE0020..=0xE007F
    )
}

/// Validate a peer-supplied device name before storage or display.
pub fn validate_device_name(name: &str) -> Result<()> {
    if name.is_empty()
        || name.len() > MAX_DEVICE_NAME_LEN
        || name.trim().is_empty()
        || name
            .chars()
            .any(|c| c.is_control() || is_format_char(c))
    {
        return Err(Error::InvalidInput("invalid device name".into()));
    }
    Ok(())
}

/// Whether `ip` is a routable LAN unicast address suitable for automatic
/// outbound connections (rejecting loopback, link-local, multicast, broadcast
/// and unspecified destinations).
pub fn is_auto_dial_addr(ip: IpAddr) -> bool {
    if ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() {
        return false;
    }
    match ip {
        IpAddr::V4(v4) => !v4.is_link_local() && !v4.is_broadcast(),
        IpAddr::V6(v6) => (v6.segments()[0] & 0xffc0) != 0xfe80,
    }
}

/// Render a stored/advertised name safely for UI and CLI display.
pub fn sanitize_display_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len().min(MAX_DEVICE_NAME_LEN));
    for c in name.chars() {
        if is_format_char(c) {
            continue;
        }
        let c = if c.is_control() { ' ' } else { c };
        if c.is_whitespace() && out.ends_with(' ') {
            continue;
        }
        if out.len() + c.len_utf8() > MAX_DEVICE_NAME_LEN {
            break;
        }
        out.push(c);
    }
    let trimmed = out.trim();
    if trimmed.is_empty() {
        "Device".into()
    } else {
        trimmed.to_string()
    }
}

/// Seconds since the Unix epoch.
pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Write `data` to `path` atomically (temp file in the same directory + rename).
/// On Unix the file is created with `mode` (e.g. `0o600` for secrets).
pub fn write_atomic(path: &Path, data: &[u8], mode: u32) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| Error::Internal(format!("path has no parent: {}", path.display())))?;
    std::fs::create_dir_all(parent)?;

    let tmp = parent.join(format!(
        ".{}.tmp-{}",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("file"),
        random_device_id()
    ));

    let result = (|| -> Result<()> {
        {
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt as _;
                opts.mode(mode);
            }
            let mut file = opts.open(&tmp)?;
            file.write_all(data)?;
            file.sync_all()?;
        }
        std::fs::rename(&tmp, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// Read a JSON file, returning `None` if it does not exist.
pub fn read_json_if_exists<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|e| Error::Internal(format!("invalid json in {}: {e}", path.display()))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_device_ids_and_names() {
        assert!(validate_device_id("0123456789abcdef0123456789abcdef").is_ok());
        assert!(validate_device_id("peer-1_A").is_ok());
        assert!(validate_device_id("").is_err());
        assert!(validate_device_id("has space").is_err());
        assert!(validate_device_id("slash/../../x").is_err());
        assert!(validate_device_id(&"a".repeat(MAX_DEVICE_ID_LEN + 1)).is_err());

        assert!(validate_device_name("Mango's phone").is_ok());
        assert!(validate_device_name("").is_err());
        assert!(validate_device_name("   ").is_err());
        assert!(validate_device_name("bad\nname").is_err());
        assert!(validate_device_name("bad\u{1b}[31mname").is_err());
        assert!(validate_device_name("spoof\u{202e}name").is_err());
        assert!(validate_device_name(&"a".repeat(MAX_DEVICE_NAME_LEN + 1)).is_err());
    }

    #[test]
    fn rejects_unsafe_auto_dial_addresses() {
        use std::net::{Ipv4Addr, Ipv6Addr};
        assert!(is_auto_dial_addr(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 20))));
        assert!(!is_auto_dial_addr(IpAddr::V4(Ipv4Addr::LOCALHOST)));
        assert!(!is_auto_dial_addr(IpAddr::V4(Ipv4Addr::new(169, 254, 1, 2))));
        assert!(!is_auto_dial_addr(IpAddr::V4(Ipv4Addr::new(224, 0, 0, 1))));
        assert!(!is_auto_dial_addr(IpAddr::V4(Ipv4Addr::new(255, 255, 255, 255))));
        assert!(!is_auto_dial_addr(IpAddr::V4(Ipv4Addr::UNSPECIFIED)));
        assert!(!is_auto_dial_addr(IpAddr::V6(Ipv6Addr::LOCALHOST)));
        assert!(!is_auto_dial_addr("fe80::1".parse().unwrap()));
        assert!(!is_auto_dial_addr("ff02::1".parse().unwrap()));
        assert!(is_auto_dial_addr("fd00::1".parse().unwrap()));
    }

    #[test]
    fn sanitizes_display_names() {
        assert_eq!(sanitize_display_name("Phone"), "Phone");
        assert_eq!(sanitize_display_name("bad\nname\u{202e}"), "bad name");
        assert_eq!(sanitize_display_name(" \n\t "), "Device");
        assert!(sanitize_display_name(&"a".repeat(MAX_DEVICE_NAME_LEN + 50)).len() <= MAX_DEVICE_NAME_LEN);
    }
}

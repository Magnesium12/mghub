//! Validation helpers for remote actions: open URL, lock PIN, device status.

use crate::error::{Error, Result};
use crate::state::DeviceStatus;

pub const MAX_URL_BYTES: usize = 2048;
/// Minimum accepted lock PIN length in digits.
pub const MIN_LOCK_PIN_DIGITS: usize = 4;
/// Maximum accepted lock PIN length in digits.
pub const MAX_LOCK_PIN_DIGITS: usize = 12;
pub const MAX_NETWORK_LABEL_BYTES: usize = 32;

/// Accept only plain web URLs: no credentials, whitespace, control characters
/// or non-HTTP schemes. Platform adapters hand the validated string to the OS.
pub fn validate_url(url: &str) -> Result<()> {
    if url.is_empty() || url.len() > MAX_URL_BYTES {
        return Err(Error::InvalidInput("URL has an invalid length".into()));
    }
    if url.trim() != url {
        return Err(Error::InvalidInput("URL has surrounding whitespace".into()));
    }
    if url
        .chars()
        .any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(Error::InvalidInput("URL contains whitespace or control characters".into()));
    }
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .ok_or_else(|| Error::InvalidInput("only http/https URLs are allowed".into()))?;
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    if authority.is_empty() {
        return Err(Error::InvalidInput("URL has no host".into()));
    }
    if authority.contains('@') {
        return Err(Error::InvalidInput("URLs with credentials are not allowed".into()));
    }
    if authority.contains('\\') {
        return Err(Error::InvalidInput("URL authority contains an invalid character".into()));
    }
    let host = if let Some(bracketed) = authority.strip_prefix('[') {
        let Some(end) = bracketed.find(']') else {
            return Err(Error::InvalidInput("URL has an unterminated IPv6 host".into()));
        };
        let after = &bracketed[end + 1..];
        if !after.is_empty() && !valid_port_suffix(after) {
            return Err(Error::InvalidInput("URL port is invalid".into()));
        }
        &bracketed[..end]
    } else {
        let (host, port) = match authority.rsplit_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (authority, None),
        };
        if host.contains(':') {
            return Err(Error::InvalidInput("URL host is invalid".into()));
        }
        if let Some(port) = port {
            if port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
                return Err(Error::InvalidInput("URL port is invalid".into()));
            }
        }
        host
    };
    if host.is_empty() || host.chars().all(|c| c == '.') {
        return Err(Error::InvalidInput("URL has no host".into()));
    }
    Ok(())
}

fn valid_port_suffix(after_bracket: &str) -> bool {
    after_bracket
        .strip_prefix(':')
        .is_some_and(|port| !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()))
}

/// Validate an optional lock PIN. PINs must be 4-12 ASCII digits.
pub fn validate_lock_pin(pin: &str) -> Result<()> {
    if pin.len() < MIN_LOCK_PIN_DIGITS || pin.len() > MAX_LOCK_PIN_DIGITS {
        return Err(Error::InvalidInput(format!(
            "lock PIN must be {MIN_LOCK_PIN_DIGITS}-{MAX_LOCK_PIN_DIGITS} digits"
        )));
    }
    if !pin.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Error::InvalidInput(
            "lock PIN must contain only digits".into(),
        ));
    }
    Ok(())
}

/// Validate a presence status payload from a peer or local platform adapter.
pub fn validate_status(status: &DeviceStatus) -> Result<()> {
    if let Some(percent) = status.battery_percent {
        if percent > 100 {
            return Err(Error::InvalidInput("battery percent must be 0-100".into()));
        }
    }
    if let Some(network) = &status.network {
        if network.is_empty()
            || network.len() > MAX_NETWORK_LABEL_BYTES
            || network.chars().any(|c| c == '\0' || c.is_control())
        {
            return Err(Error::InvalidInput("invalid network label".into()));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_validation_rejects_non_http_and_whitespace() {
        assert!(validate_url("https://example.com/path?q=1").is_ok());
        assert!(validate_url("http://192.168.1.2:8080").is_ok());
        assert!(validate_url("ftp://example.com").is_err());
        assert!(validate_url("https://example.com/a b").is_err());
        assert!(validate_url("https:///nohost").is_err());
        assert!(validate_url("https://user:pass@example.com").is_err());
        assert!(validate_url("https://user@example.com").is_err());
        assert!(validate_url("https://?query=1").is_err());
        assert!(validate_url("https://#fragment").is_err());
        assert!(validate_url("https://:443").is_err());
        assert!(validate_url("https://example.com:abc").is_err());
        assert!(validate_url("https://[::1").is_err());
        assert!(validate_url("https://example.com:8080/a").is_ok());
    }

    #[test]
    fn accepts_ipv6_authority_and_paths() {
        assert!(validate_url("https://[::1]:8080/path").is_ok());
        assert!(validate_url("https://example.com").is_ok());
        assert!(validate_url("https://example.com?x=1").is_ok());
    }

    #[test]
    fn validates_lock_pin_and_status_bounds() {
        assert!(validate_lock_pin("1234").is_ok());
        assert!(validate_lock_pin("123456789012").is_ok());
        assert!(validate_lock_pin("123").is_err());
        assert!(validate_lock_pin("1234567890123").is_err());
        assert!(validate_lock_pin("12a4").is_err());
        assert!(validate_lock_pin("-1234").is_err());
        assert!(validate_lock_pin(" 1234").is_err());
        assert!(validate_lock_pin("").is_err());
        assert!(validate_lock_pin("   ").is_err());
        let ok = DeviceStatus {
            battery_percent: Some(80),
            charging: true,
            network: Some("wifi".into()),
        };
        assert!(validate_status(&ok).is_ok());
        let bad = DeviceStatus {
            battery_percent: Some(101),
            charging: false,
            network: None,
        };
        assert!(validate_status(&bad).is_err());
    }
}

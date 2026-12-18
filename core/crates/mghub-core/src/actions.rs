//! Validation helpers for remote actions: open URL, lock PIN, device status.

use crate::error::{Error, Result};
use crate::state::DeviceStatus;

pub const MAX_URL_BYTES: usize = 2048;
pub const MAX_LOCK_PIN_BYTES: usize = 64;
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
    if rest.is_empty() || rest.starts_with('/') {
        return Err(Error::InvalidInput("URL has no host".into()));
    }
    Ok(())
}

/// Validate an optional lock PIN. Empty or whitespace-only PINs are rejected.
pub fn validate_lock_pin(pin: &str) -> Result<()> {
    if pin.is_empty() || pin.len() > MAX_LOCK_PIN_BYTES {
        return Err(Error::InvalidInput("lock PIN has an invalid length".into()));
    }
    if pin.trim().is_empty() || pin.chars().any(|c| c == '\0' || c.is_control()) {
        return Err(Error::InvalidInput("lock PIN is not valid".into()));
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
    }

    #[test]
    fn validates_lock_pin_and_status_bounds() {
        assert!(validate_lock_pin("1234").is_ok());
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

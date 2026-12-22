//! Pairing payloads (QR / paste string) and the short authentication string (SAS).
//!
//! The payload is a `mghub://pair?...` URI carrying the host's device id,
//! pinned public key, pairing nonce and listening address. The SAS is a 6-digit
//! code derived from the nonce and both public keys; users compare it on both
//! screens to rule out a man-in-the-middle.

use percent_encoding::{percent_decode_str, utf8_percent_encode, NON_ALPHANUMERIC};
use sha2::{Digest as _, Sha256};

use crate::config::pairing as cfg;
use crate::error::{Error, Result};
use crate::util::{b64_decode, b64_encode, validate_device_id, validate_device_name};

const URI_PREFIX: &str = "mghub://pair?";
const SAS_DOMAIN: &[u8] = b"mghub-sas-v1";

/// Everything a joining device needs to reach and verify a pairing host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PairingPayload {
    pub device_id: String,
    /// Host's public-key pin (base64url SHA-256 of the public key).
    pub pin: String,
    /// One-time pairing nonce (base64url 32 bytes).
    pub nonce: String,
    pub host: Option<String>,
    pub port: u16,
    pub name: String,
}

impl PairingPayload {
    /// Serialize into the URI that is rendered as a QR code and can be pasted.
    pub fn to_uri(&self) -> String {
        let mut out = String::from(URI_PREFIX);
        out.push_str("v=1");
        out.push_str(&format!("&id={}", encode(&self.device_id)));
        out.push_str(&format!("&pk={}", encode(&self.pin)));
        out.push_str(&format!("&n={}", encode(&self.nonce)));
        if let Some(host) = &self.host {
            out.push_str(&format!("&host={}", encode(host)));
        }
        out.push_str(&format!("&port={}", self.port));
        out.push_str(&format!("&name={}", encode(&self.name)));
        out
    }

    /// Parse and validate a pairing URI.
    pub fn parse(uri: &str) -> Result<Self> {
        let trimmed = uri.trim();
        if trimmed.len() > cfg::MAX_URI_LEN {
            return Err(Error::Pairing("pairing code is too long".into()));
        }
        let query = trimmed
            .strip_prefix(URI_PREFIX)
            .ok_or_else(|| Error::Pairing("not an mghub pairing code".into()))?;

        let mut version = None;
        let mut device_id = None;
        let mut pin = None;
        let mut nonce = None;
        let mut host = None;
        let mut port = None;
        let mut name = None;

        for pair in query.split('&') {
            let Some((key, value)) = pair.split_once('=') else {
                continue;
            };
            let value = decode(value)?;
            match key {
                "v" => version = Some(value),
                "id" => device_id = Some(value),
                "pk" => pin = Some(value),
                "n" => nonce = Some(value),
                "host" => host = Some(value),
                "port" => {
                    port = Some(
                        value
                            .parse::<u16>()
                            .map_err(|_| Error::Pairing("invalid port".into()))?,
                    )
                }
                "name" => name = Some(value),
                _ => {}
            }
        }

        if version.as_deref() != Some("1") {
            return Err(Error::Pairing("unsupported pairing payload version".into()));
        }
        let device_id = device_id.ok_or_else(|| Error::Pairing("missing device id".into()))?;
        let pin = pin.ok_or_else(|| Error::Pairing("missing public key".into()))?;
        let nonce = nonce.ok_or_else(|| Error::Pairing("missing nonce".into()))?;

        if b64_decode(&pin)?.len() != 32 {
            return Err(Error::Pairing("public key has the wrong length".into()));
        }
        validate_nonce(&nonce).map_err(|_| Error::Pairing("nonce has the wrong length".into()))?;
        validate_device_id(&device_id).map_err(|_| Error::Pairing("invalid device id".into()))?;
        let name = name.unwrap_or_else(|| "Device".into());
        validate_device_name(&name).map_err(|_| Error::Pairing("invalid device name".into()))?;
        let host = host.filter(|h| !h.is_empty());
        if let Some(host) = &host {
            validate_host(host)
                .map_err(|_| Error::Pairing("invalid host in pairing code".into()))?;
        }

        Ok(Self {
            device_id,
            pin,
            nonce,
            host,
            port: port.ok_or_else(|| Error::Pairing("missing port".into()))?,
            name,
        })
    }
}

/// Validate a peer-supplied host before DNS resolution or dialing.
pub fn validate_host(host: &str) -> Result<()> {
    let host = host
        .trim()
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host.trim());
    if host.is_empty()
        || host.len() > cfg::MAX_HOST_LEN
        || !host.chars().all(|c| {
            c.is_ascii_alphanumeric()
                || matches!(c, '.' | '-' | '_' | ':' | '%')
        })
    {
        return Err(Error::InvalidInput("invalid host".into()));
    }
    Ok(())
}

/// Validate a pairing nonce (base64url encoding of exactly 32 bytes).
pub fn validate_nonce(nonce: &str) -> Result<()> {
    if b64_decode(nonce)?.len() != 32 {
        return Err(Error::Pairing("nonce has the wrong length".into()));
    }
    Ok(())
}

/// Derive the 6-digit short authentication string shown on both devices.
///
/// Both sides contribute their public-key pin (unordered, so the result is
/// symmetric) and the host's one-time pairing nonce.
pub fn derive_sas(nonce_b64: &str, pin_a: &str, pin_b: &str) -> Result<String> {
    let nonce = b64_decode(nonce_b64)?;
    let (lo, hi) = if pin_a <= pin_b {
        (pin_a, pin_b)
    } else {
        (pin_b, pin_a)
    };
    let mut hasher = Sha256::new();
    hasher.update(SAS_DOMAIN);
    hasher.update(&nonce);
    hasher.update(lo.as_bytes());
    hasher.update(b"|");
    hasher.update(hi.as_bytes());
    let digest = hasher.finalize();
    let value = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]) % 1_000_000;
    Ok(format!("{value:06}"))
}

/// Convenience for tests and the host when minting a session nonce.
pub fn new_nonce() -> String {
    b64_encode(&crate::util::random_bytes(32))
}

fn encode(value: &str) -> String {
    utf8_percent_encode(value, NON_ALPHANUMERIC).to_string()
}

fn decode(value: &str) -> Result<String> {
    percent_decode_str(value)
        .decode_utf8()
        .map(|s| s.into_owned())
        .map_err(|_| Error::Pairing("malformed percent-encoding".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payload_roundtrip() {
        let payload = PairingPayload {
            device_id: "a".repeat(32),
            pin: b64_encode(&[7u8; 32]),
            nonce: new_nonce(),
            host: Some("192.168.1.20".into()),
            port: 41234,
            name: "Mango's phone".into(),
        };
        assert_eq!(PairingPayload::parse(&payload.to_uri()).unwrap(), payload);
    }

    #[test]
    fn sas_is_symmetric_and_stable() {
        let nonce = new_nonce();
        let a = derive_sas(&nonce, "pin-a", "pin-b").unwrap();
        let b = derive_sas(&nonce, "pin-b", "pin-a").unwrap();
        assert_eq!(a, b);
        assert_eq!(a.len(), 6);
    }

    #[test]
    fn rejects_garbage() {
        assert!(PairingPayload::parse("https://example.com").is_err());
        assert!(PairingPayload::parse("mghub://pair?v=9&id=x&pk=y&n=z&port=1").is_err());
    }

    #[test]
    fn rejects_invalid_payload_fields() {
        let base = PairingPayload {
            device_id: "a".repeat(32),
            pin: b64_encode(&[7u8; 32]),
            nonce: new_nonce(),
            host: Some("192.168.1.20".into()),
            port: 41234,
            name: "Phone".into(),
        };
        let mut bad_name = base.clone();
        bad_name.name = "bad\nname".into();
        assert!(PairingPayload::parse(&bad_name.to_uri()).is_err());

        let mut bad_id = base.clone();
        bad_id.device_id = "id/../../x".into();
        assert!(PairingPayload::parse(&bad_id.to_uri()).is_err());

        let mut bad_host = base.clone();
        bad_host.host = Some("evil host/path".into());
        assert!(PairingPayload::parse(&bad_host.to_uri()).is_err());

        let mut long_host = base.clone();
        long_host.host = Some("a".repeat(cfg::MAX_HOST_LEN + 1));
        assert!(PairingPayload::parse(&long_host.to_uri()).is_err());

        let long_uri = format!("mghub://pair?pad={}", "a".repeat(cfg::MAX_URI_LEN));
        assert!(PairingPayload::parse(&long_uri).is_err());

        let mut bad_nonce = base;
        bad_nonce.nonce = b64_encode(&[1u8; 8]);
        assert!(PairingPayload::parse(&bad_nonce.to_uri()).is_err());
    }
}

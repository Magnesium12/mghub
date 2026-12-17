//! Device identity: P-256 keypair, self-signed certificate, pinned public key.
//!
//! Every device owns one long-lived ECDSA P-256 key. Its SHA-256 fingerprint
//! (the *pin*) is the device's cryptographic identity throughout mghub: it is
//! shown in pairing QR codes, stored in the trust store, and compared against
//! the peer certificate's public key after every TLS handshake.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use base64::engine::general_purpose::STANDARD as BASE64_STD;
use base64::Engine as _;
use rcgen::{CertificateParams, DnType, KeyPair};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::{ClientConfig, ServerConfig};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use x509_parser::parse_x509_certificate;

use crate::error::{Error, Result};
use crate::transport::{AcceptAnyClientCert, AcceptAnyServerCert};
use crate::util::{b64_encode, random_device_id, read_json_if_exists, write_atomic};

/// Signature algorithm used for device identity keys.
const KEY_ALG: &rcgen::SignatureAlgorithm = &rcgen::PKCS_ECDSA_P256_SHA256;

const IDENTITY_FILE: &str = "identity.json";

/// On-disk form of the device identity. The private key is PKCS#8 DER, base64.
#[derive(Serialize, Deserialize)]
struct IdentityFile {
    version: u32,
    device_id: String,
    name: String,
    private_key: String,
}

/// A device's cryptographic identity plus its self-signed certificate.
#[derive(Clone)]
pub struct DeviceIdentity {
    pub device_id: String,
    pub name: String,
    /// Base64url SHA-256 of the raw public key — the pinned identity.
    pub pin: String,
    cert_der: Vec<u8>,
    key_der: Vec<u8>,
}

impl DeviceIdentity {
    /// Create a fresh identity.
    pub fn generate(name: &str) -> Result<Self> {
        let key_pair = KeyPair::generate_for(KEY_ALG)
            .map_err(|e| Error::Internal(format!("key generation failed: {e}")))?;
        Self::build(random_device_id(), name.to_string(), key_pair)
    }

    /// Load the identity from `data_dir/identity.json`, creating it on first run.
    pub fn load_or_create(data_dir: &Path, default_name: &str) -> Result<Self> {
        let path = data_dir.join(IDENTITY_FILE);
        if let Some(saved) = read_json_if_exists::<IdentityFile>(&path)? {
            let key_der = BASE64_STD
                .decode(&saved.private_key)
                .map_err(|e| Error::Internal(format!("bad stored key: {e}")))?;
            return Self::from_key(saved.device_id, saved.name, &key_der);
        }

        let identity = Self::generate(default_name)?;
        identity.save(data_dir)?;
        Ok(identity)
    }

    fn from_key(device_id: String, name: String, key_der: &[u8]) -> Result<Self> {
        let pkcs8 = PrivatePkcs8KeyDer::from(key_der);
        let key_pair = KeyPair::from_pkcs8_der_and_sign_algo(&pkcs8, KEY_ALG)
            .map_err(|e| Error::Internal(format!("could not load stored key: {e}")))?;
        Self::build(device_id, name, key_pair)
    }

    fn build(device_id: String, name: String, key_pair: KeyPair) -> Result<Self> {
        let mut params = CertificateParams::new(Vec::<String>::new())
            .map_err(|e| Error::Internal(format!("certificate params: {e}")))?;
        params.distinguished_name.push(DnType::CommonName, &device_id);
        let cert = params
            .self_signed(&key_pair)
            .map_err(|e| Error::Internal(format!("self-sign failed: {e}")))?;

        let cert_der = cert.der().to_vec();
        let pin = pin_from_cert_der(&cert_der)?;
        Ok(Self {
            device_id,
            name,
            pin,
            cert_der,
            key_der: key_pair.serialize_der(),
        })
    }

    fn save(&self, data_dir: &Path) -> Result<()> {
        let record = IdentityFile {
            version: 1,
            device_id: self.device_id.clone(),
            name: self.name.clone(),
            private_key: BASE64_STD.encode(&self.key_der),
        };
        let json = serde_json::to_vec_pretty(&record)
            .map_err(|e| Error::Internal(format!("serialize identity: {e}")))?;
        // The private key never leaves the device and is readable only by the owner.
        write_atomic(&data_dir.join(IDENTITY_FILE), &json, 0o600)
    }

    fn cert_chain(&self) -> Vec<CertificateDer<'static>> {
        vec![CertificateDer::from(self.cert_der.clone())]
    }

    fn private_key(&self) -> PrivateKeyDer<'static> {
        PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(self.key_der.clone()))
    }

    /// rustls server configuration presenting this identity and requesting a
    /// client certificate. Trust is decided by the application after the
    /// handshake (the certificate is only trusted if its pin is known).
    pub fn server_config(&self) -> Result<ServerConfig> {
        let config = ServerConfig::builder_with_provider(crypto_provider())
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .with_client_cert_verifier(Arc::new(AcceptAnyClientCert))
            .with_single_cert(self.cert_chain(), self.private_key())?;
        Ok(config)
    }

    /// rustls client configuration presenting this identity as client certificate.
    pub fn client_config(&self) -> Result<ClientConfig> {
        let config = ClientConfig::builder_with_provider(crypto_provider())
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AcceptAnyServerCert))
            .with_client_auth_cert(self.cert_chain(), self.private_key())?;
        Ok(config)
    }
}

/// The `ring` crypto provider, chosen explicitly: it cross-compiles to Android
/// and iOS without cmake, unlike the aws-lc-rs default.
#[allow(deprecated)]
pub(crate) fn crypto_provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// Compute the pin of a DER-encoded X.509 certificate: base64url of
/// SHA-256 over the raw subject public key bytes.
pub fn pin_from_cert_der(cert_der: &[u8]) -> Result<String> {
    let (_, cert) = parse_x509_certificate(cert_der)
        .map_err(|e| Error::Certificate(format!("cannot parse certificate: {e}")))?;
    let public_key = cert.tbs_certificate.subject_pki.subject_public_key.data;
    Ok(pin_from_public_key(&public_key))
}

/// Pin of raw public key bytes (the same value as [`pin_from_cert_der`]).
pub fn pin_from_public_key(public_key: &[u8]) -> String {
    let digest = Sha256::digest(public_key);
    b64_encode(&digest)
}

/// Location of the identity file inside the data directory.
pub fn identity_path(data_dir: &Path) -> PathBuf {
    data_dir.join(IDENTITY_FILE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_identity_is_stable_after_reload() {
        let dir = std::env::temp_dir().join(format!("mghub-identity-{}", random_device_id()));
        let first = DeviceIdentity::load_or_create(&dir, "Test").unwrap();
        let second = DeviceIdentity::load_or_create(&dir, "Ignored").unwrap();
        assert_eq!(first.device_id, second.device_id);
        assert_eq!(first.pin, second.pin);
        assert_eq!(first.name, "Test");
        // Pin must be derivable from the certificate and match the key.
        assert_eq!(pin_from_cert_der(&first.cert_der).unwrap(), first.pin);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn distinct_identities_have_distinct_pins() {
        let a = DeviceIdentity::generate("a").unwrap();
        let b = DeviceIdentity::generate("b").unwrap();
        assert_ne!(a.pin, b.pin);
        assert_ne!(a.device_id, b.device_id);
    }
}

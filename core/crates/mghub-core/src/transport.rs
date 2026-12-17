//! TLS transport.
//!
//! Connections use TLS 1.3 with mutual authentication. Because mghub is
//! peer-to-peer with self-signed identities, the certificate verifiers here
//! only check that the peer *possesses* the key in its certificate (rustls
//! still verifies the handshake signature). Whether that key is trusted is an
//! application decision: callers inspect [`SecureConnection::peer_pin`] and
//! compare it against the trust store or pairing payload.

use std::net::SocketAddr;
use std::pin::Pin;
use std::task::{Context, Poll};

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::verify_tls12_signature;
use rustls::crypto::verify_tls13_signature;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{ClientConfig, DigitallySignedStruct, DistinguishedName, SignatureScheme};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio_rustls::{TlsAcceptor, TlsConnector};

use crate::error::{Error, Result};
use crate::identity::pin_from_cert_der;

/// SNI sent by clients. Ignored by our verifier; only there to satisfy TLS.
const SNI_PLACEHOLDER: &str = "mghub.invalid";

fn signature_algorithms() -> rustls::crypto::WebPkiSupportedAlgorithms {
    crate::identity::crypto_provider().signature_verification_algorithms
}

/// Accepts any server certificate at the TLS layer; the engine pins the key.
#[derive(Debug)]
pub struct AcceptAnyServerCert;

impl ServerCertVerifier for AcceptAnyServerCert {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(message, cert, dss, &signature_algorithms())
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(message, cert, dss, &signature_algorithms())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        signature_algorithms().supported_schemes()
    }
}

/// Requests and accepts any client certificate at the TLS layer; the engine pins
/// the key and only a trusted or actively-pairing peer gets past application
/// checks.
#[derive(Debug)]
pub struct AcceptAnyClientCert;

impl ClientCertVerifier for AcceptAnyClientCert {
    fn offer_client_auth(&self) -> bool {
        true
    }

    fn client_auth_mandatory(&self) -> bool {
        true
    }

    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> std::result::Result<ClientCertVerified, rustls::Error> {
        Ok(ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(message, cert, dss, &signature_algorithms())
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(message, cert, dss, &signature_algorithms())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        signature_algorithms().supported_schemes()
    }
}

/// Either direction of an established TLS stream.
enum Stream {
    Server(tokio_rustls::server::TlsStream<TcpStream>),
    Client(tokio_rustls::client::TlsStream<TcpStream>),
}

impl AsyncRead for Stream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Stream::Server(s) => Pin::new(s).poll_read(cx, buf),
            Stream::Client(s) => Pin::new(s).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for Stream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        match self.get_mut() {
            Stream::Server(s) => Pin::new(s).poll_write(cx, buf),
            Stream::Client(s) => Pin::new(s).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Stream::Server(s) => Pin::new(s).poll_flush(cx),
            Stream::Client(s) => Pin::new(s).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Stream::Server(s) => Pin::new(s).poll_shutdown(cx),
            Stream::Client(s) => Pin::new(s).poll_shutdown(cx),
        }
    }
}

/// An encrypted, mutually authenticated connection to a peer.
pub struct SecureConnection {
    stream: Stream,
    /// Public-key pin of the peer's certificate (not yet checked for trust).
    pub peer_pin: String,
    pub remote_addr: SocketAddr,
}

impl SecureConnection {
    fn new(stream: Stream, certs: Option<&[CertificateDer<'static>]>, remote_addr: SocketAddr) -> Result<Self> {
        let cert = certs
            .and_then(|c| c.first())
            .ok_or_else(|| Error::Certificate("peer presented no certificate".into()))?;
        let peer_pin = pin_from_cert_der(cert)?;
        Ok(Self {
            stream,
            peer_pin,
            remote_addr,
        })
    }
}

impl AsyncRead for SecureConnection {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.stream).poll_read(cx, buf)
    }
}

impl AsyncWrite for SecureConnection {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}

/// Complete a server-side TLS handshake on an accepted TCP connection.
pub async fn accept(acceptor: &TlsAcceptor, tcp: TcpStream) -> Result<SecureConnection> {
    let _ = tcp.set_nodelay(true);
    let remote_addr = tcp.peer_addr()?;
    let tls = acceptor.accept(tcp).await?;
    let certs = tls.get_ref().1.peer_certificates().map(|c| c.to_vec());
    let stream = Stream::Server(tls);
    SecureConnection::new(stream, certs.as_deref(), remote_addr)
}

/// Dial a peer and complete the client-side TLS handshake.
pub async fn connect(config: &ClientConfig, addr: SocketAddr) -> Result<SecureConnection> {
    let tcp = TcpStream::connect(addr).await?;
    let _ = tcp.set_nodelay(true);
    let remote_addr = tcp.peer_addr()?;
    let connector = TlsConnector::from(std::sync::Arc::new(config.clone()));
    let server_name = ServerName::try_from(SNI_PLACEHOLDER)
        .map_err(|e| Error::Internal(format!("bad placeholder server name: {e}")))?;
    let tls = connector.connect(server_name, tcp).await?;
    let certs = tls.get_ref().1.peer_certificates().map(|c| c.to_vec());
    let stream = Stream::Client(tls);
    SecureConnection::new(stream, certs.as_deref(), remote_addr)
}

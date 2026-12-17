//! Error type shared by all of `mghub-core`.

/// Everything that can go wrong inside the core.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("tls error: {0}")]
    Tls(#[from] rustls::Error),

    #[error("invalid certificate: {0}")]
    Certificate(String),

    #[error("protocol error: {0}")]
    Protocol(String),

    #[error("invalid pairing payload: {0}")]
    Pairing(String),

    #[error("connection closed")]
    Closed,

    #[error("operation timed out")]
    Timeout,

    #[error("invalid input: {0}")]
    InvalidInput(String),

    #[error("{0}")]
    Internal(String),
}

pub type Result<T> = std::result::Result<T, Error>;

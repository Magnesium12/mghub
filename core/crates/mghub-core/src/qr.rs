//! QR code generation, shared by all UIs (they only need to paint the matrix).

use crate::error::{Error, Result};

/// A QR code as a square matrix of dark/light modules, row-major.
pub struct QrMatrix {
    pub size: usize,
    pub modules: Vec<bool>,
}

impl QrMatrix {
    /// `true` if the module at column `x`, row `y` is dark.
    pub fn is_dark(&self, x: usize, y: usize) -> bool {
        self.modules.get(y * self.size + x).copied().unwrap_or(false)
    }
}

/// Encode `text` as a QR code using medium error correction.
pub fn encode(text: &str) -> Result<QrMatrix> {
    let code = qrcode::QrCode::with_error_correction_level(text.as_bytes(), qrcode::EcLevel::M)
        .map_err(|e| Error::Internal(format!("qr encode failed: {e}")))?;
    let size = code.width();
    let modules = code
        .to_colors()
        .into_iter()
        .map(|c| c == qrcode::Color::Dark)
        .collect();
    Ok(QrMatrix { size, modules })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_a_pairing_uri() {
        let qr = encode("mghub://pair?v=1&id=abc").unwrap();
        assert!(qr.size >= 21);
        assert_eq!(qr.modules.len(), qr.size * qr.size);
        assert!(qr.modules.iter().any(|&m| m));
    }
}

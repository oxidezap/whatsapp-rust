use std::fmt;
use thiserror::Error;
use wacore_libsignal::crypto::CryptoProviderError;

/// Errors that can occur during Noise protocol operations.
#[derive(Error)]
pub enum NoiseError {
    #[error("invalid pattern length: expected {expected}, got {got}")]
    InvalidPatternLength { expected: usize, got: usize },

    #[error("AES-GCM encryption failed")]
    Encrypt(#[source] CryptoProviderError),

    #[error("AES-GCM decryption failed")]
    Decrypt(#[source] CryptoProviderError),

    #[error("ciphertext too short to contain authentication tag")]
    CiphertextTooShort,

    #[error("HKDF expansion failed")]
    HkdfExpandFailed,

    #[error("invalid key length for {name}: expected {expected}, got {got}")]
    InvalidKeyLength {
        name: &'static str,
        expected: usize,
        got: usize,
    },

    #[error("counter exhausted: nonce would be reused after 2^32 messages")]
    CounterExhausted,

    #[error("frame is too large (max: {max}, got: {got})")]
    FrameTooLarge { max: usize, got: usize },
}

pub type Result<T> = std::result::Result<T, NoiseError>;

// Manual Debug, never inlined. The derived impl was cloned into every
// crate that formats this error, triplicating its body in the demo binary.
// One outlined copy serves all callers; the shapes below match the derived
// output exactly and are pinned by the test at the bottom of this file.
impl fmt::Debug for NoiseError {
    #[inline(never)]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPatternLength { expected, got } => f
                .debug_struct("InvalidPatternLength")
                .field("expected", expected)
                .field("got", got)
                .finish(),
            Self::Encrypt(error) => f.debug_tuple("Encrypt").field(error).finish(),
            Self::Decrypt(error) => f.debug_tuple("Decrypt").field(error).finish(),
            Self::CiphertextTooShort => f.write_str("CiphertextTooShort"),
            Self::HkdfExpandFailed => f.write_str("HkdfExpandFailed"),
            Self::InvalidKeyLength {
                name,
                expected,
                got,
            } => f
                .debug_struct("InvalidKeyLength")
                .field("name", name)
                .field("expected", expected)
                .field("got", got)
                .finish(),
            Self::CounterExhausted => f.write_str("CounterExhausted"),
            Self::FrameTooLarge { max, got } => f
                .debug_struct("FrameTooLarge")
                .field("max", max)
                .field("got", got)
                .finish(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_output_matches_the_derived_shape() {
        assert_eq!(
            format!(
                "{:?}",
                NoiseError::InvalidPatternLength {
                    expected: 32,
                    got: 16
                }
            ),
            "InvalidPatternLength { expected: 32, got: 16 }"
        );
        assert_eq!(
            format!(
                "{:?}",
                NoiseError::Encrypt(CryptoProviderError::BackendFailed)
            ),
            "Encrypt(BackendFailed)"
        );
        assert_eq!(
            format!("{:?}", NoiseError::Decrypt(CryptoProviderError::AuthFailed)),
            "Decrypt(AuthFailed)"
        );
        assert_eq!(
            format!(
                "{:#?}",
                NoiseError::Encrypt(CryptoProviderError::BackendFailed)
            ),
            "Encrypt(\n    BackendFailed,\n)"
        );
        assert_eq!(
            format!(
                "{:#?}",
                NoiseError::Decrypt(CryptoProviderError::AuthFailed)
            ),
            "Decrypt(\n    AuthFailed,\n)"
        );
        assert_eq!(
            format!("{:?}", NoiseError::CiphertextTooShort),
            "CiphertextTooShort"
        );
        assert_eq!(
            format!("{:?}", NoiseError::HkdfExpandFailed),
            "HkdfExpandFailed"
        );
        assert_eq!(
            format!(
                "{:?}",
                NoiseError::InvalidKeyLength {
                    name: "key",
                    expected: 32,
                    got: 16
                }
            ),
            "InvalidKeyLength { name: \"key\", expected: 32, got: 16 }"
        );
        assert_eq!(
            format!("{:?}", NoiseError::CounterExhausted),
            "CounterExhausted"
        );
        assert_eq!(
            format!(
                "{:?}",
                NoiseError::FrameTooLarge {
                    max: 1048576,
                    got: 2097152
                }
            ),
            "FrameTooLarge { max: 1048576, got: 2097152 }"
        );
    }
}

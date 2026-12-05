// SPDX-License-Identifier: MIT
//! ML-KEM-1024 (FIPS 203) for PQXDH, through libcrux, the implementation
//! Signal's libsignal uses. WhatsApp calls it CRYSTALS-KYBER-1024 and sends
//! raw 1568-byte encapsulation keys and ciphertexts, without libsignal's
//! one-byte key type prefix (`WASignalPQTypes`).
//!
//! A decapsulation key is kept as its 64-byte FIPS 203 seed `d || z` and
//! expanded when needed. The expansion is deterministic, so the seed alone
//! reproduces the uploaded public key and every shared secret.
use crate::engine::{Error, RandomSource, Result};
use libcrux_ml_kem::mlkem1024;
use zeroize::{Zeroize, Zeroizing};

pub const PUBLIC_KEY_SIZE: usize = 1568;
pub const CIPHERTEXT_SIZE: usize = 1568;
pub const SEED_SIZE: usize = 64;
pub const SHARED_SECRET_SIZE: usize = 32;

struct ExpandedPrivateKey(mlkem1024::MlKem1024PrivateKey);

impl Drop for ExpandedPrivateKey {
    fn drop(&mut self) {
        let len = mlkem1024::MlKem1024PrivateKey::len();
        self.0[0..len].zeroize();
    }
}

fn expand(seed: &[u8; SEED_SIZE]) -> (ExpandedPrivateKey, mlkem1024::MlKem1024PublicKey) {
    let (private, public) = mlkem1024::generate_key_pair(*seed).into_parts();
    (ExpandedPrivateKey(private), public)
}

/// Draw a fresh decapsulation-key seed.
pub fn generate_seed(random: &mut dyn RandomSource) -> Result<Zeroizing<[u8; SEED_SIZE]>> {
    let mut seed = Zeroizing::new([0; SEED_SIZE]);
    random.fill(seed.as_mut())?;
    Ok(seed)
}

/// The encapsulation key a seed expands to.
pub fn public_key(seed: &[u8; SEED_SIZE]) -> Box<[u8; PUBLIC_KEY_SIZE]> {
    let (_private, public) = expand(seed);
    Box::new(*public.as_slice())
}

/// Encapsulate to a peer's raw encapsulation key. Returns the ciphertext and
/// the shared secret. The key is checked with the FIPS 203 modulus test first.
pub fn encapsulate(
    public: &[u8],
    random: &mut dyn RandomSource,
) -> Result<(Vec<u8>, Zeroizing<[u8; SHARED_SECRET_SIZE]>)> {
    let public: &[u8; PUBLIC_KEY_SIZE] = public
        .try_into()
        .map_err(|_| Error::Encoding("kyber public key length"))?;
    let public = mlkem1024::MlKem1024PublicKey::from(public);
    if !mlkem1024::validate_public_key(&public) {
        return Err(Error::Encoding("invalid kyber public key"));
    }
    let mut randomness = Zeroizing::new([0; SHARED_SECRET_SIZE]);
    random.fill(randomness.as_mut())?;
    let (ciphertext, shared) = mlkem1024::encapsulate(&public, *randomness);
    Ok((ciphertext.as_slice().to_vec(), Zeroizing::new(shared)))
}

/// Decapsulate a ciphertext with the key the seed expands to. ML-KEM rejects
/// implicitly: a forged ciphertext yields an unrelated secret, which then
/// fails the message MAC.
pub fn decapsulate(
    seed: &[u8; SEED_SIZE],
    ciphertext: &[u8],
) -> Result<Zeroizing<[u8; SHARED_SECRET_SIZE]>> {
    let ciphertext: &[u8; CIPHERTEXT_SIZE] = ciphertext
        .try_into()
        .map_err(|_| Error::Encoding("kyber ciphertext length"))?;
    let (private, _) = expand(seed);
    let shared = mlkem1024::decapsulate(
        &private.0,
        &mlkem1024::MlKem1024Ciphertext::from(ciphertext),
    );
    Ok(Zeroizing::new(shared))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Counter(u8);
    impl RandomSource for Counter {
        fn fill(&mut self, out: &mut [u8]) -> Result<()> {
            for byte in out {
                *byte = self.0;
                self.0 = self.0.wrapping_add(1);
            }
            Ok(())
        }
    }

    #[test]
    fn encapsulation_round_trips_through_the_seed() {
        let seed = generate_seed(&mut Counter(1)).unwrap();
        let public = public_key(&seed);
        let (ciphertext, sent) = encapsulate(public.as_slice(), &mut Counter(9)).unwrap();
        assert_eq!(ciphertext.len(), CIPHERTEXT_SIZE);
        assert_eq!(*decapsulate(&seed, &ciphertext).unwrap(), *sent);
    }

    #[test]
    fn malformed_inputs_are_rejected_before_use() {
        let seed = generate_seed(&mut Counter(1)).unwrap();
        assert!(encapsulate(&[0; PUBLIC_KEY_SIZE - 1], &mut Counter(0)).is_err());
        // Coefficients at or above q fail the FIPS 203 modulus check.
        assert!(encapsulate(&[0xff; PUBLIC_KEY_SIZE], &mut Counter(0)).is_err());
        assert!(decapsulate(&seed, &[0; CIPHERTEXT_SIZE + 1]).is_err());
    }
}

// SPDX-License-Identifier: MIT
//! ML-KEM-1024 (FIPS 203) for PQXDH. On x86-64, use libcrux with AVX2 and
//! RustCrypto otherwise. Other targets keep libcrux's native dispatch.
//! WhatsApp calls it CRYSTALS-KYBER-1024 and sends
//! raw 1568-byte encapsulation keys and ciphertexts, without libsignal's
//! one-byte key type prefix (`WASignalPQTypes`).
//!
//! A decapsulation key is kept as its 64-byte FIPS 203 seed `d || z` and
//! expanded when needed. The expansion is deterministic, so the seed alone
//! reproduces the uploaded public key and every shared secret.
use crate::engine::{Error, RandomSource, Result};
#[cfg(not(libcrux_avx2))]
use libcrux_ml_kem::mlkem1024 as native;
#[cfg(libcrux_avx2)]
use libcrux_ml_kem::mlkem1024::avx2 as native;
use libcrux_ml_kem::mlkem1024::{MlKem1024Ciphertext, MlKem1024PrivateKey, MlKem1024PublicKey};
use zeroize::{Zeroize, Zeroizing};

#[cfg(target_arch = "x86_64")]
mod portable;

pub const PUBLIC_KEY_SIZE: usize = 1568;
pub const CIPHERTEXT_SIZE: usize = 1568;
pub const SEED_SIZE: usize = 64;
pub const SHARED_SECRET_SIZE: usize = 32;

struct ExpandedPrivateKey(MlKem1024PrivateKey);

impl Drop for ExpandedPrivateKey {
    fn drop(&mut self) {
        let len = MlKem1024PrivateKey::len();
        self.0[0..len].zeroize();
    }
}

fn expand(seed: &[u8; SEED_SIZE]) -> (ExpandedPrivateKey, MlKem1024PublicKey) {
    let (private, public) = native::generate_key_pair(*seed).into_parts();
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
    #[cfg(target_arch = "x86_64")]
    if portable::required() {
        return portable::public_key(seed);
    }
    let (_private, public) = expand(seed);
    Box::new(*public.as_slice())
}

/// Encapsulate to a peer's raw encapsulation key. Returns the ciphertext and
/// the shared secret. The key is checked with the FIPS 203 modulus test first.
///
/// On ESP-IDF `initialize_initiator` calls this only when a Kyber prekey is
/// present, but inlining would still grow that frame with the ML-KEM locals
/// on the classic path. Keeping the call outlined there confines those
/// locals to a frame that is allocated only when encapsulating.
#[cfg_attr(target_os = "espidf", inline(never))]
pub fn encapsulate(
    public: &[u8],
    random: &mut dyn RandomSource,
) -> Result<(Vec<u8>, Zeroizing<[u8; SHARED_SECRET_SIZE]>)> {
    let public: &[u8; PUBLIC_KEY_SIZE] = public
        .try_into()
        .map_err(|_| Error::Encoding("kyber public key length"))?;
    #[cfg(target_arch = "x86_64")]
    if portable::required() {
        return portable::encapsulate(public, random);
    }
    let public = MlKem1024PublicKey::from(public);
    if !native::validate_public_key(&public) {
        return Err(Error::Encoding("invalid kyber public key"));
    }
    let randomness = encapsulation_randomness(random)?;
    let (ciphertext, shared) = native::encapsulate(&public, *randomness);
    Ok((ciphertext.as_slice().to_vec(), Zeroizing::new(shared)))
}

fn encapsulation_randomness(
    random: &mut dyn RandomSource,
) -> Result<Zeroizing<[u8; SHARED_SECRET_SIZE]>> {
    let mut randomness = Zeroizing::new([0; SHARED_SECRET_SIZE]);
    random.fill(randomness.as_mut())?;
    Ok(randomness)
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
    #[cfg(target_arch = "x86_64")]
    if portable::required() {
        return Ok(portable::decapsulate(seed, ciphertext));
    }
    let (private, _) = expand(seed);
    let shared = native::decapsulate(&private.0, &MlKem1024Ciphertext::from(ciphertext));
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
    fn public_key_matches_nist_acvp() {
        use sha2::{Digest, Sha256};

        // NIST ACVP-Server c719d09ba78c58c8a2083f0967c23fafb2e088bc,
        // ML-KEM-keyGen-FIPS203, group 3 case 51. Hash the raw ek to keep
        // the fixture small. The seed order is d followed by z.
        let seed: [u8; SEED_SIZE] = hex::decode(concat!(
            "7c8871d318c2c067887104c7e51c86d10f91ce1ebbfdc1c05584468e878d1114",
            "ef0634e59c78932b723a17fd4053a08b61ceaa9abef3b2b16e0d4babee33a2a0",
        ))
        .unwrap()
        .try_into()
        .unwrap();
        let expected = "0dd1df69dfe2385da4c63d10126fac981f52e36658bdc95e1c718c6a34294fc7";
        assert_eq!(
            hex::encode(Sha256::digest(public_key(&seed).as_slice())),
            expected
        );
        #[cfg(target_arch = "x86_64")]
        assert_eq!(
            hex::encode(Sha256::digest(portable::public_key(&seed).as_slice())),
            expected
        );
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn portable_and_native_agree_on_keys_ciphertexts_and_implicit_rejection() {
        use libcrux_ml_kem::mlkem1024::portable as reference;

        for case in 0..16u8 {
            let seed = std::array::from_fn(|i| case.wrapping_add((i as u8).wrapping_mul(53)));
            let (private, public) = reference::generate_key_pair(seed).into_parts();
            let private = ExpandedPrivateKey(private);
            assert_eq!(public_key(&seed).as_ref(), public.as_slice());
            assert_eq!(portable::public_key(&seed).as_ref(), public.as_slice());
            let coins = encapsulation_randomness(&mut Counter(case)).unwrap();
            let (ciphertext, expected) = reference::encapsulate(&public, *coins);
            let (selected, sent) = encapsulate(public.as_slice(), &mut Counter(case)).unwrap();
            let (fallback, shared) =
                portable::encapsulate(public.as_slice(), &mut Counter(case)).unwrap();
            assert_eq!(selected, ciphertext.as_slice());
            assert_eq!(fallback, selected);
            assert!(*sent == expected && *shared == expected);
            assert!(*decapsulate(&seed, &fallback).unwrap() == expected);
            assert!(*portable::decapsulate(&seed, ciphertext.as_slice()) == expected);

            let mut changed = *ciphertext.as_slice();
            changed[usize::from(case) * (CIPHERTEXT_SIZE - 1) / 15] ^= 1 << (case % 8);
            let rejected = reference::decapsulate(&private.0, &MlKem1024Ciphertext::from(&changed));
            assert!(rejected != expected);
            assert!(*decapsulate(&seed, &changed).unwrap() == rejected);
            assert!(*portable::decapsulate(&seed, &changed) == rejected);
        }
    }

    #[test]
    fn modulus_check_precedes_randomness_and_rng_errors_propagate() {
        struct FailedRng(usize);
        impl RandomSource for FailedRng {
            fn fill(&mut self, out: &mut [u8]) -> Result<()> {
                self.0 += out.len();
                Err(Error::Crypto)
            }
        }

        let mut rng = FailedRng(0);
        let mut key = [0; PUBLIC_KEY_SIZE];
        // First 12-bit coefficient is q, then q - 1.
        key[..2].copy_from_slice(&3329u16.to_le_bytes());
        assert!(matches!(
            encapsulate(&key, &mut rng),
            Err(Error::Encoding(_))
        ));
        #[cfg(target_arch = "x86_64")]
        assert!(matches!(
            portable::encapsulate(&key, &mut rng),
            Err(Error::Encoding(_))
        ));
        assert_eq!(rng.0, 0);
        key[0] -= 1;
        assert!(matches!(encapsulate(&key, &mut rng), Err(Error::Crypto)));
        assert_eq!(rng.0, SHARED_SECRET_SIZE);
        #[cfg(target_arch = "x86_64")]
        {
            rng.0 = 0;
            assert!(matches!(
                portable::encapsulate(&key, &mut rng),
                Err(Error::Crypto)
            ));
            assert_eq!(rng.0, SHARED_SECRET_SIZE);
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

// SPDX-License-Identifier: MIT
use crate::engine::{Error, Result};
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

pub trait RandomSource {
    fn fill(&mut self, destination: &mut [u8]) -> Result<()>;
}
/// Providers must reject invalid DH inputs, including all-zero shared secrets,
/// and authenticate signatures without data-dependent equality checks.
/// AES operations use PKCS#7 padding. `hkdf` is RFC 5869 with SHA-256.
pub trait CryptoProvider {
    fn public_key(&self, private: &[u8; 32]) -> Result<[u8; 32]>;
    fn agreement(&self, private: &[u8; 32], public: &[u8; 32]) -> Result<[u8; 32]>;
    /// On success, each output slot contains the corresponding nonzero shared secret.
    /// Return [`Error::Crypto`] if any agreement produces an all-zero secret.
    /// Discard the output on error.
    fn agreement_batch<const N: usize>(
        &self,
        pairs: &[(&[u8; 32], &[u8; 32]); N],
        output: &mut [[u8; 32]; N],
    ) -> Result<()>
    where
        Self: Sized,
    {
        for ((private, public), shared) in pairs.iter().zip(output) {
            *shared = self.agreement(private, public)?;
            if bool::from(shared.ct_eq(&[0; 32])) {
                return Err(Error::Crypto);
            }
        }
        Ok(())
    }

    /// Return `public_key(private)` and `agreement(private, public)`.
    /// Providers can override this to share work between the two.
    fn public_key_and_agreement(
        &self,
        private: &[u8; 32],
        public: &[u8; 32],
    ) -> Result<([u8; 32], [u8; 32])> {
        Ok((self.public_key(private)?, self.agreement(private, public)?))
    }
    fn sign(
        &self,
        private: &[u8; 32],
        message: &[u8],
        random: &mut dyn RandomSource,
    ) -> Result<[u8; 64]>;
    fn verify(&self, public: &[u8; 32], message: &[u8], signature: &[u8; 64]) -> Result<()>;
    fn sha256(&self, data: &[u8]) -> [u8; 32];
    fn hmac_sha256(&self, key: &[u8], parts: &[&[u8]]) -> Result<[u8; 32]>;
    /// Return the message seed and next chain key through the selected HMAC backend.
    fn chain_step(&self, key: &[u8; 32]) -> Result<([u8; 32], [u8; 32])> {
        let seed = Zeroizing::new(self.hmac_sha256(key, &[&[1]])?);
        let next = self.hmac_sha256(key, &[&[2]])?;
        Ok((*seed, next))
    }
    fn hkdf_sha256(&self, salt: &[u8], input: &[u8], info: &[u8], output: &mut [u8]) -> Result<()>;
    /// RFC 5869 extraction with the public all-zero SHA-256 salt.
    fn hkdf_sha256_zero_salt(&self, input: &[u8], info: &[u8], output: &mut [u8]) -> Result<()> {
        self.hkdf_sha256(&[0; 32], input, info, output)
    }
    fn encrypt_cbc(&self, key: &[u8; 32], iv: &[u8; 16], plaintext: &[u8]) -> Result<Vec<u8>>;
    /// Append PKCS#7 ciphertext while preserving the destination's existing prefix.
    /// Providers can override this to avoid an intermediate ciphertext allocation.
    fn encrypt_cbc_into(
        &self,
        key: &[u8; 32],
        iv: &[u8; 16],
        plaintext: &[u8],
        output: &mut Vec<u8>,
    ) -> Result<()> {
        output.extend_from_slice(&self.encrypt_cbc(key, iv, plaintext)?);
        Ok(())
    }
    fn decrypt_cbc(&self, key: &[u8; 32], iv: &[u8; 16], ciphertext: &[u8]) -> Result<Vec<u8>>;
}
pub(crate) fn cbc_ciphertext_len(plaintext_len: usize) -> Result<usize> {
    plaintext_len
        .checked_add(16 - plaintext_len % 16)
        .ok_or(Error::Encoding("ciphertext length overflow"))
}
pub(crate) fn authenticate(expected: &[u8], actual: &[u8]) -> Result<()> {
    if bool::from(expected.ct_eq(actual)) {
        Ok(())
    } else {
        Err(Error::Authentication)
    }
}
pub(crate) fn root_step<C: CryptoProvider>(
    crypto: &C,
    root: &[u8; 32],
    private: &[u8; 32],
    public: &[u8; 32],
) -> Result<([u8; 32], [u8; 32])> {
    let shared = crypto.agreement(private, public)?;
    root_step_from_shared(crypto, root, &shared)
}
/// [`root_step`] for a `shared` secret that was already agreed.
pub(crate) fn root_step_from_shared<C: CryptoProvider>(
    crypto: &C,
    root: &[u8; 32],
    shared: &[u8; 32],
) -> Result<([u8; 32], [u8; 32])> {
    if bool::from(shared.ct_eq(&[0; 32])) {
        return Err(Error::Crypto);
    }
    let mut material = [0; 64];
    crypto.hkdf_sha256(root, shared, b"WhisperRatchet", &mut material)?;
    let mut next_root = [0; 32];
    let mut chain = [0; 32];
    next_root.copy_from_slice(&material[..32]);
    chain.copy_from_slice(&material[32..]);
    Ok((next_root, chain))
}

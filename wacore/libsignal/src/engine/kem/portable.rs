// SPDX-License-Identifier: MIT
use super::{
    CIPHERTEXT_SIZE, Error, PUBLIC_KEY_SIZE, RandomSource, Result, SEED_SIZE, SHARED_SECRET_SIZE,
    encapsulation_randomness,
};
use ml_kem::{
    Decapsulate, KeyExport,
    ml_kem_1024::{DecapsulationKey, EncapsulationKey},
};
use zeroize::Zeroizing;

pub(super) fn required() -> bool {
    // libcrux's direct AVX2 functions assume the caller checked CPU and OS support.
    cfg!(miri) || !cfg!(libcrux_avx2) || !std::is_x86_feature_detected!("avx2")
}

pub(super) fn public_key(seed: &[u8; SEED_SIZE]) -> Box<[u8; PUBLIC_KEY_SIZE]> {
    let private = DecapsulationKey::from_seed((*seed).into());
    Box::new(private.encapsulation_key().to_bytes().into())
}

pub(super) fn encapsulate(
    public: &[u8; PUBLIC_KEY_SIZE],
    random: &mut dyn RandomSource,
) -> Result<(Vec<u8>, Zeroizing<[u8; SHARED_SECRET_SIZE]>)> {
    let key = EncapsulationKey::new(public.into())
        .map_err(|_| Error::Encoding("invalid kyber public key"))?;
    // Supply the engine's fresh 32 bytes only after validating the key.
    let coins = encapsulation_randomness(random)?;
    let (ciphertext, shared) = key.encapsulate_deterministic((&*coins).into());
    Ok((ciphertext.to_vec(), Zeroizing::new(shared.into())))
}

pub(super) fn decapsulate(
    seed: &[u8; SEED_SIZE],
    ciphertext: &[u8; CIPHERTEXT_SIZE],
) -> Zeroizing<[u8; SHARED_SECRET_SIZE]> {
    let private = DecapsulationKey::from_seed((*seed).into());
    Zeroizing::new(private.decapsulate(ciphertext.into()).into())
}

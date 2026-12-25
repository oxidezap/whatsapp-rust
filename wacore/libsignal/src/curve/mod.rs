//! Internal X25519 and XEdDSA arithmetic, limited to the Signal callers.
//!
//! Arithmetic and tables derive from curve25519-dalek 5.0.0. The u64
//! field and projective Montgomery conversion incorporate changes from
//! <https://github.com/jlucaso1/curve25519-dalek/tree/7c7e3b35f72551177b2d0e4db09d7c6c603c4326>.
//! See LICENSE for the retained BSD terms. Secret scalar multiplication uses
//! fixed loops and subtle selections. Variable-time NAF is only for verification.
//! Both limb backends share table data, converted during constant evaluation.
//! On x86_64, verification selects AVX2 after runtime CPU detection and retains
//! a serial fallback. Vector operations are confined to the private AVX2 module.
//! XEdDSA parsing and equations are shared by the provider and prepared keys.
#![deny(dead_code)]
#![allow(clippy::op_ref, clippy::needless_range_loop)]

#[cfg(not(target_pointer_width = "64"))]
#[path = "constants32.rs"]
mod constants;
#[cfg(target_pointer_width = "64")]
#[path = "constants64.rs"]
mod constants;
pub(crate) mod edwards;
#[cfg(all(target_arch = "x86_64", target_pointer_width = "64"))]
mod edwards64;
mod field;
#[cfg(not(target_pointer_width = "64"))]
mod field2625;
#[cfg(target_pointer_width = "64")]
mod field51;
#[cfg(all(target_arch = "x86_64", target_pointer_width = "64"))]
mod field64;
mod models;
pub(crate) mod montgomery;
pub(crate) mod scalar;
#[cfg(not(target_pointer_width = "64"))]
mod scalar29;
#[cfg(target_pointer_width = "64")]
mod scalar52;
mod tables;
mod xeddsa;
pub(crate) use xeddsa::{ParsedSignature, PreparedPoint, sign, verify, verify_prepared};
#[cfg(all(target_arch = "x86_64", target_pointer_width = "64"))]
#[allow(unsafe_code)]
mod avx2;
mod vartime;
mod window;
mod traits {
    pub(super) trait Identity {
        fn identity() -> Self;
    }
}
#[cfg(test)]
pub(crate) use tables::EIGHT_TORSION;

/// `L - 1` little-endian, where `L` is the prime subgroup order.
const L_MINUS_ONE: [u8; 32] = [
    0xec, 0xd3, 0xf5, 0x5c, 0x1a, 0x63, 0x12, 0x58, 0xd6, 0x9c, 0xf7, 0xa2, 0xde, 0xf9, 0xde, 0x14,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10,
];

/// WhatsApp's `WACryptoCurveKeyCanonicalCheck.isCanonical` for a prekey
/// message base key: the little-endian u-coordinate is below `p = 2^255 - 19`
/// and its Edwards image with the sign bit clear lies in the prime-order
/// subgroup. X25519 public keys from clamped scalars always pass; low-order
/// points, twist points and unreduced encodings do not. Variable time, as the
/// input is a public key.
pub(crate) fn is_canonical_public_key(u: &[u8; 32]) -> bool {
    use subtle::ConstantTimeEq as _;
    if !below_field_prime(u) {
        return false;
    }
    let Some(point) = montgomery::MontgomeryPoint(*u).to_edwards(0) else {
        return false;
    };
    // [L]P = [L-1]P + P is the identity exactly when P has prime order.
    let multiple = edwards::EdwardsPoint::vartime_double_scalar_mul_basepoint(
        &scalar::Scalar::from_bytes_mod_order(L_MINUS_ONE),
        &point,
        &scalar::Scalar::from_bytes_mod_order([0; 32]),
    );
    // Compared projectively: two compressions would each spend a field
    // inversion, about a tenth of the scalar multiplication above, on every
    // incoming prekey message.
    let negated = -point;
    let same_x = (&multiple.X * &negated.Z).ct_eq(&(&negated.X * &multiple.Z));
    let same_y = (&multiple.Y * &negated.Z).ct_eq(&(&negated.Y * &multiple.Z));
    bool::from(same_x & same_y)
}

fn below_field_prime(u: &[u8; 32]) -> bool {
    // p = 0x7fff..ffed, little-endian.
    for (index, &byte) in u.iter().enumerate().rev() {
        let limit = match index {
            31 => 0x7f,
            0 => 0xec,
            _ => 0xff,
        };
        if byte != limit {
            return byte < limit;
        }
    }
    // u = p - 1 is below p.
    true
}

#[cfg(test)]
mod tests;

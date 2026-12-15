// Portions derived from curve25519-dalek 5.0.0. See LICENSE.
use super::constants;
#[cfg(target_pointer_width = "64")]
pub(super) use super::field51::FieldElement51 as FieldElement;
#[cfg(not(target_pointer_width = "64"))]
pub(super) use super::field2625::FieldElement2625 as FieldElement;
use subtle::{Choice, ConditionallyNegatable, ConditionallySelectable, ConstantTimeEq};
use zeroize::{Zeroize, Zeroizing};

impl Zeroize for FieldElement {
    fn zeroize(&mut self) {
        self.0.zeroize();
    }
}

impl PartialEq for FieldElement {
    fn eq(&self, other: &Self) -> bool {
        self.ct_eq(other).into()
    }
}
impl ConstantTimeEq for FieldElement {
    fn ct_eq(&self, other: &Self) -> Choice {
        self.canonical_limbs().ct_eq(&other.canonical_limbs())
    }
}
impl FieldElement {
    pub(super) fn or_assign(&mut self, other: &Self, choice: Choice) {
        #[cfg(target_pointer_width = "64")]
        let mask = (choice.unwrap_u8() as u64).wrapping_neg();
        #[cfg(not(target_pointer_width = "64"))]
        let mask = (choice.unwrap_u8() as u32).wrapping_neg();
        for (output, input) in self.0.iter_mut().zip(other.0) {
            *output |= input & mask;
        }
    }

    pub(crate) fn is_negative(&self) -> Choice {
        ((self.canonical_limbs()[0] as u8) & 1).into()
    }
    pub(crate) fn is_zero(&self) -> Choice {
        let mut bits = 0;
        for limb in self.canonical_limbs() {
            bits |= limb;
        }
        bits.ct_eq(&0)
    }
    fn pow22501(&self) -> (FieldElement, FieldElement) {
        // Instead of managing which temporary variables are used
        // for what, we define as many as we need and leave stack
        // allocation to the compiler
        //
        // Each temporary variable t_i is of the form (self)^e_i.
        // Squaring t_i corresponds to multiplying e_i by 2,
        // so the pow2k function shifts e_i left by k places.
        // Multiplying t_i and t_j corresponds to adding e_i + e_j.
        //
        // Temporary t_i                      Nonzero bits of e_i
        //
        let t0 = self.square(); // 1         e_0 = 2^1
        let t1 = t0.square().square(); // 3         e_1 = 2^3
        let t2 = self * &t1; // 3,0       e_2 = 2^3 + 2^0
        let t3 = &t0 * &t2; // 3,1,0
        let t4 = t3.square(); // 4,2,1
        let t5 = &t2 * &t4; // 4,3,2,1,0
        let t6 = t5.pow2k(5); // 9,8,7,6,5
        let t7 = &t6 * &t5; // 9,8,7,6,5,4,3,2,1,0
        let t8 = t7.pow2k(10); // 19..10
        let t9 = &t8 * &t7; // 19..0
        let t10 = t9.pow2k(20); // 39..20
        let t11 = &t10 * &t9; // 39..0
        let t12 = t11.pow2k(10); // 49..10
        let t13 = &t12 * &t7; // 49..0
        let t14 = t13.pow2k(50); // 99..50
        let t15 = &t14 * &t13; // 99..0
        let t16 = t15.pow2k(100); // 199..100
        let t17 = &t16 * &t15; // 199..0
        let t18 = t17.pow2k(50); // 249..50
        let t19 = &t18 * &t13; // 249..0

        (t19, t3)
    }
    pub(super) fn invert_batch<const N: usize>(inputs: &mut [Self; N]) {
        // Montgomery's trick, skipping zero denominators without branching.
        let mut prefix = Zeroizing::new([Self::ONE; N]);
        let mut product = Zeroizing::new(Self::ONE);
        for (input, previous) in inputs.iter().zip(prefix.iter_mut()) {
            *previous = *product;
            let next = &*product * input;
            product.conditional_assign(&next, !input.is_zero());
        }

        *product = product.invert();
        for (input, previous) in inputs.iter_mut().zip(prefix.iter()).rev() {
            let nonzero = !input.is_zero();
            let next = &*product * input;
            input.conditional_assign(&(&*product * previous), nonzero);
            product.conditional_assign(&next, nonzero);
        }
    }

    /// Slice counterpart of [`Self::invert_batch`] for batches whose size is
    /// known only at runtime. One compiled body serves every batch size; the
    /// prefix products take a heap buffer sized to the batch.
    pub(super) fn invert_batch_slice(inputs: &mut [Self]) {
        let mut prefix = Zeroizing::new(vec![Self::ONE; inputs.len()]);
        let mut product = Zeroizing::new(Self::ONE);
        for (input, previous) in inputs.iter().zip(prefix.iter_mut()) {
            *previous = *product;
            let next = &*product * input;
            product.conditional_assign(&next, !input.is_zero());
        }

        *product = product.invert();
        for (input, previous) in inputs.iter_mut().zip(prefix.iter()).rev() {
            let nonzero = !input.is_zero();
            let next = &*product * input;
            input.conditional_assign(&(&*product * previous), nonzero);
            product.conditional_assign(&next, nonzero);
        }
    }

    pub(crate) fn invert(&self) -> FieldElement {
        #[cfg(all(target_arch = "x86_64", target_pointer_width = "64"))]
        if std::is_x86_feature_detected!("bmi2") {
            // SAFETY: the CPU supports BMI2, checked just above.
            #[allow(unsafe_code)]
            return unsafe { super::field64::FieldElement64::invert_bmi2(self) };
        }
        self.invert_generic()
    }
    #[inline(always)]
    pub(super) fn invert_generic(&self) -> FieldElement {
        // The bits of p-2 = 2^255 -19 -2 are 11010111111...11.
        //
        //                                 nonzero bits of exponent
        let (t19, t3) = self.pow22501(); // t19: 249..0 ; t3: 3,1,0
        let t20 = t19.pow2k(5); // 254..5
        let t21 = &t20 * &t3; // 254..5,3,1,0

        t21
    }
    pub(crate) fn pow_p58(&self) -> FieldElement {
        // The bits of (p-5)/8 are 101111.....11.
        //
        //                                 nonzero bits of exponent
        let (t19, _) = self.pow22501(); // 249..0
        let t20 = t19.pow2k(2); // 251..2
        let t21 = self * &t20; // 251..2,0

        t21
    }
    pub(crate) fn sqrt_ratio(u: &FieldElement, v: &FieldElement) -> (Choice, FieldElement) {
        // r = (uv³)(uv⁷)^((p-5)/8). A square ratio gives v*r² = u or -u.
        // Callers discard r on failure, so no root of i*u/v is computed.
        let v3 = &v.square() * v;
        let v7 = &v3.square() * v;
        let mut r = &(u * &v3) * &(u * &v7).pow_p58();
        let check = v * &r.square();

        let correct_sign_sqrt = check.ct_eq(u);
        let flipped_sign_sqrt = check.ct_eq(&(-u));

        let r_prime = &constants::SQRT_M1 * &r;
        r.conditional_assign(&r_prime, flipped_sign_sqrt);

        // Choose the nonnegative square root.
        let r_is_negative = r.is_negative();
        r.conditional_negate(r_is_negative);

        let was_nonzero_square = correct_sign_sqrt | flipped_sign_sqrt;

        (was_nonzero_square, r)
    }
}

#[cfg(target_pointer_width = "64")]
pub(super) const fn from_radix51(limbs: [u64; 5]) -> FieldElement {
    FieldElement::from_limbs(limbs)
}
#[cfg(not(target_pointer_width = "64"))]
pub(super) const fn from_radix51(mut limbs: [u64; 5]) -> FieldElement {
    // Tables contain unreduced limbs. Carry before splitting into 26/25-bit limbs.
    let mask = (1u64 << 51) - 1;
    let mut round = 0;
    while round < 2 {
        let mut i = 0;
        while i < 4 {
            let carry = limbs[i] >> 51;
            limbs[i] &= mask;
            limbs[i + 1] += carry;
            i += 1;
        }
        let carry = limbs[4] >> 51;
        limbs[4] &= mask;
        limbs[0] += 19 * carry;
        round += 1;
    }
    const LOW_26_BITS: u64 = (1 << 26) - 1;
    FieldElement::from_limbs([
        (limbs[0] & LOW_26_BITS) as u32,
        (limbs[0] >> 26) as u32,
        (limbs[1] & LOW_26_BITS) as u32,
        (limbs[1] >> 26) as u32,
        (limbs[2] & LOW_26_BITS) as u32,
        (limbs[2] >> 26) as u32,
        (limbs[3] & LOW_26_BITS) as u32,
        (limbs[3] >> 26) as u32,
        (limbs[4] & LOW_26_BITS) as u32,
        (limbs[4] >> 26) as u32,
    ])
}

#[cfg(test)]
mod tests {
    use super::FieldElement;

    #[test]
    fn batch_inversion_matches_independent_inversion_with_zeros() {
        let two = &FieldElement::ONE + &FieldElement::ONE;
        let mut batch = [FieldElement::ZERO, two, FieldElement::ZERO, two.square()];
        let expected = batch.map(|value| value.invert());
        FieldElement::invert_batch(&mut batch);
        assert_eq!(batch, expected);
    }
}

//! Bounded schoolbook multiplication for medium-sized `BigInt` magnitudes.
use super::{RawBigInt, Sign};
use std::{arch::asm, sync::OnceLock};

// For smaller inputs conversion and setup can cost more than the multiply.
// Leave larger products to num-bigint's size-dependent algorithms.
const MIN: usize = 20;
const MAX: usize = 32;

pub(super) fn multiply(lhs: &RawBigInt, rhs: &RawBigInt) -> Option<RawBigInt> {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    let (a, b) = (lhs.iter_u64_digits().len(), rhs.iter_u64_digits().len());
    if !(MIN..=MAX).contains(&a) || !(MIN..=MAX).contains(&b) {
        return None;
    }
    if !*ENABLED.get_or_init(|| {
        std::env::var_os("WUSTITE_X64_BASELINE").is_none()
            && std::is_x86_feature_detected!("bmi2")
            && std::is_x86_feature_detected!("adx")
    }) {
        return None;
    }
    // SAFETY: the process supports both extensions, and both magnitudes
    // were bounded above before allocating the fixed scratch space.
    Some(unsafe { product(lhs, rhs) })
}

#[target_feature(enable = "adx,bmi2")]
unsafe fn product(lhs: &RawBigInt, rhs: &RawBigInt) -> RawBigInt {
    let mut digits = [0u64; MAX];
    let mut result = [0u64; MAX * 2];
    let len = lhs.iter_u64_digits().len();
    let digits = &mut digits[..len];
    for (slot, x) in digits.iter_mut().zip(lhs.iter_u64_digits()) {
        *slot = x;
    }
    for (i, factor) in rhs.iter_u64_digits().enumerate() {
        if factor == 0 {
            continue;
        }
        let row = &mut result[i..i + len];
        let mut carry = 0u64;
        let (blocks, rest) = digits.as_chunks::<4>();
        let (sums, tail) = row.as_chunks_mut::<4>();
        for (input, output) in blocks.iter().zip(sums) {
            // MULX leaves both flags intact. CF carries the addition of the
            // previous high word, OF carries the accumulated output row.
            // At the block boundary fold both flags into the final high word.
            // SAFETY: the two disjoint arrays hold four complete u64s each.
            // No pointer escapes. All scratch registers are early clobbers.
            unsafe {
                asm!(
                    "xor {zero:e}, {zero:e}",
                    "mulx {high}, {low}, [{src}]",
                    "adcx {low}, {carry}",
                    "adox {low}, [{dst}]",
                    "mov [{dst}], {low}",
                    "mulx {carry}, {low}, [{src}+8]",
                    "adcx {low}, {high}",
                    "adox {low}, [{dst}+8]",
                    "mov [{dst}+8], {low}",
                    "mulx {high}, {low}, [{src}+16]",
                    "adcx {low}, {carry}",
                    "adox {low}, [{dst}+16]",
                    "mov [{dst}+16], {low}",
                    "mulx {carry}, {low}, [{src}+24]",
                    "adcx {low}, {high}",
                    "adox {low}, [{dst}+24]",
                    "mov [{dst}+24], {low}",
                    "adcx {carry}, {zero}",
                    "adox {carry}, {zero}",
                    in("rdx") factor,
                    src = in(reg) input.as_ptr(),
                    dst = in(reg) output.as_mut_ptr(),
                    carry = inout(reg) carry,
                    high = out(reg) _,
                    low = out(reg) _,
                    zero = out(reg) _,
                    options(nostack),
                );
            }
        }
        for (&x, sum) in rest.iter().zip(tail) {
            let word = u128::from(x) * u128::from(factor) + u128::from(*sum) + u128::from(carry);
            *sum = word as u64;
            carry = (word >> 64) as u64;
        }
        result[i + len] = carry;
    }
    let sign = if lhs.sign() == rhs.sign() {
        Sign::Plus
    } else {
        Sign::Minus
    };
    // AMD64 is little endian, matching the least-significant u32 first API.
    RawBigInt::from_slice(
        sign,
        bytemuck::cast_slice(&result[..len + rhs.iter_u64_digits().len()]),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Context, JsBigInt, Source};

    #[test]
    fn products_match_portable_across_carries_and_tails() {
        let enabled = std::env::var_os("WUSTITE_X64_BASELINE").is_none()
            && std::is_x86_feature_detected!("adx")
            && std::is_x86_feature_detected!("bmi2");
        let mut seed = 0x9876_1234_fede_3456_u64;
        let mut value = |len, sign, pattern| {
            let mut digits = vec![0u64; len];
            for digit in &mut digits {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                *digit = match pattern {
                    0 => u64::MAX,
                    1 => 0,
                    _ => seed,
                };
            }
            digits[len - 1] |= 1;
            RawBigInt::from_slice(sign, bytemuck::cast_slice(&digits))
        };
        for a in MIN - 1..=MAX + 1 {
            for b in MIN - 1..=MAX + 1 {
                for pattern in 0..4 {
                    let x = value(
                        a,
                        if a % 2 == 0 { Sign::Minus } else { Sign::Plus },
                        pattern,
                    );
                    let y = value(
                        b,
                        if b % 2 == 0 { Sign::Minus } else { Sign::Plus },
                        pattern,
                    );
                    let expected = &x * &y;
                    assert_eq!(
                        multiply(&x, &y).is_some(),
                        enabled && (MIN..=MAX).contains(&a) && (MIN..=MAX).contains(&b)
                    );
                    let actual = JsBigInt::mul(&JsBigInt::new(x), &JsBigInt::new(y));
                    assert_eq!(actual.as_inner(), &expected);
                }
            }
        }
    }

    #[test]
    fn javascript_product_preserves_sign_and_high_word() {
        let source = r"{
            const a = (1n << 1536n) - 1n;
            const b = (1n << 1408n) + 1n;
            (-a * b) === -((1n << 2944n) + (1n << 1536n) - (1n << 1408n) - 1n);
        }";
        assert_eq!(
            Context::default()
                .eval(Source::from_bytes(source))
                .unwrap()
                .as_boolean(),
            Some(true)
        );
    }
}

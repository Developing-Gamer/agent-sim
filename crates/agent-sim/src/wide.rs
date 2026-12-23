//! Loops over pixels with the wider vector instructions of newer CPUs.

/// Defines `$wide`: `$plain`, compiled for AVX2 where the CPU has it, and as it is where not.
///
/// The compiler turns such a loop into vector instructions either way, and with AVX2 each does twice as many pixels.
/// The bit instructions (BMI, LZCNT) came to CPUs with it, and make JPEG's codes cheaper. The results are the same to
/// the bit: none of these round differently, and the instructions that would (FMA, a multiplication and an addition in
/// one) are left out.
///
/// `$plain` has to be `#[inline(always)]`, and so has every function that does its work: what is not inlined into
/// `$wide` is compiled without all this.
macro_rules! wide {
    (fn $wide:ident = $plain:ident($($arg:ident: $ty:ty),* $(,)?) $(-> $ret:ty)?) => {
        fn $wide($($arg: $ty),*) $(-> $ret)? {
            #[cfg(target_arch = "x86_64")]
            if std::arch::is_x86_feature_detected!("avx2")
                && std::arch::is_x86_feature_detected!("bmi1")
                && std::arch::is_x86_feature_detected!("bmi2")
                && std::arch::is_x86_feature_detected!("lzcnt")
            {
                #[target_feature(enable = "avx2,bmi1,bmi2,lzcnt")]
                fn avx2($($arg: $ty),*) $(-> $ret)? {
                    $plain($($arg),*)
                }
                // SAFETY: the CPU has all four
                #[allow(unsafe_code)]
                return unsafe { avx2($($arg),*) };
            }
            $plain($($arg),*)
        }
    };
}
pub(crate) use wide;

/// Bytes without a pattern, for tests that two versions of a loop agree on all of them.
#[cfg(test)]
pub fn noise(len: usize) -> Vec<u8> {
    let mut x = 1u32;
    std::iter::repeat_with(|| {
        x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (x >> 24) as u8
    })
    .take(len)
    .collect()
}

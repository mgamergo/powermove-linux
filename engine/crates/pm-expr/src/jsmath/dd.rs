//! The subset of LLVM libc's `FPUtil/double_double.h` that `atan` and `exp`
//! use, in the configuration Chromium builds for arm64 (`LIBC_TARGET_CPU_HAS_FMA`):
//! `multiply_add` is a fused multiply-add. `f64::mul_add` is fused on every
//! Rust target (software on wasm32), so the results are the same everywhere.
//!
//! The last section is the classic Dekker `TwoSum`/`TwoProduct` arithmetic
//! `pow` needs ([`two_sum`], [`add`], [`mult`], [`mult_d`], [`div_d`],
//! [`exp_reduced`], [`ldexp`]) in the same representation. It is written here
//! rather than taken from libc, and it too goes through `f64::mul_add` only.
//!
//! Part of the LLVM Project, under the Apache License v2.0 with LLVM Exceptions.
//! SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception

// The `pow` primitives below are unused where the parity driver asks for the
// host's `Math.pow` (`js-pow`), since nothing else in the crate does
// double-double arithmetic past `atan` and `exp`.
#![cfg_attr(all(target_family = "wasm", feature = "js-pow"), allow(dead_code))]

/// `NumberPair<double>`: an unevaluated sum `hi + lo`.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct DoubleDouble {
    pub lo: f64,
    pub hi: f64,
}

/// `fputil::multiply_add` with a hardware FMA.
#[inline]
pub(crate) fn fma(x: f64, y: f64, z: f64) -> f64 {
    x.mul_add(y, z)
}

/// `fputil::exact_add` (Fast2Sum; requires |a| >= |b| or a == 0).
#[inline]
pub(crate) fn exact_add(a: f64, b: f64) -> DoubleDouble {
    let hi = a + b;
    let t = hi - a;
    DoubleDouble { hi, lo: b - t }
}

/// `fputil::exact_mult` on an FMA target.
#[inline]
pub(crate) fn exact_mult(a: f64, b: f64) -> DoubleDouble {
    let hi = a * b;
    DoubleDouble {
        hi,
        lo: fma(a, b, -hi),
    }
}

/// `fputil::div` on an FMA target.
#[inline]
pub(crate) fn div(a: DoubleDouble, b: DoubleDouble) -> DoubleDouble {
    let q = 1.0 / b.hi;
    let hi = a.hi * q;
    let e_hi = fma(b.hi, -hi, a.hi);
    let e_lo = fma(b.lo, -hi, a.lo);
    DoubleDouble {
        hi,
        lo: q * (e_hi + e_lo),
    }
}

/// `fputil::nearest_integer`: `rint` in the default rounding mode.
#[inline]
pub(crate) fn nearest_integer(x: f64) -> f64 {
    x.round_ties_even()
}

/// `Ln2` as an unevaluated sum: the double nearest `ln 2` plus the rest of it.
pub(crate) const LN2: DoubleDouble = DoubleDouble {
    hi: core::f64::consts::LN_2,
    lo: 2.3190468138462996e-17,
};

/// Knuth's `TwoSum`: `a + b` as an unevaluated sum, no magnitude requirement.
#[inline]
pub(crate) fn two_sum(a: f64, b: f64) -> DoubleDouble {
    let hi = a + b;
    let b_virtual = hi - a;
    DoubleDouble {
        hi,
        lo: (a - (hi - b_virtual)) + (b - b_virtual),
    }
}

/// `a + b` to about 106 bits.
#[inline]
pub(crate) fn add(a: DoubleDouble, b: DoubleDouble) -> DoubleDouble {
    let s = two_sum(a.hi, b.hi);
    let t = two_sum(a.lo, b.lo);
    let s = exact_add(s.hi, s.lo + t.hi);
    exact_add(s.hi, s.lo + t.lo)
}

#[inline]
pub(crate) fn neg(a: DoubleDouble) -> DoubleDouble {
    DoubleDouble {
        hi: -a.hi,
        lo: -a.lo,
    }
}

/// `a * b` to about 106 bits.
#[inline]
pub(crate) fn mult(a: DoubleDouble, b: DoubleDouble) -> DoubleDouble {
    let p = exact_mult(a.hi, b.hi);
    let e = fma(a.hi, b.lo, fma(a.lo, b.hi, p.lo));
    exact_add(p.hi, e)
}

/// `a * b` for a `b` that is exactly a `f64`.
#[inline]
pub(crate) fn mult_d(a: DoubleDouble, b: f64) -> DoubleDouble {
    let p = exact_mult(a.hi, b);
    let e = fma(a.lo, b, p.lo);
    exact_add(p.hi, e)
}

/// `a / b` for a `b` that is exactly a `f64`; `b` is never zero or subnormal
/// in `pow`, so the correction step needs no scaling.
#[inline]
pub(crate) fn div_d(a: DoubleDouble, b: f64) -> DoubleDouble {
    let q1 = a.hi / b;
    let p = exact_mult(q1, b);
    let e = add(a, neg(p));
    let q2 = e.hi / b;
    exact_add(q1, q2)
}

/// `e^x` to about 106 bits for `|x| <= 0.35`, by Horner's rule on the series
/// (`1 + x/1 (1 + x/2 (1 + ...))`) with 26 terms, whose truncation is
/// `0.3466^26 / 26! < 2^-126`.
pub(crate) fn exp_reduced(x: DoubleDouble) -> DoubleDouble {
    let mut sum = DoubleDouble { hi: 1.0, lo: 0.0 };
    for n in (1..=26).rev() {
        sum = add(
            DoubleDouble { hi: 1.0, lo: 0.0 },
            mult(div_d(x, f64::from(n)), sum),
        );
    }
    sum
}

/// `x * 2^k`, exact whenever the result is representable.
pub(crate) fn ldexp(x: f64, k: i32) -> f64 {
    let mut y = x;
    let mut k = k;
    while k > 1023 {
        y *= f64::from_bits(2046u64 << 52);
        k -= 1023;
    }
    while k < -1022 {
        y *= f64::from_bits(1u64 << 52);
        k += 1022;
    }
    y * f64::from_bits(((k + 1023) as u64) << 52)
}

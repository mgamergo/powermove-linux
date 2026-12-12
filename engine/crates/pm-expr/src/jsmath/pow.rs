//! `Math.pow` and `**` as V8 15.2 computes them: the ECMAScript special cases
//! of `v8::internal::math::pow` (`src/numbers/ieee754.cc`), then a `pow` that
//! every target computes with the same code.
//!
//! V8's `--use-std-math-pow` defaults to true on every platform but AIX, so
//! V8 hands the general case to the C library's `pow` of the platform it runs
//! on, and that is not a function the engine can adopt: libsystem's `pow` is
//! off by one unit in the last place on about 0.09% of inputs, and an
//! embedding JavaScript engine answers `Math.pow` with its own (Node's V8 and
//! Electron's differ). Either choice makes a reply depend on the build's
//! platform or on the host that loads the wasm module, and `pm-wasm`'s native
//! and wasm32 builds then disagree in the last bit (718 of 2.6 million
//! numbers, the `engine-wasm-identity` job). Both targets compute a result defined
//! by this crate instead: it agrees with macOS's `pow` on 99.91% of measured
//! inputs, and on every input compared against a 120-digit reference (several
//! million, in review) it is the correctly rounded value.
//! The `js-pow` feature keeps the host import for the parity driver that
//! measures how far wasm32 gets from V8 by computing it in V8. See
//! `docs/engine/expressions.md`.

/// `Number::exponentiate` / `Math.pow` in V8 15.2.
pub(crate) fn js_pow(mut x: f64, y: f64) -> f64 {
    if y.is_nan() {
        return f64::NAN;
    }
    if y.is_infinite() && (x == 1.0 || x == -1.0) {
        return f64::NAN;
    }
    if x.is_nan() {
        x = f64::NAN;
    }
    if y == 2.0 {
        return x * x;
    } else if y == 0.5 {
        if x.is_infinite() {
            return f64::INFINITY;
        }
        return (x + 0.0).sqrt();
    }
    general_pow(x, y)
}

#[cfg(not(all(target_family = "wasm", feature = "js-pow")))]
fn general_pow(x: f64, y: f64) -> f64 {
    rounded::correctly_rounded_pow(x, y)
}

#[cfg(all(target_family = "wasm", feature = "js-pow"))]
#[allow(unsafe_code)]
mod host {
    // The embedding JavaScript's `Math.pow`, imported as `pm_expr.pow`.
    #[link(wasm_import_module = "pm_expr")]
    unsafe extern "C" {
        pub(super) safe fn pow(x: f64, y: f64) -> f64;
    }
}

#[cfg(all(target_family = "wasm", feature = "js-pow"))]
fn general_pow(x: f64, y: f64) -> f64 {
    host::pow(x, y)
}

/// The correctly rounded general case, and nothing that depends on the
/// platform's `pow`, its `target_feature` set, or the host that loads the
/// module.
#[cfg(not(all(target_family = "wasm", feature = "js-pow")))]
mod rounded {
    use super::super::dd::{self, DoubleDouble};
    use super::super::log;

    const MANTISSA: u64 = 0x000f_ffff_ffff_ffff;

    /// `x^y` with every C99 Annex F special case handled here and the finite
    /// positive-base case from `pxfm::f_pow`, which is correctly rounded for
    /// normal results. pxfm 0.1.30 itself mishandles `pow(NaN, 0)`, negative
    /// zero and infinite bases with non-integer exponents, and rounds results
    /// below `f64::MIN_POSITIVE` wrongly (`pow(2, -1075)` gives 5e-324, not
    /// 0); the first three are fixed here and everything under
    /// `f64::MIN_POSITIVE` is [`subnormal_pow`], which rounds once from a
    /// scaled computation instead of trusting pxfm's `exp` to reach 2^-1074.
    ///
    /// `y == -0.5` and integer `y` in `[-102, -1]` also belong here: pxfm
    /// picks a different algorithm for them on `target_feature = "fma"`
    /// targets than elsewhere (`pxfm-0.1.30/src/pow.rs:177` and `:332`), so
    /// leaving them to pxfm would make a reply depend on how the build was
    /// compiled. Two inputs that disagreed: `pow(2^1000, -0.5)`, `NaN` on a
    /// non-FMA target where the answer is 2^-500, and `pow(2^-20, -64)`,
    /// `2^1280`, which the FMA path answers with a reciprocal that overflowed.
    pub(crate) fn correctly_rounded_pow(x: f64, y: f64) -> f64 {
        if y == 0.0 || x == 1.0 {
            return 1.0;
        }
        if x.is_nan() || y.is_nan() {
            return f64::NAN;
        }
        if y.is_infinite() {
            let ax = x.abs();
            if ax == 1.0 {
                return 1.0;
            }
            return if (ax < 1.0) == (y < 0.0) {
                f64::INFINITY
            } else {
                0.0
            };
        }
        let y_integer = y.trunc() == y;
        let y_odd = y_integer && y.abs() < 9_007_199_254_740_992.0 && y % 2.0 != 0.0;
        if x == 0.0 {
            let negative = x.is_sign_negative() && y_odd;
            return match (y < 0.0, negative) {
                (true, true) => f64::NEG_INFINITY,
                (true, false) => f64::INFINITY,
                (false, true) => -0.0,
                (false, false) => 0.0,
            };
        }
        if x.is_infinite() {
            let negative = x < 0.0 && y_odd;
            return match (y < 0.0, negative) {
                (true, true) => -0.0,
                (true, false) => 0.0,
                (false, true) => f64::NEG_INFINITY,
                (false, false) => f64::INFINITY,
            };
        }
        let negative = x < 0.0;
        if negative && !y_integer {
            return f64::NAN;
        }
        let magnitude = positive_pow(x.abs(), y);
        if negative && y_odd {
            -magnitude
        } else {
            magnitude
        }
    }

    /// `x^y` for a finite, strictly positive `x` and a finite, non-zero `y`.
    fn positive_pow(x: f64, y: f64) -> f64 {
        if y == -0.5 {
            return inverse_sqrt(x);
        }
        if y.trunc() == y && (-102.0..0.0).contains(&y) {
            return integer_pow(x, y as i64);
        }
        let r = pxfm::f_pow(x, y);
        // pxfm's wrong underflow answers stay below `f64::MIN_POSITIVE`, and it
        // never underflows a normal result: over 4,000,000 sampled inputs
        // around the boundary, the largest answer it gave for a subnormal
        // result was 0.995 * `f64::MIN_POSITIVE`, and it gave no answer below
        // `f64::MIN_POSITIVE` where the correctly rounded result is normal.
        if r >= f64::MIN_POSITIVE || r.is_infinite() {
            return r;
        }
        subnormal_pow(x, y)
    }

    /// The correctly rounded `x^y` when `pxfm::f_pow` underflowed, which is
    /// every result at or below `f64::MIN_POSITIVE`. `t = y * log2(x)` is
    /// computed in double precision arithmetic (~106 bits), and `2^t` is then
    /// rounded exactly once, on the 2^-1074 grid subnormals live on.
    fn subnormal_pow(x: f64, y: f64) -> f64 {
        let (u, a) = factor(x);
        let log2 = dd::add(
            DoubleDouble {
                hi: f64::from(a),
                lo: 0.0,
            },
            log2_of(u),
        );
        let t = dd::mult_d(log2, y);
        if !t.hi.is_finite() {
            return if t.hi > 0.0 { f64::INFINITY } else { 0.0 };
        }
        let k = t.hi.round_ties_even();
        let split_off = DoubleDouble {
            hi: t.hi - k,
            lo: t.lo,
        };
        let mantissa = dd::exp_reduced(dd::mult(split_off, dd::LN2));
        round_scaled(mantissa.hi, mantissa.lo, k as i32)
    }

    /// `log2(u)` to about 106 bits for `u` in `[1, 2)`.
    fn log2_of(u: f64) -> DoubleDouble {
        // Any accurate double is enough: `correction` recovers the rest.
        let coarse = log(u) / core::f64::consts::LN_2;
        let whole = coarse.round();
        let fractional = coarse - whole;
        let two_to_fractional = dd::exp_reduced(dd::mult(
            DoubleDouble {
                hi: fractional,
                lo: 0.0,
            },
            dd::LN2,
        ));
        let numerator = DoubleDouble {
            hi: if whole == 0.0 { u } else { u * 0.5 },
            lo: 0.0,
        };
        // 1 + delta = u * 2^-coarse, so log2(u) = coarse + log1p(delta) / ln2.
        let delta = dd::add(
            dd::div(numerator, two_to_fractional),
            DoubleDouble { hi: -1.0, lo: 0.0 },
        );
        let delta2 = dd::mult(delta, delta);
        let delta3 = dd::mult(delta2, delta);
        let log1p = dd::add(
            delta,
            dd::add(dd::mult_d(delta2, -0.5), dd::div_d(delta3, 3.0)),
        );
        dd::add(
            DoubleDouble {
                hi: coarse,
                lo: 0.0,
            },
            dd::div(log1p, dd::LN2),
        )
    }

    /// The correctly rounded `x^-0.5`, as `1 / sqrt(x)` in double precision.
    fn inverse_sqrt(x: f64) -> f64 {
        let (u, a) = factor(x);
        let (shift, radicand) = if a % 2 == 0 {
            (a / 2, u)
        } else {
            ((a - 1) / 2, u * 2.0)
        };
        let root = sqrt(radicand);
        let reciprocal = dd::div(DoubleDouble { hi: 1.0, lo: 0.0 }, root);
        round_scaled(reciprocal.hi, reciprocal.lo, -shift)
    }

    /// `sqrt(m)` to about 106 bits for `m` in `[1, 4)`. `f64::sqrt` is
    /// correctly rounded on every target, so the correction only adds the
    /// bits below it.
    fn sqrt(m: f64) -> DoubleDouble {
        let root = m.sqrt();
        let square = dd::exact_mult(root, root);
        let residual = dd::add(DoubleDouble { hi: m, lo: 0.0 }, dd::neg(square));
        let correction = dd::div(
            residual,
            DoubleDouble {
                hi: 2.0 * root,
                lo: 0.0,
            },
        );
        dd::add(DoubleDouble { hi: root, lo: 0.0 }, correction)
    }

    /// The correctly rounded `x^y` for `y` in `[-102, -1]`, by binary
    /// exponentiation in double precision arithmetic with the exponent
    /// carried separately, so no intermediate overflows.
    fn integer_pow(x: f64, y: i64) -> f64 {
        let (u, a) = factor(x);
        let mut mantissa = DoubleDouble { hi: u, lo: 0.0 };
        let mut exponent = a;
        let mut acc = (DoubleDouble { hi: 1.0, lo: 0.0 }, 0i32);
        let mut n = y.unsigned_abs() as u32;
        while n > 0 {
            if n & 1 == 1 {
                acc = multiplied(acc, (mantissa, exponent));
            }
            n >>= 1;
            if n > 0 {
                let square = multiplied((mantissa, exponent), (mantissa, exponent));
                mantissa = square.0;
                exponent = square.1;
            }
        }
        let (value, exponent) = acc;
        let reciprocal = dd::div(DoubleDouble { hi: 1.0, lo: 0.0 }, value);
        let mut hi = reciprocal.hi;
        let mut lo = reciprocal.lo;
        let mut exponent = -exponent;
        if hi < 1.0 {
            hi *= 2.0;
            lo *= 2.0;
            exponent -= 1;
        }
        round_scaled(hi, lo, exponent)
    }

    /// `(a * b)` for values carried as `mantissa * 2^exponent`, kept with the
    /// mantissa in `[1, 2)`.
    fn multiplied(a: (DoubleDouble, i32), b: (DoubleDouble, i32)) -> (DoubleDouble, i32) {
        let product = dd::mult(a.0, b.0);
        let mut exponent = a.1 + b.1;
        let (mut hi, mut lo) = (product.hi, product.lo);
        if hi >= 2.0 {
            hi *= 0.5;
            lo *= 0.5;
            exponent += 1;
        }
        (DoubleDouble { hi, lo }, exponent)
    }

    /// `x` as `(u, a)` with `x = u * 2^a` and `u` in `[1, 2)`.
    fn factor(x: f64) -> (f64, i32) {
        let mut a = 0i32;
        let mut normal = x;
        while normal < f64::MIN_POSITIVE {
            normal = dd::ldexp(normal, 64);
            a -= 64;
        }
        let bits = normal.to_bits();
        let biased = ((bits >> 52) & 0x7ff) as i32;
        (
            f64::from_bits((bits & MANTISSA) | 0x3ff0_0000_0000_0000),
            a + biased - 1023,
        )
    }

    /// `(hi + lo) * 2^exponent`, rounded to nearest with ties to even, once.
    fn round_scaled(hi: f64, lo: f64, exponent: i32) -> f64 {
        if hi == 0.0 {
            return 0.0;
        }
        // Results at or above `f64::MIN_POSITIVE` are normal doubles, so the
        // 53-bit rounding of the pair scales exactly. Below it the result is
        // rounded on the 2^-1074 grid subnormals live on, which is coarser
        // than a `f64`, so the pair has to be rounded there and nowhere else.
        let normal =
            exponent > -1022 || (exponent == -1022 && (hi > 1.0 || (hi == 1.0 && lo >= 0.0)));
        if normal {
            return dd::ldexp(round_to_double(hi, lo), exponent);
        }
        if exponent < -1076 {
            return 0.0;
        }
        f64::from_bits(round_to_integer(hi, lo, exponent + 1074))
    }

    /// `hi + lo` rounded to the nearest `f64`, ties to even. `exact_add` first
    /// carries whatever `lo` holds past `hi`'s last bit, so the neighbour in
    /// `lo`'s direction is the only one that can win: `dd::div` is not
    /// normalised and its `lo` can reach one and a half of `hi`'s last bit,
    /// which without this step leaves the choice between the two neighbours
    /// undecided.
    fn round_to_double(hi: f64, lo: f64) -> f64 {
        let carried = dd::exact_add(hi, lo);
        let (hi, lo) = (carried.hi, carried.lo);
        if lo == 0.0 {
            return hi;
        }
        let neighbor = if lo > 0.0 {
            f64::from_bits(hi.to_bits() + 1)
        } else {
            f64::from_bits(hi.to_bits() - 1)
        };
        let half_ulp = 2.0 * lo.abs();
        let ulp = (neighbor - hi).abs();
        if half_ulp > ulp || (half_ulp == ulp && hi.to_bits() & 1 == 1) {
            neighbor
        } else {
            hi
        }
    }

    /// `(hi + lo) * 2^shift` rounded to nearest with ties to even, as an
    /// integer. `hi` is in `[0.5, 2)`, `|lo|` is at most half its last bit, and
    /// `shift` is at most 52, so `hi * 2^shift` and `lo * 2^shift` are exact.
    fn round_to_integer(hi: f64, lo: f64, shift: i32) -> u64 {
        let scaled = dd::ldexp(hi, shift);
        let tail = dd::ldexp(lo, shift);
        let whole = scaled.trunc();
        // The fractional part, exactly: `scaled - whole` needs no rounding,
        // and `two_sum` keeps the bits `tail` carries below it.
        let fraction = dd::two_sum(scaled - whole, tail);
        let mut n = whole as i64;
        let (base, rest) = if fraction.hi >= 1.0 {
            n += 1;
            (fraction.hi - 1.0, fraction.lo)
        } else if fraction.hi < 0.0 {
            n -= 1;
            (fraction.hi + 1.0, fraction.lo)
        } else {
            (fraction.hi, fraction.lo)
        };
        let half = dd::two_sum(base - 0.5, rest);
        let up = if half.hi > 0.0 {
            true
        } else if half.hi < 0.0 {
            false
        } else if half.lo > 0.0 {
            true
        } else if half.lo < 0.0 {
            false
        } else {
            n & 1 == 1
        };
        (n + i64::from(up)) as u64
    }

    #[cfg(test)]
    mod tests {
        use super::correctly_rounded_pow;

        /// The special results (zeros, infinities, NaN, one) must be the ones
        /// the platform `pow` gives, whatever the rounding of ordinary
        /// results.
        #[test]
        fn special_cases_match_the_platform() {
            let values = [
                0.0,
                -0.0,
                1.0,
                -1.0,
                0.5,
                -0.5,
                2.0,
                -2.0,
                3.0,
                -3.0,
                1.5,
                -1.5,
                10.0,
                0.1,
                f64::INFINITY,
                f64::NEG_INFINITY,
                f64::NAN,
                f64::MIN_POSITIVE,
                5e-324,
                -5e-324,
                f64::MAX,
                -f64::MAX,
                1e300,
                1e-300,
                9007199254740993.0,
                -9007199254740991.0,
                1023.0,
                1024.0,
                -1074.0,
                1.0000000000000002,
                0.9999999999999999,
            ];
            let special = |v: f64| v.is_nan() || v.is_infinite() || v == 0.0 || v.abs() == 1.0;
            let mut mismatches = Vec::new();
            for &x in &values {
                for &y in &values {
                    let platform = x.powf(y);
                    let ours = correctly_rounded_pow(x, y);
                    if !(special(platform) || special(ours)) {
                        continue;
                    }
                    let same = platform.to_bits() == ours.to_bits()
                        || (platform.is_nan() && ours.is_nan());
                    // At x = 1 - 2^-53, Apple's pow returns 1 where the
                    // correctly rounded results are 1 + 2^-52 (y = -1) and x
                    // itself (y = 0.5; JavaScript takes sqrt there before
                    // calling pow).
                    let known = x == 0.9999999999999999 && (y == -1.0 || y == 0.5);
                    if !same && !known {
                        mismatches.push(format!(
                            "pow({x:e}, {y:e}): platform {platform:e}, ours {ours:e}"
                        ));
                    }
                }
            }
            assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
        }

        #[test]
        fn inverse_square_root_at_extreme_finite_bases_is_not_nan() {
            for x in [f64::MAX, f64::MAX * 0.75] {
                let got = correctly_rounded_pow(x, -0.5);
                let wanted = x.powf(-0.5);
                assert!(got.is_finite() && got > 0.0);
                assert!((got - wanted).abs() <= wanted * 2.0 * f64::EPSILON);
            }
        }

        fn bits(x: f64, y: f64) -> u64 {
            correctly_rounded_pow(x, y).to_bits()
        }

        /// Results pxfm 0.1.30 flushes or misrounds: `pow(10, -323.4)` is
        /// 3.98e-324, nearest 5e-324, and `pow(2^512, -2)` is 2^-1024 exactly.
        #[test]
        fn subnormal_results_are_correctly_rounded() {
            assert_eq!(bits(10.0, -323.4), 0x0000_0000_0000_0001);
            assert_eq!(bits(2f64.powi(512), -2.0), 0x0004_0000_0000_0000);
            assert_eq!(bits(10.0, -320.0), 0x0000_0000_0000_07e8);
            assert_eq!(bits(1.7, -1400.0), 0x0000_0000_0000_0005);
            // Exact powers of two below f64::MIN_POSITIVE.
            assert_eq!(bits(2.0, -1024.0), 0x0004_0000_0000_0000);
            assert_eq!(bits(2.0, -1074.0), 0x0000_0000_0000_0001);
            assert_eq!(bits(1024.0, -102.0), 0x0030_0000_0000_0000);
            // 2^-1075 is exactly halfway between 0 and 2^-1074: ties to even.
            assert_eq!(bits(0.5, 1075.0), 0x0000_0000_0000_0000);
            assert_eq!(bits(2.0, -1075.0), 0x0000_0000_0000_0000);
            // Below 2^-1075, and 1e-300^1.5 = 1e-450: zero, not a stray bit.
            assert_eq!(bits(1e-300, 1.5), 0x0000_0000_0000_0000);
            assert_eq!(bits(3.0, -700.0), 0x0000_0000_0000_0000);
            // The case the old comment named last: a normal result a hair
            // above the boundary, 1.021085152833282e-304.
            assert_eq!(bits(1.0001, -7e6), 0x00d1_ecfe_9288_1a5e);
        }

        /// `y == -0.5`: pxfm's `fma` branch answers `NaN` for bases it
        /// overflows the intermediate on, and the two branches disagree.
        #[test]
        fn inverse_square_root_is_correctly_rounded() {
            assert_eq!(bits(4.0, -0.5), 0x3fe0_0000_0000_0000);
            // pow(2^1000, -0.5) = 2^-500, which the non-FMA branch answered NaN.
            assert_eq!(bits(2f64.powi(1000), -0.5), 0x20b0_0000_0000_0000);
            assert_eq!(bits(f64::MAX, -0.5), 0x1ff0_0000_0000_0000);
            assert_eq!(bits(5e-324, -0.5), 0x6180_0000_0000_0000);
            assert_eq!(bits(f64::MIN_POSITIVE, -0.5), 0x5fe0_0000_0000_0000);
            // Just below a power of two: 1/sqrt(1 + 2^-52) rounds down to
            // 1 - 2^-53, not up to 1.
            assert_eq!(bits(1.0000000000000002, -0.5), 0x3fef_ffff_ffff_ffff);
        }

        /// The edges of both windows this module takes over, where the
        /// dispatch flips back to pxfm: `-103` is one step outside `[-102, -1]`
        /// and `-0.6` one step from `y == -0.5`.
        #[test]
        fn the_window_edges_do_not_change_the_value() {
            assert_eq!(bits(1.5, -102.0), 0x3c34_2a65_3829_c6b3);
            assert_eq!(bits(1.5, -103.0), 0x3c2a_e331_a037_b399);
            assert_eq!(bits(2.0, -103.0), 0x3980_0000_0000_0000);
            assert_eq!(bits(2.0, -0.5), 0x3fe6_a09e_667f_3bcd);
            assert_eq!(bits(2.0, -0.6), 0x3fe5_1cb4_53b9_536c);
            assert_eq!(bits(3.0, -0.6), 0x3fe0_8d92_aed9_b1b0);
        }

        /// Integer exponents in pxfm's `f_powi` window, where the reciprocal
        /// on its `fma` path overflows for large negative exponents:
        /// `pow(2^-20, -64)` is 2^1280, infinite, not a wrapped or `NaN`
        /// answer.
        #[test]
        fn integer_exponents_do_not_depend_on_the_build_features() {
            assert_eq!(bits(2f64.powi(-20), -64.0), f64::INFINITY.to_bits());
            assert_eq!(bits(0.5, -100.0), 0x4630_0000_0000_0000);
            assert_eq!(bits(1.5, -2.0), (1.0 / 2.25f64).to_bits());
            assert_eq!(bits(3.0, -3.0), (1.0 / 27.0f64).to_bits());
            assert_eq!(bits(-2.0, -3.0), (-0.125f64).to_bits());
            // 1/x and 1/x^2 keep their exact rounding at the extremes.
            assert_eq!(bits(2f64.powi(-1070), -1.0), f64::INFINITY.to_bits());
            assert_eq!(bits(f64::MAX, -1.0), (1.0 / f64::MAX).to_bits());
        }
    }
}

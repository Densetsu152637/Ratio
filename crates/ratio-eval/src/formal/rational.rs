//! Exact rationals over `i128` for the `expr` evaluator (chapter 06, `formal.eval`).
//!
//! A [`Rat`] is a numerator and a positive denominator, both at most `i128::MAX` in magnitude and
//! coprime. Every operation gives the **reduced** result exactly or reports that a part does not
//! fit: nothing rounds, wraps or saturates, and nothing calls the floating-point library, so the
//! results are the same on every platform. Sums and comparisons are computed in 256 bits so that
//! a result that fits is never refused for an intermediate that does not.

#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    clippy::unreadable_literal,
    reason = "bit-level arithmetic on widths the code bounds itself"
)]

use std::cmp::Ordering;

/// What an operation refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Refused {
    /// A numerator or denominator no longer fits `i128`.
    Overflow,
    /// A division by zero (or a zero to a negative power).
    DivisionByZero,
}

/// An exact rational: `n / d`, `d > 0`, `gcd(|n|, d) = 1`, `|n| <= i128::MAX`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Rat {
    n: i128,
    d: i128,
}

// ---- 256-bit unsigned arithmetic (private) ----

/// An unsigned 256-bit integer: `hi · 2^128 + lo`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct W {
    hi: u128,
    lo: u128,
}

impl W {
    const ZERO: W = W { hi: 0, lo: 0 };

    fn from_u128(x: u128) -> W {
        W { hi: 0, lo: x }
    }

    /// `a · b`, without overflow.
    fn mul(a: u128, b: u128) -> W {
        const M: u128 = u64::MAX as u128;
        let (a0, a1, b0, b1) = (a & M, a >> 64, b & M, b >> 64);
        let p00 = a0 * b0;
        let p01 = a0 * b1;
        let p10 = a1 * b0;
        let p11 = a1 * b1;
        // Column sums, carrying by hand: each partial product fits 128 bits.
        let mid = (p00 >> 64) + (p01 & M) + (p10 & M);
        let lo = (p00 & M) | (mid << 64);
        let hi = p11 + (p01 >> 64) + (p10 >> 64) + (mid >> 64);
        W { hi, lo }
    }

    fn is_zero(self) -> bool {
        self.hi == 0 && self.lo == 0
    }

    fn cmp(self, o: W) -> Ordering {
        self.hi.cmp(&o.hi).then(self.lo.cmp(&o.lo))
    }

    /// `self + o`; the callers keep both below 2^255.
    fn add(self, o: W) -> W {
        let (lo, carry) = self.lo.overflowing_add(o.lo);
        W {
            hi: self.hi + o.hi + u128::from(carry),
            lo,
        }
    }

    /// `self - o`, for `self >= o`.
    fn sub(self, o: W) -> W {
        let (lo, borrow) = self.lo.overflowing_sub(o.lo);
        W {
            hi: self.hi - o.hi - u128::from(borrow),
            lo,
        }
    }

    fn shl1(self) -> W {
        W {
            hi: (self.hi << 1) | (self.lo >> 127),
            lo: self.lo << 1,
        }
    }

    fn shl(self, n: u32) -> W {
        match n {
            0 => self,
            1..=127 => W {
                hi: (self.hi << n) | (self.lo >> (128 - n)),
                lo: self.lo << n,
            },
            128..=255 => W {
                hi: self.lo << (n - 128),
                lo: 0,
            },
            _ => W::ZERO,
        }
    }

    fn bit(self, i: u32) -> bool {
        if i >= 128 {
            (self.hi >> (i - 128)) & 1 == 1
        } else {
            (self.lo >> i) & 1 == 1
        }
    }

    fn bits(self) -> u32 {
        if self.hi != 0 {
            256 - self.hi.leading_zeros()
        } else {
            128 - self.lo.leading_zeros()
        }
    }

    /// The quotient and remainder, by binary long division. The divisor is below 2^255.
    fn div_rem(self, d: W) -> (W, W) {
        let mut q = W::ZERO;
        let mut r = W::ZERO;
        for i in (0..self.bits()).rev() {
            r = r.shl1();
            if self.bit(i) {
                r.lo |= 1;
            }
            if r.cmp(d) != Ordering::Less {
                r = r.sub(d);
                if i >= 128 {
                    q.hi |= 1u128 << (i - 128);
                } else {
                    q.lo |= 1u128 << i;
                }
            }
        }
        (q, r)
    }

    /// The value as an `i128` magnitude (at most `i128::MAX`), if it fits.
    fn to_mag(self) -> Option<u128> {
        (self.hi == 0 && self.lo <= i128::MAX as u128).then_some(self.lo)
    }
}

/// A sign and a 256-bit magnitude.
#[derive(Clone, Copy)]
struct SW {
    neg: bool,
    mag: W,
}

impl SW {
    fn of(n: i128, m: u128) -> SW {
        SW {
            neg: n < 0,
            mag: W::mul(n.unsigned_abs(), m),
        }
    }

    fn add(self, o: SW) -> SW {
        if self.neg == o.neg {
            return SW {
                neg: self.neg,
                mag: self.mag.add(o.mag),
            };
        }
        match self.mag.cmp(o.mag) {
            Ordering::Less => SW {
                neg: o.neg,
                mag: o.mag.sub(self.mag),
            },
            _ => SW {
                neg: self.neg,
                mag: self.mag.sub(o.mag),
            },
        }
    }

    fn cmp(self, o: SW) -> Ordering {
        match (self.mag.is_zero(), o.mag.is_zero()) {
            (true, true) => return Ordering::Equal,
            (true, false) => {
                return if o.neg {
                    Ordering::Greater
                } else {
                    Ordering::Less
                };
            }
            (false, true) => {
                return if self.neg {
                    Ordering::Less
                } else {
                    Ordering::Greater
                };
            }
            (false, false) => {}
        }
        match (self.neg, o.neg) {
            (false, true) => Ordering::Greater,
            (true, false) => Ordering::Less,
            (false, false) => self.mag.cmp(o.mag),
            (true, true) => o.mag.cmp(self.mag),
        }
    }
}

fn gcd(mut a: u128, mut b: u128) -> u128 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

// ---- Rat ----

impl Rat {
    pub(crate) const ZERO: Rat = Rat { n: 0, d: 1 };

    /// An integer, if its magnitude is at most `i128::MAX`.
    pub(crate) fn int(n: i128) -> Option<Rat> {
        (n != i128::MIN).then_some(Rat { n, d: 1 })
    }

    pub(crate) fn from_i64(n: i64) -> Rat {
        Rat {
            n: i128::from(n),
            d: 1,
        }
    }

    /// `n / d` reduced; `None` when `d` is zero or a part does not fit.
    pub(crate) fn new(n: i128, d: i128) -> Option<Rat> {
        if d == 0 || n == i128::MIN || d == i128::MIN {
            return None;
        }
        let g = gcd(n.unsigned_abs(), d.unsigned_abs()).max(1);
        let g = i128::try_from(g).ok()?;
        let (n, d) = (n / g, d / g);
        Some(if d < 0 {
            Rat { n: -n, d: -d }
        } else {
            Rat { n, d }
        })
    }

    pub(crate) fn numer(self) -> i128 {
        self.n
    }

    pub(crate) fn denom(self) -> i128 {
        self.d
    }

    pub(crate) fn is_integer(self) -> bool {
        self.d == 1
    }

    pub(crate) fn neg(self) -> Rat {
        Rat {
            n: -self.n,
            d: self.d,
        }
    }

    pub(crate) fn abs(self) -> Rat {
        Rat {
            n: self.n.abs(),
            d: self.d,
        }
    }

    pub(crate) fn add(self, o: Rat) -> Result<Rat, Refused> {
        if self.n == 0 {
            return Ok(o);
        }
        if o.n == 0 {
            return Ok(self);
        }
        let (b, d) = (self.d.unsigned_abs(), o.d.unsigned_abs());
        let g = gcd(b, d);
        let (b1, d1) = (b / g, d / g);
        // t = a·d1 + c·b1, in 256 bits.
        let t = SW::of(self.n, d1).add(SW::of(o.n, b1));
        if t.mag.is_zero() {
            return Ok(Rat::ZERO);
        }
        // gcd(t, g) = gcd(g, t mod g)
        let (_, r) = t.mag.div_rem(W::from_u128(g));
        let g2 = gcd(g, r.lo);
        let (q, _) = t.mag.div_rem(W::from_u128(g2));
        let n = q.to_mag().ok_or(Refused::Overflow)?;
        let den = (g / g2)
            .checked_mul(b1)
            .and_then(|x| x.checked_mul(d1))
            .filter(|x| *x <= i128::MAX as u128)
            .ok_or(Refused::Overflow)?;
        let n = i128::try_from(n).map_err(|_| Refused::Overflow)?;
        let den = i128::try_from(den).map_err(|_| Refused::Overflow)?;
        Ok(Rat {
            n: if t.neg { -n } else { n },
            d: den,
        })
    }

    pub(crate) fn sub(self, o: Rat) -> Result<Rat, Refused> {
        self.add(o.neg())
    }

    pub(crate) fn mul(self, o: Rat) -> Result<Rat, Refused> {
        if self.n == 0 || o.n == 0 {
            return Ok(Rat::ZERO);
        }
        // Cross-reduce, so a product that fits is never refused for its unreduced form.
        let g1 = gcd(self.n.unsigned_abs(), o.d.unsigned_abs());
        let g2 = gcd(o.n.unsigned_abs(), self.d.unsigned_abs());
        let g1 = i128::try_from(g1).map_err(|_| Refused::Overflow)?;
        let g2 = i128::try_from(g2).map_err(|_| Refused::Overflow)?;
        let n = (self.n / g1)
            .checked_mul(o.n / g2)
            .ok_or(Refused::Overflow)?;
        let d = (self.d / g2)
            .checked_mul(o.d / g1)
            .ok_or(Refused::Overflow)?;
        if n == i128::MIN {
            return Err(Refused::Overflow);
        }
        Ok(Rat { n, d })
    }

    pub(crate) fn div(self, o: Rat) -> Result<Rat, Refused> {
        if o.n == 0 {
            return Err(Refused::DivisionByZero);
        }
        let inv = if o.n < 0 {
            Rat { n: -o.d, d: -o.n }
        } else {
            Rat { n: o.d, d: o.n }
        };
        self.mul(inv)
    }

    /// `self` to the integer power `e`.
    pub(crate) fn pow(self, e: i32) -> Result<Rat, Refused> {
        let base = if e < 0 {
            Rat { n: 1, d: 1 }.div(self)?
        } else {
            self
        };
        let mut out = Rat { n: 1, d: 1 };
        for _ in 0..e.unsigned_abs() {
            out = out.mul(base)?;
        }
        Ok(out)
    }

    pub(crate) fn cmp(self, o: Rat) -> Ordering {
        // Equal denominators (every integer) compare directly; the general case in 256 bits.
        if self.d == o.d {
            return self.n.cmp(&o.n);
        }
        SW::of(self.n, o.d.unsigned_abs()).cmp(SW::of(o.n, self.d.unsigned_abs()))
    }

    pub(crate) fn floor(self) -> Rat {
        Rat {
            n: self.n.div_euclid(self.d),
            d: 1,
        }
    }

    pub(crate) fn ceil(self) -> Rat {
        let f = self.n.div_euclid(self.d);
        Rat {
            n: f + i128::from(self.n.rem_euclid(self.d) != 0),
            d: 1,
        }
    }

    /// The nearest integer, halves away from zero.
    pub(crate) fn round_int(self) -> Rat {
        let m = self.n.unsigned_abs();
        let d = self.d.unsigned_abs();
        let (q, r) = (m / d, m % d);
        // 2r >= d without overflowing: r >= d - r.
        let up = r >= d - r;
        let q = i128::try_from(q + u128::from(up)).unwrap_or(i128::MAX);
        Rat {
            n: if self.n < 0 { -q } else { q },
            d: 1,
        }
    }

    /// `self` rounded to `digits` decimal places, halves away from zero (negative `digits`
    /// round to tens, hundreds, ...).
    pub(crate) fn round_to(self, digits: i32) -> Result<Rat, Refused> {
        let p = pow10(digits.unsigned_abs()).ok_or(Refused::Overflow)?;
        if digits >= 0 {
            self.mul(p)?.round_int().div(p)
        } else {
            self.div(p)?.round_int().mul(p)
        }
    }

    /// The integer value, if it is one and fits an `i64`.
    pub(crate) fn to_i64(self) -> Option<i64> {
        if self.d == 1 {
            i64::try_from(self.n).ok()
        } else {
            None
        }
    }

    /// The exact value of a finite binary64: `None` when it is not a finite number or needs more
    /// than an `i128` numerator or denominator.
    pub(crate) fn from_f64(x: f64) -> Option<Rat> {
        if !x.is_finite() {
            return None;
        }
        let bits = x.to_bits();
        let neg = bits >> 63 == 1;
        let exp = ((bits >> 52) & 0x7ff) as i32;
        let frac = bits & ((1u64 << 52) - 1);
        let (mut m, mut e) = if exp == 0 {
            (frac, -1074)
        } else {
            (frac | (1u64 << 52), exp - 1075)
        };
        if m == 0 {
            return Some(Rat::ZERO);
        }
        let z = m.trailing_zeros().min(63);
        m >>= z;
        e += z as i32;
        let m = i128::from(m);
        let r = if e >= 0 {
            // m < 2^53: the shifted value must stay under 2^127.
            if 128 - m.leading_zeros() + e.unsigned_abs() > 126 {
                return None;
            }
            Rat { n: m << e, d: 1 }
        } else {
            if -e > 126 {
                return None;
            }
            Rat {
                n: m,
                d: 1i128 << -e,
            }
        };
        Some(if neg { r.neg() } else { r })
    }

    /// The binary64 nearest to the value, ties to even; `None` when it is outside the binary64
    /// range (never, for an `i128` rational, but the conversion says so rather than assume).
    pub(crate) fn to_f64(self) -> Option<f64> {
        if self.n == 0 {
            return Some(0.0);
        }
        let a = W::from_u128(self.n.unsigned_abs());
        let b = W::from_u128(self.d.unsigned_abs());
        let (la, lb) = (a.bits() as i32, b.bits() as i32);
        // Scale so the quotient has 54 or 55 bits; the remainder is the sticky bit.
        let s = 54 - (la - lb);
        let (num, den) = if s >= 0 {
            (a.shl(s as u32), b)
        } else {
            (a, b.shl((-s) as u32))
        };
        let (q, r) = num.div_rem(den);
        let q = q.lo;
        let sticky = !r.is_zero();
        let drop = (128 - q.leading_zeros()) - 53;
        let mut m = q >> drop;
        let dropped = q & ((1u128 << drop) - 1);
        let half = 1u128 << (drop - 1);
        if dropped > half || (dropped == half && (sticky || m & 1 == 1)) {
            m += 1;
        }
        // value = m · 2^(drop - s); m <= 2^53, so the conversion and the scaling are exact.
        let e = i32::try_from(drop).ok()? - s;
        let scaled = (m as u64 as f64) * pow2(e)?;
        let scaled = if self.n < 0 { -scaled } else { scaled };
        scaled.is_finite().then_some(scaled)
    }

    /// A non-negative decimal: `int_digits` and an optional fraction, as digit strings.
    pub(crate) fn from_decimal(int_digits: &str, frac_digits: &str) -> Option<Rat> {
        let mut n: u128 = 0;
        for c in int_digits.bytes().chain(frac_digits.bytes()) {
            let digit = u128::from(c.checked_sub(b'0').filter(|d| *d <= 9)?);
            n = n.checked_mul(10)?.checked_add(digit)?;
        }
        let d = pow10(u32::try_from(frac_digits.len()).ok()?)?;
        if n > i128::MAX as u128 {
            return None;
        }
        Rat::new(i128::try_from(n).ok()?, d.numer())
    }
}

/// `10^k` as a rational integer, for `k <= 38`.
fn pow10(k: u32) -> Option<Rat> {
    let mut x: i128 = 1;
    for _ in 0..k {
        x = x.checked_mul(10)?;
    }
    Rat::int(x)
}

/// `2^e` as a finite normal binary64, built from its bits.
fn pow2(e: i32) -> Option<f64> {
    (-1022..=1023)
        .contains(&e)
        .then(|| f64::from_bits(((e + 1023) as u64) << 52))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(n: i128, d: i128) -> Rat {
        Rat::new(n, d).unwrap()
    }

    #[test]
    fn arithmetic_reduces_and_is_exact() {
        assert_eq!(r(1, 2).add(r(1, 3)).unwrap(), r(5, 6));
        assert_eq!(r(1, 10).add(r(2, 10)).unwrap(), r(3, 10));
        assert_eq!(r(1, 3).mul(r(3, 1)).unwrap(), r(1, 1));
        assert_eq!(r(1, 3).div(r(1, 6)).unwrap(), r(2, 1));
        assert_eq!(r(-1, 2).sub(r(1, 2)).unwrap(), r(-1, 1));
        assert_eq!(r(7, 2).floor(), r(3, 1));
        assert_eq!(r(-7, 2).floor(), r(-4, 1));
        assert_eq!(r(-7, 2).ceil(), r(-3, 1));
        assert_eq!(r(5, 2).round_int(), r(3, 1));
        assert_eq!(r(-5, 2).round_int(), r(-3, 1));
        assert_eq!(r(2, 3).pow(-2).unwrap(), r(9, 4));
    }

    #[test]
    fn a_sum_that_fits_is_not_refused_for_its_intermediates() {
        // (M - 1)/3 + 1/3 = M/3 needs a 256-bit intermediate numerator to reduce.
        let big = i128::MAX - 1;
        let a = r(big, 3);
        let b = r(1, 3);
        assert_eq!(a.add(b).unwrap(), r(i128::MAX, 3));
        // 1/M + 1/(M-1) has a denominator that does not fit.
        assert_eq!(
            r(1, i128::MAX).add(r(1, i128::MAX - 1)),
            Err(Refused::Overflow)
        );
        // Opposite signs cancel to something small.
        assert_eq!(a.sub(a).unwrap(), Rat::ZERO);
    }

    #[test]
    fn comparison_does_not_overflow() {
        assert_eq!(r(i128::MAX, 2).cmp(r(i128::MAX - 1, 2)), Ordering::Greater);
        assert_eq!(r(1, i128::MAX).cmp(r(1, i128::MAX - 1)), Ordering::Less);
        assert_eq!(r(-1, 3).cmp(r(-1, 2)), Ordering::Greater);
        assert_eq!(r(0, 1).cmp(r(-1, i128::MAX)), Ordering::Greater);
    }

    #[test]
    fn floats_convert_exactly_and_back() {
        for x in [0.0, 1.0, -2.5, 0.1, 1e10, 3.0e30, 5e-20, -123456.789] {
            let q = Rat::from_f64(x).unwrap();
            assert_eq!(q.to_f64().unwrap().to_bits(), x.to_bits(), "{x}");
        }
        assert!(Rat::from_f64(f64::NAN).is_none());
        assert!(Rat::from_f64(f64::INFINITY).is_none());
        assert!(Rat::from_f64(1e300).is_none());
        assert!(Rat::from_f64(1e-300).is_none());
    }

    #[test]
    fn division_rounds_to_nearest_even() {
        assert_eq!(
            r(1, 3).to_f64().unwrap().to_bits(),
            (1.0f64 / 3.0).to_bits()
        );
        assert_eq!(
            r(2, 3).to_f64().unwrap().to_bits(),
            (2.0f64 / 3.0).to_bits()
        );
        assert_eq!(r(1, 10).to_f64().unwrap().to_bits(), 0.1f64.to_bits());
        assert_eq!(
            r(-22, 7).to_f64().unwrap().to_bits(),
            (-22.0f64 / 7.0).to_bits()
        );
        // A tie: 2^53 + 1 is halfway between two doubles and rounds to the even 2^53.
        let tie = (1i128 << 53) + 1;
        assert_eq!(r(tie, 1).to_f64().unwrap(), 9_007_199_254_740_992.0);
        // 2^53 + 3 rounds up to the even neighbour 2^53 + 4.
        assert_eq!(r(tie + 2, 1).to_f64().unwrap(), 9_007_199_254_740_996.0);
    }

    #[test]
    fn decimals_are_exact() {
        assert_eq!(Rat::from_decimal("0", "1").unwrap(), r(1, 10));
        assert_eq!(Rat::from_decimal("12", "50").unwrap(), r(25, 2));
        assert!(Rat::from_decimal("1", &"0".repeat(40)).is_none());
    }
}

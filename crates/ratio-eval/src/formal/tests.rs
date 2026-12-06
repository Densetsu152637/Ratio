//! The `expr` evaluator against a reference: a naive big-integer rational written apart from
//! the evaluator's 256-bit one, random expressions and operands, the literal policy, the spans
//! and codes of errors, and the conversion to `Float` checked as "the nearest binary64".

#![allow(
    clippy::many_single_char_names,
    clippy::needless_pass_by_value,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap,
    clippy::cast_precision_loss,
    reason = "a reference implementation and a generator, written briefly"
)]

use std::cmp::Ordering;
use std::fmt::Write as _;

use super::expr::{
    Evaluated, Literals, Out, Policy, Stated, Want, charge_eval, charge_parse, eval, parse,
};
use super::operands::{Operand, OperandSet};
use super::rational::Rat;
use super::{Code, FormalError};

// ---- a reference big integer (magnitude in 32-bit limbs, little endian) ----

#[derive(Clone, Debug, PartialEq, Eq)]
struct Mag(Vec<u32>);

impl Mag {
    fn from_u128(mut x: u128) -> Mag {
        let mut v = Vec::new();
        while x != 0 {
            v.push(x as u32);
            x >>= 32;
        }
        Mag(v)
    }

    fn is_zero(&self) -> bool {
        self.0.is_empty()
    }

    fn trim(mut self) -> Mag {
        while self.0.last() == Some(&0) {
            self.0.pop();
        }
        self
    }

    fn cmp(&self, o: &Mag) -> Ordering {
        self.0
            .len()
            .cmp(&o.0.len())
            .then_with(|| self.0.iter().rev().cmp(o.0.iter().rev()))
    }

    fn add(&self, o: &Mag) -> Mag {
        let mut out = Vec::new();
        let mut carry = 0u64;
        for i in 0..self.0.len().max(o.0.len()) {
            let s = u64::from(*self.0.get(i).unwrap_or(&0))
                + u64::from(*o.0.get(i).unwrap_or(&0))
                + carry;
            out.push(s as u32);
            carry = s >> 32;
        }
        if carry != 0 {
            out.push(carry as u32);
        }
        Mag(out)
    }

    /// `self - o`, for `self >= o`.
    fn sub(&self, o: &Mag) -> Mag {
        let mut out = Vec::new();
        let mut borrow = 0i64;
        for i in 0..self.0.len() {
            let mut d = i64::from(self.0[i]) - i64::from(*o.0.get(i).unwrap_or(&0)) - borrow;
            borrow = i64::from(d < 0);
            if d < 0 {
                d += 1 << 32;
            }
            out.push(d as u32);
        }
        Mag(out).trim()
    }

    fn mul(&self, o: &Mag) -> Mag {
        let mut out = vec![0u32; self.0.len() + o.0.len() + 1];
        for (i, a) in self.0.iter().enumerate() {
            let mut carry = 0u64;
            for (j, b) in o.0.iter().enumerate() {
                let t = u64::from(*a) * u64::from(*b) + u64::from(out[i + j]) + carry;
                out[i + j] = t as u32;
                carry = t >> 32;
            }
            out[i + o.0.len()] = carry as u32;
        }
        Mag(out).trim()
    }

    fn bits(&self) -> usize {
        match self.0.last() {
            None => 0,
            Some(top) => self.0.len() * 32 - top.leading_zeros() as usize,
        }
    }

    fn bit(&self, i: usize) -> bool {
        self.0.get(i / 32).is_some_and(|w| (w >> (i % 32)) & 1 == 1)
    }

    fn shl1_or(&self, bit: bool) -> Mag {
        let mut out = Vec::with_capacity(self.0.len() + 1);
        let mut carry = u32::from(bit);
        for w in &self.0 {
            out.push((w << 1) | carry);
            carry = w >> 31;
        }
        if carry != 0 {
            out.push(carry);
        }
        Mag(out)
    }

    /// Binary long division.
    fn divrem(&self, d: &Mag) -> (Mag, Mag) {
        let mut q = vec![0u32; self.0.len()];
        let mut r = Mag(Vec::new());
        for i in (0..self.bits()).rev() {
            r = r.shl1_or(self.bit(i));
            if r.cmp(d) != Ordering::Less {
                r = r.sub(d);
                q[i / 32] |= 1 << (i % 32);
            }
        }
        (Mag(q).trim(), r)
    }

    fn gcd(&self, o: &Mag) -> Mag {
        let (mut a, mut b) = (self.clone(), o.clone());
        while !b.is_zero() {
            let (_, r) = a.divrem(&b);
            (a, b) = (b, r);
        }
        a
    }

    fn pow2(n: usize) -> Mag {
        let mut v = vec![0u32; n / 32];
        v.push(1 << (n % 32));
        Mag(v)
    }

    fn fits_i128(&self) -> bool {
        self.cmp(&Mag::from_u128(i128::MAX as u128)) != Ordering::Greater
    }
}

/// A signed reference rational, reduced.
#[derive(Clone, Debug)]
struct Q {
    neg: bool,
    n: Mag,
    d: Mag,
}

impl Q {
    fn make(neg: bool, n: Mag, d: Mag) -> Q {
        if n.is_zero() {
            return Q {
                neg: false,
                n,
                d: Mag::from_u128(1),
            };
        }
        let g = n.gcd(&d);
        Q {
            neg,
            n: n.divrem(&g).0,
            d: d.divrem(&g).0,
        }
    }

    fn int(x: i128) -> Q {
        Q::make(x < 0, Mag::from_u128(x.unsigned_abs()), Mag::from_u128(1))
    }

    fn of(r: Rat) -> Q {
        Q::make(
            r.numer() < 0,
            Mag::from_u128(r.numer().unsigned_abs()),
            Mag::from_u128(r.denom().unsigned_abs()),
        )
    }

    /// Whether both parts are within the evaluator's range.
    fn fits(&self) -> bool {
        self.n.fits_i128() && self.d.fits_i128()
    }

    fn neg(&self) -> Q {
        Q::make(!self.neg, self.n.clone(), self.d.clone())
    }

    fn add(&self, o: &Q) -> Q {
        let a = self.n.mul(&o.d);
        let b = o.n.mul(&self.d);
        let d = self.d.mul(&o.d);
        if self.neg == o.neg {
            return Q::make(self.neg, a.add(&b), d);
        }
        match a.cmp(&b) {
            Ordering::Less => Q::make(o.neg, b.sub(&a), d),
            _ => Q::make(self.neg, a.sub(&b), d),
        }
    }

    fn mul(&self, o: &Q) -> Q {
        Q::make(self.neg != o.neg, self.n.mul(&o.n), self.d.mul(&o.d))
    }

    fn recip(&self) -> Option<Q> {
        (!self.n.is_zero()).then(|| Q {
            neg: self.neg,
            n: self.d.clone(),
            d: self.n.clone(),
        })
    }

    fn cmp(&self, o: &Q) -> Ordering {
        let s = self.add(&o.neg());
        if s.n.is_zero() {
            Ordering::Equal
        } else if s.neg {
            Ordering::Less
        } else {
            Ordering::Greater
        }
    }

    /// The floor, as a rational integer.
    fn floor(&self) -> Q {
        let (q, r) = self.n.divrem(&self.d);
        let one = Mag::from_u128(1);
        if self.neg {
            let q = if r.is_zero() { q } else { q.add(&one) };
            Q::make(true, q, one)
        } else {
            Q::make(false, q, one)
        }
    }

    fn ceil(&self) -> Q {
        self.neg().floor().neg()
    }

    /// The binary64 `m · 2^e` as a rational.
    fn dyadic(neg: bool, m: u64, e: i32) -> Q {
        let m = Mag::from_u128(u128::from(m));
        if e >= 0 {
            Q::make(neg, m.mul(&Mag::pow2(e as usize)), Mag::from_u128(1))
        } else {
            Q::make(neg, m, Mag::pow2(e.unsigned_abs() as usize))
        }
    }

    fn abs_diff_cmp(&self, a: &Q, b: &Q) -> Ordering {
        let abs = |x: &Q| {
            let d = self.add(&x.neg());
            Q { neg: false, ..d }
        };
        abs(a).cmp(&abs(b))
    }
}

// ---- a deterministic generator ----

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    fn bits(&mut self, n: u32) -> u128 {
        let x = (u128::from(self.next()) << 64) | u128::from(self.next());
        if n >= 128 { x } else { x & ((1u128 << n) - 1) }
    }
}

/// A random rational; now and then a big one, so that products and sums overflow.
fn random_rat(rng: &mut Rng) -> Rat {
    let width = match rng.below(10) {
        0 => 120,
        1 => 64,
        2..=4 => 20,
        _ => 6,
    };
    let n = i128::try_from(rng.bits(width)).unwrap_or(1);
    let d = i128::try_from(rng.bits(width.min(60)) | 1).unwrap_or(1);
    let n = if rng.below(3) == 0 { -n } else { n };
    Rat::new(n, d).unwrap_or(Rat::ZERO)
}

#[derive(Clone, Debug)]
enum Expr {
    Lit(u64, u32),
    Name(usize),
    Neg(Box<Expr>),
    Bin(char, Box<Expr>, Box<Expr>),
    Call(&'static str, Vec<Expr>),
    Pow(Box<Expr>, u32),
    If(Box<Expr>, Box<Expr>, Box<Expr>, Ordering),
}

const NAMES: [&str; 4] = ["a", "b", "c", "d"];

fn random_expr(rng: &mut Rng, depth: u32) -> Expr {
    if depth == 0 || rng.below(5) == 0 {
        return if rng.below(3) == 0 {
            Expr::Lit(rng.below(2000), rng.below(3) as u32)
        } else {
            Expr::Name(rng.below(4) as usize)
        };
    }
    let sub = |r: &mut Rng| Box::new(random_expr(r, depth - 1));
    match rng.below(14) {
        0 => Expr::Neg(sub(rng)),
        1..=3 => Expr::Bin('+', sub(rng), sub(rng)),
        4 | 5 => Expr::Bin('-', sub(rng), sub(rng)),
        6..=8 => Expr::Bin('*', sub(rng), sub(rng)),
        9 | 10 => Expr::Bin('/', sub(rng), sub(rng)),
        11 => {
            let f = ["abs", "floor", "ceil"][rng.below(3) as usize];
            Expr::Call(f, vec![*sub(rng)])
        }
        12 => {
            let f = ["min", "max"][rng.below(2) as usize];
            Expr::Call(f, vec![*sub(rng), *sub(rng)])
        }
        _ => {
            if rng.below(2) == 0 {
                Expr::Pow(sub(rng), rng.below(6) as u32)
            } else {
                let order =
                    [Ordering::Less, Ordering::Equal, Ordering::Greater][rng.below(3) as usize];
                Expr::If(sub(rng), sub(rng), sub(rng), order)
            }
        }
    }
}

fn show(e: &Expr, out: &mut String) {
    match e {
        Expr::Lit(n, frac) => {
            if *frac == 0 {
                write!(out, "{n}").unwrap();
            } else {
                // n / 10^frac, written as a decimal.
                let s = format!("{n:0>width$}", width = *frac as usize + 1);
                let (i, f) = s.split_at(s.len() - *frac as usize);
                write!(out, "{i}.{f}").unwrap();
            }
        }
        Expr::Name(i) => out.push_str(NAMES[*i]),
        Expr::Neg(x) => {
            out.push_str("(-");
            show(x, out);
            out.push(')');
        }
        Expr::Bin(op, a, b) => {
            out.push('(');
            show(a, out);
            write!(out, " {op} ").unwrap();
            show(b, out);
            out.push(')');
        }
        Expr::Call(f, args) => {
            out.push_str(f);
            out.push('(');
            for (i, a) in args.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                show(a, out);
            }
            out.push(')');
        }
        Expr::Pow(x, k) => {
            out.push('(');
            show(x, out);
            write!(out, " ^ {k})").unwrap();
        }
        Expr::If(a, b, c, order) => {
            // `if a < b then c else 0`-style: the comparison chosen by `order`.
            let (cmp, other) = match order {
                Ordering::Less => ("<", c),
                Ordering::Equal => ("==", c),
                Ordering::Greater => (">", c),
            };
            out.push_str("(if ");
            show(a, out);
            write!(out, " {cmp} ").unwrap();
            show(b, out);
            out.push_str(" then ");
            show(other, out);
            out.push_str(" else ");
            show(b, out);
            out.push(')');
        }
    }
}

fn names_in(e: &Expr, out: &mut Vec<usize>) {
    match e {
        Expr::Lit(..) => {}
        Expr::Name(i) => out.push(*i),
        Expr::Neg(x) | Expr::Pow(x, _) => names_in(x, out),
        Expr::Bin(_, a, b) => {
            names_in(a, out);
            names_in(b, out);
        }
        Expr::Call(_, args) => args.iter().for_each(|a| names_in(a, out)),
        Expr::If(a, b, c, _) => {
            names_in(a, out);
            names_in(b, out);
            names_in(c, out);
            names_in(b, out);
        }
    }
}

/// The reference's value: `None` where a part leaves the range or a division is by zero.
fn reference(e: &Expr, vars: &[Q]) -> Option<Q> {
    let ok = |q: Q| q.fits().then_some(q);
    match e {
        Expr::Lit(n, frac) => {
            let mut d = Mag::from_u128(1);
            for _ in 0..*frac {
                d = d.mul(&Mag::from_u128(10));
            }
            ok(Q::make(false, Mag::from_u128(u128::from(*n)), d))
        }
        Expr::Name(i) => Some(vars[*i].clone()),
        Expr::Neg(x) => Some(reference(x, vars)?.neg()),
        Expr::Bin(op, a, b) => {
            let (x, y) = (reference(a, vars)?, reference(b, vars)?);
            ok(match op {
                '+' => x.add(&y),
                '-' => x.add(&y.neg()),
                '*' => x.mul(&y),
                _ => x.mul(&y.recip()?),
            })
        }
        Expr::Call(f, args) => {
            let xs: Option<Vec<Q>> = args.iter().map(|a| reference(a, vars)).collect();
            let xs = xs?;
            ok(match *f {
                "abs" => Q {
                    neg: false,
                    ..xs[0].clone()
                },
                "floor" => xs[0].floor(),
                "ceil" => xs[0].ceil(),
                "min" => {
                    if xs[1].cmp(&xs[0]) == Ordering::Less {
                        xs[1].clone()
                    } else {
                        xs[0].clone()
                    }
                }
                _ => {
                    if xs[1].cmp(&xs[0]) == Ordering::Greater {
                        xs[1].clone()
                    } else {
                        xs[0].clone()
                    }
                }
            })
        }
        Expr::Pow(x, k) => {
            let base = reference(x, vars)?;
            let mut out = Q::int(1);
            for _ in 0..*k {
                out = ok(out.mul(&base))?;
            }
            Some(out)
        }
        Expr::If(a, b, c, order) => {
            let (x, y) = (reference(a, vars)?, reference(b, vars)?);
            if x.cmp(&y) == *order {
                reference(c, vars)
            } else {
                Some(y)
            }
        }
    }
}

fn set_of(vars: &[Rat]) -> OperandSet {
    OperandSet::of(
        NAMES
            .iter()
            .zip(vars)
            .map(|(n, v)| (*n, Operand::Num(*v)))
            .collect(),
    )
}

/// The binary64 nearest to `q`, by exact comparison with its neighbours.
fn is_nearest(q: &Q, f: f64) -> bool {
    if f == 0.0 {
        return q.n.is_zero();
    }
    let bits = f.to_bits();
    let neg = bits >> 63 == 1;
    let as_q = |b: u64| {
        let exp = ((b >> 52) & 0x7ff) as i32;
        let frac = b & ((1u64 << 52) - 1);
        if exp == 0 {
            Q::dyadic(neg, frac, -1074)
        } else {
            Q::dyadic(neg, frac | (1u64 << 52), exp - 1075)
        }
    };
    let here = as_q(bits);
    let (lo, hi) = (as_q(bits - 1), as_q(bits + 1));
    // |q - here| <= |q - neighbour|, and on a tie the mantissa of `here` is even.
    for other in [&lo, &hi] {
        match q.abs_diff_cmp(&here, other) {
            Ordering::Greater => return false,
            Ordering::Equal if bits & 1 == 1 => return false,
            _ => {}
        }
    }
    true
}

#[test]
fn the_evaluator_equals_a_reference_over_random_expressions() {
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let (mut agreed, mut overflowed) = (0u32, 0u32);
    for case in 0..10_000 {
        let e = random_expr(&mut rng, 5);
        let mut used = Vec::new();
        names_in(&e, &mut used);
        if used.is_empty() {
            continue;
        }
        let vars: Vec<Rat> = (0..4).map(|_| random_rat(&mut rng)).collect();
        let mut text = String::new();
        show(&e, &mut text);
        let set = set_of(&vars);
        let parsed = parse(&text, &set, &Policy::program())
            .unwrap_or_else(|errs| panic!("case {case}: `{text}` did not parse: {errs:?}"));
        let want = reference(&e, &vars.iter().map(|r| Q::of(*r)).collect::<Vec<_>>());
        match (eval(&parsed, &set, Want::Float), want) {
            (
                Ok(Evaluated {
                    value: Out::Float(f),
                    exact,
                }),
                Some(q),
            ) => {
                assert!(
                    is_nearest(&q, f),
                    "case {case}: `{text}`: {f} is not nearest"
                );
                let exact = exact.expect("an exact rational");
                assert!(
                    Q::of(exact).cmp(&q) == Ordering::Equal,
                    "case {case}: `{text}`"
                );
                agreed += 1;
            }
            (Err(errs), None) => {
                assert!(
                    errs.iter().all(|e| e.code == Code::Evaluation),
                    "case {case}: `{text}`: {errs:?}"
                );
                overflowed += 1;
            }
            (got, want) => panic!(
                "case {case}: `{text}` over {vars:?}: evaluator {got:?}, reference {:?}",
                want.map(|q| (q.neg, q.n, q.d))
            ),
        }
    }
    // Both outcomes are exercised, not just one.
    assert!(agreed > 2_000, "{agreed} agreed");
    assert!(overflowed > 200, "{overflowed} overflowed");
}

#[test]
fn rational_arithmetic_agrees_with_the_reference_at_the_edges() {
    let mut rng = Rng(0x1234_5678_9abc_def1);
    for _ in 0..20_000 {
        let (a, b) = (random_rat(&mut rng), random_rat(&mut rng));
        let (qa, qb) = (Q::of(a), Q::of(b));
        let check = |got: Result<Rat, _>, want: Q, op: &str| match got {
            Ok(r) => assert!(
                want.fits() && Q::of(r).cmp(&want) == Ordering::Equal,
                "{a:?} {op} {b:?} = {r:?}, reference {want:?}"
            ),
            Err(_) => assert!(!want.fits(), "{a:?} {op} {b:?} refused, reference {want:?}"),
        };
        check(a.add(b), qa.add(&qb), "+");
        check(a.sub(b), qa.add(&qb.neg()), "-");
        check(a.mul(b), qa.mul(&qb), "*");
        if let Some(inv) = qb.recip() {
            check(a.div(b), qa.mul(&inv), "/");
        }
        assert_eq!(a.cmp(b), qa.cmp(&qb), "{a:?} cmp {b:?}");
    }
}

#[test]
fn a_conversion_to_float_is_the_nearest_binary64() {
    let mut rng = Rng(0xdead_beef_cafe_f00d);
    for _ in 0..20_000 {
        let r = random_rat(&mut rng);
        let f = r.to_f64().expect("in range");
        assert!(is_nearest(&Q::of(r), f), "{r:?} gave {f}");
    }
    // Small parts: hardware division is correctly rounded, and must agree.
    for _ in 0..20_000 {
        let n = (rng.bits(52) as i128) - (1 << 51);
        let d = (rng.bits(52) | 1) as i128;
        let r = Rat::new(n, d).unwrap();
        assert_eq!(
            r.to_f64().unwrap().to_bits(),
            (n as f64 / d as f64).to_bits(),
            "{n}/{d}"
        );
    }
}

#[test]
fn a_float_converts_to_a_rational_and_back_exactly() {
    let mut rng = Rng(77);
    for _ in 0..20_000 {
        let f = f64::from_bits(rng.next());
        match Rat::from_f64(f) {
            Some(r) => assert_eq!(
                r.to_f64().unwrap().to_bits(),
                f.to_bits() & !(u64::from(f == 0.0) << 63),
                "{f}"
            ),
            // Every double between 2^-60 and 2^70 has parts that fit.
            None => assert!(
                !f.is_finite() || f.abs() > 2f64.powi(70) || f.abs() < 2f64.powi(-60),
                "{f}"
            ),
        }
    }
}

// ---- parse, policy and errors ----

fn nums(items: &[(&str, i64)]) -> OperandSet {
    OperandSet::of(
        items
            .iter()
            .map(|(n, v)| (*n, Operand::Num(Rat::from_i64(*v))))
            .collect(),
    )
}

fn codes(r: Result<impl std::fmt::Debug, Vec<FormalError>>) -> Vec<&'static str> {
    r.expect_err("an error")
        .iter()
        .map(|e| e.code.name())
        .collect()
}

fn stated(literals: Literals, consts: &[f64]) -> Policy {
    Policy {
        stated: Some(Stated {
            literals,
            consts: consts.to_vec(),
        }),
        max_chars: 4_000,
    }
}

#[test]
fn the_literal_policy_governs_a_models_numbers() {
    let set = nums(&[("x", 1)]);
    let ok = |p: &Policy, o: &str| parse(o, &set, p).is_ok();
    let small = stated(Literals::Small, &[]);
    for o in [
        "x + 0", "x * 10", "x + 100", "x / 1000", "x + 7.0", "x + 07",
    ] {
        assert!(ok(&small, o), "{o}");
    }
    for o in ["x * 1.07", "x + 11", "x + 101", "x + 999", "x * 0.5"] {
        assert_eq!(codes(parse(o, &set, &small)), ["stated_literal"], "{o}");
    }
    assert!(ok(&stated(Literals::Small, &[1.07]), "x * 1.07"));
    assert!(ok(&stated(Literals::Listed, &[1.07]), "x * 1.07"));
    assert!(!ok(&stated(Literals::Listed, &[1.07]), "x * 2"));
    assert!(!ok(&stated(Literals::Listed, &[]), "x + 0"));
    assert!(!ok(&stated(Literals::Nothing, &[2.0]), "x * 2"));
    assert!(!ok(&stated(Literals::Nothing, &[]), "x + 1"));
    // `true` and `false` are refused under every policy; the program's own object may write them.
    for literals in [Literals::Small, Literals::Listed, Literals::Nothing] {
        let p = stated(literals, &[]);
        assert_eq!(
            codes(parse("x > 0 and true", &set, &p)).first(),
            Some(&"stated_literal")
        );
        assert!(codes(parse("false", &set, &p)).contains(&"stated_literal"));
    }
    assert!(parse("x > 0 and true", &set, &Policy::program()).is_ok());
    assert!(parse("x * 1.07", &set, &Policy::program()).is_ok());
}

#[test]
fn errors_name_their_code_and_span() {
    let set = nums(&[("x", 1), ("y", 2)]);
    let p = Policy::program();
    let one = |o: &str| {
        let e = parse(o, &set, &p).expect_err(o);
        (e[0].code.name(), e[0].start, e[0].end, e[0].name.clone())
    };
    assert_eq!(
        one("x + zz"),
        ("unknown_name", Some(4), Some(6), Some("zz".into()))
    );
    assert_eq!(
        one("sqrt(x)"),
        ("unknown_function", Some(0), Some(7), Some("sqrt".into()))
    );
    assert_eq!(one("x +"), ("syntax", Some(3), Some(3), None));
    assert_eq!(one("x $ y").0, "syntax");
    assert_eq!(one("1.").0, "syntax");
    assert_eq!(one("x y").0, "syntax");
    assert_eq!(one("1 + 1").0, "no_operand");
    assert_eq!(one("x + (y > 1)").0, "operand_type");
    assert_eq!(one("abs(x, y)").0, "operand_type");
    assert_eq!(one("if x then 1 else 2").0, "operand_type");
    assert_eq!(one("not x").0, "operand_type");
    assert_eq!(one("x < y < 3").0, "syntax");
    assert_eq!(one("--x").0, "syntax");
    assert_eq!(one("not not x").0, "syntax");
    // Every error found is reported, up to a bound.
    let all = parse("a + b + c", &set, &p).expect_err("three unknown names");
    assert_eq!(all.len(), 3);
    // Offsets count characters, not bytes.
    let e = parse("\u{3b1} + x", &set, &p).expect_err("a Greek letter");
    assert_eq!((e[0].code.name(), e[0].start), ("syntax", Some(0)));
}

#[test]
fn bounds_are_the_stated_ones() {
    let set = nums(&[("x", 1)]);
    let p = Policy::program();
    let sum = |terms: usize| {
        // `terms` numbers and `terms - 1` plus signs: `2 * terms - 1` nodes.
        let mut s = String::from("x");
        for _ in 1..terms {
            s.push_str("+x");
        }
        s
    };
    assert!(parse(&sum(256), &set, &p).is_ok(), "511 nodes");
    // 512 nodes: one more `-` makes 512, two make 513.
    let at = format!("-{}", sum(256));
    assert!(parse(&at, &set, &p).is_ok(), "512 nodes");
    assert_eq!(codes(parse(&sum(257), &set, &p)), ["too_large"]);
    let nest = |n: usize| format!("{}x{}", "(".repeat(n), ")".repeat(n));
    assert!(parse(&nest(63), &set, &p).is_ok(), "64 deep");
    assert_eq!(codes(parse(&nest(64), &set, &p)), ["too_large"]);
    let spaces = |n: usize| format!("x{}", " ".repeat(n));
    assert!(parse(&spaces(3_999), &set, &p).is_ok(), "4,000 characters");
    assert_eq!(codes(parse(&spaces(4_000), &set, &p)), ["too_large"]);
    // A model's bound is its own: `max_chars`.
    let tight = Policy {
        stated: None,
        max_chars: 5,
    };
    assert!(parse("x + x", &set, &tight).is_ok());
    assert_eq!(codes(parse("x + x ", &set, &tight)), ["too_large"]);
}

#[test]
fn used_lists_names_in_first_use_order() {
    let set = nums(&[("a", 1), ("b", 2), ("c", 3)]);
    let p = parse(
        "c * a + c - (if a > 0 then b else 1)",
        &set,
        &Policy::program(),
    )
    .unwrap();
    assert_eq!(p.used(), ["c", "a", "b"]);
}

#[test]
fn charges_are_by_bytes_and_nodes() {
    assert_eq!(charge_parse(0), 1);
    assert_eq!(charge_parse(16), 2);
    assert_eq!(charge_parse(17), 3);
    let set = OperandSet::of(vec![("xs", Operand::List(vec![Rat::from_i64(1); 10]))]);
    let p = parse("sum(xs)", &set, &Policy::program()).unwrap();
    // `sum(xs)` is two nodes (a name and a call); 4 per node, plus the 10 elements.
    assert_eq!(p.nodes(), 2);
    assert_eq!(charge_eval(&p), 4 * 2 + 10);
    // Each call reads its whole list: three calls over ten elements read thirty.
    let p = parse("sum(xs) + mean(xs) + count(xs)", &set, &Policy::program()).unwrap();
    assert_eq!(charge_eval(&p), 4 * 8 + 30);
    // A list the object never reads costs nothing to evaluate.
    let p = parse(
        "xs_unused + 1",
        &OperandSet::of(vec![
            ("xs_unused", Operand::Num(Rat::ZERO)),
            ("ys", Operand::List(vec![Rat::ZERO; 5])),
        ]),
        &Policy::program(),
    )
    .unwrap();
    assert_eq!(charge_eval(&p), 4 * 3);
}

#[test]
fn division_by_zero_and_overflow_are_evaluation_errors() {
    let set = nums(&[("x", 0), ("big", i64::MAX)]);
    let p = Policy::program();
    let run = |o: &str| {
        let parsed = parse(&format!("x * 0 + ({o})"), &set, &p).unwrap();
        eval(&parsed, &set, Want::Float).map(|r| r.value)
    };
    for o in [
        "1 / x",
        "x ^ -1",
        "big * big * big",
        "big ^ 3 ^ 1",
        "2 ^ 65",
        "2 ^ 0.5",
        "10 ^ 39 + x",
    ] {
        let e = run(o).expect_err(o);
        assert_eq!(e[0].code, Code::Evaluation, "{o}");
    }
}

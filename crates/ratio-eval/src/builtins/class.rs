//! Cost classes and the sizes a charge is computed from.

use std::fmt::Debug;

/// A pure built-in's cost class.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    /// `w = 1`.
    Const,
    /// `w = ⌈log2(n + 1)⌉`.
    Log,
    /// `w = n · ⌈log2(n + 1)⌉`.
    NLogN,
    /// `w = n₁ · n₂ + c₁ + c₂`.
    Product,
    /// `w = m`, the output size the arguments fix.
    Output,
    /// `w = n + m`; the output part is debited on return.
    Linear,
}

impl Class {
    /// The class's name as the built-in table and diagnostics write it.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Class::Const => "const",
            Class::Log => "log",
            Class::NLogN => "nlogn",
            Class::Product => "product",
            Class::Output => "output",
            Class::Linear => "linear",
        }
    }
}

/// The input sizes a charge is computed from: `n` (the input size, or `n₁`), `n2` and `c`
/// for `product`, and the output size `m` for `output`; and the bytes of working memory
/// charged to the heap before the built-in runs.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Sizes {
    /// The input size, or the first input's size (`n₁`).
    pub n: u64,
    /// The second input's size (`n₂`), for `product`.
    pub n2: u64,
    /// The count `product` multiplies by.
    pub c: u64,
    /// The output size.
    pub m: u64,
    /// The bytes of working memory charged to the heap before the built-in runs.
    pub scratch: u64,
}

impl Sizes {
    pub(super) fn n(n: u64) -> Sizes {
        Sizes {
            n,
            ..Sizes::default()
        }
    }
}

/// The work charged before running.
pub(crate) fn pre_work(class: Class, s: Sizes) -> u64 {
    match class {
        Class::Const => 1,
        // A map's key comparisons walk the key: `n2` is its weight (0 when there is none).
        Class::Log => crate::ops::log_work(s.n).saturating_mul(s.n2.max(1)),
        // A comparison walks the values it compares: built-ins that compare whole elements give
        // their weight in `n2`, and the charge is that weight times `⌈log2(n + 1)⌉`.
        Class::NLogN => s.n.max(s.n2).saturating_mul(crate::ops::log_work(s.n)),
        Class::Product => s.n.saturating_mul(s.n2).saturating_add(s.c),
        Class::Output => s.m,
        Class::Linear => s.n,
    }
}

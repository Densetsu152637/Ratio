//! The sizing functions of the table, and the size of a built-in's output.

use crate::ops::size;
use crate::value::{Repr, Value};

use super::builtin::Args;
use super::class::Sizes;

// ---- sizing ----

pub(super) fn sz(args: &Args, i: usize) -> u64 {
    args.get(i).and_then(Option::as_ref).map_or(0, size)
}

pub(super) fn weight(args: &Args, i: usize) -> u64 {
    args.get(i)
        .and_then(Option::as_ref)
        .map_or(0, Value::weight)
}

pub(super) fn s_none(_: &Args) -> Sizes {
    Sizes::default()
}
pub(super) fn s_first(a: &Args) -> Sizes {
    Sizes::n(sz(a, 0))
}
/// The quote resolver's working memory (both forms of the largest haystack); its steps are
/// charged by the task that asks for it, before it asks.
pub(super) fn s_resolve_quotes(a: &Args) -> Sizes {
    Sizes {
        scratch: crate::model::quote_scratch(a),
        ..Sizes::default()
    }
}
pub(super) fn s_two(a: &Args) -> Sizes {
    Sizes::n(sz(a, 0).saturating_add(sz(a, 1)))
}
/// The number of sections of a prompt (`model.prioritize`'s size).
pub(super) fn s_sections(a: &Args) -> Sizes {
    Sizes::n(match a.first().and_then(Option::as_ref).map(|v| &v.repr) {
        Some(Repr::Prompt(p)) => p.sections.len() as u64,
        _ => 0,
    })
}
pub(super) fn s_weight_first(a: &Args) -> Sizes {
    Sizes::n(weight(a, 0))
}
pub(super) fn s_weight_two(a: &Args) -> Sizes {
    Sizes::n(weight(a, 0).saturating_add(weight(a, 1)))
}
/// A map lookup or update: the entries, and the weight of the key every comparison walks.
pub(super) fn s_map_key(a: &Args) -> Sizes {
    Sizes {
        n: sz(a, 0),
        n2: weight(a, 1),
        ..Sizes::default()
    }
}
pub(super) fn s_three(a: &Args) -> Sizes {
    Sizes::n(sz(a, 0).saturating_add(sz(a, 1)).saturating_add(sz(a, 2)))
}
pub(super) fn s_first_third(a: &Args) -> Sizes {
    Sizes::n(sz(a, 0).saturating_add(sz(a, 2)))
}
pub(super) fn s_join(a: &Args) -> Sizes {
    Sizes::n(weight(a, 0).saturating_add(sz(a, 1)))
}
/// `text.repeat`: the output is `|s| · n` characters, fixed by the arguments. A count that is
/// negative, or a result that would overflow or pass 16 MiB, is charged nothing here: the
/// built-in refuses it (`Invalid`) before allocating anything.
pub(super) fn s_repeat(a: &Args) -> Sizes {
    let s = a.first().and_then(Option::as_ref);
    let count = a.get(1).and_then(Option::as_ref).and_then(Value::as_int);
    let (Some(s), Some(count)) = (s, count) else {
        return Sizes::default();
    };
    let Ok(count) = u64::try_from(count) else {
        return Sizes::default();
    };
    let bytes = s.as_text().map_or(0, str::len) as u64;
    match bytes.checked_mul(count) {
        Some(total) if total <= crate::value::MAX_STR_BYTES as u64 => Sizes {
            m: size(s).saturating_mul(count),
            ..Sizes::default()
        },
        _ => Sizes::default(),
    }
}
/// `text.similarity`: the product of the lengths plus both, and two rows of counts over the
/// shorter text with its characters as working memory.
pub(super) fn s_product(a: &Args) -> Sizes {
    let (n1, n2) = (sz(a, 0), sz(a, 1));
    Sizes {
        n: n1,
        n2,
        c: n1.saturating_add(n2),
        m: 0,
        scratch: n1
            .min(n2)
            .saturating_add(1)
            .saturating_mul(SIMILARITY_CELL_BYTES),
    }
}

/// The working memory per character of the shorter text in `text.similarity`: the character
/// and a count in each of two rows.
const SIMILARITY_CELL_BYTES: u64 = 4 + 2 * 8;

/// The output size of a `linear` built-in's result.
pub(crate) fn output_size(v: &Value) -> u64 {
    match &v.repr {
        Repr::Tuple(_) | Repr::Json(_) => v.weight(),
        // A `Result<[T]>` (`either.sequence`, `traverse`) is as big as the list it holds.
        Repr::VariantP(vd) => match &vd.payload.repr {
            Repr::Record(r) => r.items.first().map_or(1, size),
            _ => 1,
        },
        _ => size(v),
    }
}

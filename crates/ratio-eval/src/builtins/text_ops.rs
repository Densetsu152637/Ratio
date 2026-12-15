//! The `text` built-ins of the first stages.

use crate::error::{Kind, RtError, raise};
use crate::labels::Labels;
use crate::machine::Cx;
use crate::value::{Repr, Value};

use super::builtin::Args;
use super::helpers::{arg, int, list, new_text, opt, text};

// ---- text ----

pub(super) fn text_len(cx: &mut Cx<'_>, args: &Args) -> Result<Value, RtError> {
    let s = arg(cx, args, 0)?;
    match &s.repr {
        Repr::Str(t) => {
            Ok(Value::int(i64::try_from(t.chars()).unwrap_or(i64::MAX)).with_labels(s.labels))
        }
        _ => Err(raise(
            cx.p,
            Kind::Invalid,
            "expected text",
            s.labels,
            cx.loc,
        )),
    }
}

pub(super) fn text_upper(cx: &mut Cx<'_>, args: &Args) -> Result<Value, RtError> {
    let s = arg(cx, args, 0)?;
    let t = text(cx, s)?;
    // An upper-cased text can be longer than its source (`ß` is `SS`): its size is checked
    // before it is built.
    let size: usize = t
        .chars()
        .map(|c| c.to_uppercase().map(char::len_utf8).sum::<usize>())
        .sum();
    cx.work += 2 * size as u64 + 1;
    if size > crate::value::MAX_STR_BYTES {
        return Err(raise(
            cx.p,
            Kind::Invalid,
            "the upper-cased text is longer than 16 MiB",
            s.labels,
            cx.loc,
        ));
    }
    new_text(cx, t.to_uppercase(), s.labels)
}

pub(super) fn text_trim(cx: &mut Cx<'_>, args: &Args) -> Result<Value, RtError> {
    let s = arg(cx, args, 0)?;
    let t = text(cx, s)?;
    cx.work += 2 * t.len() as u64 + 1;
    new_text(cx, t.trim().to_owned(), s.labels)
}

pub(super) fn text_contains(cx: &mut Cx<'_>, args: &Args) -> Result<Value, RtError> {
    let (s, part) = (arg(cx, args, 0)?, arg(cx, args, 1)?);
    let (t, p) = (text(cx, s)?, text(cx, part)?);
    cx.work += (t.len() + p.len()) as u64 + 1;
    Ok(Value::bool(t.contains(p)).with_labels(s.labels | part.labels))
}

pub(super) fn text_split_once(cx: &mut Cx<'_>, args: &Args) -> Result<Value, RtError> {
    let (s, sep) = (arg(cx, args, 0)?, arg(cx, args, 1)?);
    let labels = s.labels | sep.labels;
    cx.work += 2 * text(cx, s)?.len() as u64 + 1;
    let Some((a, b)) = text(cx, s)?.split_once(text(cx, sep)?) else {
        return Ok(Value::none().with_labels(labels));
    };
    let parts = vec![
        new_text(cx, a.to_owned(), labels)?,
        new_text(cx, b.to_owned(), labels)?,
    ];
    Value::new_tuple(cx.heap, parts)
        .map(|v| v.with_labels(labels))
        .map_err(|f| cx.fault(f, labels))
}

pub(super) fn text_join(cx: &mut Cx<'_>, args: &Args) -> Result<Value, RtError> {
    let parts = arg(cx, args, 0)?;
    let sep = opt(args, 1).cloned().unwrap_or_else(|| Value::text(""));
    let labels = parts.quick() | sep.labels;
    let sep_text = text(cx, &sep)?.to_owned();
    let mut out = String::new();
    let mut bad = false;
    let mut first = true;
    list(cx, parts)?.for_each(&mut |v| match v.as_text() {
        Some(t) if !bad => {
            if !first {
                out.push_str(&sep_text);
            }
            first = false;
            if out.len() + t.len() > crate::value::MAX_STR_BYTES {
                bad = true;
            } else {
                out.push_str(t);
            }
        }
        _ => bad = true,
    });
    cx.work += 2 * out.len() as u64 + 1;
    if bad {
        return Err(raise(
            cx.p,
            Kind::Invalid,
            "the joined text is too long",
            labels,
            cx.loc,
        ));
    }
    new_text(cx, out, labels)
}

pub(super) fn text_show(cx: &mut Cx<'_>, args: &Args) -> Result<Value, RtError> {
    let v = arg(cx, args, 0)?;
    let shown = crate::ops::show(cx.p, v);
    cx.work += shown.len() as u64 + 1;
    if shown.len() > crate::value::MAX_STR_BYTES {
        // The writer stopped just past the limit: what it rendered is charged before the
        // refusal, as a returned result's would be.
        cx.debit = (shown.len() as u64).div_ceil(64);
    }
    new_text(cx, shown, v.quick())
}

pub(super) fn text_repeat(cx: &mut Cx<'_>, args: &Args) -> Result<Value, RtError> {
    let (s, n) = (arg(cx, args, 0)?, arg(cx, args, 1)?);
    let labels = s.labels | n.labels;
    let t = text(cx, s)?;
    let count = int(cx, n)?;
    let Ok(count) = usize::try_from(count) else {
        return Err(raise(
            cx.p,
            Kind::Invalid,
            "a negative repeat count",
            labels,
            cx.loc,
        ));
    };
    // Checked: an overflowing size is refused like any over-long one, before allocating.
    if t.len()
        .checked_mul(count)
        .is_none_or(|total| total > crate::value::MAX_STR_BYTES)
    {
        return Err(raise(
            cx.p,
            Kind::Invalid,
            "the repeated text is longer than 16 MiB",
            labels,
            cx.loc,
        ));
    }
    let repeated = t.repeat(count);
    cx.work += repeated.len() as u64 + 1;
    new_text(cx, repeated, labels)
}

/// The cells between cancellation checks in `text.similarity` (one checkpoint's worth of
/// work at 64 cells a step).
const SIMILARITY_CHECK_CELLS: u64 = 64 * crate::machine::CHECKPOINT;

/// 1 minus the Levenshtein distance over the longer length, in O(n₁·n₂) time and O(min(n₁, n₂))
/// space: two rows over the shorter text (the distance is symmetric), charged to the heap,
/// never an n₁ × n₂ matrix. The whole `product` charge was debited before it runs; it checks
/// for cancellation every checkpoint's worth of cells, so a cancelled run stops within one
/// checkpoint interval as pure code does.
pub(super) fn text_similarity(cx: &mut Cx<'_>, args: &Args) -> Result<Value, RtError> {
    let (a, b) = (arg(cx, args, 0)?, arg(cx, args, 1)?);
    let labels = a.labels | b.labels;
    let (ta, tb) = (text(cx, a)?, text(cx, b)?);
    let (long, short) = if ta.chars().count() >= tb.chars().count() {
        (ta, tb)
    } else {
        (tb, ta)
    };
    let y: Vec<char> = short.chars().collect();
    let longest = long.chars().count();
    if longest == 0 {
        return Ok(Value::float(1.0).with_labels(labels));
    }
    // The working memory (the shorter text's characters and two rows of counts) was charged
    // to the heap before the built-in ran ([`s_product`]).
    let mut prev: Vec<usize> = (0..=y.len()).collect();
    let mut cur = vec![0; y.len() + 1];
    let mut since_check = 0u64;
    for (i, cx_) in long.chars().enumerate() {
        cur[0] = i + 1;
        for (j, cy) in y.iter().enumerate() {
            let sub = prev[j] + usize::from(cx_ != *cy);
            cur[j + 1] = sub.min(prev[j + 1] + 1).min(cur[j] + 1);
        }
        std::mem::swap(&mut prev, &mut cur);
        since_check += y.len() as u64 + 1;
        cx.work += y.len() as u64 + 1;
        if since_check >= SIMILARITY_CHECK_CELLS {
            since_check = 0;
            if cx.cancel.is_cancelled() {
                return Err(raise(
                    cx.p,
                    Kind::Cancelled,
                    "the evaluation was cancelled",
                    Labels::NONE,
                    cx.loc,
                ));
            }
        }
    }
    #[allow(clippy::cast_precision_loss, reason = "a ratio of lengths")]
    let sim = 1.0 - prev[y.len()] as f64 / longest as f64;
    Ok(Value::float(sim).with_labels(labels))
}

//! What each shape of reply must satisfy beyond its schema: the problems a [`Simple`] job
//! reports for a repair.
//!
//! [`Simple`]: super::simple

use crate::model::ask::Ctx;
use crate::model::util::{text_of, variant_of};
use crate::value::Value;

use super::simple::{float, in_unit};

/// A judge's `score` must be from 0 to 1.
pub(super) fn judge(v: &Value, out: &mut Vec<String>) {
    if !in_unit(float(v, "score")) {
        out.push("/score: must be from 0 to 1".to_owned());
    }
}

/// A critique that passes must have no blocker.
pub(super) fn critique(c: &Ctx, v: &Value, out: &mut Vec<String>) {
    let blocker = v
        .field("issues")
        .and_then(|i| i.elements())
        .unwrap_or_default()
        .iter()
        .any(|i| {
            i.field("severity")
                .and_then(|s| variant_of(&c.p, &s))
                .is_some_and(|s| s.1 == "blocker")
        });
    if blocker && v.field("pass").and_then(|p| p.as_bool()) == Some(true) {
        out.push("/pass: must be false when an issue is a blocker".to_owned());
    }
}

/// Every citation must number one of the `n` pieces of evidence.
pub(super) fn verify(v: &Value, n: usize, out: &mut Vec<String>) {
    for x in v
        .field("citations")
        .and_then(|x| x.elements())
        .unwrap_or_default()
    {
        if !x
            .as_int()
            .is_some_and(|i| i >= 1 && usize::try_from(i).is_ok_and(|i| i <= n))
        {
            out.push(format!(
                "/citations: each must be the number of a piece of evidence, from 1 to {n}"
            ));
            break;
        }
    }
}

/// A plan has at most `max` steps, each depending only on earlier ones.
pub(super) fn plan(c: &Ctx, v: &Value, max: usize, out: &mut Vec<String>) {
    let steps = v
        .field("steps")
        .and_then(|s| s.elements())
        .unwrap_or_default();
    if steps.len() > max {
        out.push(format!("/steps: at most {max} steps"));
    }
    let mut earlier: Vec<String> = Vec::new();
    for (i, s) in steps.iter().enumerate() {
        for d in s
            .field("depends_on")
            .and_then(|d| d.elements())
            .unwrap_or_default()
        {
            let d = text_of(&c.p, &d);
            if !earlier.contains(&d) {
                out.push(format!(
                    "/steps/{i}/depends_on: `{d}` is not an earlier step"
                ));
            }
        }
        earlier.push(
            s.field("title")
                .map(|t| text_of(&c.p, &t))
                .unwrap_or_default(),
        );
    }
}

/// A revised plan keeps every step the old plan had done, unchanged.
pub(super) fn replan(c: &Ctx, v: &Value, old: &Value, out: &mut Vec<String>) {
    let new = v
        .field("steps")
        .and_then(|s| s.elements())
        .unwrap_or_default();
    for s in old
        .field("steps")
        .and_then(|s| s.elements())
        .unwrap_or_default()
    {
        let done = s
            .field("status")
            .and_then(|x| variant_of(&c.p, &x))
            .is_some_and(|x| x.1 == "done");
        if done && !new.iter().any(|n| crate::ops::eq(n, &s)) {
            let t = s
                .field("title")
                .map(|t| text_of(&c.p, &t))
                .unwrap_or_default();
            out.push(format!(
                "/steps: the done step `{t}` must be kept unchanged"
            ));
        }
    }
}

/// A list of at most (or, `exact`, exactly) `n` items.
pub(super) fn count(v: &Value, n: usize, exact: bool, out: &mut Vec<String>) {
    let len = v.elements().map_or(0, |l| l.len());
    if (exact && len != n) || len > n {
        out.push(format!(
            "/: {} {n} items",
            if exact { "exactly" } else { "at most" }
        ));
    }
}

/// Each criterion is scored once, no others are, and every score is from 0 to 1.
pub(super) fn score(c: &Ctx, v: &Value, criteria: &[(String, f64)], out: &mut Vec<String>) {
    let scores = v
        .field("scores")
        .and_then(|s| s.elements())
        .unwrap_or_default();
    let names: Vec<String> = scores
        .iter()
        .map(|s| {
            s.field("name")
                .map(|n| text_of(&c.p, &n))
                .unwrap_or_default()
        })
        .collect();
    for (name, _) in criteria {
        if names.iter().filter(|n| *n == name).count() != 1 {
            out.push(format!("/scores: `{name}` must be scored once"));
        }
    }
    if names.len() != criteria.len() {
        out.push("/scores: one score per criterion, and no others".to_owned());
    }
    if !scores.iter().all(|s| in_unit(float(s, "score"))) {
        out.push("/scores: every score must be from 0 to 1".to_owned());
    }
}

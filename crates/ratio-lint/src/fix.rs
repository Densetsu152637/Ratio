//! The in-memory fix engine: applies a finding's edits to the source text, resolves overlaps
//! (the earlier span wins; a later fix that overlaps is left unapplied), and re-parses the
//! result. Writing files and re-checking the package belong to the caller.

/// One text edit: the bytes `start..end` are replaced by `replacement`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edit {
    pub start: usize,
    pub end: usize,
    pub replacement: String,
}

/// How far a fix can be trusted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Applicability {
    /// Meaning-preserving; the result re-checks clean.
    Safe,
    /// Shown, and applied only when asked for.
    Suggested,
}

impl Applicability {
    /// The word `--json` writes.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Applicability::Safe => "safe",
            Applicability::Suggested => "suggested",
        }
    }
}

/// A fix: non-overlapping edits that belong together, and how far to trust them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fix {
    pub applicability: Applicability,
    pub edits: Vec<Edit>,
}

/// The outcome of [`apply`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Applied {
    /// The new text.
    pub text: String,
    /// How many fixes were applied.
    pub applied: usize,
    /// How many were left out because they overlapped an earlier one or were out of bounds.
    pub skipped: usize,
}

fn valid(source: &str, fix: &Fix) -> bool {
    fix.edits.iter().all(|e| {
        e.start <= e.end
            && e.end <= source.len()
            && source.is_char_boundary(e.start)
            && source.is_char_boundary(e.end)
    }) && fix
        .edits
        .iter()
        .enumerate()
        .all(|(i, a)| fix.edits.iter().skip(i + 1).all(|b| !overlap(a, b)))
}

fn overlap(a: &Edit, b: &Edit) -> bool {
    a.start < b.end && b.start < a.end || a.start == b.start && a.end == b.end
}

/// Applies `fixes` to `source`. Fixes are taken in order of their first edit; one that overlaps
/// an applied fix, or does not fit the text, is skipped. Returns `None` when the result no
/// longer parses cleanly (the caller abandons the file).
#[must_use]
pub fn apply(source: &str, fixes: &[&Fix]) -> Option<Applied> {
    let mut order: Vec<&Fix> = fixes.to_vec();
    order.sort_by_key(|f| f.edits.iter().map(|e| e.start).min().unwrap_or(usize::MAX));
    let mut taken: Vec<&Edit> = Vec::new();
    let mut applied = 0;
    let mut skipped = 0;
    for fix in order {
        if fix.edits.is_empty()
            || !valid(source, fix)
            || fix
                .edits
                .iter()
                .any(|e| taken.iter().any(|t| overlap(e, t)))
        {
            skipped += 1;
            continue;
        }
        taken.extend(fix.edits.iter());
        applied += 1;
    }
    let mut edits = taken;
    edits.sort_by_key(|e| std::cmp::Reverse((e.start, e.end)));
    let mut text = source.to_owned();
    for e in edits {
        text.replace_range(e.start..e.end, &e.replacement);
    }
    if applied > 0 && !ratio_syntax::parse(&text).is_clean() {
        return None;
    }
    Some(Applied {
        text,
        applied,
        skipped,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fix(start: usize, end: usize, with: &str) -> Fix {
        Fix {
            applicability: Applicability::Safe,
            edits: vec![Edit {
                start,
                end,
                replacement: with.to_owned(),
            }],
        }
    }

    #[test]
    fn overlapping_fixes_keep_the_earlier_and_order_does_not_matter() {
        let src = "fn f() -> Int { return 1 }\n";
        let a = fix(16, 24, "1");
        let b = fix(20, 24, "2");
        let done = apply(src, &[&b, &a]).unwrap();
        assert_eq!(done.applied, 1);
        assert_eq!(done.skipped, 1);
        assert_eq!(done.text, "fn f() -> Int { 1 }\n");
        // Applying nothing again changes nothing: the result is a fixed point.
        let again = apply(&done.text, &[]).unwrap();
        assert_eq!(again.text, done.text);
    }

    #[test]
    fn a_fix_that_breaks_the_parse_abandons_the_file_and_bad_bounds_are_skipped() {
        let src = "fn f() -> Int { 1 }\n";
        assert!(apply(src, &[&fix(0, 2, "((")]).is_none());
        let done = apply(src, &[&fix(5, 400, "")]).unwrap();
        assert_eq!(done.applied, 0);
        assert_eq!(done.text, src);
    }
}

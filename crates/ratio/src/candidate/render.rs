//! Plain-text review output for candidate evidence.

use std::fmt::{self, Write};

use super::Candidate;
use crate::behavioral_diff::{BehavioralDiff, GroupKind, UntrustedText};

/// Write the plain-text review of a stored candidate.
///
/// # Errors
///
/// Returns any error from the output writer.
pub fn write_candidate(out: &mut impl Write, candidate: &Candidate) -> fmt::Result {
    let rationale = candidate.rationale();
    write_review(
        out,
        candidate.diff(),
        rationale.hypothesis(),
        rationale.predicted_effect(),
    )
}

/// Write a candidate's machine-computed diff followed by its untrusted proposal text.
///
/// Send the output to a plain-text surface, such as a CLI's standard output. A graphical
/// client can render the same inputs as text nodes. No case identifiers or per-case held-out
/// evaluation data enter this formatter.
///
/// # Errors
///
/// Returns any error from the output writer.
pub fn write_review(
    out: &mut impl Write,
    diff: &BehavioralDiff,
    hypothesis: &UntrustedText,
    predicted_effect: &UntrustedText,
) -> fmt::Result {
    writeln!(out, "Behavioral diff")?;
    for group in &diff.groups {
        if group.removed.is_empty() && group.added.is_empty() {
            continue;
        }
        writeln!(out, "{}", heading(group.kind))?;
        for text in &group.removed {
            writeln!(out, "  Removed")?;
            write_literal(out, &text.text)?;
        }
        for text in &group.added {
            writeln!(out, "  Added")?;
            write_literal(out, &text.text)?;
        }
    }
    for change in &diff.tuning {
        writeln!(out, "Tunable")?;
        write_literal(out, &change.name.text)?;
        writeln!(out, "  Before")?;
        write_literal(out, &change.before.text)?;
        writeln!(out, "  After")?;
        write_literal(out, &change.after.text)?;
    }
    if diff.is_empty() {
        writeln!(out, "  No changes")?;
    }
    write_rationale(out, hypothesis, predicted_effect)
}

fn write_rationale(
    out: &mut impl Write,
    hypothesis: &UntrustedText,
    predicted_effect: &UntrustedText,
) -> fmt::Result {
    writeln!(out, "\nHypothesis (untrusted)")?;
    write_literal(out, &hypothesis.text)?;
    writeln!(out, "\nPredicted effect (untrusted)")?;
    write_literal(out, &predicted_effect.text)
}

fn heading(kind: GroupKind) -> &'static str {
    match kind {
        GroupKind::InstructionText => "Instruction text changed",
        GroupKind::Effects => "Effects",
        GroupKind::Tools => "Tools",
        GroupKind::Prompts => "Prompts",
        GroupKind::Budgets => "Budgets",
        GroupKind::ProtectedRegions => "Invariant and obligation regions",
    }
}

fn write_literal(out: &mut impl Write, text: &str) -> fmt::Result {
    for line in text.split('\n') {
        out.write_str("    ")?;
        for ch in line.chars() {
            if ch.is_control()
                || matches!(
                    ch,
                    '\u{061c}'
                        | '\u{200e}'
                        | '\u{200f}'
                        | '\u{2028}'..='\u{202e}'
                        | '\u{2066}'..='\u{2069}'
                )
            {
                write!(out, "{}", ch.escape_unicode())?;
            } else {
                out.write_char(ch)?;
            }
        }
        writeln!(out)?;
    }
    Ok(())
}

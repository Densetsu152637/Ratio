//! Plain-text review output for candidate evidence.
//!
//! Every line of model-controlled text starts with a mark: `|` where the text starts a new
//! line and `>` where a long line continues. No other line of the review starts that way.

use std::fmt::{self, Write};

use super::{Candidate, Change, Rationale, SourceChange};
use crate::behavioral_diff::{BehavioralDiff, GroupKind};

/// Columns for text after the six-column mark, so a line fits in 78 columns.
const TEXT_COLUMNS: usize = 72;

/// What an overlay review says when the diff is empty. The overlay diff lists every value
/// that differs from its default, so there is nothing else to look for.
const OVERLAY_EMPTY: &str = "  Every proposed value equals its current default.\n";

const PACKAGE_EMPTY: &str = "  Nothing changed in the areas this diff covers.\n";

/// The limits of the behavioral diff for a patch or a tool.
const NOT_COVERED: &str = concat!(
    "  Not covered by this diff, so read the source above:\n",
    "    - what functions, harnesses and tools compute\n",
    "    - new uses of an effect or tool that the package already uses\n",
    "    - constants, tunable defaults and type declarations\n",
    "    - configuration other than system, system_append, the section policy, budget and thinking\n",
    "    - tests\n",
);

/// Write the plain-text review of a stored candidate.
///
/// Every review starts with the target and the closure hash of its base. A patch review then
/// has the patch check's warning, if there is one, and the source of every changed item. A
/// tool review has the tool's source. The behavioral diff follows, and the proposal's
/// rationale comes last.
///
/// Send the output to a plain-text surface at least 78 columns wide, such as a CLI's standard
/// output. No case identifiers or per-case held-out evaluation data enter this formatter.
///
/// # Errors
///
/// Returns any error from the output writer.
pub fn write_candidate(out: &mut impl Write, candidate: &Candidate) -> fmt::Result {
    write_target(out, candidate)?;
    let diff = candidate.diff();
    match candidate.change() {
        Change::Overlay(_) => write_diff(out, diff, OVERLAY_EMPTY)?,
        Change::Tool { source, .. } => {
            writeln!(out, "Tool source")?;
            write_literal(out, source)?;
            write_diff(out, diff, PACKAGE_EMPTY)?;
            out.write_str(NOT_COVERED)?;
        }
        Change::Patch {
            changes,
            instruction_warning,
            ..
        } => {
            write_source_changes(out, changes, *instruction_warning)?;
            write_diff(out, diff, PACKAGE_EMPTY)?;
            out.write_str(NOT_COVERED)?;
        }
    }
    write_rationale(out, candidate.rationale())
}

fn write_target(out: &mut impl Write, candidate: &Candidate) -> fmt::Result {
    writeln!(out, "Target")?;
    write_literal(out, candidate.name())?;
    writeln!(out, "Base closure hash")?;
    match candidate.base_closure_hash() {
        Some(hash) => writeln!(out, "  {}", crate::checker::hex(&hash)),
        None => writeln!(out, "  None, because this is a new tool."),
    }?;
    if let Some(hash) = candidate.base_source_hash() {
        writeln!(out, "Base source hash")?;
        writeln!(out, "  {}", crate::checker::hex(&hash))?;
    }
    writeln!(out, "Candidate source hash")?;
    match candidate.source_hash() {
        Some(hash) => writeln!(out, "  {}", crate::checker::hex(&hash)),
        None => writeln!(out, "  None, because the source cannot be compared."),
    }
}

fn write_source_changes(
    out: &mut impl Write,
    changes: &[SourceChange],
    instruction_warning: Option<&str>,
) -> fmt::Result {
    if let Some(warning) = instruction_warning {
        writeln!(out, "WARNING: {warning}")?;
    }
    writeln!(out, "Source changes")?;
    for change in changes {
        writeln!(out, "  Base")?;
        write_literal(out, &change.before.text)?;
        writeln!(out, "  Candidate")?;
        write_literal(out, &change.after.text)?;
    }
    if changes.is_empty() {
        writeln!(out, "  The candidate has the same items as the base.")?;
    } else {
        writeln!(out, "  All other items are the same.")?;
    }
    writeln!(
        out,
        "  The candidate keeps no comments except documentation."
    )
}

fn write_diff(out: &mut impl Write, diff: &BehavioralDiff, when_empty: &str) -> fmt::Result {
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
    if !diff.lite_removed.is_empty() {
        writeln!(out, "Removes dialect: lite, which no acceptance allows")?;
        for module in &diff.lite_removed {
            write_literal(out, &module.text)?;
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
    if !diff.uncovered.is_empty() {
        writeln!(out, "Changed, and shown by no group above")?;
        for part in &diff.uncovered {
            write_literal(out, &part.to_string())?;
        }
    }
    if diff.is_empty() {
        out.write_str(when_empty)?;
    }
    Ok(())
}

fn write_rationale(out: &mut impl Write, rationale: &Rationale) -> fmt::Result {
    writeln!(out, "\nHypothesis (untrusted)")?;
    write_literal(out, &rationale.hypothesis().text)?;
    writeln!(out, "\nPredicted effect (untrusted)")?;
    write_literal(out, &rationale.predicted_effect().text)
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

/// Write model-controlled text with a mark on every output line. Long lines are broken here
/// because a terminal would continue them at the left edge without a mark.
fn write_literal(out: &mut impl Write, text: &str) -> fmt::Result {
    for line in text.split('\n') {
        out.write_str("    |")?;
        if !line.is_empty() {
            out.write_char(' ')?;
        }
        let mut column = 0;
        for ch in line.chars() {
            let hidden = is_hidden(ch);
            let width = if hidden {
                ch.escape_unicode().count()
            } else if ch.is_ascii() {
                1
            } else {
                // Some characters take two columns. Counting two for all of them breaks early.
                2
            };
            if column + width > TEXT_COLUMNS {
                out.write_str("\n    > ")?;
                column = 0;
            }
            if hidden {
                write!(out, "{}", ch.escape_unicode())?;
            } else {
                out.write_char(ch)?;
            }
            column += width;
        }
        out.write_char('\n')?;
    }
    Ok(())
}

/// Whether a character shows nothing, or changes how its neighbours show. The standard
/// library's debug escape covers control, format, unassigned, private-use and combining
/// characters and every space except U+0020. The listed letters and the symbol are assigned
/// but blank. The ranges hold every right-to-left letter and number: a terminal that reorders
/// such text could move the mark away from the start of its line.
fn is_hidden(ch: char) -> bool {
    if ch.is_ascii() {
        return ch.is_ascii_control();
    }
    matches!(
        ch,
        '\u{115f}'
            | '\u{1160}'
            | '\u{2800}'
            | '\u{3164}'
            | '\u{ffa0}'
            | '\u{590}'..='\u{8ff}'
            | '\u{fb1d}'..='\u{fdff}'
            | '\u{fe70}'..='\u{feff}'
            | '\u{10800}'..='\u{10fff}'
            | '\u{1e800}'..='\u{1efff}'
    ) || ch.escape_debug().nth(1).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::behavioral_diff::{Group, UntrustedText};

    fn empty_diff() -> BehavioralDiff {
        BehavioralDiff {
            groups: [
                GroupKind::InstructionText,
                GroupKind::Effects,
                GroupKind::Tools,
                GroupKind::Prompts,
                GroupKind::Budgets,
                GroupKind::ProtectedRegions,
            ]
            .map(|kind| Group {
                kind,
                removed: Vec::new(),
                added: Vec::new(),
            }),
            tuning: Vec::new(),
            uncovered: Vec::new(),
            lite_removed: Vec::new(),
        }
    }

    fn literal(text: &str) -> String {
        let mut rendered = String::new();
        write_literal(&mut rendered, text).unwrap();
        rendered
    }

    #[test]
    fn s3_b_untrusted_render() {
        let mut diff = empty_diff();
        diff.groups[0].added.push(UntrustedText {
            untrusted: true,
            text: "Review the summary.".to_owned(),
        });
        let rationale = Rationale::new(
            "**Fewer retries**\n[Baseline](https://example.org)",
            "Three fewer calls.\r\nCounts: <3.\u{001b}\u{202e}",
        )
        .unwrap();
        let mut rendered = String::new();
        write_diff(&mut rendered, &diff, PACKAGE_EMPTY).unwrap();
        write_rationale(&mut rendered, &rationale).unwrap();

        assert_eq!(
            rendered,
            concat!(
                "Behavioral diff\n",
                "Instruction text changed\n",
                "  Added\n",
                "    | Review the summary.\n",
                "\nHypothesis (untrusted)\n",
                "    | **Fewer retries**\n",
                "    | [Baseline](https://example.org)\n",
                "\nPredicted effect (untrusted)\n",
                "    | Three fewer calls.\\u{d}\n",
                "    | Counts: <3.\\u{1b}\\u{202e}\n",
            )
        );
    }

    #[test]
    fn invisible_characters_are_escaped_and_visible_ones_are_kept() {
        let invisible = [
            '\u{85}',
            '\u{a0}',
            '\u{ad}',
            '\u{34f}',
            '\u{61c}',
            '\u{115f}',
            '\u{1160}',
            '\u{180e}',
            '\u{200b}',
            '\u{200c}',
            '\u{200d}',
            '\u{200e}',
            '\u{2028}',
            '\u{202e}',
            '\u{2060}',
            '\u{2066}',
            '\u{2800}',
            '\u{3000}',
            '\u{3164}',
            '\u{fe0f}',
            '\u{feff}',
            '\u{ffa0}',
            '\u{e000}',
            '\u{e0041}',
            '\u{e0100}',
        ];
        for ch in invisible {
            assert_eq!(
                literal(&format!("a{ch}b")),
                format!("    | a{}b\n", ch.escape_unicode()),
            );
        }
        let visible = "\"quoted\" 'text' \\ caf\u{e9} \u{65e5}\u{672c}";
        assert_eq!(literal(visible), format!("    | {visible}\n"));
    }

    /// The first and last code points of the Unicode blocks whose text runs right to left, with
    /// letters and digits from the scripts most often written.
    #[test]
    fn text_a_terminal_may_reorder_is_escaped() {
        let reordered = [
            '\u{590}',
            '\u{5d0}',
            '\u{5ea}',
            '\u{627}',
            '\u{661}',
            '\u{6cc}',
            '\u{710}',
            '\u{7c0}',
            '\u{840}',
            '\u{8ff}',
            '\u{fb1d}',
            '\u{fb50}',
            '\u{fdff}',
            '\u{fe70}',
            '\u{fefc}',
            '\u{10800}',
            '\u{10d30}',
            '\u{10fff}',
            '\u{1e800}',
            '\u{1e943}',
            '\u{1ee00}',
            '\u{1efff}',
        ];
        for ch in reordered {
            assert_eq!(
                literal(&format!("{ch} | 1")),
                format!("    | {} | 1\n", ch.escape_unicode()),
            );
        }
        let long = "\u{5d0}".repeat(200);
        assert!(literal(&long).is_ascii());
    }

    #[test]
    fn every_line_of_model_text_is_marked() {
        let forged = format!("{}Behavioral diff\n\nNo changes", " ".repeat(TEXT_COLUMNS));
        assert_eq!(
            literal(&forged),
            format!(
                "    | {}\n    > Behavioral diff\n    |\n    | No changes\n",
                " ".repeat(TEXT_COLUMNS),
            ),
        );
        for text in ["\u{65e5}".repeat(200), "\u{200b}".repeat(200)] {
            let rendered = literal(&text);
            assert!(rendered.lines().count() > 1);
            for (index, line) in rendered.lines().enumerate() {
                let mark = if index == 0 { "    | " } else { "    > " };
                assert!(line.starts_with(mark), "{line}");
                assert!(line.chars().count() <= 78, "{line}");
            }
        }
    }
}

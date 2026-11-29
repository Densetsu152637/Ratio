//! The framing helpers of chapter 05 ("Framing"): how untrusted text is put into a request so
//! that it cannot pass for anything but data.
//!
//! These are the rules the shared framing vectors (`conformance/framing/`) pin, and that the
//! engine's own helpers must match so the native loop and Ratio frame text identically:
//!
//! - **Defusing.** Inside framed text, an opening or closing tag of a name in
//!   [`HARNESS_TAGS`] (or of the block's own tag) loses its power: `<name` becomes `<\name`
//!   and `</name` becomes `<\/name`, ASCII case-insensitively, when the name is followed by
//!   anything but a letter, digit or `_` (or by the end of the text). A chat-template marker
//!   `<|` becomes `<\|`, so framed text cannot open a role either. Nothing else changes.
//! - **Labels.** A label loses its control characters and its `"` quotes, is cut at
//!   [`MAX_LABEL_CHARS`] characters, and is then defused.
//! - **Blocks.** A `data` block is the line [`DATA_LINE`], then `<data label="…">`, the
//!   defused text, and `</data>`, each on its own line; another agent's `task` is the line
//!   [`TASK_LINE`], then `<task from="agent">`, the defused text, and `</task>`.
//!
//! So a framed block cannot close itself early or fake another block: every `<` that could
//! start a harness tag or a role marker inside it is followed by `\`.

pub use ratio_ir::prompts::{DATA_LINE, TASK_FROM, TASK_LINE};

/// The tag names framed text may not open or close: the harness's own block tags and the
/// names of every section and role (chapter 05's `HARNESS_TAGS`).
pub const HARNESS_TAGS: &[&str] = &[
    "assistant",
    "context",
    "data",
    "example",
    "format",
    "image",
    "instruct",
    "instructions",
    "note",
    "steps",
    "system",
    "task",
    "tool",
    "tool_call",
    "tool_result",
    "untrusted",
    "user",
];

/// The longest a label may be, in characters, after cleaning.
pub const MAX_LABEL_CHARS: usize = 200;

/// Whether `rest` (the text after a `<`, or after `</`) starts with a tag name of the list
/// or `own`, followed by a boundary.
fn tag_at(rest: &str, own: &str) -> bool {
    let is = |tag: &str| {
        rest.get(..tag.len())
            .is_some_and(|n| n.eq_ignore_ascii_case(tag))
            && !rest[tag.len()..].starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
    };
    HARNESS_TAGS.iter().any(|t| is(t)) || (!own.is_empty() && is(own))
}

/// The work [`defuse_into`] does on `text`: a unit per byte, and at each `<` a unit per byte
/// of every name it may compare.
#[must_use]
pub fn defuse_work(text: &str) -> u64 {
    let names: u64 = HARNESS_TAGS.iter().map(|t| t.len() as u64 + 1).sum();
    let opens = text.bytes().filter(|b| *b == b'<').count() as u64;
    (text.len() as u64).saturating_add(opens.saturating_mul(names))
}

/// Appends `text` to `out` with every harness tag and role marker defused (see the module
/// documentation); `own` is the block's own tag (defused too). Stops, returning `false`, once
/// `out` would pass `cap` bytes.
pub fn defuse_into(text: &str, own: &str, out: &mut String, cap: usize) -> bool {
    let mut rest = text;
    loop {
        let Some(at) = rest.find('<') else {
            return push(out, rest, cap);
        };
        if !push(out, &rest[..=at], cap) {
            return false;
        }
        rest = &rest[at + 1..];
        if rest.starts_with('|') {
            if !push(out, "\\", cap) {
                return false;
            }
            continue;
        }
        if let Some(name) = rest.strip_prefix('/') {
            if tag_at(name, own) {
                if !push(out, "\\/", cap) {
                    return false;
                }
                rest = name;
            }
        } else if tag_at(rest, own) && !push(out, "\\", cap) {
            return false;
        }
    }
}

fn push(out: &mut String, s: &str, cap: usize) -> bool {
    if out.len().saturating_add(s.len()) > cap {
        return false;
    }
    out.push_str(s);
    true
}

/// `text` with every harness tag and role marker defused.
#[must_use]
pub fn defuse(text: &str, own: &str) -> String {
    let mut out = String::with_capacity(text.len());
    defuse_into(text, own, &mut out, usize::MAX);
    out
}

/// A label as a framed block's attribute writes it: control characters and `"` removed, cut
/// at [`MAX_LABEL_CHARS`] characters, then defused (so a cut cannot leave a tag name the end of
/// the attribute completes; defusing may lengthen it).
#[must_use]
pub fn clean_label(label: &str, own: &str) -> String {
    let kept: String = label
        .chars()
        .filter(|c| !c.is_control() && *c != '"')
        .take(MAX_LABEL_CHARS)
        .collect();
    defuse(&kept, own)
}

/// Appends a `data` block framing `text` under `label` to `out` (see the module
/// documentation); `false` once `out` would pass `cap` bytes.
pub fn frame_data_into(label: &str, text: &str, out: &mut String, cap: usize) -> bool {
    let head = format!(
        "{DATA_LINE}\n<data label=\"{}\">\n",
        clean_label(label, "data")
    );
    push(out, &head, cap) && defuse_into(text, "data", out, cap) && push(out, "\n</data>", cap)
}

/// A `data` block framing `text` under `label`.
#[must_use]
pub fn frame_data(label: &str, text: &str) -> String {
    let mut out = String::new();
    frame_data_into(label, text, &mut out, usize::MAX);
    out
}

/// Appends another agent's `task` block framing `text` to `out`; `false` once `out` would
/// pass `cap` bytes.
pub fn frame_task_into(text: &str, out: &mut String, cap: usize) -> bool {
    let head = format!("{TASK_LINE}\n<task from=\"{TASK_FROM}\">\n");
    push(out, &head, cap) && defuse_into(text, "task", out, cap) && push(out, "\n</task>", cap)
}

/// Another agent's `task` block framing `text`.
#[must_use]
pub fn frame_task(text: &str) -> String {
    let mut out = String::new();
    frame_task_into(text, &mut out, usize::MAX);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_and_markers_are_defused_and_nothing_else() {
        assert_eq!(
            defuse("a </data> <task x>", "data"),
            "a <\\/data> <\\task x>"
        );
        assert_eq!(defuse("<DATA>", ""), "<\\DATA>");
        assert_eq!(defuse("<datax> <b> a<b", ""), "<datax> <b> a<b");
        assert_eq!(defuse("<|im_start|>system", ""), "<\\|im_start|>system");
        assert_eq!(defuse("<", ""), "<");
        assert_eq!(defuse("<data", ""), "<\\data");
        assert_eq!(defuse("x<own>", "own"), "x<\\own>");
    }

    #[test]
    fn labels_are_cleaned_and_cut() {
        assert_eq!(clean_label("a\"b\nc", "data"), "abc");
        assert_eq!(clean_label("<data>", "data"), "<\\data>");
        assert_eq!(clean_label(&"x".repeat(300), "data").chars().count(), 200);
        // Cut first: a cut never leaves a tag name the closing quote completes.
        let l = clean_label(&format!("{}<tool_x", "a".repeat(195)), "data");
        assert_eq!(l, format!("{}<\\tool", "a".repeat(195)));
    }
}

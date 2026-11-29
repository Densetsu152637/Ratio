//! The framing helpers of chapter 05 ("Framing"): how untrusted text is put into a request so
//! that it cannot pass for anything but data.
//!
//! These are the rules the shared framing vectors (`conformance/framing/`) pin, and that the
//! engine's own helpers must match so the native loop and Ratio frame text identically. The
//! lists are [`ratio_ir::prompts`]'s, so the `framing` digest in every framing package's IR hash
//! covers them.
//!
//! **Defusing** inserts a `\` right after an **opener** that could start a tag or a marker, and
//! changes nothing else. At each opener, the text after it is read as follows:
//!
//! 1. A **tag opener** is `<`, `＜` (U+FF1C) or `﹤` (U+FE64). Zero-width characters
//!    ([`ZERO_WIDTH`]) right after it are skipped; if a role bar (`|` or `｜`, U+FF5C) follows,
//!    the opener is defused (`<|im_start|>` becomes `<\|im_start|>`).
//! 2. Otherwise zero-width characters and an optional slash (`/` or `／`, U+FF0F) are
//!    skipped, then any whitespace and
//!    zero-width characters; if more than [`MAX_GAP`] of these follow the opener, it is
//!    defused whatever comes next.
//! 3. Then the **name**: the longest run of ASCII letters, digits and `_` (at most 33), with
//!    zero-width characters inside it skipped. The opener is defused when, ASCII
//!    case-insensitively, the name, or its part before its first zero-width character, is one
//!    of [`HARNESS_TAGS`], [`MARKER_NAMES`] or the block's own tag (a zero-width character can
//!    neither split a name nor end one early).
//! 4. A **bracket opener** `[` is read the same way (slash, gap, name) and defused when the name
//!    (either way) is one of [`BRACKET_NAMES`] (`[INST]`, `[/INST]`).
//!
//! So `</data>` becomes `<\/data>`, `< data>` becomes `<\ data>`, `<da\u{200B}ta>` becomes
//! `<\da\u{200B}ta>`, `<<SYS>>` becomes `<<\SYS>>`, `[INST]` becomes `[\INST]`; `<datax>`,
//! `<b>` and `a < b` are left as they are.
//!
//! **Labels** lose their control characters and `"` quotes, are cut at [`MAX_LABEL_CHARS`]
//! characters, and are then defused. **Blocks**: a `data` block is the line [`DATA_LINE`], then
//! `<data label="…">`, the defused text, and `</data>`, each on its own line; another agent's
//! `task` is the line [`TASK_LINE`], then `<task from="agent">`, the defused text, and
//! `</task>`. So a framed block cannot close itself early, fake another block, or open a role:
//! every opener that could start one inside it is followed by `\`.

pub use ratio_ir::prompts::{
    BRACKET_NAMES, BRACKET_OPENERS, DATA_LINE, HARNESS_TAGS, MARKER_NAMES, MAX_GAP,
    MAX_LABEL_CHARS, ROLE_BARS, SLASHES, TAG_OPENERS, TASK_FROM, TASK_LINE, ZERO_WIDTH,
};

/// The longest name looked for (no listed name is longer).
const MAX_NAME: usize = 32;

fn is_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// Whether the opener at the start of `rest` (its first character) must be defused.
fn must_defuse(rest: &str, own: &str) -> bool {
    let mut chars = rest.chars();
    let Some(opener) = chars.next() else {
        return false;
    };
    let tag = TAG_OPENERS.contains(&opener);
    let mut it = chars.peekable();
    // A role bar, after any zero-width characters.
    if tag {
        let mut look = it.clone();
        while look.peek().is_some_and(|c| ZERO_WIDTH.contains(c)) {
            look.next();
        }
        if look.peek().is_some_and(|c| ROLE_BARS.contains(c)) {
            return true;
        }
    }
    while it.peek().is_some_and(|c| ZERO_WIDTH.contains(c)) {
        it.next();
    }
    if it.peek().is_some_and(|c| SLASHES.contains(c)) {
        it.next();
    }
    let mut gap = 0usize;
    while it
        .peek()
        .is_some_and(|c| c.is_whitespace() || ZERO_WIDTH.contains(c))
    {
        it.next();
        gap += 1;
        if gap > MAX_GAP {
            return true;
        }
    }
    // The name read two ways, either of which defuses: with zero-width characters skipped
    // (they cannot split a name), and up to the first one (nor can they end one early).
    let mut name = String::new();
    let mut first: Option<usize> = None;
    while let Some(&c) = it.peek() {
        if ZERO_WIDTH.contains(&c) {
            first.get_or_insert(name.len());
            it.next();
            continue;
        }
        if !is_name_char(c) {
            break;
        }
        name.push(c.to_ascii_lowercase());
        it.next();
        if name.len() > MAX_NAME {
            break;
        }
    }
    let listed = |n: &str| {
        !n.is_empty()
            && if tag {
                HARNESS_TAGS.contains(&n)
                    || MARKER_NAMES.contains(&n)
                    || (!own.is_empty() && own.eq_ignore_ascii_case(n))
            } else {
                BRACKET_NAMES.contains(&n)
            }
    };
    listed(&name) || first.is_some_and(|f| listed(&name[..f]))
}

/// The work [`defuse_into`] does on `text`: a unit per byte, and at each opener a unit per
/// character it may look at.
#[must_use]
pub fn defuse_work(text: &str) -> u64 {
    let look = (MAX_GAP + 2 * MAX_NAME + 4) as u64;
    let opens = text
        .chars()
        .filter(|c| TAG_OPENERS.contains(c) || BRACKET_OPENERS.contains(c))
        .count() as u64;
    (text.len() as u64).saturating_add(opens.saturating_mul(look))
}

/// Appends `text` to `out` with every opener that could start a tag or marker defused (see the
/// module documentation); `own` is the block's own tag. Stops, returning `false`, once `out`
/// would pass `cap` bytes.
pub fn defuse_into(text: &str, own: &str, out: &mut String, cap: usize) -> bool {
    let mut last = 0;
    for (i, c) in text.char_indices() {
        if !(TAG_OPENERS.contains(&c) || BRACKET_OPENERS.contains(&c)) {
            continue;
        }
        if must_defuse(&text[i..], own) {
            let after = i + c.len_utf8();
            if !push(out, &text[last..after], cap) || !push(out, "\\", cap) {
                return false;
            }
            last = after;
        }
    }
    push(out, &text[last..], cap)
}

fn push(out: &mut String, s: &str, cap: usize) -> bool {
    if out.len().saturating_add(s.len()) > cap {
        return false;
    }
    out.push_str(s);
    true
}

/// `text` with every opener that could start a tag or marker defused.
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
        assert_eq!(defuse("</ data>", ""), "<\\/ data>");
        assert_eq!(defuse("<da\u{200B}ta>", ""), "<\\da\u{200B}ta>");
        assert_eq!(defuse("\u{FF1C}system>", ""), "\u{FF1C}\\system>");
        assert_eq!(
            defuse("<\u{FF5C}User\u{FF5C}>", ""),
            "<\\\u{FF5C}User\u{FF5C}>"
        );
        assert_eq!(defuse("[INST] x [/INST]", ""), "[\\INST] x [\\/INST]");
        assert_eq!(defuse("<<SYS>>x<</SYS>>", ""), "<<\\SYS>>x<<\\/SYS>>");
        assert_eq!(defuse("<s>a</s><strong>", ""), "<\\s>a<\\/s><strong>");
        assert_eq!(defuse("<think></think>", ""), "<\\think><\\/think>");
        assert_eq!(defuse("[1] [link]", ""), "[1] [link]");
        assert_eq!(
            defuse(&format!("<{}x", " ".repeat(17)), ""),
            format!("<\\{}x", " ".repeat(17))
        );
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

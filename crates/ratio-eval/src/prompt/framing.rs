//! The framing helpers of chapter 05 ("Framing"): how untrusted text is put into a request so
//! that it cannot pass for anything but data.
//!
//! These are the rules the shared framing vectors (`conformance/framing/`) pin, and that the
//! engine's own helpers must match so the native loop and Ratio frame text identically. The
//! tables are [`ratio_ir::prompts`]'s, so the `framing` digest in every framing package's IR
//! hash covers them.
//!
//! **Defusing** inserts a `\` right after an **opener** that could start a tag or a marker, and
//! changes nothing else.
//!
//! 1. A **tag opener** (`<`, `＜` U+FF1C, `﹤` U+FE64) is read past [`TAG_SKIP`] (tab, line
//!    feed, carriage return, space), a run of slashes (`/` or `／`, U+FF0F) and [`TAG_SKIP`]
//!    again; more than [`MAX_GAP`] characters skipped defuse it. It stays live only before the
//!    end of the text or a character of [`TAG_LIVE`] (the ASCII digits and
//!    ``"#$%&'()*+,-.:;<=>?@[\]^`{}~``, `/`, space); anything else defuses it: every control
//!    (vertical tab and form feed included), letter, `_`, `|`, `!` and non-ASCII character (a
//!    **safe set**: no name list, no Unicode table). `</data>`, `<|im_start|>`, `<bos>`,
//!    `Vec<T>`, `a < b` and `<` followed by a combining mark all become `<\…`; `a < 1`, `<=`
//!    and `<>` stay.
//! 2. A **bracket opener** (`[`, `［` U+FF3B) is read past a gap (gap characters,
//!    [`GAP_RANGES`]), an optional slash and a gap (more than [`MAX_GAP`] defuse), and is
//!    defused when the **name** that follows, read as the longest run of characters that fold
//!    ([`ratio_ir::prompts::fold`]) to ASCII letters, digits or `_`, gap characters inside it
//!    skipped (more than [`MAX_GAP`] of them defuse), is one of [`BRACKET_NAMES`]
//!    (`[INST]`, `[/INST]`, `[SYSTEM_PROMPT]`, …), whole or up to its first gap character.
//!    So `xs[i]` and `[1]` are left as they are.
//!
//! **Labels** lose their control characters and `"` quotes, are cut at [`MAX_LABEL_CHARS`]
//! characters, and are then defused. **Blocks**: a `data` block is the line [`DATA_LINE`], then
//! `<data label="…">`, the defused text, and `</data>`, each on its own line; another agent's
//! `task` is the line [`TASK_LINE`], then `<task from="agent">`, the defused text, and
//! `</task>`. So a framed block cannot close itself early, fake another block, or open a role:
//! every opener that could start one inside it is followed by `\`.

pub use ratio_ir::prompts::{
    BRACKET_NAMES, BRACKET_OPENERS, DATA_LINE, GAP_RANGES, HARNESS_TAGS, MAX_GAP, MAX_LABEL_CHARS,
    SLASHES, TAG_LIVE, TAG_OPENERS, TAG_SKIP, TASK_FROM, TASK_LINE,
};
use ratio_ir::prompts::{fold, is_gap};

/// The longest bracketed name looked for (no listed name is longer).
const MAX_NAME: usize = 32;

/// Whether the opener at the start of `rest` (its first character) must be defused.
fn must_defuse(rest: &str, own: &str) -> bool {
    let _ = own;
    let mut chars = rest.chars();
    let Some(opener) = chars.next() else {
        return false;
    };
    let tag = TAG_OPENERS.contains(&opener);
    let mut it = chars.peekable();
    if tag {
        return tag_live_after(it);
    }
    // The gap, an optional slash and the gap; more than `MAX_GAP` gap characters defuse at
    // once, so the lookahead is bounded however long the run.
    let mut gap = 0usize;
    for slash in [false, true, false] {
        if slash {
            if it.peek().is_some_and(|c| SLASHES.contains(c)) {
                advance(&mut it);
            }
            continue;
        }
        while it.peek().is_some_and(|c| is_gap(*c)) {
            advance(&mut it);
            gap += 1;
            if gap > MAX_GAP {
                return true;
            }
        }
    }
    // A bracketed name, folded, gap characters inside it skipped; whole, or up to its first
    // gap character.
    // More than `MAX_GAP` gap characters inside it defuse at once too (fail closed).
    let mut name = String::new();
    let mut first: Option<usize> = None;
    let mut inner = 0usize;
    while let Some(&c) = it.peek() {
        if is_gap(c) {
            first.get_or_insert(name.len());
            advance(&mut it);
            inner += 1;
            if inner > MAX_GAP {
                return true;
            }
            continue;
        }
        let f = fold(c);
        if !(f.is_ascii_alphanumeric() || f == '_') {
            break;
        }
        name.push(f);
        advance(&mut it);
        if name.len() > MAX_NAME {
            break;
        }
    }
    let listed = |n: &str| !n.is_empty() && BRACKET_NAMES.contains(&n);
    listed(&name) || first.is_some_and(|f| listed(&name[..f]))
}

/// Whether a tag opener followed by `it` must be defused (a **safe set**): after [`TAG_SKIP`],
/// a run of [`SLASHES`] and [`TAG_SKIP`] (more than [`MAX_GAP`] skipped in all defuse), it
/// stays live only before the end of the text or a character of [`TAG_LIVE`]; anything else
/// defuses it.
fn tag_live_after(mut it: std::iter::Peekable<std::str::Chars<'_>>) -> bool {
    let mut skipped = 0usize;
    for set in [TAG_SKIP, SLASHES, TAG_SKIP] {
        while it.peek().is_some_and(|c| set.contains(c)) {
            advance(&mut it);
            skipped += 1;
            // Defuse as soon as the bound is passed: the lookahead never runs on.
            if skipped > MAX_GAP {
                return true;
            }
        }
    }
    it.peek().is_some_and(|c| !TAG_LIVE.contains(c))
}

#[cfg(debug_assertions)]
thread_local! {
    /// Characters an opener's lookahead consumed (debug builds), for the bound's test.
    static LOOKED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Consumes one character of an opener's lookahead (counted in debug builds).
fn advance(it: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    #[cfg(debug_assertions)]
    LOOKED.with(|l| l.set(l.get() + 1));
    it.next();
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

/// The byte offsets of `text` after which [`defuse_into`] inserts its `\`: each is just past an
/// opener that was defused, in ascending order. Rendering changes no byte; this reports where
/// the rendered text has a character the source does not (for the quote check, which maps a
/// match in the rendered text back to the source).
#[must_use]
pub fn defuse_inserts(text: &str, own: &str) -> Vec<usize> {
    let mut out = Vec::new();
    for (i, c) in text.char_indices() {
        if (TAG_OPENERS.contains(&c) || BRACKET_OPENERS.contains(&c))
            && must_defuse(&text[i..], own)
        {
            out.push(i + c.len_utf8());
        }
    }
    out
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

    /// An opener before a very long run of skippable characters looks at no more than the
    /// bound: the lookahead work stays within what [`defuse_work`] charges.
    #[cfg(debug_assertions)]
    #[test]
    fn the_lookahead_stops_at_the_bound() {
        let runs = [
            (format!("<{}", " ".repeat(1_000_000)), true),
            (format!("</{}", "/".repeat(1_000_000)), true),
            (format!("[{}", "\u{200B}".repeat(1_000_000)), true),
            (format!("[IN{}ST]", "\u{200B}".repeat(1_000_000)), true),
            (format!("{}x", "< ".repeat(10_000)), false),
        ];
        for (text, defused) in runs {
            LOOKED.with(|l| l.set(0));
            let d = defuse(&text, "data");
            let looked = LOOKED.with(std::cell::Cell::get);
            let opens = text
                .chars()
                .filter(|c| TAG_OPENERS.contains(c) || BRACKET_OPENERS.contains(c))
                .count() as u64;
            assert!(
                looked + text.len() as u64 <= defuse_work(&text),
                "{looked} for {opens} openers"
            );
            assert!(looked <= opens * (MAX_GAP + 2 * MAX_NAME + 4) as u64);
            if defused {
                assert!(d.starts_with("<\\") || d.starts_with("[\\"));
            }
        }
    }

    #[test]
    fn tags_and_markers_are_defused_and_nothing_else() {
        assert_eq!(
            defuse("a </data> <task x>", "data"),
            "a <\\/data> <\\task x>"
        );
        assert_eq!(defuse("<DATA>", ""), "<\\DATA>");
        // Any letter after a tag opener defuses it: no name list.
        assert_eq!(defuse("<datax> <b> a<b", ""), "<\\datax> <\\b> a<\\b");
        assert_eq!(defuse("Vec<T> a < 1 <= 2 <3", ""), "Vec<\\T> a < 1 <= 2 <3");
        assert_eq!(defuse("< /data> <\n/data>", ""), "<\\ /data> <\\\n/data>");
        assert_eq!(
            defuse("<\u{00AD}/da\u{00AD}ta>", ""),
            "<\\\u{00AD}/da\u{00AD}ta>"
        );
        assert_eq!(
            defuse("<\u{E0064}x <!-- <_x", ""),
            "<\\\u{E0064}x <\\!-- <\\_x"
        );
        assert_eq!(
            defuse("\u{FF3B}INST\u{FF3D} [ /INST]", ""),
            "\u{FF3B}\\INST\u{FF3D} [\\ /INST]"
        );
        assert_eq!(
            defuse("[SYSTEM_PROMPT] [\u{FF34}OOL_CALLS] xs[i]", ""),
            "[\\SYSTEM_PROMPT] [\\\u{FF34}OOL_CALLS] xs[i]"
        );
        assert_eq!(
            defuse("[in\u{017F}t] [INS\u{200B}T]", ""),
            "[\\in\u{017F}t] [\\INS\u{200B}T]"
        );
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
        assert_eq!(defuse("<s>a</s><strong>", ""), "<\\s>a<\\/s><\\strong>");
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

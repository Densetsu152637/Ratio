//! Stage 12: the shared framing vectors (`conformance/framing/vectors.jsonl`, chapter 10,
//! "Where cross-repository tests live") and properties of the framing rules over adversarial
//! inputs: framed text can never close its block early, fake another block, or open a role.

#![allow(
    clippy::format_push_string,
    clippy::assert_is_empty,
    reason = "test output built for messages"
)]

mod support;

use std::fs;
use std::path::Path;

use ratio_eval::prompt::framing::{self, HARNESS_TAGS};
use ratio_eval::prompt::{Plain, Role, render_plain};
use support::{J, normal};

/// The JSON escapes a vector's strings use.
fn unescape(s: &str) -> String {
    let mut out = String::new();
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('b') => out.push('\u{8}'),
            Some('f') => out.push('\u{c}'),
            Some('u') => {
                let hex: String = chars.by_ref().take(4).collect();
                out.extend(u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32));
            }
            Some(c) => out.push(c),
            None => {}
        }
    }
    out
}

fn field<'a>(o: &'a J, name: &str) -> Option<&'a J> {
    match o {
        J::Obj(items) => items.iter().find(|(k, _)| k == name).map(|(_, v)| v),
        _ => None,
    }
}

fn text(o: &J, name: &str) -> String {
    match field(o, name) {
        Some(J::Str(s)) => unescape(s),
        other => panic!("`{name}` is not a string: {other:?}"),
    }
}

fn texts(j: &J) -> Vec<String> {
    match j {
        J::Arr(items) => items
            .iter()
            .map(|i| match i {
                J::Str(s) => unescape(s),
                other => panic!("not a string: {other:?}"),
            })
            .collect(),
        other => panic!("not a list: {other:?}"),
    }
}

fn section(s: &J) -> Plain {
    let J::Obj(items) = s else {
        panic!("a section that is not an object")
    };
    let (k, v) = items
        .iter()
        .find(|(k, _)| k != "label")
        .expect("a section kind");
    let one = || match v {
        J::Str(x) => unescape(x),
        other => panic!("not a string: {other:?}"),
    };
    match k.as_str() {
        "system" => Plain::System(one()),
        "instruct" => Plain::Instruct(one()),
        "task" => Plain::Task(one()),
        "brief" => Plain::Brief(one()),
        "data" => Plain::Data {
            label: field(s, "label").map_or_else(|| "data".to_owned(), |_| text(s, "label")),
            text: one(),
        },
        "example" => {
            let t = texts(v);
            Plain::Example(t[0].clone(), t[1].clone())
        }
        "steps" => Plain::Steps(texts(v)),
        "note" => Plain::Note(one()),
        "format" => Plain::Format(one()),
        "context" => {
            let t = texts(v);
            let role = match t[0].as_str() {
                "user" => Role::User,
                "assistant" => Role::Assistant,
                "tool" => Role::Tool,
                _ => Role::System,
            };
            Plain::Context(role, t[1].clone())
        }
        other => panic!("an unknown section `{other}`"),
    }
}

#[test]
fn the_shared_framing_vectors_pass() {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../conformance/framing/vectors.jsonl");
    let all = fs::read_to_string(path).expect("the vectors");
    let mut failures = Vec::new();
    let mut kinds = std::collections::BTreeSet::new();
    for line in all.lines().filter(|l| !l.trim().is_empty()) {
        let v = normal(line);
        let name = text(&v, "name");
        let kind = text(&v, "kind");
        kinds.insert(kind.clone());
        let (got, want) = match kind.as_str() {
            "defuse" => {
                let own = field(&v, "own").map_or_else(String::new, |_| text(&v, "own"));
                (framing::defuse(&text(&v, "text"), &own), text(&v, "expect"))
            }
            "label" => (
                framing::clean_label(&text(&v, "label"), "data"),
                text(&v, "expect"),
            ),
            "data" => (
                framing::frame_data(&text(&v, "label"), &text(&v, "text")),
                text(&v, "expect"),
            ),
            "task" => (framing::frame_task(&text(&v, "text")), text(&v, "expect")),
            "render" => {
                let Some(J::Arr(sections)) = field(&v, "sections") else {
                    panic!("{name}: no sections")
                };
                let plain: Vec<Plain> = sections.iter().map(section).collect();
                let r = render_plain(&plain).expect("renders");
                let expect = field(&v, "expect").expect("an expectation");
                let mut got = format!("system: {}", r.system_text());
                for m in &r.messages {
                    got.push_str(&format!("\n{}: {}", m.role.name(), m.text()));
                }
                let mut want = format!("system: {}", text(expect, "system"));
                let Some(J::Arr(msgs)) = field(expect, "messages") else {
                    panic!("{name}: no messages")
                };
                for m in msgs {
                    want.push_str(&format!("\n{}: {}", text(m, "role"), text(m, "text")));
                }
                (got, want)
            }
            other => panic!("{name}: an unknown kind `{other}`"),
        };
        if got != want {
            failures.push(format!("{name}:\n  got  {got:?}\n  want {want:?}"));
        }
    }
    assert_eq!(
        kinds.into_iter().collect::<Vec<_>>(),
        ["data", "defuse", "label", "render", "task"],
        "every kind of vector is present"
    );
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

// ---- properties over adversarial inputs ----

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.next() % (n as u64)).unwrap_or(0)
    }
}

/// Text built from the pieces an attacker would use: tag openers and closers of every harness
/// tag in every case, role markers, quotes, escapes, control characters and Unicode.
fn adversarial(r: &mut Rng, pieces: usize) -> String {
    const BITS: &[&str] = &[
        "<",
        "</",
        "<\\",
        "<|",
        "\u{FF1C}",
        "\u{FE64}",
        "\u{FF5C}",
        "\u{FF0F}",
        "\u{200C}",
        "\u{2060}",
        "\u{FEFF}",
        "[",
        "[/",
        "INST]",
        "<<SYS>>",
        "s>",
        "think>",
        "start_of_turn>",
        "    ",
        "|>",
        ">",
        "\"",
        "'",
        "\n",
        "\r",
        "\t",
        "\u{0}",
        "\u{1b}",
        " ",
        "x",
        "_",
        "-",
        "/",
        "=",
        "label=\"",
        "from=\"",
        "é",
        "ｄ",
        "\u{200b}",
        "<!--",
        "-->",
        "&lt;",
        "im_start",
        "endoftext",
    ];
    let mut s = String::new();
    for _ in 0..pieces {
        match r.below(4) {
            0 => {
                let tag = HARNESS_TAGS[r.below(HARNESS_TAGS.len())];
                let cased: String = tag
                    .chars()
                    .map(|c| {
                        if r.below(2) == 0 {
                            c.to_ascii_uppercase()
                        } else {
                            c
                        }
                    })
                    .collect();
                s.push_str(["<", "</", "< ", "<<"][r.below(4)]);
                s.push_str(&cased);
                s.push_str([">", " ", "", "x", "\"", "/>"][r.below(6)]);
            }
            _ => s.push_str(BITS[r.below(BITS.len())]),
        }
    }
    s
}

const ZW: &[char] = &['\u{200B}', '\u{200C}', '\u{200D}', '\u{2060}', '\u{FEFF}'];
const OPENERS: &[char] = &['<', '\u{FF1C}', '\u{FE64}', '['];

/// The openers in `s` followed by `\`.
fn defused_openers(s: &str) -> usize {
    let v: Vec<char> = s.chars().collect();
    v.windows(2)
        .filter(|w| OPENERS.contains(&w[0]) && w[1] == '\\')
        .count()
}

/// `s` with every `\` right after an opener dropped.
fn strip_inserted(s: &str) -> String {
    let mut out = String::new();
    let mut prev = None;
    for c in s.chars() {
        if c == '\\' && prev.is_some_and(|p| OPENERS.contains(&p)) {
            prev = Some(c);
            continue;
        }
        out.push(c);
        prev = Some(c);
    }
    out
}

/// Whether `s` holds a live opener: a tag opener (`<`, `＜`, `﹤`) or `[` not followed by `\`
/// that, read liberally (zero-width characters dropped, one slash, whitespace), starts a role
/// bar, a listed name (harness tag, chat-template marker, `own`; `inst` after `[`), or a
/// listed name cut at a zero-width character, or a gap longer than 16. An oracle written apart
/// from the implementation.
fn live_tag(s: &str, own: &str) -> Option<usize> {
    for (i, c) in s.char_indices() {
        let tag = matches!(c, '<' | '\u{FF1C}' | '\u{FE64}');
        if !(tag || c == '[') {
            continue;
        }
        let after: String = s[i + c.len_utf8()..].chars().take(96).collect();
        if after.starts_with('\\') {
            continue;
        }
        let dropped: String = after.chars().filter(|c| !ZW.contains(c)).collect();
        if tag && dropped.starts_with(['|', '\u{FF5C}']) {
            return Some(i);
        }
        let mut gap = 0;
        let body = after.trim_start_matches(|c| ZW.contains(&c));
        let body = body.strip_prefix(['/', '\u{FF0F}']).unwrap_or(body);
        let rest = body.trim_start_matches(|c: char| {
            let skip = (c.is_whitespace() || ZW.contains(&c)) && gap <= 16;
            gap += usize::from(skip);
            skip
        });
        if gap > 16 {
            return Some(i);
        }
        let word = |t: &str| -> String {
            t.chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect::<String>()
                .to_ascii_lowercase()
        };
        let whole = word(&rest.chars().filter(|c| !ZW.contains(c)).collect::<String>());
        let cut = word(rest.split(ZW).next().unwrap_or(""));
        let listed = |n: &str| {
            !n.is_empty()
                && if tag {
                    HARNESS_TAGS.contains(&n)
                        || ["s", "sys", "start_of_turn", "end_of_turn", "think"].contains(&n)
                        || (!own.is_empty() && n == own)
                } else {
                    n == "inst"
                }
        };
        if listed(&whole) || listed(&cut) {
            return Some(i);
        }
    }
    None
}

/// The closing tags of `tag` in `s` (any case, at a name boundary).
fn closing(s: &str, tag: &str) -> usize {
    let lower = s.to_ascii_lowercase();
    let pat = format!("</{tag}");
    lower
        .match_indices(&pat)
        .filter(|(i, _)| {
            !lower[i + pat.len()..].starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
        })
        .count()
}

#[test]
fn framed_text_never_holds_a_live_tag_or_role_marker() {
    let mut r = Rng(0x9e37_79b9_7f4a_7c15);
    for round in 0..4000 {
        let pieces = 1 + r.below(if round % 50 == 0 { 2000 } else { 60 });
        let text = adversarial(&mut r, pieces);
        let label = {
            let n = 1 + r.below(40);
            adversarial(&mut r, n)
        };
        let d = framing::defuse(&text, "data");
        assert_eq!(live_tag(&d, "data"), None, "defused: {d:?} from {text:?}");
        // The data block: its head, a clean label, the defused body and one closing tag.
        let block = framing::frame_data(&label, &text);
        let head = format!("{}\n<data label=\"", framing::DATA_LINE);
        assert!(block.starts_with(&head), "{block:?}");
        let rest = &block[head.len()..];
        let (lab, body) = rest.split_once("\">\n").expect("the label closes");
        assert!(
            !lab.contains('"') && !lab.chars().any(char::is_control),
            "{lab:?}"
        );
        // At most 200 characters of the label, and the backslashes defusing put in.
        let inserted = defused_openers(lab);
        assert!(lab.chars().count() <= framing::MAX_LABEL_CHARS + inserted);
        assert_eq!(live_tag(lab, "data"), None, "label {lab:?}");
        let body = body
            .strip_suffix("\n</data>")
            .expect("the block closes last");
        assert_eq!(body, d);
        assert_eq!(
            closing(&block, "data"),
            1,
            "exactly one closing tag: {block:?}"
        );
        // Another agent's task: the same.
        let task = framing::frame_task(&text);
        let body = task
            .strip_prefix(&format!("{}\n<task from=\"agent\">\n", framing::TASK_LINE))
            .and_then(|t| t.strip_suffix("\n</task>"))
            .expect("the task block");
        assert_eq!(live_tag(body, "task"), None, "{body:?}");
        assert_eq!(closing(&task, "task"), 1, "{task:?}");
    }
}

#[test]
fn defusing_changes_nothing_but_what_could_open_a_tag() {
    let mut r = Rng(42);
    for _ in 0..2000 {
        let text = {
            let n = 1 + r.below(80);
            adversarial(&mut r, n)
        };
        let d = framing::defuse(&text, "");
        // Defusing only inserts a backslash right after a `<`: dropping every backslash that
        // follows a `<`, from both, gives the same text.
        let mut a = strip_inserted(&d);
        let mut b = strip_inserted(&text);
        while defused_openers(&a) > 0 || defused_openers(&b) > 0 {
            a = strip_inserted(&a);
            b = strip_inserted(&b);
        }
        assert_eq!(a, b, "{text:?} -> {d:?}");
        assert!(d.len() <= text.len() * 2 + 1);
        // Text with no opener is untouched.
        let plain: String = text.chars().filter(|c| !OPENERS.contains(c)).collect();
        assert_eq!(framing::defuse(&plain, ""), plain);
    }
}

#[test]
fn untrusted_parts_are_never_marked_trusted_when_rendered() {
    let mut r = Rng(7);
    for _ in 0..500 {
        let t = {
            let n = 1 + r.below(40);
            adversarial(&mut r, n)
        };
        let out = render_plain(&[
            Plain::Instruct("Summarise.".to_owned()),
            Plain::Data {
                label: t.clone(),
                text: t.clone(),
            },
            Plain::Brief(t.clone()),
            Plain::Context(Role::User, t.clone()),
        ])
        .expect("renders");
        for m in &out.messages {
            for p in &m.parts {
                assert_eq!(p.trusted, p.section == "instruct", "{p:?}");
                if p.section != "context" && p.section != "instruct" {
                    let own = if p.section == "data" { "data" } else { "task" };
                    let inner = p.text.split_once('\n').map_or("", |x| x.1);
                    let inner = inner.split_once('\n').map_or("", |x| x.1);
                    let inner = inner.rsplit_once('\n').map_or("", |x| x.0);
                    assert_eq!(live_tag(inner, own), None, "{:?}", p.text);
                }
            }
        }
        // The system message holds only trusted text (none here).
        assert!(out.system.is_empty());
    }
}

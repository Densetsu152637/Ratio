//! Quoted fields (chapter 03, `Quote`; chapter 05, "Quoted fields").
//!
//! A `Quote` in a structured reply's type is a string the model copied from the evidence it was
//! shown. The interpreter, never the model, decides whether it was: [`locate`] looks for the
//! model's string in the text of each evidence section, and a string that is found becomes a
//! `Quote` whose `text` is the **source's own characters**.
//!
//! # The match rule
//!
//! A *quote* is the model's string, a *haystack* a source text. Unless `exact` is set, both are
//! normalised, in this order:
//!
//! 1. the code points `U+200B`, `U+2063`, `U+3164`, `U+115F`, `U+1160` and `U+FFA0` (they render
//!    as nothing or as a blank) count as white space;
//! 2. every other `Default_Ignorable_Code_Point` ([`IGNORABLE`]) is deleted, then each maximal
//!    run of white space ([`is_space`]) becomes one `U+0020`;
//! 3. the curly single quotes become `'`, the curly double quotes `"`, and the dashes
//!    `U+2010` to `U+2015` and the minus `U+2212` become `-`, one code point to one;
//! 4. the quote only: leading and trailing `U+0020` are trimmed (an empty result is a miss).
//!
//! Case is never folded and there is no Unicode normalisation. The quote must then occur as a
//! contiguous run of the normalised haystack, searched in two forms of the section's text: its
//! own text, and the text as the model was shown it (with the `\` the framing inserts after an
//! opener), so a copy of either matches. A match in the shown form maps back to the source by
//! skipping the inserted characters. Hits are deduplicated by the source range they map to.
//!
//! # Offsets
//!
//! `start` is the source offset (in characters) of the first matched *kept* character: one that
//! is not deleted, not white space and not inserted by framing; `end` is just after the last.
//! White space and ignorables next to the span are outside `[start, end)`, a collapsed run
//! inside it is inside. With `exact` nothing is deleted or collapsed, so every matched code point
//! of the source is kept.
//!
//! # Work
//!
//! Searches are linear (Knuth–Morris–Pratt over code points), never regular expressions, so no
//! source makes a check quadratic. The work is charged before it runs
//! ([`normalise_steps`], [`quote_steps`]) and large checks run on the pool like any large pure
//! built-in ([`resolve`] is one).

use std::collections::BTreeMap;
use std::sync::Arc;

use ratio_ir::SectionKind;

use super::ask::Ctx;
use super::util::{self, arg, invalid};
use crate::error::RtError;
use crate::heap::Heap;
use crate::labels::Labels;
use crate::machine::Cx;
use crate::plist::List;
use crate::prepare::Prepared;
use crate::prompt::framing;
use crate::value::{Fault, Repr, Section, Value};

/// The most bytes of haystack (all of a call's sections together).
pub(crate) const MAX_HAYSTACK_BYTES: u64 = 4 * 1024 * 1024;
/// The most quotes in one reply.
pub(crate) const MAX_QUOTES: usize = 128;
/// `min_chars` when absent (the default of [`Opts`]).
pub(crate) const DEFAULT_MIN_CHARS: i64 = 4;
/// `max_chars` when absent (the default of [`Opts`]).
pub(crate) const DEFAULT_MAX_CHARS: i64 = 400;
/// The largest `max_chars` allowed.
pub(crate) const LIMIT_MAX_CHARS: i64 = 4000;
/// `Quote.matches` saturates here.
pub(crate) const MAX_MATCHES: usize = 1000;
/// How much of a quote a violation shows, in characters.
const SHOWN_CHARS: usize = 200;
/// A source offset of a character the framing inserted (it has none in the source).
const NO_OFFSET: u32 = u32::MAX;

/// The name of the internal pure built-in that resolves a reply's quotes.
pub(crate) const RESOLVE: &str = "model.resolve_quotes";

/// The `Default_Ignorable_Code_Point` ranges of chapter 05, framing rule 2.
const IGNORABLE: &[(u32, u32)] = &[
    (0x00AD, 0x00AD),
    (0x034F, 0x034F),
    (0x061C, 0x061C),
    (0x115F, 0x1160),
    (0x17B4, 0x17B5),
    (0x180B, 0x180F),
    (0x200B, 0x200F),
    (0x202A, 0x202E),
    (0x2060, 0x206F),
    (0x3164, 0x3164),
    (0xFE00, 0xFE0F),
    (0xFEFF, 0xFEFF),
    (0xFFA0, 0xFFA0),
    (0xFFF0, 0xFFF8),
    (0x1BCA0, 0x1BCA3),
    (0x1D173, 0x1D17A),
    (0xE0000, 0xE0FFF),
];

/// The ignorables that render as nothing or as a blank: they count as white space.
fn blank_rendering(c: char) -> bool {
    matches!(
        c,
        '\u{200B}' | '\u{2063}' | '\u{3164}' | '\u{115F}' | '\u{1160}' | '\u{FFA0}'
    )
}

/// White space for the match: Unicode `White_Space` and the blank-rendering ignorables.
fn is_space(c: char) -> bool {
    matches!(
        c,
        '\u{0009}'..='\u{000D}'
            | ' '
            | '\u{0085}'
            | '\u{00A0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200A}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202F}'
            | '\u{205F}'
            | '\u{3000}'
    ) || blank_rendering(c)
}

/// An ignorable the match deletes.
fn is_deleted(c: char) -> bool {
    let u = u32::from(c);
    !blank_rendering(c) && IGNORABLE.iter().any(|(lo, hi)| (*lo..=*hi).contains(&u))
}

/// The quote and dash folds, one code point to one.
fn fold(c: char) -> char {
    match c {
        '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}' => '\'',
        '\u{201C}' | '\u{201D}' | '\u{201E}' | '\u{201F}' => '"',
        '\u{2010}'..='\u{2015}' | '\u{2212}' => '-',
        c => c,
    }
}

/// The options of a check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Opts {
    /// Compare code points as they are.
    pub exact: bool,
    pub min_chars: usize,
    pub max_chars: usize,
}

impl Default for Opts {
    fn default() -> Opts {
        Opts {
            exact: false,
            min_chars: 4,
            max_chars: 400,
        }
    }
}

/// Why a quote was not found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Miss {
    NotFound,
    Empty,
    TooShort,
    TooLong,
}

impl Miss {
    pub(crate) fn code(self) -> i64 {
        match self {
            Miss::NotFound => 1,
            Miss::Empty => 2,
            Miss::TooShort => 3,
            Miss::TooLong => 4,
        }
    }

    pub(crate) fn from_code(c: i64) -> Option<Miss> {
        Some(match c {
            1 => Miss::NotFound,
            2 => Miss::Empty,
            3 => Miss::TooShort,
            4 => Miss::TooLong,
            _ => return None,
        })
    }

    /// The fixed message of a violation: the cause and the model's own quote (cut), never any
    /// text of a source.
    pub(crate) fn message(self, quote: &str, o: &Opts) -> String {
        let mut shown = String::new();
        crate::json::quote(&cut(quote), &mut shown);
        match self {
            Miss::NotFound => format!("not found in the source text, word for word: {shown}"),
            Miss::Empty => format!("empty after normalising white space: {shown}"),
            Miss::TooShort => format!("shorter than {} characters: {shown}", o.min_chars),
            Miss::TooLong => format!("longer than {} characters: {shown}", o.max_chars),
        }
    }
}

/// `quote` cut to at most [`SHOWN_CHARS`] characters.
fn cut(quote: &str) -> String {
    match quote.char_indices().nth(SHOWN_CHARS) {
        Some((at, _)) => format!("{}…", &quote[..at]),
        None => quote.to_owned(),
    }
}

/// A normalised text with, for each character, the source offset it came from.
pub(crate) struct Norm {
    pub chars: Vec<char>,
    pub raw: Vec<u32>,
}

/// `text` normalised (or, with `exact`, as it is). `inserts` are the byte offsets after which
/// the framing put a `\` (ascending); those characters have no source offset.
pub(crate) fn normalise(text: &str, inserts: &[usize], exact: bool) -> Norm {
    let mut chars: Vec<char> = Vec::with_capacity(text.len());
    let mut raw: Vec<u32> = Vec::with_capacity(text.len());
    let mut in_space = false;
    let mut put = |c: char, at: u32| {
        if exact {
            chars.push(c);
            raw.push(at);
        } else if is_space(c) {
            if !in_space {
                chars.push(' ');
                raw.push(at);
                in_space = true;
            }
        } else if !is_deleted(c) {
            in_space = false;
            chars.push(fold(c));
            raw.push(at);
        }
    };
    let mut next = inserts.iter().copied().peekable();
    for (i, (byte, c)) in text.char_indices().enumerate() {
        put(c, u32::try_from(i).unwrap_or(NO_OFFSET - 1));
        let after = byte + c.len_utf8();
        while next.peek() == Some(&after) {
            next.next();
            put('\\', NO_OFFSET);
        }
    }
    Norm { chars, raw }
}

/// A quote prepared for the search: its code points, the failure function of its search, or why
/// it is a miss at once.
pub(crate) struct Pat {
    pub chars: Vec<char>,
    fail: Vec<usize>,
    pub miss: Option<Miss>,
}

/// The pattern of `quote` under `o`.
pub(crate) fn pattern(quote: &str, o: &Opts) -> Pat {
    let mut pat = if o.exact {
        quote.chars().collect()
    } else {
        normalise(quote, &[], false).chars
    };
    if !o.exact {
        while pat.last() == Some(&' ') {
            pat.pop();
        }
        let lead = pat.iter().take_while(|c| **c == ' ').count();
        pat.drain(..lead);
    }
    let miss = if pat.is_empty() {
        Some(Miss::Empty)
    } else if pat.len() < o.min_chars {
        Some(Miss::TooShort)
    } else if pat.len() > o.max_chars {
        Some(Miss::TooLong)
    } else {
        None
    };
    let fail = if miss.is_none() {
        failure(&pat)
    } else {
        Vec::new()
    };
    Pat {
        chars: pat,
        fail,
        miss,
    }
}

/// The failure function of `p`.
fn failure(p: &[char]) -> Vec<usize> {
    let mut f: Vec<usize> = Vec::with_capacity(p.len());
    let mut k = 0usize;
    for (i, c) in p.iter().enumerate() {
        if i > 0 {
            while k > 0 && p.get(k) != Some(c) {
                k = f.get(k - 1).copied().unwrap_or(0);
            }
            if p.get(k) == Some(c) {
                k += 1;
            }
        }
        f.push(k);
    }
    f
}

/// The start of every occurrence of `p` in `h`, overlapping ones included, at most `cap`.
fn find_all(h: &[char], p: &[char], fail: &[usize], cap: usize) -> Vec<usize> {
    let mut out = Vec::new();
    if p.is_empty() {
        return out;
    }
    let mut k = 0usize;
    for (i, c) in h.iter().enumerate() {
        while k > 0 && p.get(k) != Some(c) {
            k = fail.get(k - 1).copied().unwrap_or(0);
        }
        if p.get(k) == Some(c) {
            k += 1;
        }
        if k == p.len() {
            out.push(i + 1 - k);
            if out.len() >= cap {
                break;
            }
        }
    }
    out
}

/// Where a match of `len` characters at `at` of `n` falls in the source: the first and last
/// kept characters, as source offsets (`end` exclusive), or `None` when none is kept.
fn span(n: &Norm, at: usize, len: usize, exact: bool) -> Option<(usize, usize)> {
    let kept = |k: usize| n.raw[k] != NO_OFFSET && (exact || n.chars[k] != ' ');
    let first = (at..at + len).find(|&k| kept(k))?;
    let last = (at..at + len).rev().find(|&k| kept(k))?;
    Some((n.raw[first] as usize, n.raw[last] as usize + 1))
}

/// What a check found.
#[derive(Debug)]
pub(crate) enum Found {
    Hit(Hit),
    Miss(Miss),
}

/// A quote found in the evidence.
#[derive(Debug)]
pub(crate) struct Hit {
    /// The first haystack with a hit (its index), and the source range of its first hit.
    pub source: usize,
    pub start: usize,
    pub end: usize,
    /// Every haystack with a hit, ascending.
    pub found: Vec<usize>,
    pub matches: usize,
}

/// A haystack as the check sees it.
pub(crate) struct Source<'a> {
    pub text: &'a str,
}

/// Checks every quote against the haystacks: for each, its hit or why it missed.
pub(crate) fn locate(hays: &[Source<'_>], quotes: &[&str], o: &Opts) -> Vec<Found> {
    let prepared: Vec<Pat> = quotes.iter().map(|q| pattern(q, o)).collect();
    // Per quote, per haystack: the source ranges found, by start.
    let mut hits: Vec<Vec<BTreeMap<usize, usize>>> = prepared
        .iter()
        .map(|_| vec![BTreeMap::new(); hays.len()])
        .collect();
    // The text as the program has it, then as the model was shown it: one form of one section
    // is held at a time.
    for shown in [false, true] {
        for (h, hay) in hays.iter().enumerate() {
            if prepared.iter().all(|p| p.miss.is_some()) {
                return prepared
                    .iter()
                    .map(|p| Found::Miss(p.miss.unwrap_or(Miss::NotFound)))
                    .collect();
            }
            let inserts = if shown {
                framing::defuse_inserts(hay.text, "data")
            } else {
                Vec::new()
            };
            // A section framing leaves as it is has no second form.
            if shown && inserts.is_empty() {
                continue;
            }
            let form = normalise(hay.text, &inserts, o.exact);
            for (q, p) in prepared.iter().enumerate() {
                if p.miss.is_some() {
                    continue;
                }
                for at in find_all(&form.chars, &p.chars, &p.fail, MAX_MATCHES + 1) {
                    if let Some((s, e)) = span(&form, at, p.chars.len(), o.exact) {
                        hits[q][h].entry(s).or_insert(e);
                    }
                }
            }
        }
    }
    prepared
        .iter()
        .zip(hits)
        .map(|(p, per)| found_of(p, &per))
        .collect()
}

/// What one quote found: its miss, or its hit in the first haystack that holds it.
fn found_of(p: &Pat, per: &[BTreeMap<usize, usize>]) -> Found {
    if let Some(m) = p.miss {
        return Found::Miss(m);
    }
    let found: Vec<usize> = per
        .iter()
        .enumerate()
        .filter(|(_, m)| !m.is_empty())
        .map(|(i, _)| i)
        .collect();
    let Some(&source) = found.first() else {
        return Found::Miss(Miss::NotFound);
    };
    let (&start, &end) = per[source].iter().next().unwrap_or((&0, &0));
    let matches = per
        .iter()
        .map(BTreeMap::len)
        .sum::<usize>()
        .min(MAX_MATCHES);
    Found::Hit(Hit {
        source,
        start,
        end,
        found,
        matches,
    })
}

/// The characters `start..end` of `text`.
pub(crate) fn slice_chars(text: &str, start: usize, end: usize) -> &str {
    let at = |n: usize| text.char_indices().nth(n).map_or(text.len(), |(b, _)| b);
    let (a, b) = (at(start), at(end));
    &text[a..b.max(a)]
}

/// The steps of normalising `bytes` of haystack, in both forms: `2 × (1 + ⌈H / 16⌉)`.
pub(crate) fn normalise_steps(bytes: u64) -> u64 {
    2 * (1 + bytes.div_ceil(16))
}

/// The steps of one quote's two searches over `bytes` of haystack: `2 × (1 + ⌈(H + q) / 64⌉)`.
pub(crate) fn quote_steps(bytes: u64, quote: u64) -> u64 {
    2 * (1 + bytes.saturating_add(quote).div_ceil(64))
}

// ---- the plan of a call ----

/// An evidence section.
#[derive(Debug)]
pub(crate) struct Hay {
    /// The section's label as the program wrote it.
    pub label: String,
    /// Its text as the source has it (what `model.fit` left of it), with the section's labels.
    pub text: Value,
}

/// What a call with a `Quote` in its type checks against.
#[derive(Debug)]
pub(crate) struct Plan {
    pub hays: Vec<Hay>,
    pub opts: Opts,
    /// Whether a miss costs a repair call while repairs remain.
    pub repair: bool,
    /// The total bytes of haystack.
    pub bytes: u64,
    /// The resolver's index in the built-ins table.
    pub resolver: u16,
}

/// What the call's evidence is.
pub(crate) enum Evidence<'a> {
    /// A prompt's `data` sections (`generate_as`, `generate_rated`, `cascade`).
    Prompt(&'a Value),
    /// `model.extract`'s one input.
    Input(&'a Value),
    /// A call that cannot check quotes: its type may hold none.
    Refused,
}

/// Whether the type `ty` holds a `Quote` anywhere (an enum's payloads included).
pub(crate) fn holds_quote(p: &Prepared, ty: u32) -> bool {
    fn walk(p: &Prepared, ty: u32, env: &[(String, u32)], seen: &mut Vec<(u32, Vec<u32>)>) -> bool {
        use ratio_ir::Type;
        if seen.len() > 4096 {
            return true;
        }
        let Some(t) = p.types.get(ty as usize) else {
            return false;
        };
        match t {
            Type::Quote => true,
            Type::Param(name) => env
                .iter()
                .find(|(n, _)| n == name)
                .is_some_and(|(_, t)| walk(p, *t, env, seen)),
            Type::Option(a)
            | Type::List(a)
            | Type::Task(a)
            | Type::Untrusted(a)
            | Type::Secret(a) => walk(p, *a, env, seen),
            Type::Map(a, b) => walk(p, *a, env, seen) || walk(p, *b, env, seen),
            Type::Tuple(ts) => ts.iter().any(|t| walk(p, *t, env, seen)),
            Type::Record(fields) => fields.iter().any(|f| walk(p, f.ty, env, seen)),
            Type::Enum(e, args) => {
                // The arguments as bound where the enum is named (an argument may itself be a
                // parameter of the enum around it).
                let resolved: Vec<u32> = args.clone();
                if seen.iter().any(|(s, a)| s == e && *a == resolved) {
                    return false;
                }
                seen.push((*e, resolved));
                let Some(en) = p.enums.get(*e as usize) else {
                    return false;
                };
                let inner: Vec<(String, u32)> = en
                    .params
                    .iter()
                    .cloned()
                    .zip(args.iter().map(|a| subst(p, *a, env)))
                    .collect();
                en.variants
                    .iter()
                    .any(|v| v.payload_ty.is_some_and(|pt| walk(p, pt, &inner, seen)))
            }
            _ => false,
        }
    }
    /// An enum argument that is a parameter of the enclosing enum, resolved through `env`.
    fn subst(p: &Prepared, a: u32, env: &[(String, u32)]) -> u32 {
        match p.types.get(a as usize) {
            Some(ratio_ir::Type::Param(name)) => {
                env.iter().find(|(n, _)| n == name).map_or(a, |(_, t)| *t)
            }
            _ => a,
        }
    }
    walk(p, ty, &[], &mut Vec::new())
}

/// The call's `opts.quote`: the options of the check, whether a miss costs a repair call, and
/// `ground` when given.
fn read_options(c: &Ctx, labels: Labels) -> Result<(Opts, bool, Option<Vec<String>>), RtError> {
    let bad = |m: &str| invalid(c, m, labels);
    let opts_arg = arg(c, "opts")
        .and_then(|o| o.field("quote"))
        .filter(|q| !q.is_none());
    let mut o = Opts::default();
    let mut repair = true;
    let mut ground: Option<Vec<String>> = None;
    if let Some(q) = &opts_arg {
        let flag = |n: &str| q.field(n).filter(|v| !v.is_none());
        if let Some(v) = flag("exact") {
            o.exact = v
                .as_bool()
                .ok_or_else(|| bad("`quote.exact` must be a Bool"))?;
        }
        if let Some(v) = flag("repair") {
            repair = v
                .as_bool()
                .ok_or_else(|| bad("`quote.repair` must be a Bool"))?;
        }
        let int = |n: &str, lo: i64, hi: i64, default: i64| -> Result<usize, RtError> {
            match flag(n) {
                None => Ok(usize::try_from(default).unwrap_or(0)),
                Some(v) => match v.as_int() {
                    Some(i) if (lo..=hi).contains(&i) => Ok(usize::try_from(i).unwrap_or(0)),
                    _ => Err(bad(&format!(
                        "`quote.{n}` must be an integer from {lo} to {hi}"
                    ))),
                },
            }
        };
        o.min_chars = int("min_chars", 1, LIMIT_MAX_CHARS, DEFAULT_MIN_CHARS)?;
        o.max_chars = int("max_chars", 1, LIMIT_MAX_CHARS, DEFAULT_MAX_CHARS)?;
        if o.min_chars > o.max_chars {
            return Err(bad("`quote.min_chars` is more than `quote.max_chars`"));
        }
        if let Some(g) = flag("ground") {
            let items = g
                .elements()
                .ok_or_else(|| bad("`quote.ground` must be a list of section labels"))?;
            let mut names = Vec::with_capacity(items.len());
            for i in &items {
                names.push(
                    i.as_text()
                        .ok_or_else(|| bad("`quote.ground` must be a list of section labels"))?
                        .to_owned(),
                );
            }
            ground = Some(names);
        }
    }
    Ok((o, repair, ground))
}

/// The text `data` sections of a prompt as haystacks, each as the model sees it.
fn data_candidates(
    c: &Ctx,
    heap: &Heap,
    own: Labels,
    sections: &[Section],
) -> Result<Vec<Hay>, RtError> {
    let mut candidates = Vec::new();
    for s in sections {
        if s.kind != SectionKind::Data || s.format.is_some() {
            continue;
        }
        let Some(text) = s.values.first().and_then(Value::as_text) else {
            continue;
        };
        let label = s
            .values
            .get(1)
            .and_then(Value::as_text)
            .unwrap_or("data")
            .to_owned();
        let labels = s.values.iter().fold(own, |l, x| l | x.quick());
        let kept = match s.kept {
            Some(k) if k <= text.len() && text.is_char_boundary(k) => &text[..k],
            _ => text,
        };
        let value = Value::new_text(heap, kept.to_owned())
            .map_err(|f| util::fault(c, f, labels))?
            .with_labels(labels);
        candidates.push(Hay { label, text: value });
    }
    Ok(candidates)
}

/// The candidates that are evidence: all of one, or those `quote.ground` names.
fn grounded(
    bad: &dyn Fn(&str) -> RtError,
    candidates: Vec<Hay>,
    ground: Option<Vec<String>>,
) -> Result<Vec<Hay>, RtError> {
    match ground {
        None if candidates.len() >= 2 => Err(bad(
            "the prompt has several text `data` sections: `quote.ground` must name              the ones that are evidence",
        )),
        None => Ok(candidates),
        Some(names) => {
            if names.is_empty() {
                return Err(bad("`quote.ground` names no section"));
            }
            if let Some(n) = names
                .iter()
                .find(|n| !candidates.iter().any(|h| h.label == **n))
            {
                return Err(bad(&format!(
                    "`quote.ground` names `{}`, which is no text `data` section of                      the prompt",
                    cut(n)
                )));
            }
            Ok(candidates
                .into_iter()
                .filter(|h| names.contains(&h.label))
                .collect())
        }
    }
}

/// The plan of a call whose result type is `ty`, or `None` when `ty` holds no `Quote`.
///
/// # Errors
///
/// `Invalid`, before any model call: a call that cannot check a quote with a `Quote` in its
/// type, evidence that is missing or not named, options out of range, or too much evidence.
pub(crate) fn plan(
    c: &Ctx,
    heap: &Heap,
    ty: u32,
    evidence: &Evidence<'_>,
) -> Result<Option<Arc<Plan>>, RtError> {
    if !holds_quote(&c.p, ty) {
        return Ok(None);
    }
    let name = &*c.builtin;
    let labels = util::args_labels(&c.args);
    let bad = |m: &str| invalid(c, m, labels);
    let resolver = crate::builtins::lookup(RESOLVE)
        .ok_or_else(|| bad("the quote resolver is missing from the built-ins"))?;
    let (o, repair, ground) = read_options(c, labels)?;
    let mut hays: Vec<Hay> = Vec::new();
    match evidence {
        Evidence::Refused => {
            return Err(bad(&format!(
                "`{name}` cannot check a `Quote`: the type holds one, and the call has no \
                 evidence to check it against"
            )));
        }
        Evidence::Input(input) => {
            if ground.is_some() {
                return Err(bad(
                    "`quote.ground` is not allowed for `model.extract`: its evidence is its input",
                ));
            }
            hays.push(Hay {
                label: "input".to_owned(),
                text: (*input).clone(),
            });
        }
        Evidence::Prompt(p) => {
            let Repr::Prompt(pd) = &p.repr else {
                return Err(bad("a `Quote` needs a prompt with `data` sections"));
            };
            let candidates = data_candidates(c, heap, p.labels(), &pd.sections)?;
            if candidates.is_empty() {
                return Err(bad(
                    "the result type holds a `Quote` and the prompt has no text `data` section                      to check it against",
                ));
            }
            hays = grounded(&bad, candidates, ground)?;
        }
    }
    let bytes = hays_bytes(&hays);
    if bytes > MAX_HAYSTACK_BYTES {
        return Err(bad(&format!(
            "the evidence is {bytes} bytes, over the {MAX_HAYSTACK_BYTES} a `Quote` is checked \
             against"
        )));
    }
    Ok(Some(Arc::new(Plan {
        hays,
        opts: o,
        repair,
        bytes,
        resolver,
    })))
}

/// The plan of a call whose evidence is these sections already chosen (`think.answer_from`'s
/// shown passages): the caller's `opts.quote` may change `exact`, `min_chars`, `max_chars` and
/// `repair`, and may not name sections (`ground`).
///
/// # Errors
///
/// `Invalid`: options out of range, `ground`, or more evidence than a `Quote` is checked
/// against.
pub(crate) fn plan_of(c: &Ctx, hays: Vec<Hay>) -> Result<Arc<Plan>, RtError> {
    let labels = util::args_labels(&c.args);
    let bad = |m: &str| invalid(c, m, labels);
    let resolver = crate::builtins::lookup(RESOLVE)
        .ok_or_else(|| bad("the quote resolver is missing from the built-ins"))?;
    let (opts, repair, ground) = read_options(c, labels)?;
    if ground.is_some() {
        return Err(bad(&format!(
            "`quote.ground` is not allowed for `{}`: its evidence is the passages it shows",
            c.builtin
        )));
    }
    let bytes = hays_bytes(&hays);
    if bytes > MAX_HAYSTACK_BYTES {
        return Err(bad(&format!(
            "the evidence is {bytes} bytes, over the {MAX_HAYSTACK_BYTES} a `Quote` is checked              against"
        )));
    }
    Ok(Arc::new(Plan {
        hays,
        opts,
        repair,
        bytes,
        resolver,
    }))
}

/// The bytes of text the sections hold.
fn hays_bytes(hays: &[Hay]) -> u64 {
    hays.iter()
        .map(|h| h.text.as_text().map_or(0, str::len) as u64)
        .sum()
}

impl Plan {
    /// The arguments of one call of the resolver for these `quotes` (strings): all the text in
    /// one string (the haystacks, then the quotes), its parts' byte lengths, the labels as
    /// written, and the options.
    ///
    /// # Errors
    ///
    /// The heap limit.
    pub(crate) fn call_args(&self, heap: &Heap, quotes: &[Value]) -> Result<Vec<Value>, Fault> {
        let mut blob = String::new();
        let mut lens: Vec<Value> = Vec::new();
        let mut labels: Vec<Value> = Vec::new();
        let mut all = Labels::NONE;
        for h in &self.hays {
            let t = h.text.as_text().unwrap_or_default();
            blob.push_str(t);
            lens.push(Value::int(i64::try_from(t.len()).unwrap_or(i64::MAX)));
            labels.push(Value::new_text(heap, h.label.clone())?);
            all |= h.text.quick();
        }
        for q in quotes {
            let t = q.as_text().unwrap_or_default();
            blob.push_str(t);
            lens.push(Value::int(i64::try_from(t.len()).unwrap_or(i64::MAX)));
            all |= q.quick();
        }
        let opts = vec![
            Value::int(i64::from(self.opts.exact)),
            Value::int(i64::try_from(self.opts.min_chars).unwrap_or(i64::MAX)),
            Value::int(i64::try_from(self.opts.max_chars).unwrap_or(i64::MAX)),
        ];
        Ok(vec![
            Value::new_text(heap, blob)?.with_labels(all),
            Value::new_list(List::from_vec(heap, lens)?),
            Value::new_list(List::from_vec(heap, labels)?),
            Value::new_list(List::from_vec(heap, opts)?),
        ])
    }

    /// The steps one attempt's quotes cost, less the resolver call's own one step.
    pub(crate) fn attempt_steps(&self, quotes: &[Value]) -> u64 {
        quotes
            .iter()
            .map(|q| quote_steps(self.bytes, q.as_text().map_or(0, str::len) as u64))
            .sum::<u64>()
            .saturating_sub(1)
    }
}

// ---- the resolver (a pure built-in, so a large check can run on the pool) ----

/// Reads the resolver's arguments: the texts (haystacks, then quotes), the labels and options.
struct Args<'a> {
    hays: Vec<&'a str>,
    quotes: Vec<&'a str>,
    labels: Vec<String>,
    opts: Opts,
}

fn read(args: &[Option<Value>]) -> Option<Args<'_>> {
    let blob = args.first()?.as_ref()?.as_text()?;
    let lens = args.get(1)?.as_ref()?.elements()?;
    let labels = args.get(2)?.as_ref()?.elements()?;
    let o = args.get(3)?.as_ref()?.elements()?;
    let k = labels.len();
    if lens.len() < k || o.len() != 3 {
        return None;
    }
    let mut at = 0usize;
    let mut texts = Vec::with_capacity(lens.len());
    for l in &lens {
        let n = usize::try_from(l.as_int()?).ok()?;
        texts.push(blob.get(at..at.checked_add(n)?)?);
        at += n;
    }
    let quotes = texts.split_off(k);
    let opts = Opts {
        exact: o[0].as_int()? != 0,
        min_chars: usize::try_from(o[1].as_int()?).ok()?,
        max_chars: usize::try_from(o[2].as_int()?).ok()?,
    };
    Some(Args {
        hays: texts,
        quotes,
        labels: labels
            .iter()
            .map(|l| l.as_text().map(str::to_owned))
            .collect::<Option<_>>()?,
        opts,
    })
}

/// The working memory a resolver call holds: one form of the largest haystack, a character
/// and a source offset (4 bytes each) per character.
pub(crate) fn scratch(args: &[Option<Value>]) -> u64 {
    let Some(lens) = args
        .get(1)
        .and_then(Option::as_ref)
        .and_then(Value::elements)
    else {
        return 0;
    };
    let k = args
        .get(2)
        .and_then(Option::as_ref)
        .and_then(Value::elements)
        .map_or(0, |l| l.len());
    let largest = lens
        .iter()
        .take(k)
        .filter_map(Value::as_int)
        .max()
        .unwrap_or(0);
    u64::try_from(largest).unwrap_or(0).saturating_mul(8)
}

/// `model.resolve_quotes(text, lengths, labels, options)`: the outcome of each quote of one
/// reply, in order: the `Quote` found, or the code of why it was not ([`Miss::code`]).
pub(crate) fn resolve(cx: &mut Cx<'_>, args: &[Option<Value>]) -> Result<Value, RtError> {
    let labels = args
        .iter()
        .flatten()
        .fold(Labels::NONE, |l, v| l | v.quick());
    let Some(a) = read(args) else {
        return Err(crate::error::raise(
            cx.p,
            crate::error::Kind::Invalid,
            "a malformed quote check",
            labels,
            cx.loc,
        ));
    };
    cx.work += a.hays.iter().map(|h| h.len() as u64).sum::<u64>() * 2 + 1;
    let hays: Vec<Source<'_>> = a.hays.iter().map(|t| Source { text: t }).collect();
    let found = locate(&hays, &a.quotes, &a.opts);
    let mut out = Vec::with_capacity(found.len());
    for f in found {
        out.push(match f {
            Found::Miss(m) => Value::int(m.code()),
            Found::Hit(h) => {
                let text = slice_chars(a.hays[h.source], h.start, h.end);
                quote_value(cx.heap, text, &a.labels[h.source], &h)
                    .map_err(|f| cx.fault(f, labels))?
            }
        });
    }
    let list = List::from_vec(cx.heap, out).map_err(|f| cx.fault(f, labels))?;
    Ok(Value::new_list(list).with_labels(labels))
}

/// The `Quote` value of a hit: the source's own text and the position it was found at.
pub(crate) fn quote_value(heap: &Heap, text: &str, label: &str, h: &Hit) -> Result<Value, Fault> {
    let int = |n: usize| Value::int(i64::try_from(n).unwrap_or(i64::MAX));
    let found: Vec<Value> = h.found.iter().map(|i| int(*i)).collect();
    // Fields in name order, as a layout wants them.
    let layout = Arc::new(crate::value::Layout {
        names: [
            "end", "found", "label", "matches", "source", "start", "text",
        ]
        .into_iter()
        .map(Arc::from)
        .collect(),
    });
    Value::quote_of(
        heap,
        layout,
        vec![
            int(h.end),
            Value::new_list(List::from_vec(heap, found)?),
            Value::new_text(heap, label.to_owned())?,
            int(h.matches),
            int(h.source),
            int(h.start),
            Value::new_text(heap, text.to_owned())?,
        ],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(hays: &[&str], quote: &str, o: &Opts) -> Option<(usize, usize, usize, Vec<usize>)> {
        let sources: Vec<Source<'_>> = hays.iter().map(|t| Source { text: t }).collect();
        match locate(&sources, &[quote], o).pop()? {
            Found::Hit(h) => Some((h.start, h.end, h.matches, h.found)),
            Found::Miss(_) => None,
        }
    }

    #[test]
    fn the_charges_follow_the_formulas() {
        assert_eq!(normalise_steps(0), 2);
        assert_eq!(normalise_steps(16), 4);
        assert_eq!(normalise_steps(17), 6);
        assert_eq!(quote_steps(0, 0), 2);
        assert_eq!(quote_steps(60, 4), 4);
        assert_eq!(quote_steps(60, 5), 6);
    }

    #[test]
    fn a_pattern_is_found_where_it_overlaps_itself() {
        let o = Opts {
            min_chars: 2,
            ..Opts::default()
        };
        assert_eq!(found(&["aaaa"], "aa", &o), Some((0, 2, 3, vec![0])));
        assert_eq!(found(&["abababab"], "abab", &o), Some((0, 4, 3, vec![0])));
        assert_eq!(found(&["abc"], "abd", &o), None);
    }

    #[test]
    fn the_failure_function_is_the_border_table() {
        let p: Vec<char> = "abcabd".chars().collect();
        assert_eq!(failure(&p), [0, 0, 0, 1, 2, 0]);
    }

    #[test]
    fn a_hit_in_both_forms_is_one_hit() {
        let o = Opts::default();
        assert_eq!(
            found(&["Vec<T> and Vec<T>"], "Vec<T>", &o).map(|h| h.2),
            Some(2)
        );
        // The inserted `\` is no character of the source.
        let shown = found(&["Vec<T>"], "Vec<\x5cT>", &o);
        assert_eq!(shown, Some((0, 6, 1, vec![0])));
    }

    #[test]
    fn offsets_count_characters() {
        let o = Opts::default();
        assert_eq!(
            found(&["\u{e9}\u{e8} \u{1f600} cat sat"], "cat sat", &o),
            Some((5, 12, 1, vec![0]))
        );
    }

    /// A `Quote` has no JSON a program can decode: the decoder says so (the checker refuses it
    /// first, `C0054`; this is the interpreter's own refusal for a value restored from a tape
    /// or a store).
    #[test]
    fn a_quote_is_never_decoded_from_json() {
        use std::sync::Arc;

        use ratio_names::{
            Loader, MemoryRegistry, PackageId, PackageName, QualifiedName, RelPath, Source as Src,
        };
        let package = PackageId::new(Src::User, PackageName::parse("app").unwrap());
        let mut registry = MemoryRegistry::new();
        let rel = RelPath::parse("main.ratio").unwrap();
        registry.set_entry(&package, rel.clone());
        registry.add_file(
            &package,
            rel,
            b"type T = { q: Quote }\nfn main(p: Prompt) -> Json { json.encode(model.generate_as::<T>(p)) }\n".to_vec(),
        );
        let builtin = MemoryRegistry::new();
        let loaded =
            Loader::new(&registry, &builtin).load(&QualifiedName::parse("user:app").unwrap());
        let checked = ratio_check::check(&loaded);
        assert!(checked.is_clean(), "{:?}", checked.diagnostics);
        let p: Arc<Prepared> =
            crate::prepare(&ratio_ir::lower(&loaded, &checked).unwrap()).unwrap();
        let ty = p
            .types
            .iter()
            .position(
                |t| matches!(t, ratio_ir::Type::Record(fs) if fs.iter().any(|f| f.name == "q")),
            )
            .and_then(|i| u32::try_from(i).ok())
            .unwrap();
        let heap = Heap::unmetered();
        let j = crate::json::parse(&heap, r#"{"q":"the cat sat"}"#, Labels::NONE).unwrap();
        match crate::json::decode(&p, &heap, &j, ty).unwrap() {
            Err(violations) => {
                assert!(
                    violations
                        .iter()
                        .any(|v| v.starts_with("/q: a `Quote` cannot be decoded")),
                    "{violations:?}"
                );
            }
            Ok(_) => panic!("a `Quote` was decoded from JSON"),
        }
    }
}

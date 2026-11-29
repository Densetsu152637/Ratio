//! The equivalence corpus (`conformance/equiv/`; chapter 06, `data`, "Loops and built-ins"):
//! each file holds loop forms (`fn loop_…`) and vectorised or built-in forms (`fn vec_…`) of
//! the same work over the same arguments, and says which relation of rules E-1 to E-5 holds
//! between them. The runner runs every form (twice, to check E-6: the same value, labels,
//! steps and heap peak every time) and asserts the relations, so a built-in that drifts from
//! its canonical loop fails here, not in a review.
//!
//! The header is the leading run of `// ` lines, ended by the first blank line (prose comments
//! follow it). Every line is one the syntax corpus runner accepts: `arg:` as it is, the rest
//! behind `case `.
//!
//! ```text
//! // arg: [1, secret 2, 3.5 * 4]             an argument for every form (see below); one line each
//! // case limits: steps 5000 call_depth 2   limits for every run (`steps`, `heap`, `call_depth`)
//! // case equiv: value                      every `vec_` form returns the loop's value (E-1)
//! // case equiv: labels =                   ... with equal labels at every level (E-3)
//! // case equiv: labels >=                  ... with labels containing the loop's (E-3)
//! // case equiv: steps <= +2                ... charged at most the loop's steps plus 2 (E-5)
//! // case equiv: steps =                    ... charged exactly the loop's steps (one IR)
//! // case equiv: error User at 2            both raise `User`, the message saying `at 2` (E-4)
//! // case equiv: error Budget steps         both raise `Budget { which: steps }`
//! // case equiv: error Invalid              both raise `Invalid`
//! // case equiv(vec_sum): steps <= -1       the relation for one `vec_` form only
//! // case loop: value 10                    what a form alone must do; the target is `loop` or
//! // case vec_fold: bits 0x40ed45c000000000   `vec` (every such form) or one function name.
//! //                                        Assertions: `ok`, `ok-or-error <kind> ...`,
//! //                                        `value <json>`, `bits 0x<hex>`, `finite`,
//! //                                        `scan secret|none`, `error <kind> [at <i> | <budget>]`
//! ```
//!
//! An argument is a value: an integer, a float (it has a `.` or an exponent), `true`, `false`,
//! a string, or a list `[v, v * n, …]` (`v * n` repeats `v` `n` times). A leading `secret`
//! gives a value the secret label (source 0), so `secret []` is an empty list with a label of
//! its own and `[1, secret 2]` has one labelled element. Plain values carry no label.
//!
//! Pairs 16, 17, 19 and 20 of the design run here with `either.or_raise` in place of `?` (and
//! `either.and_then` in place of a chain block), and since slice F with `?` and the chain block
//! themselves against those forms (`16g`, `16h`, `16i`, `17b`, `19d`, `20b`: one IR, so equal value,
//! labels and steps); pair 18 (`unwrap_or` against `??`) likewise. Pair 21 (in-place fast
//! paths) waits for the slice that adds them; pair 13 and the `par_map` pair run here because
//! the forms exist.

mod support;

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ratio_eval::{Labels, Limits, Outcome, Prepared, Value, to_json_text};
use support::{SECRET, normal};

fn corpus() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../conformance/equiv")
}

// ---- arguments ----

struct Reader<'a> {
    text: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn space(&mut self) {
        while self.text.get(self.at).is_some_and(u8::is_ascii_whitespace) {
            self.at += 1;
        }
    }

    fn eat(&mut self, byte: u8) -> bool {
        self.space();
        let found = self.text.get(self.at) == Some(&byte);
        if found {
            self.at += 1;
        }
        found
    }

    fn word(&mut self) -> String {
        self.space();
        let start = self.at;
        while self
            .text
            .get(self.at)
            .is_some_and(|b| b.is_ascii_alphanumeric() || b"+-._".contains(b))
        {
            self.at += 1;
        }
        String::from_utf8_lossy(&self.text[start..self.at]).into_owned()
    }

    fn value(&mut self) -> Result<Value, String> {
        self.space();
        if self.eat(b'[') {
            let mut items = Vec::new();
            while !self.eat(b']') {
                let item = self.value()?;
                let count = if self.eat(b'*') {
                    self.word()
                        .parse::<usize>()
                        .map_err(|_| "a repeat count".to_owned())?
                } else {
                    1
                };
                items.extend(std::iter::repeat_n(item, count));
                self.eat(b',');
            }
            return Value::list(items).map_err(|e| format!("{e:?}"));
        }
        if self.text.get(self.at) == Some(&b'"') {
            let start = self.at + 1;
            let end = self.text[start..]
                .iter()
                .position(|b| *b == b'"')
                .ok_or("an unterminated string")?
                + start;
            self.at = end + 1;
            return Ok(Value::text(&String::from_utf8_lossy(
                &self.text[start..end],
            )));
        }
        let word = self.word();
        if word == "secret" {
            return Ok(self.value()?.with_labels(SECRET));
        }
        match word.as_str() {
            "true" => Ok(Value::bool(true)),
            "false" => Ok(Value::bool(false)),
            _ if word.contains(['.', 'e', 'E']) => word
                .parse()
                .map(Value::float)
                .map_err(|_| format!("`{word}` is not a float")),
            _ => word
                .parse()
                .map(Value::int)
                .map_err(|_| format!("`{word}` is not a value")),
        }
    }
}

fn argument(text: &str) -> Result<Value, String> {
    let mut reader = Reader {
        text: text.as_bytes(),
        at: 0,
    };
    let value = reader.value()?;
    reader.space();
    if reader.at == text.len() {
        Ok(value)
    } else {
        Err(format!("trailing text after `{text}`"))
    }
}

// ---- the header ----

/// What one run must do, alone or in relation to the loop.
#[derive(Clone, Debug, PartialEq)]
enum Check {
    Ok,
    Value(String),
    Bits(u64),
    Finite,
    Scan(bool),
    Error(ErrorWant),
    OkOrError(ErrorWant),
    SameValue,
    Labels(bool),
    Steps(i64),
    /// Exactly the loop's steps: the two forms are one IR (slice F's sugar against what it
    /// desugars to).
    StepsEqual,
}

#[derive(Clone, Debug, PartialEq)]
struct ErrorWant {
    kind: String,
    at: Option<String>,
    budget: Option<String>,
}

struct Directive {
    /// The target: a function name, `loop` or `vec`; for `equiv`, the `vec_` function (if any).
    target: Option<String>,
    check: Check,
}

#[derive(Default)]
struct Case {
    args: Vec<Value>,
    limits: Limits,
    asserts: Vec<Directive>,
    relations: Vec<Directive>,
}

fn error_want(words: &[&str]) -> Result<ErrorWant, String> {
    let [kind, rest @ ..] = words else {
        return Err("`error` needs a kind".to_owned());
    };
    let (at, budget) = match rest {
        [] => (None, None),
        ["at", i] => (Some(format!("at {i}")), None),
        [which] => (None, Some((*which).to_owned())),
        _ => return Err(format!("cannot read `error {}`", words.join(" "))),
    };
    Ok(ErrorWant {
        kind: (*kind).to_owned(),
        at,
        budget,
    })
}

fn check_of(text: &str, relation: bool) -> Result<Check, String> {
    let words: Vec<&str> = text.split_whitespace().collect();
    Ok(match (words.as_slice(), relation) {
        (["ok"], false) => Check::Ok,
        (["value"], true) => Check::SameValue,
        (["value", rest @ ..], false) if !rest.is_empty() => {
            let start = text.find("value").unwrap_or(0) + "value".len();
            Check::Value(text[start..].trim().to_owned())
        }
        (["bits", hex], false) => Check::Bits(
            u64::from_str_radix(hex.trim_start_matches("0x"), 16)
                .map_err(|_| format!("bad bits `{hex}`"))?,
        ),
        (["finite"], false) => Check::Finite,
        (["scan", "secret"], false) => Check::Scan(true),
        (["scan", "none"], false) => Check::Scan(false),
        (["error", rest @ ..], _) => Check::Error(error_want(rest)?),
        (["ok-or-error", rest @ ..], false) => Check::OkOrError(error_want(rest)?),
        (["labels", "="], true) => Check::Labels(true),
        (["labels", ">="], true) => Check::Labels(false),
        (["steps", "="], true) => Check::StepsEqual,
        (["steps", "<=", k], true) => {
            Check::Steps(k.parse().map_err(|_| format!("bad step slack `{k}`"))?)
        }
        _ => return Err(format!("cannot read `{text}`")),
    })
}

fn limit_words(text: &str, limits: &mut Limits) -> Result<(), String> {
    let words: Vec<&str> = text.split_whitespace().collect();
    for pair in words.chunks(2) {
        let [name, n] = pair else {
            return Err(format!("`limits: {text}` is not name/number pairs"));
        };
        let n: u64 = n.parse().map_err(|_| format!("bad limit `{n}`"))?;
        match *name {
            "steps" => limits.steps = n,
            "heap" => limits.heap = n,
            "call_depth" => {
                limits.call_depth = u32::try_from(n).map_err(|_| format!("bad depth `{n}`"))?;
            }
            _ => return Err(format!("unknown limit `{name}`")),
        }
    }
    Ok(())
}

fn header(text: &str) -> Result<Case, String> {
    let mut case = Case::default();
    for line in text.lines() {
        let Some(rest) = line.strip_prefix("// ") else {
            break;
        };
        let Some(rest) = rest.strip_prefix("case ") else {
            if !rest.starts_with("arg: ") {
                return Err(format!("`{line}` is not a header directive"));
            }
            case.args.push(argument(rest["arg: ".len()..].trim())?);
            continue;
        };
        let Some((key, value)) = rest.split_once(": ") else {
            return Err(format!("`{line}` is not a header directive"));
        };
        let value = value.trim();
        match key {
            "limits" => limit_words(value, &mut case.limits)?,
            "equiv" => case.relations.push(Directive {
                target: None,
                check: check_of(value, true)?,
            }),
            _ if key.starts_with("equiv(") && key.ends_with(')') => {
                case.relations.push(Directive {
                    target: Some(key["equiv(".len()..key.len() - 1].to_owned()),
                    check: check_of(value, true)?,
                });
            }
            _ if key == "loop"
                || key == "vec"
                || key.starts_with("loop_")
                || key.starts_with("vec_") =>
            {
                case.asserts.push(Directive {
                    target: Some(key.to_owned()),
                    check: check_of(value, false)?,
                });
            }
            _ => return Err(format!("unknown directive `{key}`")),
        }
    }
    Ok(case)
}

// ---- running a form ----

/// A tree of labels, every node as the machine reads it (a container's labels reach what is
/// read out of it): the value, then its elements, parts or entries.
#[derive(Debug, PartialEq)]
struct Tree {
    labels: Labels,
    kids: Vec<Tree>,
}

fn tree(v: &Value) -> Tree {
    let kids: Vec<Value> = if let Some(items) = v.elements().or_else(|| v.parts()) {
        items
    } else if let Some(entries) = v.entries() {
        entries.into_iter().flat_map(|(k, x)| [k, x]).collect()
    } else {
        Vec::new()
    };
    Tree {
        labels: v.labels(),
        kids: kids.iter().map(tree).collect(),
    }
}

/// Whether `a` has at least the labels of `b` at every node (the shapes must match).
fn contains(a: &Tree, b: &Tree) -> bool {
    a.labels.contains(b.labels)
        && a.kids.len() == b.kids.len()
        && a.kids.iter().zip(&b.kids).all(|(x, y)| contains(x, y))
}

#[derive(Debug)]
enum Ended {
    Value(Value),
    Error {
        kind: String,
        budget: Option<String>,
        message: String,
    },
}

struct Ran {
    ended: Ended,
    steps: u64,
    heap: u64,
}

impl Ran {
    fn describe(&self, p: &Prepared) -> String {
        match &self.ended {
            Ended::Value(v) => to_json_text(p, v),
            Ended::Error {
                kind,
                budget,
                message,
            } => format!(
                "raised {kind} {} ({message:?})",
                budget.as_deref().unwrap_or("")
            ),
        }
    }
}

fn run_form(p: &Arc<Prepared>, name: &str, case: &Case) -> Ran {
    let finished = support::run_with(p, name, case.args.clone(), case.limits);
    let ended = match finished.outcome {
        Outcome::Returned(v) => Ended::Value(v),
        Outcome::Raised(e) => Ended::Error {
            kind: e.kind(p),
            budget: e.budget(p),
            message: e.message().unwrap_or_default(),
        },
    };
    Ran {
        ended,
        steps: finished.steps,
        heap: finished.heap_peak,
    }
}

/// E-6: the same program, data and engine give the same everything, twice.
fn same_run(p: &Prepared, first: &Ran, second: &Ran) -> bool {
    first.steps == second.steps
        && first.heap == second.heap
        && match (&first.ended, &second.ended) {
            (Ended::Value(one), Ended::Value(two)) => {
                to_json_text(p, one) == to_json_text(p, two) && tree(one) == tree(two)
            }
            (Ended::Error { .. }, Ended::Error { .. }) => {
                format!("{:?}", first.ended) == format!("{:?}", second.ended)
            }
            _ => false,
        }
}

fn value_of<'a>(ran: &'a Ran, who: &str, why: &mut Vec<String>) -> Option<&'a Value> {
    match &ran.ended {
        Ended::Value(v) => Some(v),
        Ended::Error { kind, message, .. } => {
            why.push(format!(
                "{who} raised {kind} ({message:?}), expected a value"
            ));
            None
        }
    }
}

fn check_error(who: &str, want: &ErrorWant, ran: &Ran, why: &mut Vec<String>) {
    let Ended::Error {
        kind,
        budget,
        message,
    } = &ran.ended
    else {
        why.push(format!("{who} returned, expected {}", want.kind));
        return;
    };
    if *kind != want.kind {
        why.push(format!(
            "{who} raised {kind} ({message:?}), expected {}",
            want.kind
        ));
    }
    if let Some(b) = &want.budget
        && budget.as_ref() != Some(b)
    {
        why.push(format!("{who} raised Budget {budget:?}, expected {b}"));
    }
    if let Some(at) = &want.at
        && !says(message, at)
    {
        why.push(format!(
            "{who}: the message {message:?} does not say `{at}`"
        ));
    }
}

/// Whether `message` says `at` as whole words (`at 2` is not `at 20`).
fn says(message: &str, at: &str) -> bool {
    message.match_indices(at).any(|(i, _)| {
        let before = message[..i].chars().next_back();
        let after = message[i + at.len()..].chars().next();
        !before.is_some_and(char::is_alphanumeric) && !after.is_some_and(char::is_alphanumeric)
    })
}

/// One form alone against an assertion.
fn check_alone(p: &Prepared, who: &str, check: &Check, ran: &Ran, why: &mut Vec<String>) {
    match check {
        Check::Error(want) => check_error(who, want, ran, why),
        Check::OkOrError(want) => {
            if matches!(ran.ended, Ended::Error { .. }) {
                check_error(who, want, ran, why);
            }
        }
        Check::Ok => {
            value_of(ran, who, why);
        }
        other => {
            let Some(v) = value_of(ran, who, why) else {
                return;
            };
            match other {
                Check::Value(want) => {
                    let got = to_json_text(p, v);
                    if normal(&got) != normal(want) {
                        why.push(format!("{who}: value {got}, expected {want}"));
                    }
                }
                Check::Bits(want) => match v.as_float() {
                    Some(f) if f.to_bits() == *want => {}
                    Some(f) => why.push(format!(
                        "{who}: bits {:#018x} ({f:?}), expected {want:#018x}",
                        f.to_bits()
                    )),
                    None => why.push(format!("{who}: not a Float")),
                },
                Check::Finite => {
                    if !v.as_float().is_some_and(f64::is_finite) {
                        why.push(format!("{who}: not a finite Float: {}", to_json_text(p, v)));
                    }
                }
                Check::Scan(secret) => {
                    if !v.summaries_hold() {
                        why.push(format!("{who}: a label summary misses a label"));
                    }
                    let got = !v.scan().is_empty();
                    if got != *secret || (*secret && !v.scan().contains(SECRET)) {
                        why.push(format!(
                            "{who}: expected {}, the result's labels are {:?}",
                            if *secret { "secret" } else { "none" },
                            v.scan()
                        ));
                    }
                }
                _ => {}
            }
        }
    }
}

/// One `vec_` form against the loop, for one relation.
fn check_relation(
    p: &Prepared,
    (loop_name, lp): (&str, &Ran),
    (vec_name, vp): (&str, &Ran),
    check: &Check,
    why: &mut Vec<String>,
) {
    let who = format!("{vec_name} against {loop_name}");
    match check {
        Check::Error(want) => {
            check_error(loop_name, want, lp, why);
            check_error(vec_name, want, vp, why);
        }
        Check::Steps(k) => {
            let (l, v) = (i64::try_from(lp.steps), i64::try_from(vp.steps));
            if let (Ok(l), Ok(v)) = (l, v)
                && v > l + k
            {
                why.push(format!("{who}: {v} steps, over the loop's {l} + {k}"));
            }
        }
        Check::StepsEqual => {
            if vp.steps != lp.steps {
                why.push(format!(
                    "{who}: {} steps, the loop's are {} (expected equal)",
                    vp.steps, lp.steps
                ));
            }
        }
        Check::SameValue | Check::Labels(_) => {
            let (Some(lv), Some(vv)) = (value_of(lp, loop_name, why), value_of(vp, vec_name, why))
            else {
                return;
            };
            if matches!(check, Check::SameValue) {
                let (l, v) = (to_json_text(p, lv), to_json_text(p, vv));
                if normal(&l) != normal(&v) {
                    why.push(format!("{who}: value {v}, the loop's is {l}"));
                }
            } else if let Check::Labels(equal) = check {
                let (lt, vt) = (tree(lv), tree(vv));
                let held = if *equal { lt == vt } else { contains(&vt, &lt) };
                if !held {
                    why.push(format!(
                        "{who}: labels {vt:?}, the loop's are {lt:?} (expected {})",
                        if *equal { "equal" } else { "a superset" }
                    ));
                }
            }
        }
        _ => why.push(format!("{who}: `{check:?}` is not a relation")),
    }
}

/// The names of the functions of `source` that start with `prefix`.
fn forms(source: &str, prefix: &str) -> Vec<String> {
    let head = format!("fn {prefix}");
    source
        .lines()
        .filter_map(|l| l.strip_prefix(head.as_str()))
        .filter_map(|rest| {
            let end = rest.find('(')?;
            Some(format!("{prefix}{}", &rest[..end]))
        })
        .collect()
}

fn targets(target: &str, name: &str) -> bool {
    target == name || target == name.split('_').next().unwrap_or("")
}

/// Runs one corpus file, returning its problems and a line per form for the report.
fn run_file(path: &Path, report: &mut Vec<String>) -> Vec<String> {
    let file = path.file_name().unwrap().to_string_lossy().into_owned();
    let source = fs::read_to_string(path).unwrap();
    let case = match header(&source) {
        Ok(c) => c,
        Err(e) => return vec![format!("{file}: {e}")],
    };
    let loaded = support::load_files(&[("main.ratio", &source)]);
    if !loaded.is_clean() {
        let syntax: Vec<String> = loaded
            .modules
            .iter()
            .flat_map(|m| m.syntax.iter().map(|d| format!("{d:?}")))
            .collect();
        return vec![format!(
            "{file}: does not load: {:?} {syntax:?}",
            loaded.diagnostics
        )];
    }
    let checked = ratio_check::check(&loaded);
    if !checked.is_clean() {
        let d: Vec<String> = checked
            .diagnostics
            .iter()
            .map(ToString::to_string)
            .collect();
        return vec![format!("{file}: does not check: {d:?}")];
    }
    let program = match ratio_ir::lower(&loaded, &checked) {
        Ok(p) => p,
        Err(e) => return vec![format!("{file}: does not lower: {e}")],
    };
    let p = ratio_eval::prepare(&program).unwrap();
    let (loops, vecs) = (forms(&source, "loop_"), forms(&source, "vec_"));
    let mut problems = Vec::new();
    if loops.is_empty() || vecs.is_empty() {
        problems.push("needs a `loop_` and a `vec_` form".to_owned());
    }
    let mut why = Vec::new();
    let mut runs = Vec::new();
    for name in loops.iter().chain(&vecs) {
        let (first, second) = (run_form(&p, name, &case), run_form(&p, name, &case));
        if !same_run(&p, &first, &second) {
            why.push(format!("{name}: two runs differ (E-6)"));
        }
        report.push(format!(
            "{file:<42} {name:<16} steps {:>8}  heap {:>9}  {}",
            first.steps,
            first.heap,
            first.describe(&p).chars().take(60).collect::<String>()
        ));
        runs.push((name.clone(), first));
    }
    if case.asserts.is_empty() && case.relations.is_empty() {
        why.push("asserts nothing: no `loop:`, `vec:` or `equiv:` directive".to_owned());
    }
    for d in &case.asserts {
        let target = d.target.as_deref().unwrap_or("");
        let mut matched = false;
        for (name, ran) in runs.iter().filter(|(n, _)| targets(target, n)) {
            matched = true;
            check_alone(&p, name, &d.check, ran, &mut why);
        }
        if !matched {
            why.push(format!("`{target}: {:?}` matches no form", d.check));
        }
    }
    for d in &case.relations {
        if let Some(t) = &d.target
            && !vecs.contains(t)
        {
            why.push(format!("`equiv({t})` names no `vec_` form"));
        }
        for (lname, lran) in runs.iter().filter(|(n, _)| loops.contains(n)) {
            for (vname, vran) in runs.iter().filter(|(n, _)| vecs.contains(n)) {
                if d.target.as_ref().is_none_or(|t| t == vname) {
                    check_relation(&p, (lname, lran), (vname, vran), &d.check, &mut why);
                }
            }
        }
    }
    problems.extend(why);
    problems
        .into_iter()
        .map(|m| format!("{file}: {m}"))
        .collect()
}

#[test]
fn the_equivalence_corpus_holds() {
    let mut paths: Vec<PathBuf> = fs::read_dir(corpus())
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "ratio"))
        .collect();
    paths.sort();
    assert!(
        paths.len() >= 20,
        "expected the equivalence corpus, found {} files",
        paths.len()
    );
    let (mut problems, mut report) = (Vec::new(), Vec::new());
    for path in &paths {
        problems.extend(run_file(path, &mut report));
    }
    let mut table = String::new();
    for line in &report {
        writeln!(table, "{line}").unwrap();
    }
    eprintln!("{table}");
    assert!(
        problems.is_empty(),
        "{} problem(s):\n{}",
        problems.len(),
        problems.join("\n")
    );
}

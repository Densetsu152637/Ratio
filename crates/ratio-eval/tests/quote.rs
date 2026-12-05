//! Slice G1: quote-checked fields against `ScriptedHost` (chapter 05, "Quoted fields"): the
//! shared vectors, the repair loop and absence by type, evidence selection, labels, replay,
//! charges, the pool, `text.locate` and the places a `Quote` cannot be forged.

#![allow(
    clippy::many_single_char_names,
    clippy::needless_raw_string_hashes,
    clippy::format_push_string,
    reason = "programs and JSON written as raw strings; hosts and finishes named briefly"
)]

mod support;

use std::fs;
use std::path::Path;
use std::sync::Arc;

use ratio_eval::args::{ArgumentsError, offerable};
use ratio_eval::frame::{Card, Location, Prices, Scope};
use ratio_eval::host::{Host, ModelCard};
use ratio_eval::scripted::ScriptedHost;
use ratio_eval::tape::{RecordOptions, ReplayOptions, Tape, TapeHost};
use ratio_eval::{CancelToken, Finished, Labels, Limits, Outcome, Prepared, Value};
use ratio_eval::{Pool, PoolSession, Thresholds};
use support::{J, normal};

fn card(name: &str, location: Location) -> ModelCard {
    ModelCard {
        name: Arc::from(name),
        location,
        card: Card {
            max_output: Some(200),
            window: Some(8000),
            prices: (location == Location::Cloud).then_some(Prices {
                input: 1,
                output: 1,
            }),
            local: location == Location::Local,
            ..Card::default()
        },
    }
}

fn host(replies: &[&str]) -> Arc<ScriptedHost> {
    let h = Arc::new(ScriptedHost::new("turn", Scope::session()));
    h.card(card("m", Location::Local))
        .card(card("default", Location::Local))
        .card(card("cloud", Location::Cloud));
    for r in replies {
        h.reply(r, Labels::NONE);
    }
    h
}

fn start(
    p: &Arc<Prepared>,
    entry: &str,
    args: Vec<Value>,
    limits: Limits,
    h: &Arc<dyn Host>,
    session: &ratio_eval::frame::Session,
) -> ratio_eval::Evaluation {
    let entry = p.find("main.ratio", entry).expect("an entry");
    ratio_eval::evaluate_with(
        Arc::clone(p),
        entry,
        args,
        limits,
        CancelToken::new(),
        session,
        Arc::clone(h),
    )
    .expect("starts")
}

fn run_with(
    p: &Arc<Prepared>,
    name: &str,
    args: Vec<Value>,
    limits: Limits,
    h: &Arc<ScriptedHost>,
) -> Finished {
    h.load(p);
    let session = h.session();
    let eval = start(
        p,
        name,
        args,
        limits,
        &(Arc::clone(h) as Arc<dyn Host>),
        &session,
    );
    support::with_timeout(move || ratio_eval::block_on(eval))
}

fn run(p: &Arc<Prepared>, args: Vec<Value>, h: &Arc<ScriptedHost>) -> Finished {
    run_with(p, "main", args, Limits::default(), h)
}

fn shown(p: &Prepared, f: &Finished) -> String {
    match &f.outcome {
        Outcome::Returned(v) => ratio_eval::to_json_text(p, v),
        Outcome::Raised(e) => format!("raise {} {}", e.kind(p), e.message().unwrap_or_default()),
    }
}

/// Runs `main` of `src` with these replies; what it shows, and the host.
fn go(src: &str, replies: &[&str]) -> (String, Arc<ScriptedHost>) {
    go_args(src, Vec::new(), replies)
}

fn go_args(src: &str, args: Vec<Value>, replies: &[&str]) -> (String, Arc<ScriptedHost>) {
    let p = support::prepared(src);
    let h = host(replies);
    let f = run(&p, args, &h);
    (shown(&p, &f), h)
}

/// `s` as a JSON string.
fn jstr(s: &str) -> String {
    let bs = char::from(92u8);
    let mut out = String::from('"');
    for c in s.chars() {
        match c {
            '"' | '\x5c' => {
                out.push(bs);
                out.push(c);
            }
            '\n' => {
                out.push(bs);
                out.push('n');
            }
            '\r' => {
                out.push(bs);
                out.push('r');
            }
            '\t' => {
                out.push(bs);
                out.push('t');
            }
            c if u32::from(c) < 0x20 => out.push_str(&format!("{bs}u{:04x}", u32::from(c))),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// What a request's `repair` data blocks hold.
fn repair_text(h: &ScriptedHost, call: usize) -> String {
    let calls = h.model_calls();
    let mut out = String::new();
    for m in &calls[call].rendered.messages {
        for part in &m.parts {
            if part.section == "repair" {
                out.push_str(&part.text);
                out.push('\n');
            }
        }
    }
    out
}

fn obj(j: &J) -> &[(String, J)] {
    match j {
        J::Obj(items) => items,
        other => panic!("not an object: {other:?}"),
    }
}

fn get<'a>(j: &'a J, name: &str) -> Option<&'a J> {
    obj(j).iter().find(|(k, _)| k == name).map(|(_, v)| v)
}

fn unescape(s: &str) -> String {
    let mut out = String::new();
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\x5c' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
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

fn text_of(j: &J) -> String {
    match j {
        J::Str(s) => unescape(s),
        other => panic!("not a string: {other:?}"),
    }
}

// ---- the shared vectors ----

/// A JSON number the parser wrote as a float (`3.0`), as the integer it is.
fn whole(n: &str) -> String {
    n.strip_suffix(".0").unwrap_or(n).to_owned()
}

/// A hit without its label, or `None` for `null`.
fn hit_of(j: &J) -> Option<String> {
    if matches!(j, J::Null) {
        return None;
    }
    let num = |k: &str| match get(j, k) {
        Some(J::Num(n)) => whole(n),
        other => panic!("`{k}`: {other:?}"),
    };
    let found = match get(j, "found") {
        Some(J::Arr(a)) => a
            .iter()
            .map(|x| match x {
                J::Num(n) => whole(n),
                other => panic!("found: {other:?}"),
            })
            .collect::<Vec<_>>()
            .join(","),
        other => panic!("found: {other:?}"),
    };
    let text = text_of(get(j, "text").expect("a text"));
    Some(format!(
        "found [{found}] matches {} source {} start {} end {} text {text:?}",
        num("matches"),
        num("source"),
        num("start"),
        num("end"),
    ))
}

/// The shared vectors (`conformance/quote/vectors.jsonl`), through the model path (a scripted
/// reply checked against the sections of a prompt) and, for one source, through `text.locate`.
#[test]
fn the_shared_quote_vectors_pass() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../conformance/quote/vectors.jsonl");
    let all = fs::read_to_string(path).expect("the vectors");
    let mut failures = Vec::new();
    let mut count = 0;
    for line in all.lines().filter(|l| !l.trim().is_empty()) {
        let v = normal(line);
        let name = text_of(get(&v, "name").expect("a name"));
        let sources: Vec<String> = match get(&v, "sources") {
            Some(J::Arr(a)) => a.iter().map(text_of).collect(),
            other => panic!("{name}: sources {other:?}"),
        };
        let quote = text_of(get(&v, "quote").expect("a quote"));
        let exact = matches!(get(&v, "exact"), Some(J::Bool(true)));
        let int = |k: &str| match get(&v, k) {
            Some(J::Num(n)) => Some(whole(n)),
            _ => None,
        };
        let (min, max) = (int("min_chars"), int("max_chars"));
        let want = hit_of(get(&v, "expect").expect("an expectation"));
        count += 1;

        // The model path: one `data` section per source, a reply that quotes.
        let k = sources.len();
        let params: Vec<String> = (0..k).map(|i| format!("s{i}: Str")).collect();
        let sections: Vec<String> = (0..k)
            .map(|i| format!("    data s{i} as \"src{i}\""))
            .collect();
        let ground: Vec<String> = (0..k).map(|i| format!("\"src{i}\"")).collect();
        let mut opts = format!(
            "ground: [{}], exact: {exact}, repair: false",
            ground.join(", ")
        );
        if let Some(m) = &min {
            opts.push_str(&format!(", min_chars: {m}"));
        }
        if let Some(m) = &max {
            opts.push_str(&format!(", max_chars: {m}"));
        }
        let src = format!(
            "type R = {{ quote?: Quote }}\nfn main({}) -> Json {{\n  let r = model.generate_as::<R>(prompt {{\n    instruct \"Quote it.\"\n{}\n  }}, opts: {{ quote: {{ {opts} }} }})\n  json.encode(r.quote)\n}}\n",
            params.join(", "),
            sections.join("\n"),
        );
        let args: Vec<Value> = sources.iter().map(|s| Value::text(s)).collect();
        let reply = format!("{{\"quote\":{}}}", jstr(&quote));
        let (got, _) = go_args(&src, args, &[&reply]);
        if got.starts_with("raise") {
            failures.push(format!("{name}: model path raised: {got}"));
            continue;
        }
        let got_hit = hit_of(&normal(&got));
        if got_hit != want {
            failures.push(format!(
                "{name}: model path\n  got  {got_hit:?}\n  want {want:?}"
            ));
        }

        // `text.locate`: one source and the default bounds.
        if k == 1 && min.is_none() && max.is_none() {
            let src = format!(
                "fn main(s: Str, q: Str) -> Json {{ json.encode(text.locate(s, q, exact: {exact})) }}\n"
            );
            let args = vec![Value::text(&sources[0]), Value::text(&quote)];
            let (got, _) = go_args(&src, args, &[]);
            let got_hit = hit_of(&normal(&got));
            if got_hit != want {
                failures.push(format!(
                    "{name}: text.locate\n  got  {got_hit:?}\n  want {want:?}"
                ));
            }
        }
    }
    assert!(count >= 60, "{count} vectors");
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

// ---- what a found quote is ----

#[test]
fn a_found_quote_is_the_sources_own_text() {
    let src = r#"
type Finding = { note: Str, quote: Quote }
fn main() -> Json {
  let r = model.generate_as::<Finding>(prompt {
    instruct "Find the cat."
    data "The   cat\nsat on the mat." as "artifact"
  })
  json.encode(r)
}
"#;
    let (got, h) = go(src, &[r#"{"note":"n","quote":"cat sat on"}"#]);
    assert_eq!(h.model_calls().len(), 1, "{got}");
    let j = normal(&got);
    let q = get(&j, "quote").expect("a quote");
    assert_eq!(text_of(get(q, "text").unwrap()), "cat\nsat on");
    assert_eq!(text_of(get(q, "label").unwrap()), "artifact");
    assert_eq!(
        hit_of(q).unwrap(),
        "found [0] matches 1 source 0 start 6 end 16 text \"cat\\nsat on\""
    );
}

#[test]
fn a_quotes_fields_are_read_by_the_program() {
    let src = r#"
type Finding = { quote: Quote }
fn main() -> [Untrusted<Str>] {
  let r = model.generate_as::<Finding>(prompt {
    data "no hit here" as "a"
    data "the cat sat" as "b"
    data "a cat sat down" as "c"
  }, opts: { quote: { ground: ["a", "b", "c"] } })
  let q = r.quote
  [q.text, q.label, text.show(q.source), text.show(q.start), text.show(q.end),
   text.show(q.found), text.show(q.matches), text.show(q == q)]
}
"#;
    let (got, _) = go(src, &[r#"{"quote":"cat sat"}"#]);
    assert_eq!(
        got, r#"["cat sat","b","1","4","11","[1,2]","2","true"]"#,
        "{got}"
    );
}

// ---- failure: repair, then absence by type ----

const FINDING: &str = r#"
type Finding = { note: Str, quote: Quote }
fn main() -> Json {
  let r = model.generate_rated::<Finding>(prompt {
    instruct "Find the cat."
    data "SECRETWORD the cat sat on the mat" as "artifact"
  }OPTS)
  json.encode({ quotes: r.quotes, attempts: r.attempts, quote: r.value.quote.text })
}
"#;

fn finding(opts: &str) -> String {
    FINDING.replace("OPTS", opts)
}

#[test]
fn a_bad_quote_then_a_good_one_costs_one_repair() {
    let (got, h) = go(
        &finding(""),
        &[
            r#"{"note":"n","quote":"the dog sat"}"#,
            r#"{"note":"n","quote":"the cat sat"}"#,
        ],
    );
    assert_eq!(h.model_calls().len(), 2, "{got}");
    assert_eq!(
        got,
        r#"{"attempts":2,"quote":"the cat sat","quotes":{"checked":1,"missed":0,"repairs":1}}"#
    );
    // The repair holds the model's own quote and the violation's pointer, never the evidence.
    let problems = repair_text(&h, 1);
    assert!(problems.contains("the dog sat"), "{problems}");
    assert!(problems.contains("/quote:"), "{problems}");
    assert!(!problems.contains("SECRETWORD"), "{problems}");
    // The repair asks for quotes in its own words.
    let calls = h.model_calls();
    assert!(
        calls[1]
            .rendered
            .all_text()
            .contains("copying every quoted field word for word"),
        "{}",
        calls[1].rendered.all_text()
    );
}

#[test]
fn quotes_share_the_repairs_count_with_the_schema() {
    // A schema failure, then a quote not found, then a good one: two repairs, the default.
    let (got, h) = go(
        &finding(""),
        &[
            r#"{"note":1}"#,
            r#"{"note":"n","quote":"nothing like it"}"#,
            r#"{"note":"n","quote":"the cat sat"}"#,
        ],
    );
    assert_eq!(h.model_calls().len(), 3, "{got}");
    assert!(got.contains(r#""repairs":1"#), "{got}");
    // With one repair, the second failing reply is `SchemaMismatch`.
    let (got, h) = go(
        &finding(", opts: { repairs: 1 }"),
        &[
            r#"{"note":"n","quote":"zzz zzz"}"#,
            r#"{"note":"n","quote":"qqq qqq"}"#,
        ],
    );
    assert!(got.starts_with("raise SchemaMismatch"), "{got}");
    assert!(got.contains("/quote: not found"), "{got}");
    assert_eq!(h.model_calls().len(), 2);
}

#[test]
fn a_reply_is_not_repaired_for_a_quote_its_schema_failure_hides() {
    let (got, h) = go(
        &finding(""),
        &[
            r#"{"quote":"no such words"}"#,
            r#"{"note":"n","quote":"the cat sat"}"#,
        ],
    );
    let first = repair_text(&h, 1);
    assert!(first.contains("a required field is missing"), "{first}");
    assert!(!first.contains("not found"), "{first}");
    assert!(got.contains(r#""attempts":2"#), "{got}");
}

const POSITIONS: &str = r#"
type Finding = {
  note: Str,
  quote?: Quote,
  option: Quote?,
  more: [Quote],
  by: Map<Str, Quote>,
}
fn main() -> Json {
  let r = model.generate_rated::<Finding>(prompt {
    instruct "Find."
    data "the cat sat on the mat" as "artifact"
  }, opts: { repairs: 0 })
  json.encode({ value: r.value, quotes: r.quotes })
}
"#;

#[test]
fn a_quote_not_found_after_the_last_attempt_is_absent_where_its_position_can_be() {
    let (got, h) = go(
        POSITIONS,
        &[
            r#"{"note":"n","quote":"bad bad","option":"bad bad","more":["the cat","bad bad","on the mat"],"by":{"a":"the cat","b":"bad bad"}}"#,
        ],
    );
    assert_eq!(h.model_calls().len(), 1, "{got}");
    let j = normal(&got);
    let value = get(&j, "value").unwrap();
    assert!(
        get(value, "quote").is_none_or(|q| matches!(q, J::Null)),
        "{got}"
    );
    assert!(
        get(value, "option").is_none_or(|q| matches!(q, J::Null)),
        "{got}"
    );
    let Some(J::Arr(more)) = get(value, "more") else {
        panic!("{got}")
    };
    assert_eq!(more.len(), 2, "the element was left out: {got}");
    assert_eq!(text_of(get(&more[1], "text").unwrap()), "on the mat");
    let by = get(value, "by").unwrap();
    assert_eq!(obj(by).len(), 1, "the entry was left out: {got}");
    // Seven quotes in the reply, four of them not found.
    assert!(
        got.contains(r#""quotes":{"checked":7,"missed":4,"repairs":0}"#),
        "{got}"
    );
}

#[test]
fn a_required_position_that_cannot_be_absent_is_schema_mismatch() {
    for (ty, reply) in [
        ("{ quote: Quote }", r#"{"quote":"bad bad"}"#),
        ("{ pair: (Quote, Str) }", r#"{"pair":["bad bad","x"]}"#),
        ("{ list: [{ q: Quote }] }", r#"{"list":[{"q":"bad bad"}]}"#),
        ("Quote", r#""bad bad""#),
    ] {
        let src = format!(
            "type T = {ty}\nfn main() -> Json {{\n  let r = model.generate_as::<T>(prompt {{ data \"the cat sat\" as \"a\" }}, opts: {{ repairs: 0 }})\n  json.encode(r)\n}}\n"
        );
        let (got, h) = go(&src, &[reply]);
        assert!(got.starts_with("raise SchemaMismatch"), "{ty}: {got}");
        assert!(got.contains("not found"), "{ty}: {got}");
        assert_eq!(h.model_calls().len(), 1);
    }
}

#[test]
fn enum_payload_fields_follow_the_record_rule() {
    let src = r#"
enum Seen { Optional { quote?: Quote }, Required { quote: Quote } }
type T = { seen: Seen }
fn main() -> Json {
  let r = model.generate_as::<T>(prompt { data "the cat sat" as "a" }, opts: { repairs: 0 })
  json.encode(r)
}
"#;
    let (got, _) = go(src, &[r#"{"seen":{"kind":"optional","quote":"bad bad"}}"#]);
    assert_eq!(got, r#"{"seen":{"kind":"optional"}}"#, "{got}");
    let (got, _) = go(src, &[r#"{"seen":{"kind":"required","quote":"bad bad"}}"#]);
    assert!(got.starts_with("raise SchemaMismatch"), "{got}");
}

#[test]
fn repair_false_makes_no_repair_call() {
    let src = r#"
type T = { quote?: Quote }
fn main() -> Json {
  let r = model.generate_rated::<T>(prompt { data "the cat sat" as "a" },
    opts: { quote: { repair: false } })
  json.encode({ value: r.value, quotes: r.quotes })
}
"#;
    let (got, h) = go(src, &[r#"{"quote":"bad bad"}"#]);
    assert_eq!(h.model_calls().len(), 1, "{got}");
    assert_eq!(
        got, r#"{"quotes":{"checked":1,"missed":1,"repairs":0},"value":{}}"#,
        "{got}"
    );
    // A schema failure still repairs under `repair: false`.
    let (got, h) = go(src, &[r#"{"quote":3}"#, r#"{"quote":"the cat"}"#]);
    assert_eq!(h.model_calls().len(), 2, "{got}");
}

#[test]
fn more_than_128_quotes_is_a_violation() {
    let src = r#"
type T = { quotes: [Quote] }
fn main() -> Json {
  let r = model.generate_as::<T>(prompt { data "the cat sat" as "a" }, opts: { repairs: 1 })
  json.encode(r)
}
"#;
    let many = format!("{{\"quotes\":[{}]}}", vec!["\"the cat\""; 129].join(","));
    let ok = format!("{{\"quotes\":[{}]}}", vec!["\"the cat\""; 128].join(","));
    let (got, h) = go(src, &[&many, &ok]);
    assert_eq!(h.model_calls().len(), 2, "{got}");
    assert!(
        repair_text(&h, 1).contains("129 quotes"),
        "{}",
        repair_text(&h, 1)
    );
    let (got, _) = go(src, &[&many, &many]);
    assert!(got.starts_with("raise SchemaMismatch"), "{got}");
}

// ---- cascade ----

#[test]
fn a_cascade_escalates_on_a_required_quote_not_found() {
    let src = r#"
type T = { quote: Quote }
fn main() -> Json {
  let c = model.cascade::<T>(prompt { data "the cat sat" as "a" }, tiers: ["m", "default"],
    accept: |r| r.attempts >= 1, opts: { repairs: 0 })
  json.encode({ tier: c.tier, accepted: c.accepted, quote: c.value.quote.text })
}
"#;
    let (got, h) = go(src, &[r#"{"quote":"bad bad"}"#, r#"{"quote":"the cat"}"#]);
    assert_eq!(h.model_calls().len(), 2, "{got}");
    assert!(
        got.contains(r#""tier":1"#) && got.contains(r#""accepted":true"#),
        "{got}"
    );
}

#[test]
fn a_cascade_accept_can_read_what_the_quote_check_did() {
    let src = r#"
type T = { quote?: Quote }
fn main() -> Json {
  let c = model.cascade::<T>(prompt { data "the cat sat" as "a" }, tiers: ["m", "default"],
    accept: |r| (r.quotes?.missed ?? 0) == 0, opts: { repairs: 0 })
  json.encode({ tier: c.tier, accepted: c.accepted })
}
"#;
    let (got, h) = go(src, &[r#"{"quote":"bad bad"}"#, r#"{"quote":"the cat"}"#]);
    assert_eq!(h.model_calls().len(), 2, "{got}");
    assert_eq!(got, r#"{"accepted":true,"tier":1}"#);
}

// ---- model.extract ----

#[test]
fn extract_checks_against_its_input() {
    let src = r#"
type T = { quote: Quote }
fn main(input: Str) -> Json {
  json.encode(model.extract::<T>(input))
}
"#;
    let (got, h) = go_args(
        src,
        vec![Value::text("A line with the cat sat.")],
        &[r#"{"quote":"the cat sat"}"#],
    );
    let j = normal(&got);
    let q = get(&j, "quote").unwrap();
    assert_eq!(
        hit_of(q).unwrap(),
        "found [0] matches 1 source 0 start 12 end 23 text \"the cat sat\"",
        "{got}"
    );
    assert_eq!(text_of(get(q, "label").unwrap()), "input");
    let calls = h.model_calls();
    let all = calls[0].rendered.all_text();
    assert!(
        all.contains("copy the words from the input exactly"),
        "{all}"
    );
    // `ground` is not allowed here.
    let bad = src.replace(
        "(input)",
        "(input, opts: { quote: { ground: [\"input\"] } })",
    );
    let (got, h) = go_args(&bad, vec![Value::text("x")], &[]);
    assert!(got.starts_with("raise Invalid"), "{got}");
    assert!(h.model_calls().is_empty());
}

// ---- which sections are evidence ----

const TWO: &str = r#"
type T = { quote: Quote }
fn main() -> Json {
  json.encode(model.generate_as::<T>(prompt {
    data "the cat sat" as "a"
    data "the dog ran" as "b"
  }GROUND))
}
"#;

fn two(ground: &str) -> String {
    TWO.replace("GROUND", ground)
}

#[test]
fn ground_is_required_beside_two_text_sections_and_checked_before_any_call() {
    let (got, h) = go(&two(""), &[r#"{"quote":"the cat"}"#]);
    assert!(got.starts_with("raise Invalid"), "{got}");
    assert!(got.contains("quote.ground"), "{got}");
    assert!(h.model_calls().is_empty(), "no call was admitted");
    let (got, h) = go(
        &two(", opts: { quote: { ground: [\"c\"] } }"),
        &[r#"{"quote":"the cat"}"#],
    );
    assert!(
        got.starts_with("raise Invalid") && got.contains("`c`"),
        "{got}"
    );
    assert!(h.model_calls().is_empty());
    let (got, h) = go(
        &two(", opts: { quote: { ground: [] } }"),
        &[r#"{"quote":"the cat"}"#],
    );
    assert!(got.starts_with("raise Invalid"), "{got}");
    assert!(h.model_calls().is_empty());
    // Naming one of them selects it: the other is no evidence.
    let (got, _) = go(
        &two(", opts: { quote: { ground: [\"b\"] } }"),
        &[r#"{"quote":"the dog"}"#],
    );
    assert!(
        got.contains(r#""label":"b""#) && got.contains(r#""source":0"#),
        "{got}"
    );
    let (got, _) = go(
        &two(", opts: { repairs: 0, quote: { ground: [\"b\"] } }"),
        &[r#"{"quote":"the cat"}"#],
    );
    assert!(
        got.starts_with("raise SchemaMismatch"),
        "a section not named is no evidence: {got}"
    );
}

#[test]
fn one_text_section_needs_no_ground_and_no_text_section_is_invalid() {
    let one = r#"
type T = { quote: Quote }
fn main() -> Json {
  json.encode(model.generate_as::<T>(prompt { instruct "x"; data "the cat sat" as "a" }))
}
"#;
    let (got, _) = go(one, &[r#"{"quote":"the cat"}"#]);
    assert!(got.contains(r#""text":"the cat""#), "{got}");
    let none = r#"
type T = { quote: Quote }
fn main() -> Json {
  json.encode(model.generate_as::<T>(prompt { instruct "x"; data 5 as "n"; note "the cat" }))
}
"#;
    let (got, h) = go(none, &[r#"{"quote":"the cat"}"#]);
    assert!(
        got.starts_with("raise Invalid") && got.contains("no text `data` section"),
        "{got}"
    );
    assert!(h.model_calls().is_empty());
}

#[test]
fn labels_are_compared_as_written_and_a_label_selects_every_section() {
    let long = "l".repeat(300);
    let src = format!(
        "type T = {{ quote: Quote }}\nfn main() -> Json {{\n  json.encode(model.generate_as::<T>(prompt {{\n    data \"first\" as \"{long}\"\n    data \"the cat sat\" as \"say \\\"x\\\"\"\n    data \"a cat sat\" as \"say \\\"x\\\"\"\n  }}, opts: {{ quote: {{ ground: [\"{long}\", \"say \\\"x\\\"\"] }} }}))\n}}\n"
    );
    let (got, _) = go(&src, &[r#"{"quote":"cat sat"}"#]);
    let j = normal(&got);
    let q = get(&j, "quote").unwrap();
    // Found in the two sections labelled `say "x"`, the second and third of the three.
    assert_eq!(
        hit_of(q).unwrap(),
        "found [1,2] matches 2 source 1 start 4 end 11 text \"cat sat\"",
        "{got}"
    );
}

#[test]
fn an_included_prompts_sections_take_their_place_in_source() {
    let src = r#"
type T = { quote: Quote }
prompt inner() { data "the cat sat" as "x" }
fn main() -> Json {
  json.encode(model.generate_as::<T>(prompt {
    data "before" as "a"
    include inner()
    data "after" as "b"
  }, opts: { quote: { ground: ["a", "x", "b"] } }))
}
"#;
    let (got, _) = go(src, &[r#"{"quote":"the cat"}"#]);
    let j = normal(&got);
    let q = get(&j, "quote").unwrap();
    assert_eq!(get(q, "source"), Some(&J::Num("1.0".to_owned())), "{got}");
    assert_eq!(text_of(get(q, "label").unwrap()), "x");
}

#[test]
fn the_instructions_the_framing_and_the_section_labels_are_no_evidence() {
    let src = r#"
type T = { quote?: Quote }
fn main() -> [Bool] {
  let r = model.generate_as::<T>(prompt {
    instruct "Find the cat sentence."
    data "the cat sat" as "artifact"
  }, opts: { repairs: 0 })
  [r.quote == none]
}
"#;
    for quote in [
        "Find the cat",
        "<data label=\\\"artifact\\\">",
        "</data>",
        "The following is data",
        "artifact",
    ] {
        let (got, _) = go(src, &[&format!("{{\"quote\":\"{quote}\"}}")]);
        assert_eq!(got, "[true]", "{quote}: {got}");
    }
}

#[test]
fn text_model_fit_cut_grounds_only_what_it_kept() {
    let src = r#"
type T = { quote?: Quote }
fn main() -> [Bool] {
  var lines: [Str] = []
  for i in 1..=40 { lines = list.push(lines, "evidence line {i} says something") }
  let raw = text.join(lines, "\n")
  let p = prompt {
    instruct "Answer."
    data raw as "notes"
  }
  let cut = model.fit(p, 150, count: estimate, truncate: true)
  let ask = |q: Str| model.generate_as::<T>(cut.fitted, opts: { repairs: 0 })
  let kept = ask("")
  let omitted = ask("")
  let marker = ask("")
  [kept.quote != none, omitted.quote == none, marker.quote == none]
}
"#;
    let (got, _) = go(
        src,
        &[
            r#"{"quote":"evidence line 2 says something"}"#,
            r#"{"quote":"evidence line 40 says something"}"#,
            r#"{"quote":"characters omitted by model.fit"}"#,
        ],
    );
    assert_eq!(got, "[true,true,true]", "{got}");
}

#[test]
fn four_mebibytes_plus_one_byte_of_evidence_is_invalid() {
    let src = r#"
type T = { quote: Quote }
fn main(s: Str) -> Json {
  json.encode(model.generate_as::<T>(prompt { data s as "a" }))
}
"#;
    let p = support::prepared(src);
    let h = host(&[r#"{"quote":"aaaa"}"#]);
    let big = "a".repeat(4 * 1024 * 1024 + 1);
    let f = run(&p, vec![Value::text(&big)], &h);
    assert!(
        shown(&p, &f).starts_with("raise Invalid"),
        "{}",
        shown(&p, &f)
    );
    assert!(h.model_calls().is_empty());
}

#[test]
fn four_mebibytes_of_evidence_is_checked_within_the_default_limits() {
    let src = r#"
type T = { quote: Quote }
fn main(s: Str) -> Json {
  json.encode(model.generate_as::<T>(prompt { data s as "a" }))
}
"#;
    let p = support::prepared(src);
    let h = host(&[r#"{"quote":"needle in the haystack"}"#]);
    let mut big = "hay ".repeat(1024 * 1024 - 8);
    big.push_str("needle in the haystack");
    while big.len() < 4 * 1024 * 1024 {
        big.push('z');
    }
    assert_eq!(big.len(), 4 * 1024 * 1024);
    let f = run(&p, vec![Value::text(&big)], &h);
    let got = shown(&p, &f);
    assert!(
        got.contains(r#""matches":1"#),
        "{}",
        &got[..got.len().min(300)]
    );
}

// ---- labels ----

const SECRETS: &str = r#"
type T = { quote?: Quote }
fn local(s: Str) -> Untrusted<T> {
  model.generate_as::<T>(prompt { data s as "a" }, opts: { model: "m", repairs: 0 })
}
fn hosted(s: Str) -> Untrusted<Str> {
  let r = model.generate_as::<T>(prompt { data s as "a" }, opts: { model: "m" })
  let t = r.quote?.text ?? "none"
  model.generate(prompt { data t as "q" }, opts: { model: "cloud" })
}
"#;

#[test]
fn a_secret_section_makes_the_quote_secret_and_a_hosted_model_refuses_it() {
    let p = support::prepared(SECRETS);
    let h = host(&[r#"{"quote":"the cat"}"#]);
    let f = run_with(
        &p,
        "local",
        vec![support::secret("the cat sat")],
        Limits::default(),
        &h,
    );
    let Outcome::Returned(v) = &f.outcome else {
        panic!("{}", shown(&p, &f))
    };
    assert!(
        !v.scan().is_empty(),
        "the quote carries the evidence's labels"
    );
    assert!(h.model_calls()[0].secret);
    // A quote not found: the absence that replaces it carries the evidence's labels too.
    let h = host(&[r#"{"quote":"nowhere at all"}"#]);
    let f = run_with(
        &p,
        "local",
        vec![support::secret("the cat sat")],
        Limits::default(),
        &h,
    );
    let Outcome::Returned(v) = &f.outcome else {
        panic!("{}", shown(&p, &f))
    };
    assert!(!v.scan().is_empty(), "the absence is labelled");
    // A hosted model refuses what was quoted from a secret.
    let h = host(&[r#"{"quote":"the cat"}"#, "unused"]);
    let f = run_with(
        &p,
        "hosted",
        vec![support::secret("the cat sat")],
        Limits::default(),
        &h,
    );
    assert_eq!(
        shown(&p, &f).split(' ').take(2).collect::<Vec<_>>(),
        ["raise", "Denied"],
        "{}",
        shown(&p, &f)
    );
    assert_eq!(
        h.model_calls().len(),
        1,
        "the second call was refused before the host"
    );
}

/// A quote carries the labels of every evidence section the check examined, one that held no hit
/// included, and of the reply (the reply as a whole carries the prompt's, so those of a section
/// that is no evidence ride along on a model's quote). `text.locate` has only its source and
/// its quote to carry.
#[test]
fn a_quote_carries_its_evidence_sections_labels_and_the_replys() {
    let src = r#"
type T = { quote?: Quote }
fn main(hit: Str, miss: Str, other: Str) -> Untrusted<T> {
  model.generate_as::<T>(
    prompt { data hit as "a"; data miss as "b"; data other as "c" },
    opts: { model: "m", repairs: 0, quote: { ground: ["a", "b"] } })
}
fn locate(source: Str, said: Str, other: Str) -> Quote? {
  text.locate(source, said)
}
"#;
    let (hit, miss, other, reply) = (
        Labels::source(1),
        Labels::source(2),
        Labels::source(3),
        Labels::source(4),
    );
    let p = support::prepared(src);
    let h = Arc::new(ScriptedHost::new("turn", Scope::session()));
    h.card(card("m", Location::Local));
    h.reply(r#"{"quote":"the cat"}"#, reply);
    let f = run_with(
        &p,
        "main",
        vec![
            Value::text("the cat sat").with_labels(hit),
            Value::text("a dog").with_labels(miss),
            Value::text("unrelated").with_labels(other),
        ],
        Limits::default(),
        &h,
    );
    let Outcome::Returned(v) = &f.outcome else {
        panic!("{}", shown(&p, &f))
    };
    let own = v.field("quote").expect("a quote field").scan();
    assert_eq!(own, hit | miss | other | reply, "the model's quote");
    // Locating in one source: its labels and the quote's, and nothing else.
    let f = run_with(
        &p,
        "locate",
        vec![
            Value::text("the cat sat").with_labels(hit),
            Value::text("the cat").with_labels(miss),
            Value::text("unrelated").with_labels(other),
        ],
        Limits::default(),
        &h,
    );
    let Outcome::Returned(v) = &f.outcome else {
        panic!("{}", shown(&p, &f))
    };
    assert_eq!(v.scan(), hit | miss, "the located quote");
}

// ---- replay ----

fn record(src: &str, replies: &[&str]) -> (String, String, Arc<Prepared>) {
    let p = support::prepared(src);
    let inner = host(replies);
    inner.load(&p);
    let session = inner.session();
    let tape = Arc::new(TapeHost::record(
        Arc::clone(&inner) as Arc<dyn Host>,
        RecordOptions::new([7; 32]).expect("a key"),
    ));
    let eval = start(
        &p,
        "main",
        Vec::new(),
        Limits::default(),
        &(Arc::clone(&tape) as Arc<dyn Host>),
        &session,
    )
    .with_tape(Arc::clone(&tape) as Arc<dyn Tape>);
    let f = support::with_timeout(move || ratio_eval::block_on(eval));
    (shown(&p, &f), tape.tape(), p)
}

fn replay(p: &Arc<Prepared>, tape: &str) -> (String, Arc<ScriptedHost>) {
    let inner = host(&[]);
    inner.load(p);
    let session = inner.session();
    let replay = Arc::new(
        TapeHost::replay(
            Arc::clone(&inner) as Arc<dyn Host>,
            tape,
            ReplayOptions::default(),
        )
        .expect("loads"),
    );
    let eval = start(
        p,
        "main",
        Vec::new(),
        Limits::default(),
        &(Arc::clone(&replay) as Arc<dyn Host>),
        &session,
    )
    .with_tape(Arc::clone(&replay) as Arc<dyn Tape>);
    let f = support::with_timeout(move || ratio_eval::block_on(eval));
    (shown(p, &f), inner)
}

#[test]
fn a_recorded_call_with_a_repair_replays_exactly_and_adds_nothing_to_the_tape() {
    let replies = [
        r#"{"note":"n","quote":"the dog sat"}"#,
        r#"{"note":"n","quote":"the cat sat"}"#,
    ];
    let (live, tape, p) = record(&finding(", opts: { repairs: 2 }"), &replies);
    assert!(live.contains(r#""repairs":1"#), "{live}");
    let (again, inner) = replay(&p, &tape);
    assert_eq!(again, live);
    assert!(inner.model_calls().is_empty(), "replay makes no live call");
    // The quote check writes no entry of its own.
    assert!(
        !tape.contains("resolve_quotes"),
        "no quote record on the tape: {tape}"
    );
    // The request digest of a call is what it was without the option: `opts.quote` is no part
    // of it.
    let (_, tape2, _) = record(
        &finding(", opts: { repairs: 2, quote: { min_chars: 5 } }"),
        &replies,
    );
    let digests = |t: &str| {
        t.lines()
            .filter(|l| l.starts_with("{\"e\":"))
            .filter_map(|l| l.split("\"q\":\"").nth(1).map(|r| r[..64].to_owned()))
            .collect::<Vec<_>>()
    };
    assert!(!digests(&tape).is_empty(), "{tape}");
    assert_eq!(digests(&tape), digests(&tape2));
}

#[test]
fn a_changed_ground_between_record_and_replay_is_a_replay_error() {
    let src = r#"
type T = { quote: Quote }
fn main() -> Json {
  json.encode(model.generate_as::<T>(prompt {
    data "the cat sat" as "a"
    data "the dog ran" as "b"
  }, opts: { quote: { ground: ["GROUND"] } }))
}
"#;
    let (live, tape, _) = record(&src.replace("GROUND", "a"), &[r#"{"quote":"the cat"}"#]);
    assert!(live.contains("the cat"), "{live}");
    // Replayed with the other section as evidence, the recorded reply's quote is not found:
    // the call needs a repair the tape does not hold.
    let p2 = support::prepared(&src.replace("GROUND", "b"));
    let (again, _) = replay(&p2, &tape);
    assert!(again.starts_with("raise Replay"), "{again}");
}

// ---- charges and the pool ----

fn limited(steps: u64) -> Limits {
    Limits {
        steps,
        ..Limits::default()
    }
}

#[test]
fn the_evidences_normalisation_is_charged_before_the_first_request() {
    let quoted = r#"
type T = { quote?: Quote }
fn main(s: Str) -> Json {
  json.encode(model.generate_as::<T>(prompt { data s as "a" }))
}
"#;
    let plain = quoted.replace("quote?: Quote", "quote?: Str");
    let big = "word ".repeat(200_000);
    // 1,000,000 bytes: rendering costs about 16,000 steps, normalising both forms 125,000.
    let (p, q) = (support::prepared(&plain), support::prepared(quoted));
    let h = host(&[r#"{"quote":"word"}"#]);
    let f = run_with(&p, "main", vec![Value::text(&big)], limited(100_000), &h);
    assert!(
        matches!(f.outcome, Outcome::Returned(_)),
        "{}",
        shown(&p, &f)
    );
    assert_eq!(h.model_calls().len(), 1);
    let h = host(&[r#"{"quote":"word"}"#]);
    let f = run_with(&q, "main", vec![Value::text(&big)], limited(100_000), &h);
    let got = shown(&q, &f);
    assert!(got.starts_with("raise Budget"), "{got}");
    assert!(h.model_calls().is_empty(), "refused before the call");
}

#[test]
fn a_repairs_check_normalises_the_evidence_again_and_is_charged_for_it() {
    let src = r#"
type T = { quote: Quote }
fn main(s: Str) -> Json {
  json.encode(model.generate_as::<T>(prompt { data s as "a" }, opts: { repairs: 1 }))
}
"#;
    let p = support::prepared(src);
    let big = "word ".repeat(32_000);
    // 160,000 bytes: normalising both forms costs 2 × (1 + 10,000) = 20,002 steps, a quote of 9
    // bytes 2 × (1 + ⌈160,009 / 64⌉) = 5,002. The second reply's check costs both (the first
    // check's normalisation is charged before the first request, in both runs); a repair not
    // charged for the normalisation would add about 5,000 steps, not 25,000.
    let steps = |replies: &[&str]| {
        let h = host(replies);
        let f = run_with(&p, "main", vec![Value::text(&big)], Limits::default(), &h);
        assert!(
            matches!(f.outcome, Outcome::Returned(_)),
            "{}",
            shown(&p, &f)
        );
        (f.steps, h.model_calls().len())
    };
    let (once, calls_once) = steps(&[r#"{"quote":"word word"}"#]);
    let (twice, calls_twice) =
        steps(&[r#"{"quote":"nowhere at all"}"#, r#"{"quote":"word word"}"#]);
    assert_eq!((calls_once, calls_twice), (1, 2));
    assert!(
        twice - once >= 20_002 + 5_002,
        "a repair's check is charged its normalisation: {once} then {twice}"
    );
}

#[test]
fn each_quote_is_charged_for_its_searches_before_they_run() {
    let src = r#"
type T = { quotes: [Quote] }
fn main(s: Str) -> Json {
  json.encode(model.generate_as::<T>(prompt { data s as "a" }, opts: { repairs: 0 }))
}
"#;
    let p = support::prepared(src);
    let big = "word ".repeat(100_000);
    let reply = format!("{{\"quotes\":[{}]}}", vec!["\"word word\""; 100].join(","));
    // 500,000 bytes: normalising costs 62,500 steps and a quote of 9 bytes 2 × (1 + ⌈500,009 /
    // 64⌉) = 15,628, a hundred of them 1,562,800. A limit that pays for the call and not for
    // the quotes refuses the reply's check, with the call made.
    let h = host(&[&reply]);
    let f = run_with(&p, "main", vec![Value::text(&big)], limited(300_000), &h);
    let got = shown(&p, &f);
    assert!(got.starts_with("raise Budget"), "{got}");
    assert_eq!(h.model_calls().len(), 1);
    let h = host(&[&reply]);
    let f = run_with(&p, "main", vec![Value::text(&big)], limited(5_000_000), &h);
    assert!(
        matches!(f.outcome, Outcome::Returned(_)),
        "{}",
        shown(&p, &f)
    );
}

#[test]
fn a_long_periodic_source_with_a_near_miss_quote_stays_linear() {
    let src = "fn main(s: Str, q: Str) -> Bool { text.locate(s, q) == none }\n";
    let p = support::prepared(src);
    let source = "ab".repeat(1_000_000);
    let quote = format!("{}c", "ab".repeat(190));
    let started = std::time::Instant::now();
    let h = host(&[]);
    let f = run(&p, vec![Value::text(&source), Value::text(&quote)], &h);
    assert_eq!(shown(&p, &f), "true");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(20),
        "{:?}",
        started.elapsed()
    );
}

#[test]
fn a_check_on_the_pool_gives_the_same_value_labels_and_charges() {
    let src = r#"
type T = { quote?: Quote, more: [Quote] }
fn main(s: Str) -> Json {
  let r = model.generate_rated::<T>(prompt { data s as "a" }, opts: { repairs: 0 })
  json.encode({ value: r.value, quotes: r.quotes })
}
"#;
    let p = support::prepared(src);
    let text = format!(
        "{} the cat sat on the mat. {}",
        "x ".repeat(40_000),
        "y ".repeat(5_000)
    );
    let reply = r#"{"quote":"the cat sat","more":["the cat sat","on the mat.","no such"]}"#;
    let run_on = |session: Option<&PoolSession>| {
        let h = host(&[reply]);
        h.load(&p);
        let s = h.session();
        let mut eval = start(
            &p,
            "main",
            vec![support::secret(&text)],
            Limits::default(),
            &(Arc::clone(&h) as Arc<dyn Host>),
            &s,
        );
        if let Some(session) = session {
            eval = eval.offload_to(session.clone());
        }
        let f = support::with_timeout(move || ratio_eval::block_on(eval));
        let labelled = match &f.outcome {
            Outcome::Returned(v) => !v.scan().is_empty(),
            Outcome::Raised(_) => false,
        };
        (shown(&p, &f), f.steps, labelled)
    };
    let inline = run_on(None);
    assert!(
        inline.0.contains(r#""checked":4"#) && inline.2,
        "{inline:?}"
    );
    for thresholds in [
        Thresholds::default(),
        Thresholds {
            text_bytes: 0,
            elements: 0,
            steps: 0,
        },
    ] {
        let pool = Pool::with_thresholds(2, thresholds);
        let session = pool.session();
        let pooled = run_on(Some(&session));
        assert_eq!(pooled, inline);
        assert_eq!(session.in_flight(), 0);
    }
}

// ---- forging ----

#[test]
fn json_encodes_a_quote_for_logs() {
    let src = r#"
type T = { quote: Quote }
fn main() -> Json {
  let r = model.generate_as::<T>(prompt { data "the cat sat" as "a" })
  json.encode(r.quote)
}
"#;
    let (got, _) = go(src, &[r#"{"quote":"the cat"}"#]);
    let j = normal(&got);
    for field in [
        "text", "label", "source", "start", "end", "found", "matches",
    ] {
        assert!(get(&j, field).is_some(), "{field}: {got}");
    }
}

#[test]
fn a_harness_with_a_quote_parameter_is_never_offered_to_a_model() {
    let p = support::prepared(
        r#"
pub harness takes(q: Quote) -> Int { q.start }
pub harness plain(n: Int) -> Int { n }
"#,
    );
    let entry = p.find("main.ratio", "takes").expect("a harness");
    assert!(
        matches!(
            offerable(&p, entry),
            Err(ArgumentsError::NotOfferable { .. })
        ),
        "a model cannot write a verified quote through arguments"
    );
    let entry = p.find("main.ratio", "plain").expect("a harness");
    assert!(offerable(&p, entry).is_ok());
}

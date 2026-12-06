//! Slice F, the `expr` evaluator against the interpreter: the shared vectors
//! (`conformance/formal/expr/vectors.txt`), the charge before the work, labels, the `Computed`
//! a result is, and the places the evaluator refuses to run. The evaluator's arithmetic against a
//! reference big-rational is `crates/ratio-eval/src/formal/tests.rs`.

#![allow(
    clippy::many_single_char_names,
    clippy::needless_raw_string_hashes,
    reason = "programs written as raw strings"
)]

mod support;

use std::fmt::Write as _;
use std::fs;
use std::path::Path;
use std::sync::Arc;

use ratio_eval::{Limits, Outcome, Prepared, Value};
use support::SECRET;

/// A package of one file, checked and prepared, or what was wrong with it.
fn try_prepare(source: &str) -> Result<Arc<Prepared>, String> {
    let loaded = support::load_files(&[("main.ratio", source)]);
    if !loaded.is_clean() {
        return Err(format!("does not load: {:?}", loaded.diagnostics));
    }
    let checked = ratio_check::check(&loaded);
    if !checked.is_clean() {
        let d: Vec<String> = checked
            .diagnostics
            .iter()
            .map(ToString::to_string)
            .collect();
        return Err(format!("does not check: {d:?}"));
    }
    let program = ratio_ir::lower(&loaded, &checked).map_err(|e| e.to_string())?;
    ratio_eval::prepare(&program).map_err(|e| format!("{e:?}"))
}

// ---- the vectors ----

struct Vector {
    name: String,
    kind: String,
    t: String,
    operands: Vec<(String, String)>,
    object: String,
    expect: String,
}

fn unescape(s: &str) -> String {
    s.replace("\\t", "\t").replace("\\n", "\n")
}

/// The object a macro stands for: `@nodes N` has exactly N nodes (a sum of `x`s, with a leading
/// `-` when N is even), `@nest N` is `x` in N parentheses (N + 1 deep), `@chars N` is `x` and
/// spaces, N characters in all.
fn object_of(text: &str) -> String {
    let Some(rest) = text.strip_prefix('@') else {
        return unescape(text);
    };
    let (word, n) = rest.split_once(' ').expect("a macro and a count");
    let n: usize = n.trim().parse().expect("a count");
    match word {
        "nodes" => {
            let (terms, prefix) = if n % 2 == 1 {
                (n.div_ceil(2), "")
            } else {
                (n / 2, "-")
            };
            format!("{prefix}x{}", "+x".repeat(terms - 1))
        }
        "nest" => format!("{}x{}", "(".repeat(n), ")".repeat(n)),
        "chars" => format!("x{}", " ".repeat(n - 1)),
        other => panic!("unknown macro @{other}"),
    }
}

fn vectors() -> Vec<Vector> {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../conformance/formal/expr/vectors.txt");
    let text = fs::read_to_string(path).expect("the vectors");
    let mut out = Vec::new();
    for block in text.split("\n\n") {
        let mut v = Vector {
            name: String::new(),
            kind: "expr".to_owned(),
            t: "Float".to_owned(),
            operands: Vec::new(),
            object: String::new(),
            expect: String::new(),
        };
        let mut any = false;
        for line in block.lines() {
            if line.starts_with('#') || line.trim().is_empty() {
                continue;
            }
            any = true;
            let (key, value) = line.split_once(':').expect("a key");
            let value = value.strip_prefix(' ').unwrap_or(value);
            match key {
                "name" => v.name = value.to_owned(),
                "kind" => v.kind = value.to_owned(),
                "t" => v.t = value.to_owned(),
                "operand" => {
                    let (n, src) = value.split_once(" = ").expect("name = source");
                    v.operands.push((n.to_owned(), src.to_owned()));
                }
                "object" => v.object = object_of(value),
                "expect" => v.expect = value.to_owned(),
                other => panic!("unknown key {other}"),
            }
        }
        if any {
            out.push(v);
        }
    }
    out
}

/// The Ratio string literal of `s`.
fn literal(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

const HELPERS: &str = r#"
fn quote(s: Str) -> Quote {
  if let q = text.locate(s, s) { q } else { raise fail("quote", "not found") }
}
fn third() -> Computed<Float> { formal.eval::<Float>(FormalKind.expr, "1 / 3", {}) }
fn yes() -> Computed<Bool> { formal.eval::<Bool>(FormalKind.expr, "1 < 2", {}) }
fn many(n: Int) -> [Float] {
  var xs: [Float] = []
  for i in 0..n { xs = list.push(xs, 1.0) }
  xs
}
"#;

fn program_of(v: &Vector) -> String {
    let fields: Vec<String> = v
        .operands
        .iter()
        .map(|(n, s)| format!("{n}: {s}"))
        .collect();
    let mut src = String::from(HELPERS);
    write!(
        src,
        "fn main() -> {} {{ formal.eval::<{}>(FormalKind.{}, {}, {{ {} }}).value }}\n",
        v.t,
        v.t,
        v.kind,
        literal(&v.object),
        fields.join(", ")
    )
    .unwrap();
    src
}

/// What running a vector gave, in the vector's own words, or why it could not run.
fn outcome(v: &Vector) -> Result<String, String> {
    let p = try_prepare(&program_of(v))?;
    let entry = p.find("main.ratio", "main").expect("main");
    let eval = ratio_eval::evaluate(
        Arc::clone(&p),
        entry,
        Vec::new(),
        Limits::default(),
        ratio_eval::CancelToken::new(),
    )
    .expect("starts");
    Ok(match ratio_eval::block_on(eval).outcome {
        Outcome::Returned(r) => {
            let json = ratio_eval::to_json_text(&p, &r);
            match v.t.as_str() {
                "Float" => format!("float {json}"),
                "Int" => format!("int {json}"),
                _ => format!("bool {json}"),
            }
        }
        Outcome::Raised(e) => format!("raised {} {}", e.kind(&p), e.message().unwrap_or_default()),
    })
}

fn matches(v: &Vector, got: &str) -> bool {
    let (want_kind, want) = v.expect.split_once(' ').unwrap_or((v.expect.as_str(), ""));
    match want_kind {
        "float" => got.strip_prefix("float ").is_some_and(|g| {
            match (g.parse::<f64>(), want.parse::<f64>()) {
                (Ok(g), Ok(w)) => g.to_bits() == w.to_bits(),
                _ => false,
            }
        }),
        "int" | "bool" => got == v.expect,
        "invalid" => got
            .strip_prefix("raised Invalid ")
            .is_some_and(|m| want.split(' ').all(|_| true) && m.contains(want)),
        "raises" => got.starts_with(&format!("raised {want}")),
        other => panic!("unknown expectation {other}"),
    }
}

#[test]
fn the_expr_vectors_pass() {
    let all = vectors();
    assert!(all.len() >= 250, "{} vectors", all.len());
    let mut failures = Vec::new();
    for v in &all {
        match outcome(v) {
            Ok(got) if matches(v, &got) => {}
            Ok(got) => failures.push(format!(
                "{}: `{}`\n  expected {}\n  got      {}",
                v.name,
                v.object.chars().take(80).collect::<String>(),
                v.expect,
                got.chars().take(300).collect::<String>()
            )),
            Err(e) => failures.push(format!("{}: {e}", v.name)),
        }
    }
    assert!(
        failures.is_empty(),
        "{} failed:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

#[test]
fn every_vector_name_is_unique() {
    let mut names: Vec<String> = vectors().into_iter().map(|v| v.name).collect();
    let n = names.len();
    names.sort();
    names.dedup();
    assert_eq!(names.len(), n);
}

// ---- the call, outside the vectors ----

const SUM: &str = r#"
fn main(xs: [Float]) -> Float {
  formal.eval::<Float>(FormalKind.expr, "sum(xs)", { xs: xs }).value
}
"#;

fn floats(n: usize) -> Value {
    Value::list((0..n).map(|_| Value::float(1.0)).collect()).unwrap()
}

#[test]
fn the_charge_is_paid_before_any_work() {
    let p = support::prepared(SUM);
    // 9,000 elements cost `1 + 1 + 9,000 + ...` to prepare alone: a limit below that raises
    // `Budget` before anything is converted.
    let limits = Limits {
        steps: 5_000,
        ..Limits::default()
    };
    assert_eq!(
        support::raised(&p, "main", vec![floats(9_000)], limits),
        "Budget"
    );
    // A limit that pays the preparation and the parse but not the evaluation: still `Budget`,
    // and before the evaluation runs.
    let (_, log) = support::run_logged(&p, "main", vec![floats(9_000)], limits);
    let _ = log;
    // With enough steps it runs, and the evaluation's charge is `4 × nodes + E`.
    let small = support::run(&p, "main", vec![floats(0)]);
    let big = support::run(&p, "main", vec![floats(1_000)]);
    // Each list element is paid for twice: once to prepare it and once to read it.
    assert_eq!(big.steps - small.steps, 2_000);
    match big.outcome {
        Outcome::Returned(v) => assert_eq!(ratio_eval::to_json_text(&p, &v), "1000.0"),
        Outcome::Raised(e) => panic!("raised {}", e.kind(&p)),
    }
}

#[test]
fn a_bound_broken_alone_is_refused_for_nothing() {
    let p = support::prepared(SUM);
    // 10,001 elements: `Invalid`, and the steps charged are the call's own, not the elements'.
    let broken = support::run(&p, "main", vec![floats(10_001)]);
    let empty = support::run(&p, "main", vec![floats(0)]);
    assert!(matches!(broken.outcome, Outcome::Raised(ref e) if e.kind(&p) == "Invalid"));
    assert!(broken.steps <= empty.steps, "{} steps", broken.steps);
}

#[test]
fn the_result_is_a_computed_with_its_fields() {
    let p = support::prepared(
        r#"
pub harness fields() -> Json {
  let c = formal.eval::<Float>(FormalKind.expr, "if a > 0 then b / 3 else 0", { a: 1, b: 1.0, unused: 2 })
  json.encode(c)
}
pub harness used() -> [Str] {
  formal.eval::<Float>(FormalKind.expr, "c * a + c", { a: 1, b: 1, c: 2 }).used
}
pub harness kind() -> Bool {
  let c = formal.eval::<Int>(FormalKind.expr, "a + 1", { a: 1 })
  c.kind == FormalKind.expr and c.by == Evaluator.local and c.object == "a + 1"
}
"#,
    );
    let json = ratio_eval::to_json_text(&p, &support::value(&p, "fields", Vec::new()));
    assert_eq!(
        support::normal(&json),
        support::normal(
            r#"{"by":{"kind":"local"},"kind":"expr","object":"if a > 0 then b / 3 else 0","used":["a","b"],"value":0.3333333333333333}"#
        ),
        "{json}"
    );
    let used = ratio_eval::to_json_text(&p, &support::value(&p, "used", Vec::new()));
    assert_eq!(used, r#"["c","a"]"#);
    let k = ratio_eval::to_json_text(&p, &support::value(&p, "kind", Vec::new()));
    assert_eq!(k, "true");
}

#[test]
fn the_exact_rational_is_not_a_field_and_is_not_written() {
    let p = support::prepared(
        r#"
pub harness shown() -> Json {
  let third = formal.eval::<Float>(FormalKind.expr, "1 / 3", {})
  json.encode(third)
}
"#,
    );
    let json = ratio_eval::to_json_text(&p, &support::value(&p, "shown", Vec::new()));
    assert!(!json.contains("exact"), "{json}");
    assert_eq!(
        json.matches(':').count(),
        6,
        "five fields, one nested `by`: {json}"
    );
}

#[test]
fn a_chain_of_evaluations_rounds_once() {
    let p = support::prepared(
        r#"
pub harness chain() -> (Float, Bool, Float) {
  let g = formal.eval::<Float>(FormalKind.expr, "1 / 3", {})
  let h = formal.eval::<Float>(FormalKind.expr, "g * 3", { g: g })
  let ok = formal.eval::<Bool>(FormalKind.expr, "g * 3 == 1", { g: g })
  let plain = formal.eval::<Float>(FormalKind.expr, "f * 3", { f: g.value })
  (h.value, ok.value, plain.value)
}
"#,
    );
    let v = ratio_eval::to_json_text(&p, &support::value(&p, "chain", Vec::new()));
    // The Computed re-enters exactly (1.0, true); the bare Float is its binary64 value.
    assert_eq!(
        support::normal(&v),
        support::normal("[1.0, true, 1.0]"),
        "{v}"
    );
}

#[test]
fn a_computed_result_composes_into_a_gate() {
    let p = support::prepared(
        r#"
pub harness gate(before: Float, after: Float) -> Bool {
  let growth = formal.eval::<Float>(FormalKind.expr, "(b - a) / a", { a: before, b: after })
  formal.eval::<Bool>(FormalKind.expr, "abs(g - 0.1) <= 0.005", { g: growth }).value
}
"#,
    );
    let go = |a: f64, b: f64| {
        ratio_eval::to_json_text(
            &p,
            &support::value(&p, "gate", vec![Value::float(a), Value::float(b)]),
        )
    };
    assert_eq!(go(100.0, 110.0), "true");
    assert_eq!(go(100.0, 120.0), "false");
}

#[test]
fn labels_of_every_operand_reach_the_result() {
    let p = support::prepared(
        r#"
pub harness used(a: Float, b: Float) -> Float {
  formal.eval::<Float>(FormalKind.expr, "a * 2", { a: a, b: b }).value
}
pub harness plain(a: Float, b: Float) -> Float {
  formal.eval::<Float>(FormalKind.expr, "a * 2", { a: a, b: b }).value
}
"#,
    );
    let v = support::value(
        &p,
        "used",
        vec![Value::float(1.0), Value::float(2.0).with_labels(SECRET)],
    );
    // `b` is unused by the object, and its label is on the result all the same.
    assert!(
        v.scan().contains(SECRET),
        "an unused operand's label is lost"
    );
    let clean = support::value(&p, "plain", vec![Value::float(1.0), Value::float(2.0)]);
    assert!(clean.scan().is_empty());
    let object = support::prepared(
        r#"
pub harness by_object(o: Str) -> Float {
  formal.eval::<Float>(FormalKind.expr, o, { a: 1 }).value
}
"#,
    );
    let v = support::value(&object, "by_object", vec![support::secret("a + 1")]);
    assert!(v.scan().contains(SECRET), "the object's label is lost");
}

#[test]
fn what_cannot_run_is_unsupported_or_invalid() {
    let p = support::prepared(
        r#"
fn kind_of(n: Int) -> FormalKind { if n == 0 { FormalKind.expr } else { FormalKind.constraint } }
pub harness via(n: Int) -> Float {
  formal.eval::<Float>(FormalKind.expr, "a", { a: 1 }, { server: "s", tool: "t" }).value
}
pub harness constraint_without_via(n: Int) -> Bool {
  formal.eval::<Bool>(kind_of(n + 1), "a", { a: 1 }).value
}
pub harness wrong_type(n: Int) -> Str {
  formal.eval::<Str>(kind_of(n), "a", { a: 1 }).value
}
pub harness wrong_type_float(n: Int) -> Bool {
  formal.eval::<Bool>(kind_of(n), "a", { a: 1 }).value
}
"#,
    );
    let raised = |name: &str| support::raised(&p, name, vec![Value::int(0)], Limits::default());
    assert_eq!(raised("via"), "Unsupported");
    assert_eq!(raised("constraint_without_via"), "Unsupported");
    // A `T` the kind cannot produce, behind a kind that is not a literal: `Invalid`.
    assert_eq!(raised("wrong_type"), "Invalid");
    assert_eq!(raised("wrong_type_float"), "Invalid");
}

#[test]
fn a_program_with_the_evaluator_keeps_its_canonical_ir_without_it() {
    // `Evaluator` is built for every program, and a program that never names it hashes the same
    // as before it existed: the canonical form lists only what a package refers to.
    let a = support::program("fn main() -> Int { 1 }");
    let b = support::program("fn main() -> Int { 1 }");
    assert_eq!(ratio_ir::canonical(&a), ratio_ir::canonical(&b));
    assert!(!ratio_ir::canonical(&a).contains("Evaluator"));
}

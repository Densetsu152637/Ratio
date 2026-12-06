//! Slice F, the type: a `Computed<T>` against the interpreter. `think.formalise` has no loop yet and
//! `formal.eval` has only the `expr` kind, so they raise `Unsupported`, and a harness that takes one is never
//! offered to a model.

mod support;

use ratio_eval::Limits;
use ratio_eval::args::{ArgumentsError, offerable};

#[test]
fn formal_eval_of_a_kind_without_an_evaluator_raises_unsupported() {
    let p = support::prepared(
        r#"
fn main() -> Bool {
  formal.eval::<Bool>(FormalKind.constraint, "x", {}).value
}
"#,
    );
    assert_eq!(
        support::raised(&p, "main", Vec::new(), Limits::default()),
        "Unsupported"
    );
}

#[test]
fn think_formalise_raises_unsupported_until_its_loop_exists() {
    let p = support::prepared(
        r#"
fn main() -> Int {
  let p = prompt { instruct "Write the sum." }
  match think.formalise::<Float>(p, FormalKind.expr, {}) {
    Done { value, .. } => 1,
    Failed { .. } => 0,
  }
}
"#,
    );
    assert_eq!(
        support::raised(&p, "main", Vec::new(), Limits::default()),
        "Unsupported"
    );
}

#[test]
fn a_harness_with_a_computed_parameter_is_never_offered_to_a_model() {
    let p = support::prepared(
        r"
pub harness takes(c: Computed<Float>) -> Int { 1 }
pub harness inside(f: [Computed<Bool>]) -> Int { 1 }
pub harness formalised(f: Formalised<Int>) -> Int { 1 }
pub harness plain(n: Int) -> Int { n }
",
    );
    for name in ["takes", "inside", "formalised"] {
        let entry = p.find("main.ratio", name).expect("a harness");
        assert!(
            matches!(
                offerable(&p, entry),
                Err(ArgumentsError::NotOfferable { .. })
            ),
            "{name}: a model cannot write a computed value through arguments"
        );
    }
    let entry = p.find("main.ratio", "plain").expect("a harness");
    assert!(offerable(&p, entry).is_ok());
}

#[test]
fn a_program_may_declare_types_named_like_the_formal_shared_types() {
    // The module's own declaration is the one it sees, as for every shared type.
    let p = support::prepared(
        r#"
type Span = { x: Int }
enum Sat { a, b }
type Solver = { name: Str }
enum Evaluator { fast, slow }
fn main() -> Int {
  let s: Span = { x: 4 }
  let v: Solver = { name: "z" }
  s.x
}
"#,
    );
    assert_eq!(
        ratio_eval::to_json_text(&p, &support::value(&p, "main", Vec::new())),
        "4"
    );
}

#[test]
fn literals_none_is_the_variant_not_an_absent_option() {
    // `none` where a `Literals` is expected is its variant (the policy that allows no number);
    // leaving the field out is the absent option (the `small` default).
    let p = support::prepared(
        r"
fn strict() -> Json { json.encode::<FormalOpts>({ literals: none }) }
fn absent() -> Json { json.encode::<FormalOpts>({}) }
fn listed() -> Json { json.encode::<FormalOpts>({ literals: listed }) }
",
    );
    let show = |name: &str| ratio_eval::to_json_text(&p, &support::value(&p, name, Vec::new()));
    assert_eq!(show("strict"), r#"{"literals":"none"}"#);
    assert_eq!(show("absent"), "{}");
    assert_eq!(show("listed"), r#"{"literals":"listed"}"#);
}

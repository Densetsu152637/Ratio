//! Run-time secrecy labels (chapter 03, "Secrecy"): every operator propagates the labels of
//! its operands to its result, `Json` keeps them on its leaves, reading out of a container
//! keeps the container's, and only `declassify` removes them.

mod support;

use std::sync::Arc;

use ratio_eval::{Labels, Limits, Machine, Outcome, Prepared, Suspend, Value, sink};
use support::{SECRET, prepared, run, secret, secret_int, value};

/// The labels anywhere in what `name` returns for `args`, checked against the summary.
fn labels(p: &Arc<Prepared>, name: &str, args: Vec<Value>) -> Labels {
    let v = value(p, name, args);
    assert!(v.summaries_hold(), "`{name}`: a summary misses a label");
    assert!(
        v.quick().contains(v.scan()),
        "`{name}`: quick() misses a label"
    );
    v.scan()
}

fn assert_secret(p: &Arc<Prepared>, name: &str, args: Vec<Value>) {
    assert_eq!(labels(p, name, args), SECRET, "`{name}` dropped the label");
}

fn assert_clean(p: &Arc<Prepared>, name: &str, args: Vec<Value>) {
    assert!(
        labels(p, name, args).is_empty(),
        "`{name}` invented a label"
    );
}

const OPERATORS: &str = r#"
fn neg(a: Int) -> Int { -a }
fn not_(a: Bool) -> Bool { not a }
fn add(a: Int, b: Int) -> Int { a + b }
fn sub(a: Int, b: Int) -> Int { a - b }
fn mul(a: Int, b: Int) -> Int { a * b }
fn div(a: Int, b: Int) -> Int { a / b }
fn rem(a: Int, b: Int) -> Int { a % b }
fn fadd(a: Float, b: Float) -> Float { a + b }
fn dmul(a: Duration, b: Int) -> Duration { a * b }
fn madd(a: Money, b: Money) -> Money { a + b }
fn eq(a: Int, b: Int) -> Bool { a == b }
fn ne(a: Str, b: Str) -> Bool { a != b }
fn lt(a: Int, b: Int) -> Bool { a < b }
fn le(a: Str, b: Str) -> Bool { a <= b }
fn gt(a: Int, b: Int) -> Bool { a > b }
fn ge(a: Int, b: Int) -> Bool { a >= b }
fn concat(a: Str, b: Str) -> Str { a + b }
fn interp(a: Str) -> Str { "<{a}>" }
fn spec(a: Int) -> Str { "{a:>6}" }
fn range_in(a: Int) -> Bool { 3 in 0..a }
fn text_in(a: Str) -> Bool { "x" in a }
fn list_in(a: Int) -> Bool { a in [1, 2] }
fn map_in(a: Str) -> Bool { let m: Map<Str, Int> = { k: 1 }; a in m }
fn and_(a: Bool) -> Bool { true and a }
fn or_(a: Bool) -> Bool { false or a }
fn coalesce_none(a: Int?) -> Int { a ?? 0 }
fn list_eq(a: Int) -> Bool { [a] == [1] }
fn list_add(a: Int) -> [Int] { [1] + [a] }
fn index(a: Int) -> Int { [10, 20, 30][a] }
fn index_of_secret_list(a: Int) -> Int { let xs = [a, 2]; xs[1] }
fn map_index(a: Str) -> Int { let m: Map<Str, Int> = { k: 1, j: 2 }; m[a] }
fn field(a: Int) -> Int { let r = { x: a, y: 2 }; r.x }
fn other_field(a: Int) -> Int { let r = { x: a, y: 2 }; r.y }
fn spread(a: Int) -> { x: Int, y: Int } { let r = { x: a, y: 2 }; { ..r, y: 3 } }
fn opt_chain(a: { n: Int }?) -> Int? { a?.n }
fn is_(a: Result<Int>) -> Bool { a is Ok }
fn tuple_part(a: Int) -> Int { let (x, y) = (a, 1); x }
fn list_pattern(a: Int) -> [Int] { match [a, 2, 3] { [_, ..rest] => rest, _ => [] } }
fn for_loop(a: [Int]) -> Int { var n = 0; for x in a { n += x }; n }
fn closure_capture(a: Int) -> Int { let f = || a + 1; f() }
fn assign_index(a: Int) -> [Int] { var xs = [1, 2]; xs[a] = 5; xs }
fn caught_message(a: Str) -> Untrusted<Str> { try { raise fail("t", a) } catch e { e.message } }
fn variant(a: Int) -> Result<Int> { Ok { value: a } }
fn list_lit(a: Int) -> [Int] { [1, a] }
"#;

#[test]
fn every_operator_propagates_labels() {
    let p = prepared(OPERATORS);
    let s = secret_int;
    let i = Value::int;
    assert_secret(&p, "neg", vec![s(2)]);
    assert_secret(&p, "not_", vec![Value::bool(true).with_labels(SECRET)]);
    for op in ["add", "sub", "mul", "div", "rem", "eq", "lt", "gt", "ge"] {
        assert_secret(&p, op, vec![s(7), i(2)]);
        assert_secret(&p, op, vec![i(7), s(2)]);
        assert_clean(&p, op, vec![i(7), i(2)]);
    }
    assert_secret(
        &p,
        "fadd",
        vec![Value::float(1.0), Value::float(2.0).with_labels(SECRET)],
    );
    assert_secret(&p, "dmul", vec![Value::duration(5), s(3)]);
    assert_secret(
        &p,
        "madd",
        vec![Value::money(5).with_labels(SECRET), Value::money(1)],
    );
    for op in ["ne", "le", "concat"] {
        assert_secret(&p, op, vec![secret("a"), Value::text("b")]);
        assert_secret(&p, op, vec![Value::text("a"), secret("b")]);
        assert_clean(&p, op, vec![Value::text("a"), Value::text("b")]);
    }
    assert_secret(&p, "interp", vec![secret("x")]);
    assert_secret(&p, "spec", vec![s(4)]);
    assert_secret(&p, "range_in", vec![s(5)]);
    assert_secret(&p, "text_in", vec![secret("xyz")]);
    assert_secret(&p, "list_in", vec![s(1)]);
    assert_secret(&p, "map_in", vec![secret("k")]);
    assert_secret(&p, "and_", vec![Value::bool(true).with_labels(SECRET)]);
    assert_secret(&p, "or_", vec![Value::bool(false).with_labels(SECRET)]);
    // `a ?? 0` takes the default because `a` is none: the choice is labelled.
    assert_secret(&p, "coalesce_none", vec![Value::none().with_labels(SECRET)]);
    assert_secret(&p, "coalesce_none", vec![s(3)]);
    assert_secret(&p, "list_eq", vec![s(1)]);
    assert_secret(&p, "list_add", vec![s(1)]);
    // The index selects the element, so the element read is labelled.
    assert_secret(&p, "index", vec![s(1)]);
    assert_secret(&p, "map_index", vec![secret("j")]);
    assert_secret(&p, "field", vec![s(1)]);
    assert_secret(&p, "spread", vec![s(1)]);
    assert_secret(&p, "tuple_part", vec![s(1)]);
    assert_secret(&p, "for_loop", vec![Value::list(vec![i(1), s(2)]).unwrap()]);
    assert_secret(
        &p,
        "for_loop",
        vec![Value::list(vec![i(1), i(2)]).unwrap().with_labels(SECRET)],
    );
    assert_secret(&p, "closure_capture", vec![s(1)]);
    assert_secret(&p, "assign_index", vec![s(1)]);
    assert_secret(&p, "caught_message", vec![secret("why")]);
    assert_secret(&p, "variant", vec![s(3)]);
    assert_secret(&p, "list_lit", vec![s(3)]);
    let record = Value::record(vec![("n", s(1))]).unwrap();
    assert_secret(&p, "opt_chain", vec![record]);
    assert_secret(&p, "opt_chain", vec![Value::none().with_labels(SECRET)]);
    let ok = value(&p, "variant", vec![s(4)]);
    assert_secret(&p, "is_", vec![ok.with_labels(SECRET)]);
    // Parts the secret did not reach stay clean.
    assert_clean(&p, "other_field", vec![s(1)]);
    assert_clean(&p, "index_of_secret_list", vec![s(1)]);
    assert_clean(&p, "list_pattern", vec![s(1)]);
}

const BUILTINS: &str = r#"
fn len(a: Str) -> Int { text.len(a) }
fn upper(a: Str) -> Str { text.upper(a) }
fn trimmed(a: Str) -> Str { text.trim(a) }
fn contains(a: Str) -> Bool { text.contains(a, "x") }
fn split(a: Str) -> (Str, Str)? { text.split_once(a, "=") }
fn joined(a: Str) -> Str { text.join(["x", a], ",") }
fn shown(a: Int) -> Untrusted<Str> { text.show([a]) }
fn list_len(a: [Int]) -> Int { list.len(a) }
fn list_get(a: Int) -> Int? { list.get([1, 2], a) }
fn pushed(a: Int) -> [Int] { [1].push(a) }
fn mapped(a: Int) -> [Int] { [1, 2].map(|x| x + a) }
fn filtered(a: Int) -> [Int] { [1, 2, 3].filter(|x| x > a) }
fn filter_mapped(a: Int) -> [Int] { [1, 2, 3].filter_map(|x| list.get([x], a)) }
fn folded(a: Int) -> Int { [1, 2].fold(a, |s, x| s + x) }
fn sorted(a: Int) -> [Int] { [3, 1, 2].sort_by(|x| x * a) }
fn taken(a: Int) -> [Int] { [1, 2, 3].take(a) }
fn summed(a: Int) -> Int { list.sum([1, a]) }
fn has(a: Int) -> Bool { [1, 2].contains(a) }
fn map_get(a: Str) -> Int? { let m: Map<Str, Int> = { k: 1 }; map.get(m, a) }
fn map_set(a: Str) -> Int { let m: Map<Str, Int> = { k: 1 }; list.len(map.keys(map.set(m, a, 2))) }
fn abs_(a: Int) -> Int { math.abs(a) }
fn min_(a: Int) -> Int { math.min(a, 5) }
fn encoded(a: Str) -> Json { json.encode::<{ s: Str, n: Int }>({ s: a, n: 1 }) }
fn round_trip(a: Str) -> Untrusted<Str> { json.decode::<{ s: Str, n: Int }>(json.encode::<{ s: Str, n: Int }>({ s: a, n: 1 })).s }
fn untouched(a: Str) -> Int { json.decode::<{ s: Str, n: Int }>(json.encode::<{ s: Str, n: Int }>({ s: a, n: 1 })).n }
fn parsed(a: Str) -> Json? { json.get(json.parse(a), "/k") }
fn result_of(a: Int) -> Result<Int> { result(|| a) }
"#;

#[test]
fn built_ins_and_json_propagate_labels() {
    let p = prepared(BUILTINS);
    let s = secret_int;
    for f in ["len", "upper", "trimmed", "contains", "split", "joined"] {
        assert_secret(&p, f, vec![secret("a=b x")]);
    }
    assert_secret(&p, "shown", vec![s(1)]);
    assert_secret(
        &p,
        "list_len",
        vec![
            Value::list(vec![Value::int(1)])
                .unwrap()
                .with_labels(SECRET),
        ],
    );
    for f in [
        "list_get",
        "pushed",
        "mapped",
        "filtered",
        "filter_mapped",
        "folded",
        "sorted",
        "taken",
        "summed",
        "has",
        "abs_",
        "min_",
        "result_of",
    ] {
        assert_secret(&p, f, vec![s(1)]);
    }
    assert_secret(&p, "map_get", vec![secret("k")]);
    assert_secret(&p, "map_set", vec![secret("z")]);
    // `Json` keeps labels on its leaves, through `encode`, `decode` and `parse`.
    assert_secret(&p, "encoded", vec![secret("x")]);
    assert_secret(&p, "round_trip", vec![secret("x")]);
    assert_clean(&p, "untouched", vec![secret("x")]);
    assert_secret(&p, "parsed", vec![secret("{\"k\": 1}")]);
    // A clean list's length is clean even with a secret element: its shape is not secret.
    assert_clean(&p, "list_len", vec![Value::list(vec![s(1)]).unwrap()]);
}

#[test]
fn errors_raised_by_operations_on_secrets_are_labelled() {
    let p = prepared(
        r#"fn f(a: Int) -> Untrusted<Str> { try { [1][a]; "none" } catch e { e.message } }"#,
    );
    assert_secret(&p, "f", vec![secret_int(9)]);
    let raised = run(&p, "f", vec![secret_int(0)]);
    assert!(matches!(raised.outcome, Outcome::Returned(_)));
}

/// Drives a machine by hand, answering its effects with `answer`.
fn drive(
    p: &Arc<Prepared>,
    name: &str,
    args: Vec<Value>,
    answer: &dyn Fn(&ratio_eval::EffectRequest) -> Result<Value, ratio_eval::RtError>,
) -> Outcome {
    let entry = p.find("main.ratio", name).unwrap();
    let mut m = Machine::new(
        Arc::clone(p),
        entry,
        args,
        Limits::default(),
        ratio_eval::CancelToken::new(),
    )
    .unwrap();
    loop {
        match m.run() {
            Suspend::Yield => {}
            Suspend::Wait(w) => w.wait(),
            Suspend::Effect(req) => {
                // Every argument crossing to the host passes the sink check (debug builds
                // assert the summaries agree with a full scan).
                for a in req.args.iter().flatten() {
                    let _ = sink::check(a);
                }
                let r = answer(&req);
                m.resume_effect(r);
            }
            Suspend::Branches(_)
            | Suspend::Fence(_)
            | Suspend::Control(_)
            | Suspend::FrameOpen(_) => {
                panic!("hand-driven machines run without a scheduler")
            }
            Suspend::Done(o) => return o,
        }
    }
}

#[test]
fn only_declassify_removes_labels() {
    let src = r#"
type Note = { text: Str, n: Int }
fn open(x: Secret<Note>) -> Note { declassify(x, because: "the user agreed") }
"#;
    let p = prepared(src);
    let note = Value::record(vec![("text", secret("pin")), ("n", secret_int(4))])
        .unwrap()
        .with_labels(SECRET);
    assert_eq!(note.scan(), SECRET);
    // The host answers only whether the user agreed; the interpreter removes the labels.
    let o = drive(&p, "open", vec![note.clone()], &|req| {
        assert_eq!(&*req.builtin, "declassify");
        Ok(Value::bool(true))
    });
    let Outcome::Returned(v) = o else {
        panic!("raised")
    };
    assert!(v.scan().is_empty());
    assert_eq!(v.field("text").unwrap().as_text(), Some("pin"));
    assert!(sink::check(&v).is_ok());
    // Refused: `Denied`, and nothing comes back.
    let o = drive(&p, "open", vec![note.clone()], &|_| Ok(Value::bool(false)));
    let Outcome::Raised(e) = o else {
        panic!("returned")
    };
    assert_eq!(e.kind(&p), "Denied");
    // A host cannot hand back a different, unlabelled value: any answer but a Bool is refused.
    let o = drive(&p, "open", vec![note], &|_| Ok(Value::text("forged")));
    let Outcome::Raised(e) = o else {
        panic!("returned")
    };
    assert_eq!(e.kind(&p), "Invalid");
}

#[test]
fn the_sink_check_refuses_labelled_values_and_skips_clean_ones() {
    let clean = Value::list(vec![Value::text("a"), Value::int(1)]).unwrap();
    assert!(sink::check(&clean).is_ok());
    assert!(!clean.may_be_labelled());
    let inner = Value::list(vec![Value::text("a"), secret("b")]).unwrap();
    let outer = Value::tuple(vec![
        Value::int(1),
        Value::record(vec![("x", inner)]).unwrap(),
    ])
    .unwrap();
    assert!(outer.may_be_labelled());
    assert_eq!(sink::check(&outer), Err(SECRET));
}

#[test]
fn defaults_and_effect_free_code_never_label() {
    let p = prepared("fn main() -> [Str] { [\"a\", \"b\"].map(|x| x + \"!\") }");
    assert!(labels(&p, "main", Vec::new()).is_empty());
}

// ---- implicit flows in values (chapter 03, "What the guarantee covers") ----

/// Label sources other than [`SECRET`], so a test can tell which value reached a result.
const A: Labels = Labels::source(1);
const B: Labels = Labels::source(2);
const C: Labels = Labels::source(3);

fn int(i: i64, l: Labels) -> Value {
    Value::int(i).with_labels(l)
}

fn flag(b: bool, l: Labels) -> Value {
    Value::bool(b).with_labels(l)
}

fn list(items: Vec<Value>) -> Value {
    Value::list(items).unwrap()
}

fn pair(a: Value, b: Value) -> Value {
    Value::tuple(vec![a, b]).unwrap()
}

const BRANCHES: &str = r#"
fn ok_of(x: Int) -> Result<Int> { Ok { value: x } }
fn if_(c: Bool, a: Int) -> Int { if c { a } else { 0 } }
fn if_no_else(c: Bool) -> () { if c { let z = 1 } }
fn if_list(c: Bool) -> [[Int]] { [if c { [1] } else { [2, 3] }] }
fn if_let_opt(x: Int?) -> Int { if let v = x { 1 } else { 0 } }
fn if_let_tuple(x: (Int, Int)?) -> Int { if let (a, 2) = x { 1 } else { 0 } }
fn if_let_variant(r: Result<Int>) -> Int { if let Ok { value: _ } = r { 1 } else { 2 } }
fn if_let_payload(r: Result<Int>) -> Int { if let Ok { value: 3 } = r { 1 } else { 2 } }
fn match_bind(xs: [Int]) -> Int { match xs { ys => 1 } }
fn match_deep(t: (Int, [Int])) -> Int { match t { (_, [_, 3]) => 1, _ => 2 } }
fn match_record(r: { x: { y: Str }, z: Str }) -> Int {
  match r { { x: { y: "k" }, .. } => 1, _ => 2 }
}
fn match_or(x: Int) -> Int { match x { 1 | 2 => 1, _ => 2 } }
fn match_arms(t: (Int, Int)) -> Int { match t { (1, _) => 10, (_, 2) => 20, _ => 30 } }
fn match_list_prefix(xs: [Int]) -> Int { match xs { [1, 9] => 1, _ => 2 } }
fn guard(x: Int, k: Int) -> Int { match x { v if v > k => 1, _ => 2 } }
fn guard_skipped(x: Int, s: Bool) -> Int { match x { 1 if s => 1, _ => 2 } }
fn catch_guard(s: Bool) -> Int { try { raise fail("t", "m") } catch { e if s => 1, _ => 2 } }
fn while_let(xs: [Int]) -> () {
  var ys = xs
  while let [1, ..rest] = ys { ys = rest }
}
fn while_let_opt(xs: [Int]) -> () {
  var ys = xs
  while let x = ys.first() { ys = ys.take(0) }
}
fn assigned_value(c: Bool) -> Int {
  var n = 0
  n = if c { 1 } else { 2 }
  n
}
"#;

/// The value of `if`, `if let`, `while let` and `match` carries the condition's own labels and,
/// for the pattern forms, those of every value node a tested pattern examined; nothing else.
#[test]
fn branch_values_carry_what_decided_them() {
    let p = prepared(BRANCHES);
    let l = |name: &str, args: Vec<Value>| labels(&p, name, args);
    // `if`: the condition's own labels, added to the branch's own.
    assert_eq!(l("if_", vec![flag(true, A), int(5, B)]), A | B);
    assert_eq!(l("if_", vec![flag(false, A), int(5, B)]), A);
    assert_eq!(l("if_", vec![flag(true, Labels::NONE), int(5, B)]), B);
    assert!(l("if_", vec![flag(false, Labels::NONE), int(5, B)]).is_empty());
    assert_eq!(l("if_no_else", vec![flag(false, A)]), A);
    assert_eq!(l("if_no_else", vec![flag(true, A)]), A);
    // A container value gets them as its own labels; the summaries above it cover them.
    let v = value(&p, "if_list", vec![flag(true, A)]);
    assert!(v.labels().is_empty() && v.summaries_hold());
    assert_eq!(v.elements().unwrap()[0].labels(), A);
    assert_eq!(l("if_list", vec![flag(false, A)]), A);
    // `if let` on an option examines whether it is present: a labelled `none` labels the value.
    assert_eq!(l("if_let_opt", vec![Value::none().with_labels(A)]), A);
    assert_eq!(l("if_let_opt", vec![int(3, A)]), A);
    assert!(l("if_let_opt", vec![Value::int(3)]).is_empty());
    // `(a, 2)` examines the tuple and its second part, not the bound first part.
    assert_eq!(l("if_let_tuple", vec![pair(int(1, A), int(2, B))]), B);
    assert_eq!(l("if_let_tuple", vec![pair(int(1, A), int(5, B))]), B);
    // `_` examines nothing: a labelled payload does not reach the value; the variant's own do.
    let ok = value(&p, "ok_of", vec![int(3, B)]);
    assert!(l("if_let_variant", vec![ok.clone()]).is_empty());
    assert_eq!(l("if_let_variant", vec![ok.clone().with_labels(A)]), A);
    assert_eq!(l("if_let_payload", vec![ok]), B);
    let other = value(&p, "ok_of", vec![int(4, B)]);
    assert_eq!(l("if_let_payload", vec![other]), B);
    // A binding examines nothing, not even the scrutinee's own labels.
    assert!(l("match_bind", vec![list(vec![int(1, A)]).with_labels(B)]).is_empty());
    // `|` alternatives each examine the value they test.
    assert_eq!(l("match_or", vec![int(2, A)]), A);
    assert_eq!(l("match_or", vec![int(7, A)]), A);
}

#[test]
fn nested_patterns_label_the_deep_nodes_they_examine() {
    let p = prepared(BRANCHES);
    let l = |name: &str, args: Vec<Value>| labels(&p, name, args);
    // `(_, [_, 3])` examines the tuple, the list (its length) and its second element only.
    let hit = pair(int(9, C), list(vec![Value::int(1), int(3, B)]));
    assert_eq!(l("match_deep", vec![hit]), B);
    let wild = pair(int(9, C), list(vec![int(1, B), Value::int(3)]));
    assert!(l("match_deep", vec![wild]).is_empty());
    let outer = pair(Value::int(9), list(vec![Value::int(1), Value::int(3)])).with_labels(A);
    assert_eq!(l("match_deep", vec![outer]), A);
    // The list's own labels decide its length, which the pattern examined.
    let shaped = pair(
        Value::int(9),
        list(vec![Value::int(1), Value::int(3)]).with_labels(C),
    );
    assert_eq!(l("match_deep", vec![shaped]), C);
    let rec = |y: &str| {
        let inner = Value::record(vec![("y", Value::text(y).with_labels(B))]).unwrap();
        Value::record(vec![("x", inner), ("z", Value::text("q").with_labels(C))]).unwrap()
    };
    assert_eq!(l("match_record", vec![rec("k")]), B);
    assert_eq!(l("match_record", vec![rec("j")]), B);
}

#[test]
fn arms_tried_before_the_chosen_one_label_it_and_later_ones_do_not() {
    let p = prepared(BRANCHES);
    let l = |name: &str, args: Vec<Value>| labels(&p, name, args);
    // Arm 1 fails on `a`, arm 2 is chosen on `b`: both decided the value.
    assert_eq!(l("match_arms", vec![pair(int(5, A), int(2, B))]), A | B);
    // Arm 1 is chosen: arm 2 never tested `b`.
    assert_eq!(l("match_arms", vec![pair(int(1, A), int(2, B))]), A);
    assert!(l("match_arms", vec![pair(Value::int(1), int(2, B))]).is_empty());
    // Arms 1 and 2 fail and `_` is chosen.
    assert_eq!(l("match_arms", vec![pair(Value::int(5), int(7, B))]), B);
    // A failed pattern adds only the nodes it reached: `[1, 9]` stops at the first element.
    let stops = list(vec![int(5, A), int(9, B)]);
    assert_eq!(l("match_list_prefix", vec![stops]), A);
    let goes_on = list(vec![int(1, A), int(9, B)]);
    assert_eq!(l("match_list_prefix", vec![goes_on]), A | B);
}

#[test]
fn every_guard_evaluated_labels_the_value_including_catch_guards() {
    let p = prepared(BRANCHES);
    let l = |name: &str, args: Vec<Value>| labels(&p, name, args);
    // The guard read `k`: whether it passed or failed, its result decided the value.
    assert_eq!(l("guard", vec![Value::int(5), int(3, A)]), A);
    assert_eq!(l("guard", vec![Value::int(1), int(3, A)]), A);
    // A binding does not examine `x`, but the guard reading it does.
    assert_eq!(l("guard", vec![int(5, B), Value::int(3)]), B);
    // A guard whose pattern failed is never evaluated.
    assert!(l("guard_skipped", vec![Value::int(5), flag(true, A)]).is_empty());
    assert_eq!(l("guard_skipped", vec![Value::int(1), flag(false, A)]), A);
    assert_eq!(l("guard_skipped", vec![Value::int(1), flag(true, A)]), A);
    // `catch` arm guards, passed or failed.
    assert_eq!(l("catch_guard", vec![flag(true, A)]), A);
    assert_eq!(l("catch_guard", vec![flag(false, A)]), A);
    assert!(l("catch_guard", vec![flag(true, Labels::NONE)]).is_empty());
}

#[test]
fn a_while_let_value_carries_the_tests_of_every_iteration() {
    let p = prepared(BRANCHES);
    let l = |name: &str, args: Vec<Value>| labels(&p, name, args);
    // The first iteration's test examined `A 1`; the last one (on `[5]`) was clean.
    assert_eq!(
        l("while_let", vec![list(vec![int(1, A), Value::int(5)])]),
        A
    );
    assert_eq!(
        l("while_let", vec![list(vec![Value::int(1), int(5, B)])]),
        B
    );
    let both = list(vec![int(1, A), int(1, B), Value::int(7)]);
    assert_eq!(l("while_let", vec![both]), A | B);
    assert!(l("while_let", vec![list(vec![Value::int(1), Value::int(1)])]).is_empty());
    // The list's own labels decide every length test.
    assert_eq!(
        l("while_let", vec![list(vec![Value::int(1)]).with_labels(C)]),
        C
    );
    // On an option, presence is examined each time. A present option is its value, so the
    // value's own labels are the option's: `first()` of `[B 1]` is examined, then `none`.
    let shaped = list(vec![Value::int(1)]).with_labels(A);
    assert_eq!(l("while_let_opt", vec![shaped]), A);
    assert_eq!(l("while_let_opt", vec![list(vec![int(1, B)])]), B);
    assert!(l("while_let_opt", vec![list(vec![Value::int(1)])]).is_empty());
}

#[test]
fn assigning_a_branch_value_is_an_explicit_flow() {
    let p = prepared(BRANCHES);
    assert_eq!(labels(&p, "assigned_value", vec![flag(true, A)]), A);
}

/// Labels are not charged: the same program on labelled and clean arguments takes the same
/// steps and heap peak.
#[test]
fn branch_labels_cost_no_steps_or_heap() {
    let p = prepared(BRANCHES);
    let cases: Vec<(&str, Vec<Value>, Vec<Value>)> = vec![
        (
            "match_arms",
            vec![pair(Value::int(5), Value::int(2))],
            vec![pair(int(5, A), int(2, B))],
        ),
        (
            "guard",
            vec![Value::int(1), Value::int(3)],
            vec![Value::int(1), int(3, A)],
        ),
        (
            "while_let",
            vec![list(vec![Value::int(1), Value::int(1), Value::int(5)])],
            vec![list(vec![int(1, A), int(1, B), Value::int(5)])],
        ),
        ("if_list", vec![Value::bool(true)], vec![flag(true, A)]),
        (
            "catch_guard",
            vec![Value::bool(false)],
            vec![flag(false, A)],
        ),
    ];
    for (name, clean, labelled) in cases {
        let a = run(&p, name, clean);
        let b = run(&p, name, labelled);
        assert_eq!((a.steps, a.heap_peak), (b.steps, b.heap_peak), "`{name}`");
    }
}

const NON_GOALS: &str = r"
fn stmt_if(c: Bool) -> Int {
  var n = 0
  if c { n = 1 }
  n
}
fn stmt_match(s: Int) -> Int {
  var n = 0
  match s {
    1 => { n = 5 },
    _ => { n = 0 },
  }
  n
}
fn break_value(c: Bool) -> Int {
  loop {
    if c { break 1 }
    break 2
  }
}
fn early_return(c: Bool) -> Int {
  if c { return 1 }
  2
}
";

/// Documentation: these stay implicit flows the labels do not track (chapter 03; T11's
/// residual risk). A branch taken as a statement, a `var` assigned inside a branch, `break v`
/// and an early `return` carry nothing of the condition that chose them.
#[test]
fn statements_assignments_break_and_return_stay_implicit_flows() {
    let p = prepared(NON_GOALS);
    for c in [true, false] {
        assert_clean(&p, "stmt_if", vec![flag(c, A)]);
        assert_clean(&p, "break_value", vec![flag(c, A)]);
        assert_clean(&p, "early_return", vec![flag(c, A)]);
    }
    assert_clean(&p, "stmt_match", vec![int(1, A)]);
    assert_clean(&p, "stmt_match", vec![int(2, A)]);
}

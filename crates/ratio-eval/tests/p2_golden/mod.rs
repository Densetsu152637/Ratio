//! Slice P2's golden table: what every
//! program of a broad corpus did on `main` at `8bca680`, before the machine's hot path was
//! rewritten. Each row holds the steps, the heap peak, the yields and a digest
//! of the outcome: the value as JSON with the labels of every node (own labels and summary),
//! or the error's class, kind, budget, message and labels; for the rows of this file's own
//! corpus also the outcome under a sweep of step limits, the least heap a run needs and the
//! steps at which a cancellation after the first and second yields stops it.
//!
//! With the fast paths off (`RATIO_FAST_PATHS=off`, or [`Prepared::set_fast_paths`]) every
//! column must be what it was. With them on, everything but the heap must be too; the heap
//! peak and the least heap may be higher by at most the frame credit (4 KiB per
//! machine, so per branch of a concurrent construct), never lower, and the yields and
//! cancellation points do not move.
//!
//! Two tables are kept: `golden/p2.txt`, captured at `8bca680`, and `golden/p2-449f70e.txt`,
//! captured the same way on `main` at `449f70e` (slice F, which changed or added the corpus
//! files in [`CHANGED_SINCE_BASE`] and nothing of the interpreter). Every row must match the
//! second; every row of a file F did not change must also match the first.
//!
//! Slice P2b (last-use moves and in-place updates) adds its own rows ([`p2b_rows`]) and
//! two more tables, captured on `main` at `6f03989` before it, one with the fast paths on
//! (`golden/p2b-6f03989-on.txt`) and one with them off (`golden/p2b-6f03989-off.txt`). Every
//! row must match the table of its setting exactly, the heap peak and least heap included:
//! P2b changes no charge and no charge point, so it states no heap bound.
//!
//! The width-two single-flight row uses the live scheduler with manually completed sleep
//! futures, so its peak measures a run with competing producers and a parked cache waiter.
//!
//! Run both harness tests with `cargo test -p ratio-eval --lib p2_golden`.
//! `P2_GOLDEN_WRITE=1` rewrites `tests/golden/p2.txt` from this build.
//! `P2_GOLDEN_WRITE=p2b` rewrites the `6f03989` table of this run's fast-path setting.
//! Both write modes still require the width fixture's two schedules to agree.

#[path = "../support/mod.rs"]
mod support;
mod width_single_flight;

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, Waker};

use ratio_eval::{CancelToken, Limits, Outcome, Prepared, Value, to_json_text};
use support::SECRET;

const GOLDEN: &str = include_str!("../golden/p2.txt");
const GOLDEN_MAIN: &str = include_str!("../golden/p2-449f70e.txt");
const GOLDEN_P2B_ON: &str = include_str!("../golden/p2b-6f03989-on.txt");
const GOLDEN_P2B_OFF: &str = include_str!("../golden/p2b-6f03989-off.txt");

/// The corpus files slice F changed or added between `8bca680` and `449f70e`.
const CHANGED_SINCE_BASE: &[&str] = &[
    "data/list.comprehend.ratio",
    "equiv/16a-chain-combinators.ratio",
    "equiv/16g-chain-block.ratio",
    "equiv/16h-question-mark.ratio",
    "equiv/16i-chain-all-ok.ratio",
    "equiv/17b-sequence-question.ratio",
    "equiv/18-unwrap-or.ratio",
    "equiv/19d-traverse-question.ratio",
    "equiv/20b-par-fold-question.ratio",
    "equiv/32a-comprehend-filter-map.ratio",
    "equiv/32b-comprehend-implicit-flow.ratio",
    "equiv/32c-comprehend-error-order.ratio",
];

/// The frame credit's bound: how far a machine's live heap may run ahead of the walk's.
const CREDIT: u64 = 4096;

// ---- rendering ----

fn fnv(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// Every node's own labels and summary, in order: the value, then its elements, parts or
/// entries.
fn label_tree(v: &Value, out: &mut String) {
    let _ = write!(out, "({:x}/{:x}", v.labels().bits(), v.summary().bits());
    let kids: Vec<Value> = if let Some(items) = v.elements().or_else(|| v.parts()) {
        items
    } else if let Some(entries) = v.entries() {
        entries.into_iter().flat_map(|(k, x)| [k, x]).collect()
    } else {
        Vec::new()
    };
    for k in &kids {
        label_tree(k, out);
    }
    out.push(')');
}

fn render(p: &Prepared, outcome: &Outcome) -> String {
    let mut out = String::new();
    match outcome {
        Outcome::Returned(v) => {
            out.push_str("ok ");
            out.push_str(&to_json_text(p, v));
            out.push(' ');
            label_tree(v, &mut out);
        }
        Outcome::Raised(e) => {
            let _ = write!(
                out,
                "raised {:?} {} {:?} {:?} {:?} {} ",
                e.class(),
                e.kind(p),
                e.budget(p),
                e.denied_by(p),
                e.message(),
                to_json_text(p, e.value())
            );
            label_tree(e.value(), &mut out);
        }
    }
    out
}

fn short(p: &Prepared, outcome: &Outcome) -> String {
    match outcome {
        Outcome::Returned(v) => format!("ok {:016x}", fnv(&to_json_text(p, v))),
        Outcome::Raised(e) => format!("{} {:?}", e.kind(p), e.budget(p)),
    }
}

// ---- running ----

#[derive(Debug, PartialEq, Eq)]
struct Seen {
    steps: u64,
    peak: u64,
    yields: u64,
    text: String,
}

fn start(
    p: &Arc<Prepared>,
    name: &str,
    args: &[Value],
    limits: Limits,
) -> Option<(ratio_eval::Evaluation, CancelToken)> {
    let entry = p.find("main.ratio", name)?;
    let token = CancelToken::new();
    let eval =
        ratio_eval::evaluate(Arc::clone(p), entry, args.to_vec(), limits, token.clone()).ok()?;
    Some((eval, token))
}

fn seen(p: &Arc<Prepared>, name: &str, args: &[Value], limits: Limits) -> Option<Seen> {
    let (mut eval, _) = start(p, name, args, limits)?;
    let f = ratio_eval::block_on(&mut eval);
    Some(observe(p, &eval, &f))
}

fn observe(p: &Prepared, eval: &ratio_eval::Evaluation, f: &ratio_eval::Finished) -> Seen {
    Seen {
        steps: f.steps,
        peak: f.heap_peak,
        yields: eval.yields(),
        text: render(p, &f.outcome),
    }
}

/// Cancels after the `after`-th time the evaluation yields and runs it to its end: the
/// outcome and the steps it stopped at.
fn cancelled_at(
    p: &Arc<Prepared>,
    name: &str,
    args: &[Value],
    limits: Limits,
    after: u64,
) -> String {
    let Some((mut eval, token)) = start(p, name, args, limits) else {
        return "none".to_owned();
    };
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);
    let mut polls = 0u64;
    loop {
        match Pin::new(&mut eval).poll(&mut cx) {
            Poll::Ready(f) => return format!("{} at {}", short(p, &f.outcome), f.steps),
            Poll::Pending => {
                polls += 1;
                if polls == after {
                    token.cancel();
                }
                assert!(polls < 10_000_000, "{name} does not finish");
            }
        }
    }
}

/// The smallest heap limit under which the run ends as it does without one (by bisection; the
/// runs are deterministic).
fn least_heap(p: &Arc<Prepared>, name: &str, args: &[Value], limits: Limits, want: &str) -> u64 {
    let ends_so =
        |heap: u64| seen(p, name, args, Limits { heap, ..limits }).is_some_and(|s| s.text == want);
    let (mut lo, mut hi) = (0u64, limits.heap);
    while hi - lo > 1 {
        let mid = lo + (hi - lo) / 2;
        if ends_so(mid) {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    hi
}

// ---- the corpus of this file ----

#[derive(Clone, Copy)]
struct Row {
    name: &'static str,
    source: &'static str,
    args: fn() -> Vec<Value>,
    limits: Limits,
    /// Whether the least heap is searched for (a bisection: some dozens of runs).
    heap: bool,
}

const fn row(name: &'static str, source: &'static str, args: fn() -> Vec<Value>) -> Row {
    Row {
        name,
        source,
        args,
        limits: Limits {
            steps: 5_000_000,
            heap: 64 * 1024 * 1024,
            call_depth: 512,
        },
        heap: false,
    }
}

const fn heapy(r: Row) -> Row {
    Row { heap: true, ..r }
}

const fn limited(r: Row, steps: u64, heap: u64, call_depth: u32) -> Row {
    Row {
        limits: Limits {
            steps,
            heap,
            call_depth,
        },
        ..r
    }
}

fn ints(n: i64, secret_at: Option<i64>) -> Value {
    let items = (1..=n)
        .map(|i| {
            let v = Value::int(i * 7 % 101 - 30);
            if Some(i) == secret_at {
                v.with_labels(SECRET)
            } else {
                v
            }
        })
        .collect();
    Value::list(items).unwrap()
}

fn floats(n: i32) -> Value {
    let items = (1..=n)
        .map(|i| Value::float(f64::from(i) * 0.37 - 11.0 + 1e-9 * f64::from(i)))
        .collect();
    Value::list(items).unwrap()
}

fn texts(n: usize) -> Value {
    let items = (0..n).map(|i| Value::text(&"ab".repeat(i % 5))).collect();
    Value::list(items).unwrap()
}

fn none() -> Vec<Value> {
    Vec::new()
}
fn xs() -> Vec<Value> {
    vec![ints(1500, Some(700))]
}
fn xs_plain() -> Vec<Value> {
    vec![ints(1500, None)]
}
fn xs_owned_secret() -> Vec<Value> {
    vec![ints(800, None).with_labels(SECRET)]
}
fn xs_with_zero() -> Vec<Value> {
    let mut v = ints(40, Some(3)).elements().unwrap();
    v[17] = Value::int(0);
    vec![Value::list(v).unwrap()]
}
fn xs_with_max() -> Vec<Value> {
    let mut v = ints(40, Some(3)).elements().unwrap();
    v[22] = Value::int(i64::MAX);
    vec![Value::list(v).unwrap()]
}
fn xs_with_min() -> Vec<Value> {
    let mut v = ints(40, None).elements().unwrap();
    v[9] = Value::int(i64::MIN).with_labels(SECRET);
    vec![Value::list(v).unwrap()]
}
fn fs() -> Vec<Value> {
    vec![floats(1200)]
}
fn ss() -> Vec<Value> {
    vec![texts(600)]
}
fn n_secret() -> Vec<Value> {
    vec![Value::int(300).with_labels(SECRET)]
}
fn n_plain() -> Vec<Value> {
    vec![Value::int(2500)]
}
fn c_xs() -> Vec<Value> {
    vec![Value::bool(true).with_labels(SECRET), ints(600, None)]
}
fn k_xs() -> Vec<Value> {
    vec![Value::int(3).with_labels(SECRET), ints(900, Some(5))]
}
fn small() -> Vec<Value> {
    vec![ints(30, Some(4))]
}

#[allow(clippy::too_many_lines, reason = "one entry per program")]
fn rows() -> Vec<Row> {
    vec![
        // ---- loops ----
        heapy(row(
            "for_list",
            "fn main(xs: [Int]) -> Int {\n  var s = 0\n  for x in xs { s += x }\n  s\n}\n",
            xs,
        )),
        row(
            "for_range",
            "fn main(n: Int) -> Int {\n  var s = 0\n  for i in 0..n { s += i }\n  s\n}\n",
            n_plain,
        ),
        row(
            "while",
            "fn main(n: Int) -> Int {\n  var s = 0\n  var i = 0\n  while i < n {\n    s += i\n    i += 1\n  }\n  s\n}\n",
            n_plain,
        ),
        row(
            "push_loop",
            "fn main(xs: [Int]) -> [Int] {\n  var out: [Int] = []\n  for x in xs { out = list.push(out, x + 1) }\n  out\n}\n",
            xs,
        ),
        heapy(row(
            "for_map_kv",
            "fn main(n: Int) -> (Int, Str) {\n  var m: Map<Str, Int> = {}\n  for i in 0..n { m = map.set(m, \"k{i}\", i) }\n  var s = 0\n  var ks = \"\"\n  for (k, v) in m {\n    s += v\n    ks = ks + k\n  }\n  (s, ks)\n}\n",
            n_secret,
        )),
        row(
            "for_map_kv_secret_own",
            "fn main(c: Bool, xs: [Int]) -> (Int, [Str], [Int]) {\n  let a: Map<Str, Int> = { a: 1, b: 2, c: 3 }\n  let b: Map<Str, Int> = { x: 10 }\n  let m = if c { a } else { b }\n  var s = 0\n  var ks: [Str] = []\n  var vs: [Int] = []\n  for (k, v) in m {\n    s += v\n    ks = list.push(ks, k)\n    vs = list.push(vs, v)\n  }\n  (s, ks, vs)\n}\n",
            c_xs,
        ),
        row(
            "for_map_wild",
            "fn main(n: Int) -> (Int, Int) {\n  var m: Map<Str, Int> = {}\n  for i in 0..n { m = map.set(m, \"{i}\", i * 2) }\n  var a = 0\n  var b = 0\n  for (_, v) in m { a += v }\n  for (k, _) in m { b += text.len(k) }\n  for (_, _) in m { b += 1 }\n  (a, b)\n}\n",
            n_secret,
        ),
        row(
            "for_map_whole_and_nested",
            "fn main(n: Int) -> (Int, Int) {\n  var m: Map<Str, (Int, Int)> = {}\n  for i in 0..n { m = map.set(m, \"{i}\", (i, i + 1)) }\n  var a = 0\n  for e in m {\n    let (k, v) = e\n    a += text.len(k)\n  }\n  var b = 0\n  for (k, (x, y)) in m { b += x * y - text.len(k) }\n  (a, b)\n}\n",
            n_secret,
        ),
        row(
            "for_map_break_continue",
            "fn main(n: Int) -> Int {\n  var m: Map<Str, Int> = {}\n  for i in 0..n { m = map.set(m, \"{i}\", i) }\n  var s = 0\n  for (k, v) in m {\n    if v % 3 == 0 { continue }\n    if text.len(k) > 2 { break }\n    s += v\n  }\n  s\n}\n",
            n_secret,
        ),
        // ---- callbacks with simple lambdas ----
        heapy(row(
            "map_simple",
            "fn main(xs: [Int]) -> [Int] { list.map(xs, |x| x + 1) }\n",
            xs,
        )),
        row(
            "map_owned_secret",
            "fn main(xs: [Int]) -> [Int] { list.map(xs, |x| x * 3 - 1) }\n",
            xs_owned_secret,
        ),
        row(
            "map_capture_secret",
            "fn main(k: Int, xs: [Int]) -> [Int] { list.map(xs, |x| x * k) }\n",
            k_xs,
        ),
        row(
            "map_labelled_callee",
            "fn main(c: Bool, xs: [Int]) -> [Int] {\n  let f = if c { |x: Int| x + 1 } else { |x: Int| x * 2 }\n  list.map(xs, f)\n}\n",
            c_xs,
        ),
        row(
            "map_item_fn",
            "fn double(x: Int) -> Int { x * 2 }\nfn main(xs: [Int]) -> [Int] { list.map(xs, double) }\n",
            xs,
        ),
        heapy(row(
            "filter_simple",
            "fn main(xs: [Int]) -> [Int] { list.filter(xs, |x| x % 3 == 0) }\n",
            xs,
        )),
        heapy(row(
            "fold_simple",
            "fn main(xs: [Int]) -> Int { list.fold(xs, 0, |a, x| a + x) }\n",
            xs,
        )),
        row(
            "fold_overflow",
            "fn main(xs: [Int]) -> Int { list.fold(xs, 0, |a, x| a + x) }\n",
            xs_with_max,
        ),
        row(
            "fold_float",
            "fn main(xs: [Float]) -> Float { list.fold(xs, 0.0, |a, x| a + x * x) }\n",
            fs,
        ),
        row(
            "sort_by_simple",
            "fn main(xs: [Int]) -> [Int] { list.sort_by(xs, |x| 0 - x) }\n",
            xs,
        ),
        row(
            "any_all",
            "fn main(xs: [Int]) -> (Bool, Bool, Bool) { (list.any(xs, |x| x > 60), list.all(xs, |x| x > -100), list.any(xs, |x| x > 1000)) }\n",
            xs,
        ),
        row(
            "find_count",
            "fn main(xs: [Int]) -> (Int?, Int?, Int) { (list.find(xs, |x| x == 41), list.find_index(xs, |x| x == 41), list.count(xs, |x| x % 2 == 0)) }\n",
            xs,
        ),
        row(
            "partition_take_while",
            "fn main(xs: [Int]) -> (([Int], [Int]), [Int]) { (list.partition(xs, |x| x < 0), list.take_while(xs, |x| x < 60)) }\n",
            small,
        ),
        row(
            "min_max_by",
            "fn main(xs: [Int]) -> (Int?, Int?) { (list.min_by(xs, |x| x * x), list.max_by(xs, |x| 0 - x)) }\n",
            xs,
        ),
        row(
            "reduce_map_indexed",
            "fn main(xs: [Int]) -> (Int?, [Int]) { (list.reduce(xs, |a, x| a + x), list.map_indexed(xs, |i, x| i * x)) }\n",
            xs,
        ),
        row(
            "map_indexed_wild",
            "fn main(xs: [Int]) -> [Int] { list.map_indexed(xs, |_, x| x) }\n",
            small,
        ),
        row(
            "scan_zip_with",
            "fn main(xs: [Int]) -> ([Int], [Int]) { (list.scan(xs, 0, |a, x| a + x), list.zip_with(xs, xs, |a, b| a * b)) }\n",
            xs,
        ),
        row(
            "group_unique_by",
            "fn main(xs: [Int]) -> (Map<Int, [Int]>, [Int]) { (list.group_by(xs, |x| x % 7), list.unique_by(xs, |x| x % 11)) }\n",
            xs,
        ),
        row(
            "and_or",
            "fn main(xs: [Int]) -> ([Int], [Int]) { (list.filter(xs, |x| x > 10 and x < 50), list.filter(xs, |x| x < -20 or x > 60)) }\n",
            xs,
        ),
        row(
            "coalesce",
            "fn main(k: Int, xs: [Int]) -> [Int] {\n  let os: [Int?] = [1, none, k, none, 5]\n  list.map(os, |o| o ?? 0)\n}\n",
            k_xs,
        ),
        row(
            "field",
            "fn main(xs: [Int]) -> [{ score: Int }] {\n  let rs = list.map(xs, |x| { score: x })\n  list.filter(rs, |r| r.score > 5)\n}\n",
            small,
        ),
        row(
            "field_float",
            "fn main(xs: [Float]) -> Int {\n  let rs = list.map(xs, |x| { score: x })\n  list.count(rs, |r| r.score > 0.5)\n}\n",
            fs,
        ),
        row(
            "index_capture",
            "fn main(xs: [Int]) -> [Int] {\n  let ys = [10, 20, 30, 40]\n  list.map(xs, |i| ys[i % 4 + 3])\n}\n",
            small,
        ),
        row(
            "index_in_range",
            "fn main(xs: [Int]) -> [Int] {\n  let ys = list.map(xs, |x| x + 1)\n  list.map(list.range(0, 30), |i| ys[i])\n}\n",
            small,
        ),
        row(
            "index_map",
            "fn main(k: Int, xs: [Int]) -> [Int] {\n  let m: Map<Str, Int> = { a: 1, b: k }\n  list.map([\"a\", \"b\", \"c\"], |s| m[s])\n}\n",
            k_xs,
        ),
        row(
            "unary",
            "fn main(xs: [Int]) -> ([Int], [Bool]) { (list.map(xs, |x| -x), list.map(list.map(xs, |x| x > 0), |b| not b)) }\n",
            xs,
        ),
        row(
            "unary_overflow",
            "fn main(xs: [Int]) -> [Int] { list.map(xs, |x| -x) }\n",
            xs_with_min,
        ),
        row(
            "div_zero",
            "fn main(xs: [Int]) -> [Int] { list.map(xs, |x| 100 / x) }\n",
            xs_with_zero,
        ),
        row(
            "div_zero_filter",
            "fn main(xs: [Int]) -> [Int] { list.filter(xs, |x| 100 % x == 1) }\n",
            xs_with_zero,
        ),
        row(
            "div_zero_caught",
            "fn main(xs: [Int]) -> [Int] { try { list.map(xs, |x| 100 / x) } catch e { [] } }\n",
            xs_with_zero,
        ),
        row(
            "div_zero_result",
            "fn main(xs: [Int]) -> Result<[Int]> { result(|| list.map(xs, |x| 100 / x)) }\n",
            xs_with_zero,
        ),
        row(
            "builtin_const",
            "fn main(xs: [Int]) -> ([Int], [Int]) { (list.map(xs, |x| math.abs(x)), list.map(list.map(xs, |x| [x, x]), |l| list.len(l))) }\n",
            small,
        ),
        row(
            "builtin_text_len",
            "fn main(ss: [Str]) -> [Int] { list.map(ss, |s| text.len(s)) }\n",
            ss,
        ),
        row(
            "text_plus",
            "fn main(ss: [Str]) -> [Str] { list.map(ss, |s| s + \"!\") }\n",
            ss,
        ),
        row(
            "compare_containers",
            "fn main(xs: [Int]) -> Int {\n  let ls = list.map(xs, |x| [x % 3, 2])\n  list.count(ls, |l| l == [1, 2])\n}\n",
            xs,
        ),
        row(
            "membership",
            "fn main(xs: [Int]) -> [Int] {\n  let ys = [1, 5, 9, 41, 60]\n  list.filter(xs, |x| x in ys)\n}\n",
            xs,
        ),
        row(
            "floats_simple",
            "fn main(xs: [Float]) -> [Float] { list.map(xs, |x| x * x + 1.0 / 3.0) }\n",
            fs,
        ),
        row(
            "durations",
            "fn main(xs: [Int]) -> [Duration] { list.map(list.map(xs, |x| 5ms), |d| d + 1s) }\n",
            small,
        ),
        // ---- callbacks that are not simple ----
        row(
            "non_simple_block",
            "fn main(xs: [Int]) -> [Int] { list.map(xs, |x| {\n  let y = x * 2\n  y + 1\n}) }\n",
            xs,
        ),
        row(
            "non_simple_if",
            "fn main(xs: [Int]) -> [Int] { list.map(xs, |x| if x > 2 { x } else { 0 }) }\n",
            xs,
        ),
        row(
            "non_simple_match",
            "fn main(xs: [Int]) -> [Str] { list.map(xs, |x| match x { 0 => \"z\", _ => \"n\" }) }\n",
            small,
        ),
        row(
            "non_simple_call",
            "fn main(xs: [Int]) -> [Int] {\n  let f = |x: Int| x + 1\n  list.map(xs, |x| f(x) * 2)\n}\n",
            xs,
        ),
        row(
            "non_simple_show",
            "fn main(xs: [Int]) -> [Str] { list.map(xs, |x| \"v{x}\") }\n",
            small,
        ),
        row(
            "nested_callbacks",
            "fn main(xs: [Int]) -> [Int] {\n  let xss = list.map(xs, |x| [x, x + 1, x * 2])\n  list.map(xss, |l| list.fold(l, 0, |a, x| a + x))\n}\n",
            xs,
        ),
        // ---- limits ----
        limited(
            row(
                "call_depth_one",
                "fn main(xs: [Int]) -> [Int] { list.map(xs, |x| x + 1) }\n",
                small,
            ),
            5_000_000,
            64 << 20,
            1,
        ),
        limited(
            row(
                "call_depth_two",
                "fn main(xs: [Int]) -> [Int] { list.map(xs, |x| x + 1) }\n",
                small,
            ),
            5_000_000,
            64 << 20,
            2,
        ),
        limited(
            row(
                "steps_out_in_map",
                "fn main(xs: [Int]) -> [Int] { list.map(xs, |x| x + 1) }\n",
                xs,
            ),
            3_333,
            64 << 20,
            512,
        ),
        limited(
            heapy(row(
                "heap_map",
                "fn main(xs: [Int]) -> [Int] { list.map(list.map(xs, |x| x + 1), |x| x * 2) }\n",
                xs_plain,
            )),
            5_000_000,
            64 << 20,
            512,
        ),
        // ---- general machine ----
        row(
            "fib",
            "fn fib(n: Int) -> Int { if n < 2 { n } else { fib(n - 1) + fib(n - 2) } }\nfn main() -> Int { fib(16) }\n",
            none,
        ),
        row(
            "par_map_simple",
            "fn main(xs: [Int]) -> [Int] { par_map(xs, |x| x * x) }\n",
            small,
        ),
        row(
            "maybe_either",
            "fn main(k: Int, xs: [Int]) -> (Int?, Result<Int>) { (maybe.map(k, |v| v + 3), either.map(result(|| k), |v| v * 2)) }\n",
            k_xs,
        ),
        row(
            "map_builtins",
            "fn main(k: Int, xs: [Int]) -> (Map<Str, Int>, Map<Str, Int>, Map<Int, Int>, Map<Str, Int>) {\n  let m: Map<Str, Int> = { a: 1, b: k, c: 3 }\n  (map.map_values(m, |v| v * 2), map.filter(m, |key, v| v > 1), map.count_by(xs, |x| x % 5), map.update(m, \"b\", |v| v + 1, 0))\n}\n",
            k_xs,
        ),
        row(
            "q2_if_value",
            "fn main(c: Bool, xs: [Int]) -> [Int] {\n  let ys = if c { xs } else { [] }\n  list.map(ys, |x| x + 1)\n}\n",
            c_xs,
        ),
        row(
            "sum_contains",
            "fn main(xs: [Int]) -> (Int, Bool, Bool) { (list.sum(xs), list.contains(xs, 41), list.contains(xs, 4000)) }\n",
            xs,
        ),
        row(
            "sum_floats",
            "fn main(xs: [Float]) -> Float { list.sum(xs) }\n",
            fs,
        ),
        row(
            "sum_overflow",
            "fn main(xs: [Int]) -> Int { list.sum(xs) }\n",
            xs_with_max,
        ),
        row(
            "sum_empty_owned",
            "fn main(c: Bool, xs: [Int]) -> Int {\n  let e: [Int] = []\n  list.sum(if c { e } else { xs })\n}\n",
            c_xs,
        ),
    ]
    .into_iter()
    .chain(p2b_rows())
    .collect()
}

/// Slice P2b's rows (last-use moves and in-place updates): push and `map.set` loops, and
/// every way the list or map being updated can be seen from elsewhere (another variable, a
/// closure, a returned value, a concurrent branch, a `defer`, a condition's labels), with
/// failures in the middle of the loop. Captured on `main` at `6f03989` (see [`compare_p2b`]).
#[allow(clippy::too_many_lines, reason = "one entry per program")]
fn p2b_rows() -> Vec<Row> {
    vec![
        heapy(row(
            "lv8_push_while",
            "fn main(n: Int) -> [Int] {\n  var out: [Int] = []\n  var i = 0\n  while i < n {\n    out = list.push(out, i * 3)\n    i += 1\n  }\n  out\n}\n",
            n_plain,
        )),
        row(
            "lv8_push_method_forms",
            "fn main(xs: [Int]) -> ([Int], [Int]) {\n  var a: [Int] = []\n  var b: [Int] = []\n  for x in xs {\n    a = a.push(x)\n    b = list.push(b, x * 2)\n  }\n  (a, b)\n}\n",
            xs,
        ),
        heapy(row(
            "lv8_set_build",
            "fn main(n: Int) -> Map<Str, Int> {\n  var m: Map<Str, Int> = {}\n  for i in 0..n { m = map.set(m, \"k{i}\", i) }\n  m\n}\n",
            n_secret,
        )),
        row(
            "lv8_set_replace",
            "fn main(n: Int) -> (Map<Str, Int>, Map<Int, Int>) {\n  var m: Map<Str, Int> = {}\n  var c: Map<Int, Int> = map.from([])\n  for i in 0..n {\n    m = map.set(m, \"k{i % 37}\", i)\n    c = map.set(c, i % 11, i * 2)\n  }\n  (m, c)\n}\n",
            n_secret,
        ),
        row(
            "lv8_set_labelled_keys",
            "fn main(k: Int, xs: [Int]) -> (Map<Int, Int>, Int?) {\n  var m: Map<Int, Int> = map.from([])\n  for x in xs { m = map.set(m, x % 13, x) }\n  m = map.set(m, k, 1)\n  m = map.set(m, 3, 2)\n  (m, map.get(m, 3))\n}\n",
            k_xs,
        ),
        row(
            "lv8_alias_var",
            "fn main(xs: [Int]) -> ([Int], [Int], [Int]) {\n  var out: [Int] = []\n  var snap: [Int] = []\n  var mid: [Int] = []\n  for x in xs {\n    out = list.push(out, x)\n    if x == 41 { snap = out }\n    if x == 13 { mid = out }\n  }\n  out = list.push(out, 1)\n  (out, snap, mid)\n}\n",
            small,
        ),
        row(
            "lv8_alias_capture",
            "fn main(xs: [Int]) -> ([Int], Int, [Int]) {\n  var out: [Int] = []\n  for x in xs { out = list.push(out, x) }\n  let f = || out\n  let g = || list.len(out)\n  for x in xs { out = list.push(out, x * 10) }\n  (f(), g(), out)\n}\n",
            small,
        ),
        row(
            "lv8_alias_return",
            "fn grow(xs: [Int], x: Int) -> [Int] {\n  var ys = xs\n  ys = list.push(ys, x)\n  ys = list.push(ys, x + 1)\n  ys\n}\nfn main(xs: [Int]) -> ([Int], [Int], [Int], [Int]) {\n  var base: [Int] = []\n  for x in xs { base = list.push(base, x) }\n  let a = grow(base, 1)\n  let b = grow(base, 2)\n  var c = grow(a, 3)\n  c = list.push(c, 4)\n  (base, a, b, c)\n}\n",
            small,
        ),
        row(
            "lv8_alias_branch",
            "fn main(xs: [Int]) -> ([Int], [Int], ([Int], [Int]), [Int]) {\n  var base: [Int] = []\n  for x in xs { base = list.push(base, x) }\n  let lens = par_map(xs, |x| {\n    var acc = base\n    acc = list.push(acc, x)\n    var own: [Int] = []\n    own = list.push(own, x)\n    list.len(acc) + acc[0] + list.len(own)\n  })\n  let pair = par { list.push(base, 1); list.push(base, 2) }\n  base = list.push(base, 3)\n  (lens, base, pair, list.map(xs, |x| x))\n}\n",
            small,
        ),
        row(
            "lv8_alias_branch_map",
            "fn main(xs: [Int]) -> ([Int], Map<Int, Int>) {\n  var m: Map<Int, Int> = map.from([])\n  for x in xs { m = map.set(m, x, x) }\n  let sizes = par_map(xs, |x| {\n    var mine = m\n    mine = map.set(mine, x + 1000, x)\n    map.len(mine)\n  })\n  m = map.set(m, 5000, 1)\n  (sizes, m)\n}\n",
            small,
        ),
        row(
            "lv8_alias_map_var",
            "fn main(n: Int) -> (Map<Str, Int>, Map<Str, Int>, Int) {\n  var m: Map<Str, Int> = {}\n  var snap: Map<Str, Int> = {}\n  for i in 0..n {\n    m = map.set(m, \"{i}\", i)\n    if i == 40 { snap = m }\n  }\n  let f = || map.len(m)\n  m = map.set(m, \"40\", -1)\n  m = map.set(m, \"x\", 0)\n  (m, snap, f())\n}\n",
            n_secret,
        ),
        row(
            "lv8_labelled_elements",
            "fn main(k: Int, xs: [Int]) -> ([Int], Int) {\n  var out: [Int] = []\n  for x in xs {\n    if x > 50 { out = list.push(out, x + k) } else { out = list.push(out, x) }\n  }\n  (out, list.sum(out))\n}\n",
            k_xs,
        ),
        row(
            "lv8_owned_labels",
            "fn main(xs: [Int]) -> ([Int], [Int]) {\n  var out = xs\n  for x in [1, 2, 3] { out = list.push(out, x) }\n  var fresh: [Int] = []\n  for x in xs { fresh = list.push(fresh, x) }\n  (out, fresh)\n}\n",
            xs_owned_secret,
        ),
        row(
            "lv8_q2_condition",
            "fn main(c: Bool, xs: [Int]) -> ([Int], [Int], [Int]) {\n  var out: [Int] = []\n  for x in xs { out = list.push(out, x) }\n  let ys = if c { out } else { [] }\n  out = list.push(out, 7)\n  var zs: [Int] = []\n  if c { zs = list.push(zs, 1) }\n  zs = list.push(zs, 2)\n  (ys, out, zs)\n}\n",
            c_xs,
        ),
        row(
            "lv8_failure_mid_loop",
            "fn main(xs: [Int]) -> ([Int], Map<Int, Int>, Int) {\n  var out: [Int] = []\n  var m: Map<Int, Int> = map.from([])\n  let r = try {\n    for x in xs {\n      out = list.push(out, 100 / x)\n      m = map.set(m, x, 100 / x)\n    }\n    0\n  } catch e { 1 }\n  (out, m, r)\n}\n",
            xs_with_zero,
        ),
        row(
            "lv8_failure_map_value",
            "fn main(xs: [Int]) -> (Map<Int, Int>, [Int]) {\n  var m: Map<Int, Int> = map.from([])\n  var out: [Int] = []\n  for x in xs {\n    let r = try { m = map.set(m, x % 7, 100 / x); 0 } catch e { 1 }\n    out = list.push(out, r)\n  }\n  (m, out)\n}\n",
            xs_with_zero,
        ),
        row(
            "lv8_defer_observes",
            "fn main(xs: [Int]) -> ([Int], Int, Int) {\n  var out: [Int] = []\n  var seen = 0\n  let r = try {\n    defer { seen = list.len(out) }\n    for x in xs { out = list.push(out, 100 / x) }\n    0\n  } catch e { 1 }\n  (out, seen, r)\n}\n",
            xs_with_zero,
        ),
        row(
            "lv8_overflow_mid_loop",
            "fn main(xs: [Int]) -> [Int] {\n  var out: [Int] = []\n  for x in xs { out = list.push(out, x + 1) }\n  out\n}\n",
            xs_with_max,
        ),
        row(
            "lv8_nested_elements",
            "fn main(xs: [Int]) -> ([[Int]], Map<Int, [Int]>) {\n  var out: [[Int]] = []\n  var m: Map<Int, [Int]> = map.from([])\n  for x in xs {\n    out = list.push(out, [x, x * 2])\n    m = map.set(m, x % 5, list.push(map.get(m, x % 5) ?? [], x))\n  }\n  (out, m)\n}\n",
            small,
        ),
        row(
            "lv8_other_slots",
            "fn main(xs: [Int]) -> ([Int], [Int], [Int]) {\n  var out: [Int] = []\n  var ys: [Int] = []\n  for x in xs {\n    out = list.push(out, list.len(out))\n    ys = list.push(out, x)\n  }\n  var zs: [Int] = []\n  for x in xs { zs = list.push(zs, { let t = zs; list.len(t) + x }) }\n  (out, ys, zs)\n}\n",
            small,
        ),
        row(
            "lv8_concat_forms",
            "fn main(xs: [Int]) -> ([Int], [Int], [Int]) {\n  var a: [Int] = []\n  var b: [Int] = []\n  for x in xs {\n    a = a + [x]\n    b += [x, x]\n  }\n  var c = a\n  c[0] = 99\n  (a, b, c)\n}\n",
            small,
        ),
        row(
            "lv8_in_callback",
            "fn main(xs: [Int]) -> ([Int], Map<Int, Int>) {
  let e: [Int] = []
  let l = list.fold(xs, e, |acc: [Int], x: Int| {
    var a = acc
    a = list.push(a, x)
    a
  })
  let m0: Map<Int, Int> = map.from([])
  let m = list.fold(xs, m0, |acc: Map<Int, Int>, x: Int| {
    var a = acc
    a = map.set(a, x % 9, x)
    a
  })
  (l, m)
}
",
            small,
        ),
        limited(
            heapy(row(
                "lv8_heap_out",
                "fn main(n: Int) -> Int {\n  var out: [Int] = []\n  var m: Map<Int, Int> = map.from([])\n  var i = 0\n  while i < n {\n    out = list.push(out, i)\n    m = map.set(m, i, i)\n    i += 1\n  }\n  list.len(out) + map.len(m)\n}\n",
                n_plain,
            )),
            5_000_000,
            96 * 1024,
            512,
        ),
        limited(
            row(
                "lv8_steps_out",
                "fn main(xs: [Int]) -> [Int] {\n  var out: [Int] = []\n  for x in xs { out = list.push(out, x) }\n  out\n}\n",
                xs,
            ),
            7_777,
            64 << 20,
            512,
        ),
    ]
}

// ---- the corpus files ----

/// A conformance file's scalar arguments (`// arg:`), each given the secret label, as the
/// conformance runner gives them.
fn scalar_args(text: &str) -> Vec<Value> {
    let mut out = Vec::new();
    for line in text.lines() {
        let Some(rest) = line.strip_prefix("// arg: ") else {
            continue;
        };
        let t = rest.trim();
        let v = if let Some(s) = t.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
            Value::text(s)
        } else if t == "true" || t == "false" {
            Value::bool(t == "true")
        } else if let Ok(i) = t.parse::<i64>() {
            Value::int(i)
        } else if let Ok(f) = t.parse::<f64>() {
            Value::float(f)
        } else {
            return Vec::new();
        };
        out.push(v.with_labels(SECRET));
    }
    out
}

/// Corpus files added after the tables were captured: they have no row to be compared with
/// (`text.locate`, slice G1; `think.needs_lookup`, slice NL; `think.loop_guard`, R-RT/LOOPV;
/// delegation slots, slice R3).
const ADDED_AFTER_TABLES: &[&str] = &[
    "delegation-slot.ratio",
    "text-locate.ratio",
    "needs-lookup-one-sample.ratio",
    "needs-lookup-threshold.ratio",
    "loop-guard.ratio",
];

fn corpus_files() -> Vec<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../conformance");
    let mut files = Vec::new();
    for dir in ["eval", "data", "equiv", "frames"] {
        let Ok(entries) = std::fs::read_dir(root.join(dir)) else {
            continue;
        };
        for e in entries.flatten() {
            let path = e.path();
            let added = path
                .file_name()
                .is_some_and(|f| ADDED_AFTER_TABLES.iter().any(|a| f == *a));
            if path.extension().is_some_and(|x| x == "ratio") && !added {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}

/// Whether a program loads and checks cleanly (a corpus file that is meant to fail to check
/// is not run).
fn program_of(source: &str) -> Option<ratio_ir::Program> {
    let loaded = support::load_files(&[("main.ratio", source)]);
    if !loaded.is_clean() {
        return None;
    }
    let checked = ratio_check::check(&loaded);
    if !checked.is_clean() {
        return None;
    }
    ratio_ir::lower(&loaded, &checked).ok()
}

fn fast_paths_on() -> bool {
    std::env::var("RATIO_FAST_PATHS").map_or(true, |v| v != "off")
}

// ---- the table ----

#[derive(Clone, Debug, PartialEq, Eq)]
struct Golden {
    name: String,
    steps: u64,
    peak: u64,
    yields: u64,
    digest: u64,
    /// The step sweep and cancellations (0 for corpus files).
    sweep: u64,
    /// The least heap (0 when not searched).
    least: u64,
    /// How many machines may hold a frame credit at once: one, or for a program with
    /// concurrent constructs one per branch (at most [`BRANCHES`]).
    machines: u64,
}

/// The most branches a corpus program runs at once.
const BRANCHES: u64 = 16;

fn machines_of(source: &str) -> u64 {
    if source.contains("par") || source.contains("race") {
        1 + BRANCHES
    } else {
        1
    }
}

impl Golden {
    fn line(&self) -> String {
        format!(
            "{} {} {} {} {:016x} {:016x} {}\n",
            self.name, self.steps, self.peak, self.yields, self.digest, self.sweep, self.least
        )
    }

    fn parse(line: &str) -> Option<Golden> {
        let mut w = line.split(' ');
        Some(Golden {
            name: w.next()?.to_owned(),
            steps: w.next()?.parse().ok()?,
            peak: w.next()?.parse().ok()?,
            yields: w.next()?.parse().ok()?,
            digest: u64::from_str_radix(w.next()?, 16).ok()?,
            sweep: u64::from_str_radix(w.next()?, 16).ok()?,
            least: w.next()?.parse().ok()?,
            machines: 1,
        })
    }
}

fn own_row(r: &Row) -> Golden {
    let Some(program) = program_of(r.source) else {
        let loaded = support::load_files(&[("main.ratio", r.source)]);
        let checked = ratio_check::check(&loaded);
        let why: Vec<String> = checked
            .diagnostics
            .iter()
            .map(ToString::to_string)
            .collect();
        panic!(
            "own:{} does not check: {why:?} {:?}",
            r.name, loaded.diagnostics
        );
    };
    let p = ratio_eval::prepare(&program).expect("prepares");
    let args = (r.args)();
    let s = seen(&p, "main", &args, r.limits).expect("runs");
    if std::env::var("P2_GOLDEN_SHOW").is_ok_and(|v| v == "1") {
        let t: String = s.text.chars().take(300).collect();
        println!("own:{} {} {t}", r.name, s.steps);
    }
    let mut sweep = String::new();
    let total = s.steps.max(1);
    let mut points: Vec<u64> = vec![
        1,
        2,
        3,
        4,
        5,
        7,
        10,
        50,
        999,
        1000,
        1001,
        total / 3,
        total / 2,
        total - 1,
        total,
    ];
    points.retain(|&l| l >= 1 && l <= total);
    points.sort_unstable();
    points.dedup();
    for l in points {
        let limits = Limits {
            steps: l,
            ..r.limits
        };
        let x = seen(&p, "main", &args, limits).expect("runs");
        let _ = write!(sweep, "[{l}: {:016x} {}]", fnv(&x.text), x.steps);
    }
    for after in [1, 2] {
        if s.yields >= after {
            let _ = write!(
                sweep,
                "[cancel {after}: {}]",
                cancelled_at(&p, "main", &args, r.limits, after)
            );
        }
    }
    let least = if r.heap {
        least_heap(&p, "main", &args, r.limits, &s.text)
    } else {
        0
    };
    Golden {
        name: format!("own:{}", r.name),
        steps: s.steps,
        peak: s.peak,
        yields: s.yields,
        digest: fnv(&s.text),
        sweep: fnv(&sweep),
        least,
        machines: machines_of(r.source),
    }
}

fn seen_width(p: &Arc<Prepared>, release: width_single_flight::InitialRelease) -> Seen {
    let (mut eval, _) = start(p, "main", &[], Limits::default()).expect("starts width fixture");
    let finished = width_single_flight::run(&mut eval, release);
    observe(p, &eval, &finished)
}

#[test]
fn width_single_flight_schedules() {
    use width_single_flight::InitialRelease::{First, Second};

    let source = include_str!("../../../../conformance/eval/width-single-flight.ratio");
    let p = support::prepared(source);
    let first = seen_width(&p, First);
    let second = seen_width(&p, Second);
    assert_eq!(
        first, second,
        "width fixture differs by initial release order"
    );

    // The compiled table can be stale while regenerating it.
    if matches!(std::env::var("P2_GOLDEN_WRITE").as_deref(), Ok("1" | "p2b")) {
        return;
    }
    let expected = p2b_table()
        .lines()
        .filter_map(Golden::parse)
        .find(|row| row.name == "eval/width-single-flight.ratio:main")
        .expect("the width golden row is present");
    assert_eq!(
        (first.steps, first.peak, first.yields, fnv(&first.text)),
        (
            expected.steps,
            expected.peak,
            expected.yields,
            expected.digest
        )
    );
}

fn corpus_rows(out: &mut Vec<Golden>) {
    for path in corpus_files() {
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Some(program) = program_of(&text) else {
            continue;
        };
        let Ok(p) = ratio_eval::prepare(&program) else {
            continue;
        };
        let dir = path
            .parent()
            .and_then(Path::file_name)
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let file = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let args = scalar_args(&text);
        for (module, name) in p.item_names() {
            if module != "main.ratio" {
                continue;
            }
            let given: &[Value] = if name == "main" { &args } else { &[] };
            let result = if dir == "eval" && file == "width-single-flight.ratio" && name == "main" {
                Some(seen_width(&p, width_single_flight::InitialRelease::First))
            } else {
                seen(&p, &name, given, Limits::default())
            };
            if let Some(s) = result {
                out.push(Golden {
                    name: format!("{dir}/{file}:{name}"),
                    steps: s.steps,
                    peak: s.peak,
                    yields: s.yields,
                    digest: fnv(&s.text),
                    sweep: 0,
                    least: 0,
                    machines: machines_of(&text),
                });
            }
        }
    }
}

fn table() -> Vec<Golden> {
    let rows = rows();
    let broken: Vec<&str> = rows
        .iter()
        .filter(|r| program_of(r.source).is_none())
        .map(|r| r.name)
        .collect();
    assert!(broken.is_empty(), "rows that do not check: {broken:?}");
    let mut out: Vec<Golden> = rows.iter().map(own_row).collect();
    corpus_rows(&mut out);
    out
}

/// Compares the rows `got` with the golden `table` captured at `which` (leaving out, when
/// `skip_changed`, the files changed since `8bca680`).
fn compare(
    got: &[Golden],
    table: &[Golden],
    which: &str,
    skip_changed: bool,
    changed: &dyn Fn(&str) -> bool,
    bad: &mut Vec<String>,
) {
    let fast = fast_paths_on();
    for g in got {
        if skip_changed && changed(&g.name) {
            continue;
        }
        let Some(want) = table.iter().find(|w| w.name == g.name) else {
            bad.push(format!("{which}: no golden row for {}", g.name));
            continue;
        };
        let exact = (g.steps, g.yields, g.digest, g.sweep)
            == (want.steps, want.yields, want.digest, want.sweep);
        let slack = CREDIT * g.machines;
        let heap_ok = if fast {
            (want.peak..=want.peak + slack).contains(&g.peak)
                && (want.least..=want.least + slack).contains(&g.least)
        } else {
            g.peak == want.peak && g.least == want.least
        };
        if !exact || !heap_ok {
            bad.push(format!(
                "{which}: {}: got {}  want {}",
                g.name,
                g.line().trim_end(),
                want.line().trim_end()
            ));
        }
    }
    for w in table {
        let left_out = skip_changed && changed(&w.name);
        if !left_out && !got.iter().any(|g| g.name == w.name) {
            bad.push(format!("{which}: {} is no longer run", w.name));
        }
    }
}

/// The file of the table captured at `6f03989` for this run's fast-path setting.
fn p2b_file() -> &'static str {
    if fast_paths_on() {
        "tests/golden/p2b-6f03989-on.txt"
    } else {
        "tests/golden/p2b-6f03989-off.txt"
    }
}

fn p2b_table() -> &'static str {
    if fast_paths_on() {
        GOLDEN_P2B_ON
    } else {
        GOLDEN_P2B_OFF
    }
}

/// Compares every row with the table captured on `main` at `6f03989`, before slice P2b,
/// for this run's fast-path setting: exactly the same steps, yields, outcome, step
/// sweep, cancellation points, heap peak and least heap. P2b states no heap bound: its
/// in-place updates are charged as the copies were, at the same points.
fn compare_p2b(got: &[Golden], bad: &mut Vec<String>) {
    let want: Vec<Golden> = p2b_table().lines().filter_map(Golden::parse).collect();
    assert!(want.len() > 500, "the 6f03989 table is missing or short");
    for g in got {
        match want.iter().find(|w| w.name == g.name) {
            Some(w) if w.line() == g.line() => {}
            Some(w) => bad.push(format!(
                "6f03989: {}: got {}  want {}",
                g.name,
                g.line().trim_end(),
                w.line().trim_end()
            )),
            None => bad.push(format!("6f03989: no golden row for {}", g.name)),
        }
    }
    for w in &want {
        if !got.iter().any(|g| g.name == w.name) {
            bad.push(format!("6f03989: {} is no longer run", w.name));
        }
    }
}

/// Every program gives what it gave on `main` before slice P2 (see the module comment).
#[test]
fn every_program_behaves_as_before_the_hot_path_rewrite() {
    let all = table();
    if std::env::var("P2_GOLDEN_WRITE").is_ok_and(|v| v == "p2b") {
        let text: String = all.iter().map(Golden::line).collect();
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(p2b_file());
        std::fs::write(path, text).expect("writes the golden table");
        return;
    }
    let mut bad = Vec::new();
    compare_p2b(&all, &mut bad);
    // Slice P2b's rows are newer than the two earlier tables.
    let added: Vec<String> = p2b_rows()
        .iter()
        .map(|r| format!("own:{}", r.name))
        .collect();
    let got: Vec<Golden> = all
        .into_iter()
        .filter(|g| !added.contains(&g.name))
        .collect();
    if std::env::var("P2_GOLDEN_WRITE").is_ok_and(|v| v == "1") {
        let text: String = got.iter().map(Golden::line).collect();
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/p2.txt");
        std::fs::write(path, text).expect("writes the golden table");
        return;
    }
    let base: Vec<Golden> = GOLDEN.lines().filter_map(Golden::parse).collect();
    let main: Vec<Golden> = GOLDEN_MAIN.lines().filter_map(Golden::parse).collect();
    assert!(
        base.len() > 500 && main.len() > 500,
        "a golden table is missing or short"
    );
    let changed = |name: &str| {
        CHANGED_SINCE_BASE
            .iter()
            .any(|f| name.split(':').next() == Some(*f))
    };
    for (table, which, skip_changed) in [(&base, "8bca680", true), (&main, "449f70e", false)] {
        compare(&got, table, which, skip_changed, &changed, &mut bad);
    }
    assert!(
        bad.is_empty(),
        "{} rows differ:\n{}",
        bad.len(),
        bad.join("\n")
    );
}

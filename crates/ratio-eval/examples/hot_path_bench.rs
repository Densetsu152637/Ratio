//! The interpreter's hot-path benchmark (design `loops-and-vector-ops`, "Baseline"): each
//! case's steps and wall time over a list or map passed in as a host value, the median of a
//! few runs, evaluation only (load, check and prepare excluded), limits at their maxima.
//!
//! Run in a release build: `cargo run --release -p ratio-eval --example hot_path_bench`. The
//! sizes are a fifth of the design's (a run takes seconds); `RUNS` sets the runs per case.

use std::sync::Arc;
use std::time::Instant;

use ratio_eval::{CancelToken, Limits, Outcome, Prepared, Value};
use ratio_names::{Loader, MemoryRegistry, PackageId, PackageName, QualifiedName, RelPath, Source};

const SOURCE: &str = r#"
fn for_list(xs: [Int]) -> Int {
  var s = 0
  for x in xs { s += x }
  s
}
fn for_range(n: Int) -> Int {
  var s = 0
  for i in 0..n { s += i }
  s
}
fn while_loop(n: Int) -> Int {
  var s = 0
  var i = 0
  while i < n {
    s += i
    i += 1
  }
  s
}
fn fold(xs: [Int]) -> Int { list.fold(xs, 0, |a, x| a + x) }
fn sum(xs: [Int]) -> Int { list.sum(xs) }
fn map_inc(xs: [Int]) -> [Int] { list.map(xs, |x| x + 1) }
fn push_loop(xs: [Int]) -> [Int] {
  var out: [Int] = []
  for x in xs { out = list.push(out, x + 1) }
  out
}
fn filter_map(xs: [Int]) -> [Int] { xs |> list.filter(|x| x % 2 == 0) |> list.map(|x| x * 3) }
fn filter_loop(xs: [Int]) -> [Int] {
  var out: [Int] = []
  for x in xs {
    if x % 2 == 0 { out = list.push(out, x * 3) }
  }
  out
}
fn build(n: Int) -> Map<Str, Int> {
  var m: Map<Str, Int> = {}
  for i in 0..n { m = map.set(m, "k{i}", i) }
  m
}
fn for_map(m: Map<Str, Int>) -> Int {
  var s = 0
  for (k, v) in m { s += v }
  s
}
fn fold_keys(m: Map<Str, Int>) -> Int { list.fold(map.keys(m), 0, |a, k| a + 1) }
fn loop_dot(a: [Float], b: [Float]) -> Float {
  var s = 0.0
  for i in 0..list.len(a) { s += a[i] * b[i] }
  s
}
fn loop_float_sum(a: [Float]) -> Float {
  var s = 0.0
  for x in a { s += x }
  s
}
fn sum_floats(a: [Float]) -> Float { list.sum(a) }
fn dot(a: [Float], b: [Float]) -> Float { vec.dot(a, b) }
fn mean(a: [Float]) -> Float { math.mean(a) ?? 0.0 }
fn loop_mean(a: [Float]) -> Float {
  var s = 0.0
  var n = 0
  for x in a {
    s += x
    n += 1
  }
  s / math.to_float(n)
}
"#;

fn prepared() -> Arc<Prepared> {
    let package = PackageId::new(Source::User, PackageName::parse("app").unwrap());
    let mut registry = MemoryRegistry::new();
    let rel = RelPath::parse("main.ratio").unwrap();
    registry.set_entry(&package, rel.clone());
    registry.add_file(&package, rel, SOURCE.as_bytes().to_vec());
    let builtin = MemoryRegistry::new();
    let loaded = Loader::new(&registry, &builtin).load(&QualifiedName::parse("user:app").unwrap());
    assert!(loaded.is_clean(), "{:?}", loaded.diagnostics);
    let checked = ratio_check::check(&loaded);
    assert!(
        checked.is_clean(),
        "{:?}",
        checked
            .diagnostics
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
    );
    let program = ratio_ir::lower(&loaded, &checked).expect("lowers");
    ratio_eval::prepare(&program).expect("prepares")
}

const MAXIMA: Limits = Limits {
    steps: Limits::MAX_STEPS,
    heap: Limits::MAX_HEAP,
    call_depth: 512,
};

/// One run: its value, steps and nanoseconds.
fn once(p: &Arc<Prepared>, name: &str, args: &[Value]) -> (Value, u64, u128) {
    let entry = p.find("main.ratio", name).expect("a case");
    let eval = ratio_eval::evaluate(
        Arc::clone(p),
        entry,
        args.to_vec(),
        MAXIMA,
        CancelToken::new(),
    )
    .expect("starts");
    let t = Instant::now();
    let f = ratio_eval::block_on(eval);
    let ns = t.elapsed().as_nanos();
    match f.outcome {
        Outcome::Returned(v) => (v, f.steps, ns),
        Outcome::Raised(e) => panic!("{name} raised {} ({:?})", e.kind(p), e.message()),
    }
}

fn case(p: &Arc<Prepared>, runs: usize, name: &str, n: u64, args: &[Value]) {
    let mut times = Vec::with_capacity(runs);
    let mut steps = 0;
    for _ in 0..runs {
        let (_, s, ns) = once(p, name, args);
        steps = s;
        times.push(ns);
    }
    times.sort_unstable();
    let median = times[times.len() / 2];
    #[allow(clippy::cast_precision_loss, reason = "a report")]
    let (ms, per_step, per_element) = (
        median as f64 / 1e6,
        median as f64 / steps.max(1) as f64,
        median as f64 / n.max(1) as f64,
    );
    println!(
        "{name:<16} n={n:<8} steps={steps:<10} {ms:>9.2} ms {per_step:>7.1} ns/step {per_element:>8.1} ns/element"
    );
}

fn ints(n: i64) -> Value {
    Value::list((0..n).map(|i| Value::int(i % 1000)).collect()).unwrap()
}

fn floats(n: i32) -> Value {
    Value::list(
        (0..n)
            .map(|i| Value::float(f64::from(i % 977) * 0.5))
            .collect(),
    )
    .unwrap()
}

fn main() {
    let runs: usize = std::env::var("RUNS")
        .ok()
        .and_then(|r| r.parse().ok())
        .unwrap_or(5);
    let p = prepared();
    let n: i64 = 200_000;
    let un = 200_000u64;
    let xs = ints(n);
    case(&p, runs, "for_list", un, std::slice::from_ref(&xs));
    case(&p, runs, "for_range", un, &[Value::int(n)]);
    case(&p, runs, "while_loop", un, &[Value::int(n)]);
    case(&p, runs, "fold", un, std::slice::from_ref(&xs));
    case(&p, runs, "sum", un, std::slice::from_ref(&xs));
    case(&p, runs, "map_inc", un, std::slice::from_ref(&xs));
    case(&p, runs, "push_loop", un, std::slice::from_ref(&xs));
    case(&p, runs, "filter_map", un, std::slice::from_ref(&xs));
    case(&p, runs, "filter_loop", un, std::slice::from_ref(&xs));
    let m_n = 20_000u64;
    case(&p, runs, "build", m_n, &[Value::int(20_000)]);
    let (built, _, _) = once(&p, "build", &[Value::int(20_000)]);
    case(&p, runs, "for_map", m_n, std::slice::from_ref(&built));
    case(&p, runs, "fold_keys", m_n, std::slice::from_ref(&built));
    let f_n = 100_000;
    let (left, right) = (floats(f_n), floats(f_n));
    let uf = 100_000u64;
    case(&p, runs, "loop_dot", uf, &[left.clone(), right.clone()]);
    case(&p, runs, "loop_float_sum", uf, std::slice::from_ref(&left));
    case(&p, runs, "sum_floats", uf, std::slice::from_ref(&left));
    case(&p, runs, "dot", uf, &[left.clone(), right]);
    case(&p, runs, "mean", uf, std::slice::from_ref(&left));
    case(&p, runs, "loop_mean", uf, &[left]);
}

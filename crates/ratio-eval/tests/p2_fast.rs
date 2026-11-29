//! Slice P2's fast paths against the general walk (design `loops-and-vector-ops`, LV-2 to
//! LV-5): random simple callbacks give the same values, labels, errors, steps, step-limit
//! points and yields either way (LV-3); a map loop's tuple-free binding keeps its labels and
//! steps (LV-5); every precondition the fast paths rely on falls back to the walk when it does
//! not hold; a yield or a cancellation lands on the same step; and branches the scheduler runs
//! in different completion orders keep their own slots and the `var` restriction (LV-2).

mod support;

use std::fmt::Write as _;
use std::sync::Arc;
use std::time::Duration;

use ratio_eval::frame::Scope;
use ratio_eval::host::Host;
use ratio_eval::scripted::ScriptedHost;
use ratio_eval::{CancelToken, Limits, Machine, Outcome, Prepared, Suspend, Value};
use support::SECRET;

/// The frame credit's bound (LV-4b).
const CREDIT: u64 = 4096;

/// A program prepared twice: with the fast paths on and off.
fn both(source: &str) -> (Arc<Prepared>, Arc<Prepared>) {
    let on = support::prepared(source);
    let mut off = support::prepared(source);
    Arc::get_mut(&mut off)
        .expect("not shared yet")
        .set_fast_paths(false);
    let mut on = on;
    Arc::get_mut(&mut on)
        .expect("not shared yet")
        .set_fast_paths(true);
    (on, off)
}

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

fn render(p: &Prepared, o: &Outcome) -> String {
    let mut out = String::new();
    match o {
        Outcome::Returned(v) => {
            out.push_str(&ratio_eval::to_json_text(p, v));
            label_tree(v, &mut out);
        }
        Outcome::Raised(e) => {
            let _ = write!(
                out,
                "raised {:?} {} {:?} {:?} {}",
                e.class(),
                e.kind(p),
                e.budget(p),
                e.message(),
                ratio_eval::to_json_text(p, e.value())
            );
            label_tree(e.value(), &mut out);
        }
    }
    out
}

/// One run: its rendering, steps, heap peak, yields and the fast paths it took.
struct Run {
    text: String,
    steps: u64,
    peak: u64,
    yields: u64,
    fast: u64,
}

fn run(p: &Arc<Prepared>, args: &[Value], limits: Limits) -> Run {
    let entry = p.find("main.ratio", "main").expect("a main");
    let mut eval = ratio_eval::evaluate(
        Arc::clone(p),
        entry,
        args.to_vec(),
        limits,
        CancelToken::new(),
    )
    .expect("starts");
    let f = ratio_eval::block_on(&mut eval);
    Run {
        text: render(p, &f.outcome),
        steps: f.steps,
        peak: f.heap_peak,
        yields: eval.yields(),
        fast: eval.machine().fast_count(),
    }
}

/// The fast and the general run agree on everything but the heap, which may be higher by the
/// frame credit; the fast run took a fast path and the general one did not.
fn agree(source: &str, args: &[Value], what: &str) -> Run {
    let (on, off) = both(source);
    let (a, b) = (
        run(&on, args, Limits::default()),
        run(&off, args, Limits::default()),
    );
    assert_eq!(a.text, b.text, "{what}: the outcomes differ\n{source}");
    assert_eq!(a.steps, b.steps, "{what}: the steps differ\n{source}");
    assert_eq!(a.yields, b.yields, "{what}: the yields differ\n{source}");
    assert!(
        (b.peak..=b.peak + CREDIT).contains(&a.peak),
        "{what}: heap peak {} against {}\n{source}",
        a.peak,
        b.peak
    );
    assert_eq!(b.fast, 0, "{what}: the general walk took a fast path");
    // Where the steps run out, and what is raised there, is the walk's.
    for limit in [1, b.steps / 3, b.steps / 2, b.steps.saturating_sub(1)] {
        if limit == 0 {
            continue;
        }
        let limits = Limits {
            steps: limit,
            ..Limits::default()
        };
        let (x, y) = (run(&on, args, limits), run(&off, args, limits));
        assert_eq!(
            (x.text, x.steps),
            (y.text, y.steps),
            "{what}: at a limit of {limit} steps\n{source}"
        );
    }
    a
}

// ---- LV-3: random simple callbacks ----

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    fn pick<'a>(&mut self, xs: &[&'a str]) -> &'a str {
        let i = usize::try_from(self.next() % xs.len() as u64).unwrap_or(0);
        xs[i]
    }
}

/// A random `Int` expression over `vars`, the list `ys` and literals that overflow, divide by
/// zero and index out of range now and then.
fn int_expr(r: &mut Rng, vars: &[&str], depth: u32) -> String {
    if depth == 0 || r.below(10) < 3 {
        return match r.below(4) {
            0 | 1 => r.pick(vars).to_owned(),
            _ => r
                .pick(&["0", "1", "2", "3", "7", "100", "9223372036854775807"])
                .to_owned(),
        };
    }
    let d = depth - 1;
    match r.below(10) {
        0..=4 => {
            let op = r.pick(&["+", "-", "*", "/", "%"]);
            format!("({} {op} {})", int_expr(r, vars, d), int_expr(r, vars, d))
        }
        5 => format!("(-{})", int_expr(r, vars, d)),
        6 => format!("math.abs({})", int_expr(r, vars, d)),
        7 => format!("ys[{}]", int_expr(r, vars, d)),
        8 => format!("ys[({}) % 3]", int_expr(r, vars, d)),
        _ => format!("list.len(ys) + {}", int_expr(r, vars, d)),
    }
}

/// A random `Bool` expression over `vars`.
fn bool_expr(r: &mut Rng, vars: &[&str], depth: u32) -> String {
    let d = depth.saturating_sub(1);
    match r.below(if depth == 0 { 1 } else { 5 }) {
        0 => {
            let op = r.pick(&["<", "<=", ">", ">=", "==", "!="]);
            format!("({} {op} {})", int_expr(r, vars, d), int_expr(r, vars, d))
        }
        1 => format!("({} and {})", bool_expr(r, vars, d), bool_expr(r, vars, d)),
        2 => format!("({} or {})", bool_expr(r, vars, d), bool_expr(r, vars, d)),
        3 => format!("(not {})", bool_expr(r, vars, d)),
        _ => format!("({} in ys)", int_expr(r, vars, d)),
    }
}

fn inputs() -> Vec<Value> {
    let xs = [3, -2, 0, 7, 11, 1, i64::MAX, 5, -9, 2, 4, 6];
    let items = xs
        .iter()
        .enumerate()
        .map(|(i, &x)| {
            let v = Value::int(x);
            if i % 4 == 1 { v.with_labels(SECRET) } else { v }
        })
        .collect();
    vec![
        Value::int(3).with_labels(SECRET),
        Value::list(items).unwrap(),
    ]
}

/// LV-3: every random simple callback gives what the walk gives (values, labels, errors and
/// their order, steps and where they run out, yields), and is evaluated directly.
#[test]
fn random_simple_callbacks_match_the_walk() {
    let mut r = Rng(0x9e37_79b9_7f4a_7c15);
    let args = inputs();
    let mut fast_runs = 0;
    for i in 0..160 {
        let source = match i % 5 {
            0 => format!(
                "fn main(k: Int, xs: [Int]) -> [Int] {{\n  let ys = [5, 6, 7]\n  list.map(xs, |x| {})\n}}\n",
                int_expr(&mut r, &["x", "k"], 4)
            ),
            1 => format!(
                "fn main(k: Int, xs: [Int]) -> [Int] {{\n  let ys = [5, 6, 7]\n  list.filter(xs, |x| {})\n}}\n",
                bool_expr(&mut r, &["x", "k"], 3)
            ),
            2 => format!(
                "fn main(k: Int, xs: [Int]) -> Int {{\n  let ys = [5, 6, 7]\n  list.fold(xs, k, |a, x| {})\n}}\n",
                int_expr(&mut r, &["a", "x", "k"], 4)
            ),
            3 => format!(
                "fn main(k: Int, xs: [Int]) -> (Bool, Int) {{\n  let ys = [5, 6, 7]\n  (list.any(xs, |x| {}), list.count(xs, |x| {}))\n}}\n",
                bool_expr(&mut r, &["x", "k"], 3),
                bool_expr(&mut r, &["x", "k"], 3)
            ),
            _ => format!(
                "fn main(k: Int, xs: [Int]) -> [Bool] {{\n  let ys = [5, 6, 7]\n  list.map(xs, |x| {})\n}}\n",
                bool_expr(&mut r, &["x", "k"], 3)
            ),
        };
        let a = agree(&source, &args, &format!("program {i}"));
        if a.fast > 0 {
            fast_runs += 1;
        }
    }
    // Every program's first callback is simple: only a fault before it (none here) would keep
    // the fast path from running.
    assert_eq!(
        fast_runs, 160,
        "the fast path ran in {fast_runs} of 160 programs"
    );
}

/// LV-3 over the forms the random programs leave out: `??`, fields, text `+`, a labelled
/// callee, a closure capturing a secret, `_` parameters, an item function, a call at the depth
/// limit and long runs that yield and are cancelled mid-callback.
#[test]
fn simple_callbacks_of_every_form_match_the_walk() {
    let k_xs = || {
        vec![
            Value::int(4).with_labels(SECRET),
            Value::list((0..3000).map(|i| Value::int(i % 13 - 6)).collect()).unwrap(),
        ]
    };
    let cases = [
        "fn main(k: Int, xs: [Int]) -> [Int] {\n  let os: [Int?] = [1, none, k, none]\n  list.map(os, |o| o ?? k)\n}\n",
        "fn main(k: Int, xs: [Int]) -> Int {\n  let rs = list.map(xs, |x| { score: x, k: k })\n  list.count(rs, |r| r.score > r.k or r.score < 0 - r.k)\n}\n",
        "fn main(k: Int, xs: [Int]) -> [Str] {\n  let ss = list.map(xs, |x| \"{x}\")\n  list.map(ss, |s| s + \"!\")\n}\n",
        "fn main(k: Int, xs: [Int]) -> [Int] {\n  let f = if k > 2 { |x: Int| x + k } else { |x: Int| x - k }\n  list.map(xs, f)\n}\n",
        "fn main(k: Int, xs: [Int]) -> [Int] { list.map_indexed(xs, |_, x| x * k) }\n",
        "fn twice(x: Int) -> Int { x * 2 }\nfn main(k: Int, xs: [Int]) -> [Int] { list.map(xs, twice) }\n",
        "fn main(k: Int, xs: [Int]) -> [Int] { list.sort_by(xs, |x| (x * k) % 7) }\n",
        "fn main(k: Int, xs: [Int]) -> Int { list.fold(xs, 0, |a, x| a + x * x - k) }\n",
        "fn main(k: Int, xs: [Int]) -> ([Int], [Int]) { list.partition(xs, |x| x > k and x != 5 or x == 0 - k) }\n",
        "fn main(k: Int, xs: [Int]) -> Map<Int, Int> { map.count_by(xs, |x| x % k) }\n",
        "fn main(k: Int, xs: [Int]) -> [Int] { list.map(xs, |x| 1000 / (x + 6)) }\n",
        "fn main(k: Int, xs: [Int]) -> Result<[Int]> { result(|| list.map(xs, |x| 1000 / (x + 6))) }\n",
        "fn main(k: Int, xs: [Int]) -> [Int] { try { list.map(xs, |x| 7 % x) } catch e { [k] } }\n",
    ];
    for (i, source) in cases.iter().enumerate() {
        let a = agree(source, &k_xs(), &format!("case {i}"));
        assert!(a.fast > 0, "case {i} never took the fast path");
    }
    let long = agree(
        "fn main(k: Int, xs: [Int]) -> [Int] { list.map(xs, |x| x + k) }\n",
        &k_xs(),
        "a long map",
    );
    assert!(long.yields > 5, "the long map yields {} times", long.yields);
}

/// The fast path takes the steps out of a callback at the depth limit, as the call it
/// replaces would (E-4: a callback runs one call deeper than a loop body).
#[test]
fn the_call_depth_limit_holds_on_the_fast_path() {
    let (on, off) = both("fn main(xs: [Int]) -> [Int] { list.map(xs, |x| x + 1) }\n");
    let xs = vec![Value::list(vec![Value::int(1), Value::int(2)]).unwrap()];
    for depth in [1, 2] {
        let limits = Limits {
            call_depth: depth,
            ..Limits::default()
        };
        let (a, b) = (run(&on, &xs, limits), run(&off, &xs, limits));
        assert_eq!((a.text, a.steps), (b.text, b.steps), "call depth {depth}");
    }
}

/// A yield and a cancellation land on the same step with the fast path as without it:
/// driving the machine by hand, the steps at every yield agree, and so does a cancellation
/// delivered at the fifth.
#[test]
fn yields_and_cancellations_stay_where_they_were() {
    let source = "fn main(xs: [Int]) -> Int {\n  let ys = list.map(xs, |x| x * 3 + 1)\n  list.fold(ys, 0, |a, x| a + x % 5)\n}\n";
    let (on, off) = both(source);
    let xs = Value::list((0..4000).map(Value::int).collect()).unwrap();
    let drive = |p: &Arc<Prepared>, cancel_at: Option<usize>| {
        let entry = p.find("main.ratio", "main").unwrap();
        let token = CancelToken::new();
        let mut m = Machine::new(
            Arc::clone(p),
            entry,
            vec![xs.clone()],
            Limits::default(),
            token.clone(),
        )
        .unwrap();
        let mut at = Vec::new();
        loop {
            match m.run() {
                Suspend::Yield => {
                    at.push(m.steps());
                    if Some(at.len()) == cancel_at {
                        token.cancel();
                    }
                }
                Suspend::Done(o) => return (at, render(p, &o), m.steps(), m.fast_count()),
                other => panic!("unexpected {other:?}"),
            }
        }
    };
    let (a, b) = (drive(&on, None), drive(&off, None));
    assert_eq!((&a.0, &a.1, a.2), (&b.0, &b.1, b.2));
    assert!(a.0.len() > 10 && a.3 > 0 && b.3 == 0);
    let (a, b) = (drive(&on, Some(5)), drive(&off, Some(5)));
    assert_eq!((&a.0, &a.1, a.2), (&b.0, &b.1, b.2));
    assert!(a.1.contains("Cancelled"), "{}", a.1);
}

/// Every precondition of the fast paths that does not hold takes the walk: a body that is not
/// simple, a callee that is not a function, and a built-in in the body that could run on the
/// pool when the machine has one.
#[test]
fn the_fast_paths_fall_back_to_the_walk() {
    let xs = || vec![Value::list((0..50).map(Value::int).collect()).unwrap()];
    for source in [
        "fn main(xs: [Int]) -> [Int] { list.map(xs, |x| { let y = x\n y }) }\n",
        "fn main(xs: [Int]) -> [Int] { list.map(xs, |x| if x > 2 { x } else { 0 }) }\n",
        "fn main(xs: [Int]) -> [Int] {\n  let f = |x: Int| x + 1\n  list.map(xs, |x| f(x))\n}\n",
        "fn main(xs: [Int]) -> [Str] { list.map(xs, |x| \"{x}\") }\n",
        "fn main(xs: [Int]) -> [[Int]] { list.map(xs, |x| [x]) }\n",
        "fn main(xs: [Int]) -> [Int] { list.map(xs, |x| list.sum([x])) }\n",
    ] {
        let a = agree(source, &xs(), source);
        assert_eq!(
            a.fast, 0,
            "a body that is not simple was evaluated directly: {source}"
        );
    }
    // `math.floor` may run on the pool: with one, its callback takes the walk.
    let (on, _) = both("fn main(xs: [Float]) -> [Int] { list.map(xs, |x| math.floor(x)) }\n");
    let fs =
        vec![Value::list((0..50).map(|i| Value::float(f64::from(i) / 3.0)).collect()).unwrap()];
    assert!(run(&on, &fs, Limits::default()).fast > 0);
    let pool = ratio_eval::Pool::new(1);
    let entry = on.find("main.ratio", "main").unwrap();
    let mut eval = ratio_eval::evaluate(
        Arc::clone(&on),
        entry,
        fs.clone(),
        Limits::default(),
        CancelToken::new(),
    )
    .unwrap()
    .offload_to(pool.session());
    let f = ratio_eval::block_on(&mut eval);
    assert!(matches!(f.outcome, Outcome::Returned(_)));
    assert_eq!(eval.machine().fast_count(), 0);
}

// ---- LV-5 ----

/// A map loop with a pattern of two bindings or `_` binds each entry without the tuple: the
/// same values, labels (the map's own on both parts), steps and errors as the walk; other
/// patterns keep the tuple.
#[test]
fn map_loops_bind_entries_as_the_walk_does() {
    let source = "fn main(c: Bool, n: Int) -> (Int, [Str], [Int], Int) {\n  var m: Map<Str, Int> = {}\n  for i in 0..n { m = map.set(m, \"k{i}\", i * 3) }\n  let e: Map<Str, Int> = { z: 1 }\n  let m2 = if c { m } else { e }\n  var s = 0\n  var ks: [Str] = []\n  var vs: [Int] = []\n  for (k, v) in m2 {\n    s += v\n    ks = list.push(ks, k)\n    vs = list.push(vs, v)\n  }\n  for (_, v) in m2 { s += v }\n  for (k, _) in m2 { s += text.len(k) }\n  var t = 0\n  for e in m2 {\n    let (k, v) = e\n    t += v\n  }\n  (s, ks, vs, t)\n}\n";
    for n in [0, 1, 40] {
        let args = [Value::bool(true).with_labels(SECRET), Value::int(n)];
        let a = agree(source, &args, &format!("n = {n}"));
        assert_eq!(a.fast > 0, n > 0, "n = {n}");
    }
}

// ---- LV-2 ----

const BRANCHES: &str = r"
fn helper(n: Int) -> Int {
  let q = n * 2
  q + 1
}

fn branches(order: Int) -> [Int] {
  let base = 100
  par_map([1, 2, 3, 4], |i: Int| {
    let a = i * 10
    time.sleep(if order == 0 { 5ms * (5 - i) } else { 5ms * i })
    var acc = a
    acc += list.fold(list.map([1, 2, 3], |y| y + i + base), 0, |s, y| s + y)
    acc + helper(i)
  }, limit: 4)
}

fn outer_var(order: Int) -> Int {
  var total = 0
  par {
    { time.sleep(if order == 0 { 10ms } else { 1ms }); list.fold([1, 2], 0, |a, x| a + x) };
    { time.sleep(if order == 0 { 1ms } else { 10ms }); total = helper(order); 2 }
  }
  total
}
";

/// Branches the scheduler completes in either order keep their own locals (each machine's
/// slot stack, from the call it was spawned in) and the `var` restriction (a slot keeps the
/// level it was bound at).
#[test]
fn branches_keep_their_own_slots_in_any_completion_order() {
    let (on, off) = both(BRANCHES);
    for p in [&on, &off] {
        for order in [0, 1] {
            let h = Arc::new(ScriptedHost::new("turn", Scope::session()));
            h.load(p);
            let session = h.session();
            let host: Arc<dyn Host> = Arc::clone(&h) as Arc<dyn Host>;
            let run = |name: &str| {
                let eval = ratio_eval::evaluate_with(
                    Arc::clone(p),
                    p.find("main.ratio", name).unwrap(),
                    vec![Value::int(order)],
                    Limits::default(),
                    CancelToken::new(),
                    &session,
                    Arc::clone(&host),
                )
                .unwrap();
                support::with_timeout(move || ratio_eval::block_on(eval))
            };
            let f = run("branches");
            match &f.outcome {
                Outcome::Returned(v) => {
                    assert_eq!(ratio_eval::to_json_text(p, v), "[322,337,352,367]");
                }
                Outcome::Raised(e) => panic!("raised {} {:?}", e.kind(p), e.message()),
            }
            let f = run("outer_var");
            let Outcome::Raised(e) = &f.outcome else {
                panic!("a branch assigned a `var` declared outside it")
            };
            assert!(
                e.message()
                    .is_some_and(|m| m.contains("cannot be assigned inside it")),
                "{:?}",
                e.message()
            );
        }
    }
    let _ = Duration::ZERO;
}

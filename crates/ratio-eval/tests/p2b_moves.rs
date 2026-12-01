//! Slice P2b (design `loops-and-vector-ops`, LV-8): `xs = list.push(xs, x)` and
//! `m = map.set(m, k, v)` update the local's own value in place when nothing else holds it, and
//! no update is ever seen through anything else that holds the value: another local, a closure,
//! a concurrent branch, the package state, a cache, the session store or a tape. Each program
//! is run with the fast paths on and off, which must agree on the value, labels, steps and
//! yields (the golden table, `p2_golden.rs`, checks the heap and every other column against
//! `main` before the slice).

mod support;

use std::fmt::Write as _;
use std::sync::Arc;
use std::time::Duration;

use ratio_eval::control::SessionStore;
use ratio_eval::frame::{Card, Location, Scope};
use ratio_eval::host::{Host, ModelCard, ToolClass};
use ratio_eval::scripted::{Behaviour, ScriptedHost};
use ratio_eval::tape::{RecordOptions, ReplayOptions, Tape, TapeHost};
use ratio_eval::{CancelToken, Finished, Labels, Limits, Outcome, Prepared, Value, to_json_text};

/// The program prepared with the fast paths on and off (whatever `RATIO_FAST_PATHS` says).
fn both(source: &str) -> (Arc<Prepared>, Arc<Prepared>) {
    let mut on = support::prepared(source);
    Arc::get_mut(&mut on)
        .expect("not shared yet")
        .set_fast_paths(true);
    let mut off = support::prepared(source);
    Arc::get_mut(&mut off)
        .expect("not shared yet")
        .set_fast_paths(false);
    (on, off)
}

/// The outcome as JSON with every node's labels.
fn shown(p: &Prepared, f: &Finished) -> String {
    fn labels(v: &Value, out: &mut String) {
        let _ = write!(out, "({:x}/{:x}", v.labels().bits(), v.summary().bits());
        let kids: Vec<Value> = if let Some(items) = v.elements().or_else(|| v.parts()) {
            items
        } else if let Some(entries) = v.entries() {
            entries.into_iter().flat_map(|(k, x)| [k, x]).collect()
        } else {
            Vec::new()
        };
        for k in &kids {
            labels(k, out);
        }
        out.push(')');
    }
    match &f.outcome {
        Outcome::Returned(v) => {
            let mut out = to_json_text(p, v);
            labels(v, &mut out);
            out
        }
        Outcome::Raised(e) => format!("raise {} {}", e.kind(p), e.message().unwrap_or_default()),
    }
}

struct Run {
    text: String,
    steps: u64,
    yields: u64,
    in_place: u64,
}

fn run(p: &Arc<Prepared>, args: &[Value]) -> Run {
    let entry = p.find("main.ratio", "main").expect("a main");
    let mut eval = ratio_eval::evaluate(
        Arc::clone(p),
        entry,
        args.to_vec(),
        Limits::default(),
        CancelToken::new(),
    )
    .expect("starts");
    let f = ratio_eval::block_on(&mut eval);
    Run {
        text: shown(p, &f),
        steps: f.steps,
        yields: eval.yields(),
        in_place: eval.machine().in_place_count(),
    }
}

/// Runs `source` both ways: they agree, and only the fast run updates in place. The fast run.
fn agree(source: &str, args: &[Value]) -> Run {
    let (on, off) = both(source);
    let (a, b) = (run(&on, args), run(&off, args));
    assert_eq!(a.text, b.text);
    assert_eq!((a.steps, a.yields), (b.steps, b.yields));
    assert_eq!(b.in_place, 0, "the general walk updated in place");
    a
}

fn ints(n: i64) -> Value {
    Value::list((0..n).map(Value::int).collect()).unwrap()
}

#[test]
fn push_and_set_loops_update_in_place() {
    let push = agree(
        "fn main(xs: [Int]) -> [Int] {\n  var out: [Int] = []\n  for x in xs { out = list.push(out, x + 1) }\n  out\n}\n",
        &[ints(3000)],
    );
    // A call just after a checkpoint, or whose result a new credit chunk would gather, is made
    // as any other.
    assert!(
        push.in_place > 2900,
        "only {} pushes in place",
        push.in_place
    );
    let set = agree(
        "fn main(n: Int) -> Map<Str, Int> {\n  var m: Map<Str, Int> = {}\n  for i in 0..n { m = map.set(m, \"k{i}\", i) }\n  m\n}\n",
        &[Value::int(2000)],
    );
    assert!(set.in_place > 1900, "only {} sets in place", set.in_place);
    let method = agree(
        "fn main(xs: [Int]) -> [Int] {\n  var out: [Int] = []\n  for x in xs { out = out.push(x) }\n  out\n}\n",
        &[ints(500)],
    );
    assert!(method.in_place > 450);
}

#[test]
fn list_plus_updates_in_place() {
    let r = agree(
        "fn main(xs: [Int]) -> ([Int], [Int], [Int]) {
  var a: [Int] = []
  var b: [Int] = []
  var c: [Int] = []
  for x in xs {
    a = a + [x]
    b += [x, x + 1]
    c = c + xs
  }
  (a, b, list.slice(c, 0, 5))
}
",
        &[ints(300)],
    );
    // Most joins rebuild the right spine without a rotation.
    assert!(r.in_place > 300, "only {} in place", r.in_place);
}

#[test]
fn other_forms_are_not_moved() {
    // Another local's value, an argument that is not the first, a path assignment.
    let r = agree(
        "fn main(xs: [Int]) -> ([Int], [Int], [[Int]]) {\n  var out: [Int] = []\n  var ys: [Int] = []\n  var ls: [[Int]] = [[]]\n  for x in xs {\n    ys = list.push(out, x)\n    out = ys\n    ls[0] = list.push(ls[0], x)\n  }\n  (out, ys, ls)\n}\n",
        &[ints(50)],
    );
    assert_eq!(r.in_place, 0);
}

#[test]
fn a_value_held_elsewhere_is_never_changed() {
    let r = agree(
        "fn main(xs: [Int]) -> ([Int], [Int], [Int], Int, [Int]) {\n  var out: [Int] = []\n  var snap: [Int] = []\n  for x in xs {\n    out = list.push(out, x)\n    if x == 20 { snap = out }\n  }\n  let f = || out\n  let lens = par_map([1, 2, 3], |i| {\n    var mine = out\n    mine = list.push(mine, i)\n    list.len(mine)\n  })\n  for x in xs { out = list.push(out, 0 - x) }\n  (snap, f(), lens, list.len(out), list.slice(out, 0, 3))\n}\n",
        &[ints(40)],
    );
    let want_snap: Vec<String> = (0..=20).map(|i| i.to_string()).collect();
    let want_all: Vec<String> = (0..40).map(|i| i.to_string()).collect();
    assert!(
        r.text.starts_with(&format!(
            "[[{}],[{}],[41,41,41],80,[0,1,2]]",
            want_snap.join(","),
            want_all.join(",")
        )),
        "{}",
        r.text
    );
    assert!(r.in_place > 60);
}

#[test]
fn a_failed_update_leaves_the_local_as_it_was() {
    // `100 / (x - 30)` raises before the call, after the push's argument list has started:
    // the `try` sees the list and map the general walk leaves, and so does a `defer`. (A call
    // that raises itself is tested on the structures: it changes nothing.)
    let r = agree(
        "fn main(xs: [Int]) -> ([Int], Map<Int, Int>, Int, Int) {\n  var out: [Int] = []\n  var m: Map<Int, Int> = map.from([])\n  var seen = 0\n  let r = try {\n    defer { seen = list.len(out) }\n    for x in xs {\n      out = list.push(out, 100 / (x - 30))\n      m = map.set(m, x, x)\n    }\n    0\n  } catch e { 1 }\n  (out, m, seen, r)\n}\n",
        &[ints(40)],
    );
    assert!(r.text.starts_with("[[-3,-3,-3,"), "{}", r.text);
    assert!(r.text.contains("},30,1]"), "{}", r.text);
}

#[test]
fn labels_of_pushed_elements_and_keys_are_kept() {
    let secret = Labels::source(0);
    let r = agree(
        "fn main(k: Int, xs: [Int]) -> ([Int], Map<Int, Int>) {\n  var out: [Int] = []\n  var m: Map<Int, Int> = map.from([])\n  for x in xs {\n    out = list.push(out, x)\n    m = map.set(m, x % 4, x)\n  }\n  out = list.push(out, k)\n  m = map.set(m, k, 0)\n  m = map.set(m, 1, 1)\n  (out, m)\n}\n",
        &[Value::int(2).with_labels(secret), ints(30)],
    );
    assert!(r.in_place > 50);
}

// ---- values the host, the state, a cache or a tape holds ----

fn local_model(h: &ScriptedHost) {
    h.card(ModelCard {
        name: Arc::from("m"),
        location: Location::Local,
        card: Card {
            max_output: Some(100),
            window: Some(8000),
            prices: None,
            local: true,
            ..Card::default()
        },
    })
    .reply("summary", Labels::NONE);
}

fn reads(h: &ScriptedHost) {
    h.tool(
        "read_file",
        ToolClass::abort(false),
        Behaviour::After(Duration::from_millis(1), Value::text("ok")),
    );
    local_model(h);
}

fn host() -> Arc<ScriptedHost> {
    let h = Arc::new(ScriptedHost::new("turn", Scope::session()));
    reads(&h);
    h
}

fn start(
    p: &Arc<Prepared>,
    name: &str,
    h: Arc<dyn Host>,
    session: &ratio_eval::frame::Session,
) -> ratio_eval::Evaluation {
    let entry = p.find("main.ratio", name).expect("an entry");
    ratio_eval::evaluate_with(
        Arc::clone(p),
        entry,
        Vec::new(),
        Limits::default(),
        CancelToken::new(),
        session,
        h,
    )
    .expect("starts")
}

const STORED: &str = r#"
state: { xs: [Int], m: Map<Str, Int> } = { xs: [], m: {} }

fn keep() -> ([Int], Map<Str, Int>, [Int], [Int]) {
  var out: [Int] = []
  var m: Map<Str, Int> = {}
  for i in 0..50 {
    out = list.push(out, i)
    m = map.set(m, "k{i}", i)
  }
  state.set({ xs: out, m: m })
  let cached_first = cached("list", || out, scope: session)
  for i in 0..50 {
    out = list.push(out, 0 - i)
    m = map.set(m, "k{i}", 0 - i)
  }
  let cached_again = cached("list", || [7], scope: session)
  (state.get().xs, state.get().m, cached_first, cached_again)
}

fn read() -> ([Int], Map<Str, Int>) {
  (state.get().xs, state.get().m)
}

fn logged() -> [Int] {
  var out: [Int] = []
  for i in 0..30 {
    let f = tools.read_file("f{i}")
    out = list.push(out, text.len(f.text) + i)
  }
  out
}
"#;

#[test]
fn state_caches_and_the_store_keep_what_they_were_given() {
    let (on, off) = both(STORED);
    let mut seen = Vec::new();
    for p in [&on, &off] {
        let h = host();
        h.load(p);
        let store = Arc::new(SessionStore::new([3; 32]).expect("a key"));
        let eval = start(p, "keep", Arc::clone(&h) as Arc<dyn Host>, &h.session())
            .with_store(Arc::clone(&store));
        let f = support::with_timeout(move || ratio_eval::block_on(eval));
        let first: Vec<String> = (0..50).map(|i| i.to_string()).collect();
        let text = shown(p, &f);
        assert!(
            text.starts_with(&format!("[[{}],", first.join(","))),
            "the state's list changed: {text}"
        );
        assert!(
            text.contains(&format!("[{}],[{}]]", first.join(","), first.join(","))),
            "a cached list changed: {text}"
        );
        assert!(
            text.contains("\"k49\":49"),
            "the state's map changed: {text}"
        );
        // What the session store journaled is what was stored, read back in a new turn.
        let resumed = Arc::new(SessionStore::new([3; 32]).expect("a key"));
        for line in store.take_journal() {
            resumed.restore(&line).expect("restores");
        }
        let eval =
            start(p, "read", Arc::clone(&h) as Arc<dyn Host>, &h.session()).with_store(resumed);
        let r = support::with_timeout(move || ratio_eval::block_on(eval));
        let read = shown(p, &r);
        assert!(
            read.starts_with(&format!("[[{}],", first.join(","))),
            "{read}"
        );
        seen.push((text, read, f.steps));
    }
    assert_eq!(seen[0], seen[1]);
}

#[test]
fn a_recorded_run_replays_the_same() {
    let (on, off) = both(STORED);
    let mut outcomes = Vec::new();
    for p in [&on, &off] {
        let inner = host();
        inner.load(p);
        let tape = Arc::new(TapeHost::record(
            Arc::clone(&inner) as Arc<dyn Host>,
            RecordOptions::new([7; 32]).expect("a key"),
        ));
        let eval = start(
            p,
            "logged",
            Arc::clone(&tape) as Arc<dyn Host>,
            &inner.session(),
        )
        .with_tape(Arc::clone(&tape) as Arc<dyn Tape>);
        let f = support::with_timeout(move || ratio_eval::block_on(eval));
        let text = tape.tape();
        let replayed = host();
        replayed.load(p);
        let tape2 = Arc::new(
            TapeHost::replay(
                Arc::clone(&replayed) as Arc<dyn Host>,
                &text,
                ReplayOptions::default(),
            )
            .expect("loads"),
        );
        let eval = start(
            p,
            "logged",
            Arc::clone(&tape2) as Arc<dyn Host>,
            &replayed.session(),
        )
        .with_tape(Arc::clone(&tape2) as Arc<dyn Tape>);
        let r = support::with_timeout(move || ratio_eval::block_on(eval));
        assert_eq!(shown(p, &f), shown(p, &r));
        assert_eq!(f.steps, r.steps);
        outcomes.push((shown(p, &f), f.steps));
    }
    assert_eq!(outcomes[0], outcomes[1]);
}

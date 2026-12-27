//! Stage 11b: `control` (`par_fold`, single-flight `cached`, `memo` and `once`, `retry`,
//! `fallback`, `ensure`, readings), `rand`, `time` and `state`, against `ScriptedHost`, with
//! record and replay of their tape events.

#![allow(
    clippy::many_single_char_names,
    reason = "programs, hosts, tapes and finishes named briefly"
)]

mod support;

use std::sync::Arc;
use std::time::Duration;

use ratio_eval::control::SessionStore;
use ratio_eval::frame::{Card, Location, Scope};
use ratio_eval::host::{Host, ModelCard, ToolClass};
use ratio_eval::scripted::{Behaviour, ScriptedHost};
use ratio_eval::tape::{
    RecordMode, RecordOptions, ReplayOptions, Resolver, ResumeOptions, Tape, TapeError, TapeHost,
    TapeSink,
};
use ratio_eval::{CancelToken, Finished, Labels, Limits, Outcome, Prepared, Value};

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

fn host(setup: fn(&ScriptedHost), jitter: u64) -> Arc<ScriptedHost> {
    let h = Arc::new(ScriptedHost::new("turn", Scope::session()));
    setup(&h);
    h.jitter(jitter);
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

fn run(p: &Arc<Prepared>, name: &str, h: &Arc<ScriptedHost>) -> Finished {
    h.load(p);
    let session = h.session();
    let eval = start(p, name, Arc::clone(h) as Arc<dyn Host>, &session);
    support::with_timeout(move || ratio_eval::block_on(eval))
}

fn run_stored(
    p: &Arc<Prepared>,
    name: &str,
    h: &Arc<ScriptedHost>,
    store: &Arc<SessionStore>,
) -> Finished {
    h.load(p);
    let session = h.session();
    let eval =
        start(p, name, Arc::clone(h) as Arc<dyn Host>, &session).with_store(Arc::clone(store));
    support::with_timeout(move || ratio_eval::block_on(eval))
}

fn record(
    p: &Arc<Prepared>,
    name: &str,
    setup: fn(&ScriptedHost),
    jitter: u64,
) -> (Finished, String, Arc<TapeHost>) {
    let inner = host(setup, jitter);
    inner.load(p);
    let session = inner.session();
    let tape = Arc::new(TapeHost::record(
        Arc::clone(&inner) as Arc<dyn Host>,
        RecordOptions::new([7; 32]).expect("a key"),
    ));
    let eval = start(p, name, Arc::clone(&tape) as Arc<dyn Host>, &session)
        .with_tape(Arc::clone(&tape) as Arc<dyn Tape>);
    let f = support::with_timeout(move || ratio_eval::block_on(eval));
    let text = tape.tape();
    (f, text, tape)
}

fn replay(
    p: &Arc<Prepared>,
    name: &str,
    setup: fn(&ScriptedHost),
    text: &str,
    permute: Option<u64>,
) -> Result<(Finished, Arc<TapeHost>, Arc<ScriptedHost>), String> {
    let inner = host(setup, 0);
    inner.load(p);
    let session = inner.session();
    let tape = Arc::new(
        TapeHost::replay(
            Arc::clone(&inner) as Arc<dyn Host>,
            text,
            ReplayOptions {
                permute,
                ..ReplayOptions::default()
            },
        )
        .map_err(|e| e.to_string())?,
    );
    let eval = start(p, name, Arc::clone(&tape) as Arc<dyn Host>, &session)
        .with_tape(Arc::clone(&tape) as Arc<dyn Tape>);
    let f = support::with_timeout(move || ratio_eval::block_on(eval));
    Ok((f, tape, inner))
}

fn shown(p: &Prepared, f: &Finished) -> String {
    match &f.outcome {
        Outcome::Returned(v) => ratio_eval::to_json_text(p, v),
        Outcome::Raised(e) => format!("raise {} {}", e.kind(p), e.message().unwrap_or_default()),
    }
}

fn kind(p: &Prepared, f: &Finished) -> String {
    match &f.outcome {
        Outcome::Returned(_) => "returned".into(),
        Outcome::Raised(e) => e.kind(p),
    }
}

fn reads(h: &ScriptedHost) {
    h.tool(
        "read_file",
        ToolClass::abort(false),
        Behaviour::After(Duration::from_millis(1), Value::text("ok")),
    );
    local_model(h);
}

const RAND: &str = r#"
fn draws(i: Int) -> (Int, Float, Bool, Str) {
  tools.read_file("f{i}")
  (rand.int(0, 1000000), rand.float(), rand.bool(), rand.uuid())
}

fn main() -> [(Int, Float, Bool, Str)] {
  par_map([0, 1, 2, 3, 4, 5], draws, limit: 6)
}
"#;

#[test]
fn rand_draws_by_branch_position_under_any_order_without_tape_entries() {
    let p = support::prepared(RAND);
    let mut first = None;
    for jitter in [0u64, 3, 11, 97] {
        let (f, text, _) = record(&p, "main", reads, jitter);
        let got = shown(&p, &f);
        assert!(!got.starts_with("raise"), "{got}");
        assert_eq!(
            *first.get_or_insert_with(|| got.clone()),
            got,
            "order {jitter}"
        );
        // Only the reads are on the tape: draws need no entries.
        let entries = text.lines().filter(|l| l.starts_with("{\"e\":")).count();
        assert_eq!(entries, 6, "{text}");
        for permute in [1, 2, 3] {
            let (r, _, _) = replay(&p, "main", reads, &text, Some(permute)).expect("loads");
            assert_eq!(shown(&p, &r), got, "replay {permute}");
        }
    }
    // Branches draw differently from one another.
    let got = first.unwrap();
    let ints: Vec<&str> = got.split("],[").collect();
    assert_eq!(ints.len(), 6);
    assert!(ints.windows(2).all(|w| w[0] != w[1]));
}

const CACHE: &str = r#"
fn summary() -> Untrusted<Str> {
  cached("repo-summary", || model.generate(prompt { task "summarise" }, opts: { model: "m" }))
}

fn main() -> [Untrusted<Str>] {
  par_map([1, 2, 3, 4, 5, 6, 7, 8], |i: Int| { tools.read_file("f{i}"); summary() }, limit: 8)
}
"#;

#[test]
fn eight_branches_on_one_cached_key_make_one_model_call() {
    let p = support::prepared(CACHE);
    for jitter in [0u64, 5, 13] {
        let h = host(reads, jitter);
        let f = run(&p, "main", &h);
        assert_eq!(
            shown(&p, &f).matches("summary").count(),
            8,
            "{}",
            shown(&p, &f)
        );
        assert_eq!(h.model_calls().len(), 1, "one producer (jitter {jitter})");
    }
}

#[test]
fn cache_events_record_and_replay_under_permuted_orders() {
    let p = support::prepared(CACHE);
    for jitter in [1u64, 7, 29] {
        let (f, text, rec) = record(&p, "main", reads, jitter);
        let got = shown(&p, &f);
        assert!(text.contains("cache_miss"), "{text}");
        for permute in [2, 5, 9] {
            let (r, tape, inner) =
                replay(&p, "main", reads, &text, Some(permute)).unwrap_or_else(|e| panic!("{e}"));
            assert_eq!(shown(&p, &r), got, "replay {permute}\n{text}");
            assert_eq!(tape.events(), rec.events());
            assert_eq!(inner.model_calls().len(), 0, "replay calls no model");
        }
    }
}

/// The cache events of a tape, as `(event, at, branch)`.
fn cache_events(text: &str) -> Vec<String> {
    text.lines()
        .filter(|l| l.contains("\"ev\":\"cache_"))
        .map(str::to_owned)
        .collect()
}

fn flaky(h: &ScriptedHost) {
    reads(h);
    h.tool(
        "write_file",
        ToolClass::abort(false),
        Behaviour::After(Duration::from_millis(30), Value::text("slow")),
    )
    .tool(
        "list_dir",
        ToolClass::abort(false),
        Behaviour::Sequence(vec![Err("boom".into()), Ok(Value::text("listed"))]),
    );
}

const PROMOTE: &str = r#"
fn produce() -> Str {
  cached("k", || { tools.write_file("/w/slow", "x"); tools.list_dir("d"); "value" })
}

fn main() -> [Result<Str>] {
  par_map_settled([0, 1, 2, 3], |i: Int| { tools.read_file("f{i}"); produce() }, limit: 4)
}
"#;

#[test]
fn a_failing_producer_promotes_the_first_waiter_in_branch_path_order() {
    let p = support::prepared(PROMOTE);
    for jitter in [0u64, 3, 17] {
        let (f, text, rec) = record(&p, "main", flaky, jitter);
        let got = shown(&p, &f);
        assert_eq!(
            got.matches("\"value\":\"value\"").count(),
            3,
            "three hits after the promotion: {got}"
        );
        assert_eq!(got.matches("tool_failed").count(), 1, "one failure: {got}");
        let ev = cache_events(&text);
        let promote = ev
            .iter()
            .find(|l| l.contains("cache_promote"))
            .unwrap_or_else(|| panic!("a promotion:\n{}", ev.join("\n")));
        // The promoted waiter is the first open wait in branch-path order.
        let waits: Vec<u32> = ev
            .iter()
            .filter(|l| l.contains("cache_wait"))
            .filter_map(|l| {
                let i = l.find(".b")? + 2;
                l[i..]
                    .chars()
                    .take_while(char::is_ascii_digit)
                    .collect::<String>()
                    .parse()
                    .ok()
            })
            .collect();
        let first = waits.iter().min().expect("waiters");
        assert!(
            promote.contains(&format!(".b{first}/")),
            "{promote} (waits {waits:?})"
        );
        for permute in [1, 4] {
            let (r, tape, _) =
                replay(&p, "main", flaky, &text, Some(permute)).unwrap_or_else(|e| panic!("{e}"));
            assert_eq!(shown(&p, &r), got, "replay {permute}");
            assert_eq!(tape.events(), rec.events());
        }
    }
}

const CROSSED: &str = r#"
fn a() -> Int { cached("a", || { tools.read_file("x"); cached("b", || 1) + 1 }) }
fn b() -> Int { cached("b", || { tools.read_file("y"); cached("a", || 2) + 2 }) }
fn self_lookup() -> Int { cached("k", || cached("k", || 1)) }

fn main() -> (Int, Int) { par { a(); b() } }

fn ancestor() -> [[Int]] { cached("k3", || par_map([1, 2], |i: Int| cached("k3", || [[i]])[0])) }
"#;

#[test]
fn crossed_keys_complete_and_a_cycle_computes_instead_of_waiting() {
    let p = support::prepared(CROSSED);
    let mut cycles = 0;
    for jitter in [0u64, 2, 9, 31] {
        let (f, text, _) = record(&p, "main", reads, jitter);
        assert_eq!(
            kind(&p, &f),
            "returned",
            "{} (jitter {jitter})",
            shown(&p, &f)
        );
        cycles += usize::from(text.contains("cache_cycle"));
        for permute in [1, 3] {
            let (r, _, _) = replay(&p, "main", reads, &text, Some(permute)).expect("loads");
            assert_eq!(shown(&p, &r), shown(&p, &f));
        }
    }
    assert!(cycles > 0, "some order crosses the keys");
    // A lookup below the producer of its own key computes instead of waiting for it.
    let h = host(reads, 0);
    let f = run(&p, "ancestor", &h);
    assert_eq!(shown(&p, &f), "[[1],[2]]");
}

#[test]
fn a_branch_looking_up_the_key_it_computes_raises_invalid() {
    let p = support::prepared(CROSSED);
    let h = host(reads, 0);
    let f = run(&p, "self_lookup", &h);
    assert_eq!(kind(&p, &f), "Invalid", "{}", shown(&p, &f));
}

fn file_text(text: &str) -> Value {
    Value::record(vec![
        ("path", Value::text("p")),
        ("text", Value::text(text)),
        ("first_line", Value::int(1)),
        ("last_line", Value::int(1)),
        ("total_lines", Value::int(1)),
        ("more", Value::bool(false)),
    ])
    .expect("a record")
}

fn secrets(h: &ScriptedHost) {
    local_model(h);
    h.tool(
        "read_file",
        ToolClass::abort(false),
        Behaviour::Reply(file_text("ok")),
    )
    .secret_path("*.env");
}

const SECRET_HIT: &str = r#"
fn secret() -> Untrusted<Str> { cached("s", || tools.read_file("a.env").text) }
harness plain() -> Untrusted<Str> { secret() }
fn main() -> Untrusted<Str> {
  let a = secret()
  plain()
}
"#;

#[test]
fn a_labelled_cached_value_reaching_a_frame_without_secrets_is_denied() {
    let p = support::prepared(SECRET_HIT);
    let h = host(secrets, 0);
    let f = run(&p, "main", &h);
    match &f.outcome {
        Outcome::Raised(e) => {
            assert_eq!(e.kind(&p), "Denied");
            assert_eq!(e.denied_by(&p).as_deref(), Some("sees"));
        }
        Outcome::Returned(v) => panic!("returned {}", ratio_eval::to_json_text(&p, v)),
    }
}

const SESSION: &str = r#"
fn once_secret() -> Untrusted<Str> { once("k", || tools.read_file("a.env").text) }
fn cached_secret() -> Untrusted<Str> {
  cached("c", || tools.read_file("b.env").text, scope: CacheScope.session)
}
fn main() -> (Untrusted<Str>, Untrusted<Str>) { (once_secret(), cached_secret()) }
"#;

#[test]
fn session_and_once_entries_keep_their_labels_in_a_later_turn() {
    let p = support::prepared(SESSION);
    let store = Arc::new(SessionStore::new([5; 32]).expect("a key"));
    let h = host(secrets, 0);
    let f = run_stored(&p, "main", &h, &store);
    assert_eq!(shown(&p, &f), r#"["ok","ok"]"#);
    let journal = store.take_journal();
    assert_eq!(journal.len(), 2, "two records: {journal:?}");
    // A later turn of a resumed session: a fresh store restored from the journal, and a
    // host whose reads would now answer something else, unlabelled.
    let resumed = Arc::new(SessionStore::new([5; 32]).expect("a key"));
    for line in &journal {
        resumed.restore(line).expect("restores");
    }
    let h2 = host(
        |h| {
            h.tool(
                "read_file",
                ToolClass::abort(false),
                Behaviour::Reply(file_text("new")),
            );
        },
        0,
    );
    let f2 = run_stored(&p, "main", &h2, &resumed);
    assert_eq!(shown(&p, &f2), r#"["ok","ok"]"#, "both hits");
    assert!(h2.seen().is_empty(), "no read: both entries hit");
    let Outcome::Returned(v) = &f2.outcome else {
        panic!()
    };
    for part in v.parts().expect("a tuple") {
        assert!(
            !part.scan().is_empty(),
            "the stored value is still labelled"
        );
    }
    // A record whose labels were stripped no longer restores.
    let stripped = journal[0].replace("\\\"s\\\",1,", "\\\"s\\\",0,");
    assert_ne!(stripped, journal[0], "{}", journal[0]);
    assert!(
        SessionStore::new([5; 32])
            .unwrap()
            .restore(&stripped)
            .is_err()
    );
}

// ---- par_fold ----

const FOLD: &str = r#"
fn collect(order: FoldOrder) -> Folded<[Int]> {
  let start: [Int] = []
  par_fold([3, 1, 2, 0], |x: Int| { tools.read_file("f{x}"); x * 10 },
    init: start,
    step: |acc: [Int], i: Int, r: Result<Int>| match r {
      Ok { value } => Fold.Next { acc: list.push(acc, value) },
      Err { error } => Fold.Next { acc: acc },
    },
    order: order)
}

fn by_index() -> Folded<[Int]> { collect(FoldOrder.index) }
fn by_completion() -> Folded<[Int]> { collect(FoldOrder.completion) }

fn first_answer() -> Folded<Int> {
  par_fold(list.range(0, 8), |x: Int| model.generate(prompt { task "q{x}" }, opts: { model: "m" }),
    init: 0,
    step: |acc: Int, i: Int, r: Result<Untrusted<Str>>| Fold.Stop { acc: i },
    limit: 2)
}

fn raising() -> Folded<Int> {
  par_fold([1, 2, 3], |x: Int| { tools.read_file("f{x}"); x },
    init: 0,
    step: |acc: Int, i: Int, r: Result<Int>| { raise fail("step", "no") })
}

fn outside() -> Folded<Int> {
  let c = context.new()
  par_fold([1, 2], |x: Int| x,
    init: 0,
    step: |acc: Int, i: Int, r: Result<Int>| { model.chat(c); Fold.Next { acc: acc + 1 } })
}
"#;

#[test]
fn par_fold_delivers_in_index_order() {
    let p = support::prepared(FOLD);
    for jitter in [0u64, 5, 23] {
        let h = host(reads, jitter);
        let f = run(&p, "by_index", &h);
        assert_eq!(
            shown(&p, &f),
            r#"{"delivered":4,"stopped":false,"value":[30,10,20,0]}"#
        );
    }
}

#[test]
fn par_fold_in_completion_order_replays_in_the_recorded_order() {
    let p = support::prepared(FOLD);
    for jitter in [1u64, 6, 19, 43] {
        let (f, text, rec) = record(&p, "by_completion", reads, jitter);
        let got = shown(&p, &f);
        assert!(got.contains("\"delivered\":4"), "{got}");
        assert_eq!(
            text.matches("\"ev\":\"fold\"").count(),
            4,
            "four deliveries"
        );
        for permute in [2, 7, 11] {
            let (r, tape, _) = replay(&p, "by_completion", reads, &text, Some(permute))
                .unwrap_or_else(|e| panic!("{e}"));
            assert_eq!(shown(&p, &r), got, "replay {permute}");
            assert_eq!(tape.events(), rec.events());
        }
    }
}

#[test]
fn after_stop_branches_not_started_make_no_model_call() {
    let p = support::prepared(FOLD);
    let h = host(reads, 0);
    let f = run(&p, "first_answer", &h);
    assert!(
        shown(&p, &f).contains("\"stopped\":true"),
        "{}",
        shown(&p, &f)
    );
    assert!(shown(&p, &f).contains("\"delivered\":1"));
    let calls = h.model_calls().len();
    assert!(calls <= 3, "{calls} model calls of 8");
    let (f, text, _) = record(&p, "first_answer", reads, 0);
    assert!(text.contains("\"ev\":\"skipped\""), "{text}");
    let (r, _, inner) = replay(&p, "first_answer", reads, &text, Some(3)).expect("loads");
    assert_eq!(shown(&p, &r), shown(&p, &f));
    assert!(inner.model_calls().is_empty());
}

#[test]
fn a_raise_in_step_cancels_the_branches_and_propagates() {
    let p = support::prepared(FOLD);
    let h = host(reads, 0);
    let f = run(&p, "raising", &h);
    assert_eq!(kind(&p, &f), "User", "{}", shown(&p, &f));
}

#[test]
fn a_model_call_in_step_on_an_outside_conversation_is_invalid() {
    let p = support::prepared(FOLD);
    let h = host(
        |h| {
            reads(h);
            h.op("context.new", Ok(Value::int(7)));
        },
        0,
    );
    let f = run(&p, "outside", &h);
    assert_eq!(kind(&p, &f), "Invalid", "{}", shown(&p, &f));
    assert!(shown(&p, &f).contains("made outside"), "{}", shown(&p, &f));
    assert!(h.model_calls().is_empty());
}

// ---- crafted tapes ----

fn is_replay(
    p: &Prepared,
    r: &Result<(Finished, Arc<TapeHost>, Arc<ScriptedHost>), String>,
) -> bool {
    match r {
        Err(_) => true,
        Ok((f, _, _)) => kind(p, f) == "Replay",
    }
}

/// The value of `"key":"…"` in `line`.
fn str_field(line: &str, key: &str) -> String {
    let pat = format!("\"{key}\":\"");
    let i = line
        .find(&pat)
        .unwrap_or_else(|| panic!("no `{key}` in {line}"))
        + pat.len();
    line[i..].chars().take_while(|c| *c != '"').collect()
}

const TWO_KEYS: &str = r#"
fn k(name: Str) -> Int { cached(name, || { tools.write_file("/w/slow", name); 1 }) }

fn main() -> [Int] {
  par_map([0, 1, 2, 3], |i: Int| { tools.read_file("f{i}"); k(if i < 2 { "a" } else { "b" }) }, limit: 4)
}

fn ancestor() -> [[Int]] {
  cached("k3", || par_map([1, 2], |i: Int| { tools.read_file("f{i}"); cached("k3", || [[i]])[0] }))
}
"#;

fn slow_writes(h: &ScriptedHost) {
    reads(h);
    h.tool(
        "write_file",
        ToolClass::abort(false),
        Behaviour::After(Duration::from_millis(20), Value::text("w")),
    );
}

#[test]
fn a_crafted_tape_of_inconsistent_cache_waits_raises_replay() {
    let p = support::prepared(TWO_KEYS);
    let (f, text, _) = record(&p, "main", slow_writes, 0);
    assert_eq!(shown(&p, &f), "[1,1,1,1]");
    let ev = cache_events(&text);
    let misses: Vec<&String> = ev.iter().filter(|l| l.contains("cache_miss")).collect();
    let waits: Vec<&String> = ev.iter().filter(|l| l.contains("cache_wait")).collect();
    assert_eq!(misses.len(), 2, "{}", ev.join("\n"));
    assert!(!waits.is_empty(), "{}", ev.join("\n"));
    // A faithful replay passes.
    let ok = replay(&p, "main", slow_writes, &text, Some(4)).expect("loads");
    assert_eq!(shown(&p, &ok.0), "[1,1,1,1]");
    let wait = waits[0];
    let producer = str_field(wait, "producer");
    let cache = str_field(wait, "cache");
    let other = misses
        .iter()
        .find(|m| str_field(m, "cache") != cache)
        .map(|m| str_field(m, "at"))
        .expect("the other key's producer");
    // The wait names another key's producer.
    let crafted = text.replacen(
        &format!("\"producer\":\"{producer}\""),
        &format!("\"producer\":\"{other}\""),
        1,
    );
    assert!(
        is_replay(&p, &replay(&p, "main", slow_writes, &crafted, None)),
        "another key's producer"
    );
    // The wait names a producer with no earlier miss.
    let crafted = text.replacen(
        &format!("\"producer\":\"{producer}\""),
        "\"producer\":\"turn/c9#0.b9/e9#0\"",
        1,
    );
    assert!(
        is_replay(&p, &replay(&p, "main", slow_writes, &crafted, None)),
        "no earlier miss"
    );
    // The producer's miss comes after the wait (moved past it: renamed to a later lookup).
    let miss_at = str_field(
        misses
            .iter()
            .find(|m| str_field(m, "cache") == cache)
            .unwrap(),
        "at",
    );
    let crafted = text.replacen(
        &format!("\"ev\":\"cache_miss\",\"at\":\"{miss_at}\""),
        &format!("\"ev\":\"cache_miss\",\"at\":\"{miss_at}x\""),
        1,
    );
    assert!(
        is_replay(&p, &replay(&p, "main", slow_writes, &crafted, None)),
        "a producer without its miss"
    );
}

#[test]
fn a_crafted_wait_for_the_waiters_own_ancestor_or_closing_a_cycle_raises_replay() {
    let p = support::prepared(TWO_KEYS);
    let (f, text, _) = record(&p, "ancestor", slow_writes, 0);
    assert_eq!(shown(&p, &f), "[[1],[2]]");
    let ev = cache_events(&text);
    let cycle = ev
        .iter()
        .find(|l| l.contains("cache_cycle"))
        .unwrap_or_else(|| panic!("the branch below its producer computed: {}", ev.join("\n")));
    let ok = replay(&p, "ancestor", slow_writes, &text, Some(2)).expect("loads");
    assert_eq!(shown(&p, &ok.0), "[[1],[2]]");
    // The same lookup recorded as a wait for its own ancestor.
    let crafted = text.replacen(
        cycle.as_str(),
        &cycle.replace("cache_cycle", "cache_wait"),
        1,
    );
    assert!(
        is_replay(&p, &replay(&p, "ancestor", slow_writes, &crafted, None)),
        "a wait for its ancestor"
    );

    // Crossed keys: whichever lookup computed to avoid the cycle, recorded as a wait instead.
    let p = support::prepared(CROSSED);
    let mut found = false;
    for jitter in 0..40u64 {
        let (_, text, _) = record(&p, "main", reads, jitter);
        let Some(cycle) = text.lines().find(|l| l.contains("\"ev\":\"cache_cycle\"")) else {
            continue;
        };
        found = true;
        let crafted = text.replacen(cycle, &cycle.replace("cache_cycle", "cache_wait"), 1);
        assert!(
            is_replay(&p, &replay(&p, "main", reads, &crafted, None)),
            "a wait closing a cycle"
        );
        break;
    }
    assert!(found, "some order crosses the keys");
}

// ---- state ----

const STATE: &str = r#"
state: { count: Int, notes: [Untrusted<Str>] } = { count: 0, notes: [] }

fn bump() -> Int {
  let s = state.update(|s| { count: s.count + 1, notes: s.notes })
  s.count
}

fn remember() -> Int {
  let f = tools.read_file("a.env")
  state.set({ count: state.get().count + 10, notes: [f.text] })
  state.get().count
}

fn read() -> { count: Int, notes: [Untrusted<Str>] } { state.get() }

fn reset() -> Int { state.reset(); state.get().count }

fn in_branch() -> [Int] { par_map([1, 2], |i: Int| state.get().count + i) }
"#;

#[test]
fn state_persists_across_turns_with_its_labels() {
    let p = support::prepared(STATE);
    let store = Arc::new(SessionStore::new([3; 32]).expect("a key"));
    let h = host(secrets, 0);
    assert_eq!(shown(&p, &run_stored(&p, "bump", &h, &store)), "1");
    assert_eq!(shown(&p, &run_stored(&p, "bump", &h, &store)), "2");
    assert_eq!(shown(&p, &run_stored(&p, "remember", &h, &store)), "12");
    // Resumed from the journal.
    let resumed = Arc::new(SessionStore::new([3; 32]).expect("a key"));
    for line in store.take_journal() {
        resumed.restore(&line).expect("restores");
    }
    let f = run_stored(&p, "read", &h, &resumed);
    assert_eq!(shown(&p, &f), r#"{"count":12,"notes":["ok"]}"#);
    let Outcome::Returned(v) = &f.outcome else {
        panic!()
    };
    let notes = v.field("notes").unwrap().elements().unwrap();
    assert!(
        !notes[0].scan().is_empty(),
        "the stored secret is still labelled"
    );
    assert_eq!(
        shown(&p, &run_stored(&p, "in_branch", &h, &resumed)),
        "[13,14]"
    );
    assert_eq!(shown(&p, &run_stored(&p, "reset", &h, &resumed)), "0");
    assert_eq!(
        shown(&p, &run_stored(&p, "read", &h, &resumed)),
        r#"{"count":0,"notes":[]}"#
    );
}

#[test]
fn a_replay_writes_no_state() {
    let p = support::prepared(STATE);
    let (f, text, _) = record(&p, "bump", reads, 0);
    assert_eq!(shown(&p, &f), "1");
    let (r, _, _) = replay(&p, "bump", reads, &text, None).expect("loads");
    assert_eq!(shown(&p, &r), "1");
}

// ---- time, memo, retry, fallback, ensure, readings ----

const MISC: &str = r#"
fn clock() -> (Bool, Bool, Int) {
  let a = time.now()
  let b = time.now()
  let d = time.since(a)
  (b.micros >= a.micros, d >= 0s, time.today().year)
}

fn pure_time() -> (Str, Instant?, Int, Str, Float) {
  let t = time.add({ micros: 0 }, 90s)
  (time.format(t, "%F %T %a", "+01:00"), time.parse("2024-03-01T12:30:00Z"),
   time.date(t).weekday, time.show(3843s), time.seconds(1500ms))
}

fn memoised() -> (Int, Int) {
  let f = memo(|x: Int| { tools.read_file("m{x}"); x * 2 })
  let ys = par_map([1, 1, 2, 1, 2], f)
  (list.sum(ys), f(1))
}

fn retried() -> Str {
  let b = Backoff.Fixed { delay: 1ms }
  retry(|| { tools.list_dir("d"); "done" }, attempts: 3, backoff: b, on: [ErrorKind.ToolFailed])
}

fn fell_back() -> Int {
  let k = ErrorKind.User { tag: "x" }
  fallback([|| { raise fail("x", "no") }, || 2], on: [k])
}

fn ensured() -> Int { ensure(list.get([1, 2], 5), "missing") }

fn readings() -> (Int?, Int) {
  with { budget: { tool_calls: 5 } } {
    tools.read_file("r")
    (budget_left().tool_calls, spent().tool_calls)
  }
}

fn sleepy() -> Bool { time.sleep(1ms); cancelled() }
"#;

#[test]
fn time_readings_are_recorded_and_replayed() {
    let p = support::prepared(MISC);
    let (f, text, _) = record(&p, "clock", reads, 0);
    assert_eq!(shown(&p, &f), "[true,true,2026]");
    assert_eq!(text.matches("\"ev\":\"clock\"").count(), 4, "{text}");
    let (r, _, _) = replay(&p, "clock", reads, &text, None).expect("loads");
    assert_eq!(shown(&p, &r), shown(&p, &f));
    // A clock reading missing from the tape diverges.
    let line = text
        .lines()
        .find(|l| l.contains("\"ev\":\"clock\""))
        .unwrap();
    let crafted = text.replacen(line, &line.replace("\"key\":\"", "\"key\":\"x"), 1);
    assert!(is_replay(&p, &replay(&p, "clock", reads, &crafted, None)));
}

#[test]
fn pure_time_functions() {
    let p = support::prepared(MISC);
    let f = run(&p, "pure_time", &host(reads, 0));
    assert_eq!(
        shown(&p, &f),
        r#"["1970-01-01 01:01:30 Thu",{"micros":1709296200000000},4,"1h 4m 3s",1.5]"#
    );
}

#[test]
fn memo_remembers_by_argument_single_flight() {
    let p = support::prepared(MISC);
    for jitter in [0u64, 4, 12] {
        let h = host(reads, jitter);
        let f = run(&p, "memoised", &h);
        assert_eq!(shown(&p, &f), "[14,2]");
        assert_eq!(h.seen().len(), 2, "one call per distinct argument");
    }
    let (f, text, _) = record(&p, "memoised", reads, 3);
    let (r, _, _) = replay(&p, "memoised", reads, &text, Some(5)).expect("loads");
    assert_eq!(shown(&p, &r), shown(&p, &f));
}

#[test]
fn retry_fallback_ensure_and_readings() {
    let p = support::prepared(MISC);
    let h = host(flaky, 0);
    assert_eq!(shown(&p, &run(&p, "retried", &h)), r#""done""#);
    assert_eq!(h.seen().iter().filter(|s| s.tool == "list_dir").count(), 2);
    assert_eq!(shown(&p, &run(&p, "fell_back", &host(reads, 0))), "2");
    assert_eq!(kind(&p, &run(&p, "ensured", &host(reads, 0))), "Assertion");
    assert_eq!(shown(&p, &run(&p, "readings", &host(reads, 0))), "[4,1]");
    let (f, text, _) = record(&p, "readings", reads, 0);
    assert_eq!(shown(&p, &f), "[4,1]");
    assert_eq!(text.matches("\"ev\":\"reading\"").count(), 2);
    let (r, _, _) = replay(&p, "readings", reads, &text, None).expect("loads");
    assert_eq!(shown(&p, &r), "[4,1]");
    // A reading that does not follow from the rebuilt ledgers is refused.
    let crafted = text.replacen("\"tool_calls\":4", "\"tool_calls\":3", 1);
    assert_ne!(crafted, text);
    assert!(is_replay(
        &p,
        &replay(&p, "readings", reads, &crafted, None)
    ));
    assert_eq!(shown(&p, &run(&p, "sleepy", &host(reads, 0))), "false");
}

/// `conformance/eval/rand-par-branches.ratio` and `width-single-flight.ratio` recorded and
/// replayed under permuted orders: the same values, and no tape entries for the draws.
#[test]
fn the_conformance_files_replay_under_permuted_orders() {
    for name in ["rand-par-branches.ratio", "width-single-flight.ratio"] {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../conformance/eval")
            .join(name);
        let source = std::fs::read_to_string(path).unwrap().replace("\r\n", "\n");
        let p = support::prepared(&source);
        let mut first = None;
        for jitter in [0u64, 8, 21] {
            let (f, text, rec) = record(&p, "main", reads, jitter);
            let got = shown(&p, &f);
            assert!(!got.starts_with("raise"), "{name}: {got}");
            assert_eq!(*first.get_or_insert_with(|| got.clone()), got, "{name}");
            assert!(
                !text.lines().any(|l| l.starts_with("{\"e\":")),
                "{name}: no entries\n{text}"
            );
            for permute in [1, 6] {
                let (r, tape, _) = replay(&p, "main", reads, &text, Some(permute)).expect("loads");
                assert_eq!(shown(&p, &r), got, "{name}: replay {permute}");
                assert_eq!(tape.events(), rec.events(), "{name}");
            }
        }
    }
}

// ---- security review regressions ----

fn record_opts(
    p: &Arc<Prepared>,
    name: &str,
    setup: fn(&ScriptedHost),
    opts: RecordOptions,
    store: Option<&Arc<SessionStore>>,
) -> (Finished, String) {
    let inner = host(setup, 0);
    inner.load(p);
    let session = inner.session();
    let tape = Arc::new(TapeHost::record(Arc::clone(&inner) as Arc<dyn Host>, opts));
    let mut eval = start(p, name, Arc::clone(&tape) as Arc<dyn Host>, &session)
        .with_tape(Arc::clone(&tape) as Arc<dyn Tape>);
    if let Some(s) = store {
        eval = eval.with_store(Arc::clone(s));
    }
    let f = ratio_eval::block_on(eval);
    (f, tape.tape())
}

fn replay_with_store(
    p: &Arc<Prepared>,
    name: &str,
    setup: fn(&ScriptedHost),
    text: &str,
    store: &Arc<SessionStore>,
) -> Finished {
    let inner = host(setup, 0);
    inner.load(p);
    let session = inner.session();
    let tape = Arc::new(
        TapeHost::replay(
            Arc::clone(&inner) as Arc<dyn Host>,
            text,
            ReplayOptions::default(),
        )
        .expect("loads"),
    );
    let eval = start(p, name, Arc::clone(&tape) as Arc<dyn Host>, &session)
        .with_tape(Arc::clone(&tape) as Arc<dyn Tape>)
        .with_store(Arc::clone(store));
    ratio_eval::block_on(eval)
}

#[test]
fn state_is_read_from_the_sessions_store_never_from_a_tape() {
    let p = support::prepared(STATE);
    let store = Arc::new(SessionStore::new([3; 32]).expect("a key"));
    let h = host(secrets, 0);
    assert_eq!(shown(&p, &run_stored(&p, "bump", &h, &store)), "1");
    let snapshot = store.snapshot();
    let (f, text) = record_opts(
        &p,
        "bump",
        reads,
        RecordOptions::new([7; 32]).unwrap(),
        Some(&store),
    );
    assert_eq!(shown(&p, &f), "2");
    assert!(text.contains("\"ev\":\"state\""), "{text}");
    // Replayed against the store the turn started from: the same.
    let same = Arc::new(SessionStore::new([3; 32]).unwrap());
    for l in &snapshot {
        same.restore(l).unwrap();
    }
    assert_eq!(
        shown(&p, &replay_with_store(&p, "bump", reads, &text, &same)),
        "2"
    );
    // Against a store that moved on (or another session's): a divergence, never a state taken
    // from the tape.
    assert_eq!(
        kind(&p, &replay_with_store(&p, "bump", reads, &text, &store)),
        "Replay"
    );
}

const LABELLED_KEY: &str = r#"
fn main() -> Int {
  let f = tools.read_file("a.env")
  cached("k{f.total_lines}", || 1) + cached("k{f.total_lines}", || 2)
}
"#;

#[test]
fn a_labelled_cache_key_is_named_by_the_keyed_digest_in_a_headless_tape() {
    let p = support::prepared(LABELLED_KEY);
    let (f, text) = record_opts(
        &p,
        "main",
        secrets,
        RecordOptions::new([7; 32]).unwrap().headless(true),
        None,
    );
    assert_eq!(shown(&p, &f), "2");
    let ev = cache_events(&text);
    assert_eq!(ev.len(), 3, "{}", ev.join("\n"));
    for l in &ev {
        assert!(str_field(l, "cache").starts_with("k:"), "{l}");
    }
    // And the hit carries the key's labels.
    let Outcome::Returned(v) = &f.outcome else {
        panic!()
    };
    assert!(
        !v.scan().is_empty(),
        "the result was decided by a secret key"
    );
}

const FOLD_LABELS: &str = r#"
fn main() -> Folded<Int> {
  let secret = tools.read_file("a.env").total_lines
  par_fold([1, 2, 3], |x: Int| x, init: 0,
    step: |acc: Int, i: Int, r: Result<Int>| [Fold.Next { acc: acc }, Fold.Stop { acc: acc }][secret])
}
"#;

#[test]
fn delivered_and_stopped_carry_the_labels_of_what_step_returned() {
    let p = support::prepared(FOLD_LABELS);
    let h = host(secrets, 0);
    let f = run(&p, "main", &h);
    assert_eq!(shown(&p, &f), r#"{"delivered":1,"stopped":true,"value":0}"#);
    let Outcome::Returned(v) = &f.outcome else {
        panic!()
    };
    for field in ["delivered", "stopped"] {
        assert!(
            !v.field(field).unwrap().scan().is_empty(),
            "`{field}` is labelled"
        );
    }
}

const CANCELLED_PRODUCERS: &str = r#"
fn k(i: Int) -> Int {
  cached("k{i % 2}", || { tools.write_file("/w/p{i}", "x"); tools.list_dir("d"); i })
}

fn main() -> [Int] {
  par_map([0, 1, 2, 3, 4, 5], |i: Int| {
    tools.read_file("f{i}")
    if i == 4 { raise fail("stop", "a sibling fails") }
    k(i)
  }, limit: 6)
}
"#;

fn jittery(h: &ScriptedHost) {
    h.tool(
        "read_file",
        ToolClass::abort(false),
        Behaviour::After(Duration::from_millis(1), Value::text("ok")),
    )
    .tool(
        "write_file",
        ToolClass::abort(false),
        Behaviour::After(Duration::from_millis(2), Value::text("w")),
    )
    .tool(
        "list_dir",
        ToolClass::abort(false),
        Behaviour::Sequence(vec![Err("boom".into()), Ok(Value::text("listed"))]),
    );
}

/// Producers and waiters cancelled at any point (a failing sibling), under random completion
/// orders: every recording replays, under permuted orders, to the same result and events, and
/// never hangs.
#[test]
fn cancelled_producers_and_waiters_replay_under_any_order() {
    let p = support::prepared(CANCELLED_PRODUCERS);
    let mut promoted_or_left = 0;
    let mut resumed_waiter = false;
    for jitter in 1..=40u64 {
        let (f, text, rec) = record(&p, "main", jittery, jitter * 7919);
        assert!(
            matches!(kind(&p, &f).as_str(), "User" | "ToolFailed"),
            "{}",
            shown(&p, &f)
        );
        promoted_or_left +=
            usize::from(text.contains("cache_promote") || text.contains("cache_leave"));
        if !resumed_waiter {
            let lines: Vec<_> = text.lines().collect();
            let cancellation = lines.windows(2).position(|pair| {
                pair[0].contains(r#""ev":"cancel""#) && pair[1].contains(r#""ev":"cache_leave""#)
            });
            if let Some(index) = cancellation {
                let prefix = lines[..index + 2].join("\n");
                assert_waiter_cut_resumes(&p, &prefix);
                resumed_waiter = true;
            }
        }
        for permute in [jitter, jitter + 50] {
            let (tx, rx) = std::sync::mpsc::channel();
            let (p2, text2) = (Arc::clone(&p), text.clone());
            std::thread::spawn(move || {
                let r = replay(&p2, "main", jittery, &text2, Some(permute))
                    .map(|(f, t, _)| (shown(&p2, &f), t.events()));
                let _ = tx.send(r);
            });
            let r = rx
                .recv_timeout(Duration::from_secs(20))
                .unwrap_or_else(|_| panic!("the replay hung (jitter {jitter})\n{text}"));
            let (got, events) = r.expect("loads");
            assert_eq!(
                got,
                shown(&p, &f),
                "jitter {jitter}, permute {permute}\n{text}"
            );
            assert_eq!(events, rec.events());
        }
    }
    assert!(
        promoted_or_left > 0,
        "some order promotes a waiter or cancels one"
    );
    assert!(resumed_waiter, "a recorded waiter cancellation was resumed");
}

struct CacheResumeSink;

impl TapeSink for CacheResumeSink {
    fn append(&self, _: &str) -> Result<(), TapeError> {
        Ok(())
    }
}

struct CacheResumeResolver;

impl Resolver for CacheResumeResolver {}

fn assert_waiter_cut_resumes(program: &Arc<Prepared>, prefix: &str) {
    let inner = host(jittery, 0);
    inner.load(program);
    let tape = Arc::new(
        TapeHost::resume(
            Arc::clone(&inner) as Arc<dyn Host>,
            prefix,
            ResumeOptions {
                redaction_key: [7; 32],
                mode: RecordMode::Default,
                since_start: Duration::ZERO,
                limit: None,
                permute: None,
            },
            Arc::new(CacheResumeSink),
            Arc::new(CacheResumeResolver),
        )
        .expect("the cut after the waiter leaves is a valid prefix"),
    );
    let eval = start(
        program,
        "main",
        Arc::clone(&tape) as Arc<dyn Host>,
        &inner.session(),
    )
    .with_tape(Arc::clone(&tape) as Arc<dyn Tape>);
    let finished = support::with_timeout(move || ratio_eval::block_on(eval));
    assert!(
        tape.live(),
        "the waiter cancellation prevented the resume switch: {}\n{prefix}",
        shown(program, &finished)
    );
}

// ---- review round 1 ----

/// Runs `f` on a thread of its own: `None` when it takes longer than `secs` (a hang).
fn within<T: Send + 'static>(secs: u64, f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(f());
    });
    rx.recv_timeout(Duration::from_secs(secs)).ok()
}

/// Renumbers the turn sequence of an edited tape from 1.
fn renumber(text: &str) -> String {
    let mut n = 0u64;
    text.lines()
        .map(|l| {
            if let Some(i) = l.find("\"seq\":") {
                n += 1;
                let rest = &l[i + 6..];
                let end = rest.find(|c: char| !c.is_ascii_digit()).unwrap();
                format!("{}\"seq\":{}{}", &l[..i], n, &rest[end..])
            } else {
                l.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
        + "\n"
}

fn slow_reads(h: &ScriptedHost) {
    h.tool(
        "read_file",
        ToolClass::abort(false),
        Behaviour::After(Duration::from_millis(200), Value::text("ok")),
    );
    local_model(h);
}

const FOLD_CANCEL: &str = r#"
fn go(order: FoldOrder) -> Folded<Int> {
  par_fold([3, 1, 2, 0], |x: Int| { tools.read_file("f{x}"); x },
    init: 0,
    step: |acc: Int, i: Int, r: Result<Int>| Fold.Next { acc: acc + 1 },
    order: order)
}
fn by_completion() -> Folded<Int> { go(FoldOrder.completion) }
fn by_index() -> Folded<Int> { go(FoldOrder.index) }
fn boom() -> Int { time.sleep(30ms); raise fail("a", "b") }
fn sibling() -> (Folded<Int>, Int) { par { by_completion(); boom() } }
"#;

#[test]
fn a_cancelled_fold_settles_in_either_order() {
    let p = support::prepared(FOLD_CANCEL);
    for name in ["by_completion", "by_index"] {
        let p = Arc::clone(&p);
        let r = within(20, move || {
            let h = host(slow_reads, 0);
            h.load(&p);
            let session = h.session();
            let entry = p.find("main.ratio", name).expect("an entry");
            let tok = CancelToken::new();
            let t2 = tok.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(30));
                t2.cancel();
            });
            let eval = ratio_eval::evaluate_with(
                Arc::clone(&p),
                entry,
                Vec::new(),
                Limits::default(),
                tok,
                &session,
                Arc::clone(&h) as Arc<dyn Host>,
            )
            .expect("starts");
            kind(&p, &ratio_eval::block_on(eval))
        });
        assert_eq!(r.as_deref(), Some("Cancelled"), "{name}");
    }
    // A failing sibling cancels the fold: its error, live and in replay.
    let r = within(20, move || {
        let (f, text, _) = record(&p, "sibling", slow_reads, 0);
        let (r, _, _) = replay(&p, "sibling", slow_reads, &text, Some(3)).expect("loads");
        if kind(&p, &r) != "User" {
            eprintln!(
                "{}
{text}",
                shown(&p, &r)
            );
        }
        (kind(&p, &f), kind(&p, &r))
    });
    assert_eq!(r, Some(("User".to_owned(), "User".to_owned())));
}

const FOLD_CRAFT: &str = r#"
fn collect() -> Folded<[Int]> {
  let start: [Int] = []
  par_fold([3, 1, 2, 0], |x: Int| { tools.read_file("f{x}"); x * 10 },
    init: start,
    step: |acc: [Int], i: Int, r: Result<Int>| match r {
      Ok { value } => Fold.Next { acc: list.push(acc, value) },
      Err { error } => Fold.Next { acc: acc },
    },
    order: FoldOrder.completion)
}
fn seq() -> Int { cached("a", || 1) + cached("a", || 2) }
"#;

fn replays_to_replay(p: &Arc<Prepared>, name: &'static str, text: String) -> bool {
    let p = Arc::clone(p);
    within(20, move || {
        match replay(&p, name, reads, &renumber(&text), None) {
            Err(_) => true,
            Ok((f, _, _)) => kind(&p, &f) == "Replay",
        }
    })
    .expect("the replay hung")
}

#[test]
fn crafted_fold_and_cache_tapes_raise_replay_instead_of_hanging() {
    let p = support::prepared(FOLD_CRAFT);
    let (_, text, _) = record(&p, "collect", reads, 6);
    let folds: Vec<&str> = text
        .lines()
        .filter(|l| l.contains("\"ev\":\"fold\""))
        .collect();
    let last = folds.last().expect("deliveries").to_owned();
    let index = last
        .split("\"index\":")
        .nth(1)
        .unwrap()
        .trim_end_matches('}');
    assert!(
        !replays_to_replay(&p, "collect", text.clone()),
        "the faithful tape replays"
    );
    let out_of_range = text.replacen(
        last,
        &last.replace(&format!("\"index\":{index}"), "\"index\":9"),
        1,
    );
    assert!(
        replays_to_replay(&p, "collect", out_of_range),
        "an index past the branches"
    );
    let dropped = text.replacen(&format!("{last}\n"), "", 1);
    assert!(
        replays_to_replay(&p, "collect", dropped),
        "a delivery left out"
    );

    // A hit naming a producer the tape made up (with its own miss and end).
    let (_, text, _) = record(&p, "seq", reads, 0);
    let line = |ev: &str| {
        text.lines()
            .find(|l| l.contains(&format!("\"ev\":\"{ev}\"")))
            .unwrap()
            .to_owned()
    };
    let (miss, done, hit) = (line("cache_miss"), line("cache_done"), line("cache_hit"));
    let fake = "turn/zz#0";
    let crafted = text
        .replacen(
            &done,
            &format!(
                "{done}\n{}\n{}",
                miss.replace(&str_field(&miss, "at"), fake),
                done.replace(&str_field(&done, "at"), fake)
            ),
            1,
        )
        .replacen(
            &hit,
            &hit.replace(
                &format!("\"from\":\"{}\"", str_field(&hit, "from")),
                &format!("\"from\":\"{fake}\""),
            ),
            1,
        );
    assert!(replays_to_replay(&p, "seq", crafted), "a made-up producer");
}

#[test]
fn a_forged_promoted_waiter_raises_replay_instead_of_hanging() {
    let p = support::prepared(PROMOTE);
    let (_, text, _) = record(&p, "main", flaky, 0);
    let promote = text
        .lines()
        .find(|l| l.contains("\"ev\":\"cache_promote\""))
        .expect("a promotion")
        .to_owned();
    let real = str_field(&promote, "at");
    let fake = real.replace("/e", "/zz/e");
    // The promoted waiter's lookup renamed throughout the cache events: the waiters that follow
    // the promotion wait for a lookup this run never makes.
    let crafted: String = text
        .lines()
        .map(|l| {
            if l.contains("\"ev\":\"cache_") {
                l.replace(&format!("\"{real}\""), &format!("\"{fake}\""))
            } else {
                l.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    let p2 = Arc::clone(&p);
    let r = within(20, move || {
        match replay(&p2, "main", flaky, &renumber(&crafted), None) {
            Err(_) => true,
            Ok((f, _, _)) => kind(&p2, &f) == "Replay",
        }
    });
    assert_eq!(r, Some(true));
}

const CHURN: &str = r#"
fn churn(n: Int) -> Int {
  let xs = list.map(list.range(0, n), |i: Int| cached("k", || i, scope: CacheScope.session, ttl: 0ms))
  list.len(xs)
}
"#;

/// A session entry rewritten over and over (`ttl: 0ms`): one pending record per key, so the
/// turn's work is linear in its lookups and one record is written.
#[test]
fn a_rewritten_session_entry_queues_one_record_in_linear_time() {
    let p = support::prepared(CHURN);
    let mut took = Vec::new();
    for n in [20_000i64, 160_000] {
        let p = Arc::clone(&p);
        let (elapsed, journal) = within(300, move || {
            let store = Arc::new(SessionStore::new([2; 32]).unwrap());
            let h = host(reads, 0);
            h.load(&p);
            let session = h.session();
            let entry = p.find("main.ratio", "churn").expect("an entry");
            let t0 = std::time::Instant::now();
            let limits = Limits {
                steps: 100_000_000,
                ..Limits::default()
            };
            let eval = ratio_eval::evaluate_with(
                Arc::clone(&p),
                entry,
                vec![Value::int(n)],
                limits,
                CancelToken::new(),
                &session,
                Arc::clone(&h) as Arc<dyn Host>,
            )
            .expect("starts")
            .with_store(Arc::clone(&store));
            let f = ratio_eval::block_on(eval);
            assert_eq!(shown(&p, &f), n.to_string());
            (t0.elapsed(), store.take_journal())
        })
        .expect("finishes");
        assert_eq!(journal.len(), 1, "one record for the one key");
        took.push(elapsed);
    }
    // Eight times the lookups: well under the 64 times a quadratic queue would take.
    assert!(took[1] < took[0] * 24 + Duration::from_secs(2), "{took:?}");
}

/// The tape is version 10 (versions 8 and 9 still read): a version 7 tape (and so a reader of version 6 given this
/// one) is refused by its version, not as malformed.
#[test]
fn a_tape_of_another_version_is_refused_by_its_version() {
    let p = support::prepared(RAND);
    let (_, text, _) = record(&p, "main", reads, 0);
    assert!(text.starts_with("{\"tape\":10,"), "{}", &text[..40]);
    let old = text.replacen("{\"tape\":10,", "{\"tape\":7,", 1);
    let Err(e) = replay(&p, "main", reads, &old, None) else {
        panic!("a version 7 tape loaded");
    };
    assert!(e.contains("tape version"), "{e}");
}

const STORE_LABELS: &str = r#"
fn fill() -> Untrusted<Str> { once("k", || tools.read_file("a.env").text) }
harness plain() -> Untrusted<Str> { once("k", || "none") }
fn main() -> Untrusted<Str> { plain() }
"#;

/// A replayed session-store hit keeps the tape's labels and gains those of this session's own
/// entry: a crafted tape whose value is unlabelled cannot carry the secret into a frame
/// without `secrets`.
#[test]
fn a_replayed_store_hit_gains_the_labels_of_the_sessions_own_entry() {
    let p = support::prepared(STORE_LABELS);
    let store = Arc::new(SessionStore::new([4; 32]).unwrap());
    let h = host(secrets, 0);
    assert_eq!(shown(&p, &run_stored(&p, "fill", &h, &store)), r#""ok""#);
    let (f, text) = record_opts(
        &p,
        "main",
        secrets,
        RecordOptions::new([7; 32]).unwrap(),
        Some(&store),
    );
    assert_eq!(kind(&p, &f), "Denied");
    let entry = text
        .lines()
        .find(|l| l.contains("\"q\":\"cache\""))
        .expect("the hit's value on the tape")
        .to_owned();
    assert!(entry.contains("\\\"s\\\",1,"), "{entry}");
    let at = str_field(&entry, "e");
    let forged =
        format!("{{\"e\":\"{at}\",\"q\":\"cache\",\"v\":[\"s\",\"[[\\\"s\\\",0,\\\"ok\\\"]]\"]}}");
    let crafted = text.replacen(&entry, &forged, 1);
    let r = replay_with_store(&p, "main", secrets, &crafted, &store);
    match &r.outcome {
        Outcome::Raised(e) => {
            assert_eq!(e.kind(&p), "Denied", "{}", shown(&p, &r));
            assert_eq!(e.denied_by(&p).as_deref(), Some("sees"));
        }
        Outcome::Returned(_) => panic!("the unlabelled value reached the frame"),
    }
}

/// The event lines of the kinds stage 11b added, by their index in the tape's lines.
fn stage_11b_lines(text: &str) -> Vec<usize> {
    let kinds = [
        "\"ev\":\"cache_",
        "\"ev\":\"fold\"",
        "\"ev\":\"clock\"",
        "\"ev\":\"reading\"",
        "\"ev\":\"state\"",
    ];
    text.lines()
        .enumerate()
        .filter(|(_, l)| kinds.iter().any(|k| l.contains(k)))
        .map(|(i, _)| i)
        .collect()
}

/// The string and number fields of an event line (`"name":value`), past `seq` and `ev`.
fn fields(line: &str) -> Vec<(String, String)> {
    let body = line.trim_start_matches('{').trim_end_matches('}');
    let mut out = Vec::new();
    for part in body.split(",\"") {
        let part = part.trim_start_matches('"');
        if let Some((k, v)) = part.split_once("\":")
            && k != "seq"
            && k != "ev"
            && !v.starts_with('{')
        {
            out.push((k.to_owned(), v.to_owned()));
        }
    }
    out
}

/// A program, its entry and its host's setup.
type Case = (&'static str, &'static str, fn(&ScriptedHost));

/// Every cache, fold, clock, reading and state line of two tapes, mutated four ways with a
/// fixed seed (a field swapped for the same field of another line, the line dropped, the line
/// duplicated, its sequence number changed): each replay ends in `Replay` (or a refused load)
/// or the honest result, within the time limit.
#[test]
fn mutated_stage_11b_events_end_in_replay_or_the_honest_result() {
    let mut rng = 0x9e37_79b9_7f4a_7c15u64;
    let mut next = move |n: usize| {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        usize::try_from(rng % (n.max(1) as u64)).unwrap_or(0)
    };
    let cases: [Case; 2] = [
        (TWO_KEYS, "main", slow_writes),
        (FOLD, "by_completion", reads),
    ];
    let mut tried = 0;
    for (source, name, setup) in cases {
        let p = support::prepared(source);
        let (f, text, _) = record(&p, name, setup, 3);
        let honest = shown(&p, &f);
        let lines: Vec<&str> = text.lines().collect();
        let targets = stage_11b_lines(&text);
        assert!(!targets.is_empty(), "{name}");
        for &i in &targets {
            let line = lines[i];
            let mut variants: Vec<String> = Vec::new();
            // A field swapped for the same field of another line that has it.
            let fs = fields(line);
            if !fs.is_empty() {
                let (k, v) = &fs[next(fs.len())];
                let others: Vec<String> = targets
                    .iter()
                    .filter(|&&j| j != i)
                    .filter_map(|&j| {
                        fields(lines[j])
                            .into_iter()
                            .find(|(k2, v2)| k2 == k && v2 != v)
                            .map(|(_, v2)| v2)
                    })
                    .collect();
                if !others.is_empty() {
                    let w = &others[next(others.len())];
                    let mut m = lines.clone();
                    let swapped =
                        line.replacen(&format!("\"{k}\":{v}"), &format!("\"{k}\":{w}"), 1);
                    m[i] = &swapped;
                    variants.push(renumber(&m.join("\n")));
                }
            }
            // Dropped.
            let mut m = lines.clone();
            m.remove(i);
            variants.push(renumber(&m.join("\n")));
            // Duplicated.
            let mut m = lines.clone();
            m.insert(i, line);
            variants.push(renumber(&m.join("\n")));
            // Its sequence number changed (a gap or a repeat).
            let seq: u64 = line[7..]
                .chars()
                .take_while(char::is_ascii_digit)
                .collect::<String>()
                .parse()
                .unwrap();
            let bumped = line.replacen(
                &format!("{{\"seq\":{seq},"),
                &format!("{{\"seq\":{},", seq + 1 + next(3) as u64),
                1,
            );
            let mut m = lines.clone();
            m[i] = &bumped;
            variants.push(m.join("\n") + "\n");
            for v in variants {
                tried += 1;
                let got = match replay(&p, name, setup, &v, Some(next(100) as u64)) {
                    Err(_) => "Replay".to_owned(),
                    Ok((r, _, _)) if kind(&p, &r) == "Replay" => "Replay".to_owned(),
                    Ok((r, _, _)) => shown(&p, &r),
                };
                assert!(
                    got == "Replay" || got == honest,
                    "{name}, line {i}: {got}\n{v}"
                );
            }
        }
    }
    assert!(tried > 20, "{tried} mutations");
}

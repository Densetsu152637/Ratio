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
use ratio_eval::tape::{RecordOptions, ReplayOptions, Tape, TapeHost};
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
    ratio_eval::block_on(start(p, name, Arc::clone(h) as Arc<dyn Host>, &session))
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
    ratio_eval::block_on(eval)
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
    let f = ratio_eval::block_on(eval);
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
    Ok((ratio_eval::block_on(eval), tape, inner))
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

#[test]
#[ignore = "debug"]
fn show_cache_tape() {
    let p = support::prepared(CACHE);
    let (_, text, _) = record(&p, "main", reads, 7);
    for l in text.lines().filter(|l| l.contains("cache")) {
        println!("{l}");
    }
}

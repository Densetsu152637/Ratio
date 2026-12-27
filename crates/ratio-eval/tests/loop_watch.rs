//! The hidden-reasoning loop watch (`model.generate_watched`, chapter 05, "The loop watch"), with
//! a scripted host: what the host is asked, what the program receives, what is recorded and what
//! never is. No model is run.

#![allow(
    clippy::needless_raw_string_hashes,
    reason = "programs and replies written as raw strings"
)]

mod support;

use std::sync::Arc;

use ratio_eval::frame::{Card, Location, Scope};
use ratio_eval::host::{Host, LoopAction, ModelCard, ModelRequest, Resample};
use ratio_eval::scripted::ScriptedHost;
use ratio_eval::tape::{RecordOptions, ReplayOptions, Tape, TapeHost};
use ratio_eval::{CancelToken, Finished, Labels, Limits, Outcome, Prepared, Value};

const SOURCE: &str = r#"
fn named(policy: LoopPolicy) -> Str {
  match policy {
    force_answer => "force_answer",
    resample => "resample",
    nudge => "nudge",
  }
}

fn force() -> Watched<Str> {
  model.generate_watched::<Str>(prompt { instruct "task" }, force_answer)
}

fn again() -> Watched<Str> {
  model.generate_watched::<Str>(prompt { instruct "task" }, resample)
}

fn pushed() -> Watched<Str> {
  model.generate_watched::<Str>(prompt { instruct "task" }, nudge, nudge: "NUDGE-MARK")
}

fn repaired_force() -> Watched<Str> {
  model.generate_watched::<Str>(prompt { instruct "task" }, force_answer, opts: { repairs: 1 })
}

fn repaired_again() -> Watched<Str> {
  model.generate_watched::<Str>(prompt { instruct "task" }, resample, opts: { repairs: 1 })
}

fn twice() -> Int {
  var refused = 0
  for i in [1, 2] {
    try {
      let _ = model.generate_watched::<Str>(prompt { instruct "task" }, force_answer)
    } catch e {
      refused = refused + 1
    }
  }
  refused
}
"#;

/// A word that is only ever in the scripted reasoning.
const HIDDEN: &str = "qzhidden";

fn looping() -> String {
    format!("{HIDDEN} and again ").repeat(20)
}

fn host(p: &Prepared, reasoning_stream: bool) -> Arc<ScriptedHost> {
    let h = Arc::new(ScriptedHost::new("turn", Scope::session()));
    h.card(ModelCard {
        name: Arc::from("default"),
        location: Location::Local,
        card: Card {
            max_output: Some(2000),
            window: Some(8000),
            local: true,
            reasoning_stream,
            ..Card::default()
        },
    });
    h.load(p);
    h
}

fn run(
    p: &Arc<Prepared>,
    entry: &str,
    h: &Arc<ScriptedHost>,
    with: Arc<dyn Host>,
    tape: Option<Arc<dyn Tape>>,
) -> Finished {
    let session = h.session();
    let item = p.find("main.ratio", entry).expect("an entry");
    let mut eval = ratio_eval::evaluate_with(
        Arc::clone(p),
        item,
        Vec::<Value>::new(),
        Limits::default(),
        CancelToken::new(),
        &session,
        with,
    )
    .expect("starts");
    if let Some(tape) = tape {
        eval = eval.with_tape(tape);
    }
    support::with_timeout(move || ratio_eval::block_on(eval))
}

fn shown(p: &Prepared, f: &Finished) -> String {
    match &f.outcome {
        Outcome::Returned(v) => ratio_eval::to_json_text(p, v),
        Outcome::Raised(e) => panic!("{} {:?}", e.kind(p), e.message()),
    }
}

/// Runs `entry` over one scripted reply and one stream of looping reasoning.
fn looped(entry: &str) -> (String, Vec<ModelRequest>) {
    let p = support::prepared(SOURCE);
    let h = host(&p, true);
    h.reasoning(&[&looping()]);
    h.reply(r#""fine""#, Labels::NONE);
    let f = run(&p, entry, &h, Arc::clone(&h) as Arc<dyn Host>, None);
    (shown(&p, &f), h.model_calls())
}

fn assert_answered_with_signal(out: &str) {
    assert!(out.contains("fine"), "{out}");
    assert!(out.contains("\"repeats\""), "{out}");
    assert!(!out.contains(HIDDEN), "{out}");
}

#[test]
fn force_answer_is_one_call_whose_answer_comes_with_the_signal() {
    let (out, calls) = looped("force");
    assert_answered_with_signal(&out);
    assert_eq!(calls.len(), 1);
    let watch = calls[0].loop_watch.expect("watched");
    assert_eq!(watch.action, LoopAction::ForceAnswer);
    assert_eq!(watch.resample, None);
}

#[test]
fn resample_asks_the_same_request_with_the_next_seed_and_a_higher_temperature() {
    let (out, calls) = looped("again");
    assert_answered_with_signal(&out);
    assert_eq!(calls.len(), 2);
    let first = calls[0].loop_watch.expect("watched");
    assert_eq!(first.action, LoopAction::Stop);
    assert_eq!(first.resample, None);
    let second = calls[1].loop_watch.expect("watched");
    assert_eq!(second.action, LoopAction::ForceAnswer);
    assert_eq!(
        second.resample,
        Some(Resample {
            seed_offset: 1,
            temperature_delta: 0.2
        })
    );
    assert_eq!(
        calls[0].rendered.all_text(),
        calls[1].rendered.all_text(),
        "the prompt is unchanged"
    );
}

#[test]
fn nudge_asks_again_with_the_programs_text_after_the_prompt() {
    let (out, calls) = looped("pushed");
    assert_answered_with_signal(&out);
    assert_eq!(calls.len(), 2);
    assert!(!calls[0].rendered.all_text().contains("NUDGE-MARK"));
    assert!(calls[1].rendered.all_text().contains("NUDGE-MARK"));
    let second = calls[1].loop_watch.expect("watched");
    assert_eq!(second.action, LoopAction::ForceAnswer);
    assert_eq!(second.resample, None);
}

#[test]
fn reasoning_that_does_not_loop_gives_no_signal_and_no_second_call() {
    let p = support::prepared(SOURCE);
    let h = host(&p, true);
    h.reasoning(&["one two three"]);
    h.reply(r#""fine""#, Labels::NONE);
    let f = run(&p, "pushed", &h, Arc::clone(&h) as Arc<dyn Host>, None);
    let out = shown(&p, &f);
    assert!(out.contains("fine") && !out.contains("repeats"), "{out}");
    assert_eq!(h.model_calls().len(), 1);
}

/// The forced answer's loop is found on a reply that needs a repair: the repair, which does not
/// loop, keeps it.
#[test]
fn a_loop_found_before_a_repair_is_kept() {
    let p = support::prepared(SOURCE);
    let h = host(&p, true);
    h.reasoning(&[&looping()]);
    h.reasoning(&["one two three"]);
    h.reply("3", Labels::NONE);
    h.reply(r#""fine""#, Labels::NONE);
    let f = run(
        &p,
        "repaired_force",
        &h,
        Arc::clone(&h) as Arc<dyn Host>,
        None,
    );
    let out = shown(&p, &f);
    assert!(out.contains("fine") && out.contains("repeats"), "{out}");
    assert_eq!(h.model_calls().len(), 2);
}

/// `repairs` is one allowance for both requests: the repair of the first is stopped for a loop,
/// and the retry's invalid reply is not repaired again.
#[test]
fn the_retry_shares_the_repairs_of_the_first_request() {
    let p = support::prepared(SOURCE);
    let h = host(&p, true);
    h.reasoning(&["one two three"]);
    h.reasoning(&[&looping()]);
    h.reasoning(&["one two three"]);
    h.reply("3", Labels::NONE);
    h.reply("3", Labels::NONE);
    h.reply(r#""fine""#, Labels::NONE);
    let f = run(
        &p,
        "repaired_again",
        &h,
        Arc::clone(&h) as Arc<dyn Host>,
        None,
    );
    let Outcome::Raised(e) = &f.outcome else {
        panic!("returned");
    };
    assert_eq!(e.kind(&p), "SchemaMismatch");
    assert_eq!(h.model_calls().len(), 3);
}

#[test]
fn the_result_with_its_signal_carries_the_calls_labels() {
    let p = support::prepared(SOURCE);
    let h = host(&p, true);
    h.reasoning(&[&looping()]);
    h.reply(r#""fine""#, Labels::source(2));
    let f = run(&p, "force", &h, Arc::clone(&h) as Arc<dyn Host>, None);
    let Outcome::Returned(v) = &f.outcome else {
        panic!("raised");
    };
    assert!(v.labels() != Labels::NONE);
}

#[test]
fn a_looping_run_tapes_the_signal_and_no_reasoning_and_replays_exactly() {
    let p = support::prepared(SOURCE);
    for entry in ["force", "again", "pushed"] {
        let h = host(&p, true);
        h.reasoning(&[&looping()]);
        h.reply(r#""fine""#, Labels::NONE);
        let tape = Arc::new(TapeHost::record(
            Arc::clone(&h) as Arc<dyn Host>,
            RecordOptions::new([7; 32]).expect("a key"),
        ));
        let live = run(
            &p,
            entry,
            &h,
            Arc::clone(&tape) as Arc<dyn Host>,
            Some(Arc::clone(&tape) as Arc<dyn Tape>),
        );
        let text = tape.tape();
        assert!(text.contains("repeats"), "{entry}: {text}");
        assert!(!text.contains(HIDDEN), "{entry}: {text}");
        let events = format!("{:?}", h.events());
        assert!(!events.contains(HIDDEN), "{entry}: {events}");

        let quiet = host(&p, true);
        let replay = Arc::new(
            TapeHost::replay(
                Arc::clone(&quiet) as Arc<dyn Host>,
                &text,
                ReplayOptions::default(),
            )
            .expect("loads the tape"),
        );
        let again = run(
            &p,
            entry,
            &quiet,
            Arc::clone(&replay) as Arc<dyn Host>,
            Some(Arc::clone(&replay) as Arc<dyn Tape>),
        );
        assert_eq!(shown(&p, &again), shown(&p, &live), "{entry}");
        assert_eq!(again.steps, live.steps, "{entry}");
        assert!(quiet.model_calls().is_empty(), "{entry}: replay asked");
    }
}

#[test]
fn a_backend_that_does_not_stream_reasoning_is_unsupported_and_logged_once_per_site() {
    let p = support::prepared(SOURCE);
    let h = host(&p, false);
    let f = run(&p, "twice", &h, Arc::clone(&h) as Arc<dyn Host>, None);
    assert_eq!(shown(&p, &f), "2");
    assert!(h.model_calls().is_empty(), "nothing is sent");
    let warnings = h
        .events()
        .into_iter()
        .filter(|e| &*e.builtin == "log.warn")
        .count();
    assert_eq!(warnings, 1);
}

/// The policies are these three; there is none that spends or sets a budget. [`SOURCE`] checks
/// cleanly, so its `match` over `LoopPolicy` without a `_` arm covers every variant.
#[test]
fn there_is_no_budget_policy() {
    assert!(SOURCE.contains("match policy {"));
    let _ = support::prepared(SOURCE);
}

//! R-HL/S9 through Ratio source, the production machine and scheduler, and a scripted host.

mod support;

#[path = "support/refinement.rs"]
mod refinement;

use std::sync::Arc;

use ratio_eval::commitments::KeySet;
use ratio_eval::commitments::store::Record;
use ratio_eval::host::{EffectKey, ModelRequest};
use ratio_eval::scripted::request_text;
use ratio_eval::tape::{ReplayOptions, Tape};
use ratio_eval::{Finished, Labels, Outcome, Prepared, Value};

use refinement::{CITATION, RefinementHost, Seen, digest_option, record, replay, scope};

const PROGRAM: &str = r#"
enum Mode { Fast, Careful }
type Decisions = { count: Int, mode: Mode }
type WithNote = { count: Int, mode: Mode, note: Str }

fn all_locked() -> { count: Locked<Int>, mode: Locked<Mode> } {
  model.generate_as::<Decisions>(
    prompt { instruct "Choose a deployment plan." },
    opts: { decoding: prompted, thinking: { effort: high, budget_tokens: 512 } },
    refine: {
      mode: RefineTarget.Decision { target: KeyTarget.Key { name: "mode" } },
      count: RefineTarget.Decision { target: KeyTarget.Key { name: "count" } }
    }
  )
}

fn mixed() -> { count: Locked<Int>, mode: Locked<Mode>, note: Untrusted<Str> } {
  model.generate_as::<WithNote>(
    prompt { instruct "Choose a deployment plan and write a note." },
    opts: { decoding: prompted, thinking: { effort: high, budget_tokens: 512 } },
    refine: {
      mode: RefineTarget.Decision { target: KeyTarget.Key { name: "mode" } },
      count: RefineTarget.Decision { target: KeyTarget.Key { name: "count" } }
    }
  )
}
"#;

const KEEP: &str = r#"{"count":4,"mode":"fast"}"#;
const FREE: &str = r#"{"note":"Use the tested setting."}"#;
const REPLACE: &str = r#"{"count":4,"mode":{"supersede_value":"careful","basis":["tool:report"]}}"#;

const KEPT_RESULT: &str =
    r#"{"count":{"kind":"kept","value":4},"mode":{"kind":"kept","value":"fast"}}"#;
const REPLACED_RESULT: &str = r#"{
    "count":{"kind":"kept","value":4},
    "mode":{"kind":"superseded","value":"careful","basis":["tool:report"]},
    "note":"Use the tested setting."
}"#;

const LOCKED_SCHEMA: &str = r#"{
  "type":"object", "additionalProperties":false, "required":["count","mode"],
  "properties":{
    "count":{"anyOf":[{"const":4},{
      "type":"object","additionalProperties":false,"required":["supersede_value","basis"],
      "properties":{
        "supersede_value":{"type":"integer"},
        "basis":{"type":"array","minItems":1,"items":{"enum":["tool:report"]}}
      }
    }]},
    "mode":{"anyOf":[{"const":"fast"},{
      "type":"object","additionalProperties":false,"required":["supersede_value","basis"],
      "properties":{
        "supersede_value":{"type":"string","enum":["fast","careful"]},
        "basis":{"type":"array","minItems":1,"items":{"enum":["tool:report"]}}
      }
    }]}
  }
}"#;

#[test]
fn all_locked_generates_once_and_kept_values_do_not_write() {
    let program = support::prepared(PROGRAM);
    let host = RefinementHost::new(&program, scope(), CITATION);
    let initial = host.store().journal().len();
    host.scripted.reply(KEEP, Labels::NONE);

    let (finished, tape) = record(&program, "all_locked", &host);

    assert_returned(&program, &finished, KEPT_RESULT);
    assert_eq!(host.store().journal().len(), initial);
    let trace = host.seen();
    let [
        Seen::Begin(begin),
        Seen::VerifyBegin(verified),
        Seen::Locked(locked),
    ] = trace.as_slice()
    else {
        panic!("expected begin, verification and one locked model call: {trace:?}");
    };
    assert_eq!(begin, verified);
    let requests = host.scripted.model_calls();
    let [request] = requests.as_slice() else {
        panic!("all-locked generation made {} calls", requests.len());
    };
    assert_locked(request, CITATION);
    assert_locked_record(&tape, locked);
}

#[test]
fn mixed_generates_free_first_and_replays_one_authenticated_write() {
    let program = support::prepared(PROGRAM);
    let host = RefinementHost::new(&program, scope(), CITATION);
    let initial = host.store().journal().len();
    host.scripted
        .reply(FREE, Labels::NONE)
        .reply(REPLACE, Labels::NONE);

    let (live, tape) = record(&program, "mixed", &host);
    assert_returned(&program, &live, REPLACED_RESULT);
    assert_replacement(&host, initial);
    let trace = host.seen();
    let [
        Seen::Free(_),
        Seen::Begin(begin),
        Seen::VerifyBegin(verified_begin),
        Seen::Locked(locked),
        Seen::Commit(commit),
        Seen::VerifyCommit(verified_commit),
    ] = trace.as_slice()
    else {
        panic!("unexpected live order: {trace:?}");
    };
    assert_eq!(begin, verified_begin);
    assert_eq!(commit, verified_commit);
    assert_mixed_requests(&host);
    assert_locked_record(&tape, locked);

    let (replayed, tape_host) = replay(&program, "mixed", &host, &tape, ReplayOptions::default());
    assert_returned(&program, &replayed, REPLACED_RESULT);
    assert_eq!(tape_host.divergence(), None);
    assert_replacement(&host, initial);
    assert_eq!(host.scripted.model_calls().len(), 2);

    let after = host.seen();
    let verification = &after[trace.len()..];
    assert!(verification.contains(&Seen::VerifyBegin(begin.clone())));
    assert!(verification.contains(&Seen::VerifyCommit(commit.clone())));
    assert!(verification.iter().all(|event| {
        event == &Seen::VerifyBegin(begin.clone()) || event == &Seen::VerifyCommit(commit.clone())
    }));
}

#[test]
fn changing_tool_evidence_revision_changes_the_recorded_locked_request() {
    let program = support::prepared(PROGRAM);
    let observe = |revision| {
        let host = RefinementHost::with_tool_revision(&program, scope(), CITATION, revision);
        host.scripted.reply(KEEP, Labels::NONE);
        let (finished, tape) = record(&program, "all_locked", &host);
        assert_returned(&program, &finished, KEPT_RESULT);
        let trace = host.seen();
        let [.., Seen::Locked(locked)] = trace.as_slice() else {
            panic!("expected a locked call: {trace:?}");
        };
        let [request]: [ModelRequest; 1] = host
            .scripted
            .model_calls()
            .try_into()
            .expect("one locked request");
        assert_locked(&request, CITATION);
        let q = request_digest(&tape, locked).to_owned();
        (locked.clone(), request, q)
    };
    let (first_key, first, first_q) = observe(1);
    let (next_key, next, next_q) = observe(2);

    assert_eq!(first_key, next_key);
    assert_eq!(first.schema, next.schema);
    assert_eq!(first.rendered, next.rendered);
    assert_ne!(digest_option(&first), digest_option(&next));
    assert_ne!(first_q, next_q);
}

#[test]
fn wrong_turn_cannot_reuse_a_success_receipt_even_with_the_same_path() {
    let program = support::prepared(PROGRAM);
    let host = RefinementHost::new(&program, scope(), CITATION);
    let initial = host.store().journal().len();
    host.scripted.reply(KEEP, Labels::NONE);
    let (live, tape) = record(&program, "all_locked", &host);
    assert_returned(&program, &live, KEPT_RESULT);

    let unrelated = host.another_turn(&program);
    let (replayed, tape_host) = replay(
        &program,
        "all_locked",
        &unrelated,
        &tape,
        ReplayOptions::default(),
    );
    assert_raised(&program, &replayed, "Replay");
    assert!(
        tape_host
            .divergence()
            .is_some_and(|why| why.contains("unverified begin receipt"))
    );
    let original = host.seen();
    let unrelated_trace = unrelated.seen();
    let ([Seen::Begin(begin), ..], [Seen::VerifyBegin(verified)]) =
        (original.as_slice(), unrelated_trace.as_slice())
    else {
        panic!("expected replay to attempt verification only: {unrelated_trace:?}");
    };
    assert_eq!(begin, verified);
    let [] = unrelated.scripted.model_calls().as_slice() else {
        panic!("the unrelated frame unexpectedly made a model call");
    };
    assert_eq!(unrelated.store().journal().len(), initial);
}

#[test]
fn invalid_locked_answers_cannot_reach_commit() {
    let program = support::prepared(PROGRAM);
    for reply in [
        "{}",
        r#"{"count":4,"mode":{"supersede_value":"careful","basis":["tool:invented"]}}"#,
    ] {
        let host = RefinementHost::new(&program, scope(), CITATION);
        let initial = host.store().journal().len();
        host.scripted.reply(reply, Labels::NONE);
        let (finished, _) = record(&program, "all_locked", &host);

        assert_raised(&program, &finished, "SchemaMismatch");
        assert!(matches!(
            host.seen().as_slice(),
            [Seen::Begin(_), Seen::VerifyBegin(_), Seen::Locked(_)]
        ));
        assert_eq!(host.store().journal().len(), initial);
    }
}

#[test]
fn refinement_requires_authority_over_every_selected_key() {
    let program = support::prepared(PROGRAM);
    let mut restricted = scope();
    restricted.commitments.writes = KeySet::of([Arc::from("key:count")]);
    let host = RefinementHost::new(&program, restricted, CITATION);
    let initial = host.store().journal().len();
    let (finished, _) = record(&program, "all_locked", &host);

    let error = assert_raised(&program, &finished, "Denied");
    assert_eq!(error.denied_by(&program).as_deref(), Some("attenuation"));
    assert_eq!(host.seen(), [] as [Seen; 0]);
    assert_eq!(host.store().journal().len(), initial);
}

fn assert_mixed_requests(host: &RefinementHost) {
    let requests = host.scripted.model_calls();
    let [free, locked] = requests.as_slice() else {
        panic!("mixed generation made {} calls", requests.len());
    };
    assert!(!free.require_schema);
    assert!(free.schema.is_none());
    assert_eq!(free.thinking_cap, Some(512));
    assert_eq!(digest_option(free), None);
    assert!(
        free.options
            .iter()
            .all(|(name, _)| name.as_ref() != "refine")
    );
    let free_text = request_text(&free.rendered);
    assert!(
        free_text.contains(r#""note":{"type":"string"}"#),
        "{free_text}"
    );
    assert!(!free_text.contains(r#""count":"#), "{free_text}");
    assert!(!free_text.contains(r#""mode":"#), "{free_text}");
    assert!(!free_text.contains(CITATION), "{free_text}");
    assert_locked(locked, CITATION);
}

fn assert_locked(request: &ModelRequest, citation: &str) {
    assert_eq!(request.thinking_cap, Some(0));
    assert!(request.require_schema);
    assert!(
        request
            .options
            .iter()
            .all(|(name, _)| name.as_ref() != "refine")
    );
    let digest = digest_option(request).expect("snapshot digest on the locked request");
    assert_eq!(digest.len(), 64);
    let schema = request.schema.as_deref().expect("locked schema");
    assert_eq!(
        support::normal(schema),
        support::normal(&LOCKED_SCHEMA.replace(CITATION, citation))
    );
}

fn assert_replacement(host: &RefinementHost, initial: usize) {
    let store = host.store();
    let [
        Record::Status { id, status, author },
        Record::Entry(replacement),
    ] = &store.journal()[initial..]
    else {
        panic!("one checked replacement appends exactly a status and a proposal");
    };
    assert_eq!(status.as_ref(), "superseded");
    assert_eq!(author.as_ref(), "planner");
    assert_eq!(replacement.supersedes.as_deref(), Some(id.as_ref()));
    assert_eq!(replacement.key.as_ref(), "key:mode");
    assert_eq!(replacement.statement.as_text(), Some("careful"));
    assert_eq!(replacement.taint.as_ref(), "untrusted");
    assert_eq!(replacement.basis.len(), 1);
    assert_eq!(replacement.basis[0].as_text(), Some(CITATION));

    let rows = store.read(&KeySet::All).elements().expect("journal rows");
    assert_eq!(rows.len(), 3);
    assert_row(&rows[0], "key:count", "accepted", 2);
    assert_row(&rows[1], "key:mode", "superseded", 3);
    assert_row(&rows[2], "key:mode", "proposed", 3);
}

fn assert_row(row: &Value, key: &str, status: &str, epoch: i64) {
    assert_eq!(
        row.field("key").as_ref().and_then(Value::as_text),
        Some(key)
    );
    assert_eq!(
        row.field("status").as_ref().and_then(Value::as_text),
        Some(status)
    );
    assert_eq!(
        row.field("epoch").and_then(|value| value.as_int()),
        Some(epoch)
    );
}

fn assert_locked_record(tape: &str, key: &EffectKey) {
    let line = effect_line(tape, key);
    assert!(line.contains(r#""~finish":["s","stop"]"#), "{line}");
    assert!(line.contains(r#""~tool_calls":["i",0]"#), "{line}");
}

fn request_digest<'a>(tape: &'a str, key: &EffectKey) -> &'a str {
    effect_line(tape, key)
        .split_once(r#""q":""#)
        .and_then(|(_, tail)| tail.split_once('"'))
        .map(|(digest, _)| digest)
        .expect("a request digest")
}

fn effect_line<'a>(tape: &'a str, key: &EffectKey) -> &'a str {
    let wanted = format!(r#"{{"e":"{key}","#);
    tape.lines()
        .find(|line| line.starts_with(&wanted))
        .unwrap_or_else(|| panic!("no answer on tape for {key}: {tape}"))
}

fn assert_returned(program: &Prepared, finished: &Finished, expected: &str) {
    let Outcome::Returned(value) = &finished.outcome else {
        panic!("expected a return, got {:?}", finished.outcome);
    };
    assert_eq!(
        support::normal(&ratio_eval::to_json_text(program, value)),
        support::normal(expected)
    );
}

fn assert_raised<'a>(
    program: &Prepared,
    finished: &'a Finished,
    kind: &str,
) -> &'a ratio_eval::RtError {
    let Outcome::Raised(error) = &finished.outcome else {
        panic!("expected {kind}, got {:?}", finished.outcome);
    };
    assert_eq!(error.kind(program), kind, "{:?}", error.message());
    error
}

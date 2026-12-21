//! Live two-batch embedding admission under a shared token cap.

#[path = "embed_admission/host.rs"]
mod host;
mod support;

use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll, Waker};

use host::AdmissionHost;
use ratio_eval::frame::{Amounts, Session};
use ratio_eval::host::{Host, NoHost};
use ratio_eval::tape::{Event, RecordOptions, ReplayOptions, Tape, TapeError, TapeHost, TapeSink};
use ratio_eval::{CancelToken, Evaluation, Limits, Outcome, Prepared};

const PROGRAM: &str = r#"
fn embed() -> Int {
    let texts = list.map(list.range(0, 17), |i: Int| "input{i}")
    list.len(model.embed(texts))
}

fn shared() -> (Untrusted<Str>, Int) {
    with { budget: { tokens: 100 } } {
        par { model.generate(prompt { task "Answer." }); embed() }
    }
}

fn self_only() -> Int {
    with { budget: { tokens: 50 } } { embed() }
}
"#;

#[derive(Default)]
struct SingleWait(AtomicUsize);

impl TapeSink for SingleWait {
    fn append(&self, line: &str) -> Result<(), TapeError> {
        if line.contains(r#""ev":"wait""#) {
            // Bound the old immediate recursive retry inside a single evaluation poll.
            assert_eq!(
                self.0.fetch_add(1, Ordering::Relaxed),
                0,
                "the embedding retried before the competing hold was released"
            );
        }
        Ok(())
    }
}

fn start(
    program: &Arc<Prepared>,
    name: &str,
    host: Arc<AdmissionHost>,
    session: &Session,
) -> (Evaluation, Arc<TapeHost>, CancelToken) {
    let cancel = CancelToken::new();
    let tape = Arc::new(TapeHost::record_to(
        host,
        RecordOptions::new([7; 32]).expect("valid tape key"),
        Arc::new(SingleWait::default()),
    ));
    let evaluation = ratio_eval::evaluate_with(
        Arc::clone(program),
        program.find("main.ratio", name).expect("entry"),
        Vec::new(),
        Limits::default(),
        cancel.clone(),
        session,
        Arc::clone(&tape) as Arc<dyn Host>,
    )
    .expect("starts")
    .with_tape(Arc::clone(&tape) as Arc<dyn Tape>);
    (evaluation, tape, cancel)
}

/// Checks the public tape load and its Complete-mode structural and decision verdict.
fn assert_complete(recording: &str) {
    let replay = TapeHost::replay(Arc::new(NoHost), recording, ReplayOptions::default())
        .expect("tape loads");
    assert_eq!(replay.divergence(), None, "{recording}");
}

fn assert_completion(recording: &str, key: &str, actual: Amounts) {
    let complete = Event::Complete {
        key: key.to_owned(),
        actual: actual.into(),
    }
    .to_string();
    let body = complete.strip_prefix('{').expect("completion event body");
    assert!(
        recording.lines().any(|line| line.ends_with(body)),
        "missing completion {complete}"
    );
}

fn admission_events(recording: &str) -> Vec<(&str, &str)> {
    recording
        .lines()
        .filter_map(|line| {
            let (_, event) = line.split_once(r#""ev":""#)?;
            let (event, fields) = event.split_once('"')?;
            if !matches!(event, "admit" | "complete" | "wait" | "refuse") {
                return None;
            }
            let (_, key) = fields.split_once(r#""key":""#).expect("event key");
            let (key, _) = key.split_once('"').expect("end of event key");
            Some((event, key))
        })
        .collect()
}

#[test]
fn a_two_batch_embed_retries_only_after_the_competing_flight_completes() {
    let program = support::prepared(PROGRAM);
    let host = Arc::new(AdmissionHost::default());
    let (evaluation, tape, _) = start(&program, "shared", Arc::clone(&host), &Session::default());
    let mut evaluation = pin!(evaluation);
    let mut context = Context::from_waker(Waker::noop());

    assert!(evaluation.as_mut().poll(&mut context).is_pending());
    let pending = tape.tape();
    let pending_events = admission_events(&pending);
    let [
        ("admit", generation),
        ("admit", embed),
        ("complete", given_back),
        ("wait", waiting),
    ] = pending_events.as_slice()
    else {
        panic!("expected a first-batch give-back and one wait, got {pending_events:?}");
    };
    assert_eq!(embed, given_back);
    assert_eq!(embed, waiting);
    assert_eq!(host.flight_count(), 1);
    assert_eq!(host.embeddings(), Vec::<Vec<String>>::new());
    assert_eq!(
        host.release_wakes(),
        0,
        "rollback must leave the release waker registered"
    );

    host.allow_reply();
    let Poll::Ready(finished) = evaluation.as_mut().poll(&mut context) else {
        panic!("the competing flight finished without unblocking embedding admission");
    };
    let Outcome::Returned(value) = finished.outcome else {
        panic!("both calls should return");
    };
    assert_eq!(ratio_eval::to_json_text(&program, &value), r#"["ok",17]"#);
    assert_eq!(host.flight_count(), 1);
    let inputs: Vec<_> = (0..17).map(|index| format!("input{index}")).collect();
    assert_eq!(host.embeddings(), vec![inputs]);
    assert_eq!(
        host.release_wakes(),
        1,
        "the foreign completion wakes the release waker"
    );

    let recording = tape.tape();
    let batch_two = format!("{embed}~1");
    let mut expected = pending_events.clone();
    expected.extend([
        ("complete", *generation),
        ("admit", *embed),
        ("admit", batch_two.as_str()),
        ("complete", *embed),
        ("complete", batch_two.as_str()),
    ]);
    assert_eq!(admission_events(&recording), expected);
    assert_completion(&pending, embed, Amounts::default());
    let batch_charge = Amounts {
        tokens: 30,
        model_calls: 1,
        ..Amounts::default()
    };
    assert_completion(&recording, embed, batch_charge);
    assert_completion(&recording, &batch_two, batch_charge);
    assert_complete(&recording);
}

#[test]
fn a_two_batch_embed_refuses_when_only_its_own_first_batch_holds_tokens() {
    assert_self_only_refusal(&Session::default());
}

#[test]
fn a_two_batch_embed_refuses_under_a_session_root_with_a_tilde() {
    let session = Session {
        root: Arc::from("turn~run"),
        ..Session::default()
    };
    assert_self_only_refusal(&session);
}

fn assert_self_only_refusal(session: &Session) {
    let program = support::prepared(PROGRAM);
    let host = Arc::new(AdmissionHost::default());
    let (evaluation, tape, _) = start(&program, "self_only", Arc::clone(&host), session);
    let Poll::Ready(finished) = pin!(evaluation).poll(&mut Context::from_waker(Waker::noop()))
    else {
        panic!("an embedding with no competing flight must refuse without waiting");
    };
    let Outcome::Raised(error) = finished.outcome else {
        panic!("two 31-token batches should not fit a 50-token cap");
    };
    assert_eq!(error.kind(&program), "Budget");
    assert_eq!(error.budget(&program).as_deref(), Some("tokens"));
    assert_eq!(host.flight_count(), 0);
    assert_eq!(host.embeddings(), Vec::<Vec<String>>::new());

    let recording = tape.tape();
    let events = admission_events(&recording);
    let [("admit", first), ("refuse", second), ("complete", released)] = events.as_slice() else {
        panic!("expected partial admission, refusal and give-back, got {events:?}");
    };
    assert!(first.starts_with(session.root.as_ref()));
    assert_eq!(first, released);
    assert_eq!(*second, format!("{first}~1"));
    assert_completion(&recording, first, Amounts::default());
    assert_complete(&recording);
}

#[test]
fn cancelling_a_waiting_embed_releases_the_competing_flight_and_closes_the_tape() {
    let program = support::prepared(PROGRAM);
    let host = Arc::new(AdmissionHost::default());
    let (evaluation, tape, cancel) =
        start(&program, "shared", Arc::clone(&host), &Session::default());
    let mut evaluation = pin!(evaluation);
    let mut context = Context::from_waker(Waker::noop());

    assert!(evaluation.as_mut().poll(&mut context).is_pending());
    let pending = tape.tape();
    let mut expected = admission_events(&pending);
    let [
        ("admit", generation),
        ("admit", embed),
        ("complete", rollback),
        ("wait", waiting),
    ] = expected.as_slice()
    else {
        panic!("expected a partial give-back and parked embedding, got {expected:?}");
    };
    assert_eq!(embed, rollback);
    assert_eq!(embed, waiting);
    assert_completion(&pending, embed, Amounts::default());
    assert_eq!(host.release_wakes(), 0);
    let generation = *generation;

    cancel.cancel();
    let Poll::Ready(finished) = evaluation.as_mut().poll(&mut context) else {
        panic!("the host acknowledged cancellation, so the turn should finish");
    };
    let Outcome::Raised(error) = finished.outcome else {
        panic!("turn cancellation should raise");
    };
    assert_eq!(error.kind(&program), "Cancelled");
    assert_eq!(host.flight_count(), 1);
    assert_eq!(host.embeddings(), Vec::<Vec<String>>::new());
    assert_eq!(host.release_wakes(), 1);

    let recording = tape.tape();
    expected.push(("complete", generation));
    assert_eq!(admission_events(&recording), expected);
    assert_completion(&recording, generation, Amounts::default());
    let abort = Event::Ended {
        key: generation.to_owned(),
        outcome: "aborted".to_owned(),
        digest: None,
    }
    .to_string();
    let body = abort.strip_prefix('{').expect("aborted event body");
    assert!(recording.lines().any(|line| line.ends_with(body)));
    assert_complete(&recording);
}

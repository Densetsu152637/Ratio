//! The `commitments` built-ins (R-HL/S8; chapter 06, `commitments`): keys derived by the
//! interpreter from declared targets, reads gated by `sees: { commitments }`, writes by the
//! `commitments` capability attenuated like tools, one owner per decision key (C2), compare and
//! set on the key's epoch (C3), an append-only journal, every operation on the tape, and every
//! entry a frame writes labelled untrusted.

#![allow(
    clippy::needless_raw_string_hashes,
    reason = "programs written as raw strings"
)]

mod support;

use std::sync::Arc;

use ratio_eval::commitments::store::Record;
use ratio_eval::frame::Scope;
use ratio_eval::host::Host;
use ratio_eval::scripted::ScriptedHost;
use ratio_eval::tape::{RecordOptions, ReplayOptions, Tape, TapeHost};
use ratio_eval::{CancelToken, Finished, Limits, Outcome, Prepared, StartError};

const SRC: &str = r#"
fn propose_and_read() -> [Commitment] {
  commitments.propose(KeyTarget.Key { name: "auth.tokenFormat" }, decision, "JWT, RS256")
  commitments.propose(KeyTarget.Path { path: "src\\Auth.rs" }, finding, "uses RS256", basis: ["chunk:1"])
  commitments.read([KeyTarget.Key { name: "auth.token_format" }, KeyTarget.Path { path: "./src/auth.rs" }])
}

harness blind() -> [Commitment] { commitments.read() }
fn fresh_sees_none() -> [Commitment] { blind() }

harness auth_reader() -> [Commitment]
  with { sees: { commitments: CommitmentView.Keys { keys: [KeyTarget.Key { name: "auth.token_format" }] } } } {
  commitments.read()
}
harness db_reader() -> [Commitment]
  with { sees: { commitments: CommitmentView.Keys { keys: [KeyTarget.Key { name: "auth.token_format" }] } } } {
  commitments.read([KeyTarget.Key { name: "db.engine" }])
}
fn narrow_reads() -> [Commitment] {
  commitments.propose(KeyTarget.Key { name: "auth.token_format" }, decision, "JWT")
  commitments.propose(KeyTarget.Key { name: "db.engine" }, decision, "postgres")
  auth_reader()
}
fn read_outside_sees() -> [Commitment] { db_reader() }

harness auth_writer() -> Commitment
  with { commitments: CommitmentView.Keys { keys: [KeyTarget.Key { name: "auth.token_format" }] } } {
  commitments.propose(KeyTarget.Key { name: "db.engine" }, decision, "sqlite")
}
fn write_outside() -> Commitment { auth_writer() }

harness widen() -> Commitment with { commitments: all } {
  commitments.propose(KeyTarget.Key { name: "db.engine" }, decision, "sqlite")
}
harness narrow_then_widen() -> Commitment
  with { commitments: CommitmentView.Keys { keys: [KeyTarget.Key { name: "auth.token_format" }] } } {
  widen()
}
fn widen_refused() -> Commitment { narrow_then_widen() }

harness worker(statement: Str) -> Commitment {
  commitments.propose(KeyTarget.Key { name: "auth.token_format" }, decision, statement)
}
harness noter(statement: Str) -> Commitment {
  commitments.propose(KeyTarget.Key { name: "auth.token_format" }, finding, statement)
}
harness accept(id: Str, epoch: Int) -> Commitment { commitments.cas(id, epoch, accepted) }
fn second_writer() -> Commitment {
  worker("JWT")
  worker("opaque tokens")
}
fn second_writer_may_note() -> [Commitment] {
  let first = worker("JWT")
  noter("a finding beside it")
  commitments.read([KeyTarget.Key { name: "auth.token_format" }])
}
fn second_writer_may_not_accept() -> Commitment {
  let first = worker("JWT")
  accept(first.id, first.epoch)
}

fn cas_and_supersede() -> [Commitment] {
  let first = commitments.propose(KeyTarget.Key { name: "auth.token_format" }, decision, "JWT")
  let accepted = commitments.cas(first.id, first.epoch, accepted)
  commitments.supersede(accepted.id, "PASETO")
  commitments.read()
}
fn stale_epoch() -> Commitment {
  let first = commitments.propose(KeyTarget.Key { name: "auth.token_format" }, decision, "JWT")
  commitments.propose(KeyTarget.Key { name: "auth.token_format" }, finding, "a later note")
  commitments.cas(first.id, first.epoch, accepted)
}

harness reads_nothing_writes_nothing() -> Commitment
  with { commitments: CommitmentView.Keys { keys: [] } } {
  commitments.cas("c1", 1, accepted)
}
fn no_writable_key() -> Commitment { reads_nothing_writes_nothing() }

fn bad_target() -> [Commitment] { commitments.read([KeyTarget.Path { path: "../etc" }]) }

fn model_statement(p: Prompt) -> [Commitment] {
  let s = model.generate(p)
  commitments.propose(KeyTarget.Key { name: "auth.token_format" }, decision, s)
  commitments.read()
}
"#;

fn host() -> Arc<ScriptedHost> {
    Arc::new(ScriptedHost::new("turn", Scope::session()))
}

fn start(
    p: &Arc<Prepared>,
    name: &str,
    h: Arc<dyn Host>,
    inner: &ScriptedHost,
) -> Result<ratio_eval::Evaluation, StartError> {
    inner.load(p);
    let session = inner.session();
    let entry = p.find("main.ratio", name).expect("an entry");
    ratio_eval::evaluate_with(
        Arc::clone(p),
        entry,
        Vec::new(),
        Limits::default(),
        CancelToken::new(),
        &session,
        h,
    )
}

fn run(p: &Arc<Prepared>, name: &str, h: &Arc<ScriptedHost>) -> Finished {
    let eval = start(p, name, Arc::clone(h) as Arc<dyn Host>, h).expect("starts");
    support::with_timeout(move || ratio_eval::block_on(eval))
}

fn shown(p: &Prepared, f: &Finished) -> String {
    match &f.outcome {
        Outcome::Returned(v) => ratio_eval::to_json_text(p, v),
        Outcome::Raised(e) => format!("raise {} {}", e.kind(p), e.message().unwrap_or_default()),
    }
}

fn got(name: &str) -> (String, Arc<ScriptedHost>) {
    let p = support::prepared(SRC);
    let h = host();
    let out = shown(&p, &run(&p, name, &h));
    (out, h)
}

#[test]
fn keys_are_derived_by_the_interpreter_and_synonyms_meet() {
    let (out, h) = got("propose_and_read");
    assert!(
        out.contains(r#""key":"key:auth.token_format""#)
            && out.contains(r#""key":"path:src/auth.rs""#),
        "{out}"
    );
    // The host was handed the derived key, never a key of its own making.
    let ops = h.operations();
    let propose = ops
        .iter()
        .find(|o| &*o.builtin == "commitments.propose")
        .expect("a proposal");
    let key = propose
        .args
        .iter()
        .find(|(n, _)| &**n == "key")
        .map(|(_, v)| v);
    assert_eq!(key.and_then(|v| v.as_text()), Some("key:auth.token_format"));
}

#[test]
fn a_bad_target_is_refused_before_the_host() {
    let (out, h) = got("bad_target");
    assert!(out.starts_with("raise Invalid"), "{out}");
    assert!(h.operations().is_empty());
}

#[test]
fn reads_are_gated_by_sees() {
    let (out, h) = got("fresh_sees_none");
    assert!(out.starts_with("raise Denied"), "{out}");
    assert!(out.contains("`sees`"), "{out}");
    assert!(h.operations().is_empty(), "refused before the host");

    let (out, _) = got("narrow_reads");
    assert!(out.contains("key:auth.token_format"), "{out}");
    assert!(
        !out.contains("key:db.engine"),
        "only the keys it sees: {out}"
    );

    let (out, _) = got("read_outside_sees");
    assert!(
        out.starts_with("raise Denied") && out.contains("key:db.engine"),
        "{out}"
    );
}

#[test]
fn writes_are_attenuated_like_tools() {
    let (out, h) = got("write_outside");
    assert!(out.starts_with("raise Denied"), "{out}");
    assert!(out.contains("key:db.engine"), "{out}");
    assert!(h.commitment_store().journal().is_empty());

    let (out, _) = got("widen_refused");
    assert!(
        out.starts_with("raise Denied"),
        "a callee cannot widen: {out}"
    );

    let (out, h) = got("no_writable_key");
    assert!(out.starts_with("raise Denied"), "{out}");
    assert!(h.operations().is_empty());
}

#[test]
fn a_second_writer_cannot_take_an_owned_decision_key() {
    let (out, h) = got("second_writer");
    assert!(out.starts_with("raise Denied"), "{out}");
    assert!(out.contains("C2"), "{out}");
    let store = h.commitment_store();
    assert_eq!(
        store.journal().len(),
        1,
        "the refused write appended nothing"
    );
    assert!(store.owner("key:auth.token_format").is_some());

    let (out, _) = got("second_writer_may_note");
    assert!(
        out.contains(r#""kind":"decision""#) && out.contains(r#""kind":"finding""#),
        "{out}"
    );

    let (out, _) = got("second_writer_may_not_accept");
    assert!(out.starts_with("raise Denied"), "{out}");
}

#[test]
fn entries_are_append_only_with_compare_and_set() {
    let (out, h) = got("cas_and_supersede");
    assert!(out.contains(r#""status":"superseded""#), "{out}");
    assert!(out.contains(r#""supersedes":"c1""#), "{out}");
    assert!(out.contains("PASETO") && out.contains("JWT"), "{out}");
    // Proposal, status change, status change (superseded), replacement: nothing edited.
    let journal = h.commitment_store().journal().to_vec();
    assert_eq!(journal.len(), 4, "{journal:?}");
    assert!(matches!(&journal[0], Record::Entry(e) if e.statement.as_text() == Some("JWT")));

    let (out, _) = got("stale_epoch");
    assert!(
        out.starts_with("raise Invalid") && out.contains("C3"),
        "{out}"
    );
}

#[test]
fn an_entry_a_model_wrote_keeps_its_untrusted_label() {
    let p = support::prepared(SRC);
    let h = host();
    h.card(ratio_eval::host::ModelCard {
        name: Arc::from("default"),
        location: ratio_eval::frame::Location::Local,
        card: ratio_eval::frame::Card {
            max_output: Some(200),
            window: Some(8000),
            local: true,
            ..ratio_eval::frame::Card::default()
        },
    });
    h.script(ratio_eval::scripted::Scripted::text(
        "decided: JWT",
        ratio_eval::Labels::NONE,
    ));
    let out = shown(&p, &run_with_prompt(&p, "model_statement", &h));
    assert!(out.contains(r#""untrusted":true"#), "{out}");
    assert!(!out.contains(r#""untrusted":false"#), "{out}");
    let store = h.commitment_store();
    assert!(matches!(&store.journal()[0], Record::Entry(e) if &*e.taint == "untrusted"));
}

fn run_with_prompt(p: &Arc<Prepared>, name: &str, h: &Arc<ScriptedHost>) -> Finished {
    h.load(p);
    let session = h.session();
    let entry = p.find("main.ratio", name).expect("an entry");
    let prompt = ratio_eval::Value::text("which token format?");
    let eval = ratio_eval::evaluate_with(
        Arc::clone(p),
        entry,
        vec![prompt],
        Limits::default(),
        CancelToken::new(),
        &session,
        Arc::clone(h) as Arc<dyn Host>,
    )
    .expect("starts");
    support::with_timeout(move || ratio_eval::block_on(eval))
}

#[test]
fn a_host_that_declines_commitments_records_an_unsupported_result() {
    let p = support::prepared(SRC);
    let inner = host();
    let tape = Arc::new(TapeHost::record(
        Arc::new(ratio_eval::host::NoHost),
        RecordOptions::new([7; 32]).expect("a key"),
    ));
    let eval = start(
        &p,
        "propose_and_read",
        Arc::clone(&tape) as Arc<dyn Host>,
        &inner,
    )
    .expect("starts")
    .with_tape(Arc::clone(&tape) as Arc<dyn Tape>);
    let live = shown(
        &p,
        &support::with_timeout(move || ratio_eval::block_on(eval)),
    );
    assert!(live.starts_with("raise Unsupported"), "{live}");
    assert!(live.contains("commitments.propose"), "{live}");

    // A capable replay host must preserve the recorded refusal.
    let replay = Arc::new(
        TapeHost::replay(
            Arc::clone(&inner) as Arc<dyn Host>,
            &tape.tape(),
            ReplayOptions::default(),
        )
        .expect("loads"),
    );
    let eval = start(
        &p,
        "propose_and_read",
        Arc::clone(&replay) as Arc<dyn Host>,
        &inner,
    )
    .expect("starts")
    .with_tape(Arc::clone(&replay) as Arc<dyn Tape>);
    let again = shown(
        &p,
        &support::with_timeout(move || ratio_eval::block_on(eval)),
    );
    assert_eq!(again, live);
    assert!(replay.divergence().is_none());
    assert!(inner.commitment_store().journal().is_empty());
}

#[test]
fn commitment_scope_is_checked_when_the_host_declines_commitments() {
    let p = support::prepared(SRC);
    let inner = host();
    let eval = start(
        &p,
        "widen_refused",
        Arc::new(ratio_eval::host::NoHost),
        &inner,
    )
    .expect("starts");
    let out = shown(
        &p,
        &support::with_timeout(move || ratio_eval::block_on(eval)),
    );
    assert_eq!(
        out,
        "raise Denied the caller may not write the commitment key `*`"
    );
}

#[test]
fn every_operation_is_taped_and_replays() {
    let p = support::prepared(SRC);
    let inner = host();
    let tape = Arc::new(TapeHost::record(
        Arc::clone(&inner) as Arc<dyn Host>,
        RecordOptions::new([7; 32]).expect("a key"),
    ));
    let eval = start(
        &p,
        "cas_and_supersede",
        Arc::clone(&tape) as Arc<dyn Host>,
        &inner,
    )
    .expect("starts")
    .with_tape(Arc::clone(&tape) as Arc<dyn Tape>);
    let live = shown(
        &p,
        &support::with_timeout(move || ratio_eval::block_on(eval)),
    );
    let text = tape.tape();
    for op in [
        "commitments.propose",
        "commitments.cas",
        "commitments.supersede",
        "commitments.read",
    ] {
        assert!(text.contains(op), "{op} is on the tape: {text}");
    }
    // A replay over a host with an empty store gives the recording's result.
    let bare = host();
    let replay = Arc::new(
        TapeHost::replay(
            Arc::clone(&bare) as Arc<dyn Host>,
            &text,
            ReplayOptions::default(),
        )
        .expect("loads"),
    );
    let eval = start(
        &p,
        "cas_and_supersede",
        Arc::clone(&replay) as Arc<dyn Host>,
        &bare,
    )
    .expect("starts")
    .with_tape(Arc::clone(&replay) as Arc<dyn Tape>);
    let again = shown(
        &p,
        &support::with_timeout(move || ratio_eval::block_on(eval)),
    );
    assert_eq!(replay.divergence().map(|d| format!("{d:?}")), None);
    assert_eq!(again, live);
    assert!(
        bare.commitment_store().journal().is_empty(),
        "replay wrote nothing"
    );
    // A changed key diverges.
    let changed = SRC.replace(
        r#"fn cas_and_supersede() -> [Commitment] {
  let first = commitments.propose(KeyTarget.Key { name: "auth.token_format" }"#,
        r#"fn cas_and_supersede() -> [Commitment] {
  let first = commitments.propose(KeyTarget.Key { name: "auth.other" }"#,
    );
    assert_ne!(changed, SRC);
    let q = support::prepared(&changed);
    let bare = host();
    let replay = Arc::new(
        TapeHost::replay(
            Arc::clone(&bare) as Arc<dyn Host>,
            &text,
            ReplayOptions::default(),
        )
        .expect("loads"),
    );
    let eval = start(
        &q,
        "cas_and_supersede",
        Arc::clone(&replay) as Arc<dyn Host>,
        &bare,
    )
    .expect("starts")
    .with_tape(Arc::clone(&replay) as Arc<dyn Tape>);
    let _ = support::with_timeout(move || ratio_eval::block_on(eval));
    assert!(
        replay.divergence().is_some(),
        "a changed key must not replay"
    );
}

#[test]
fn the_family_and_its_spec_page_say_commitments_not_ledger() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let page = std::fs::read_to_string(root.join("spec/06-stdlib/commitments.md")).expect("page");
    let builtins = std::fs::read_to_string(root.join("conformance/builtins.txt")).expect("list");
    let family: Vec<&str> = builtins
        .lines()
        .filter(|l| l.starts_with("commitments."))
        .collect();
    assert_eq!(family.len(), 4, "{family:?}");
    for name in ["read", "propose", "cas", "supersede"] {
        assert!(
            family
                .iter()
                .any(|l| l.starts_with(&format!("commitments.{name}\t")))
        );
    }
    assert!(!builtins.lines().any(|l| l.starts_with("ledger.")));
    // The page names the old word once, to say why it is not used.
    assert!(
        page.matches("ledger").count() <= 2,
        "the page uses `commitments`"
    );
    assert!(page.starts_with("# `commitments`"));
}

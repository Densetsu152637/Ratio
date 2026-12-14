//! R-TC: the hard thinking cap never joins a request digest, whether it is set on a call's
//! `opts` or by a frame's `thinking`, so a tape recorded before R-TC still replays.

#![allow(
    clippy::needless_raw_string_hashes,
    reason = "programs written as raw strings"
)]

mod support;

use std::sync::Arc;

use ratio_eval::frame::{Card, Location, Scope};
use ratio_eval::host::{Host, ModelCard};
use ratio_eval::scripted::ScriptedHost;
use ratio_eval::tape::{RecordOptions, Tape, TapeHost};
use ratio_eval::{CancelToken, Labels, Limits, Outcome, Value};

const OPTS_PROGRAM: &str = r#"
fn main() -> Int {
  let a = model.generate(prompt { instruct "hi" }, opts: { thinking: { effort: high, budget_tokens: 512 } })
  1
}
"#;

/// The request digest of [`OPTS_PROGRAM`]'s call as `main` at df01b4f (before R-TC) recorded it.
const OPTS_PINNED: &str = "bad335b324479d32a54d1f848a4c2f1cfa431306635abcf517514c925d3304f9";

/// The same call under a frame's `thinking` setting.
const FRAME_PROGRAM: &str = r#"
harness h(s: Str) -> Int with { thinking: { effort: high, budget_tokens: 512 } } {
  let a = model.generate(prompt { instruct "hi" })
  1
}
fn main() -> Int {
  h("x")
}
"#;

/// The request digest of [`FRAME_PROGRAM`]'s call as `main` at df01b4f (before R-TC) recorded it.
/// It equals the pre-R-TC digest by construction: a frame's `thinking` was never digested and
/// the cap is not digested now, so this call's digest is what it was before.
const FRAME_PINNED: &str = "eeb1e235beee41c1fc29e3d1b8c1e0b2f1e10b0800e5b44641392c29c84ed879";

/// The request digests of `source`'s `main`, recorded, space-separated.
fn recorded_digests(source: &str) -> String {
    let p = support::prepared(source);
    let h = Arc::new(ScriptedHost::new("turn", Scope::session()));
    h.card(ModelCard {
        name: Arc::from("default"),
        location: Location::Local,
        card: Card {
            max_output: Some(200),
            window: Some(8000),
            local: true,
            ..Card::default()
        },
    });
    h.reply("hi", Labels::NONE);
    h.load(&p);
    let session = h.session();
    let tape = Arc::new(TapeHost::record(
        Arc::clone(&h) as Arc<dyn Host>,
        RecordOptions::new([7; 32]).expect("a key"),
    ));
    let entry = p.find("main.ratio", "main").expect("an entry");
    let eval = ratio_eval::evaluate_with(
        Arc::clone(&p),
        entry,
        Vec::<Value>::new(),
        Limits::default(),
        CancelToken::new(),
        &session,
        Arc::clone(&tape) as Arc<dyn Host>,
    )
    .expect("starts")
    .with_tape(Arc::clone(&tape) as Arc<dyn Tape>);
    let f = support::with_timeout(move || ratio_eval::block_on(eval));
    let text = tape.tape();
    assert!(
        matches!(f.outcome, Outcome::Returned(_)),
        "{:?}\n{text}",
        f.outcome
    );
    let digests: Vec<&str> = text
        .lines()
        .filter(|l| l.starts_with("{\"e\":"))
        .filter_map(|l| l.split("\"q\":\"").nth(1)?.split('"').next())
        .collect();
    digests.join(" ")
}

#[test]
fn an_opts_cap_keeps_its_request_digest() {
    assert_eq!(recorded_digests(OPTS_PROGRAM), OPTS_PINNED);
}

#[test]
fn a_frame_cap_keeps_its_request_digest() {
    let got = recorded_digests(FRAME_PROGRAM);
    assert_eq!(got, FRAME_PINNED, "frame digest is {got}");
}

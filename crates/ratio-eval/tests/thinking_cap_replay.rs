//! R-TC: a call that sets `opts.thinking.budget_tokens` has the request digest it had before
//! the hard thinking cap existed (the cap is already in the digested `opts`), so a tape
//! recorded then still replays.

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

const PROGRAM: &str = r#"
fn main() -> Int {
  let a = model.generate(prompt { instruct "hi" }, opts: { thinking: { effort: high, budget_tokens: 512 } })
  1
}
"#;

/// The request digest of [`PROGRAM`]'s call as `main` at df01b4f (before R-TC) recorded it.
const PINNED: &str = "bad335b324479d32a54d1f848a4c2f1cfa431306635abcf517514c925d3304f9";

#[test]
fn an_opts_cap_keeps_its_request_digest() {
    let p = support::prepared(PROGRAM);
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
    assert!(matches!(f.outcome, Outcome::Returned(_)), "{:?}", f.outcome);
    let text = tape.tape();
    let digests: Vec<&str> = text
        .lines()
        .filter(|l| l.starts_with("{\"e\":"))
        .filter_map(|l| l.split("\"q\":\"").nth(1)?.split('"').next())
        .collect();
    assert_eq!(digests.join(" "), PINNED, "\n{text}");
}

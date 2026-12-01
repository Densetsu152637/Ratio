//! Slice D (constrained decoding and the typed count): the request digests of existing calls
//! are unchanged (`decoding` absent is `auto`, encoded as absent).

#![allow(
    clippy::needless_raw_string_hashes,
    reason = "programs and tapes written as raw strings"
)]

mod support;

use std::sync::Arc;

use ratio_eval::frame::{Card, Location, Scope};
use ratio_eval::host::{Host, ModelCard};
use ratio_eval::scripted::ScriptedHost;
use ratio_eval::tape::{RecordOptions, Tape, TapeHost};
use ratio_eval::{CancelToken, Finished, Labels, Limits, Prepared};

fn card(name: &str) -> ModelCard {
    ModelCard {
        name: Arc::from(name),
        location: Location::Local,
        card: Card {
            max_output: Some(200),
            window: Some(8000),
            prices: None,
            local: true,
        },
    }
}

fn scripted(replies: &[&str]) -> Arc<ScriptedHost> {
    let h = Arc::new(ScriptedHost::new("turn", Scope::session()));
    h.card(card("m")).card(card("n")).card(card("default"));
    for r in replies {
        h.reply(r, Labels::NONE);
    }
    h
}

/// Records `main` of `p` against `inner` and returns the tape.
fn record(p: &Arc<Prepared>, inner: &Arc<ScriptedHost>) -> (Finished, String) {
    inner.load(p);
    let session = inner.session();
    let tape = Arc::new(TapeHost::record(
        Arc::clone(inner) as Arc<dyn Host>,
        RecordOptions::new([7; 32]).expect("a key"),
    ));
    let entry = p.find("main.ratio", "main").expect("an entry");
    let eval = ratio_eval::evaluate_with(
        Arc::clone(p),
        entry,
        Vec::new(),
        Limits::default(),
        CancelToken::new(),
        &session,
        Arc::clone(&tape) as Arc<dyn Host>,
    )
    .expect("starts")
    .with_tape(Arc::clone(&tape) as Arc<dyn Tape>);
    let f = support::with_timeout(move || ratio_eval::block_on(eval));
    (f, tape.tape())
}

/// Every entry's key and request digest, one per line, in tape order.
fn digests(tape: &str) -> String {
    let mut out = String::new();
    for line in tape.lines().filter(|l| l.starts_with("{\"e\":")) {
        let key = line.split("\"e\":\"").nth(1).and_then(|r| r.split('"').next());
        let q = line.split("\"q\":\"").nth(1).and_then(|r| r.split('"').next());
        out.push_str(key.unwrap_or("?"));
        out.push(' ');
        out.push_str(q.unwrap_or("?"));
        out.push('\n');
    }
    out
}

/// A program calling every kind of model built-in whose request digest existed before
/// slice D, none of them with `decoding`.
const CALLS: &str = r#"
type Item = { name: Str, n: Int }
enum Kind { bug, feature }

fn main() -> Int {
  let a = model.generate(prompt { instruct "Say hi." }, opts: { model: "m" })
  let b = model.generate_as::<Item>(prompt { instruct "Name an item." }, opts: { model: "m" })
  let c = model.classify::<Kind>("it crashes", opts: { model: "m" })
  let d = model.choose("tea please", options: ["coffee", "tea"], opts: { model: "m" })
  let e = model.extract::<Item>("one apple", what: "the item", opts: { model: "m" })
  let f = model.judge("2+2=4", rubric: "correct arithmetic", opts: { model: "m" })
  let g = model.generate_rated::<Item>(prompt { instruct "Rate it." }, opts: { model: "m" })
  let h = model.cascade::<Item>(prompt { instruct "Cascade." }, tiers: ["m", "n"], accept: |r: Rated<Item>| true)
  let i = model.summarize("a long text", max_words: 10, opts: { model: "m" })
  let j = model.complete("Once upon", opts: { model: "m" })
  let k = model.generate_as::<Item>(prompt { instruct "Repair me." }, opts: { model: "m", repairs: 1 })
  1
}
"#;

/// The digests of [`CALLS`] as `main` at 2c18072 (before slice D) recorded them.
const PINNED: &str = concat!(
    "turn/e1#0 34616c25e5edb758aa049b622a07d591df022da63abe8064e90a2ab5820dd84b\n",
    "turn/e8#0 f13be8d6336f15117fb71e2866afec27e7197be2a55f3a27047a3d6d6c7e1b65\n",
    "turn/e15#0 9d0c3c81df198eb9db343d8e93ca0e984d44d15ae4e7c05ae59240dd7047f74e\n",
    "turn/e21#0 8a14da181b8075e89ce591e3abf6c8e5ba56e30861f696a2bd3abde20361934f\n",
    "turn/e30#0 83da20d90b764c105de7a493044baf5bb7b4ec4b8014ebc71a0d21253873e64e\n",
    "turn/e37#0 5f3a97dd01bd694a5a35dc2ecf5c8f265d76b5cf441ffc2b19d83d978025b778\n",
    "turn/e44#0 cba3e063194d1aa71ec0989cce894dd1345435e19b9b08d4f2a16c1a6b66b365\n",
    "turn/e51#0 9db8d90e6a080d25efee8fe62499e0f57e5750155c890f058c93170f717e76af\n",
    "turn/e63#0 8828f6535f43afdc1e13362f666b1551f0935ca89c981ff89e4a4a4c92008852\n",
    "turn/e70#0 156a6e52f3634c09ce4854e7076e761673d36bf60d5b7e3645cd9750e7c9d4e7\n",
    "turn/e76#0 9c49211149ba51923025c74180696b9c52e30a05906ea35f2eccb71a387c0507\n",
    "turn/e76#1 70b47f53dbcd6bc59ecdbcd578b36ac85e566da8a054a10e281c33c0bb49aedd\n",
);

/// Acceptance (CD): the request digest of every existing call is unchanged.
#[test]
fn existing_request_digests_are_unchanged() {
    let p = support::prepared(CALLS);
    let item = r#"{"name":"x","n":1}"#;
    let h = scripted(&[
        "hi",
        item,
        "bug",
        "tea",
        item,
        r#"{"verdict":"pass","score":1.0,"reasons":"ok"}"#,
        item,
        item,
        "short",
        "there",
        "not json",
        item,
    ]);
    let (f, tape) = record(&p, &h);
    assert!(
        matches!(f.outcome, ratio_eval::Outcome::Returned(_)),
        "{:?}\n{tape}",
        f.outcome
    );
    let got = digests(&tape);
    assert_eq!(got, PINNED, "\n{got}");
}

/// The program of a `conformance/tests/` file, lowered with its tests.
fn conformance_tests(name: &str) -> ratio_ir::Program {
    let path = format!("{}/../../conformance/tests/{name}", env!("CARGO_MANIFEST_DIR"));
    let src = std::fs::read_to_string(&path).expect("reads the conformance case");
    let loaded = support::load_files(&[("main.ratio", &src)]);
    let checked = ratio_check::check(&loaded);
    ratio_ir::lower_tests(&loaded, &checked).expect("lowers")
}

/// Every request digest the `conformance/tests/` cases with model calls record, by case.
fn conformance_digests() -> String {
    let mut out = String::new();
    for name in [
        "generate-n-attempts.ratio",
        "par-jitter.ratio",
        "secret-reply.ratio",
        "self-consistency-samples.ratio",
        "when-order.ratio",
    ] {
        let opts = ratio_eval::testing::TestOptions {
            keep_tapes: true,
            ..ratio_eval::testing::TestOptions::default()
        };
        let report =
            ratio_eval::testing::run(&conformance_tests(name), "user:app", &opts).expect("runs");
        for t in &report.tests {
            out.push_str(&format!("# {name} {}\n", t.name));
            out.push_str(&digests(t.tape.as_deref().unwrap_or_default()));
        }
    }
    out
}

/// The SHA-256 of what [`conformance_digests`] gave at 2c18072 (before slice D): 41 entries
/// of 12 tests.
const PINNED_CONFORMANCE: &str = "31fdfbcaf985f24c05d37ac2b94f8a738e055c5be97346c83d575d58e0ccc5dc";

/// Acceptance (CD): the request digests of the conformance cases are unchanged.
#[test]
fn conformance_request_digests_are_unchanged() {
    let got = conformance_digests();
    let hex: String = ratio_check::sha256(got.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert_eq!(hex, PINNED_CONFORMANCE, "\n{got}");
}

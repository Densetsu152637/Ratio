//! Replay keeps the recording's ledgers. A frame takes its budgets from the room its parent's
//! ledgers have left, so a replay must hold what each admission held and charge what each
//! completion charged (what the tape recorded, never what the replaying host reports), and a
//! frame opened while siblings run must open with the room the recording had, whatever order
//! the replay resolves them in. Otherwise the frame opens "with other budgets than on the tape".
//!
//! A probe host between the evaluation and the tape host snapshots the ledgers at every effect
//! and frame the host sees; record and replay must give the same snapshots.

#![allow(
    clippy::many_single_char_names,
    reason = "programs, hosts and tapes named briefly"
)]

mod support;

use std::fmt::Write as _;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use ratio_eval::frame::{Amounts, Caps, Card, FrameCtx, Location, Prices, Scope};
use ratio_eval::host::{
    ApprovalRequest, ChatRequest, ConvId, ConvSelector, Countable, Digest, EffectCtx, FrameOutcome,
    Host, HostError, HostFuture, Labelled, ModelCard, ModelRef, ModelRequest, ModelResponse,
    ModelStream, Operation, RatioEvent, ToolClass, ToolInvocation, ToolOutcome, Usage, WallClock,
};
use ratio_eval::scripted::{Behaviour, ScriptedHost};
use ratio_eval::tape::{RecordOptions, ReplayOptions, Tape, TapeHost};
use ratio_eval::{CancelToken, Finished, Labels, Limits, Outcome, Prepared, Value};

type Setup = fn(&ScriptedHost);

/// The ledgers as a host sees them at one point: an effect's frame when it starts, a frame's
/// parent when it opens (and the caps it opens with), a frame when it closes.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Snap {
    at: String,
    spent: Amounts,
    reserved: Amounts,
    left: Caps,
    caps: Option<Caps>,
    /// Every live node of the tree (slot, spent, reserved): a cascade's `budget` node too.
    tree: Vec<(u32, Amounts, Amounts)>,
}

/// Forwards every call to the tape host, snapshotting the ledgers first.
struct Probe {
    inner: Arc<TapeHost>,
    snaps: Mutex<Vec<Snap>>,
}

impl Probe {
    fn snap(&self, at: String, frame: &FrameCtx, caps: Option<Caps>) {
        let l = &frame.ledgers;
        let mut s = self.snaps.lock().unwrap();
        s.push(Snap {
            at,
            spent: l.spent(frame.node),
            reserved: l.reserved(frame.node),
            left: l.remaining(frame.node),
            caps,
            tree: l.live_nodes(),
        });
    }

    fn effect(&self, what: &str, frame: &FrameCtx, cx: &EffectCtx) {
        self.snap(format!("{what} {}", cx.key), frame, None);
    }
}

impl Host for Probe {
    fn generate(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        req: ModelRequest,
    ) -> HostFuture<Result<ModelResponse, HostError>> {
        self.effect("generate", &frame, &cx);
        Arc::clone(&self.inner).generate(frame, cx, req)
    }

    fn stream(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        req: ModelRequest,
    ) -> Box<dyn ModelStream> {
        self.effect("stream", &frame, &cx);
        Arc::clone(&self.inner).stream(frame, cx, req)
    }

    fn embed(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        texts: Vec<Labelled<String>>,
        model: Option<ModelRef>,
    ) -> HostFuture<Result<Vec<Vec<f32>>, HostError>> {
        self.effect("embed", &frame, &cx);
        Arc::clone(&self.inner).embed(frame, cx, texts, model)
    }

    fn count_tokens(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: Option<EffectCtx>,
        model: ModelRef,
        what: Countable,
    ) -> HostFuture<Result<ratio_eval::host::TokenCount, HostError>> {
        Arc::clone(&self.inner).count_tokens(frame, cx, model, what)
    }

    fn resolve_model(&self, frame: &FrameCtx, model: &ModelRef) -> Result<ModelCard, HostError> {
        self.inner.resolve_model(frame, model)
    }

    fn call_tool(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        call: ToolInvocation,
    ) -> HostFuture<Result<ToolOutcome, HostError>> {
        self.effect("tool", &frame, &cx);
        Arc::clone(&self.inner).call_tool(frame, cx, call)
    }

    fn tool_class(&self, frame: &FrameCtx, tool: &str) -> ToolClass {
        self.inner.tool_class(frame, tool)
    }

    fn is_secret_path(&self, frame: &FrameCtx, path: &str) -> bool {
        self.inner.is_secret_path(frame, path)
    }

    fn source_labels(&self, frame: &FrameCtx, builtin: &str, args: &[(Arc<str>, Value)]) -> Labels {
        self.inner.source_labels(frame, builtin, args)
    }

    fn conversation(&self, frame: &FrameCtx, which: ConvSelector) -> Result<ConvId, HostError> {
        self.inner.conversation(frame, which)
    }

    fn conversation_digest(&self, frame: &FrameCtx, conv: ConvId) -> Result<Digest, HostError> {
        self.inner.conversation_digest(frame, conv)
    }

    fn conversation_labels(&self, frame: &FrameCtx, conv: ConvId) -> Result<Labels, HostError> {
        self.inner.conversation_labels(frame, conv)
    }

    fn chat(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        conv: ConvId,
        req: ChatRequest,
    ) -> HostFuture<Result<ModelResponse, HostError>> {
        self.effect("chat", &frame, &cx);
        Arc::clone(&self.inner).chat(frame, cx, conv, req)
    }

    fn open_frame(&self, parent: &FrameCtx, child: &FrameCtx) -> Result<(), HostError> {
        self.snap(
            format!("open {}", child.path),
            parent,
            Some(child.scope.budget),
        );
        self.inner.open_frame(parent, child)
    }

    fn close_frame(&self, frame: &FrameCtx, outcome: FrameOutcome) {
        self.snap(format!("close {}", frame.path), frame, None);
        self.inner.close_frame(frame, outcome);
    }

    fn operate(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        op: Operation,
    ) -> HostFuture<Result<Value, HostError>> {
        self.effect("operate", &frame, &cx);
        Arc::clone(&self.inner).operate(frame, cx, op)
    }

    fn approve(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        req: ApprovalRequest,
    ) -> HostFuture<Result<bool, HostError>> {
        self.effect("approve", &frame, &cx);
        Arc::clone(&self.inner).approve(frame, cx, req)
    }

    fn now(&self) -> Instant {
        self.inner.now()
    }

    fn wall_clock(&self) -> WallClock {
        self.inner.wall_clock()
    }

    fn seed(&self) -> [u8; 32] {
        self.inner.seed()
    }

    fn timer(&self, at: Instant) -> HostFuture<()> {
        self.inner.timer(at)
    }

    fn emit(&self, frame: &FrameCtx, event: RatioEvent) -> Result<(), HostError> {
        self.inner.emit(frame, event)
    }
}

fn host(setup: Setup, jitter: u64) -> Arc<ScriptedHost> {
    let h = Arc::new(ScriptedHost::new("turn", Scope::session()));
    setup(&h);
    h.jitter(jitter);
    h
}

/// Runs `main` on `tape` behind a probe; the run and the probe's snapshots.
fn run(p: &Arc<Prepared>, inner: &ScriptedHost, tape: &Arc<TapeHost>) -> (Finished, Vec<Snap>) {
    let session = inner.session();
    let probe = Arc::new(Probe {
        inner: Arc::clone(tape),
        snaps: Mutex::new(Vec::new()),
    });
    let entry = p.find("main.ratio", "main").expect("a main");
    let eval = ratio_eval::evaluate_with(
        Arc::clone(p),
        entry,
        Vec::new(),
        Limits::default(),
        CancelToken::new(),
        &session,
        Arc::clone(&probe) as Arc<dyn Host>,
    )
    .expect("starts")
    .with_tape(Arc::clone(tape) as Arc<dyn Tape>);
    let f = ratio_eval::block_on(eval);
    let snaps = probe.snaps.lock().unwrap().clone();
    (f, snaps)
}

struct Run {
    finished: Finished,
    snaps: Vec<Snap>,
    tape: Arc<TapeHost>,
}

fn record(p: &Arc<Prepared>, setup: Setup, jitter: u64) -> (Run, String) {
    let inner = host(setup, jitter);
    inner.load(p);
    let opts = RecordOptions::new([7; 32]).expect("a key");
    let tape = Arc::new(TapeHost::record(Arc::clone(&inner) as Arc<dyn Host>, opts));
    let (finished, snaps) = run(p, &inner, &tape);
    let text = tape.tape();
    (
        Run {
            finished,
            snaps,
            tape,
        },
        text,
    )
}

fn replay(p: &Arc<Prepared>, setup: Setup, text: &str, permute: Option<u64>) -> Run {
    let inner = host(setup, 0);
    inner.load(p);
    let tape = Arc::new(
        TapeHost::replay(
            Arc::clone(&inner) as Arc<dyn Host>,
            text,
            ReplayOptions {
                permute,
                ..ReplayOptions::default()
            },
        )
        .expect("the tape loads"),
    );
    let (finished, snaps) = run(p, &inner, &tape);
    Run {
        finished,
        snaps,
        tape,
    }
}

fn shown(p: &Prepared, f: &Finished) -> String {
    match &f.outcome {
        Outcome::Returned(v) => ratio_eval::to_json_text(p, v),
        Outcome::Raised(e) => format!("raise {} {}", e.kind(p), e.message().unwrap_or_default()),
    }
}

fn card(name: &str) -> ModelCard {
    ModelCard {
        name: Arc::from(name),
        location: Location::Local,
        card: Card {
            max_output: Some(100),
            window: Some(8000),
            prices: Some(Prices {
                input: 500_000_000,
                output: 1_000_000_000,
            }),
            local: false,
            ..Card::default()
        },
    }
}

/// Tools, a priced model (and the default one, for embeddings), replies and streams that
/// report usage, so every completion charges something other than what it held.
fn models(h: &ScriptedHost) {
    h.tool(
        "read_file",
        ToolClass::abort(false),
        Behaviour::Reply(Value::text("t")),
    )
    .card(card("m"))
    .card(card("default"));
    for _ in 0..64 {
        h.reply("hello there", Labels::NONE);
        h.stream_reply(
            &["1 ", "2 "],
            Some(Usage {
                input_tokens: 3,
                output_tokens: 2,
                cost: 7,
            }),
        );
    }
}

/// Record, then replay (in order and permuted): the same outcome, the same event stream and
/// the same ledgers at every point the host sees.
fn same_ledgers(p: &Arc<Prepared>, setup: Setup, jitter: u64, what: &str) -> String {
    let (rec, text) = record(p, setup, jitter);
    let out = shown(p, &rec.finished);
    for permute in [None, Some(jitter | 1), Some(jitter.wrapping_mul(31) + 7)] {
        let r = replay(p, setup, &text, permute);
        assert_eq!(
            shown(p, &r.finished),
            out,
            "{what} (replay {permute:?})\n{text}"
        );
        assert_eq!(
            r.tape.events(),
            rec.tape.events(),
            "{what}: the event stream"
        );
        assert_eq!(r.snaps.len(), rec.snaps.len(), "{what}: the points");
        for (a, b) in rec.snaps.iter().zip(&r.snaps) {
            assert_eq!(a, b, "{what} (replay {permute:?}): the ledgers\n{text}");
        }
    }
    out
}

/// Several sequential model and tool calls under budgets, then frames that open after them
/// (a block and a harness), each inheriting the room left in every dimension.
const SEQUENTIAL: &str = r#"
fn ask(t: Str) -> Untrusted<Str> {
  model.generate(prompt { task "{t}" }, opts: { model: "m" })
}

harness inner() -> Str {
  tools.read_file("h")
  ask("in the harness")
  "inner"
}

fn main() -> Str {
  with { budget: { tokens: 5000, cost: $10, model_calls: 8, tool_calls: 8 } } {
    ask("one")
    tools.read_file("a")
    ask("two")
    tools.read_file("b")
    ask("three")
    with { budget: { steps: 100000 } } { tools.read_file("c"); ask("four") }
    inner()
  }
}
"#;

#[test]
fn a_frame_opened_after_sequential_calls_replays_with_its_recorded_budgets() {
    let p = support::prepared(SEQUENTIAL);
    let out = same_ledgers(&p, models, 0, "sequential");
    assert_eq!(out, "\"inner\"", "the recording runs to the end");
}

/// A frame opened in one branch while its sibling's model call may still hold its
/// reservation, or may have completed: the room depends on the recording's timing, and the
/// replay opens the frame with the room the recording had.
const CONCURRENT: &str = r#"
fn ask(t: Str) -> Untrusted<Str> {
  model.generate(prompt { task "{t}" }, opts: { model: "m" })
}

fn a() -> Str {
  ask("a")
  with { budget: { steps: 100000 } } { tools.read_file("c"); ask("c") }
  "a"
}

fn b() -> Str {
  ask("b")
  tools.read_file("b")
  "b"
}

fn main() -> (Str, Str) {
  with { budget: { tokens: 5000, cost: $10 } } { par { a(); b() } }
}
"#;

#[test]
fn a_frame_opened_beside_running_siblings_replays_with_its_recorded_budgets() {
    let p = support::prepared(CONCURRENT);
    for seed in 1..=24u64 {
        let (rec, text) = record(&p, models, seed * 7919);
        let out = shown(&p, &rec.finished);
        assert_eq!(out, "[\"a\",\"b\"]");
        for permute in [None, Some(seed), Some(seed + 100)] {
            let r = replay(&p, models, &text, permute);
            assert_eq!(
                shown(&p, &r.finished),
                out,
                "seed {seed} (replay {permute:?})"
            );
            // What each frame opened with, and what each had spent when it closed, are the
            // recording's whatever the order (what siblings hold at a point follows the
            // timing).
            let fixed = |s: &[Snap]| -> Vec<Snap> {
                let mut v: Vec<Snap> = s
                    .iter()
                    .filter(|x| x.at.starts_with("close "))
                    .map(|x| Snap {
                        reserved: Amounts::default(),
                        left: Caps::NONE,
                        tree: Vec::new(),
                        ..x.clone()
                    })
                    .chain(
                        s.iter()
                            .filter(|x| x.at.starts_with("open "))
                            .map(|x| Snap {
                                spent: Amounts::default(),
                                reserved: Amounts::default(),
                                left: Caps::NONE,
                                tree: Vec::new(),
                                ..x.clone()
                            }),
                    )
                    .collect();
                v.sort_by(|a, b| a.at.cmp(&b.at));
                v
            };
            assert_eq!(fixed(&r.snaps), fixed(&rec.snaps), "seed {seed}");
        }
    }
}

/// A random sequential program: tool, model, stream and embedding calls, harness calls and
/// nested blocks with small budgets, each statement catching its refusal.
fn program(seed: u64) -> String {
    let mut rng = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut next = move |n: u64| {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        rng % n
    };
    let mut body = String::new();
    let mut names = Vec::new();
    let statements = 4 + next(6);
    for i in 0..statements {
        let op = block(&mut next, i, 0);
        let _ = writeln!(body, "    let r{i} = try {{ {op} }} catch e {{ \"no\" }}");
        names.push(format!("r{i}"));
    }
    let tokens = [300, 900, 5000][usize::try_from(next(3)).unwrap()];
    let tools = [2, 4, 9][usize::try_from(next(3)).unwrap()];
    format!(
        r#"
fn ask(t: Str) -> Untrusted<Str> {{
  model.generate(prompt {{ task "{{t}}" }}, opts: {{ model: "m" }})
}}

harness helper() -> Str {{
  tools.read_file("h")
  ask("helper")
  "h"
}}

fn main() -> [Str] {{
  with {{ budget: {{ tokens: {tokens}, cost: $10, tool_calls: {tools} }} }} {{
{body}    [{}]
  }}
}}
"#,
        names.join(", ")
    )
}

/// One statement's block (a `Str`), nesting at most two deep.
fn block(next: &mut impl FnMut(u64) -> u64, i: u64, depth: u32) -> String {
    let kinds = if depth < 2 { 7 } else { 6 };
    match next(kinds) {
        0 => format!("tools.read_file(\"f{i}\"); \"t\""),
        1 => format!("ask(\"q{i}\"); \"m\""),
        2 => format!(
            "model.stream(prompt {{ instruct \"Count {i}.\" }}, |d: Untrusted<Str>| log.info(\"d\"), opts: {{ model: \"m\" }}); \"s\""
        ),
        3 => {
            // Seventeen texts are two embedding calls.
            let n = if next(2) == 0 { 2 } else { 17 };
            let texts: Vec<String> = (0..n).map(|j| format!("\"e{i}{j}\"")).collect();
            format!("model.embed([{}]); \"e\"", texts.join(", "))
        }
        4 => "helper()".to_owned(),
        // A cascade (slice R) with its own `budget` node: its attempts hold and charge on the
        // node, so the node's ledger is the recording's too. The scripted replies carry no
        // log probabilities, so every candidate fails the threshold and each tier is tried.
        5 => {
            let calls = [0, 1, 3][usize::try_from(next(3)).unwrap()];
            let tokens = [60, 400, 3000][usize::try_from(next(3)).unwrap()];
            format!(
                "let c = model.cascade::<Str>(prompt {{ task \"c{i}\" }}, tiers: [\"m\", \"m\", \"m\"], min_confidence: 0.5, opts: {{ repairs: 0 }}, budget: {{ model_calls: {calls}, tokens: {tokens} }}); \"c\""
            )
        }
        _ => {
            let tokens = [50, 150, 400, 2000][usize::try_from(next(4)).unwrap()];
            let tools = [0, 1, 3][usize::try_from(next(3)).unwrap()];
            let calls = [1, 2, 8][usize::try_from(next(3)).unwrap()];
            let inner: Vec<String> = (0..=next(3))
                .map(|j| {
                    let b = block(next, i * 10 + j, depth + 1);
                    format!("let x{j} = try {{ {b} }} catch e {{ \"no\" }}")
                })
                .collect();
            format!(
                "with {{ budget: {{ tokens: {tokens}, tool_calls: {tools}, model_calls: {calls} }} }} {{ {}; \"w\" }}",
                inner.join("; ")
            )
        }
    }
}

/// The property: for random sequential programs whose budgets refuse some calls, the replay's
/// ledgers (every node of the tree, cascade nodes included) equal the recording's at every
/// effect, frame opening and frame close, in order and under permuted resolution.
#[test]
fn replay_ledgers_equal_the_recordings_at_every_point() {
    let mut refused = 0;
    let mut cascades = 0;
    for seed in 1..=40u64 {
        let src = program(seed);
        cascades += src.matches("model.cascade").count();
        let p = support::prepared(&src);
        let out = same_ledgers(&p, models, seed * 104_729, &src);
        refused += out.matches("\"no\"").count();
    }
    assert!(refused > 0, "some budgets refuse");
    assert!(cascades > 0, "some programs run a cascade");
}

/// A cascade whose node refuses after one candidate, under a frame budget: the node's and the
/// frame's ledgers are the recording's at every point.
#[test]
fn a_cascades_node_replays_with_its_recorded_ledger() {
    let p = support::prepared(
        r#"
fn main() -> Int {
  with { budget: { tokens: 5000, cost: $10, model_calls: 6 } } {
    let c = model.cascade::<Str>(prompt { task "fix it" }, tiers: ["m", "m", "m"],
      min_confidence: 0.5, budget: { model_calls: 2, tokens: 2000 })
    c.tier
  }
}
"#,
    );
    let out = same_ledgers(&p, models, 0, "cascade");
    assert_eq!(
        out, "1",
        "the node stops the cascade after its second attempt"
    );
}

/// A crafted tape that records a call's admission in another frame (a roomier parent) would
/// charge that frame's ledgers in replay instead of the call's own: it is refused when it
/// loads, before anything runs.
#[test]
fn an_admission_moved_to_another_frame_is_refused_at_load() {
    let p = support::prepared(SEQUENTIAL);
    let (rec, text) = record(&p, models, 0);
    assert_eq!(shown(&p, &rec.finished), "\"inner\"");
    let inner = "turn/with@s17#0/with@s35#0";
    let parent = "turn/with@s17#0";
    let line = text
        .lines()
        .find(|l| {
            l.contains("\"ev\":\"admit\"")
                && l.contains(&format!("\"key\":\"{inner}/e"))
                && l.contains(&format!("\"frame\":\"{inner}\""))
        })
        .expect("an admission in the inner block");
    let moved = line.replace(
        &format!("\"frame\":\"{inner}\""),
        &format!("\"frame\":\"{parent}\""),
    );
    let crafted = text.replace(line, &moved);
    refused_at_load(&p, &crafted, &["not its own frame"]);
}

/// A cascade in a `with` block: its attempts' admissions name its node (under the block's
/// frame) and replay honestly; a crafted tape that moves one into another frame (the turn's),
/// or that opens the node under that other frame, is refused when it loads.
#[test]
fn a_cascade_admission_moved_to_another_frame_is_refused_at_load() {
    let p = support::prepared(
        r#"
fn main() -> Int {
  with { budget: { tokens: 5000, cost: $10, model_calls: 6 } } {
    let c = model.cascade::<Str>(prompt { task "fix it" }, tiers: ["m", "m", "m"],
      min_confidence: 0.5, budget: { model_calls: 2, tokens: 2000 })
    c.tier
  }
}
"#,
    );
    let (rec, text) = record(&p, models, 0);
    let honest = replay(&p, models, &text, None);
    assert_eq!(shown(&p, &honest.finished), shown(&p, &rec.finished));
    let cap = text
        .lines()
        .find(|l| l.contains("\"ev\":\"cap\""))
        .expect("a cap event");
    let node = cap
        .split("\"node\":\"")
        .nth(1)
        .and_then(|s| s.split('"').next())
        .expect("the node's name");
    let frame = cap
        .split("\"frame\":\"")
        .nth(1)
        .and_then(|s| s.split('"').next())
        .expect("the node's frame");
    assert_ne!(frame, "turn", "the cascade runs in the block's frame");
    let line = text
        .lines()
        .find(|l| l.contains("\"ev\":\"admit\"") && l.contains(&format!("\"frame\":\"{node}\"")))
        .expect("an attempt admitted against the node");
    // An attempt admitted in the turn's frame instead of its node.
    let moved = line.replace(&format!("\"frame\":\"{node}\""), "\"frame\":\"turn\"");
    refused_at_load(&p, &text.replace(line, &moved), &["not its own frame"]);
    // The node itself opened under the turn's frame, its attempts still naming it.
    let reopened = cap.replace(&format!("\"frame\":\"{frame}\""), "\"frame\":\"turn\"");
    refused_at_load(
        &p,
        &text.replace(cap, &reopened),
        &["is not a call of", "not its own frame"],
    );
}

/// Loads `crafted`: it must be refused before anything runs, with one of `why`, and a replay
/// of it raises `Replay`.
fn refused_at_load(p: &Arc<Prepared>, crafted: &str, why: &[&str]) {
    let inner_host = host(models, 0);
    inner_host.load(p);
    let tape = TapeHost::replay(
        Arc::clone(&inner_host) as Arc<dyn Host>,
        crafted,
        ReplayOptions::default(),
    )
    .expect("the tape parses");
    let got = tape.divergence().expect("refused when it loads");
    assert!(why.iter().any(|w| got.contains(w)), "{got}");
    let r = replay(p, models, crafted, None);
    assert!(
        shown(p, &r.finished).starts_with("raise Replay"),
        "{}",
        shown(p, &r.finished)
    );
}

/// A crafted tape that adds a frame event whose path is a branch's (the true frame and a
/// branch segment, which no frame has) and moves a call of that branch into it: refused when
/// it loads, by the frame's shape.
#[test]
fn an_admission_moved_into_a_fabricated_branch_frame_is_refused_at_load() {
    let p = support::prepared(CONCURRENT);
    let (rec, text) = record(&p, models, 0);
    assert_eq!(shown(&p, &rec.finished), "[\"a\",\"b\"]");
    let frame = "turn/with@s30#0";
    let branch = format!("{frame}/c36#0.b1");
    let line = text
        .lines()
        .find(|l| {
            l.contains("\"ev\":\"admit\"")
                && l.contains(&format!("\"key\":\"{branch}/e"))
                && l.contains(&format!("\"frame\":\"{frame}\""))
        })
        .expect("an admission in the second branch");
    let fabricated = format!(
        "{{\"seq\":0,\"ev\":\"frame\",\"path\":\"{branch}\",\"parent\":\"{frame}\",\"caps\":{{\"tokens\":null,\"cost\":null,\"wall\":null,\"steps\":null,\"model_calls\":null,\"tool_calls\":null}},\"width\":16}}"
    );
    let moved = line.replace(
        &format!("\"frame\":\"{frame}\""),
        &format!("\"frame\":\"{branch}\""),
    );
    // The fabricated frame goes just before the admission, and the sequence is renumbered.
    let mut seq = 0u64;
    let crafted: String = text
        .lines()
        .flat_map(|l| {
            if l == line {
                vec![fabricated.clone(), moved.clone()]
            } else {
                vec![l.to_owned()]
            }
        })
        .map(|l| {
            if let Some(rest) = l.strip_prefix("{\"seq\":") {
                seq += 1;
                let tail = rest.trim_start_matches(|c: char| c.is_ascii_digit());
                format!(
                    "{{\"seq\":{seq}{tail}
"
                )
            } else {
                format!(
                    "{l}
"
                )
            }
        })
        .collect();
    // The frame's shape is checked first (the frame event comes before the admission);
    // `in_frame`'s own rule for such a frame is pinned by the tape module's unit tests.
    refused_at_load(&p, &crafted, &["is not a frame path below"]);
}

/// A crafted header whose root caps or width are not the replaying session's frame's (a
/// roomier one would let the tape's admissions, verified against ledgers built from the
/// header, pass the session's real caps): the replay diverges when the turn starts.
#[test]
fn a_header_with_other_root_caps_or_width_than_the_session_diverges() {
    let p = support::prepared(SEQUENTIAL);
    let (rec, text) = record(&p, models, 0);
    assert_eq!(shown(&p, &rec.finished), "\"inner\"");
    let (header, rest) = text.split_once('\n').expect("a header line");
    let steps = header
        .split("\"steps\":")
        .nth(1)
        .and_then(|t| t.split([',', '}']).next())
        .expect("the root's steps cap")
        .to_owned();
    let roomier = header.replacen(
        &format!("\"steps\":{steps}"),
        &format!("\"steps\":{}", steps.parse::<u64>().unwrap_or(0) * 2 + 1),
        1,
    );
    let wider = header.replacen("\"width\":16", "\"width\":17", 1);
    assert_ne!(roomier, header);
    assert_ne!(wider, header);
    for (crafted, why) in [
        (roomier, "the tape's root caps are not the session's"),
        (wider, "the tape's root width 17 is not the session's 16"),
    ] {
        let tape = format!("{crafted}\n{rest}");
        let r = replay(&p, models, &tape, None);
        let got = shown(&p, &r.finished);
        assert!(
            got.starts_with("raise Replay") && got.contains(why),
            "{got}"
        );
    }
}

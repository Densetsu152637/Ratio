//! The tape (stage 11a): `conformance/replay/`, record then replay under permuted resolution
//! orders, the determinism property under random completion orders with budgets just below
//! demand, every divergence mutation, suppression of output-only effects and the reply digest,
//! labels kept and gained in replay, blobs in headless tapes, crafted tapes and the tape's
//! size.

#![allow(
    clippy::many_single_char_names,
    reason = "programs, hosts and tapes named briefly"
)]

#[path = "replay/resume.rs"]
mod resume;
mod support;

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use ratio_eval::frame::{Card, Location, Prices, Scope};
use ratio_eval::host::{Host, ModelCard, ToolClass};
use ratio_eval::scripted::{Behaviour, ScriptedHost};
use ratio_eval::tape::{RecordMode, RecordOptions, ReplayOptions, Tape, TapeHost};
use ratio_eval::{CancelToken, Finished, Labels, Limits, Outcome, Prepared, Value};

type Setup = fn(&ScriptedHost);

fn fixture(name: &str) -> Setup {
    match name {
        "reads" => |h| {
            h.tool(
                "read_file",
                ToolClass::abort(false),
                Behaviour::Reply(Value::text("text")),
            );
        },
        "fail-first-b" => |h| {
            h.tool(
                "read_file",
                ToolClass::abort(false),
                Behaviour::PerArg(vec![
                    ("a".into(), vec![Ok(Value::text("A"))]),
                    (
                        "b".into(),
                        vec![Err("transient".into()), Ok(Value::text("B"))],
                    ),
                    ("c".into(), vec![Ok(Value::text("C"))]),
                ]),
            );
        },
        "slow-reads" => |h| {
            // The failing branch makes one read; its sibling makes three in a row.
            h.tool(
                "read_file",
                ToolClass::abort(false),
                Behaviour::After(Duration::from_millis(40), Value::text("s")),
            );
        },
        "everything" => everything,
        "settings" => |h| {
            h.setting("user:app", "greeting", Value::text("trusted text"));
        },
        other => panic!("no fixture `{other}`"),
    }
}

fn everything(h: &ScriptedHost) {
    let big = Value::text(&"x".repeat(3000));
    h.tool(
        "read_file",
        ToolClass::abort(false),
        Behaviour::PerArg(vec![
            ("big".into(), vec![Ok(big)]),
            ("a".into(), vec![Ok(Value::text("A"))]),
            ("b".into(), vec![Ok(Value::text("B"))]),
            ("c".into(), vec![Ok(Value::text("C"))]),
        ]),
    )
    .tool(
        "write_file",
        ToolClass::drain(Duration::from_secs(60)),
        Behaviour::After(Duration::from_millis(60), Value::text("written")),
    )
    .tool(
        "needs_approval",
        ToolClass::drain(Duration::from_secs(60)),
        Behaviour::Approval(Value::unit()),
    )
    .card(ModelCard {
        name: Arc::from("m"),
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
    })
    .reply("hello", Labels::NONE);
}

/// Recording options with a test session's redaction key.
fn opts() -> RecordOptions {
    RecordOptions::new([7; 32]).expect("a key")
}

fn host(setup: Setup, jitter: u64) -> Arc<ScriptedHost> {
    let h = Arc::new(ScriptedHost::new("turn", Scope::session()));
    setup(&h);
    h.jitter(jitter);
    h
}

fn start(
    p: &Arc<Prepared>,
    h: Arc<dyn Host>,
    session: &ratio_eval::frame::Session,
) -> ratio_eval::Evaluation {
    let entry = p.find("main.ratio", "main").expect("a main");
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

/// Records `main` on a host set up by `setup`; returns the run, the tape and the host.
fn record(
    p: &Arc<Prepared>,
    setup: Setup,
    jitter: u64,
    opts: RecordOptions,
) -> (Finished, String, Arc<TapeHost>, Arc<ScriptedHost>) {
    let inner = host(setup, jitter);
    inner.load(p);
    let session = inner.session();
    let tape = Arc::new(TapeHost::record(Arc::clone(&inner) as Arc<dyn Host>, opts));
    let eval = start(p, Arc::clone(&tape) as Arc<dyn Host>, &session)
        .with_tape(Arc::clone(&tape) as Arc<dyn Tape>);
    let f = ratio_eval::block_on(eval);
    let text = tape.tape();
    (f, text, tape, inner)
}

/// Replays `text`; `Err` when the tape does not load.
fn replay(
    p: &Arc<Prepared>,
    setup: Setup,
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
    let eval = start(p, Arc::clone(&tape) as Arc<dyn Host>, &session)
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

fn is_replay(
    p: &Prepared,
    r: &Result<(Finished, Arc<TapeHost>, Arc<ScriptedHost>), String>,
) -> bool {
    match r {
        Err(_) => true,
        Ok((f, _, _)) => kind(p, f) == "Replay",
    }
}

#[test]
fn conformance_replay_files() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../conformance/replay");
    let mut files: Vec<_> = std::fs::read_dir(&dir)
        .expect("the replay corpus")
        .map(|e| e.expect("an entry").path())
        .filter(|p| p.extension().is_some_and(|x| x == "ratio"))
        .collect();
    files.sort();
    assert!(files.len() >= 5);
    for path in files {
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        let source = std::fs::read_to_string(&path)
            .unwrap()
            .replace("\r\n", "\n");
        let header = |d: &str| {
            source
                .lines()
                .find_map(|l| l.strip_prefix(&format!("// {d}: ")))
                .map(str::to_owned)
        };
        let expect = header("expect").expect("an expectation");
        let setup = fixture(&header("fixture").expect("a fixture"));
        let p = support::prepared(&source);
        for seed in 1..=4u64 {
            let (f, text, rec, _) = record(&p, setup, seed * 7919, opts());
            let got = shown(&p, &f);
            if let Some(v) = expect.strip_prefix("value ") {
                assert_eq!(got, v.replace(", ", ","), "{name} (record, seed {seed})");
            } else if let Some(k) = expect.strip_prefix("runtime-error ") {
                assert_eq!(kind(&p, &f), k, "{name} (record, seed {seed}): {got}");
            }
            for permute in [seed, seed + 100, seed + 1000] {
                let (r, tape, _) = replay(&p, setup, &text, Some(permute))
                    .unwrap_or_else(|e| panic!("{name}: {e}"));
                assert_eq!(shown(&p, &r), got, "{name} (replay {permute})\n{text}");
                assert_eq!(tape.events(), rec.events(), "{name}: the event stream");
            }
            if name == "crafted-tape-steps.ratio" {
                crafted_steps(&p, setup, &text);
            }
        }
    }
}

/// A tape with the steps exhaustion removed, or step totals summing above the limit.
fn crafted_steps(p: &Arc<Prepared>, setup: Setup, text: &str) {
    let steps: Vec<(usize, u64)> = text
        .match_indices("\"steps\":")
        .filter_map(|(i, m)| {
            let rest = &text[i + m.len()..];
            let n: String = rest.chars().take_while(char::is_ascii_digit).collect();
            let from = text[..i].rfind('\n').map_or(0, |x| x + 1);
            let to = text[i..].find('\n').map_or(text.len(), |x| i + x);
            let line = &text[from..to];
            (line.starts_with("{\"seq\"") && line.contains("\"ev\":\"steps\"") && !n.is_empty())
                .then(|| (i + m.len(), n.parse().unwrap()))
        })
        .collect();
    assert_eq!(steps.len(), 2, "two branch totals");
    // The exhausted branch is the one with fewer steps: claim it ran to the other's total.
    let (lo, hi) = if steps[0].1 < steps[1].1 {
        (steps[0], steps[1])
    } else {
        (steps[1], steps[0])
    };
    let removed = format!(
        "{}{}{}",
        &text[..lo.0],
        hi.1,
        &text[lo.0 + lo.1.to_string().len()..]
    );
    assert!(
        is_replay(p, &replay(p, setup, &removed, None)),
        "an exhaustion removed"
    );
    let over = format!(
        "{}{}{}",
        &text[..hi.0],
        40_000,
        &text[hi.0 + hi.1.to_string().len()..]
    );
    assert!(
        is_replay(p, &replay(p, setup, &over, None)),
        "totals above the limit"
    );
}

const EVERYTHING: &str = r#"
fn reads() -> Str {
  try {
    with { budget: { tool_calls: 2 } } {
      par { tools.read_file("a"); tools.read_file("b"); tools.read_file("c") }
    }
    "all"
  } catch e { "refused" }
}

fn modelled() -> Untrusted<Str> {
  with { budget: { tokens: 5000, cost: $10 } } {
    model.generate(prompt { task "hi" }, opts: { model: "m" })
  }
}

fn drained() -> Str { race { { tools.write_file("/w/a", "slow"); "w" }; "fast" } }

fn withdrawn() -> Str {
  race { { tools.call_tool("needs_approval", json.parse("1")); "a" }; "fast" }
}

fn big() -> Str { tools.read_file("big"); "big" }

fn spin(n: Int) -> Int {
  var i = 0
  while i < n { i = i + 1 }
  i
}

fn main() -> (Str, Untrusted<Str>, Str, Str, Str, (Int, Int)) {
  let w = withdrawn()
  (reads(), modelled(), drained(), w, big(), par { spin(1500); spin(2500) })
}
"#;

fn mutate(text: &str, find: &str, with: &str) -> String {
    assert!(text.contains(find), "the tape has `{find}`:\n{text}");
    text.replacen(find, with, 1)
}

/// The tape without the event line `line`, every later event renumbered one down.
fn delete_event(text: &str, line: &str) -> String {
    let mut out = String::new();
    let mut after = false;
    for l in text.lines() {
        if l == line && !after {
            after = true;
            continue;
        }
        if after && let Some(rest) = l.strip_prefix("{\"seq\":") {
            let n: String = rest.chars().take_while(char::is_ascii_digit).collect();
            let m: u64 = n.parse().unwrap();
            out.push_str("{\"seq\":");
            out.push_str(&(m - 1).to_string());
            out.push_str(&rest[n.len()..]);
        } else {
            out.push_str(l);
        }
        out.push('\n');
    }
    out
}

/// The value after `"key":` on the first line holding `on`.
fn field(text: &str, on: &str, key: &str) -> String {
    let line = text
        .lines()
        .find(|l| l.contains(on))
        .unwrap_or_else(|| panic!("no `{on}`"));
    let i = line
        .find(&format!("\"{key}\":"))
        .unwrap_or_else(|| panic!("no `{key}` in {line}"));
    line[i + key.len() + 3..]
        .chars()
        .take_while(|c| *c != ',' && *c != '}')
        .collect()
}

#[test]
fn every_divergence_mutation_raises_replay() {
    let p = support::prepared(EVERYTHING);
    let (f, text, _, _) = record(&p, everything, 5, opts());
    let out = shown(&p, &f);
    assert!(out.contains("refused") && out.contains("fast"), "{out}");
    // A faithful replay passes.
    let ok = replay(&p, everything, &text, Some(9)).unwrap();
    assert_eq!(shown(&p, &ok.0), out);

    let line_of = |on: &str| text.lines().find(|l| l.contains(on)).unwrap().to_owned();
    let mut cases: Vec<(&str, String)> = Vec::new();
    // A sequence number.
    cases.push((
        "sequence number",
        mutate(&text, "{\"seq\":3,", "{\"seq\":4,"),
    ));
    // A refusal turned into another budget's.
    let refuse = line_of("\"ev\":\"refuse\"");
    cases.push((
        "refusal",
        text.replacen(&refuse, &refuse.replace("tool_calls", "tokens"), 1),
    ));
    // The model admission's recorded input count, card limit and price.
    let admit = line_of("\"model\":{");
    let input = field(&text, "\"model\":{", "input");
    cases.push((
        "input count",
        text.replacen(
            &admit,
            &admit.replacen(
                &format!("\"input\":{input}"),
                &format!("\"input\":{}", input.parse::<u64>().unwrap() + 40),
                1,
            ),
            1,
        ),
    ));
    cases.push((
        "card limit",
        text.replacen(
            &admit,
            &admit.replacen("\"max_output\":100", "\"max_output\":60", 1),
            1,
        ),
    ));
    cases.push((
        "price",
        text.replacen(
            &admit,
            &admit.replacen("\"price_in\":500000000", "\"price_in\":900000000", 1),
            1,
        ),
    ));
    // A step total.
    let steps = line_of("\"ev\":\"steps\"");
    let n = field(&text, "\"ev\":\"steps\"", "steps");
    cases.push((
        "step total",
        text.replacen(
            &steps,
            &steps.replacen(
                &format!("\"steps\":{n}"),
                &format!("\"steps\":{}", n.parse::<u64>().unwrap() + 1),
                1,
            ),
            1,
        ),
    ));
    // The drained and the withdrawn outcomes.
    let drained = line_of("\"outcome\":\"drained\"");
    cases.push((
        "drained entry",
        text.replacen(&drained, &drained.replace("drained", "withdrawn"), 1),
    ));
    let withdrawn = line_of("\"outcome\":\"withdrawn\"");
    cases.push((
        "withdrawn entry",
        text.replacen(&withdrawn, &withdrawn.replace("withdrawn", "drained"), 1),
    ));
    // A deleted outcome, and a deleted completion, with the later events renumbered so the
    // sequence itself stays whole.
    cases.push(("deleted ended line", delete_event(&text, &withdrawn)));
    let complete = line_of("\"ev\":\"complete\"");
    cases.push(("deleted complete line", delete_event(&text, &complete)));
    // A blob's body.
    cases.push(("blob", mutate(&text, "xxxxxxxxxx", "xxxxxyxxxx")));
    for (what, t) in cases {
        assert_ne!(t, text, "{what}: the mutation changed nothing");
        let r = replay(&p, everything, &t, Some(3));
        assert!(
            is_replay(&p, &r),
            "{what}: {:?}",
            r.as_ref().map(|r| shown(&p, &r.0))
        );
    }
}

const DETERMINISM: &str = r#"
fn work(i: Int) -> Str {
  tools.read_file("a{i}")
  tools.read_file("b{i}")
  "done {i}"
}

fn main() -> [Result<Str>] {
  with { budget: { tool_calls: 10 } } {
    par_map_settled([1, 2, 3, 4, 5, 6], |i: Int| work(i), limit: 6)
  }
}
"#;

#[test]
fn replay_is_deterministic_under_random_completion_orders_with_budgets_below_demand() {
    let p = support::prepared(DETERMINISM);
    let setup: Setup = |h| {
        h.tool(
            "read_file",
            ToolClass::abort(false),
            Behaviour::Reply(Value::text("t")),
        );
    };
    for seed in 1..=16u64 {
        let (f, text, _, _) = record(&p, setup, seed * 104_729, opts());
        let out = shown(&p, &f);
        // Twelve calls under a cap of ten: two branches are refused, whichever they are.
        assert_eq!(out.matches("\"tool_calls\"").count(), 2, "{out}");
        for permute in [seed + 1, seed * 31 + 7] {
            let (r, _, _) = replay(&p, setup, &text, Some(permute)).unwrap();
            assert_eq!(shown(&p, &r), out, "seed {seed}, permutation {permute}");
        }
    }
}

const OUTPUT: &str = r#"
fn main() -> Str {
  session.emit("progress", json.parse("1"))
  "reply"
}
"#;

#[test]
fn output_only_effects_are_suppressed_in_replay_and_checked_by_the_reply_digest() {
    let p = support::prepared(OUTPUT);
    let setup: Setup = |_| {};
    let (f, text, _, inner) = record(&p, setup, 0, opts());
    assert_eq!(shown(&p, &f), "\"reply\"");
    assert_eq!(inner.events().len(), 1);
    assert!(
        !text.contains("\"out\""),
        "no entry for an output-only effect by default"
    );
    let (r, tape, live) = replay(&p, setup, &text, None).unwrap();
    assert_eq!(shown(&p, &r), "\"reply\"");
    assert!(live.events().is_empty(), "replay makes no live emit");
    assert_eq!(tape.suppressed().len(), 1);

    // Altered in the output effect and the reply: the reply digest catches it.
    let altered = support::prepared(
        &OUTPUT
            .replace("\"1\"", "\"2\"")
            .replace("\"reply\"", "\"other\""),
    );
    let r = replay(&altered, setup, &text, None);
    assert!(is_replay(&altered, &r));

    // In full mode, a change only to the output effect is caught where it happens.
    let (_, full, _, _) = record(&p, setup, 0, opts().mode(RecordMode::Full));
    assert!(full.contains("\"out\""));
    let only_output = support::prepared(&OUTPUT.replace("\"1\"", "\"2\""));
    assert!(is_replay(
        &only_output,
        &replay(&only_output, setup, &full, None)
    ));
    assert!(!is_replay(&p, &replay(&p, setup, &full, None)));
}

const LEAK: &str = r#"
fn main() -> Str {
  let t = tools.read_file("/w/.env")
  tools.web_fetch(text.show(t))
  "sent"
}
"#;

fn leak_setup(h: &ScriptedHost) {
    h.tool(
        "read_file",
        ToolClass::abort(false),
        Behaviour::Reply(Value::text("KEY=1")),
    )
    .tool(
        "web_fetch",
        ToolClass::abort(true),
        Behaviour::Reply(Value::text("page")),
    );
}

fn secret_setup(h: &ScriptedHost) {
    leak_setup(h);
    h.secret_path("*.env");
}

#[test]
fn replayed_values_keep_their_labels_and_gain_the_replaying_rules() {
    let p = support::prepared(LEAK);
    // Recorded with the secret path configured: the read is labelled and the fetch refused;
    // replayed without it, the recorded label is kept and the fetch refused again.
    let (f, text, _, _) = record(&p, secret_setup, 0, opts());
    assert!(shown(&p, &f).contains("Denied"), "{}", shown(&p, &f));
    let (r, _, _) = replay(&p, leak_setup, &text, None).unwrap();
    assert_eq!(shown(&p, &r), shown(&p, &f));
    // Recorded without it: the fetch was sent. Replayed with it: the replayed read gains the
    // label and the fetch is refused (the run then diverges from its tape).
    let (f, text, _, _) = record(&p, leak_setup, 0, opts());
    assert_eq!(shown(&p, &f), "\"sent\"");
    let (r, _, _) = replay(&p, secret_setup, &text, None).unwrap();
    assert!(matches!(r.outcome, Outcome::Raised(_)), "{}", shown(&p, &r));
}

const BIG_SECRET: &str = r#"
fn main() -> Str {
  tools.read_file("/w/.env")
  tools.read_file("/w/small.env")
  let a = try { tools.read_file("/w/small-err.env"); "x" } catch e { "e" }
  let b = try { tools.read_file("/w/err.env"); "x" } catch e { "e" }
  "read"
}
"#;

const ERROR_LEAK: &str = r#"
fn main() -> Str {
  let m = try { tools.read_file("/w/x.env"); "none" } catch e { e.message }
  tools.web_fetch(m)
  "sent"
}
"#;

#[test]
fn a_labelled_blob_in_a_headless_tape_is_named_by_the_redaction_digest_only() {
    let p = support::prepared(BIG_SECRET);
    let secret = "SECRET-".repeat(400);
    let setup: Setup = |h| {
        h.tool(
            "read_file",
            ToolClass::abort(false),
            Behaviour::PerArg(vec![
                (
                    "/w/.env".into(),
                    vec![Ok(Value::text(&"SECRET-".repeat(400)))],
                ),
                ("/w/small.env".into(), vec![Ok(Value::text("TOKEN=7"))]),
                // X1: labelled errors, inline-sized and over 1 KiB.
                ("/w/small-err.env".into(), vec![Err("BAD=1".into())]),
                ("/w/err.env".into(), vec![Err("ERROR-".repeat(400))]),
            ]),
        )
        .secret_path("*.env");
    };
    let (f, text, _, _) = record(
        &p,
        setup,
        0,
        RecordOptions::new([9; 32]).unwrap().headless(true),
    );
    assert_eq!(shown(&p, &f), "\"read\"");
    assert!(
        !text.contains("SECRET-")
            && !text.contains("TOKEN=7")
            && !text.contains("BAD=1")
            && !text.contains("ERROR-"),
        "{text}"
    );
    assert_eq!(text.matches("\"blob\":\"r:").count(), 4, "{text}");
    assert_eq!(text.matches("\"blob\":\"").count(), 4, "{text}");
    assert_eq!(text.matches("\"xb\":\"r:").count(), 2, "{text}");
    assert_eq!(text.matches("\"k\":\"tool_failed\"").count(), 2, "{text}");
    // No plain hash of either body anywhere (the bodies as the tape would hold them).
    for body in [
        Value::text(&secret).with_labels(Labels::source(0)),
        Value::text("TOKEN=7").with_labels(Labels::source(0)),
    ] {
        let plain = ratio_eval::tape::body_digest(&body).hex();
        assert!(
            !text.contains(&plain),
            "a labelled body named by its plain hash"
        );
    }
    // Replaying it needs lenient mode.
    assert!(is_replay(&p, &replay(&p, setup, &text, None)));
}

/// X1: a replayed error gets the replaying session's source labels, as a replayed value does.
#[test]
fn a_replayed_error_gets_the_source_labels_of_the_replaying_session() {
    fn plain(h: &ScriptedHost) {
        h.tool(
            "read_file",
            ToolClass::abort(false),
            Behaviour::Fail("BAD=1".into()),
        )
        .tool(
            "web_fetch",
            ToolClass::abort(false),
            Behaviour::Reply(Value::text("ok")),
        );
    }
    let p = support::prepared(ERROR_LEAK);
    let secret: Setup = |h| {
        plain(h);
        h.secret_path("*.env");
    };
    // Recorded where the path is not secret: the message reaches the fetch.
    let (f, text, _, _) = record(&p, plain, 0, RecordOptions::new([4; 32]).unwrap());
    assert_eq!(shown(&p, &f), "\"sent\"");
    assert_eq!(
        shown(&p, &replay(&p, plain, &text, None).unwrap().0),
        "\"sent\""
    );
    // Replayed where it is: the replayed failure is labelled, so the fetch is refused.
    let (f, _, _) = replay(&p, secret, &text, None).unwrap();
    assert_ne!(shown(&p, &f), "\"sent\"");
}

#[test]
fn crafted_tapes_never_crash_or_hang_the_replayer() {
    let p = support::prepared(OUTPUT);
    let setup: Setup = |_| {};
    let header = "{\"tape\":3,\"ratio\":\"0.1.0\",\"ir\":2,\"mode\":\"default\",\"headless\":false,\"seed\":\"0000000000000000000000000000000000000000000000000000000000000000\",\"root\":\"turn\",\"caps\":{},\"width\":16}";
    let deep = format!("{header}\n{}{}", "[".repeat(100_000), "]".repeat(100_000));
    let long_number = format!("{header}\n{{\"seq\":{}}}", "9".repeat(10_000));
    let unterminated = format!("{header}\n{{\"e\":\"k\",\"q\":\"x");
    let huge_count = format!(
        "{header}\n{{\"seq\":1,\"ev\":\"steps\",\"branch\":\"b\",\"steps\":18446744073709551615}}"
    );
    let negative = format!(
        "{header}\n{{\"seq\":1,\"ev\":\"admit\",\"key\":\"k\",\"frame\":\"nowhere\",\"held\":{{\"tool_calls\":-1}},\"max\":null}}"
    );
    let start = std::time::Instant::now();
    for t in [
        "",
        "not json",
        "{}",
        &deep,
        &long_number,
        &unterminated,
        &huge_count,
        &negative,
    ] {
        let r = replay(&p, setup, t, None);
        assert!(is_replay(&p, &r));
    }
    assert!(start.elapsed() < Duration::from_secs(10));
}

#[test]
fn tape_size_regression() {
    let p = support::prepared(DETERMINISM);
    let setup: Setup = |h| {
        h.tool(
            "read_file",
            ToolClass::abort(false),
            Behaviour::Reply(Value::text("t")),
        );
    };
    let (_, text, _, _) = record(&p, setup, 0, opts());
    // Measured at 5,4xx bytes when written; a format change that grows tapes shows here.
    assert!(text.len() < 7_000, "the tape grew to {} bytes", text.len());
}

const SETTING: &str = r#"
fn main() -> (Str?, Str?) {
  (meta.setting("greeting"), meta.setting("unset_key"))
}
"#;

#[test]
fn a_setting_comes_from_the_tape_in_replay() {
    let p = support::prepared(SETTING);
    let (f, text, _, live) = record(&p, fixture("settings"), 0, opts());
    assert_eq!(shown(&p, &f), r#"["trusted text",null]"#);
    // Recording asked the host once per key, by the call site's package.
    let asked = live.ops_seen();
    assert_eq!(asked.len(), 2, "{asked:?}");
    let package = |i: usize| {
        asked[i]
            .1
            .iter()
            .find(|(n, _)| &**n == "package")
            .and_then(|(_, v)| v.as_text().map(str::to_owned))
    };
    assert_eq!(package(0).as_deref(), Some("user:app"));

    // A replay on a host that would answer differently takes the recorded value, and asks
    // nothing.
    let changed: Setup = |h| {
        h.setting(
            "user:app",
            "greeting",
            Value::text("what the host says now"),
        );
        h.setting("user:app", "unset_key", Value::text("now set"));
    };
    let (r, _, host) = replay(&p, changed, &text, Some(3)).expect("loads");
    assert_eq!(shown(&p, &r), r#"["trusted text",null]"#);
    assert!(host.ops_seen().is_empty(), "a replay never asks the host");
}

const SETTING_PRESENT: &str = r#"
fn main() -> Bool {
  if let greeting = meta.setting("greeting") { true } else { false }
}
"#;

#[test]
fn a_crafted_tape_entry_for_a_setting_is_bounded() {
    // The program's own result does not depend on the value, so a crafted value that reached it
    // would replay cleanly: only the engine's bound on the entry can make the replay differ.
    let p = support::prepared(SETTING_PRESENT);
    let setup = fixture("settings");
    let (f, text, _, _) = record(&p, setup, 0, opts());
    assert_eq!(shown(&p, &f), "true");
    // The longest allowed value (4 KiB) replays.
    let at_limit = mutate(&text, "trusted text", &"y".repeat(4096));
    let (r, _, _) = replay(&p, setup, &at_limit, None).expect("loads");
    assert_eq!(shown(&p, &r), "true", "4 KiB is allowed");
    // One byte more is refused (`Invalid` where it is taken, so the turn's result differs).
    let over = mutate(&text, "trusted text", &"y".repeat(4097));
    let (r, _, _) = replay(&p, setup, &over, None).expect("loads");
    assert_eq!(kind(&p, &r), "Replay", "{}", shown(&p, &r));
    // A tape line over the format's own bound does not load.
    let huge = mutate(&text, "trusted text", &"y".repeat(1 << 20));
    assert!(replay(&p, setup, &huge, None).is_err());
    // Something that is not text is refused too: a number where the text was.
    let number = mutate(&text, "\"trusted text\"", "7");
    match replay(&p, setup, &number, None) {
        Err(_) => {}
        Ok((r, _, _)) => assert_eq!(kind(&p, &r), "Replay", "{}", shown(&p, &r)),
    }
}

//! Tape version 10 (stage 27, slice S1): the lines resume by replay needs, settled before the
//! format freezes. A recording writes `issue` before every input-bearing call without an
//! admission, `timer` at every `with timeout` scope and `sleep` at every sleep; older tapes
//! still read; and joined tapes (a prefix, a `resume`, a continuation), hand-built for the
//! scenarios the resumed run will write, verify as complete tapes, while the version 10 rules
//! refuse what a resumed run never writes.

#![allow(
    clippy::many_single_char_names,
    reason = "tapes and hosts named briefly"
)]

#[path = "resume_format/streaming.rs"]
mod streaming;
mod support;

use std::sync::Arc;

use ratio_eval::frame::Scope;
use ratio_eval::host::{Host, ToolClass};
use ratio_eval::scripted::{Behaviour, ScriptedHost};
use ratio_eval::tape::{
    READS_TAPE_VERSIONS, RESUMES_TAPE_VERSIONS, RecordOptions, ReplayOptions, TAPE_VERSION, Tape,
    TapeHost,
};
use ratio_eval::{CancelToken, Finished, Limits, Outcome, Prepared, Value};

// ---- recording ----

fn host() -> Arc<ScriptedHost> {
    let h = Arc::new(ScriptedHost::new("turn", Scope::session()));
    h.tool(
        "read_file",
        ToolClass::abort(false),
        Behaviour::Reply(Value::text("text")),
    );
    h
}

fn evaluate(
    p: &Arc<Prepared>,
    h: &Arc<ScriptedHost>,
    host: Arc<dyn Host>,
    tape: Arc<dyn Tape>,
    args: Vec<Value>,
) -> Finished {
    h.load(p);
    let session = h.session();
    let entry = p.find("main.ratio", "main").expect("an entry");
    let eval = ratio_eval::evaluate_with(
        Arc::clone(p),
        entry,
        args,
        Limits::default(),
        CancelToken::new(),
        &session,
        host,
    )
    .expect("starts")
    .with_tape(tape);
    support::with_timeout(move || ratio_eval::block_on(eval))
}

fn record(p: &Arc<Prepared>, h: &Arc<ScriptedHost>, args: Vec<Value>) -> (Finished, String) {
    let tape = Arc::new(TapeHost::record(
        Arc::clone(h) as Arc<dyn Host>,
        RecordOptions::new([7; 32]).expect("a key"),
    ));
    let f = evaluate(
        p,
        h,
        Arc::clone(&tape) as Arc<dyn Host>,
        Arc::clone(&tape) as Arc<dyn Tape>,
        args,
    );
    (f, tape.tape())
}

fn replay(
    p: &Arc<Prepared>,
    h: &Arc<ScriptedHost>,
    text: &str,
    args: Vec<Value>,
) -> (Finished, Arc<TapeHost>) {
    let tape = Arc::new(
        TapeHost::replay(
            Arc::clone(h) as Arc<dyn Host>,
            text,
            ReplayOptions::default(),
        )
        .expect("loads"),
    );
    let f = evaluate(
        p,
        h,
        Arc::clone(&tape) as Arc<dyn Host>,
        Arc::clone(&tape) as Arc<dyn Tape>,
        args,
    );
    (f, tape)
}

fn shown(p: &Prepared, f: &Finished) -> String {
    match &f.outcome {
        Outcome::Returned(v) => ratio_eval::to_json_text(p, v),
        Outcome::Raised(e) => format!("raise {} {}", e.kind(p), e.message().unwrap_or_default()),
    }
}

/// The value of `field` in a tape line.
fn field<'l>(line: &'l str, field: &str) -> Option<&'l str> {
    line.split(&format!("\"{field}\":\""))
        .nth(1)
        .and_then(|r| r.split('"').next())
}

const EVERY_KIND: &str = r#"
fn main(x: Secret<Str>) -> Int {
  let ok = session.request_approval("Go on?")
  let plain = declassify(x, because: "the user agreed")
  let answers = session.ask([{ question: "Which branch?", options: ["main", "dev"], recommended: "main" }])
  let n = model.count_tokens("four words of text", model: "m")
  let env = memory.environment()
  time.sleep(1ms)
  let inner = timeout(5s, || memory.environment())
  let file = tools.read_file("a")
  if ok { 1 } else { 0 }
}
"#;

fn every_kind_host() -> Arc<ScriptedHost> {
    let h = host();
    h.approval(true).approval(true);
    h.op(
        "session.ask",
        Ok(Value::list(vec![Value::text("main")]).expect("a list")),
    )
    .op("memory.environment", Ok(Value::text("env")))
    .op("memory.environment", Ok(Value::text("env")));
    h
}

/// T10: a recorded version 10 tape has an `issue`, named by its built-in, before every
/// approval, `declassify`, `session.ask`, count and operation entry; an `admit` before every
/// other entry; a `timer` for the timeout scope and a `sleep` for the sleep; and it replays.
#[test]
fn t10_a_recording_writes_its_write_ahead_lines() {
    let p = support::prepared(EVERY_KIND);
    let h = every_kind_host();
    let (f, tape) = record(&p, &h, vec![support::secret("s")]);
    assert_eq!(shown(&p, &f), "1", "{tape}");
    assert!(
        tape.starts_with(&format!("{{\"tape\":{TAPE_VERSION},")),
        "{tape}"
    );
    let lines: Vec<&str> = tape.lines().collect();
    let mut issued: Vec<(String, String)> = Vec::new();
    let mut admitted: Vec<String> = Vec::new();
    for line in &lines {
        if line.contains("\"ev\":\"issue\"") {
            issued.push((
                field(line, "key").expect("a key").to_owned(),
                field(line, "b").expect("a built-in").to_owned(),
            ));
        } else if line.contains("\"ev\":\"admit\"") {
            admitted.push(field(line, "key").expect("a key").to_owned());
        } else if let Some(key) = line
            .strip_prefix("{\"e\":\"")
            .and_then(|r| r.split('"').next())
        {
            assert!(
                issued.iter().any(|(k, _)| k == key) || admitted.iter().any(|k| k == key),
                "the entry `{key}` has no write-ahead line before it:\n{tape}"
            );
        }
    }
    let mut builtins: Vec<&str> = issued.iter().map(|(_, b)| b.as_str()).collect();
    builtins.sort_unstable();
    assert_eq!(
        builtins,
        [
            "declassify",
            "memory.environment",
            "memory.environment",
            "model.count_tokens",
            "session.ask",
            "session.request_approval"
        ],
        "{tape}"
    );
    assert_eq!(admitted.len(), 1, "the tool call is admitted: {tape}");
    assert_eq!(
        lines
            .iter()
            .filter(|l| l.contains("\"ev\":\"timer\""))
            .count(),
        1,
        "{tape}"
    );
    assert_eq!(
        lines
            .iter()
            .filter(|l| l.contains("\"ev\":\"sleep\""))
            .count(),
        1,
        "{tape}"
    );
    // It replays, with every approval asked live again.
    let fresh = every_kind_host();
    let (r, t) = replay(&p, &fresh, &tape, vec![support::secret("s")]);
    assert_eq!(t.divergence(), None);
    assert_eq!(shown(&p, &r), "1");
}

const TOOL_ONLY: &str = r#"
fn main() -> Str { tools.read_file("a"); "done" }
"#;

/// T10: a tape of version 8 or 9 (one with no version 10 line) still reads and replays; one of
/// them holding a version 10 line is refused by that line.
#[test]
fn t10_versions_8_and_9_still_replay() {
    assert_eq!(READS_TAPE_VERSIONS, [8, 9, 10]);
    assert_eq!(RESUMES_TAPE_VERSIONS, [10]);
    let p = support::prepared(TOOL_ONLY);
    let (f, tape) = record(&p, &host(), Vec::new());
    assert_eq!(shown(&p, &f), "\"done\"");
    for v in [8, 9] {
        let old = tape.replacen("{\"tape\":10,", &format!("{{\"tape\":{v},"), 1);
        let (r, t) = replay(&p, &host(), &old, Vec::new());
        assert_eq!(t.divergence(), None, "version {v}");
        assert_eq!(shown(&p, &r), "\"done\"", "version {v}");
        let with_issue = old.replacen(
            "{\"end\"",
            "{\"seq\":99,\"ev\":\"resume\",\"us\":0}\n{\"end\"",
            1,
        );
        let e = TapeHost::replay(
            host() as Arc<dyn Host>,
            &with_issue,
            ReplayOptions::default(),
        )
        .expect_err("a version 10 line in an older tape");
        assert!(e.to_string().contains("version"), "{e}");
    }
}

// ---- hand-built tapes ----

const TOOL: &str = r#"{"tokens":0,"cost":0,"steps":0,"model_calls":0,"tool_calls":1}"#;
const ZERO: &str = r#"{"tokens":0,"cost":0,"steps":0,"model_calls":0,"tool_calls":0}"#;
const UNIT: &str = r#"["u"]"#;
const TRUE: &str = r#"["b",true]"#;
const FALSE: &str = r#"["b",false]"#;
const INTERRUPTED: &str = r#"{"err":"tool_failed","msg":"a restart interrupted this call before its outcome was known; it may have run","l":0,"data":["r",{"builtin":["s","tools.write_file"],"interrupted":["b",true]}]}"#;

/// A tape written line by line, its events numbered in order.
struct Tp {
    lines: Vec<String>,
    seq: u64,
}

fn tape_v(version: u32, caps: &str) -> Tp {
    let seed = "0".repeat(64);
    let ir = ratio_ir::IR_VERSION;
    Tp {
        lines: vec![format!(
            r#"{{"tape":{version},"ratio":"0.7.0","ir":{ir},"mode":"default","headless":false,"seed":"{seed}","root":"turn","caps":{caps},"width":16}}"#
        )],
        seq: 0,
    }
}

fn tape() -> Tp {
    tape_v(10, "{}")
}

impl Tp {
    fn ev(mut self, body: &str) -> Tp {
        self.seq += 1;
        self.lines.push(format!("{{\"seq\":{},{body}}}", self.seq));
        self
    }
    fn admit(self, key: &str) -> Tp {
        self.ev(&format!(
            r#""ev":"admit","key":"{key}","frame":"turn","held":{TOOL},"max":null"#
        ))
    }
    fn complete(self, key: &str, actual: &str) -> Tp {
        self.ev(&format!(
            r#""ev":"complete","key":"{key}","actual":{actual}"#
        ))
    }
    fn issue(self, key: &str, b: &str) -> Tp {
        self.ev(&format!(r#""ev":"issue","key":"{key}","b":"{b}""#))
    }
    fn resume(self, us: u64) -> Tp {
        self.ev(&format!(r#""ev":"resume","us":{us}"#))
    }
    fn interrupted(self, key: &str, how: &str) -> Tp {
        self.ev(&format!(
            r#""ev":"interrupted","key":"{key}","how":"{how}""#
        ))
    }
    fn ended(self, key: &str, outcome: &str) -> Tp {
        self.ev(&format!(
            r#""ev":"ended","key":"{key}","outcome":"{outcome}""#
        ))
    }
    fn wait(self, key: &str) -> Tp {
        self.ev(&format!(r#""ev":"wait","key":"{key}""#))
    }
    fn honoured(self, key: &str) -> Tp {
        self.ev(&format!(r#""ev":"honoured","key":"{key}""#))
    }
    fn timer(self, branch: &str, scope: u32, us: u64) -> Tp {
        self.ev(&format!(
            r#""ev":"timer","branch":"{branch}","scope":{scope},"us":{us}"#
        ))
    }
    fn sleep(self, branch: &str, effects: u64, steps: u64, us: u64) -> Tp {
        self.ev(&format!(
            r#""ev":"sleep","branch":"{branch}","effects":{effects},"steps":{steps},"us":{us}"#
        ))
    }
    fn timeout(self, branch: &str, scope: u32) -> Tp {
        self.ev(&format!(
            r#""ev":"timeout","branch":"{branch}","scope":{scope},"effects":1,"steps":1"#
        ))
    }
    fn entry(mut self, key: &str, v: &str) -> Tp {
        self.lines
            .push(format!(r#"{{"e":"{key}","q":"x","v":{v}}}"#));
        self
    }
    fn failure(mut self, key: &str, x: &str) -> Tp {
        self.lines.push(format!(
            r#"{{"e":"{key}","q":"x","k":"tool_failed","x":{x}}}"#
        ));
        self
    }
    fn text(&self) -> String {
        let mut t = self.lines.join("\n");
        t.push_str("\n{\"end\":\"x\"}\n");
        t
    }
}

/// The divergence a tape's own checks give (`None`: it verifies as a complete tape).
fn verified(t: &Tp) -> Option<String> {
    let host: Arc<dyn Host> = Arc::new(ScriptedHost::new("turn", Scope::session()));
    TapeHost::replay(host, &t.text(), ReplayOptions::default())
        .map_err(|e| e.to_string())
        .and_then(|h| h.divergence().map_or(Ok(()), Err))
        .err()
}

fn accepts(name: &str, t: &Tp) {
    assert_eq!(verified(t), None, "{name}:\n{}", t.text());
}

fn refuses(name: &str, t: &Tp, why: &str) {
    match verified(t) {
        Some(e) => assert!(e.contains(why), "{name}: `{e}` does not say `{why}`"),
        None => panic!("{name} verifies:\n{}", t.text()),
    }
}

const K: &str = "turn/e1#0";
const K1: &str = "turn/e1#0~1";
const G: &str = "turn/e2#0";

/// The S1 fix: a complete tape holding a part-way refusal (`admit k`, `refuse k~1`, the
/// give-back, no entry: a refused call records none) verifies, in every version it reads.
#[test]
fn t4_a_part_way_refusal_needs_no_entry() {
    for v in [9, 10] {
        let t = tape_v(v, r#"{"tool_calls":1}"#)
            .admit(K)
            .ev(&format!(
                r#""ev":"refuse","key":"{K1}","frame":"turn","which":"tool_calls""#
            ))
            .complete(K, ZERO);
        accepts(&format!("version {v}"), &t);
    }
    // A plain admission without an answer or an outcome is still refused.
    refuses(
        "no answer",
        &tape().admit(K).complete(K, TOOL),
        "neither an answer nor an outcome",
    );
}

/// T10: the rules only version 10 recordings can meet (the write-ahead check and a `timeout`
/// needing its `timer`) are not applied to a version 8 or 9 tape, which has no such lines; a
/// version 10 line in one is refused by its version.
#[test]
fn t10_the_version_10_rules_skip_older_tapes() {
    for v in [8, 9] {
        accepts(
            &format!("version {v}: an operation entry without its `issue`"),
            &tape_v(v, "{}").entry(G, UNIT),
        );
        accepts(
            &format!("version {v}: a timeout without its `timer`"),
            &tape_v(v, "{}").timeout("turn", 1),
        );
        refuses(
            &format!("version {v}: an `interrupted` outcome"),
            &tape_v(v, r#"{"tool_calls":1}"#)
                .admit(K)
                .complete(K, TOOL)
                .ended(K, "interrupted"),
            "version",
        );
    }
    refuses(
        "version 10: an operation entry without its `issue`",
        &tape().entry(G, UNIT),
        "write-ahead",
    );
    refuses(
        "version 10: a timeout without its `timer`",
        &tape().timeout("turn", 1),
        "without its `timer`",
    );
}

/// T2: every resolution of an interrupted call, as the resumed run writes it.
#[test]
fn t2_interrupted_calls_join() {
    accepts(
        "a tool call answered from the host's journal",
        &tape()
            .admit(K)
            .resume(10)
            .interrupted(K, "answered")
            .complete(K, TOOL)
            .entry(K, UNIT),
    );
    accepts(
        "a call that ran (completed, cut before its entry) failed as interrupted",
        &tape()
            .admit(K)
            .complete(K, TOOL)
            .resume(10)
            .interrupted(K, "failed")
            .failure(K, INTERRUPTED),
    );
    accepts(
        "a call re-issued: its lost hold charged, then admitted afresh",
        &tape()
            .admit(K)
            .resume(10)
            .interrupted(K, "reissued")
            .complete(K, TOOL)
            .admit(K)
            .complete(K, TOOL)
            .entry(K, UNIT),
    );
    accepts(
        "a re-issued call refused for want of budget",
        &tape_v(10, r#"{"tool_calls":1}"#)
            .admit(K)
            .resume(10)
            .interrupted(K, "reissued")
            .complete(K, TOOL)
            .ev(&format!(
                r#""ev":"refuse","key":"{K}","frame":"turn","which":"tool_calls""#
            )),
    );
    accepts(
        "a two-reservation call cut after its first admission (never issued)",
        &tape()
            .admit(K)
            .resume(10)
            .interrupted(K, "reissued")
            .complete(K, TOOL)
            .admit(K)
            .admit(K1)
            .complete(K, TOOL)
            .complete(K1, TOOL)
            .entry(K, UNIT),
    );
    accepts(
        "an open count re-issued",
        &tape()
            .issue(K, "model.count_tokens")
            .resume(10)
            .interrupted(K, "reissued")
            .issue(K, "model.count_tokens")
            .entry(K, r#"["r",{"method":["s","estimated"],"tokens":["i",5]}]"#),
    );
    accepts(
        "a pending approval asked live after the barrier",
        &tape()
            .issue(K, "session.request_approval")
            .resume(10)
            .interrupted(K, "reissued")
            .issue(K, "session.request_approval")
            .entry(K, TRUE),
    );
    accepts(
        "a pending `session.ask` asked live after the barrier",
        &tape()
            .issue(K, "session.ask")
            .resume(10)
            .interrupted(K, "reissued")
            .issue(K, "session.ask")
            .entry(K, r#"["l",[["s","main"]]]"#),
    );
    accepts(
        "an operation answered, another failed",
        &tape()
            .issue(K, "memory.read")
            .issue(G, "memory.remember")
            .resume(10)
            .interrupted(K, "answered")
            .entry(K, r#"["s","entry"]"#)
            .interrupted(G, "failed")
            .failure(G, INTERRUPTED),
    );
}

/// T3: cancelled open calls end `interrupted`, charged all they held, and are never re-issued.
#[test]
fn t3_cancelled_open_calls_join() {
    let k = "turn/c3#0.b0/e1#0";
    accepts(
        "a call cut while its scope was being cancelled",
        &tape()
            .admit(k)
            .ev(r#""ev":"cancel","branch":"turn|c3#0.b0","effects":1,"steps":4"#)
            .resume(10)
            .ended(k, "interrupted")
            .complete(k, TOOL)
            .ev(r#""ev":"steps","branch":"turn|c3#0.b0","steps":4"#),
    );
    accepts(
        "an outstanding drain cut while running",
        &tape()
            .admit(K)
            .ev(&format!(r#""ev":"reparent","key":"{K}","owner":"turn""#))
            .resume(10)
            .ended(K, "interrupted")
            .complete(K, TOOL)
            .admit(G)
            .complete(G, TOOL)
            .entry(G, UNIT),
    );
    accepts(
        "a pending approval in a cancelled scope stays withdrawn",
        &tape()
            .issue(K, "session.request_approval")
            .resume(10)
            .ended(K, "interrupted"),
    );
}

/// T6: an approval or `declassify` honoured by the resume (an audit line), a denial honoured
/// as a denial.
#[test]
fn t6_honoured_approvals_join() {
    accepts(
        "an approval honoured, then its gated call",
        &tape()
            .issue(K, "session.request_approval")
            .entry(K, TRUE)
            .resume(10)
            .honoured(K)
            .admit(G)
            .complete(G, TOOL)
            .entry(G, UNIT),
    );
    accepts(
        "a `declassify` denied, honoured as a denial",
        &tape()
            .issue(K, "declassify")
            .entry(K, FALSE)
            .resume(10)
            .honoured(K),
    );
}

/// T7: scopes and sleeps across the join: a `timer` buffered with the `resume` event's time,
/// and timeouts that fire after the switch.
#[test]
fn t7_timers_and_sleeps_join() {
    accepts(
        "a scope open at the cut and one entered in the replay phase",
        &tape()
            .timer("turn", 1, 100)
            .sleep("turn", 0, 4, 150)
            .resume(900)
            .timer("turn", 2, 900)
            .timeout("turn", 2)
            .timeout("turn", 1)
            .sleep("turn", 1, 9, 950),
    );
    accepts(
        "a resume whose time is the prefix's largest",
        &tape().timer("turn", 1, 400).resume(400),
    );
}

/// T14: decisions deferred to the switch are recorded there by the existing events; a loser
/// parked on an open call ends `interrupted`.
#[test]
fn t14_deferred_decisions_join() {
    let a = "turn/c3#0.b0/e1#0";
    let b = "turn/c3#0.b1/e1#0";
    accepts(
        "a race decided before the cut, joined after it",
        &tape()
            .admit(a)
            .admit(b)
            .complete(a, TOOL)
            .entry(a, UNIT)
            .ev(r#""ev":"steps","branch":"turn|c3#0.b0","steps":3"#)
            .resume(10)
            .ev(r#""ev":"cancel","branch":"turn|c3#0.b1","effects":1,"steps":3"#)
            .ended(b, "interrupted")
            .complete(b, TOOL)
            .ev(r#""ev":"steps","branch":"turn|c3#0.b1","steps":3"#)
            .ev(r#""ev":"race_won","construct":"turn|c3#0","index":0"#),
    );
    accepts(
        "a `par` failure decided after the cut, an open call failed into it",
        &tape()
            .admit(a)
            .admit(b)
            .resume(10)
            .interrupted(a, "failed")
            .complete(a, TOOL)
            .failure(a, INTERRUPTED)
            .ev(r#""ev":"steps","branch":"turn|c3#0.b0","steps":3"#)
            .ev(r#""ev":"cancel","branch":"turn|c3#0.b1","effects":1,"steps":3"#)
            .ended(b, "interrupted")
            .complete(b, TOOL)
            .ev(r#""ev":"par_failed","construct":"turn|c3#0","index":0"#),
    );
}

/// T8 (G1, F1): a call re-issued at one `resume` and cut again resumes again; a re-issued
/// call whose live admission waits part-way gives back and admits again.
#[test]
fn t8_second_resumes_and_waits_join() {
    accepts(
        "an operation re-issued at two resumes",
        &tape()
            .issue(K, "memory.read")
            .resume(10)
            .interrupted(K, "reissued")
            .issue(K, "memory.read")
            .resume(20)
            .interrupted(K, "reissued")
            .issue(K, "memory.read")
            .entry(K, UNIT),
    );
    accepts(
        "a re-issued two-batch call that waits once live",
        &tape()
            .admit(K)
            .admit(K1)
            .resume(10)
            .interrupted(K, "reissued")
            .complete(K, TOOL)
            .complete(K1, TOOL)
            .admit(K)
            .complete(K, ZERO)
            .wait(K)
            .admit(K)
            .admit(K1)
            .complete(K, TOOL)
            .complete(K1, TOOL)
            .entry(K, UNIT),
    );
    accepts(
        "a call re-admitted at one resume and cut again before its entry",
        &tape()
            .admit(K)
            .resume(10)
            .interrupted(K, "reissued")
            .complete(K, TOOL)
            .admit(K)
            .resume(20)
            .interrupted(K, "answered")
            .complete(K, TOOL)
            .entry(K, UNIT),
    );
    accepts(
        "a key not open at the resume is admitted again without `interrupted`",
        &tape()
            .admit(K)
            .complete(K, ZERO)
            .wait(K)
            .resume(10)
            .admit(K)
            .complete(K, TOOL)
            .entry(K, UNIT),
    );
}

/// T4 (the version 10 rules on complete tapes): what a resumed run never writes is refused.
#[test]
#[allow(clippy::too_many_lines)] // one table of refused tapes; splitting would only scatter it
fn t4_the_version_10_rules_refuse() {
    refuses(
        "an approval entry without its `issue`",
        &tape().entry(K, TRUE),
        "write-ahead",
    );
    refuses(
        "a count entry whose `issue` follows it",
        &tape().entry(K, UNIT).issue(K, "model.count_tokens"),
        "write-ahead",
    );
    refuses(
        "an issued call without an answer or an outcome",
        &tape().issue(K, "memory.read"),
        "neither an answer nor an outcome",
    );
    refuses(
        "a second `issue` without `reissued`",
        &tape()
            .issue(K, "memory.read")
            .issue(K, "memory.read")
            .entry(K, UNIT),
        "issued twice",
    );
    refuses(
        "a second `issue` after the entry, on a `reissued` never spent",
        &tape()
            .issue(K, "memory.read")
            .resume(10)
            .interrupted(K, "reissued")
            .resume(20)
            .interrupted(K, "answered")
            .entry(K, UNIT)
            .issue(K, "memory.read"),
        "issued twice",
    );
    refuses(
        "an issued call admitted",
        &tape()
            .issue(K, "memory.read")
            .admit(K)
            .complete(K, TOOL)
            .entry(K, UNIT),
        "both issued and admitted",
    );
    refuses(
        "an `issue` in a frame not open",
        &tape()
            .issue("turn/h@s4#0/e1#0", "memory.read")
            .entry("turn/h@s4#0/e1#0", UNIT),
        "frame already open",
    );
    refuses(
        "`interrupted` before any `resume`",
        &tape()
            .admit(K)
            .interrupted(K, "answered")
            .complete(K, TOOL)
            .entry(K, UNIT),
        "before any `resume`",
    );
    refuses(
        "`interrupted` for a call answered before the cut",
        &tape()
            .admit(K)
            .complete(K, TOOL)
            .entry(K, UNIT)
            .resume(10)
            .interrupted(K, "answered"),
        "not open",
    );
    refuses(
        "`interrupted` for a refused call",
        &tape_v(10, r#"{"tool_calls":1}"#)
            .admit(K)
            .ev(&format!(
                r#""ev":"refuse","key":"{K1}","frame":"turn","which":"tool_calls""#
            ))
            .complete(K, ZERO)
            .resume(10)
            .interrupted(K, "reissued"),
        "not open",
    );
    refuses(
        "`interrupted` twice at one `resume`",
        &tape()
            .admit(K)
            .resume(10)
            .interrupted(K, "reissued")
            .complete(K, TOOL)
            .interrupted(K, "reissued"),
        "twice at one",
    );
    refuses(
        "an open call admitted again without `reissued`",
        &tape()
            .admit(K)
            .complete(K, TOOL)
            .resume(10)
            .admit(K)
            .complete(K, TOOL)
            .entry(K, UNIT),
        "without `interrupted",
    );
    refuses(
        "an interrupted reservation charged under its hold",
        &tape()
            .admit(K)
            .resume(10)
            .interrupted(K, "answered")
            .complete(K, ZERO)
            .entry(K, UNIT),
        "not charged all it held",
    );
    refuses(
        "an entry before its interrupted completions",
        &tape()
            .admit(K)
            .resume(10)
            .interrupted(K, "answered")
            .entry(K, UNIT)
            .complete(K, TOOL),
        "precedes the completions",
    );
    refuses(
        "an interrupted call admitted again before its completions",
        &tape()
            .admit(K)
            .admit(K1)
            .resume(10)
            .interrupted(K, "reissued")
            .complete(K, TOOL)
            .admit(K)
            .complete(K1, TOOL)
            .complete(K, TOOL)
            .entry(K, UNIT),
        "before its interrupted reservations",
    );
    refuses(
        "`failed` without an interrupted failure",
        &tape()
            .admit(K)
            .complete(K, TOOL)
            .resume(10)
            .interrupted(K, "failed")
            .entry(K, UNIT),
        "interrupted as failed",
    );
    refuses(
        "`answered` without an entry",
        &tape()
            .issue(K, "memory.read")
            .resume(10)
            .interrupted(K, "answered"),
        "neither an answer nor an outcome",
    );
    refuses(
        "`honoured` for a call that is not an approval",
        &tape()
            .issue(K, "memory.read")
            .entry(K, TRUE)
            .resume(10)
            .honoured(K),
        "not an issued approval",
    );
    refuses(
        "`honoured` for an approval answered after the cut",
        &tape()
            .resume(10)
            .issue(K, "session.request_approval")
            .entry(K, TRUE)
            .honoured(K),
        "before the last `resume`",
    );
    refuses(
        "`honoured` twice",
        &tape()
            .issue(K, "declassify")
            .entry(K, TRUE)
            .resume(10)
            .honoured(K)
            .honoured(K),
        "honoured twice",
    );
    refuses(
        "a `timer` earlier than the one before it",
        &tape().timer("turn", 1, 100).timer("turn", 2, 50),
        "before an earlier one",
    );
    refuses(
        "a `resume` earlier than a `sleep`",
        &tape().sleep("turn", 0, 1, 100).resume(50),
        "before an earlier one",
    );
    refuses(
        "a scope entered twice",
        &tape().timer("turn", 1, 1).timer("turn", 1, 2),
        "entered twice",
    );
    refuses(
        "a sleep point named twice",
        &tape().sleep("turn", 0, 1, 1).sleep("turn", 0, 1, 2),
        "named twice",
    );
    refuses(
        "a timeout without its `timer`",
        &tape().timeout("turn", 1),
        "without its `timer`",
    );
}

/// T10: the shapes of the version 10 lines are checked on load.
#[test]
fn t10_malformed_lines_are_refused() {
    let long = "a".repeat(257);
    for (name, body) in [
        (
            "an `issue` without `b`",
            format!(r#""ev":"issue","key":"{K}""#),
        ),
        (
            "a `b` that is not a name",
            format!(r#""ev":"issue","key":"{K}","b":"no such name""#),
        ),
        (
            "a `b` over 256 bytes",
            format!(r#""ev":"issue","key":"{K}","b":"{long}""#),
        ),
        (
            "a `timer` without `us`",
            r#""ev":"timer","branch":"turn","scope":1"#.to_owned(),
        ),
        (
            "a `sleep` without a point",
            r#""ev":"sleep","branch":"turn","us":1"#.to_owned(),
        ),
        ("a `resume` without `us`", r#""ev":"resume""#.to_owned()),
        (
            "an `interrupted` of another kind",
            format!(r#""ev":"interrupted","key":"{K}","how":"skipped""#),
        ),
        (
            "a `honoured` without a key",
            r#""ev":"honoured""#.to_owned(),
        ),
    ] {
        let t = tape().ev(&body);
        let host: Arc<dyn Host> = Arc::new(ScriptedHost::new("turn", Scope::session()));
        assert!(
            TapeHost::replay(host, &t.text(), ReplayOptions::default()).is_err(),
            "{name} loads"
        );
    }
}

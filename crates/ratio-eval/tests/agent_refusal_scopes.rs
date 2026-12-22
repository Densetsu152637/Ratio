mod support;

use std::sync::Arc;
use std::time::Duration;

use ratio_eval::frame::{FrameCtx, Scope};
use ratio_eval::host::{EffectKey, Host, Operation};
use ratio_eval::scripted::ScriptedHost;
use ratio_eval::tape::{
    RecordMode, RecordOptions, ReplayOptions, Resolution, Resolver, ResumeOptions, Tape, TapeError,
    TapeHost, TapeSink,
};
use ratio_eval::{CancelToken, Labels, Limits, Outcome, Prepared, Value};

const KEY: [u8; 32] = [20; 32];
const SPAWN: &str = "agents.spawn_as";
const JOIN: &str = "agents.join_as";
const SOURCE: &str = r#"
type Report = { title: Str }

fn capped() -> Int {
  var cleanup_finished = false
  try {
    with { max_agents: 1 } {
      let task = agents.spawn_as::<Report>("uses the outer slot")
      defer {
        let _ = agents.join_as::<Report>(task)
        cleanup_finished = true
      }
      try {
        with { max_agents: 2 } {
          let _ = agents.spawn_as::<Report>("denied by the outer cap")
          0
        }
      } catch e {
        if e.kind is Budget { 1 } else { -1 }
      }
    }
  } catch e {
    if e.kind is Budget and cleanup_finished { 2 } else { -2 }
  }
}

fn main() -> [Int] {
  par_map([0, 1], |branch: Int| {
    if branch == 0 {
      capped()
    } else {
      let _ = agents.spawn_as::<Report>("independent sibling")
      3
    }
  })
}
"#;

struct Continuation;

impl TapeSink for Continuation {
    fn append(&self, _: &str) -> Result<(), TapeError> {
        Ok(())
    }
}

impl Resolver for Continuation {
    fn operation(&self, _: &FrameCtx, _: &EffectKey, op: &Operation) -> Resolution<Value> {
        match &*op.builtin {
            JOIN => Resolution::Reissue,
            // The scoped spawn has already answered before its deferred join is issued.
            SPAWN => Resolution::Answer(Ok(Value::text("sibling-task"))),
            other => panic!("unexpected open operation {other}"),
        }
    }
}

fn host() -> Arc<ScriptedHost> {
    let host = Arc::new(ScriptedHost::new(
        "turn",
        Scope {
            width: 2,
            ..Scope::session()
        },
    ));
    host.op(SPAWN, Ok(Value::text("first-task")));
    host.op(SPAWN, Ok(Value::text("second-task")));
    host.op(
        JOIN,
        Ok(Value::json_from_str(r#"{"title":"done"}"#, Labels::NONE).expect("valid report")),
    );
    host
}

fn assert_outer_catch(program: &Arc<Prepared>, host: &ScriptedHost, tape: &Arc<TapeHost>) {
    host.load(program);
    let eval = ratio_eval::evaluate_with(
        Arc::clone(program),
        program.find("main.ratio", "main").expect("entry"),
        vec![],
        Limits::default(),
        CancelToken::new(),
        &host.session(),
        Arc::clone(tape) as Arc<dyn Host>,
    )
    .expect("starts")
    .with_tape(Arc::clone(tape) as Arc<dyn Tape>);
    match support::with_timeout(move || ratio_eval::block_on(eval)).outcome {
        Outcome::Returned(value) => assert_eq!(
            ratio_eval::to_json_text(program, &value),
            "[2,3]",
            "the catch between the caps must be bypassed"
        ),
        Outcome::Raised(error) => panic!("{}: {:?}", error.kind(program), error.message()),
    }
    assert_eq!(tape.divergence(), None);
}

fn field<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    line.split_once(&format!("\"{name}\":\""))?
        .1
        .split_once('"')
        .map(|(value, _)| value)
}

fn join_cut(recording: &str) -> (String, &str) {
    let lines: Vec<_> = recording.lines().collect();
    let cut = lines
        .iter()
        .rposition(|line| field(line, "ev") == Some("issue") && field(line, "b") == Some(JOIN))
        .expect("cleanup join was issued");
    let key = field(lines[cut], "key").expect("join key");
    (lines[..=cut].join("\n"), key)
}

fn refusal(recording: &str) -> &str {
    let mut markers = recording
        .lines()
        .filter(|line| field(line, "ev") == Some("agent_refuse"));
    let marker = markers.next().expect("agent refusal was recorded");
    assert_eq!(markers.next(), None, "the denial is recorded exactly once");
    marker
}

fn resume(program: &Arc<Prepared>, recording: &str, denied_key: &str, seed: u64) -> String {
    let (prefix, join_key) = join_cut(recording);
    let host = host();
    let tape = Arc::new(
        TapeHost::resume(
            Arc::clone(&host) as Arc<dyn Host>,
            &prefix,
            ResumeOptions {
                redaction_key: KEY,
                mode: RecordMode::Default,
                since_start: Duration::ZERO,
                limit: None,
                permute: Some(seed),
            },
            Arc::new(Continuation),
            Arc::new(Continuation),
        )
        .expect("valid prefix with the join pending"),
    );
    let open = tape.open_calls();
    assert!(open.iter().any(|key| key == join_key), "{open:?}");
    assert!(open.iter().all(|key| key != denied_key), "{open:?}");
    assert_outer_catch(program, &host, &tape);
    assert!(
        tape.live(),
        "the pending cleanup crossed the resume barrier"
    );
    assert_eq!(
        host.operations()
            .iter()
            .map(|op| &*op.builtin)
            .collect::<Vec<_>>(),
        [JOIN],
    );
    tape.tape()
}

#[test]
fn nested_agent_denial_keeps_its_outer_catch_across_reordered_restarts() {
    let program = support::prepared(SOURCE);
    let original = host();
    let recording = Arc::new(TapeHost::record(
        Arc::clone(&original) as Arc<dyn Host>,
        RecordOptions::new(KEY).expect("recording key"),
    ));
    assert_outer_catch(&program, &original, &recording);
    assert_eq!(original.operations().len(), 3);

    let recorded = recording.tape();
    let marker = refusal(&recorded);
    let denied_key = field(marker, "key").expect("denied effect key");
    let limiter = field(marker, "limiter").expect("denying frame");
    let (_, join_key) = join_cut(&recorded);
    // The cleanup is issued in the outer frame. The refused spawn is one frame deeper.
    assert_eq!(join_key.rsplit_once("/e").expect("join effect").0, limiter);
    let caller = denied_key.rsplit_once("/e").expect("denied effect").0;
    assert_eq!(caller.rsplit_once('/').expect("inner frame").0, limiter);

    let first = resume(&program, &recorded, denied_key, 7);
    let (second_prefix, second_join) = join_cut(&first);
    assert_eq!(second_join, join_key);
    assert_eq!(
        second_prefix.matches(r#""ev":"resume""#).count(),
        1,
        "the second cut follows the first resumption's reissued join"
    );
    let second = resume(&program, &first, denied_key, 9);
    assert_eq!(refusal(&second), marker);

    let replay_host = host();
    let replay = Arc::new(
        TapeHost::replay(
            Arc::clone(&replay_host) as Arc<dyn Host>,
            &second,
            ReplayOptions {
                redaction_key: Some(KEY),
                permute: Some(35),
                ..ReplayOptions::default()
            },
        )
        .expect("the twice-resumed tape verifies"),
    );
    assert_outer_catch(&program, &replay_host, &replay);
    assert!(replay_host.operations().is_empty());
}

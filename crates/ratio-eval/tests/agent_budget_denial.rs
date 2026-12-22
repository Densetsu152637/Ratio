mod support;

use std::sync::Arc;
use std::time::Duration;

use ratio_eval::frame::{FrameCtx, Scope};
use ratio_eval::host::{EffectKey, Host, Operation};
use ratio_eval::scripted::ScriptedHost;
use ratio_eval::tape::{
    RecordMode, RecordOptions, Resolution, Resolver, ResumeOptions, Tape, TapeError, TapeHost,
    TapeSink,
};
use ratio_eval::{CancelToken, Labels, Limits, Outcome, Prepared, Value};

const KEY: [u8; 32] = [18; 32];
const SPAWN: &str = "agents.spawn_as";
const JOIN: &str = "agents.join_as";
const TASK: &str = "task-1";
const SOURCE: &str = r#"
type Report = { title: Str }

fn main() -> Bool {
  var cleanup_finished = false
  try {
    with { max_agents: 1 } {
      let task = agents.spawn_as::<Report>("first")
      defer {
        let _ = agents.join_as::<Report>(task)
        cleanup_finished = true
      }
      let _ = agents.spawn_as::<Report>("over budget")
      false
    }
  } catch e {
    if e.kind is Budget { cleanup_finished } else { false }
  }
}
"#;

struct ReissueJoin;

impl Resolver for ReissueJoin {
    fn operation(&self, _: &FrameCtx, _: &EffectKey, op: &Operation) -> Resolution<Value> {
        assert_eq!(&*op.builtin, JOIN);
        Resolution::Reissue
    }
}

impl TapeSink for ReissueJoin {
    fn append(&self, _: &str) -> Result<(), TapeError> {
        Ok(())
    }
}

fn host() -> Arc<ScriptedHost> {
    let host = Arc::new(ScriptedHost::new("turn", Scope::session()));
    host.op(SPAWN, Ok(Value::text(TASK)));
    host.op(
        JOIN,
        Ok(Value::json_from_str(r#"{"title":"done"}"#, Labels::NONE).expect("valid report")),
    );
    host
}

fn assert_refused_with_cleanup(program: &Arc<Prepared>, host: &ScriptedHost, tape: &Arc<TapeHost>) {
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
    let finished = support::with_timeout(move || ratio_eval::block_on(eval));
    assert!(
        matches!(&finished.outcome, Outcome::Returned(value) if value.as_bool() == Some(true)),
        "expected the scoped budget error after the deferred join; got {finished:?}, divergence: {:?}",
        tape.divergence(),
    );
    assert_eq!(tape.divergence(), None);
}

fn prefix_through_join_issue(recording: &str) -> String {
    let mut prefix = Vec::new();
    for line in recording.lines() {
        assert!(
            !line.contains(r#""ev":"steps""#),
            "the join must be pending before a step total is recorded",
        );
        prefix.push(line);
        if line.contains(r#""ev":"issue""#) && line.contains(r#""b":"agents.join_as""#) {
            return prefix.join("\n");
        }
    }
    panic!("recording has no join issue");
}

#[test]
fn an_interrupted_cleanup_preserves_the_scoped_agent_budget_denial() {
    let program = support::prepared(SOURCE);
    let original = host();
    let recording = Arc::new(TapeHost::record(
        Arc::clone(&original) as Arc<dyn Host>,
        RecordOptions::new(KEY).expect("recording key"),
    ));
    assert_refused_with_cleanup(&program, &original, &recording);
    let operations = original.operations();
    assert_eq!(
        operations.iter().map(|op| &*op.builtin).collect::<Vec<_>>(),
        [SPAWN, JOIN],
    );

    let prefix = prefix_through_join_issue(&recording.tape());
    let resumed_host = host();
    let resumed = Arc::new(
        TapeHost::resume(
            Arc::clone(&resumed_host) as Arc<dyn Host>,
            &prefix,
            ResumeOptions {
                redaction_key: KEY,
                mode: RecordMode::Default,
                since_start: Duration::ZERO,
                limit: None,
                permute: None,
            },
            Arc::new(ReissueJoin),
            Arc::new(ReissueJoin),
        )
        .expect("valid prefix with a pending join"),
    );
    assert_eq!(resumed.open_calls().len(), 1);
    assert_refused_with_cleanup(&program, &resumed_host, &resumed);
    assert!(resumed.live());

    let operations = resumed_host.operations();
    let [join] = operations.as_slice() else {
        panic!("resume must issue only the deferred join; got {operations:?}");
    };
    assert_eq!(&*join.builtin, JOIN);
    assert_eq!(
        join.args
            .iter()
            .find(|(name, _)| &**name == "task")
            .and_then(|(_, value)| value.as_text()),
        Some(TASK),
    );
}

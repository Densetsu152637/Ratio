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
use ratio_eval::{CancelToken, Limits, Outcome, Prepared, Value};

const KEY: [u8; 32] = [17; 32];
const SPAWN: &str = "agents.spawn_as";
const TASK_ID: &str = "task-1";
const SOURCE: &str = r#"
type Report = { title: Str }

fn main() -> Bool {
  var first_finished = false
  try {
    with { max_agents: 1 } {
      let _ = agents.spawn_as::<Report>("first")
      first_finished = true
      let _ = agents.spawn_as::<Report>("over budget")
      false
    }
  } catch e {
    if e.kind is Budget { first_finished } else { false }
  }
}
"#;

struct Sink;

impl TapeSink for Sink {
    fn append(&self, _: &str) -> Result<(), TapeError> {
        Ok(())
    }
}

#[derive(Clone, Copy, Debug)]
enum RecoverSpawn {
    JournalAnswer,
    Reissue,
}

impl Resolver for RecoverSpawn {
    fn operation(&self, _: &FrameCtx, _: &EffectKey, op: &Operation) -> Resolution<Value> {
        assert_eq!(&*op.builtin, SPAWN);
        match self {
            Self::JournalAnswer => Resolution::Answer(Ok(Value::text(TASK_ID))),
            Self::Reissue => Resolution::Reissue,
        }
    }
}

fn host() -> Arc<ScriptedHost> {
    let host = Arc::new(ScriptedHost::new("turn", Scope::session()));
    host.op(SPAWN, Ok(Value::text(TASK_ID)));
    host
}

fn assert_one_spawn_fits(program: &Arc<Prepared>, host: &ScriptedHost, tape: &Arc<TapeHost>) {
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
            value.as_bool(),
            Some(true),
            "the first spawn must finish before the second is refused"
        ),
        Outcome::Raised(error) => panic!("{}: {:?}", error.kind(program), error.message()),
    }
}

fn resume_and_replay(
    program: &Arc<Prepared>,
    prefix: &str,
    recovery: RecoverSpawn,
    expected_live_spawns: usize,
) {
    let resumed_host = host();
    let resumed = Arc::new(
        TapeHost::resume(
            Arc::clone(&resumed_host) as Arc<dyn Host>,
            prefix,
            ResumeOptions {
                redaction_key: KEY,
                mode: RecordMode::Default,
                since_start: Duration::ZERO,
                limit: None,
                permute: None,
            },
            Arc::new(Sink),
            Arc::new(recovery),
        )
        .expect("valid interrupted spawn"),
    );
    assert_eq!(resumed.open_calls().len(), 1);
    assert_one_spawn_fits(program, &resumed_host, &resumed);
    assert!(resumed.live());
    assert_eq!(
        resumed_host.operations().len(),
        expected_live_spawns,
        "{recovery:?}"
    );

    let replay_host = host();
    let replay = Arc::new(
        TapeHost::replay(
            Arc::clone(&replay_host) as Arc<dyn Host>,
            &resumed.tape(),
            ReplayOptions {
                redaction_key: Some(KEY),
                ..ReplayOptions::default()
            },
        )
        .expect("joined tape verifies"),
    );
    assert_one_spawn_fits(program, &replay_host, &replay);
    assert!(replay.divergence().is_none());
    assert!(replay_host.operations().is_empty(), "{recovery:?}");
}

#[test]
fn an_interrupted_spawn_consumes_one_scoped_slot_across_resume_and_replay() {
    let program = support::prepared(SOURCE);
    let original = host();
    let recording = Arc::new(TapeHost::record(
        Arc::clone(&original) as Arc<dyn Host>,
        RecordOptions::new(KEY).expect("recording key"),
    ));
    assert_one_spawn_fits(&program, &original, &recording);
    assert_eq!(original.operations().len(), 1);

    let complete = recording.tape();
    let lines: Vec<_> = complete.lines().collect();
    let issue = lines
        .iter()
        .position(|line| {
            line.contains(r#""ev":"issue""#) && line.contains(r#""b":"agents.spawn_as""#)
        })
        .expect("the agent start reached the host");
    let prefix = lines[..=issue].join("\n");

    resume_and_replay(&program, &prefix, RecoverSpawn::JournalAnswer, 0);
    resume_and_replay(&program, &prefix, RecoverSpawn::Reissue, 1);
}

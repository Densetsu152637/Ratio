mod support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use ratio_eval::frame::{Card, FrameCtx, Location, Scope};
use ratio_eval::host::{
    EffectKey, Finish, Host, Labelled, ModelCard, ModelRequest, ModelResponse, Usage,
};
use ratio_eval::scripted::{Scripted, ScriptedHost};
use ratio_eval::tape::{
    RecordMode, RecordOptions, ReplayOptions, Resolution, Resolver, ResumeOptions, Tape, TapeError,
    TapeHost, TapeSink,
};
use ratio_eval::{CancelToken, Labels, Limits, Outcome, Prepared};

const KEY: [u8; 32] = [7; 32];
const REPLY: &str = "finished before the cut";
const USAGE: Usage = Usage {
    input_tokens: 3,
    output_tokens: 7,
    cost: 0,
};

struct Journal(Mutex<Vec<String>>);

impl TapeSink for Journal {
    fn append(&self, line: &str) -> Result<(), TapeError> {
        self.0.lock().unwrap().push(line.to_owned());
        Ok(())
    }
}

struct JournalAnswer {
    original_max: u64,
    called: Mutex<usize>,
}

impl Resolver for JournalAnswer {
    fn generate(
        &self,
        frame: &FrameCtx,
        _: &EffectKey,
        request: &ModelRequest,
    ) -> Resolution<ModelResponse> {
        assert_eq!(request.max_tokens, Some(self.original_max));
        assert_eq!(frame.ledgers.held(), 0);
        assert_eq!(frame.ledgers.releases(), 1, "one historical completion");
        let spent = frame.ledgers.spent(frame.node);
        assert_eq!(spent.model_calls, 1);
        assert_eq!(spent.tokens, USAGE.input_tokens + USAGE.output_tokens);
        *self.called.lock().unwrap() += 1;
        Resolution::Answer(Ok(ModelResponse {
            text: Labelled::plain(REPLY.to_owned()),
            usage: USAGE,
            finish: Finish::Done,
            ..ModelResponse::default()
        }))
    }
}

fn host() -> Arc<ScriptedHost> {
    let host = Arc::new(ScriptedHost::new("turn", Scope::session()));
    host.card(ModelCard {
        name: Arc::from("m"),
        location: Location::Local,
        card: Card {
            max_output: Some(200),
            window: Some(8000),
            local: true,
            ..Card::default()
        },
    });
    host
}

fn run(program: &Arc<Prepared>, host: &ScriptedHost, tape: &Arc<TapeHost>) -> String {
    host.load(program);
    let evaluation = ratio_eval::evaluate_with(
        Arc::clone(program),
        program.find("main.ratio", "main").expect("entry"),
        Vec::new(),
        Limits::default(),
        CancelToken::new(),
        &host.session(),
        Arc::clone(tape) as Arc<dyn Host>,
    )
    .expect("starts")
    .with_tape(Arc::clone(tape) as Arc<dyn Tape>);
    let finished = support::with_timeout(move || ratio_eval::block_on(evaluation));
    match finished.outcome {
        Outcome::Returned(value) => ratio_eval::to_json_text(program, &value),
        Outcome::Raised(error) => panic!(
            "raised {}: {}",
            error.kind(program),
            error.message().unwrap_or_default()
        ),
    }
}

#[test]
fn answers_after_the_completion_cut_without_reacquiring_the_model_slot() {
    let program = support::prepared(
        r#"
fn main() -> Untrusted<Str> {
  with { budget: { model_calls: 1, tokens: 512 } } {
    model.generate(prompt { task "Answer." }, opts: { model: "m" })
  }
}
"#,
    );
    let original_host = host();
    let mut scripted = Scripted::text(REPLY, Labels::NONE);
    scripted.usage = Some(USAGE);
    original_host.script(scripted);
    let recording = Arc::new(TapeHost::record(
        Arc::clone(&original_host) as Arc<dyn Host>,
        RecordOptions::new(KEY).expect("redaction key"),
    ));
    let expected = run(&program, &original_host, &recording);
    assert_eq!(expected, format!("\"{REPLY}\""));
    let calls = original_host.model_calls();
    assert_eq!(calls.len(), 1);
    let original_max = calls[0].max_tokens.expect("budget-clipped maximum");
    assert!(original_max < 512);
    assert!(original_max >= 256);

    let recorded = recording.tape();
    let prefix: Vec<_> = recorded
        .lines()
        .take_while(|line| !line.starts_with("{\"e\":"))
        .collect();
    assert!(prefix.last().unwrap().contains("\"ev\":\"complete\""));
    let continuation = Arc::new(Journal(Mutex::new(
        prefix.iter().map(|line| (*line).to_owned()).collect(),
    )));
    let resolver = Arc::new(JournalAnswer {
        original_max,
        called: Mutex::new(0),
    });
    let inner = host();
    let resume = Arc::new(
        TapeHost::resume(
            Arc::clone(&inner) as Arc<dyn Host>,
            &prefix.join("\n"),
            ResumeOptions {
                redaction_key: KEY,
                mode: RecordMode::Default,
                since_start: Duration::ZERO,
                limit: None,
                permute: None,
            },
            Arc::clone(&continuation) as Arc<dyn TapeSink>,
            Arc::clone(&resolver) as Arc<dyn Resolver>,
        )
        .expect("valid prefix"),
    );
    assert_eq!(resume.open_calls().len(), 1);
    assert_eq!(run(&program, &inner, &resume), expected);
    assert!(resume.live());
    assert_eq!(*resolver.called.lock().unwrap(), 1);
    assert!(inner.model_calls().is_empty());

    let joined = continuation.0.lock().unwrap();
    let appended = &joined[prefix.len()..];
    assert!(appended.iter().any(|line| {
        line.contains("\"ev\":\"interrupted\"") && line.contains("\"how\":\"answered\"")
    }));
    assert!(appended.iter().all(|line| {
        !line.contains("\"ev\":\"admit\"") && !line.contains("\"ev\":\"complete\"")
    }));
    let replay_host = host();
    let replay = Arc::new(
        TapeHost::replay(
            Arc::clone(&replay_host) as Arc<dyn Host>,
            &joined.join("\n"),
            ReplayOptions {
                redaction_key: Some(KEY),
                ..ReplayOptions::default()
            },
        )
        .expect("joined tape verifies"),
    );
    assert_eq!(run(&program, &replay_host, &replay), expected);
    assert!(replay.divergence().is_none());
    assert!(replay_host.model_calls().is_empty());
}

//! A zero-charge terminal completion must survive repeated same-key wait give-backs.

mod support;

use std::fmt::Write as _;
use std::sync::Arc;
use std::time::Duration;

use ratio_eval::frame::{Card, Location, Scope};
use ratio_eval::host::{Host, ModelCard};
use ratio_eval::scripted::ScriptedHost;
use ratio_eval::tape::{
    RecordMode, RecordOptions, ReplayOptions, Resolver, ResumeOptions, Tape, TapeError, TapeHost,
    TapeSink,
};
use ratio_eval::{CancelToken, Limits, Outcome, Prepared};

const KEY: [u8; 32] = [7; 32];
const EMBED: &str = r#"
fn main() -> Int {
  let texts = list.map(list.range(0, 17), |i: Int| text.repeat("ab", i + 1))
  try {
    let vectors = model.embed(texts)
    list.len(vectors)
  } catch {
    _ => -1,
  }
}
"#;

struct Journal;
impl Resolver for Journal {}
impl TapeSink for Journal {
    fn append(&self, _: &str) -> Result<(), TapeError> {
        Ok(())
    }
}

fn evaluate(program: &Arc<Prepared>, host: &ScriptedHost, tape: &Arc<TapeHost>) -> String {
    host.load(program);
    let evaluation = ratio_eval::evaluate_with(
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
    match support::with_timeout(move || ratio_eval::block_on(evaluation)).outcome {
        Outcome::Returned(value) => ratio_eval::to_json_text(program, &value),
        Outcome::Raised(error) => panic!("{}: {:?}", error.kind(program), error.message()),
    }
}

fn event_body(line: &str) -> Option<&str> {
    line.strip_prefix("{\"seq\":")?
        .split_once(',')
        .map(|(_, body)| body)
}

fn failed_prefix(recorded: &str) -> String {
    let lines: Vec<_> = recorded.lines().collect();
    let admit = lines
        .iter()
        .position(|line| line.contains("\"ev\":\"admit\""))
        .expect("first batch admission");
    let admission = event_body(lines[admit]).expect("admission event");
    let (_, after_key) = admission.split_once("\"key\":\"").expect("admission key");
    let (key, _) = after_key.split_once('"').expect("end of admission key");
    let giveback = format!("\"ev\":\"complete\",\"key\":\"{key}\",\"actual\":{{}}}}");
    let wait = format!("\"ev\":\"wait\",\"key\":\"{key}\"}}");

    let mut prefix = lines[..admit].join("\n");
    let mut sequence = lines[..admit]
        .iter()
        .copied()
        .filter_map(event_body)
        .count();
    let mut append = |body: &str| {
        sequence += 1;
        write!(prefix, "\n{{\"seq\":{sequence},{body}").expect("write event");
    };
    // Both earlier attempts admitted the first batch and waited on the second.
    for _ in 0..2 {
        append(admission);
        append(&giveback);
        append(&wait);
    }
    let answer = lines
        .iter()
        .position(|line| line.starts_with("{\"e\":"))
        .expect("recorded embedding answer");
    for line in &lines[admit..answer] {
        let body = event_body(line).expect("scheduling event before the answer");
        if let Some((fields, _)) = body.split_once(",\"actual\":") {
            append(&format!("{fields},\"actual\":{{}}}}"));
        } else {
            append(body);
        }
    }

    let reply = lines[answer];
    let (request, _) = reply
        .split_once(",\"v\":")
        .or_else(|| reply.split_once(",\"b\":"))
        .expect("recorded answer body");
    write!(
        prefix,
        "\n{request},\"k\":\"unsupported\",\"x\":{{\"err\":\"unsupported\",\"msg\":\"embedding unavailable\"}}}}"
    )
    .expect("write failed answer");
    prefix
}

#[test]
fn repeated_wait_givebacks_do_not_consume_the_terminal_zero_charge() {
    let program = support::prepared(EMBED);
    let host = Arc::new(ScriptedHost::new("turn", Scope::session()));
    host.card(ModelCard {
        name: Arc::from("default"),
        location: Location::Local,
        card: Card {
            max_output: Some(200),
            window: Some(8000),
            local: true,
            ..Card::default()
        },
    });
    let inner = Arc::clone(&host) as Arc<dyn Host>;
    let recorded = Arc::new(TapeHost::record(
        Arc::clone(&inner),
        RecordOptions::new(KEY).expect("key"),
    ));
    assert_eq!(evaluate(&program, &host, &recorded), "17");
    let prefix = failed_prefix(&recorded.tape());
    let resumed = Arc::new(
        TapeHost::resume(
            Arc::clone(&inner),
            &prefix,
            ResumeOptions {
                redaction_key: KEY,
                mode: RecordMode::Default,
                since_start: Duration::ZERO,
                limit: None,
                permute: None,
            },
            Arc::new(Journal),
            Arc::new(Journal),
        )
        .expect("prefix verifies"),
    );
    assert_eq!(evaluate(&program, &host, &resumed), "-1");
    assert!(resumed.live());
    let joined = resumed.tape();
    let continuation = joined.strip_prefix(&prefix).expect("prefix retained");
    assert!(continuation.contains("\"ev\":\"resume\""));
    assert!(
        !continuation.contains("\"ev\":\"complete\""),
        "{continuation}"
    );

    let replay = Arc::new(
        TapeHost::replay(
            inner,
            &joined,
            ReplayOptions {
                redaction_key: Some(KEY),
                ..ReplayOptions::default()
            },
        )
        .expect("joined tape has no duplicate settlement"),
    );
    assert_eq!(evaluate(&program, &host, &replay), "-1");
    assert_eq!(replay.divergence(), None);
}

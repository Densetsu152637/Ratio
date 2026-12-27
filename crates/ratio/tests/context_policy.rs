//! An entry's section policy, from its declaration to the host (chapter 04, "Section policies";
//! chapter 10, "The `Host` trait"): what a host is sent, the message it assembles, and the two
//! knobs an overlay may set.

use std::sync::{Arc, Mutex};

use ratio::context_policy::{Blocks, ContextPolicy, Section};
use ratio::frame::{FrameOrigin, Scope};
use ratio::host::Host;
use ratio::interp::commitments::KeySet;
use ratio::overlay::{ApprovedOverlay, Overlay, OverlayError};
use ratio::tape::{
    RecordMode, RecordOptions, ReplayOptions, Resolver, ResumeOptions, Tape, TapeError, TapeHost,
    TapeSink,
};
use ratio::{
    CancelToken, Limits, Loader, MemoryRegistry, Outcome, PackageId, PackageName, Prepared,
    QualifiedName, RelPath, ScriptedHost, Source, Value, block_on,
};

const SOURCE: &str = r#"
meta { canary: "context-policy" }

tune(evolvable) MEMORY_TOKENS: Int in 0..=8000 = 2000
tune(evolvable) ORDER: [ContextPart] in [
  [manifest, memories, commitments, pins, turn],
  [turn, memories, manifest, commitments, pins],
] = [manifest, memories, commitments, pins, turn]

@task
pub harness task(task: TaskInput) -> Report
  with { context: main }
  context { order ORDER; manifest; memories <= MEMORY_TOKENS; commitments(task.keys); pins; turn }
{
  let conv = context.main()
  context.append_task(conv, task)
  { text: "appended", ok: true }
}
"#;

/// The same entry with no policy.
const NATIVE: &str = r#"
@task
pub harness task(task: TaskInput) -> Report
  with { context: main }
{
  let conv = context.main()
  context.append_task(conv, task)
  { text: "appended", ok: true }
}
"#;

type Message = Vec<(Section, String)>;
type Sent = Arc<Mutex<Vec<(ContextPolicy, Message)>>>;

fn program(source: &str) -> ratio::ir::Program {
    let package = PackageId::new(Source::User, PackageName::parse("app").unwrap());
    let entry = RelPath::parse("main.ratio").unwrap();
    let mut registry = MemoryRegistry::new();
    registry.set_entry(&package, entry.clone());
    registry.add_file(&package, entry, source.as_bytes().to_vec());
    let loaded = Loader::new(&registry, &MemoryRegistry::new())
        .load(&QualifiedName::parse("user:app").unwrap());
    let checked = ratio::check(&loaded);
    assert!(checked.is_clean(), "{:?}", checked.diagnostics);
    ratio::lower(&loaded, &checked).unwrap()
}

fn overlay(ir: &ratio::ir::Program, values: &str) -> Result<Overlay, OverlayError> {
    let document = format!(
        r#"{{"package":"user:app","base_closure_hash":"{}","values":{values}}}"#,
        ir.packages[0].closure_hash_hex(),
    );
    Overlay::load(ir, &document)
}

fn blocks() -> Blocks {
    Blocks {
        manifest: "MANIFEST".to_owned(),
        memories: vec!["m".repeat(1500), "n".repeat(400), "o".repeat(400)],
        commitments: vec!["auth.token_format: opaque".to_owned()],
        pins: Vec::new(),
        turn: "Fix the build.".to_owned(),
    }
}

/// A host that assembles each append's message from its policy, a byte counted as a token.
fn host(prepared: &Prepared, blocks: Blocks) -> (Arc<ScriptedHost>, Sent) {
    let sent = Sent::default();
    let seen = Arc::clone(&sent);
    let h = Arc::new(ScriptedHost::new("task", Scope::session()));
    h.op("context.main", Ok(Value::int(5)));
    h.operation_handler(move |_, op| {
        let policy = match ContextPolicy::from_operation(op)? {
            Ok(policy) => policy,
            Err(e) => return Some(Err(e)),
        };
        Some(
            policy
                .assemble(&blocks, |text| text.len() as u64)
                .map(|message| {
                    seen.lock().unwrap().push((policy, message));
                    Value::unit()
                }),
        )
    });
    h.load(prepared);
    let entry = prepared
        .loaded()
        .harnesses
        .iter()
        .find_map(|o| match o {
            FrameOrigin::Harness {
                package,
                entry_hash,
                key,
            } if key.ends_with("::task") => Some(FrameOrigin::Entry {
                package: Arc::clone(package),
                entry_hash: *entry_hash,
                key: Arc::clone(key),
            }),
            _ => None,
        })
        .expect("the entry");
    h.start_entry(entry);
    (h, sent)
}

fn task(p: &Prepared) -> Value {
    let key = p
        .enum_value(
            "KeyTarget",
            "Key",
            Some(Value::record(vec![("name", Value::text("auth.tokenFormat"))]).unwrap()),
        )
        .unwrap();
    Value::record(vec![
        ("brief", Value::text("Fix the build.")),
        ("title", Value::text("Build")),
        ("access", p.enum_value("Access", "read", None).unwrap()),
        ("follow_up", Value::bool(false)),
        ("keys", Value::list(vec![key]).unwrap()),
    ])
    .unwrap()
}

fn evaluation(
    p: &Arc<Prepared>,
    inner: &ScriptedHost,
    host: Arc<dyn Host>,
    overlay: Option<&ApprovedOverlay>,
) -> ratio::Evaluation {
    let entry = p.find("main.ratio", "task").unwrap();
    let (args, session) = (vec![task(p)], inner.session());
    match overlay {
        Some(overlay) => ratio::evaluate_with_overlay(
            Arc::clone(p),
            entry,
            args,
            Limits::default(),
            CancelToken::new(),
            &session,
            host,
            overlay,
        ),
        None => ratio::evaluate_with(
            Arc::clone(p),
            entry,
            args,
            Limits::default(),
            CancelToken::new(),
            &session,
            host,
        ),
    }
    .unwrap()
}

fn sections(message: &Message) -> Vec<&'static str> {
    message.iter().map(|(s, _)| s.name()).collect()
}

#[test]
fn a_turn_assembled_from_the_policy_holds_the_manifest() {
    let p = ratio::interp::prepare(&program(SOURCE)).unwrap();
    let (h, sent) = host(&p, blocks());
    let done = block_on(evaluation(&p, &h, h.clone(), None));
    assert!(matches!(done.outcome, Outcome::Returned(_)), "{done:?}");
    let sent = sent.lock().unwrap();
    let [(policy, message)] = sent.as_slice() else {
        panic!("one append: {sent:?}")
    };
    assert_eq!(policy.memory_tokens, Some(2000));
    assert_eq!(
        policy.commitments,
        KeySet::of([Arc::from("key:auth.token_format")]),
        "the task's keys, normalised"
    );
    assert_eq!(message[0], (Section::Manifest, "MANIFEST".to_owned()));
    // Nothing is pinned, so that section is left out; the third memory is over the cap.
    assert_eq!(
        sections(message),
        ["manifest", "memories", "commitments", "turn"]
    );
    assert!(message[1].1.contains('n') && !message[1].1.contains('o'));
}

#[test]
fn a_host_never_assembles_a_turn_without_the_manifest() {
    let p = ratio::interp::prepare(&program(SOURCE)).unwrap();
    let (h, sent) = host(
        &p,
        Blocks {
            manifest: String::new(),
            ..blocks()
        },
    );
    let done = block_on(evaluation(&p, &h, h.clone(), None));
    let Outcome::Raised(e) = &done.outcome else {
        panic!("{done:?}")
    };
    assert!(e.message().unwrap_or_default().contains("manifest"));
    assert!(sent.lock().unwrap().is_empty());
}

#[test]
fn an_overlay_sets_the_order_and_the_memory_cap() {
    let ir = program(SOURCE);
    let p = ratio::interp::prepare(&ir).unwrap();
    let chosen = overlay(
        &ir,
        r#"{"MEMORY_TOKENS":1500,"ORDER":["turn","memories","manifest","commitments","pins"]}"#,
    )
    .unwrap();
    let pin = chosen.pin();
    let approved = ApprovedOverlay::new(chosen, pin).unwrap();
    let (h, sent) = host(&p, blocks());
    let done = block_on(evaluation(&p, &h, h.clone(), Some(&approved)));
    assert!(matches!(done.outcome, Outcome::Returned(_)), "{done:?}");
    let sent = sent.lock().unwrap();
    let (policy, message) = &sent[0];
    assert_eq!(policy.memory_tokens, Some(1500));
    assert_eq!(
        sections(message),
        ["turn", "memories", "manifest", "commitments"]
    );
    assert!(!message[1].1.contains('n'), "only the first memory fits");

    // An overlay cannot drop the manifest: only the declared orders are admitted.
    for values in [
        r#"{"ORDER":["memories","commitments","pins","turn"]}"#,
        r#"{"MEMORY_TOKENS":9000}"#,
    ] {
        assert!(matches!(
            overlay(&ir, values),
            Err(OverlayError::OutsideRange(_))
        ));
    }
}

#[test]
fn a_host_that_assembles_no_policy_is_never_sent_one() {
    let p = ratio::interp::prepare(&program(SOURCE)).unwrap();
    let (h, sent) = host(&p, blocks());
    h.refuse_context_policy();
    let done = block_on(evaluation(&p, &h, h.clone(), None));
    let Outcome::Raised(e) = &done.outcome else {
        panic!("{done:?}")
    };
    assert!(e.message().unwrap_or_default().contains("section policy"));
    assert!(sent.lock().unwrap().is_empty());
    let asked = h.ops_seen();
    assert!(asked.iter().all(|(b, _)| b != "context.append_task"));

    // An entry without a policy asks it for the native message, as before.
    let p = ratio::interp::prepare(&program(NATIVE)).unwrap();
    let (h, _) = host(&p, blocks());
    h.refuse_context_policy();
    h.op("context.append_task", Ok(Value::unit()));
    let done = block_on(evaluation(&p, &h, h.clone(), None));
    assert!(matches!(done.outcome, Outcome::Returned(_)), "{done:?}");
    let asked = h.operations();
    let append = asked
        .iter()
        .find(|op| &*op.builtin == "context.append_task")
        .expect("the append");
    assert_eq!(append.args.len(), 2, "no argument is added");
    assert!(ContextPolicy::from_operation(append).is_none());
}

#[test]
fn an_append_with_a_policy_replays_from_its_tape() {
    let p = ratio::interp::prepare(&program(SOURCE)).unwrap();
    let (h, _) = host(&p, blocks());
    let recording = Arc::new(TapeHost::record(
        h.clone(),
        RecordOptions::new([7; 32]).unwrap(),
    ));
    let done = block_on(
        evaluation(&p, &h, recording.clone(), None)
            .with_tape(Arc::clone(&recording) as Arc<dyn Tape>),
    );
    assert!(matches!(done.outcome, Outcome::Returned(_)), "{done:?}");
    let (bare, sent) = host(&p, Blocks::default());
    let replay = Arc::new(
        TapeHost::replay(bare.clone(), &recording.tape(), ReplayOptions::default()).unwrap(),
    );
    let done = block_on(
        evaluation(&p, &bare, replay.clone(), None).with_tape(Arc::clone(&replay) as Arc<dyn Tape>),
    );
    assert!(matches!(done.outcome, Outcome::Returned(_)), "{done:?}");
    assert_eq!(replay.divergence(), None);
    assert!(sent.lock().unwrap().is_empty(), "the tape answers");
}

struct Sink;

impl TapeSink for Sink {
    fn append(&self, _: &str) -> Result<(), TapeError> {
        Ok(())
    }
}

struct Unused;

impl Resolver for Unused {}

/// A caught refusal of a section policy is on the tape, so it replays and resumes.
#[test]
fn a_caught_policy_refusal_replays_and_resumes() {
    let source = SOURCE.replace(
        "context.append_task(conv, task)\n",
        "try { context.append_task(conv, task) } catch e { log.info(\"refused\") }\n",
    );
    assert_ne!(source, SOURCE);
    let p = ratio::interp::prepare(&program(&source)).unwrap();
    let (h, _) = host(&p, blocks());
    h.refuse_context_policy();
    let tape = Arc::new(TapeHost::record(
        h.clone(),
        RecordOptions::new([7; 32]).expect("a key"),
    ));
    let done =
        block_on(evaluation(&p, &h, tape.clone(), None).with_tape(tape.clone() as Arc<dyn Tape>));
    assert!(matches!(done.outcome, Outcome::Returned(_)), "{done:?}");

    for offers in [false, true] {
        let (h, sent) = host(&p, blocks());
        if !offers {
            h.refuse_context_policy();
        }
        let replay = Arc::new(
            TapeHost::replay(h.clone(), &tape.tape(), ReplayOptions::default())
                .expect("a recording"),
        );
        let done =
            block_on(evaluation(&p, &h, replay.clone(), None).with_tape(replay as Arc<dyn Tape>));
        assert!(matches!(done.outcome, Outcome::Returned(_)), "{done:?}");
        assert!(sent.lock().unwrap().is_empty());

        let text = tape.tape();
        let prefix = text
            .lines()
            .take_while(|line| !line.starts_with("{\"end\":"))
            .collect::<Vec<_>>()
            .join("\n");
        let (h, sent) = host(&p, blocks());
        if !offers {
            h.refuse_context_policy();
        }
        let resume = Arc::new(
            TapeHost::resume(
                h.clone(),
                &prefix,
                ResumeOptions {
                    redaction_key: [7; 32],
                    mode: RecordMode::Default,
                    since_start: std::time::Duration::ZERO,
                    limit: None,
                    permute: None,
                },
                Arc::new(Sink),
                Arc::new(Unused),
            )
            .expect("a prefix"),
        );
        let done = block_on(
            evaluation(&p, &h, resume.clone(), None)
                .with_tape(Arc::clone(&resume) as Arc<dyn Tape>),
        );
        assert!(matches!(done.outcome, Outcome::Returned(_)), "{done:?}");
        assert_eq!(resume.divergence(), None);
        assert!(sent.lock().unwrap().is_empty());
    }
}

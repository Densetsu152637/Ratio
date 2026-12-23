use super::*;
use crate::Labels;
use crate::checker::HarnessCheck;
use crate::frame::Scope;
use crate::host::Usage;
use crate::ir::Program;
use crate::scripted::Scripted;
use crate::tape::RecordOptions;
const TAPE_KEY: [u8; 32] = [7; 32];
const SEED: [u8; 32] = [42; 32];
const SOURCE: &str = r"
state: { count: Int } = { count: 0 }
fn bump(amount: Int) -> Int {
  let next = state.update(|s| { count: s.count + amount })
  next.count
}
";

struct Fixture {
    program: Program,
    summary: HarnessCheck,
    package: usize,
}

impl Fixture {
    fn compile(source: &str) -> Self {
        let package = crate::PackageId::new(
            crate::Source::User,
            crate::PackageName::parse("app").unwrap(),
        );
        let main = crate::RelPath::parse("main.ratio").unwrap();
        let mut registry = crate::MemoryRegistry::new();
        registry.set_entry(&package, main.clone());
        registry.add_file(&package, main, source.as_bytes().to_vec());
        let builtin = crate::MemoryRegistry::new();
        let loaded = crate::Loader::new(&registry, &builtin)
            .load(&crate::QualifiedName::parse("user:app").unwrap());
        let mut checked = crate::check(&loaded);
        let summary = checked.harness_check(&loaded);
        assert!(summary.clean);
        let program = crate::lower(&loaded, &checked).unwrap();
        let package = program
            .packages
            .iter()
            .position(|package| package.name == "user:app")
            .unwrap();
        Self {
            program,
            summary,
            package,
        }
    }

    fn arm<'a>(&'a self, tape: &'a str) -> ReplayArm<'a> {
        ReplayArm {
            checked: Version {
                program: &self.program,
                summary: &self.summary,
                package: self.package,
            },
            tape,
        }
    }

    fn record(&self, inputs: &ReplayInputs<'_>, seed: [u8; 32]) -> String {
        let prepared = prepare(&self.program).unwrap();
        let entry = prepared
            .find_in("user:app", inputs.entry_path, inputs.entry_name)
            .unwrap();
        let host = TestingHost::new(
            &prepared,
            &inputs.session.root,
            inputs.session.scope.clone(),
            seed,
            TestFiles::None,
            false,
        );
        let mut reply = Scripted::text("scripted response", Labels::NONE);
        reply.usage = Some(Usage {
            input_tokens: 8,
            output_tokens: 3,
            cost: 0,
        });
        host.scripted().script(reply);
        let tape = Arc::new(TapeHost::record(
            Arc::new(host),
            RecordOptions::new(TAPE_KEY).unwrap().headless(true),
        ));
        let run = run_target(
            &prepared,
            entry,
            inputs.args.to_vec(),
            None,
            inputs.limits,
            inputs.session,
            Arc::clone(&tape),
            &CancelToken::new(),
        )
        .unwrap();
        assert!(matches!(run.outcome, Outcome::Returned(_)));
        tape.tape()
    }
}

fn session() -> Session {
    let mut scope = Scope::session();
    scope.attended = false;
    Session {
        root: Arc::from("turn"),
        scope,
    }
}

fn inputs<'a>(session: &'a Session, args: &'a [Value]) -> ReplayInputs<'a> {
    ReplayInputs {
        entry_path: "main.ratio",
        entry_name: "bump",
        args,
        session,
        limits: Limits::default(),
        redaction_key: TAPE_KEY,
    }
}

fn result_int(run: &RunMeasurement) -> Option<i64> {
    match &run.outcome {
        Outcome::Returned(value) => value.as_int(),
        Outcome::Raised(_) => None,
    }
}

#[test]
fn both_arms_and_repeated_pairs_start_from_fresh_state() {
    let baseline = Fixture::compile(SOURCE);
    let candidate = Fixture::compile(&SOURCE.replace("s.count + amount", "s.count + amount + 1"));
    let session = session();
    let args = [Value::int(4)];
    let inputs = inputs(&session, &args);
    let baseline_tape = baseline.record(&inputs, SEED);
    let candidate_tape = candidate.record(&inputs, SEED);

    for _ in 0..2 {
        let pair = replay_pair(
            baseline.arm(&baseline_tape),
            candidate.arm(&candidate_tape),
            None,
            &inputs,
        )
        .unwrap();
        assert_eq!(result_int(&pair.baseline), Some(4));
        assert_eq!(result_int(&pair.candidate), Some(5));
    }

    assert!(matches!(
        replay_pair(
            baseline.arm(&baseline_tape),
            candidate.arm(&baseline_tape),
            None,
            &inputs,
        ),
        Err(ReplayError::Tape(_))
    ));
}

#[test]
fn paired_model_effect_uses_the_recorded_reply_and_spend() {
    let baseline = Fixture::compile(SOURCE);
    let candidate = Fixture::compile(&SOURCE.replace(
        "  let next",
        "  let _ = model.generate(prompt { task \"hi\" }, opts: { model: \"local\" })\n  let next",
    ));
    let session = session();
    let args = [Value::int(4)];
    let inputs = inputs(&session, &args);
    let baseline_tape = baseline.record(&inputs, SEED);
    let candidate_tape = candidate.record(&inputs, SEED);

    let pair = replay_pair(
        baseline.arm(&baseline_tape),
        candidate.arm(&candidate_tape),
        None,
        &inputs,
    )
    .unwrap();
    assert_eq!(result_int(&pair.candidate), Some(4));
    assert_eq!(pair.baseline.tokens, 0);
    assert_eq!(pair.candidate.tokens, 11);
    assert!(pair.behavioral_diff.groups.iter().any(|group| {
        group
            .added
            .iter()
            .any(|change| change.text == "model.generate")
    }));
}

#[test]
fn differing_recording_seeds_cannot_form_a_pair() {
    let program = Fixture::compile(SOURCE);
    let session = session();
    let args = [Value::int(4)];
    let inputs = inputs(&session, &args);
    let first = program.record(&inputs, SEED);
    let second = program.record(&inputs, [5; 32]);

    assert!(matches!(
        replay_pair(program.arm(&first), program.arm(&second), None, &inputs),
        Err(ReplayError::SeedMismatch)
    ));
}

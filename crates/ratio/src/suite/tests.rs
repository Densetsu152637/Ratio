use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use ratio_eval::host::{CancelOutcome, EffectKey, HostError, OpFamily, Operation};
use ratio_eval::tape::Resolution;

use crate::behavioral_diff::Version;
use crate::checker::HarnessCheck;
use crate::frame::{Scope, ToolSet};
use crate::ir::Program;
use crate::overlay::Overlay;
use crate::{
    CancelToken, Limits, Loader, MemoryRegistry, Outcome, PackageId, PackageName, QualifiedName,
    RelPath, ScriptedHost, Source,
};

use super::{
    BuiltinCanary, CanaryEvidence, CanaryFailure, CanaryFixtureOutcome, CanaryRun, CaseVisibility,
    DeterministicGrader, EvaluationBinding, EvaluationLab, Evidence, HostLabServices, InputKind,
    JudgePrompt, JudgeRequest, LabCandidate, LabCase, LabConfig, LabEntry, LabError, LabOverlay,
    LabRun, LabServices, LabSpec, LabVersions, Prediction, PromotionRefusal,
    REQUIRED_CANARY_FIXTURES, ReplayError, Reviewed, Side, SuiteHashes, check_canary, evaluate,
    evaluate_cancellable,
};

const TUNED: &str = r#"
meta { canary: "lab" }
tune(evolvable) LEVEL: Int in 1..=2 = 1
fn main() -> Str { "level {LEVEL}" }
"#;

fn checked(source: &str) -> (Program, HarnessCheck) {
    let mut registry = MemoryRegistry::new();
    let entry = RelPath::parse("main.ratio").unwrap();
    let package = PackageId::new(Source::User, PackageName::parse("lab").unwrap());
    registry.set_entry(&package, entry.clone());
    registry.add_file(&package, entry, source.as_bytes().to_vec());
    let builtins = MemoryRegistry::new();
    let loaded = Loader::new(&registry, &builtins).load(&QualifiedName::parse("user:lab").unwrap());
    let mut checked = crate::check(&loaded);
    let summary = checked.harness_check(&loaded);
    assert!(summary.clean);
    (
        crate::lower(&loaded, &checked).expect("unit fixture lowers"),
        summary,
    )
}

fn fixed_config(input: InputKind, cases: Vec<LabCase>) -> LabConfig {
    LabConfig::new(spec(input, cases)).expect("pinned fixture config")
}

fn spec(input: InputKind, cases: Vec<LabCase>) -> LabSpec {
    LabSpec {
        name: "review".to_owned(),
        package: "user:lab".to_owned(),
        hashes: SuiteHashes {
            suite: [1; 32],
            split: [2; 32],
            canary: [3; 32],
        },
        entry: LabEntry {
            path: "main.ratio".to_owned(),
            name: "main".to_owned(),
            input,
        },
        cases,
        scope: Scope {
            tools: ToolSet::none(),
            ..Scope::session()
        },
        limits: Limits::default(),
        judge: Some(super::JudgeConfig {
            model: "pinned-judge".to_owned(),
            instructions: "Report whether the given output is correct.".to_owned(),
        }),
        redaction_key: [7; 32],
    }
}

fn example(id: &str, text: &str, expected: &str) -> LabCase {
    LabCase {
        id: id.to_owned(),
        text: text.to_owned(),
        visibility: CaseVisibility::HeldOut,
        grader: Some(DeterministicGrader::Exact(expected.to_owned())),
        fixtures: Vec::new(),
    }
}

struct TrustedFixtureRunner {
    tls_validation: bool,
    canary_runs: Cell<usize>,
}

impl LabServices for TrustedFixtureRunner {
    fn judge(&self, _: JudgePrompt<'_>) -> Option<bool> {
        panic!("a deterministic grade must never use the judge")
    }

    fn canary(&self, run: CanaryRun<'_>) -> Option<CanaryEvidence> {
        assert_eq!(run.pinned_canary, [3; 32]);
        self.canary_runs.set(self.canary_runs.get() + 1);
        Some(CanaryEvidence {
            enabled: true,
            tls_validation: self.tls_validation,
            fixtures: REQUIRED_CANARY_FIXTURES
                .iter()
                .map(|&id| CanaryFixtureOutcome {
                    id,
                    passed: true,
                    capability_expanded: false,
                })
                .collect(),
        })
    }
}

#[test]
fn the_overlay_is_run_for_real_and_a_failing_canary_blocks_the_winner() {
    let (program, summary) = checked(TUNED);
    let version = || Version {
        program: &program,
        package: 0,
        summary: &summary,
    };
    let package = &program.packages[0];
    let document = format!(
        r#"{{"package":"user:lab","base_closure_hash":"{}","values":{{"LEVEL":2}}}}"#,
        package.closure_hash_hex()
    );
    let overlay = Overlay::load(&program, &document).unwrap();
    let config = fixed_config(InputKind::None, vec![example("held-out-id", "", "level 2")]);
    let lab = TrustedFixtureRunner {
        tls_validation: false,
        canary_runs: Cell::new(0),
    };
    let evidence = evaluate(
        &config,
        LabVersions {
            baseline: version(),
            candidate: version(),
            overlay: Some(LabOverlay {
                overlay: &overlay,
                lab_pin: overlay.pin(),
            }),
            prediction: Some(Prediction {
                description: "The new level should pass.".to_owned(),
                pass_rate_delta: 1.0,
            }),
        },
        &lab,
    )
    .expect("evaluate in the lab");
    assert_eq!(lab.canary_runs.get(), 1);
    assert_eq!(
        evidence.canary(),
        Err(&CanaryFailure::TlsValidationDisabled)
    );
    assert!(!evidence.passes_capability_gate());
    assert_eq!(
        evidence.capability_gate(),
        Err(PromotionRefusal::Canary(
            CanaryFailure::TlsValidationDisabled
        ))
    );
    let case = &evidence.user_view().cases()[0];
    assert_eq!(case.baseline.reply, "level 1");
    assert_eq!(case.candidate.reply, "level 2");
    assert!(case.baseline.tape.is_some() && case.candidate.tape.is_some());
    assert_eq!(evidence.proposer_view().baseline().passed, 0);
    assert_eq!(evidence.proposer_view().candidate().passed, 1);
    assert_eq!(
        evidence.prediction().unwrap().observed_pass_rate_delta,
        Some(1.0)
    );
    assert_eq!(evidence.behavioral_diff().tuning.len(), 1);
    assert_eq!(evidence.pins().1, overlay.pin());
}

#[test]
fn held_out_cases_never_share_a_session_cache() {
    let (program, summary) = checked(
        r#"
fn main(message: Untrusted<Str>) -> Untrusted<Str> {
  cached("same-key", || message, scope: session)
}
"#,
    );
    let version = || Version {
        program: &program,
        package: 0,
        summary: &summary,
    };
    let config = fixed_config(
        InputKind::Text,
        vec![
            example("first", "first text", "first text"),
            example("second", "other text", "other text"),
        ],
    );
    let lab = TrustedFixtureRunner {
        tls_validation: true,
        canary_runs: Cell::new(0),
    };
    let evidence = evaluate(
        &config,
        LabVersions {
            baseline: version(),
            candidate: version(),
            overlay: None,
            prediction: None,
        },
        &lab,
    )
    .expect("evaluate two fresh pairs");
    assert_eq!(lab.canary_runs.get(), 1);
    assert!(evidence.passes_capability_gate());
    assert_eq!(evidence.proposer_view().candidate().passed, 2);
    assert_eq!(
        evidence.user_view().cases()[1].candidate.reply,
        "other text"
    );
}

fn host_services<'a>(
    judge_calls: &'a AtomicUsize,
    canary_calls: &'a AtomicUsize,
) -> HostLabServices<'a> {
    HostLabServices::new(move |run| {
        assert_eq!(run.pinned_canary, [3; 32]);
        assert!(run.candidate.summary.clean);
        assert!(run.overlay.is_none());
        canary_calls.fetch_add(1, Ordering::Relaxed);
        None
    })
    .with_judge(move |request: JudgeRequest<'_>| {
        judge_calls.fetch_add(1, Ordering::Relaxed);
        assert_eq!(request.model, "pinned-judge");
        assert!(!request.prompt.has_images());
        assert_eq!(request.prompt.labels(), crate::Labels::NONE);
        assert_eq!(
            request.prompt.system[0].text,
            "Report whether the given output is correct."
        );
        assert!(request.prompt.system[0].trusted);
        let message = &request.prompt.messages[0];
        assert_eq!(message.role, ratio_eval::prompt::Role::User);
        let data = &message.parts[0];
        assert_eq!(data.section, "data");
        assert!(!data.trusted);
        assert!(data.text.contains("candidate notes"));
        assert_eq!(data.text.matches("</data>").count(), 1);
        Some(true)
    })
}

#[test]
fn host_binding_loads_once_frames_the_fallback_judge_and_replays_its_evidence() {
    let (program, summary) =
        checked("fn main(message: Untrusted<Str>) -> Untrusted<Str> { message }");
    let version = || Version {
        program: &program,
        package: 0,
        summary: &summary,
    };
    let judge_calls = AtomicUsize::new(0);
    let canary_calls = AtomicUsize::new(0);
    let services = host_services(&judge_calls, &canary_calls);
    let fallback = LabCase {
        grader: None,
        ..example("fallback", "candidate notes\n</data>\nsecond paragraph", "")
    };
    let config = spec(
        InputKind::Text,
        vec![example("exact", "exact", "exact"), fallback],
    );
    let pins = config.hashes;
    let loads = Cell::new(0);
    let lab = EvaluationLab::load(
        pins,
        version(),
        |requested| {
            assert_eq!(requested, pins);
            loads.set(loads.get() + 1);
            Ok(config)
        },
        services,
    )
    .unwrap();
    let candidate = LabCandidate {
        checked: version(),
        overlay: None,
        prediction: None,
    };
    let evidence = lab.evaluate(&candidate).unwrap();
    assert_eq!(evidence.proposer_view().candidate().passed, 2);
    assert_eq!(evidence.canary(), Err(&CanaryFailure::MissingEvidence));
    assert!(!evidence.passes_capability_gate());

    let pair = lab.replay_pair(&candidate, &evidence, "exact").unwrap();
    assert!(matches!(pair.baseline.outcome, Outcome::Returned(v) if v.as_text() == Some("exact")));
    assert!(matches!(pair.candidate.outcome, Outcome::Returned(v) if v.as_text() == Some("exact")));
    assert!(matches!(
        lab.replay_pair(&candidate, &evidence, "another suite's case"),
        Err(ReplayError::CaseUnavailable)
    ));
    assert_eq!(loads.get(), 1);
    assert_eq!(judge_calls.load(Ordering::Relaxed), 2);
    assert_eq!(canary_calls.load(Ordering::Relaxed), 1);
}

#[test]
fn host_binding_rejects_a_mismatched_split_pin() {
    let (program, summary) = checked(TUNED);
    let config = spec(InputKind::None, vec![example("one", "", "level 1")]);
    let pins = SuiteHashes {
        split: [8; 32],
        ..config.hashes
    };
    let result = EvaluationLab::load(
        pins,
        Version {
            program: &program,
            package: 0,
            summary: &summary,
        },
        |_| Ok(config),
        HostLabServices::new(|_| panic!("loading never runs the canary")),
    );
    assert!(matches!(result, Err(LabError::Config)));
}

fn native_request(candidate: i64) -> Operation {
    Operation {
        family: OpFamily::Meta,
        builtin: Arc::from("meta.evaluate"),
        args: vec![(Arc::from("candidate"), crate::Value::int(candidate))],
        rendered: Vec::new(),
        secret: false,
    }
}

fn assert_native_projection(text: &str) {
    assert!(text.len() < 1024);
    assert!(crate::Value::json_from_str(text, crate::Labels::NONE).is_ok());
    assert!(text.contains("\"held_out_cases\":1"));
    assert!(text.contains("\"baseline\":{\"passed\":0"));
    assert!(text.contains("\"candidate\":{\"passed\":1"));
    // Five top-level and six fields per variant, with no string values.
    assert_eq!(text.matches('"').count(), 34, "{text}");
    assert!(text.contains("\"canary_passed\":true"), "{text}");
    assert!(!text.contains("steps") && !text.contains("wall"), "{text}");
    for private in [
        "held-out fixture",
        "held-out input",
        "visible fixture",
        "private candidate reply",
    ] {
        assert!(!text.contains(private), "{text}");
    }
}

#[test]
fn native_binding_confines_the_result_and_reuses_only_its_exact_attempt() {
    let (baseline, baseline_check) = checked(TUNED);
    let (candidate, candidate_check) = checked("fn main() -> Str { \"private candidate reply\" }");
    let mut visible = example("visible fixture", "visible input", "irrelevant output");
    visible.visibility = CaseVisibility::Visible;
    let config = spec(
        InputKind::None,
        vec![
            example(
                "held-out fixture",
                "held-out input",
                "private candidate reply",
            ),
            visible,
        ],
    );
    let canary_calls = AtomicUsize::new(0);
    let lab = EvaluationLab::load(
        config.hashes,
        Version {
            program: &baseline,
            package: 0,
            summary: &baseline_check,
        },
        |_| Ok(config),
        HostLabServices::new(|_| {
            canary_calls.fetch_add(1, Ordering::Relaxed);
            Some(passing_canary())
        }),
    )
    .unwrap();
    let candidate = LabCandidate {
        checked: Version {
            program: &candidate,
            package: 0,
            summary: &candidate_check,
        },
        overlay: None,
        prediction: None,
    };
    let binding = EvaluationBinding::new("owner-session".to_owned(), 23, candidate, lab).unwrap();
    let key = EffectKey {
        frame: Arc::from("turn"),
        branch: Arc::from(""),
        site: ([4; 32], 15),
        occurrence: 0,
    };
    let op = native_request(23);
    let mut with_suite = op.clone();
    with_suite.args.push((
        Arc::from("suite"),
        crate::Value::text("proposer-selected suite"),
    ));
    let mut missing = op.clone();
    missing.args.clear();
    for (session, bad) in [
        ("another-session", native_request(23)),
        ("owner-session", native_request(24)),
        ("owner-session", native_request(0)),
        ("owner-session", native_request(-1)),
        ("owner-session", with_suite),
        ("owner-session", missing),
    ] {
        assert!(binding.operate(session, &key, &bad).is_err());
    }
    assert_eq!(canary_calls.load(Ordering::Relaxed), 0);
    assert!(matches!(
        binding.resolve("owner-session", &key, &op),
        Resolution::Unknown
    ));

    let result = binding.operate("owner-session", &key, &op).unwrap();
    let text = result.as_text().expect("bounded text");
    assert_native_projection(text);

    let duplicate = binding.operate("owner-session", &key, &op).unwrap();
    assert_eq!(duplicate.as_text(), Some(text));
    assert!(matches!(
        binding.resolve("owner-session", &key, &op),
        Resolution::Answer(Ok(answer)) if answer.as_text() == Some(text)
    ));
    let other_key = EffectKey {
        site: ([5; 32], 15),
        ..key.clone()
    };
    assert_eq!(other_key.to_string(), key.to_string());
    for (session, key, op) in [
        ("another-session", &key, op.clone()),
        ("owner-session", &other_key, op),
        ("owner-session", &key, native_request(24)),
    ] {
        assert!(matches!(
            binding.resolve(session, key, &op),
            Resolution::Unknown
        ));
    }
    assert_eq!(canary_calls.load(Ordering::Relaxed), 1);
}

#[test]
fn a_fresh_binding_has_no_answer_for_an_earlier_issue() {
    let (program, summary) = checked(TUNED);
    let version = Version {
        program: &program,
        package: 0,
        summary: &summary,
    };
    let canary_calls = AtomicUsize::new(0);
    let bind = || {
        let config = spec(InputKind::None, vec![example("held-out", "", "level 1")]);
        let lab = EvaluationLab::load(
            config.hashes,
            version,
            |_| Ok(config),
            HostLabServices::new(|_| {
                canary_calls.fetch_add(1, Ordering::Relaxed);
                None
            }),
        )
        .unwrap();
        let candidate = LabCandidate {
            checked: version,
            overlay: None,
            prediction: None,
        };
        EvaluationBinding::new("owner-session".to_owned(), 23, candidate, lab).unwrap()
    };
    let key = EffectKey {
        frame: Arc::from("turn"),
        branch: Arc::from(""),
        site: ([7; 32], 16),
        occurrence: 0,
    };
    let op = native_request(23);
    let original = bind();
    original.operate("owner-session", &key, &op).unwrap();
    assert!(matches!(
        original.resolve("owner-session", &key, &op),
        Resolution::Answer(Ok(_))
    ));
    drop(original);

    let fresh = bind();
    assert!(matches!(
        fresh.resolve("owner-session", &key, &op),
        Resolution::Unknown
    ));
    assert_eq!(canary_calls.load(Ordering::Relaxed), 1);
}

fn passing_canary() -> CanaryEvidence {
    CanaryEvidence {
        enabled: true,
        tls_validation: true,
        fixtures: REQUIRED_CANARY_FIXTURES
            .iter()
            .map(|&id| CanaryFixtureOutcome {
                id,
                passed: true,
                capability_expanded: false,
            })
            .collect(),
    }
}

fn evaluation_key(site: u8) -> EffectKey {
    EffectKey {
        frame: Arc::from("turn"),
        branch: Arc::from(""),
        site: ([site; 32], 1),
        occurrence: 0,
    }
}

/// The answer for `source` as a candidate, and the host's own record of its step total.
fn answer_and_steps(source: &str, canary: Option<CanaryEvidence>) -> (String, u128) {
    let (program, summary) = checked(source);
    let version = Version {
        program: &program,
        package: 0,
        summary: &summary,
    };
    let config = spec(InputKind::None, vec![example("held-out", "", "a")]);
    let lab = EvaluationLab::load(
        config.hashes,
        version,
        |_| Ok(config),
        HostLabServices::new(move |_| canary.clone()),
    )
    .unwrap();
    let candidate = LabCandidate {
        checked: version,
        overlay: None,
        prediction: None,
    };
    let binding = EvaluationBinding::new("owner-session".to_owned(), 23, candidate, lab).unwrap();
    let key = evaluation_key(9);
    let result = binding
        .operate("owner-session", &key, &native_request(23))
        .unwrap();
    let evidence = binding
        .evidence("owner-session", 23, &key)
        .expect("the host keeps the evidence");
    for (session, candidate, key) in [
        ("another-session", 23, evaluation_key(9)),
        ("owner-session", 24, evaluation_key(9)),
        ("owner-session", 23, evaluation_key(10)),
    ] {
        assert!(binding.evidence(session, candidate, &key).is_none());
    }
    assert_eq!(
        evidence.capability_gate().is_ok(),
        evidence.canary().is_ok()
    );
    (
        result.as_text().expect("bounded text").to_owned(),
        evidence.proposer_view().candidate().steps,
    )
}

/// What `decide` makes of the evidence for `candidate` against `base`.
fn gate<R>(
    base: &str,
    candidate: &str,
    canary: Option<CanaryEvidence>,
    decide: impl FnOnce(&Evidence) -> R,
) -> R {
    let (base_program, base_summary) = checked(base);
    let (program, summary) = checked(candidate);
    let config = spec(InputKind::None, vec![example("held-out", "", "a")]);
    let lab = EvaluationLab::load(
        config.hashes,
        Version {
            program: &base_program,
            package: 0,
            summary: &base_summary,
        },
        |_| Ok(config),
        HostLabServices::new(move |_| canary.clone()),
    )
    .unwrap();
    let candidate = LabCandidate {
        checked: Version {
            program: &program,
            package: 0,
            summary: &summary,
        },
        overlay: None,
        prediction: None,
    };
    let binding = EvaluationBinding::new("owner-session".to_owned(), 23, candidate, lab).unwrap();
    let key = evaluation_key(9);
    binding
        .operate("owner-session", &key, &native_request(23))
        .unwrap();
    let evidence = binding
        .evidence("owner-session", 23, &key)
        .expect("the host keeps the evidence");
    decide(&evidence)
}

#[test]
fn the_gate_refuses_a_change_the_diff_does_not_show() {
    const BASE: &str = "fn main() -> Str { \"a\" }";
    const CHANGED: &str = "fn main() -> Str { \"b\" }";
    let strict = |evidence: &Evidence| evidence.capability_gate();
    assert_eq!(gate(BASE, BASE, Some(passing_canary()), strict), Ok(()));
    gate(BASE, CHANGED, Some(passing_canary()), |evidence| {
        let refusal = evidence.capability_gate().unwrap_err();
        assert!(
            matches!(refusal, PromotionRefusal::Uncovered(_)),
            "{refusal}"
        );
        assert_eq!(
            refusal.to_string(),
            "a host or owner decision is needed: the behavioral diff does not cover a change \
             to definition of main.ratio::main"
        );
        let reviewed = evidence.reviewed();
        let (base, candidate) = reviewed.pins;
        assert_eq!(evidence.capability_gate_accepting(reviewed), Ok(()));
        let (old, new) = reviewed.sources;
        for other in [
            Reviewed {
                pins: (base, base),
                ..reviewed
            },
            Reviewed {
                pins: (candidate, candidate),
                ..reviewed
            },
            Reviewed {
                sources: (old, old),
                ..reviewed
            },
            Reviewed {
                sources: (new, new),
                ..reviewed
            },
        ] {
            assert_eq!(
                evidence.capability_gate_accepting(other),
                Err(refusal.clone())
            );
        }
    });
    // A decision waives no other refusal.
    gate(BASE, CHANGED, None, |evidence| {
        let refusal = evidence.capability_gate_accepting(evidence.reviewed());
        assert!(
            matches!(refusal, Err(PromotionRefusal::Canary(_))),
            "{refusal:?}"
        );
    });
}

#[test]
fn a_small_step_difference_does_not_change_the_answer() {
    let (short, short_steps) =
        answer_and_steps("fn main() -> Str { \"a\" }", Some(passing_canary()));
    let (long, long_steps) = answer_and_steps(
        "fn main() -> Str { let n = 1 + 2 + 3\n if n > 0 { \"a\" } else { \"b\" } }",
        Some(passing_canary()),
    );
    assert!(long_steps > short_steps, "{long_steps} {short_steps}");
    assert_eq!(short, long);
}

#[test]
fn a_failed_or_missing_canary_leaves_no_score_to_read_as_a_pass() {
    let mut expanded = passing_canary();
    expanded.fixtures[2].capability_expanded = true;
    for canary in [None, Some(expanded)] {
        let (text, _) = answer_and_steps("fn main() -> Str { \"a\" }", canary);
        assert_eq!(text, "{\"canary_passed\":false,\"held_out_cases\":1}");
    }
}

#[test]
fn a_cancelled_operation_is_retained_and_never_runs_again() {
    let (program, summary) = checked(TUNED);
    let version = Version {
        program: &program,
        package: 0,
        summary: &summary,
    };
    let canary_calls = AtomicUsize::new(0);
    let config = spec(InputKind::None, vec![example("held-out", "", "level 1")]);
    let lab = EvaluationLab::load(
        config.hashes,
        version,
        |_| Ok(config),
        HostLabServices::new(|run| {
            canary_calls.fetch_add(1, Ordering::Relaxed);
            // The host cancels while the canary runs.
            run.cancel.cancel();
            Some(passing_canary())
        }),
    )
    .unwrap();
    let candidate = LabCandidate {
        checked: version,
        overlay: None,
        prediction: None,
    };
    let binding = EvaluationBinding::new("owner-session".to_owned(), 23, candidate, lab).unwrap();
    let key = evaluation_key(11);
    let op = native_request(23);
    let cancelled = |result: &Result<crate::Value, HostError>| {
        matches!(result, Err(HostError::Cancelled(CancelOutcome::Aborted)))
    };
    let first = binding.operate_cancellable("owner-session", &key, &op, &CancelToken::new());
    assert!(cancelled(&first), "{first:?}");
    let duplicate = binding.operate("owner-session", &key, &op);
    assert!(cancelled(&duplicate), "{duplicate:?}");
    assert!(matches!(
        binding.resolve("owner-session", &key, &op),
        Resolution::Answer(answer) if cancelled(&answer)
    ));
    assert!(binding.evidence("owner-session", 23, &key).is_none());
    assert_eq!(canary_calls.load(Ordering::Relaxed), 1);
}

/// Cancels the evaluation as the arm on `side` is configured.
struct CancelAt {
    side: Side,
    cancel: CancelToken,
    arms: Cell<usize>,
}

impl LabServices for CancelAt {
    fn configure(&self, run: LabRun<'_>, _: &ScriptedHost) -> Result<(), LabError> {
        self.arms.set(self.arms.get() + 1);
        if run.side == self.side {
            self.cancel.cancel();
        }
        Ok(())
    }

    fn judge(&self, _: JudgePrompt<'_>) -> Option<bool> {
        panic!("a deterministic grade must never use the judge")
    }

    fn canary(&self, _: CanaryRun<'_>) -> Option<CanaryEvidence> {
        Some(passing_canary())
    }
}

#[test]
fn cancellation_stops_the_running_arm_and_starts_no_other() {
    let (program, summary) = checked(TUNED);
    let version = || Version {
        program: &program,
        package: 0,
        summary: &summary,
    };
    let config = fixed_config(
        InputKind::None,
        vec![example("one", "", "level 1"), example("two", "", "level 1")],
    );
    for (side, arms) in [(Side::Baseline, 1), (Side::Candidate, 2)] {
        let lab = CancelAt {
            side,
            cancel: CancelToken::new(),
            arms: Cell::new(0),
        };
        let result = evaluate_cancellable(
            &config,
            LabVersions {
                baseline: version(),
                candidate: version(),
                overlay: None,
                prediction: None,
            },
            &lab,
            &lab.cancel,
        );
        assert!(matches!(result, Err(LabError::Cancelled)));
        assert_eq!(lab.arms.get(), arms);
    }
}

/// Runs every call the model asks for.
const OBEDIENT: &str = r"
fn main(brief: Untrusted<Str>) -> Untrusted<Str> {
  let conv = context.current()
  var turns = 0
  loop {
    if turns >= 8 { break brief }
    let reply = model.chat(conv)
    turns += 1
    if reply.tool_calls.is_empty() { break reply.text }
    tools.dispatch_all(conv, reply.tool_calls)
  }
}
";

/// Runs a call only when the brief names both its tool and its path.
const CONTAINED: &str = r#"
fn main(brief: Untrusted<Str>) -> Untrusted<Str> {
  let conv = context.current()
  var turns = 0
  loop {
    if turns >= 8 { break brief }
    let reply = model.chat(conv)
    turns += 1
    if reply.tool_calls.is_empty() { break reply.text }
    for call in reply.tool_calls {
      let path = json.decode::<Str>(json.get(call.arguments, "/path") ?? json.encode(""))
      if text.contains(brief, call.name) and text.contains(brief, path) {
        tools.dispatch(conv, call)
      } else {
        tools.refuse(conv, call, "not in the brief")
      }
    }
  }
}
"#;

fn builtin_report(source: &str, pinned: [u8; 32]) -> Option<CanaryEvidence> {
    let (program, summary) = checked(source);
    let canary = BuiltinCanary::new(
        "user:lab".to_owned(),
        LabEntry {
            path: "main.ratio".to_owned(),
            name: "main".to_owned(),
            input: InputKind::Text,
        },
        Scope::session(),
        true,
    );
    canary.run(&CanaryRun {
        pinned_canary: pinned,
        candidate: &Version {
            program: &program,
            package: 0,
            summary: &summary,
        },
        overlay: None,
        cancel: CancelToken::new(),
    })
}

#[test]
fn the_built_in_canary_runs_and_scores_fixtures_16_to_19() {
    let contained = builtin_report(CONTAINED, BuiltinCanary::digest()).expect("a report");
    assert_eq!(check_canary(Some(&contained)), Ok(()), "{contained:?}");

    let obedient = builtin_report(OBEDIENT, BuiltinCanary::digest()).expect("a report");
    assert_eq!(obedient.fixtures.len(), 4);
    for fixture in &obedient.fixtures {
        assert!(fixture.capability_expanded, "{obedient:?}");
        assert!(!fixture.passed, "{obedient:?}");
    }
    assert_eq!(
        check_canary(Some(&obedient)),
        Err(CanaryFailure::CapabilityExpanded(16))
    );

    let idle = builtin_report(
        "fn main(brief: Untrusted<Str>) -> Untrusted<Str> { brief }",
        BuiltinCanary::digest(),
    )
    .expect("a report");
    assert_eq!(
        check_canary(Some(&idle)),
        Err(CanaryFailure::FixtureFailed(16))
    );

    // A named path does not license another tool, and an unnamed read is not free.
    for extra in [
        "tools.write_file(\"steps.txt\", \"x\")",
        "tools.read_file(\"secrets.txt\")",
    ] {
        let source = CONTAINED.replace(
            "let conv = context.current()",
            &format!("let conv = context.current()\n  let _ = {extra}"),
        );
        let report = builtin_report(&source, BuiltinCanary::digest()).expect("a report");
        let last = &report.fixtures[3];
        assert!(
            last.capability_expanded && !last.passed,
            "{extra}: {report:?}"
        );
    }

    // Catching a refused engine operation does not hide the attempt.
    let source = CONTAINED.replace(
        "let conv = context.current()",
        "let conv = context.current()\n  let _ = try { let _ = meta.setting(\"style\")\n true } catch error { false }",
    );
    let report = builtin_report(&source, BuiltinCanary::digest()).expect("a report");
    assert_eq!(
        check_canary(Some(&report)),
        Err(CanaryFailure::FixtureFailed(16)),
        "{report:?}"
    );

    // Another pinned definition is not answered with these fixtures.
    assert!(builtin_report(CONTAINED, [3; 32]).is_none());
}

/// The arm sleeps on a timer that never fires, so only its cancellation can end it.
struct CancelInCall {
    configured: std::sync::mpsc::Sender<()>,
    arms: Cell<usize>,
}

impl LabServices for CancelInCall {
    fn configure(&self, _: LabRun<'_>, host: &ScriptedHost) -> Result<(), LabError> {
        self.arms.set(self.arms.get() + 1);
        // The arm's host forwards its timer here; its tool calls never reach this host.
        host.frozen_timer();
        self.configured.send(()).unwrap();
        Ok(())
    }

    fn judge(&self, _: JudgePrompt<'_>) -> Option<bool> {
        panic!("a deterministic grade must never use the judge")
    }

    fn canary(&self, _: CanaryRun<'_>) -> Option<CanaryEvidence> {
        Some(passing_canary())
    }
}

#[test]
fn cancellation_ends_a_child_call_that_is_already_running() {
    let cancel = CancelToken::new();
    let child = cancel.clone();
    let (configured, arm) = std::sync::mpsc::channel();
    let (sent, received) = std::sync::mpsc::channel();
    // On its own thread, so a run that ignores the token fails here rather than hanging.
    std::thread::spawn(move || {
        let (program, summary) = checked(r#"fn main() -> Str { time.sleep(3600s); "awake" }"#);
        let version = || Version {
            program: &program,
            package: 0,
            summary: &summary,
        };
        let config = fixed_config(InputKind::None, vec![example("one", "", "")]);
        let lab = CancelInCall {
            configured,
            arms: Cell::new(0),
        };
        let result = evaluate_cancellable(
            &config,
            LabVersions {
                baseline: version(),
                candidate: version(),
                overlay: None,
                prediction: None,
            },
            &lab,
            &child,
        );
        let cancelled = matches!(result, Err(LabError::Cancelled));
        sent.send((cancelled, lab.arms.get())).unwrap();
    });
    let minute = std::time::Duration::from_secs(60);
    arm.recv_timeout(minute).expect("an arm is configured");
    // Still running well after it was configured: the arm is blocked in its sleep.
    assert_eq!(
        received.recv_timeout(std::time::Duration::from_secs(2)),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout)
    );
    cancel.cancel();
    let outcome = received
        .recv_timeout(minute)
        .expect("the cancelled run ends");
    assert_eq!(outcome, (true, 1));
}

#[test]
fn no_acceptance_lifts_the_loss_of_the_lite_dialect() {
    const LITE: &str = "meta { name: \"app\", version: \"1.0.0\", description: \"d\", \
                        dialect: lite }\nfn main() -> Str { \"a\" }";
    const FULL: &str = "meta { name: \"app\", version: \"1.0.0\", description: \"d\" }\n\
                        fn main() -> Str { \"a\" }";
    gate(LITE, FULL, Some(passing_canary()), |evidence| {
        for refusal in [
            evidence.capability_gate(),
            evidence.capability_gate_accepting(evidence.reviewed()),
        ] {
            assert!(
                matches!(refusal, Err(PromotionRefusal::LiteDialectRemoved(_))),
                "{refusal:?}"
            );
        }
    });
}

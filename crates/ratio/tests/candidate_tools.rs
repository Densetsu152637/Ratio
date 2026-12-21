//! R-HL/S3 candidate review and host boundaries.

use std::collections::BTreeSet;
use std::sync::Arc;

use ratio::behavioral_diff::Version;
use ratio::candidate::{CandidateError, CandidateId, CandidateStatus, CandidateStore, HeldOutAggregates, Rationale};
use ratio::candidate::ops::{CheckedBase, OperationContext, PatchContext};
use ratio::candidate::session::{CandidateAuthority, CandidateSession};
use ratio::checker::HarnessCheck;
use ratio::ir::Program;
use ratio::{
    CancelToken, Limits, Loader, MemoryRegistry, Outcome, PackageId, PackageName, QualifiedName,
    RelPath, ScriptedHost, Source, block_on,
};

const BASE: &str = include_str!("fixtures/candidate_base.ratio");
const HYPOTHESIS: &str = "**kept as plain text**";
const PREDICTED: &str = "At least 8 of 10 held-out cases pass.";

fn registry(source: &str) -> MemoryRegistry {
    let package = PackageId::new(Source::User, PackageName::parse("app").unwrap());
    let path = RelPath::parse("main.ratio").unwrap();
    let mut registry = MemoryRegistry::new();
    registry.set_entry(&package, path.clone());
    registry.add_file(&package, path, source.as_bytes().to_vec());
    registry
}

fn compile(registry: &MemoryRegistry) -> (Program, HarnessCheck) {
    let loaded = Loader::new(registry, &MemoryRegistry::new())
        .load(&QualifiedName::parse("user:app").unwrap());
    let mut checked = ratio::check(&loaded);
    let summary = checked.harness_check(&loaded);
    assert!(summary.clean, "{:?}", checked.diagnostics);
    (ratio::lower(&loaded, &checked).unwrap(), summary)
}

fn published_value(program: &Program, host: &Arc<ScriptedHost>) -> i64 {
    let prepared = ratio::prepare(program).unwrap();
    let entry = prepared.find("main.ratio", "worker").unwrap();
    let run = ratio::evaluate_with(
        prepared,
        entry,
        Vec::new(),
        Limits::default(),
        CancelToken::new(),
        &host.session(),
        Arc::clone(host) as Arc<dyn ratio::host::Host>,
    )
    .unwrap();
    let outcome = block_on(run).outcome;
    let Outcome::Returned(value) = outcome else { panic!("{outcome:?}") };
    value.as_int().unwrap()
}

fn propose_overlay(
    store: &mut CandidateStore,
    program: &Program,
    summary: &HarnessCheck,
) -> ratio::candidate::CandidateId {
    let version = Version { program, package: 0, summary };
    let document = format!(
        r#"{{"package":"user:app","base_closure_hash":"{}","values":{{"STEPS":17}}}}"#,
        program.packages[0].closure_hash_hex(),
    );
    let rationale = Rationale::new(HYPOTHESIS, PREDICTED).unwrap();
    store.propose_overlay(version, &document, rationale).unwrap()
}

#[test]
fn s3_b_untrusted_render_preserves_literal_text_and_leaves_published_pin_alone() {
    let registry = registry(BASE);
    let (program, summary) = compile(&registry);
    let host = Arc::new(ScriptedHost::new("turn", ratio::frame::Scope::session()));
    let published = program.packages[0].closure_hash;
    assert_eq!(published_value(&program, &host), 12);

    let mut store = CandidateStore::default();
    let id = propose_overlay(&mut store, &program, &summary);
    let candidate = store.review(id).unwrap();
    let rationale = candidate.rationale();
    assert_eq!(rationale.hypothesis().text, HYPOTHESIS);
    assert!(rationale.hypothesis().untrusted);
    assert_eq!(rationale.predicted_effect().text, PREDICTED);
    assert!(rationale.predicted_effect().untrusted);
    assert_eq!(candidate.diff().tuning[0].after.text, "17");
    assert_plain_review(candidate);

    let (still_published, _) = compile(&registry);
    assert_eq!(still_published.packages[0].closure_hash, published);
    assert_eq!(published_value(&still_published, &host), 12);
}

#[test]
fn s3_c_candidate_status_returns_only_held_out_aggregates() {
    let (program, summary) = compile(&registry(BASE));
    let mut store = CandidateStore::default();
    let id = propose_overlay(&mut store, &program, &summary);
    assert!(matches!(store.candidate_status(id), Some(CandidateStatus::Pending)));

    store.record_held_out(id, HeldOutAggregates { cases: 10, passing: 8 }).unwrap();
    let Some(CandidateStatus::Evaluated(HeldOutAggregates { cases, passing })) =
        store.candidate_status(id)
    else {
        panic!("candidate status must be projected as held-out aggregates")
    };
    assert_eq!((cases, passing), (10, 8));
}

#[test]
fn s3_a_patch_rules_refuse_four_protected_changes() {
    use ratio::interp::trusted_patch::{PatchOp, Proposal};

    let registry = registry(BASE);
    let builtin = MemoryRegistry::new();
    let base_pin = compile(&registry).0.packages[0].closure_hash;
    let mut store = CandidateStore::default();
    let proposals = [
        (
            "fn work",
            r#"fn work() -> Str { trust("proposed text", because: "candidate") }"#,
        ),
        ("fn work", "import std:helper\nfn work() -> Str { \"published\" }"),
        (
            "harness worker",
            "harness worker() -> Int with { budget: { tokens: 100 } } { STEPS }",
        ),
        ("fn preserved", "@invariant fn preserved() -> Int { 9 }"),
    ];
    for (at, replace) in proposals {
        let ops = [PatchOp { at, replace }];
        let proposal = Proposal { name: "user:app", base_version: "1.0.0", ops: &ops };
        let rationale = Rationale::new(HYPOTHESIS, PREDICTED).unwrap();
        let result = store.propose_patch(
            &registry, &builtin, &proposal, &BTreeSet::new(), |_| true, rationale,
        );
        assert!(matches!(result, Err(CandidateError::Patch(_))), "{at}: {result:?}");
        assert_eq!(compile(&registry).0.packages[0].closure_hash, base_pin);
    }
}

struct TestAuthority {
    registry: Arc<MemoryRegistry>,
    builtin: MemoryRegistry,
    prepared: Arc<ratio::Prepared>,
    base: Program,
    summary: HarnessCheck,
    allowed_models: BTreeSet<String>,
}

impl CandidateAuthority for TestAuthority {
    fn context(&self, frame: &ratio::frame::FrameCtx) -> Option<OperationContext<'_>> {
        // This host starts only the fixture entry at this recorded session path.
        if &*frame.path != "turn" {
            return None;
        }
        let name = "user:app";
        Some(OperationContext {
            prepared: &self.prepared,
            base: Some(CheckedBase {
                name,
                version: Version { program: &self.base, package: 0, summary: &self.summary },
            }),
            patch: Some(PatchContext {
                name,
                base_version: "1.0.0",
                registry: self.registry.as_ref(),
                builtin: &self.builtin,
                allowed_models: &self.allowed_models,
                canary: &|_| true,
            }),
        })
    }
}

#[test]
fn every_s3_tool_is_candidate_only_through_the_scripted_host() {
    let live = Arc::new(registry(BASE));
    let (base, summary) = compile(&live);
    let base_pin = base.packages[0].closure_hash;
    let (driver, _) = compile(&registry(include_str!("fixtures/candidate_driver.ratio")));
    let prepared = ratio::prepare(&driver).unwrap();
    let session = Arc::new(CandidateSession::new(TestAuthority {
        registry: Arc::clone(&live),
        builtin: MemoryRegistry::new(),
        prepared: Arc::clone(&prepared),
        base,
        summary,
        allowed_models: BTreeSet::new(),
    }));
    let host = Arc::new(ScriptedHost::new("turn", ratio::frame::Scope::session()));
    let dispatcher = Arc::clone(&session);
    host.operation_handler(move |frame, op| dispatcher.operate(frame, op));

    let run_and_check_live = |entry: &str, args: Vec<ratio::Value>| {
        let result = run_candidate_driver(&prepared, &host, entry, args);
        let (still_published, _) = compile(&live);
        assert_eq!(still_published.packages[0].closure_hash, base_pin, "{entry}");
        assert_eq!(published_value(&still_published, &host), 12, "{entry}");
        result
    };

    let _ = run_and_check_live("harness_knobs", vec![]);
    let overlay = run_and_check_live("propose_overlay", vec![]).as_int().unwrap();
    let tool = run_and_check_live("propose_tool", vec![]).as_int().unwrap();
    let patch = run_and_check_live("propose_patch", vec![]).as_int().unwrap();
    let ids = [overlay, tool, patch];
    assert_eq!(ids.into_iter().collect::<BTreeSet<_>>().len(), 3);
    let pending = run_and_check_live("candidate_status", vec![ratio::Value::int(overlay)]);
    assert_eq!(ratio::interp::to_json_text(&prepared, &pending), r#"{"status":"pending"}"#);

    for (id, field) in ids.into_iter().zip(["overlay", "tool", "patch"]) {
        let stored = session.review(CandidateId(u64::try_from(id).unwrap())).unwrap().unwrap();
        if field == "tool" {
            let mut rendered = String::new();
            ratio::candidate::render::write_candidate(&mut rendered, &stored).unwrap();
            assert!(rendered.contains("ratio__candidate_tool__label"), "{rendered}");
        } else {
            assert_plain_review(&stored);
        }
    }
    session.record_held_out(
        CandidateId(u64::try_from(overlay).unwrap()),
        HeldOutAggregates { cases: 10, passing: 8 },
    ).unwrap();
    let status = run_and_check_live("candidate_status", vec![ratio::Value::int(overlay)]);
    let json = ratio::interp::to_json_text(&prepared, &status);
    assert_eq!(json, r#"{"status":"evaluated","cases":10,"passing":8}"#);

    let operations = host.operations();
    assert_eq!(
        operations.iter().map(|op| &*op.builtin).collect::<Vec<_>>(),
        [
            "meta.harness_knobs",
            "meta.propose_overlay",
            "meta.propose_tool",
            "meta.propose_patch",
            "meta.candidate_status",
            "meta.candidate_status",
        ],
    );
}

fn run_candidate_driver(
    prepared: &Arc<ratio::Prepared>,
    host: &Arc<ScriptedHost>,
    entry: &str,
    args: Vec<ratio::Value>,
) -> ratio::Value {
    let run = ratio::evaluate_with(
        Arc::clone(prepared),
        prepared.find("main.ratio", entry).unwrap(),
        args,
        Limits::default(),
        CancelToken::new(),
        &host.session(),
        Arc::clone(host) as Arc<dyn ratio::host::Host>,
    ).unwrap();
    let outcome = block_on(run).outcome;
    let Outcome::Returned(value) = outcome else { panic!("{outcome:?}") };
    value
}

fn assert_plain_review(candidate: &ratio::candidate::Candidate) {
    let mut review = String::new();
    ratio::candidate::render::write_candidate(&mut review, candidate).unwrap();
    let diff = review.find("Behavioral diff").unwrap();
    let rationale = format!("Hypothesis (untrusted)\n    {HYPOTHESIS}\n");
    let hypothesis = review.find(&rationale).unwrap();
    let prediction = format!("Predicted effect (untrusted)\n    {PREDICTED}\n");
    let predicted = review.find(&prediction).unwrap();
    assert!(diff < hypothesis && hypothesis < predicted, "{review}");
}

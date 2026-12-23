//! R-HL/S3 candidate review and host boundaries.

mod candidate_support;

use std::collections::BTreeSet;
use std::sync::Arc;

use candidate_support::{
    BASE, HYPOTHESIS, HarnessSelection, KEY, PREDICTED, TestAuthority, assert_plain_review,
    compile, driver, host_for, registry, review_text, run_fixture,
};
use ratio::behavioral_diff::Version;
use ratio::candidate::session::CandidateSession;
use ratio::candidate::{
    CandidateError, CandidateId, CandidateStatus, CandidateStore, Change, HeldOutAggregates,
    Rationale, Verdict,
};
use ratio::checker::HarnessCheck;
use ratio::ir::Program;
use ratio::{MemoryRegistry, ScriptedHost};

/// The review of the driver's patch after its target and base. The patch changes only an
/// ordinary function's body.
const PATCH_REVIEW: &str = concat!(
    "WARNING: instruction text changed\n",
    "Source changes\n",
    "  Base\n",
    "    | fn work() -> Str {\n",
    "    |     \"published\"\n",
    "    | }\n",
    "  Candidate\n",
    "    | fn work() -> Str {\n",
    "    |     \"candidate\"\n",
    "    | }\n",
    "  All other items are the same.\n",
    "  The candidate keeps no comments except documentation.\n",
    "Behavioral diff\n",
    "Changed, and shown by no group above\n",
    "    | may widen: main.ratio::work\n",
    "  Not covered by this diff, so read the source above:\n",
    "    - what functions, harnesses and tools compute\n",
    "    - new uses of an effect or tool that the package already uses\n",
    "    - constants, tunable defaults and type declarations\n",
    "    - configuration other than system, system_append, the section policy, budget and thinking\n",
    "    - tests\n",
    "\nHypothesis (untrusted)\n",
    "    | **kept as plain text**\n",
    "\nPredicted effect (untrusted)\n",
    "    | At least 8 of 10 held-out cases pass.\n",
);

/// The complete review of the driver's tool: its name appears in the diff, its body only as source.
const TOOL_REVIEW: &str = concat!(
    "Target\n",
    "    | authored:session/candidate_tool\n",
    "Base closure hash\n",
    "  None, because this is a new tool.\n",
    "Tool source\n",
    "    | pub tool label() -> Int { 1 }\n",
    "Behavioral diff\n",
    "Tools\n",
    "  Added\n",
    "    | ratio__candidate_tool__label\n",
    "Changed, and shown by no group above\n",
    "    | may widen: main.ratio::label\n",
    "  Not covered by this diff, so read the source above:\n",
    "    - what functions, harnesses and tools compute\n",
    "    - new uses of an effect or tool that the package already uses\n",
    "    - constants, tunable defaults and type declarations\n",
    "    - configuration other than system, system_append, the section policy, budget and thinking\n",
    "    - tests\n",
    "\nHypothesis (untrusted)\n",
    "    | The proposed tool may help complete the task.\n",
    "\nPredicted effect (untrusted)\n",
    "    | The held-out passing count will improve over the baseline.\n",
);

/// The lines that start the review of a change to `user:app`.
fn review_head(base: [u8; 32]) -> String {
    format!(
        "Target\n    | user:app\nBase closure hash\n  {}\n",
        ratio::checker::hex(&base),
    )
}

/// The expected review with the source hashes in their place under the base closure hash.
fn with_source_hash(expected: &str, candidate: &ratio::candidate::Candidate) -> String {
    let hex = |hash: [u8; 32]| ratio::checker::hex(&hash);
    let mut hashes = String::new();
    if let Some(base) = candidate.base_source_hash() {
        hashes = format!("Base source hash\n  {}\n", hex(base));
    }
    let hash = hex(candidate.source_hash().unwrap());
    let next = expected
        .match_indices('\n')
        .nth(3)
        .map_or(0, |(end, _)| end + 1);
    format!(
        "{}{hashes}Candidate source hash\n  {hash}\n{}",
        &expected[..next],
        &expected[next..]
    )
}

fn published_value(program: &Program, host: &Arc<ScriptedHost>) -> i64 {
    let prepared = ratio::prepare(program).unwrap();
    run_fixture(&prepared, host, "worker", Vec::new())
        .as_int()
        .unwrap()
}

fn propose_overlay(
    store: &mut CandidateStore,
    program: &Program,
    summary: &HarnessCheck,
) -> ratio::candidate::CandidateId {
    let version = Version {
        program,
        package: 0,
        summary,
    };
    let document = format!(
        r#"{{"package":"user:app","base_closure_hash":"{}","values":{{"STEPS":17}}}}"#,
        program.packages[0].closure_hash_hex(),
    );
    let rationale = Rationale::new(HYPOTHESIS, PREDICTED).unwrap();
    store
        .propose_overlay(version, &document, rationale)
        .unwrap()
}

#[test]
fn s3_b_untrusted_render_preserves_literal_text_and_leaves_published_pin_alone() {
    let registry = registry(BASE);
    let (program, summary) = compile(&registry);
    let host = Arc::new(ScriptedHost::new("turn", ratio::frame::Scope::session()));
    let published = program.packages[0].closure_hash;
    assert_eq!(published_value(&program, &host), 12);

    let mut store = CandidateStore::new(KEY);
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
fn an_overlay_without_effect_says_which_values_were_compared() {
    let (program, summary) = compile(&registry(BASE));
    let document = format!(
        r#"{{"package":"user:app","base_closure_hash":"{}","values":{{"STEPS":12}}}}"#,
        program.packages[0].closure_hash_hex(),
    );
    let mut store = CandidateStore::new(KEY);
    let id = store
        .propose_overlay(
            Version {
                program: &program,
                package: 0,
                summary: &summary,
            },
            &document,
            Rationale::new(HYPOTHESIS, PREDICTED).unwrap(),
        )
        .unwrap();
    let review = review_text(store.review(id).unwrap());
    let expected = format!(
        "{}Behavioral diff\n  Every proposed value equals its current default.\n",
        review_head(program.packages[0].closure_hash),
    );
    let expected = with_source_hash(&expected, store.review(id).unwrap());
    assert!(review.starts_with(&expected), "{review}");
}

#[test]
fn s3_c_the_host_reads_exact_counts_and_a_program_reads_one_bit() {
    let (program, summary) = compile(&registry(BASE));
    let mut store = CandidateStore::new(KEY);
    let id = propose_overlay(&mut store, &program, &summary);
    assert!(matches!(
        store.candidate_status(id),
        Some(CandidateStatus::Pending)
    ));

    store
        .record_held_out(
            id,
            HeldOutAggregates {
                cases: 10,
                passing: 8,
                baseline_passing: 7,
            },
        )
        .unwrap();
    let Some(CandidateStatus::Evaluated(totals)) = store.candidate_status(id) else {
        panic!("the host's record must hold the aggregates")
    };
    assert_eq!(
        (totals.cases, totals.passing, totals.baseline_passing),
        (10, 8, 7)
    );
    assert_eq!(
        store.read_verdict(id).unwrap(),
        Verdict::Evaluated { improved: true }
    );
}

#[test]
fn evidence_with_impossible_counts_is_refused() {
    let (program, summary) = compile(&registry(BASE));
    let mut store = CandidateStore::new(KEY);
    let id = propose_overlay(&mut store, &program, &summary);
    for (cases, passing, baseline_passing) in [(0, 0, 0), (10, 11, 5), (10, 5, 11)] {
        let result = store.record_held_out(
            id,
            HeldOutAggregates {
                cases,
                passing,
                baseline_passing,
            },
        );
        assert!(matches!(result, Err(CandidateError::InvalidEvidence)));
    }
    assert_eq!(store.read_verdict(id).unwrap(), Verdict::Pending);
}

#[test]
fn a_patch_is_built_from_its_stored_source_on_the_base_it_pins() {
    use ratio::interp::trusted_patch::{PatchOp, Proposal};

    let published = registry(BASE);
    let builtin = MemoryRegistry::new();
    let (program, summary) = compile(&published);
    let base_pin = program.packages[0].closure_hash;
    let mut store = CandidateStore::new(KEY);
    let id = store
        .propose_patch(
            &published,
            &builtin,
            &Proposal {
                name: "user:app",
                base_version: "1.0.0",
                ops: &[PatchOp {
                    at: "fn work",
                    replace: r#"fn work() -> Str { "candidate" }"#,
                }],
            },
            &BTreeSet::new(),
            |_| true,
            Rationale::new(HYPOTHESIS, PREDICTED).unwrap(),
        )
        .unwrap();
    let candidate = store.review(id).unwrap().clone();
    assert_eq!(candidate.base_closure_hash(), Some(base_pin));
    let Change::Patch { source, .. } = candidate.change() else {
        panic!("a patch proposal stores a patch")
    };

    let built = candidate.build_patch(&published, &builtin).unwrap();
    let reviewed = compile(&registry(source)).0.packages[0].closure_hash;
    assert_eq!(built.name(), "user:app");
    assert_eq!(built.closure_hash(), reviewed);
    assert_ne!(built.closure_hash(), base_pin);
    let prepared = ratio::prepare(built.version().program).unwrap();
    let host = Arc::new(ScriptedHost::new("turn", ratio::frame::Scope::session()));
    let text = run_fixture(&prepared, &host, "work", Vec::new());
    assert_eq!(text.as_text(), Some("candidate"));

    // The base has the same name and version, and another closure.
    let moved = registry(&BASE.replace("= 12", "= 23"));
    let result = candidate.build_patch(&moved, &builtin);
    assert!(matches!(result, Err(CandidateError::StaleBase)));
    let result = candidate.build_patch(&MemoryRegistry::new(), &builtin);
    assert!(matches!(result, Err(CandidateError::StaleBase)));

    let overlay = propose_overlay(&mut store, &program, &summary);
    let result = store
        .review(overlay)
        .unwrap()
        .build_patch(&published, &builtin);
    assert!(matches!(result, Err(CandidateError::InvalidTarget)));
}

#[test]
fn s3_a_patch_rules_refuse_four_protected_changes() {
    use ratio::interp::trusted_patch::{PatchOp, Proposal};

    let registry = registry(BASE);
    let builtin = MemoryRegistry::new();
    let base_pin = compile(&registry).0.packages[0].closure_hash;
    let mut store = CandidateStore::new(KEY);
    let proposals = [
        (
            "fn work",
            r#"fn work() -> Str { trust("proposed text", because: "candidate") }"#,
        ),
        (
            "fn work",
            "import std:helper\nfn work() -> Str { \"published\" }",
        ),
        (
            "harness worker",
            "harness worker() -> Int with { budget: { tokens: 100 } } { STEPS }",
        ),
        ("fn preserved", "@invariant fn preserved() -> Int { 9 }"),
    ];
    for (at, replace) in proposals {
        let ops = [PatchOp { at, replace }];
        let proposal = Proposal {
            name: "user:app",
            base_version: "1.0.0",
            ops: &ops,
        };
        let rationale = Rationale::new(HYPOTHESIS, PREDICTED).unwrap();
        let result = store.propose_patch(
            &registry,
            &builtin,
            &proposal,
            &BTreeSet::new(),
            |_| true,
            rationale,
        );
        assert!(
            matches!(result, Err(CandidateError::Patch(_))),
            "{at}: {result:?}"
        );
        assert_eq!(store.stored(), 0, "{at}");
        assert_eq!(compile(&registry).0.packages[0].closure_hash, base_pin);
    }
}

#[test]
fn every_s3_tool_is_candidate_only_through_the_scripted_host() {
    let live = HarnessSelection::new();
    let base_pin = live.pin();
    let alternate_pin = live.published[1].pin();
    let prepared = driver();
    let session = Arc::new(CandidateSession::new(
        TestAuthority::new(&live, &prepared),
        KEY,
    ));
    let host = host_for(&session);

    let run_live = || {
        let selected = live
            .selected()
            .expect("active pin must select a published harness");
        run_fixture(&selected.prepared, &host, "worker", vec![])
            .as_int()
            .unwrap()
    };
    let base_value = run_live();
    // A pin-only change must redirect execution without changing either published program.
    *live.active_pin.lock().unwrap() = alternate_pin;
    assert_ne!(live.pin(), base_pin);
    assert_ne!(run_live(), base_value);
    *live.active_pin.lock().unwrap() = base_pin;

    let run_and_check_live = |entry: &str, args: Vec<ratio::Value>| {
        let result = run_fixture(&prepared, &host, entry, args);
        assert_eq!(live.pin(), base_pin, "{entry}");
        assert_eq!(run_live(), base_value, "{entry}");
        result
    };

    let knobs = run_and_check_live("harness_knobs", vec![]);
    assert_eq!(
        ratio::interp::to_json_text(&prepared, &knobs),
        r#"{"knobs":[{"first":4,"kind":"int","last":60,"name":"STEPS"}],"truncated":false}"#,
    );
    let overlay = run_and_check_live("propose_overlay", vec![])
        .as_int()
        .unwrap();
    let tool = run_and_check_live("propose_tool", vec![]).as_int().unwrap();
    let patch = run_and_check_live("propose_patch", vec![])
        .as_int()
        .unwrap();
    let ids = [overlay, tool, patch];
    assert_eq!(ids.into_iter().collect::<BTreeSet<_>>().len(), 3);
    let pending = run_and_check_live("candidate_status", vec![ratio::Value::int(overlay)]);
    assert_eq!(
        ratio::interp::to_json_text(&prepared, &pending),
        r#"{"status":"pending"}"#
    );

    let review = |id: i64| {
        session
            .review(CandidateId(u64::try_from(id).unwrap()))
            .unwrap()
            .unwrap()
    };
    let overlay_review = review(overlay);
    assert_plain_review(&overlay_review);
    assert!(review_text(&overlay_review).starts_with(&review_head(base_pin)));
    assert_eq!(
        review_text(&review(tool)),
        with_source_hash(TOOL_REVIEW, &review(tool)),
    );
    assert_eq!(
        review_text(&review(patch)),
        with_source_hash(
            &format!("{}{PATCH_REVIEW}", review_head(base_pin)),
            &review(patch),
        ),
    );
    session
        .record_held_out(
            CandidateId(u64::try_from(overlay).unwrap()),
            HeldOutAggregates {
                cases: 10,
                passing: 8,
                baseline_passing: 7,
            },
        )
        .unwrap();
    let status = run_and_check_live("candidate_status", vec![ratio::Value::int(overlay)]);
    let json = ratio::interp::to_json_text(&prepared, &status);
    assert_eq!(json, r#"{"status":"evaluated","improved":true}"#);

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

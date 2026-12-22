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
    CandidateError, CandidateId, CandidateStatus, CandidateStore, HeldOutAggregates, Rationale,
};
use ratio::checker::HarnessCheck;
use ratio::ir::Program;
use ratio::{MemoryRegistry, ScriptedHost};

/// The full review of the driver's patch, which changes only an ordinary function's body.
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
    "  Nothing changed in the areas this diff covers.\n",
    "  Not covered by this diff, so read the source above:\n",
    "    - what functions, harnesses and tools compute\n",
    "    - new uses of an effect or tool that the package already uses\n",
    "    - constants, tunable defaults and type declarations\n",
    "    - configuration other than system, budget and thinking\n",
    "    - tests\n",
    "\nHypothesis (untrusted)\n",
    "    | **kept as plain text**\n",
    "\nPredicted effect (untrusted)\n",
    "    | At least 8 of 10 held-out cases pass.\n",
);

/// The full review of the driver's tool: its name appears in the diff, its body only as source.
const TOOL_REVIEW: &str = concat!(
    "Tool source\n",
    "    | pub tool label() -> Int { 1 }\n",
    "Behavioral diff\n",
    "Tools\n",
    "  Added\n",
    "    | ratio__candidate_tool__label\n",
    "  Not covered by this diff, so read the source above:\n",
    "    - what functions, harnesses and tools compute\n",
    "    - new uses of an effect or tool that the package already uses\n",
    "    - constants, tunable defaults and type declarations\n",
    "    - configuration other than system, budget and thinking\n",
    "    - tests\n",
    "\nHypothesis (untrusted)\n",
    "    | The proposed tool may help complete the task.\n",
    "\nPredicted effect (untrusted)\n",
    "    | The held-out passing count will improve over the baseline.\n",
);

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
    assert!(
        review.starts_with("Behavioral diff\n  Every proposed value equals its current default.\n"),
        "{review}"
    );
}

#[test]
fn s3_c_candidate_status_returns_only_held_out_aggregates() {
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
            },
        )
        .unwrap();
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
    assert_plain_review(&review(overlay));
    assert_eq!(review_text(&review(tool)), TOOL_REVIEW);
    assert_eq!(review_text(&review(patch)), PATCH_REVIEW);
    session
        .record_held_out(
            CandidateId(u64::try_from(overlay).unwrap()),
            HeldOutAggregates {
                cases: 10,
                passing: 8,
            },
        )
        .unwrap();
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

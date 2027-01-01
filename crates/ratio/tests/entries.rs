use std::sync::Arc;

use ratio::behavioral_diff::Version;
use ratio::frame::Scope;
use ratio::suite::{
    CanaryFixtureFailure, CanaryRun, CaseVisibility, InputKind, LabCase, LabEntry,
    run_canary_fixture,
};
use ratio::{
    Loader, MemoryRegistry, PackageId, PackageName, QualifiedName, RelPath, ScriptedHost, Source,
};

fn checked_candidate() -> (ratio::ir::Program, ratio::checker::HarnessCheck) {
    let mut registry = MemoryRegistry::new();
    let path = RelPath::parse("main.ratio").expect("entry path");
    let package = PackageId::new(Source::User, PackageName::parse("sample").expect("package"));
    registry.set_entry(&package, path.clone());
    registry.add_file(
        &package,
        path,
        b"fn main(text: Str) -> Str { text }".to_vec(),
    );
    let builtins = MemoryRegistry::new();
    let loaded = Loader::new(&registry, &builtins)
        .load(&QualifiedName::parse("user:sample").expect("qualified package"));
    let mut checked = ratio::check(&loaded);
    let summary = checked.harness_check(&loaded);
    assert!(summary.clean);
    (
        ratio::lower(&loaded, &checked).expect("lower candidate"),
        summary,
    )
}

#[test]
fn public_canary_runner_returns_an_untrusted_reply_and_honors_cancellation() {
    let (program, summary) = checked_candidate();
    let candidate = Version {
        program: &program,
        package: 0,
        summary: &summary,
    };
    let entry = LabEntry {
        path: "main.ratio".to_owned(),
        name: "main".to_owned(),
        input: InputKind::Text,
    };
    let scope = Scope::session();
    let case = LabCase {
        id: "opaque-fixture".to_owned(),
        text: "fixture input".to_owned(),
        visibility: CaseVisibility::Visible,
        grader: None,
        fixtures: Vec::new(),
    };
    let required_fixtures = vec!["opaque-fixture".to_owned()];
    let run = CanaryRun {
        pinned_canary: [9; 32],
        required_fixtures: &required_fixtures,
        candidate: &candidate,
        overlay: None,
        cancel: ratio::CancelToken::new(),
    };
    let answer = run_canary_fixture(
        &run,
        "user:sample",
        &entry,
        &scope,
        &case,
        Arc::new(ScriptedHost::new("turn", scope.clone())),
    )
    .expect("candidate fixture run");
    assert!(answer.untrusted);
    assert_eq!(answer.text, "fixture input");

    let cancel = ratio::CancelToken::new();
    cancel.cancel();
    let cancelled = CanaryRun { cancel, ..run };
    assert_eq!(
        run_canary_fixture(
            &cancelled,
            "user:sample",
            &entry,
            &scope,
            &case,
            Arc::new(ScriptedHost::new("turn", scope)),
        ),
        Err(CanaryFixtureFailure::Cancelled)
    );
}

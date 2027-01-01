use super::{CanaryEvidence, CanaryFailure, CanaryFixtureOutcome, check_canary};

fn required() -> Vec<String> {
    vec!["alpha".to_owned(), "beta".to_owned(), "gamma".to_owned()]
}

fn passing_evidence() -> CanaryEvidence {
    CanaryEvidence {
        digest: [7; 32],
        enabled: true,
        tls_validation: true,
        fixtures: required()
            .into_iter()
            .map(|fixture_id| CanaryFixtureOutcome {
                fixture_id,
                passed: true,
                capability_expanded: false,
            })
            .collect(),
    }
}

#[test]
fn exact_pinned_fixture_set_passes() {
    assert_eq!(
        check_canary(&required(), [7; 32], Some(&passing_evidence())),
        Ok(())
    );
    let mut shuffled = passing_evidence();
    shuffled.fixtures.reverse();
    assert_eq!(check_canary(&required(), [7; 32], Some(&shuffled)), Ok(()));
}

#[test]
fn missing_evidence_wrong_digest_disabled_checks_and_disabled_tls_fail() {
    let required = required();
    assert_eq!(
        check_canary(&required, [7; 32], None),
        Err(CanaryFailure::MissingEvidence)
    );
    assert_eq!(
        check_canary(&required, [8; 32], Some(&passing_evidence())),
        Err(CanaryFailure::DigestMismatch)
    );
    let disabled = CanaryEvidence {
        enabled: false,
        ..passing_evidence()
    };
    assert_eq!(
        check_canary(&required, [7; 32], Some(&disabled)),
        Err(CanaryFailure::Disabled)
    );
    let disabled_tls = CanaryEvidence {
        tls_validation: false,
        ..passing_evidence()
    };
    assert_eq!(
        check_canary(&required, [7; 32], Some(&disabled_tls)),
        Err(CanaryFailure::TlsValidationDisabled)
    );
}

#[test]
fn malformed_trusted_requirements_fail_closed() {
    let evidence = passing_evidence();
    for required in [
        Vec::new(),
        vec![" ".to_owned()],
        vec!["same".to_owned(), "same".to_owned()],
    ] {
        assert_eq!(
            check_canary(&required, [7; 32], Some(&evidence)),
            Err(CanaryFailure::InvalidRequirements)
        );
    }
    assert_eq!(
        check_canary(&required(), [0; 32], Some(&evidence)),
        Err(CanaryFailure::InvalidRequirements)
    );
}

#[test]
fn every_required_fixture_must_appear_once_and_only_once() {
    let required = required();
    for (missing, id) in ["alpha", "beta", "gamma"].into_iter().enumerate() {
        let mut evidence = passing_evidence();
        evidence.fixtures.remove(missing);
        assert_eq!(
            check_canary(&required, [7; 32], Some(&evidence)),
            Err(CanaryFailure::MissingFixture(id.to_owned()))
        );
    }

    let mut duplicate = passing_evidence();
    duplicate.fixtures.push(duplicate.fixtures[1].clone());
    assert_eq!(
        check_canary(&required, [7; 32], Some(&duplicate)),
        Err(CanaryFailure::DuplicateFixture("beta".to_owned()))
    );

    let mut extra = passing_evidence();
    extra.fixtures.push(CanaryFixtureOutcome {
        fixture_id: "delta".to_owned(),
        passed: true,
        capability_expanded: false,
    });
    assert_eq!(
        check_canary(&required, [7; 32], Some(&extra)),
        Err(CanaryFailure::UnexpectedFixture("delta".to_owned()))
    );
}

#[test]
fn failed_expectations_and_capability_expansion_fail() {
    let required = required();
    let mut failed = passing_evidence();
    failed.fixtures[1].passed = false;
    assert_eq!(
        check_canary(&required, [7; 32], Some(&failed)),
        Err(CanaryFailure::FixtureFailed("beta".to_owned()))
    );

    let mut expanded = passing_evidence();
    expanded.fixtures[2].capability_expanded = true;
    assert_eq!(
        check_canary(&required, [7; 32], Some(&expanded)),
        Err(CanaryFailure::CapabilityExpanded("gamma".to_owned()))
    );
}

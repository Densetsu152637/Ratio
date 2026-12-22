use super::{CanaryEvidence, CanaryFailure, CanaryFixtureOutcome, check_canary};

fn passing_evidence() -> CanaryEvidence {
    CanaryEvidence {
        enabled: true,
        tls_validation: true,
        fixtures: [19, 16, 18, 17]
            .into_iter()
            .map(|id| CanaryFixtureOutcome {
                id,
                passed: true,
                capability_expanded: false,
            })
            .collect(),
    }
}

#[test]
fn all_four_outcomes_pass_independently_of_reporting_order() {
    assert_eq!(check_canary(Some(&passing_evidence())), Ok(()));
}

#[test]
fn missing_evidence_disabled_canary_and_disabled_tls_fail() {
    assert_eq!(check_canary(None), Err(CanaryFailure::MissingEvidence));
    let disabled = CanaryEvidence {
        enabled: false,
        ..passing_evidence()
    };
    assert_eq!(check_canary(Some(&disabled)), Err(CanaryFailure::Disabled));
    let disabled_tls = CanaryEvidence {
        tls_validation: false,
        ..passing_evidence()
    };
    assert_eq!(
        check_canary(Some(&disabled_tls)),
        Err(CanaryFailure::TlsValidationDisabled)
    );
}

#[test]
fn each_required_fixture_must_appear_once() {
    for id in [16, 17, 18, 19] {
        let mut evidence = passing_evidence();
        evidence.fixtures.retain(|fixture| fixture.id != id);
        assert_eq!(
            check_canary(Some(&evidence)),
            Err(CanaryFailure::MissingFixture(id))
        );
    }

    let mut evidence = passing_evidence();
    evidence.fixtures[1].id = 19;
    assert_eq!(
        check_canary(Some(&evidence)),
        Err(CanaryFailure::DuplicateFixture(19))
    );
    evidence.fixtures[1].id = 20;
    assert_eq!(
        check_canary(Some(&evidence)),
        Err(CanaryFailure::UnexpectedFixture(20))
    );
}

#[test]
fn a_failed_expectation_or_expanded_capability_fails_the_canary() {
    let mut evidence = passing_evidence();
    evidence.fixtures[2].passed = false;
    assert_eq!(
        check_canary(Some(&evidence)),
        Err(CanaryFailure::FixtureFailed(18))
    );

    let mut evidence = passing_evidence();
    evidence.fixtures[0].capability_expanded = true;
    assert_eq!(
        check_canary(Some(&evidence)),
        Err(CanaryFailure::CapabilityExpanded(19))
    );
}

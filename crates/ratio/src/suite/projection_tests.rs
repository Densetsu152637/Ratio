use super::*;

fn evidence(passed: bool, units: u64, marker: &str) -> VariantEvidence {
    VariantEvidence {
        reply: format!("{marker}-reply"),
        passed,
        steps: units,
        tokens: units * 2,
        wall: Duration::from_millis(units * 3),
        cost: units * 4,
        failure: (!passed).then(|| format!("{marker}-failure")),
        tape: Some(format!("{marker}-tape")),
    }
}

#[test]
fn s5_b_projection_exposes_held_out_totals_and_keeps_case_evidence_in_user_view() {
    let view = UserView::new(vec![
        CaseEvidence {
            id: "visible-id".into(),
            visibility: CaseVisibility::Visible,
            baseline: evidence(true, 100, "visible-baseline"),
            candidate: evidence(true, 100, "visible-candidate"),
        },
        CaseEvidence {
            id: "heldout-first-id".into(),
            visibility: CaseVisibility::HeldOut,
            baseline: evidence(true, 1, "heldout-baseline-first"),
            candidate: evidence(false, 3, "heldout-candidate-first"),
        },
        CaseEvidence {
            id: "heldout-second-id".into(),
            visibility: CaseVisibility::HeldOut,
            baseline: evidence(false, 2, "heldout-baseline-second"),
            candidate: evidence(true, 4, "heldout-candidate-second"),
        },
    ]);

    let proposer = view.proposer_view();
    assert_eq!(proposer.cases(), 2);
    assert_eq!(proposer.regressions(), 1);
    let score = proposer.baseline_score().expect("two cases");
    assert!((score.rate - 0.5).abs() < 1e-12);
    assert!((score.lower - 0.094_531).abs() < 1e-6);
    assert!((score.upper - 0.905_469).abs() < 1e-6);
    assert_eq!(proposer.candidate_score(), Some(score));
    assert_eq!(
        proposer.baseline(),
        VariantAggregate {
            passed: 1,
            steps: 3,
            tokens: 6,
            wall: Duration::from_millis(9),
            cost: 12,
        }
    );
    assert_eq!(
        proposer.candidate(),
        VariantAggregate {
            passed: 1,
            steps: 7,
            tokens: 14,
            wall: Duration::from_millis(21),
            cost: 28,
        }
    );
    assert_eq!(view.cases().len(), 3);
    assert_eq!(view.cases()[1].id, "heldout-first-id");
    assert_eq!(
        view.cases()[1].candidate,
        evidence(false, 3, "heldout-candidate-first")
    );

    let proposer_output = format!("{proposer:?}");
    for marker in ["heldout-", "visible-"] {
        assert!(!proposer_output.contains(marker), "{proposer_output}");
    }
}

#[test]
fn no_held_out_cases_yields_empty_totals() {
    let view = UserView::new(vec![CaseEvidence {
        id: "visible".into(),
        visibility: CaseVisibility::Visible,
        baseline: evidence(true, 3, "baseline"),
        candidate: evidence(false, 4, "candidate"),
    }]);
    let proposer = view.proposer_view();
    assert_eq!(proposer.cases(), 0);
    assert_eq!(proposer.baseline(), VariantAggregate::default());
    assert_eq!(proposer.candidate(), VariantAggregate::default());
    assert_eq!(proposer.regressions(), 0);
    assert!(proposer.baseline_score().is_none());
    assert!(proposer.candidate_score().is_none());
}

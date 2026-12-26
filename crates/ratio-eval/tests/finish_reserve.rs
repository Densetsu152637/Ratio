//! Offline reserve conformance. The fixtures supply the expected balances and decisions.

#[path = "finish_reserve/fixture.rs"]
mod fixture;
#[path = "finish_reserve/model.rs"]
mod model;

const SUMS: &str = include_str!("finish_reserve/SHA256SUMS");
const HEADROOM: &str = include_str!("finish_reserve/headroom.events");

fn digest(scenario: &str) -> &str {
    let file = format!("{scenario}.events");
    SUMS.lines()
        .filter_map(|line| line.split_once("  "))
        .find_map(|(sum, name)| (name == file).then_some(sum))
        .expect("fixture checksum in manifest")
}

#[test]
fn additive_caps_reconcile_each_ancestor_and_convert_a_required_reserve_once() {
    fixture::replay(HEADROOM, digest("headroom"), "headroom");
}

#[test]
fn pending_approval_and_tool_output_cannot_exhaust_the_required_review() {
    fixture::replay(
        include_str!("finish_reserve/growth.events"),
        digest("growth"),
        "growth",
    );
}

#[test]
fn reforecasting_a_held_review_keeps_its_new_shortfall_protected() {
    fixture::replay(
        include_str!("finish_reserve/reforecast.events"),
        digest("reforecast"),
        "reforecast",
    );
}

#[test]
fn cancellation_and_lost_receipts_keep_capacity_until_physical_settlement() {
    fixture::replay(
        include_str!("finish_reserve/receipts.events"),
        digest("receipts"),
        "receipts",
    );
}

#[test]
fn deadlines_cover_every_phase_and_uncapped_steps_still_need_a_guard() {
    fixture::replay(
        include_str!("finish_reserve/deadlines.events"),
        digest("deadlines"),
        "deadlines",
    );
}

#[test]
fn a_sibling_cannot_take_the_retry_reserve_in_either_order() {
    fixture::replay(
        include_str!("finish_reserve/retry-before.events"),
        digest("retry-before"),
        "retry-before",
    );
    fixture::replay(
        include_str!("finish_reserve/retry-after.events"),
        digest("retry-after"),
        "retry-after",
    );
}

#[test]
fn a_forced_overrun_is_charged_in_full_and_leaves_the_turn_incomplete() {
    fixture::replay(
        include_str!("finish_reserve/retry-overrun.events"),
        digest("retry-overrun"),
        "retry-overrun",
    );
}

#[test]
fn the_unprotected_control_exposes_the_gap_that_a_sibling_can_take() {
    fixture::replay(
        include_str!("finish_reserve/retry-unprotected.events"),
        digest("retry-unprotected"),
        "retry-unprotected",
    );
}

#[test]
fn a_matching_hash_and_fixture_identity_are_both_required() {
    assert_eq!(
        fixture::bind(HEADROOM, digest("receipts"), "headroom"),
        Err("content digest")
    );
    assert_eq!(
        fixture::bind(HEADROOM, digest("headroom"), "receipts"),
        Err("fixture identity")
    );
}

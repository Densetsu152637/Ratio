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
fn known_and_unknown_tool_forecasts_are_visible_before_the_release_epoch() {
    fixture::replay(
        include_str!("finish_reserve/growth.events"),
        digest("growth"),
        "growth",
    );
    fixture::replay(
        include_str!("finish_reserve/growth-unknown.events"),
        digest("growth-unknown"),
        "growth-unknown",
    );
}

#[test]
fn invalidated_reviews_keep_their_charge_without_backing_the_requirement() {
    fixture::replay(
        include_str!("finish_reserve/reforecast.events"),
        digest("reforecast"),
        "reforecast",
    );
    fixture::replay(
        include_str!("finish_reserve/draining.events"),
        digest("draining"),
        "draining",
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
    fixture::replay(
        include_str!("finish_reserve/expiry.events"),
        digest("expiry"),
        "expiry",
    );
}

#[test]
fn a_denied_subject_cannot_be_retried_by_grant_or_transfer() {
    fixture::replay(
        include_str!("finish_reserve/approvals.events"),
        digest("approvals"),
        "approvals",
    );
}

#[test]
fn forecast_producers_protect_replacements_in_either_sibling_order() {
    fixture::replay(
        include_str!("finish_reserve/producer-peer-first.events"),
        digest("producer-peer-first"),
        "producer-peer-first",
    );
    fixture::replay(
        include_str!("finish_reserve/producer-first.events"),
        digest("producer-first"),
        "producer-first",
    );
}

#[test]
fn forecast_producers_recheck_the_target_path_and_envelope() {
    fixture::replay(
        include_str!("finish_reserve/producer-target.events"),
        digest("producer-target"),
        "producer-target",
    );
    fixture::replay(
        include_str!("finish_reserve/producer-slot.events"),
        digest("producer-slot"),
        "producer-slot",
    );
    fixture::replay(
        include_str!("finish_reserve/producer-recheck.events"),
        digest("producer-recheck"),
        "producer-recheck",
    );
    fixture::replay(
        include_str!("finish_reserve/producer-overrun.events"),
        digest("producer-overrun"),
        "producer-overrun",
    );
    fixture::replay(
        include_str!("finish_reserve/producer-receipt-overrun.events"),
        digest("producer-receipt-overrun"),
        "producer-receipt-overrun",
    );
}

#[test]
fn a_producer_reserves_the_replacement_tail_after_prior_review_settlement() {
    fixture::replay(
        include_str!("finish_reserve/producer-deadline.events"),
        digest("producer-deadline"),
        "producer-deadline",
    );
    fixture::replay(
        include_str!("finish_reserve/producer-drain-fit.events"),
        digest("producer-drain-fit"),
        "producer-drain-fit",
    );
    fixture::replay(
        include_str!("finish_reserve/producer-drain-overdue.events"),
        digest("producer-drain-overdue"),
        "producer-drain-overdue",
    );
}

#[test]
fn withdrawn_prompt_callbacks_preserve_concurrent_and_subsequent_requests() {
    fixture::replay(
        include_str!("finish_reserve/withdrawal.events"),
        digest("withdrawal"),
        "withdrawal",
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

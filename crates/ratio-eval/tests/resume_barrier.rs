#[path = "../src/driver/resume_barrier.rs"]
mod resume_barrier;

use resume_barrier::{BarrierDecision, DeferredOrder, ReplayProgress, ResumeBarrier};

#[test]
fn deferrals_follow_prefix_then_construct_then_cancellation_order() {
    let mut work = [
        (DeferredOrder::Cancellation(vec![2]), "cancel second"),
        (
            DeferredOrder::UnrecordedCompletion {
                construct: vec![1, 0],
                branch: 0,
            },
            "nested",
        ),
        (DeferredOrder::RecordedCompletion(17), "late recorded"),
        (
            DeferredOrder::UnrecordedCompletion {
                construct: vec![1],
                branch: 2,
            },
            "second branch",
        ),
        (DeferredOrder::Cancellation(vec![1]), "cancel first"),
        (DeferredOrder::RecordedCompletion(4), "early recorded"),
        (
            DeferredOrder::UnrecordedCompletion {
                construct: vec![1],
                branch: 0,
            },
            "first branch",
        ),
    ];
    for reverse in [false, true] {
        if reverse {
            work.reverse();
        }
        for _ in 0..work.len() {
            let mut barrier = ResumeBarrier::new();
            for (order, item) in &work {
                barrier.defer(order.clone(), *item).unwrap();
            }
            assert_eq!(
                barrier.advance(ReplayProgress::PrefixConsumed),
                BarrierDecision::Switch(vec![
                    "early recorded",
                    "late recorded",
                    "first branch",
                    "second branch",
                    "nested",
                    "cancel first",
                    "cancel second",
                ])
            );
            work.rotate_left(1);
        }
    }
}

#[test]
fn quiescence_with_unread_prefix_keeps_deferred_work_from_escaping() {
    let mut barrier = ResumeBarrier::new();
    barrier
        .defer(DeferredOrder::Cancellation(vec![0]), "cancel")
        .unwrap();

    assert_eq!(
        barrier.advance(ReplayProgress::Runnable),
        BarrierDecision::Replay
    );
    assert_eq!(
        barrier.advance(ReplayProgress::Quiescent {
            first_unreached: "frame 21",
        }),
        BarrierDecision::Diverged {
            first_unreached: "frame 21",
        }
    );
    assert_eq!(
        barrier.advance(ReplayProgress::PrefixConsumed),
        BarrierDecision::Finished
    );
}

#[test]
fn empty_prefix_switches_once() {
    let mut barrier = ResumeBarrier::new();
    assert_eq!(
        barrier.advance(ReplayProgress::PrefixConsumed),
        BarrierDecision::Switch(Vec::new())
    );
    assert_eq!(
        barrier.advance(ReplayProgress::PrefixConsumed),
        BarrierDecision::Finished
    );
    assert_eq!(
        barrier.defer(DeferredOrder::Cancellation(vec![0]), "cancel"),
        Err("cancel")
    );
}

//! Drive the width-two corpus fixture through the live sleep and single-flight paths.

use std::pin::Pin;
use std::task::{Context, Poll, Waker};

use crate::driver::{State, TaskId};
use crate::{Evaluation, Finished};

#[derive(Clone, Copy, Debug)]
pub(super) enum InitialRelease {
    First,
    Second,
}

const PRODUCERS: usize = 3;

pub(super) fn run(eval: &mut Evaluation, initial_release: InitialRelease) -> Finished {
    eval.s.caches.manual_sleeps = true;
    let mut cx = Context::from_waker(Waker::noop());
    let mut parked_consumer = false;
    for released in 0..=PRODUCERS {
        let yields = eval.yields();
        if let Poll::Ready(finished) = Pin::new(&mut *eval).poll(&mut cx) {
            assert_eq!(released, PRODUCERS);
            assert!(
                parked_consumer,
                "{initial_release:?}: no cache waiter parked"
            );
            return finished;
        }
        assert_eq!(
            eval.yields(),
            yields,
            "the fixture yielded before quiescing"
        );
        let sleepers = sleeping_producers(eval);
        assert!(
            released < PRODUCERS,
            "fixture did not finish after {released} releases, sleeping producers: {sleepers:?}"
        );
        parked_consumer |= has_parked_consumer(eval, &sleepers);
        let next = if released == 0 {
            let &[first, second] = sleepers.as_slice() else {
                panic!("expected two initially sleeping producers, found {sleepers:?}");
            };
            match initial_release {
                InitialRelease::First => first,
                InitialRelease::Second => second,
            }
        } else {
            // Complete the other initial producer before the most recently admitted producer.
            *sleepers.first().unwrap_or_else(|| {
                panic!("fixture stalled without a sleeping producer after {released} releases")
            })
        };
        eval.s.tasks[next].state = State::Sleep(Box::pin(std::future::ready(())));
    }
    panic!("fixture did not finish after releasing all producers");
}

fn sleeping_producers(eval: &Evaluation) -> Vec<TaskId> {
    let mut sleepers: Vec<_> = eval
        .s
        .caches
        .flights
        .values()
        .map(|flight| flight.producer)
        .filter(|&id| matches!(eval.s.tasks[id].state, State::Sleep(_)))
        .collect();
    sleepers.sort_unstable();
    for &id in &sleepers {
        assert!(
            eval.s.tasks[id].slot.is_some(),
            "producer {id} lost its slot"
        );
    }
    sleepers
}

fn has_parked_consumer(eval: &Evaluation, sleepers: &[TaskId]) -> bool {
    eval.s.caches.flights.values().any(|flight| {
        sleepers.contains(&flight.producer)
            && flight.waiters.values().any(|(id, _)| {
                matches!(eval.s.tasks[*id].state, State::CacheWait)
                    && eval.s.tasks[*id].slot.is_none()
            })
    })
}

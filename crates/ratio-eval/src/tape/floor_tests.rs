use std::collections::HashMap;

use super::{Entry, Event, J, Loaded, Res, Verification, open, verify};
use crate::frame::{Amounts, Caps, Card, MIN_REPLY_TOKENS, ModelCall};

const ROOT: &str = "session~blue/turn";
const KEY: &str = "session~blue/turn/e1#0";
const SECOND: &str = "session~blue/turn/e1#0~1";

fn floor() -> ModelCall {
    ModelCall {
        input: 30,
        max_tokens: Some(1),
        card: Card {
            local: true,
            ..Card::default()
        },
        min_reply: MIN_REPLY_TOKENS,
    }
}

fn admit() -> Event {
    Event::Admit {
        key: KEY.to_owned(),
        frame: ROOT.to_owned(),
        held: Amounts {
            tokens: 31,
            model_calls: 1,
            ..Amounts::default()
        }
        .into(),
        max: Some(1),
        model: Some(floor()),
    }
}

fn complete(tokens: u64) -> Event {
    Event::Complete {
        key: KEY.to_owned(),
        actual: Amounts {
            tokens,
            ..Amounts::default()
        }
        .into(),
    }
}

fn wait() -> Event {
    Event::Wait {
        key: KEY.to_owned(),
    }
}

fn refuse() -> Event {
    Event::refuse_named(
        SECOND,
        ROOT,
        crate::frame::BudgetKind::Tokens,
        Some(floor()),
    )
}

fn tape(events: Vec<Event>) -> Loaded {
    Loaded {
        version: 10,
        root: ROOT.to_owned(),
        root_caps: Caps {
            tokens: Some(50),
            ..Caps::NONE
        },
        event_sequences: (1..=events.len() as u64).collect(),
        events,
        ..Loaded::default()
    }
}

#[test]
fn complete_tape_accepts_a_terminal_wait_after_zero_give_back() {
    let l = tape(vec![admit(), complete(0), wait()]);
    verify(&l, &mut HashMap::new(), Verification::Complete).unwrap();

    let l = tape(vec![admit(), wait()]);
    let error = verify(&l, &mut HashMap::new(), Verification::Complete).unwrap_err();
    assert!(error.contains("admitted but never completed"), "{error}");
}

#[test]
fn a_later_wait_does_not_excuse_an_admit_that_charged_usage() {
    let l = tape(vec![
        admit(),
        complete(1),
        wait(),
        admit(),
        complete(0),
        wait(),
    ]);
    let error = verify(&l, &mut HashMap::new(), Verification::Complete).unwrap_err();
    assert!(
        error.contains("neither an answer nor an outcome"),
        "{error}"
    );
}

#[test]
fn floor_refusal_preserves_literal_tildes_and_a_resumable_cut() {
    assert_eq!(open::base(KEY), KEY);
    assert_eq!(open::base(SECOND), KEY);
    let l = tape(vec![admit(), refuse()]);
    let open_calls = verify(&l, &mut HashMap::new(), Verification::Prefix).unwrap();
    assert_eq!(open_calls, Vec::<super::prefix::OpenCall>::new());
    let l = tape(vec![admit(), refuse(), complete(0)]);
    verify(&l, &mut HashMap::new(), Verification::Complete).unwrap();

    let l = tape(vec![
        admit(),
        refuse(),
        Event::Resume { us: 0 },
        complete(0),
    ]);
    verify(&l, &mut HashMap::new(), Verification::Complete).unwrap();
}

#[test]
fn floor_refusal_rejects_an_answer_between_its_admit_and_refuse() {
    let mut l = tape(vec![admit(), refuse(), complete(0)]);
    l.entry_at.insert(KEY.to_owned(), 1);
    l.entries.insert(
        KEY.to_owned(),
        Entry {
            req: "embedding".to_owned(),
            res: Res::Value(J::Null),
            stream: false,
        },
    );
    let error = verify(&l, &mut HashMap::new(), Verification::Complete).unwrap_err();
    assert!(error.contains("which its inputs do not give"), "{error}");
}

#[test]
fn floor_refusal_requires_an_immediate_zero_give_back() {
    for tail in [vec![complete(1)], vec![wait(), complete(0)]] {
        let l = tape([vec![admit(), refuse()], tail].concat());
        let error = verify(&l, &mut HashMap::new(), Verification::Complete).unwrap_err();
        assert!(error.contains("expected a zero give-back"), "{error}");
    }
}

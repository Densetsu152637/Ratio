use std::sync::Arc;

use super::*;
use crate::frame::Amounts;
use crate::host::{EffectKey, NoHost};
use crate::tape::{
    AmountsRec, Mode, RecordMode, ReplayOptions, Resolver, ResumeOptions, TapeError, TapeSink,
    prefix_cursor::PrefixCursor,
};

const KEY: &str = "turn/e1#0";

fn admit(key: &str) -> Event {
    Event::Admit {
        key: key.to_owned(),
        frame: "turn".to_owned(),
        held: AmountsRec(Amounts {
            tool_calls: 1,
            ..Amounts::default()
        }),
        max: None,
        model: None,
    }
}

fn complete(key: &str) -> Event {
    Event::Complete {
        key: key.to_owned(),
        actual: AmountsRec(Amounts {
            tool_calls: 1,
            ..Amounts::default()
        }),
    }
}

fn reissue() -> Event {
    Event::Interrupted {
        key: KEY.to_owned(),
        how: "reissued".to_owned(),
    }
}

#[test]
fn a_refused_reissue_keeps_the_charge_of_its_preceding_admission() {
    let events = [
        admit(KEY),
        Event::Resume { us: 1 },
        reissue(),
        complete(KEY),
        Event::Refuse {
            key: KEY.to_owned(),
            frame: "turn".to_owned(),
            which: "tool_calls".to_owned(),
            model: None,
            by_cap: false,
        },
    ];
    let historical = historical_charges(&events, KEY, false);
    assert_eq!(historical.len(), 1);
    assert_eq!((historical[0].0, historical[0].1), (3, KEY));
    assert_eq!(historical[0].2.tool_calls, 1);
}

#[test]
fn historical_selection_tracks_each_reservation_and_keeps_tape_order() {
    let sibling = format!("{KEY}~1");
    let events = [
        admit(KEY),
        admit(&sibling),
        Event::Resume { us: 1 },
        reissue(),
        complete(&sibling),
        complete(KEY),
        admit(KEY),
        complete(KEY),
    ];
    let positions = |include_latest| {
        historical_charges(&events, KEY, include_latest)
            .into_iter()
            .map(|(position, _, _)| position)
            .collect::<Vec<_>>()
    };
    assert_eq!(positions(false), [4, 5]);
    assert_eq!(positions(true), [4, 5, 7]);
}

struct Unused;
impl Resolver for Unused {}
impl TapeSink for Unused {
    fn append(&self, _: &str) -> Result<(), TapeError> {
        panic!("prefix consumption must not write")
    }
}

#[test]
fn ended_check_consumes_every_reparent_for_the_effect() {
    let ir = ratio_ir::IR_VERSION;
    let seed = "0".repeat(64);
    let header =
        format!(r#"{{"tape":10,"ir":{ir},"mode":"default","headless":false,"seed":"{seed}"}}"#,);
    let mut tape = TapeHost::resume(
        Arc::new(NoHost),
        &header,
        ResumeOptions {
            redaction_key: [1; 32],
            mode: RecordMode::Default,
            since_start: Duration::ZERO,
            limit: None,
            permute: None,
        },
        Arc::new(Unused),
        Arc::new(Unused),
    )
    .unwrap();

    // Isolate the cursor contract from verification of the frame/ledger lifecycle.
    let mut loaded = Loaded::default();
    let mut text = header;
    for (sequence, owner) in [(1, "turn/parent"), (2, "turn")] {
        let event = Event::Reparent {
            key: KEY.to_owned(),
            owner: owner.to_owned(),
        };
        text.push('\n');
        text.push_str(&event.to_j(sequence).text());
        loaded.events.push(event);
        loaded.event_sequences.push(sequence);
    }
    loaded.reparented.insert(KEY.to_owned());
    *lock(&tape.resume.as_ref().unwrap().cursor) = PrefixCursor::new(&text, &loaded);
    tape.mode = Mode::Replay(Box::new(loaded), ReplayOptions::default());
    let effect = EffectKey {
        frame: Arc::from("turn"),
        branch: Arc::from(""),
        site: ([0; 32], 1),
        occurrence: 0,
    };
    assert_eq!(
        tape.first_unreached().as_deref(),
        Some("reparent turn/e1#0")
    );
    tape.check_ended(&effect).unwrap();
    assert_eq!(tape.first_unreached(), None);
}

#[test]
fn a_fresh_vouch_after_a_second_cut_keeps_one_honour_marker() {
    let ir = ratio_ir::IR_VERSION;
    let seed = "0".repeat(64);
    let mut text = format!(
        r#"{{"tape":10,"ir":{ir},"mode":"default","headless":false,"seed":"{seed}"}}
{{"seq":1,"ev":"issue","key":"{KEY}","b":"session.request_approval"}}
{{"e":"{KEY}","q":"digest","v":["b",true]}}"#,
    );
    for (marker, us) in [(2, 1), (4, 2)] {
        let prefix = crate::tape::prefix::load_prefix(&text, RecordMode::Default).unwrap();
        let mut cursor = PrefixCursor::new(&text, &prefix.loaded);
        cursor.record_honour(&prefix.loaded, KEY.to_owned());
        cursor.consume_event(&prefix.loaded, "issue", KEY, |_| true);
        cursor.consume_entry(&prefix.loaded, KEY);
        assert_eq!(cursor.first_unreached(), None);
        text.push('\n');
        text.push_str(&Event::Resume { us }.to_j(marker).text());
        for (offset, event) in cursor.buffer.into_iter().enumerate() {
            text.push('\n');
            text.push_str(&event.to_j(marker + offset as u64 + 1).text());
        }
    }
    assert_eq!(text.matches(r#""ev":"honoured""#).count(), 1);
    text.push_str(&format!("\n{{\"end\":\"{seed}\"}}"));
    let loaded = crate::tape::load(&text).unwrap();
    assert!(
        crate::tape::verify(
            &loaded,
            &mut std::collections::HashMap::new(),
            crate::tape::prefix::Verification::Complete,
        )
        .is_ok()
    );
}

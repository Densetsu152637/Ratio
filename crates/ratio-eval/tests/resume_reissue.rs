//! T8 F1 and G1: crash again during a retry from a joined journal.

mod support;
#[path = "resume_reissue/fixture.rs"]
mod fixture;

use std::sync::{Arc, Mutex};

use ratio_eval::frame::FrameCtx;
use ratio_eval::host::{EffectKey, Operation};
use ratio_eval::tape::{Resolution, Resolver};
use ratio_eval::Value;

use fixture::{Phase, entries, events, field, record, replay, resume};

const EMBED: &str = r#"
fn batched() -> Int {
  let texts = list.map(list.range(0, 17), |i: Int| text.repeat("ab", i + 1))
  list.len(model.embed(texts))
}

fn competing() -> Int {
  model.generate(prompt { task "synthetic hold" }, opts: { model: "default" })
  1
}

fn main() -> (Int, Int) {
  with { budget: { tokens: 16, model_calls: 8 } } {
    par { batched(); competing() }
  }
}
"#;

const OPERATION: &str = r#"
fn main() -> Str {
  memory.environment()
  "done"
}
"#;

#[derive(Default)]
struct RetryOperation(Mutex<Vec<EffectKey>>);

impl Resolver for RetryOperation {
    fn operation(&self, _: &FrameCtx, key: &EffectKey, call: &Operation) -> Resolution<Value> {
        assert_eq!(&*call.builtin, "memory.environment");
        self.0.lock().unwrap().push(key.clone());
        Resolution::Reissue
    }
}

#[test]
fn reissued_embed_gives_back_a_batch_and_survives_another_partial_admission() {
    let program = support::prepared(EMBED);
    let original = record(&program, Phase::EmbedFirst, "[17,1]");
    let [embed] = original.embeds.as_slice() else {
        panic!("expected one embedding host invocation");
    };
    let [competing] = original.models.as_slice() else {
        panic!("expected one competing model host invocation");
    };
    let key = embed.to_string();
    let next_batch = format!("{key}~1");
    let [original_second_batch] = events(&original.lines, "admit", &next_batch)[..] else {
        panic!("expected the original two-batch reservation");
    };
    let first_prefix = &original.lines[..=original_second_batch];
    assert_eq!(events(first_prefix, "admit", &key).len(), 1);
    assert!(events(first_prefix, "complete", &key).is_empty());
    assert!(entries(first_prefix, &key).is_empty());
    assert!(events(first_prefix, "admit", &competing.to_string()).is_empty());

    let policy = Arc::new(RetryOperation::default());
    let joined = resume(
        &program,
        first_prefix,
        Phase::CompetingFirst,
        31,
        policy.clone(),
        "[17,1]",
    );
    assert_eq!(joined.admitted_at_cut, Some(2));
    assert_eq!(joined.embeds.as_slice(), std::slice::from_ref(embed));
    assert_eq!(joined.models.as_slice(), std::slice::from_ref(competing));
    replay(&program, &joined.lines, "[17,1]");

    let suffix = &joined.lines[first_prefix.len()..];
    let retried = retry_after_wait(suffix, &key, &next_batch, &competing.to_string());
    assert_eq!(entries(&joined.lines, &key).len(), 1);

    let second_prefix = &joined.lines[..=first_prefix.len() + retried];
    assert_eq!(entries(second_prefix, &competing.to_string()).len(), 1);
    assert!(entries(second_prefix, &key).is_empty());
    let twice = resume(
        &program,
        second_prefix,
        Phase::Unblocked,
        47,
        policy.clone(),
        "[17,1]",
    );
    assert_eq!(
        twice.admitted_at_cut,
        Some(1),
        "only the post-wait admit counts"
    );
    assert_eq!(twice.embeds.as_slice(), std::slice::from_ref(embed));
    assert!(
        twice.models.is_empty(),
        "the committed competing reply must be replayed"
    );
    assert!(policy.0.lock().unwrap().is_empty());
    assert_eq!(entries(&twice.lines, &key).len(), 1);
    assert_eq!(events(&twice.lines, "interrupted", &key).len(), 2);
    let suffix = &twice.lines[second_prefix.len()..];
    let [readmit, ..] = events(suffix, "admit", &key)[..] else {
        panic!("expected fresh admission after the second interruption");
    };
    assert_eq!(
        reservation_tokens(&suffix[..readmit], "complete", &key),
        [3]
    );
    assert!(events(&suffix[..readmit], "complete", &next_batch).is_empty());
    assert_eq!(twice.lines.last(), original.lines.last());
    replay(&program, &twice.lines, "[17,1]");
}

fn retry_after_wait(suffix: &[String], key: &str, next_batch: &str, competing: &str) -> usize {
    let [interrupted] = events(suffix, "interrupted", key)[..] else {
        panic!("expected one interruption for the first embedding attempt");
    };
    assert_eq!(field(&suffix[interrupted], "how"), Some("reissued"));
    let [trial, retried] = events(suffix, "admit", key)[..] else {
        panic!("expected one tentative admission and one readmission");
    };
    let [second_batch] = events(suffix, "admit", next_batch)[..] else {
        panic!("expected one second-batch admission");
    };
    let [wait] = events(suffix, "wait", key)[..] else {
        panic!("expected exactly one wait for the competing reservation");
    };
    let [model_hold] = events(suffix, "admit", competing)[..] else {
        panic!("expected one competing model reservation");
    };
    let [model_completion] = events(suffix, "complete", competing)[..] else {
        panic!("expected the competing model reservation to settle");
    };
    assert!(interrupted < model_hold && model_hold < trial && trial < wait);
    assert!(wait < model_completion && model_completion < retried && retried < second_batch);

    // Of the 16 tokens, six are charged for both interrupted holds. The competing
    // reservation takes five, so only one three-token batch can be admitted.
    let settlement = &suffix[interrupted + 1..model_hold];
    assert_eq!(reservation_tokens(settlement, "complete", key), [3]);
    assert_eq!(reservation_tokens(settlement, "complete", next_batch), [3]);
    assert_eq!(reservation_tokens(suffix, "admit", competing), [5]);
    assert_eq!(reservation_tokens(suffix, "admit", key), [3, 3]);
    assert_eq!(
        reservation_tokens(&suffix[trial + 1..wait], "complete", key),
        [0]
    );
    assert_eq!(reservation_tokens(suffix, "complete", competing), [1]);
    retried
}

fn reservation_tokens(lines: &[String], event: &str, key: &str) -> Vec<u64> {
    let amount = if event == "admit" { "held" } else { "actual" };
    let amount_field = format!("\"{amount}\":{{");
    events(lines, event, key)
        .into_iter()
        .map(|index| {
            let (_, tail) = lines[index]
                .split_once(&amount_field)
                .expect("reservation amounts");
            let (amounts, _) = tail.split_once('}').expect("end of reservation amounts");
            amounts
                .split_once("\"tokens\":")
                .map_or(0, |(_, tokens)| {
                    tokens
                        .split(',')
                        .next()
                        .unwrap()
                        .parse()
                        .expect("token amount")
                })
        })
        .collect()
}

#[test]
fn twice_interrupted_operation_has_three_issues_and_one_answer() {
    let program = support::prepared(OPERATION);
    let original = record(&program, Phase::Unblocked, "\"done\"");
    let [operation] = original.operations.as_slice() else {
        panic!("expected one operation at the host");
    };
    let key = operation.to_string();
    let [first_issue] = events(&original.lines, "issue", &key)[..] else {
        panic!("expected the original write-ahead issue");
    };
    let policy = Arc::new(RetryOperation::default());
    let first_prefix = &original.lines[..=first_issue];
    let joined = resume(
        &program,
        first_prefix,
        Phase::Unblocked,
        31,
        policy.clone(),
        "\"done\"",
    );
    assert_eq!(joined.operations.as_slice(), std::slice::from_ref(operation));
    replay(&program, &joined.lines, "\"done\"");

    let [_, second_issue] = events(&joined.lines, "issue", &key)[..] else {
        panic!("expected one issue from each attempt");
    };
    assert!(second_issue > first_issue);
    let twice = resume(
        &program,
        &joined.lines[..=second_issue],
        Phase::Unblocked,
        47,
        policy.clone(),
        "\"done\"",
    );
    assert_eq!(twice.operations.as_slice(), std::slice::from_ref(operation));
    assert_eq!(
        policy.0.lock().unwrap().as_slice(),
        &[operation.clone(), operation.clone()]
    );

    let issues = events(&twice.lines, "issue", &key);
    let retries = events(&twice.lines, "interrupted", &key);
    let answers = entries(&twice.lines, &key);
    assert_eq!(issues.len(), 3);
    assert_eq!(retries.len(), 2);
    assert_eq!(answers.len(), 1);
    assert!(issues[0] < retries[0] && retries[0] < issues[1]);
    assert!(issues[1] < retries[1] && retries[1] < issues[2] && issues[2] < answers[0]);
    for issue in issues {
        assert_eq!(field(&twice.lines[issue], "b"), Some("memory.environment"));
    }
    for retry in retries {
        assert_eq!(field(&twice.lines[retry], "how"), Some("reissued"));
    }
    assert_eq!(twice.lines.last(), original.lines.last());
    replay(&program, &twice.lines, "\"done\"");
}

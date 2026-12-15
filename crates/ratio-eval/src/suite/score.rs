//! Scoring a run: the scorer's function in its own frame.

use std::sync::Arc;

use crate::frame::{Scope, Sees, Session, ToolSet};
use crate::host::Host;
use crate::machine::Outcome;
use crate::testing::{TestFiles, TestingHost};
use crate::value::Value;
use crate::{CancelToken, Limits, Prepared};

use super::entry::scorer_seed;
use super::spec::{Scorer, Task};
use super::stats::f;
use super::task::{Ran, error_kind_value};

/// `EvalTask` and `RunRecord` for the scorer.
fn scorer_args(s: &Prepared, task: &Task, ran: &Ran) -> Result<Vec<Value>, String> {
    let heap = crate::Heap::unmetered();
    let bad = |_| "the scorer's arguments could not be built".to_owned();
    let raw = crate::json::parse(&heap, &task.raw, crate::Labels::NONE)
        .map_err(|_| "the task's JSON".to_owned())?;
    let eval_task = Value::record(vec![
        ("id", Value::text(&task.id)),
        ("raw", raw),
        ("text", Value::text(&task.text)),
    ])
    .map_err(bad)?;
    let map_of = |pairs: Vec<(String, Value)>| -> Result<Value, String> {
        let mut m = crate::Map::empty();
        for (k, v) in pairs {
            m = m.insert(&heap, Value::text(&k), v).map_err(bad)?;
        }
        Ok(Value::new_map(m))
    };
    let error = match &ran.error {
        None => Value::none(),
        // The kind with its payload (`Denied { by }`, `Budget { which }`, `User { tag }`); a
        // `Question`'s text is not given, so that kind (never raised in an unattended run) is
        // `none`.
        Some(kind) => error_kind_value(s, kind, ran.detail.as_deref()).unwrap_or_else(Value::none),
    };
    let c = ran.counted;
    let i64_of = |x: u64| Value::int(i64::try_from(x).unwrap_or(i64::MAX));
    let spent = Value::record(vec![
        ("tokens", i64_of(c.input_tokens)),
        (
            "cost",
            Value::money(i64::try_from(c.cost).unwrap_or(i64::MAX)),
        ),
        (
            "wall",
            Value::duration(i64::try_from(ran.wall_ms.saturating_mul(1000)).unwrap_or(i64::MAX)),
        ),
        ("steps", i64_of(ran.steps)),
        ("model_calls", i64_of(c.model_calls)),
        ("tool_calls", i64_of(c.tool_calls)),
    ])
    .map_err(bad)?;
    let record = Value::record(vec![
        ("reply", ran.reply.clone()),
        ("ok", Value::bool(ran.ok)),
        ("error", error),
        (
            "scores",
            map_of(
                ran.notes
                    .scores
                    .iter()
                    .map(|(k, v)| (k.clone(), Value::float(*v)))
                    .collect(),
            )?,
        ),
        (
            "expectations",
            map_of(
                ran.notes
                    .expectations
                    .iter()
                    .map(|(k, v)| (k.clone(), Value::bool(*v)))
                    .collect(),
            )?,
        ),
        (
            "labels",
            map_of(
                ran.notes
                    .labels
                    .iter()
                    .map(|(k, v)| (k.clone(), Value::text(v)))
                    .collect(),
            )?,
        ),
        ("spent", spent),
    ])
    .map_err(bad)?;
    Ok(vec![eval_task, record])
}

/// Scores a run: the scorer's function in its own frame (no tools, `sees` empty), or the mean of
/// the run's own `eval.score`s.
pub(super) fn score(
    scorer: Option<&Scorer>,
    task: &Task,
    ran: &Ran,
) -> (Result<f64, String>, (u64, u64, u64)) {
    let Some(s) = scorer else {
        let scores = &ran.notes.scores;
        if scores.is_empty() {
            return (
                Err("the run recorded no `eval.score`".to_owned()),
                (0, 0, 0),
            );
        }
        return (
            Ok(scores.iter().map(|(_, v)| v).sum::<f64>() / f(scores.len() as u64)),
            (0, 0, 0),
        );
    };
    // The scorer's frame sees nothing: a labelled reply is refused as a frame without
    // `secrets` refuses any labelled value it would receive, and the run is an error. The text
    // never reaches the scorer, nor any model it would call.
    if !ran.reply.scan().is_empty() {
        return (
            Err("Denied { by: sees }: the reply is labelled and the scorer's frame does not see `secrets`".to_owned()),
            (0, 0, 0),
        );
    }
    let args = match scorer_args(&s.program, task, ran) {
        Ok(a) => a,
        Err(e) => return (Err(e), (0, 0, 0)),
    };
    let mut scope = Scope::session();
    scope.attended = false;
    scope.sees = Sees::NONE;
    scope.tools = ToolSet::none();
    let host = Arc::new(TestingHost::new(
        &s.program,
        "score",
        scope,
        scorer_seed(&task.id),
        TestFiles::None,
        false,
    ));
    if let Some((_, model)) = task.fixtures.iter().find(|(n, _)| n == "scorer_model")
        && let Err(e) = host.script_json(model)
    {
        return (
            Err(format!("`ratio_fixtures.scorer_model`: {e:?}")),
            (0, 0, 0),
        );
    }
    let session: Session = host.session();
    let eval = match crate::evaluate_with(
        Arc::clone(&s.program),
        s.entry,
        args,
        Limits::default(),
        CancelToken::new(),
        &session,
        Arc::clone(&host) as Arc<dyn Host>,
    ) {
        Ok(e) => e,
        Err(e) => return (Err(format!("the scorer could not start: {e:?}")), (0, 0, 0)),
    };
    let finished = crate::block_on(eval);
    let c = host.counted();
    let used = (c.model_calls, c.input_tokens + c.output_tokens, c.cost);
    let r = match &finished.outcome {
        Outcome::Returned(v) if !v.scan().is_empty() => {
            Err("the scorer's score is labelled: it depended on a secret".to_owned())
        }
        Outcome::Returned(v) => match v.as_float() {
            Some(x) if (0.0..=1.0).contains(&x) => Ok(x),
            Some(x) => Err(format!("the scorer gave {x}, outside 0..1")),
            None => Err("the scorer gave no Float".to_owned()),
        },
        Outcome::Raised(e) => Err(format!("the scorer raised {}", e.kind(&s.program))),
    };
    (r, used)
}

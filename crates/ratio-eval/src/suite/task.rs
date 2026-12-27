//! One task run: its host, its tape, its evaluation and what it gave its scorer.

use std::sync::Arc;
use std::time::Instant;

use crate::frame::{FrameOrigin, Scope, Session};
use crate::host::Host;
use crate::machine::Outcome;
use crate::tape::{RecordOptions, ReplayOptions, Tape, TapeHost};
use crate::testing::{Counted, HeadlessTask, RunNotes, TestFiles, TestingHost};
use crate::value::{Repr, Value};
use crate::{CancelToken, Limits, Prepared};

use super::entry::{entry_arg, entry_of, run_scope, run_seed};
use super::host::{LiveRun, RunHost};
use super::notes::NoteHost;
use super::spec::{EntryKind, Suite, Task};

/// The redaction key of suite tapes.
const TAPE_KEY: [u8; 32] = [0x5c; 32];

/// What a run gave its scorer.
pub(super) struct Ran {
    /// The reply's text with its labels: a labelled reply stays labelled up to the scorer.
    pub(super) reply: Value,
    pub(super) ok: bool,
    pub(super) error: Option<String>,
    /// The error's payload, by name, when the scorer's `ErrorKind` can carry it: the budget of
    /// `Budget`, what refused for `Denied`, the (unlabelled) tag of `User`.
    pub(super) detail: Option<String>,
    pub(super) notes: crate::testing::RunNotes,
    pub(super) counted: Counted,
    pub(super) steps: u64,
    pub(super) wall_ms: u64,
}

/// One run's fixed inputs: the prepared package, the suite and task it runs and the host kind.
struct RunSetup<'a> {
    p: &'a Arc<Prepared>,
    suite: &'a Suite,
    task: &'a Task,
    index: u32,
    host: &'a RunHost,
}

/// The host a run's tape records or replays, and what reads the run's notes once it is done.
type Inner = (Arc<dyn Host>, Box<dyn FnOnce() -> RunNotes + Send>);

/// Runs the package's entry once on `task`.
pub(super) fn run_task(
    p: &Arc<Prepared>,
    package: &str,
    suite: &Suite,
    task: &Task,
    index: u32,
    host: &RunHost,
) -> Result<(Ran, Option<String>, Option<String>), String> {
    let run = RunSetup {
        p,
        suite,
        task,
        index,
        host,
    };
    let (entry, ty, origin) = entry_of(p, package, suite.entry)?;
    let arg = entry_arg(p, suite.entry, ty, task)?;
    let seed = run_seed(&suite.name, &task.id, index);
    let scope = run_scope(suite.budget);
    let session = Session {
        scope: scope.clone(),
        root: "turn".into(),
    };
    let (inner, notes) = run.inner_host(scope, seed, origin)?;
    let tape = run.tape_host(inner)?;
    // A replay answers from the tape without calling the host under it, so the run's notes
    // (`eval.score` and the like) are taken above the tape, from the calls the program makes.
    let (entry_host, notes): Inner = if let RunHost::Replay(_) = host {
        let recorder = Arc::new(NoteHost::new(Arc::clone(&tape) as Arc<dyn Host>));
        (
            Arc::clone(&recorder) as Arc<dyn Host>,
            Box::new(move || recorder.notes()),
        )
    } else {
        (Arc::clone(&tape) as Arc<dyn Host>, notes)
    };
    let limits = Limits {
        steps: suite.steps.unwrap_or(Limits::default().steps),
        ..Limits::default()
    };
    let started = Instant::now();
    let eval = crate::evaluate_with(
        Arc::clone(p),
        entry,
        vec![arg],
        limits,
        CancelToken::new(),
        &session,
        entry_host,
    )
    .map_err(|e| format!("the entry could not start: {e:?}"))?
    .with_tape(Arc::clone(&tape) as Arc<dyn Tape>);
    let finished = crate::block_on(eval);
    let wall_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let (reply, ok, error, stop) = reply_of(p, suite.entry, &finished.outcome);
    let detail = match &finished.outcome {
        Outcome::Raised(e) => error_detail(p, e),
        Outcome::Returned(_) => None,
    };
    // What the run used, from its tape's completions: the same whether recorded or replayed.
    let text = match host {
        RunHost::Scripted { .. } | RunHost::Live { .. } => tape.tape(),
        RunHost::Replay(tapes) => tapes(&task.id, index).unwrap_or_default(),
    };
    let counted = tape_spent(&text);
    let kept = match host {
        RunHost::Scripted { keep: true } | RunHost::Live { keep: true, .. } => Some(text),
        _ => None,
    };
    Ok((
        Ran {
            reply,
            ok,
            error,
            detail,
            notes: notes(),
            counted,
            steps: finished.steps,
            wall_ms,
        },
        stop,
        kept,
    ))
}

impl RunSetup<'_> {
    /// The host under the tape: a live host the caller made, or the testing host answering
    /// from the task's scripted model fixture (or from nothing, for a replay).
    fn inner_host(
        &self,
        scope: Scope,
        seed: [u8; 32],
        origin: FrameOrigin,
    ) -> Result<Inner, String> {
        let (p, suite, task, index) = (self.p, self.suite, self.task, self.index);
        if let RunHost::Live { make, .. } = self.host {
            let live = make(&LiveRun {
                suite,
                task,
                index,
                seed,
                scope,
                origin,
            })
            .map_err(|e| format!("task `{}` run {index}: {e}", task.id))?;
            let recorder = Arc::new(NoteHost::new(live.host));
            return Ok((
                Arc::clone(&recorder) as Arc<dyn Host>,
                Box::new(move || recorder.notes()),
            ));
        }
        let testing = Arc::new(
            TestingHost::new(p, "turn", scope, seed, TestFiles::None, false).headless(
                HeadlessTask {
                    id: task.id.clone(),
                    text: task.text.clone(),
                    raw: task.raw.clone(),
                    fixtures: task.fixtures.clone(),
                },
            ),
        );
        testing.scripted().start_entry(origin);
        if let RunHost::Scripted { .. } = self.host
            && let Some((_, model)) = task.fixtures.iter().find(|(n, _)| n == "model")
        {
            testing
                .script_json(model)
                .map_err(|e| format!("task `{}`: its `ratio_fixtures.model`: {e:?}", task.id))?;
        }
        Ok((
            Arc::clone(&testing) as Arc<dyn Host>,
            Box::new(move || testing.recorded()),
        ))
    }

    /// The tape over `inner`: recording, or replaying the run's recorded tape strictly.
    fn tape_host(&self, inner: Arc<dyn Host>) -> Result<Arc<TapeHost>, String> {
        let (task, index) = (self.task, self.index);
        match self.host {
            RunHost::Scripted { .. } | RunHost::Live { .. } => Ok(Arc::new(TapeHost::record(
                inner,
                RecordOptions::new(TAPE_KEY).map_err(|e| e.0)?,
            ))),
            RunHost::Replay(tapes) => {
                let text = tapes(&task.id, index)
                    .ok_or_else(|| format!("no tape for task `{}` run {index}", task.id))?;
                Ok(Arc::new(
                    TapeHost::replay(inner, &text, ReplayOptions::default())
                        .map_err(|e| format!("task `{}` run {index}: {}", task.id, e.0))?,
                ))
            }
        }
    }
}

/// What the entry gave back, as the run's reply, whether it succeeded, the error's kind and
/// the stop reason of a turn that did not finish.
fn reply_of(
    p: &Prepared,
    entry: EntryKind,
    outcome: &Outcome,
) -> (Value, bool, Option<String>, Option<String>) {
    match outcome {
        Outcome::Returned(v) => {
            // `field` keeps the record's labels on the field; the text keeps its own.
            let reply = v
                .field("text")
                .filter(|t| t.as_text().is_some())
                .unwrap_or_else(|| Value::text(""));
            match entry {
                EntryKind::Turn => {
                    let status = v.field("status").and_then(|s| match s.repr {
                        Repr::Variant(e, i, _) => p
                            .enums
                            .get(e as usize)
                            .and_then(|en| en.variants.get(i as usize))
                            .map(|x| x.name.to_string()),
                        _ => None,
                    });
                    let done = status.as_deref() == Some("done");
                    (
                        reply,
                        done,
                        None,
                        (!done).then(|| status.unwrap_or_default()),
                    )
                }
                EntryKind::Task => {
                    let ok = v.field("ok").and_then(|o| o.as_bool()).unwrap_or(false);
                    (reply, ok, None, None)
                }
            }
        }
        Outcome::Raised(e) => (Value::text(""), false, Some(e.kind(p)), None),
    }
}

/// The payload of a raised error, by name, for the kinds whose payload is a closed name or a
/// tag the program itself chose (never a label-carrying value, never a `Question`'s text).
fn error_detail(p: &Prepared, e: &crate::error::RtError) -> Option<String> {
    match e.kind(p).as_str() {
        "Budget" => e.budget(p),
        "Denied" => e.denied_by(p),
        "User" => {
            let kind = e.value().field("kind")?;
            let Repr::VariantP(v) = &kind.repr else {
                return None;
            };
            let tag = v.payload.field("tag")?;
            tag.scan()
                .is_empty()
                .then(|| tag.as_text().map(str::to_owned))?
        }
        _ => None,
    }
}

/// The scorer program's `ErrorKind` value for the kind `name` and its payload `detail`, or
/// `None` when the kind's payload cannot be given (a `Question`'s text, a labelled tag).
pub(super) fn error_kind_value(s: &Prepared, name: &str, detail: Option<&str>) -> Option<Value> {
    let heap = crate::Heap::unmetered();
    let ek = s.rt.error_kind;
    let index = s.enums[ek as usize].variant(name)?;
    let payload = if s.enums[ek as usize].variants[index as usize]
        .payload
        .is_none()
    {
        None
    } else {
        let layout = s.layout_of(ek, index)?;
        let field = match name {
            "Budget" | "Denied" => {
                let en = if name == "Budget" {
                    s.rt.budget_kind
                } else {
                    s.rt.denied_by
                };
                let v = s.enums[en as usize].variant(detail?)?;
                Value::new_variant(&heap, en, v, s.variant_weight(en, v), None).ok()?
            }
            "User" => Value::text(detail?),
            _ => return None,
        };
        Some(Value::new_record(&heap, Arc::clone(layout), vec![field]).ok()?)
    };
    Value::new_variant(&heap, ek, index, s.variant_weight(ek, index), payload).ok()
}

/// A reply as a report shows it: its text, or `[secret: <digest>]` when it is labelled (the
/// digest keyed, as a tape's redaction digests are, so it names the text without revealing it).
pub(super) fn shown_reply(reply: &Value) -> String {
    let text = reply.as_text().unwrap_or_default();
    if reply.scan().is_empty() {
        text.to_owned()
    } else {
        format!(
            "[secret: {}]",
            crate::tape::redaction_digest(&TAPE_KEY, text.as_bytes()).hex()
        )
    }
}

/// What a tape's completions charged: tokens (in `input_tokens`), cost and calls.
fn tape_spent(text: &str) -> Counted {
    let mut c = Counted::default();
    for line in text.lines() {
        if !line.contains("\"ev\":\"complete\"") {
            continue;
        }
        let Ok(j) = crate::tape::json::parse(line) else {
            continue;
        };
        let Some(actual) = j.get("actual") else {
            continue;
        };
        let n = |k: &str| actual.uint(k).unwrap_or(0);
        c.input_tokens += n("tokens");
        c.cost += n("cost");
        c.model_calls += n("model_calls");
        c.tool_calls += n("tool_calls");
    }
    c
}

//! Host starts and committed answers for in-process synthetic restart probes.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::{Arc, Mutex};

use crate::frame::FrameCtx;
use crate::host::bridge::Call;
use crate::host::{
    ChatRequest, ConvId, EffectKey, HostError, ModelRequest, ModelResponse, Operation,
    ToolInvocation, ToolOutcome,
};
use crate::tape::{Resolution, Resolver};
use crate::value::Value;

use super::lock;

/// Distinguishes host call classes that share a response type.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Kind {
    Tool,
    Operation,
    Model,
    Chat,
    Approval,
    Embed,
    Count,
    Stream,
    Question,
}

impl Kind {
    fn allows_policy_reissue(self) -> bool {
        matches!(self, Self::Model | Self::Embed | Self::Count | Self::Stream)
    }
}

/// Full typed identities from the scheduler's reissue decisions for one restart.
#[derive(Default)]
pub(super) struct Reissues(Mutex<BTreeMap<Kind, BTreeSet<EffectKey>>>);

impl Reissues {
    /// Records only the call classes for which a repeated start can be accepted.
    pub(super) fn record(&self, key: EffectKey, call: &Call) {
        let kind = match call {
            Call::Model(_) => Kind::Model,
            Call::Embed(..) => Kind::Embed,
            Call::Count(..) => Kind::Count,
            Call::Stream(_) => Kind::Stream,
            _ => return,
        };
        self.insert(kind, key);
    }

    fn insert(&self, kind: Kind, key: EffectKey) {
        lock(&self.0).entry(kind).or_default().insert(key);
    }
}

enum Answer {
    Tool(Result<ToolOutcome, HostError>),
    Operation(Result<Value, HostError>),
    Model(Result<ModelResponse, HostError>),
    Approval(Result<bool, HostError>),
    Question(Result<Value, HostError>),
}

#[derive(Clone, Default)]
struct Attempt {
    starts: u32,
    answer: Option<Arc<Answer>>,
    inconsistent: bool,
}

/// Mutable history for one host, initialized from its cut when resuming.
#[derive(Default)]
pub(super) struct Attempts(Mutex<History>);

/// Immutable cut-local evidence. Snapshots share payloads with the live host.
#[derive(Clone, Default)]
pub(super) struct History(Arc<StartedCalls>);

type StartedCalls = BTreeMap<Kind, BTreeMap<EffectKey, Attempt>>;

impl Attempts {
    /// Records a real host invocation at the host boundary.
    pub(super) fn start(&self, key: &EffectKey, kind: Kind) {
        self.update(key, kind, |attempt| {
            attempt.starts = attempt.starts.saturating_add(1);
        });
    }

    /// Records a committed tool result.
    pub(super) fn tool(&self, key: &EffectKey, answer: &Result<ToolOutcome, HostError>) {
        self.commit(key, Kind::Tool, Answer::Tool(answer.clone()));
    }

    /// Records a committed operation result.
    pub(super) fn operation(&self, key: &EffectKey, answer: &Result<Value, HostError>) {
        self.commit(key, Kind::Operation, Answer::Operation(answer.clone()));
    }

    /// Records a committed generation result.
    pub(super) fn model(&self, key: &EffectKey, answer: &Result<ModelResponse, HostError>) {
        self.commit(key, Kind::Model, Answer::Model(answer.clone()));
    }

    /// Records a committed chat result.
    pub(super) fn chat(&self, key: &EffectKey, answer: &Result<ModelResponse, HostError>) {
        self.commit(key, Kind::Chat, Answer::Model(answer.clone()));
    }

    /// Records a committed synthetic approval result.
    pub(super) fn approval(&self, key: &EffectKey, answer: &Result<bool, HostError>) {
        self.commit(key, Kind::Approval, Answer::Approval(answer.clone()));
    }

    /// Records a committed synthetic question result.
    pub(super) fn question(&self, key: &EffectKey, answer: &Result<Value, HostError>) {
        self.commit(key, Kind::Question, Answer::Question(answer.clone()));
    }

    /// Freezes the starts and answers visible at one cut.
    pub(super) fn snapshot(&self) -> History {
        lock(&self.0).clone()
    }

    /// Continues recording without modifying the checkpoint's history.
    pub(super) fn from_history(history: &History) -> Self {
        Self(Mutex::new(history.clone()))
    }

    fn commit(&self, key: &EffectKey, kind: Kind, answer: Answer) {
        self.update(key, kind, |attempt| {
            if attempt.starts == 0 || attempt.answer.is_some() {
                attempt.inconsistent = true;
            } else {
                attempt.answer = Some(Arc::new(answer));
            }
        });
    }

    fn update(&self, key: &EffectKey, kind: Kind, update: impl FnOnce(&mut Attempt)) {
        let mut history = lock(&self.0);
        let by_key = Arc::make_mut(&mut history.0).entry(kind).or_default();
        update(by_key.entry(key.clone()).or_default());
    }
}

impl History {
    /// Supplies the synthetic host's prior answer without consuming an approval script.
    pub(super) fn prompt_approval(&self, key: &EffectKey) -> Option<Result<bool, HostError>> {
        match self.committed(key, Kind::Approval)? {
            Answer::Approval(answer) => Some(answer.clone()),
            _ => None,
        }
    }

    /// Supplies the synthetic host's prior answer without consuming a question script.
    pub(super) fn prompt_question(&self, key: &EffectKey) -> Option<Result<Value, HostError>> {
        match self.committed(key, Kind::Question)? {
            Answer::Question(answer) => Some(answer.clone()),
            _ => None,
        }
    }

    /// Rejects lost inherited starts, conflicting commits, or repeated real invocations.
    pub(super) fn verify(&self, after: &History) -> Result<(), String> {
        self.verify_starts(after, |_, _, _| false)?;
        if after
            .0
            .values()
            .flat_map(BTreeMap::values)
            .any(|call| call.starts > 1)
        {
            return Err("repeated inherited host invocation".to_owned());
        }
        Ok(())
    }

    /// Allows one additional start only when the suffix proves a permitted policy reissue.
    pub(super) fn verify_resume(
        &self,
        after: &History,
        reissues: &Reissues,
        markers: &HashSet<String>,
    ) -> Result<(), String> {
        let observed = lock(&reissues.0);
        self.verify_starts(after, |key, kind, inherited| {
            // A committed model answer comes from its journal. The textual marker
            // checks serialization after the full identity has been established.
            kind.allows_policy_reissue()
                && inherited.answer.is_none()
                && observed.get(&kind).is_some_and(|keys| keys.contains(key))
                && markers.contains(&key.to_string())
        })
    }

    fn verify_starts(
        &self,
        after: &History,
        permits_repeat: impl Fn(&EffectKey, Kind, &Attempt) -> bool,
    ) -> Result<(), String> {
        for (kind, before) in self.0.iter() {
            for (key, attempt) in before {
                if after.attempt(key, *kind).is_none_or(|current| {
                    current.starts < attempt.starts || !retains_answer(attempt, current)
                }) {
                    return Err(format!("lost inherited {kind:?} host history"));
                }
            }
        }
        for (kind, attempts) in after.0.iter() {
            for (key, attempt) in attempts {
                let inherited = self.attempt(key, *kind);
                let previous = inherited.map_or(0, |record| record.starts);
                let added = attempt.starts - previous;
                if (attempt.starts > 1 && !kind.allows_policy_reissue())
                    || added > 1
                    || (added == 1
                        && inherited.is_some_and(|record| !permits_repeat(key, *kind, record)))
                {
                    return Err(format!("repeated {kind:?} host invocation"));
                }
                if attempt.inconsistent {
                    return Err(format!("inconsistent {kind:?} host commit"));
                }
            }
        }
        Ok(())
    }

    /// No start or answer was added to the copy-on-write history during this restart.
    pub(super) fn unchanged(&self, after: &Self) -> bool {
        Arc::ptr_eq(&self.0, &after.0)
    }

    pub(super) fn unstarted_model_reissue(&self, reissues: &Reissues) -> Option<String> {
        let observed = lock(&reissues.0);
        let keys = observed.get(&Kind::Model)?;
        let key = keys.first()?;
        (observed.len() == 1 && keys.len() == 1 && self.attempt(key, Kind::Model).is_none())
            .then(|| key.to_string())
    }

    fn attempt(&self, key: &EffectKey, kind: Kind) -> Option<&Attempt> {
        self.0.get(&kind)?.get(key)
    }

    fn committed(&self, key: &EffectKey, kind: Kind) -> Option<&Answer> {
        let attempt = self.attempt(key, kind)?;
        if attempt.starts > 0 && !attempt.inconsistent {
            attempt.answer.as_deref()
        } else {
            None
        }
    }

    fn resolve<T: Clone>(
        &self,
        key: &EffectKey,
        kind: Kind,
        extract: impl FnOnce(&Answer) -> Option<&Result<T, HostError>>,
    ) -> Resolution<T> {
        if self.attempt(key, kind).is_none() {
            return Resolution::Reissue;
        }
        self.committed(key, kind)
            .and_then(extract)
            .map_or(Resolution::Unknown, |answer| {
                Resolution::Answer(answer.clone())
            })
    }
}

impl Resolver for History {
    fn tool(&self, _: &FrameCtx, key: &EffectKey, _: &ToolInvocation) -> Resolution<ToolOutcome> {
        self.resolve(key, Kind::Tool, |answer| match answer {
            Answer::Tool(outcome) => Some(outcome),
            _ => None,
        })
    }

    fn generate(
        &self,
        _: &FrameCtx,
        key: &EffectKey,
        _: &ModelRequest,
    ) -> Resolution<ModelResponse> {
        self.resolve(key, Kind::Model, model_answer)
    }

    fn chat(
        &self,
        _: &FrameCtx,
        key: &EffectKey,
        _: ConvId,
        _: &ChatRequest,
    ) -> Resolution<ModelResponse> {
        self.resolve(key, Kind::Chat, model_answer)
    }

    fn operation(&self, _: &FrameCtx, key: &EffectKey, _: &Operation) -> Resolution<Value> {
        self.resolve(key, Kind::Operation, |answer| match answer {
            Answer::Operation(value) => Some(value),
            _ => None,
        })
    }

    // Keep AskLive. Only the synthetic TestingHost may return the fixture's prior answer.
}

fn retains_answer(before: &Attempt, after: &Attempt) -> bool {
    before.answer.as_ref().is_none_or(|answer| {
        after
            .answer
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(answer, current))
    })
}

fn model_answer(answer: &Answer) -> Option<&Result<ModelResponse, HostError>> {
    match answer {
        Answer::Model(reply) => Some(reply),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(ir_hash_byte: u8) -> EffectKey {
        EffectKey {
            frame: Arc::from("turn"),
            branch: Arc::from("branch"),
            site: ([ir_hash_byte; 32], 1),
            occurrence: 0,
        }
    }

    #[test]
    fn refuses_repeat_tool_start_even_when_the_outcome_is_unchanged() {
        let key = key(1);
        let host = Attempts::default();
        let reply = Ok(ToolOutcome {
            value: Value::text("fixture"),
        });
        host.start(&key, Kind::Tool);
        host.tool(&key, &reply);

        let cut = host.snapshot();
        let resumed = Attempts::from_history(&cut);
        let second_cut = resumed.snapshot();
        assert!(cut.verify(&second_cut).is_ok());
        let resumed_again = Attempts::from_history(&second_cut);
        resumed_again.start(&key, Kind::Tool);
        resumed_again.tool(&key, &reply);
        assert_eq!(
            second_cut.verify(&resumed_again.snapshot()).unwrap_err(),
            "repeated Tool host invocation"
        );
    }

    #[test]
    fn resolves_only_same_kind_and_full_key_with_a_cut_local_commit() {
        let known = key(1);
        let different_hash = key(2);
        assert_eq!(known.to_string(), different_hash.to_string());
        let host = Attempts::default();
        host.start(&known, Kind::Chat);
        let pending = host.snapshot();
        host.chat(&known, &Ok(ModelResponse::default()));
        let committed = host.snapshot();

        assert!(matches!(
            pending.resolve(&known, Kind::Chat, model_answer),
            Resolution::Unknown
        ));
        assert!(matches!(
            committed.resolve(&known, Kind::Chat, model_answer),
            Resolution::Answer(Ok(_))
        ));
        assert!(matches!(
            committed.resolve(&known, Kind::Model, model_answer),
            Resolution::Reissue
        ));
        assert!(matches!(
            committed.resolve(&different_hash, Kind::Chat, model_answer),
            Resolution::Reissue
        ));
    }

    #[test]
    fn allows_only_proven_policy_reissues_of_inherited_starts() {
        let first = key(1);
        let initial = Attempts::default();
        initial.start(&first, Kind::Embed);
        let cut = initial.snapshot();
        let resumed = Attempts::from_history(&cut);
        resumed.start(&first, Kind::Embed);

        let after = resumed.snapshot();
        let marker = HashSet::from([first.to_string()]);
        let reissues = Reissues::default();
        assert!(cut.verify_resume(&after, &reissues, &marker).is_err());

        reissues.record(first, &Call::Embed(Vec::new(), None));
        assert!(
            cut.verify_resume(&after, &reissues, &HashSet::new())
                .is_err()
        );
        assert!(cut.verify_resume(&after, &reissues, &marker).is_ok());
        assert!(
            after
                .verify_resume(&after, &Reissues::default(), &HashSet::new())
                .is_ok()
        );
    }

    #[test]
    fn denies_repeated_start_when_the_marker_names_an_unstarted_collision() {
        let started = key(1);
        let unstarted = key(2);
        assert_eq!(started.to_string(), unstarted.to_string());
        let host = Attempts::default();
        host.start(&started, Kind::Embed);
        let cut = host.snapshot();

        // The scheduler reissued the other call, which was refused before its host start.
        let markers = HashSet::from([unstarted.to_string()]);
        let reissues = Reissues::default();
        reissues.record(unstarted, &Call::Embed(Vec::new(), None));
        host.start(&started, Kind::Embed);

        assert_eq!(
            cut.verify_resume(&host.snapshot(), &reissues, &markers)
                .unwrap_err(),
            "repeated Embed host invocation"
        );
    }

    #[test]
    fn cannot_use_reissue_marker_for_an_operation() {
        let key = key(1);
        let host = Attempts::default();
        host.start(&key, Kind::Operation);
        let cut = host.snapshot();
        host.start(&key, Kind::Operation);
        let marker = HashSet::from([key.to_string()]);

        let reissues = Reissues::default();
        reissues.insert(Kind::Operation, key);
        assert!(
            cut.verify_resume(&host.snapshot(), &reissues, &marker)
                .is_err()
        );
    }

    #[test]
    fn prompt_history_is_isolated_from_later_answers() {
        let key = key(1);
        let host = Attempts::default();
        host.start(&key, Kind::Approval);
        host.start(&key, Kind::Question);
        let pending = host.snapshot();
        host.approval(&key, &Ok(false));
        host.question(&key, &Ok(Value::text("fixture")));
        let committed = host.snapshot();

        assert!(pending.prompt_approval(&key).is_none());
        assert!(pending.prompt_question(&key).is_none());
        assert!(matches!(committed.prompt_approval(&key), Some(Ok(false))));
        assert!(matches!(committed.prompt_question(&key), Some(Ok(_))));
    }
}

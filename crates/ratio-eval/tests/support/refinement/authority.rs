//! In-memory authority for the scripted refinement host.

use std::collections::BTreeSet;
use std::ops::Range;
use std::sync::Arc;

use ratio_eval::Value;
use ratio_eval::commitments::refinement::{
    Answer, Atom, Binding, Evidence, Field, FieldSpec, Origin, Shape, Snapshot, Trust, Visible,
    begin_fields, commit_answer,
};
use ratio_eval::commitments::store::Store;
use ratio_eval::commitments::{CommitmentCaps, KeySet};
use ratio_eval::frame::FrameOrigin;
use ratio_eval::host::{DeniedBy, EffectKey, HostError, Operation};

pub(super) const COUNT: &str = "key:count";
pub(super) const MODE: &str = "key:mode";
const AUTHOR: &str = "planner";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct BoundEffect {
    pub turn: u64,
    pub origin: FrameOrigin,
    pub key: EffectKey,
}

#[derive(Debug)]
enum ResultRecord {
    Begin {
        fields: Vec<FieldSpec>,
        snapshot: Arc<Snapshot>,
    },
    Commit {
        begin: usize,
        answer: Answer,
        journal: Range<usize>,
    },
}

#[derive(Debug)]
struct Receipt {
    effect: BoundEffect,
    result: ResultRecord,
}

#[derive(Debug)]
pub(super) struct Journal {
    pub store: Store,
    root_accepted: BTreeSet<String>,
    tools: Visible,
    receipts: Vec<Receipt>,
}

impl Journal {
    pub(super) fn new(citation: &str, revision: u64) -> Self {
        let mut store = Store::new();
        let root_accepted = [
            seed_decision(&mut store, COUNT, "4"),
            seed_decision(&mut store, MODE, "fast"),
        ]
        .into_iter()
        .collect();
        Self {
            store,
            root_accepted,
            tools: Visible::from([(
                citation.to_owned(),
                Evidence {
                    origin: Origin::Tool { revision },
                    trust: Trust::Trusted,
                },
            )]),
            receipts: Vec::new(),
        }
    }

    pub(super) fn begin(
        &mut self,
        effect: BoundEffect,
        caps: &CommitmentCaps,
        op: &Operation,
    ) -> Result<Value, HostError> {
        let fields = begin_fields(op).map_err(invalid)?;
        check_keys(caps, fields.iter().map(|field| field.key.as_str()))?;
        let (bindings, visible) = self.resolve_fields(caps, &fields)?;
        let snapshot = self
            .store
            .snapshot(AUTHOR, &bindings, &visible, &caps.reads, &caps.writes)
            .map_err(invalid)?;
        Ok(self.record(
            effect,
            ResultRecord::Begin {
                fields,
                snapshot: Arc::new(snapshot),
            },
        ))
    }

    fn resolve_fields(
        &self,
        caps: &CommitmentCaps,
        fields: &[FieldSpec],
    ) -> Result<(Vec<Binding>, Visible), HostError> {
        let rows = self
            .store
            .read(&caps.reads)
            .elements()
            .expect("journal rows");
        let mut visible = self.tools.clone();
        let mut bindings = Vec::new();
        for field in fields {
            let row = rows
                .iter()
                .rfind(|row| {
                    text(row, "key").as_deref() == Some(field.key.as_str())
                        && text(row, "kind").as_deref() == Some("decision")
                        && text(row, "status").as_deref() == Some("accepted")
                })
                .ok_or_else(|| invalid("no accepted decision for the refinement key"))?;
            let target = text(row, "id").expect("commitment id");
            let statement = text(row, "statement").expect("decision statement");
            let trust = if self.root_accepted.contains(&target) {
                Trust::RootAccepted
            } else if text(row, "taint").as_deref() == Some("trusted") {
                Trust::Trusted
            } else {
                return Err(invalid("decision has no trusted provenance"));
            };
            let value = match field.shape {
                Shape::Integer => Atom::Integer(
                    statement
                        .parse()
                        .map_err(|_| invalid("decision statement is not an integer"))?,
                ),
                Shape::Choice(_) | Shape::Identifier | Shape::Path => Atom::Text(statement),
            };
            let epoch = row.field("epoch").and_then(|v| v.as_int()).expect("epoch");
            visible.insert(
                target.clone(),
                Evidence {
                    origin: Origin::Commitment {
                        key: field.key.clone(),
                        epoch,
                    },
                    trust,
                },
            );
            bindings.push(Binding {
                field: field.field.clone(),
                target,
                shape: field.shape.clone(),
                value,
                tool_argument: false,
                public: true,
            });
        }
        Ok((bindings, visible))
    }

    pub(super) fn commit(
        &mut self,
        effect: BoundEffect,
        caps: &CommitmentCaps,
        op: &Operation,
    ) -> Result<Value, HostError> {
        let (token, answer) = commit_answer(op).map_err(invalid)?;
        let begin = parse_token(&Value::text(&token))?;
        let snapshot = self.commit_snapshot(&effect, caps, begin)?;
        let start = self.store.journal().len();
        let mut current = snapshot.visible().clone();
        // Commitment provenance and freshness are revalidated by Store against its live
        // indices. Tool evidence comes from the current host view under the same lock.
        current.retain(|_, evidence| matches!(evidence.origin, Origin::Commitment { .. }));
        current.extend(self.tools.clone());
        self.store
            .commit_refinement(
                AUTHOR,
                &snapshot,
                &current,
                &answer,
                &caps.reads,
                &caps.writes,
            )
            .map_err(invalid)?;
        let journal = start..self.store.journal().len();
        Ok(self.record(
            effect,
            ResultRecord::Commit {
                begin,
                answer,
                journal,
            },
        ))
    }

    fn commit_snapshot(
        &self,
        effect: &BoundEffect,
        caps: &CommitmentCaps,
        begin: usize,
    ) -> Result<Arc<Snapshot>, HostError> {
        let (index, receipt) = self
            .receipts
            .iter()
            .enumerate()
            .rev()
            .find(|(_, row)| {
                row.effect.turn == effect.turn
                    && row.effect.origin == effect.origin
                    && row.effect.key.frame == effect.key.frame
                    && row.effect.key.site == effect.key.site
                    && row.effect.key.branch == effect.key.branch
                    && row.effect.key.occurrence < effect.key.occurrence
            })
            .ok_or_else(|| invalid("no begin receipt on this call"))?;
        let ResultRecord::Begin { snapshot, .. } = &receipt.result else {
            return Err(invalid("the begin receipt was already committed"));
        };
        if begin != index {
            return Err(invalid("commit did not supply the pending begin receipt"));
        }
        check_keys(caps, snapshot.fields().values().map(Field::key))?;
        Ok(Arc::clone(snapshot))
    }

    pub(super) fn snapshot(
        &self,
        effect: &BoundEffect,
        caps: &CommitmentCaps,
        op: &Operation,
        token: &Value,
    ) -> Result<Arc<Snapshot>, HostError> {
        let wanted = begin_fields(op).map_err(invalid)?;
        let row = self.lookup(effect, token)?;
        let ResultRecord::Begin { fields, snapshot } = &row.result else {
            return Err(invalid("receipt is not a begin result"));
        };
        if wanted != *fields {
            return Err(invalid("receipt belongs to another begin operation"));
        }
        check_keys(caps, fields.iter().map(|field| field.key.as_str()))?;
        Ok(Arc::clone(snapshot))
    }

    pub(super) fn verify_commit(
        &self,
        effect: &BoundEffect,
        caps: &CommitmentCaps,
        op: &Operation,
        token: &Value,
    ) -> Result<(), HostError> {
        let (wanted_begin, wanted_answer) = commit_answer(op).map_err(invalid)?;
        let row = self.lookup(effect, token)?;
        let ResultRecord::Commit {
            begin,
            answer,
            journal,
        } = &row.result
        else {
            return Err(invalid("receipt is not a commit result"));
        };
        if parse_token(&Value::text(&wanted_begin))? != *begin
            || wanted_answer != *answer
            || journal.is_empty()
            || self.store.journal().get(journal.clone()).is_none()
        {
            return Err(invalid("receipt does not authenticate this commit"));
        }
        self.commit_snapshot(effect, caps, *begin)?;
        Ok(())
    }

    fn lookup(&self, effect: &BoundEffect, token: &Value) -> Result<&Receipt, HostError> {
        self.receipts
            .get(parse_token(token)?)
            .filter(|row| row.effect == *effect)
            .ok_or_else(|| invalid("receipt has no record for this exact turn, frame, and effect"))
    }

    pub(super) fn ensure_new(&self, effect: &BoundEffect) -> Result<(), HostError> {
        if self.receipts.iter().any(|row| row.effect == *effect) {
            return Err(invalid("a private operation cannot be issued twice"));
        }
        Ok(())
    }

    fn record(&mut self, effect: BoundEffect, result: ResultRecord) -> Value {
        let token = Value::text(&format!("receipt-{}", self.receipts.len()));
        self.receipts.push(Receipt { effect, result });
        token
    }
}

fn parse_token(token: &Value) -> Result<usize, HostError> {
    let Some(raw) = token.as_text().filter(|_| token.labels().is_empty()) else {
        return Err(invalid("expected a plain text receipt"));
    };
    let index: usize = raw
        .strip_prefix("receipt-")
        .and_then(|value| value.parse().ok())
        .ok_or_else(|| invalid("invalid receipt token"))?;
    if format!("receipt-{index}") != raw {
        return Err(invalid("noncanonical receipt token"));
    }
    Ok(index)
}

fn check_keys<'a>(
    caps: &CommitmentCaps,
    keys: impl IntoIterator<Item = &'a str>,
) -> Result<(), HostError> {
    for key in keys {
        if !caps.reads.has(key) || !caps.writes.has(key) {
            return Err(HostError::Denied {
                by: DeniedBy::Attenuation,
                message: format!("no read and write authority for {key}"),
            });
        }
    }
    Ok(())
}

fn seed_decision(store: &mut Store, key: &str, statement: &str) -> String {
    let author = Arc::from(AUTHOR);
    let proposal = store
        .propose(
            &author,
            Arc::from(key),
            Arc::from("decision"),
            Value::text(statement),
            Vec::new(),
            Arc::from("untrusted"),
        )
        .expect("the fixture can propose a decision");
    let id = text(&proposal, "id").expect("the proposal has an id");
    let epoch = proposal
        .field("epoch")
        .and_then(|v| v.as_int())
        .expect("epoch");
    store
        .cas(&author, &id, epoch, Arc::from("accepted"), &KeySet::All)
        .expect("the fixture root can accept a decision");
    id
}

fn text(row: &Value, field: &str) -> Option<String> {
    row.field(field)?.as_text().map(str::to_owned)
}

pub(super) fn invalid(message: impl Into<String>) -> HostError {
    HostError::Invalid {
        message: message.into(),
    }
}

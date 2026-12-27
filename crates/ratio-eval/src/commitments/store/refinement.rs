//! Host-authorized snapshots and atomic writes for commitment refinements.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use super::{Entry, KeySet, Record, Store};
use crate::commitments::WRITE_TAINT;
use crate::commitments::refinement::{
    Answer, Atom, Binding, Field, Locked, Origin, Snapshot, Trust, Visible, validate_inputs,
};
use crate::value::Value;

#[cfg(test)]
mod tests;

impl Store {
    /// Captures the accepted decision entries that authorize a trusted host's typed bindings.
    ///
    /// The host attests the typed values and supplies the prefiltered public evidence view.
    /// Commitment ids in that view must match this journal. Tool revisions are opaque to the
    /// store and must come from the host's synchronized evidence source.
    ///
    /// # Errors
    ///
    /// Returns an error if a binding or evidence item is invalid, stale, or unauthorized,
    /// or if the snapshot has no eligible replacement citation.
    pub fn snapshot(
        &self,
        author: &str,
        bindings: &[Binding],
        visible: &Visible,
        reads: &KeySet,
        writes: &KeySet,
    ) -> Result<Snapshot, String> {
        validate_inputs(bindings, visible)?;
        let mut evidence_entries = BTreeMap::new();
        for (id, evidence) in visible {
            if let Origin::Commitment { key, epoch } = &evidence.origin {
                let entry =
                    self.current_refinement_evidence(id, key, *epoch, &evidence.trust, reads)?;
                evidence_entries.insert(id.as_str(), entry);
            }
        }

        let mut fields = BTreeMap::new();
        let mut target_keys = BTreeSet::new();
        for binding in bindings {
            let entry = evidence_entries
                .get(binding.target.as_str())
                .ok_or_else(|| "refinement target needs visible commitment evidence".to_owned())?;
            if entry.kind.as_ref() != "decision"
                || entry.author.as_ref() != author
                || self.owner(&entry.key) != Some(author)
                || !writes.has(&entry.key)
            {
                return Err("refinement target is not a writable owned decision".to_owned());
            }
            if !target_keys.insert(entry.key.as_ref()) {
                return Err("refinement targets share a key".to_owned());
            }
            if !entry
                .basis
                .iter()
                .all(|value| value.as_text().is_some_and(|id| visible.contains_key(id)))
            {
                return Err("refinement target basis needs visible evidence ids".to_owned());
            }
            fields.insert(
                binding.field.clone(),
                Field {
                    target: binding.target.clone(),
                    key: entry.key.to_string(),
                    epoch: self.epoch(&entry.key),
                    shape: binding.shape.clone(),
                    value: binding.value.clone(),
                },
            );
        }

        let snapshot = Snapshot {
            fields,
            visible: visible.clone(),
        };
        if snapshot.citation_ids().is_empty() {
            return Err("refinement has no eligible replacement citation".to_owned());
        }
        Ok(snapshot)
    }

    /// Applies a complete refinement answer against the same store and current host evidence.
    ///
    /// The host must keep external evidence synchronized through this call. Kept fields leave
    /// the journal unchanged. Each replacement appends the old status and a new untrusted
    /// proposal together, with one key epoch increase.
    ///
    /// # Errors
    ///
    /// Returns an error without any writes on stale evidence, invalid answers, changed
    /// authority, or an exhausted key epoch.
    pub fn commit_refinement(
        &mut self,
        author: &str,
        snapshot: &Snapshot,
        current: &Visible,
        answer: &Answer,
        reads: &KeySet,
        writes: &KeySet,
    ) -> Result<(), String> {
        if current != snapshot.visible() {
            return Err("refinement evidence view has changed".to_owned());
        }
        let bindings: Vec<_> = snapshot
            .fields()
            .iter()
            .map(|(name, field)| Binding {
                field: name.clone(),
                target: field.target.clone(),
                shape: field.shape.clone(),
                value: field.value.clone(),
                tool_argument: false,
                public: true,
            })
            .collect();
        if &self.snapshot(author, &bindings, current, reads, writes)? != snapshot {
            return Err("refinement snapshot has changed".to_owned());
        }
        snapshot.validate_answer(answer)?;

        let author = Arc::from(author);
        let mut staged = None;
        for (name, locked) in answer {
            if let Locked::Superseded { value, basis } = locked {
                let field = snapshot
                    .fields()
                    .get(name)
                    .ok_or_else(|| "refinement answer has no target field".to_owned())?;
                staged
                    .get_or_insert_with(|| self.clone())
                    .stage_refinement_replacement(&author, field, &value.0, &basis.0)?;
            }
        }
        if let Some(staged) = staged {
            *self = staged;
        }
        Ok(())
    }

    fn current_refinement_evidence(
        &self,
        id: &str,
        key: &str,
        epoch: i64,
        trust: &Trust,
        reads: &KeySet,
    ) -> Result<&Entry, String> {
        if !reads.has(key) || self.epoch(key) != epoch {
            return Err("refinement evidence is unreadable or stale".to_owned());
        }
        let entry = self
            .entries()
            .find(|entry| entry.id.as_ref() == id && entry.key.as_ref() == key)
            .ok_or_else(|| "refinement evidence needs a matching commitment".to_owned())?;
        if self.status(id).as_ref() != "accepted"
            || self
                .entries()
                .any(|entry| entry.supersedes.as_deref() == Some(id))
        {
            return Err("refinement evidence is not an accepted unreplaced commitment".to_owned());
        }
        if entry.taint.as_ref() != "trusted" && trust != &Trust::RootAccepted {
            return Err("refinement evidence needs root acceptance".to_owned());
        }
        Ok(entry)
    }

    fn stage_refinement_replacement(
        &mut self,
        author: &Arc<str>,
        field: &Field,
        value: &Atom,
        basis: &[String],
    ) -> Result<(), String> {
        if field.epoch == i64::MAX {
            return Err("refinement target epoch is exhausted".to_owned());
        }
        let statement = match value {
            Atom::Integer(value) => Value::text(&value.to_string()),
            Atom::Text(value) => Value::text(value),
        };
        let old_id = Arc::from(field.target.as_str());
        self.journal.push(Record::Status {
            id: Arc::clone(&old_id),
            status: Arc::from("superseded"),
            author: Arc::clone(author),
        });
        let entry = Entry {
            id: Arc::from(format!("c{}", self.journal.len() + 1)),
            key: Arc::from(field.key.as_str()),
            kind: Arc::from("decision"),
            statement,
            basis: basis.iter().map(|id| Value::text(id)).collect(),
            author: Arc::clone(author),
            supersedes: Some(old_id),
            taint: Arc::from(WRITE_TAINT),
        };
        self.bump(&entry.key);
        self.journal.push(Record::Entry(entry));
        Ok(())
    }
}

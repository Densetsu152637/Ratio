//! The reference commitments store (chapter 06, `commitments`, "The store"): what the testing
//! host answers from, and the rules a host's own store keeps.
//!
//! - **Append-only.** The journal only grows: a proposal or a supersession appends an entry,
//!   and a status change ([`Store::cas`]) appends a status record; nothing is edited or removed.
//! - **One owner per decision key (C2).** The first author to propose a `decision` on a key
//!   owns it. Another author may still append a `finding` or a `question` there, but not a
//!   `decision`, and may not change the status of, or supersede, the key's entries.
//! - **Compare and set (C3).** Each key has an epoch, raised by every write on it; a status
//!   change carries the epoch its author read, and a different one is refused.
//! - **Taint kept.** An entry keeps the taint it was written with; a supersession carries the
//!   taint of its own write.
//!
//! Requests carry the keys the interpreter derived (`key`, `derived_keys`, `writable`): the
//! store never derives a key from a statement.

use std::collections::HashMap;
use std::sync::Arc;

use super::KeySet;
use crate::host::{DeniedBy, HostError, Operation};
use crate::value::Value;

mod refinement;

/// One record of the journal.
#[derive(Clone, Debug)]
pub enum Record {
    /// A new entry (a proposal, or a supersession's replacement).
    Entry(Entry),
    /// An entry's status changed, by an author, at the key's epoch it raised.
    Status {
        id: Arc<str>,
        status: Arc<str>,
        author: Arc<str>,
    },
}

/// An entry as written.
#[derive(Clone, Debug)]
pub struct Entry {
    pub id: Arc<str>,
    pub key: Arc<str>,
    pub kind: Arc<str>,
    pub statement: Value,
    pub basis: Vec<Value>,
    pub author: Arc<str>,
    pub supersedes: Option<Arc<str>>,
    pub taint: Arc<str>,
}

/// The reference store.
#[derive(Clone, Debug, Default)]
pub struct Store {
    journal: Vec<Record>,
    epochs: HashMap<Arc<str>, i64>,
    owners: HashMap<Arc<str>, Arc<str>>,
}

const KINDS: [&str; 3] = ["finding", "decision", "question"];
const STATUSES: [&str; 5] = ["proposed", "accepted", "contested", "superseded", "stale"];

fn denied(message: String) -> HostError {
    HostError::Denied {
        by: DeniedBy::Attenuation,
        message,
    }
}

fn invalid(message: String) -> HostError {
    HostError::Invalid { message }
}

fn arg<'a>(op: &'a Operation, name: &str) -> Option<&'a Value> {
    op.args.iter().find(|(n, _)| &**n == name).map(|(_, v)| v)
}

fn text_arg(op: &Operation, name: &str) -> Result<Arc<str>, HostError> {
    arg(op, name)
        .and_then(Value::as_text)
        .map(Arc::from)
        .ok_or_else(|| invalid(format!("`{}` has no text `{name}`", op.builtin)))
}

/// A key list argument: `none` (absent) is every key.
fn keys_arg(op: &Operation, name: &str) -> Result<KeySet, HostError> {
    match arg(op, name).filter(|v| !v.is_none()) {
        None => Ok(KeySet::All),
        Some(v) => {
            let items = v
                .elements()
                .ok_or_else(|| invalid(format!("`{name}` is not a list of keys")))?;
            let keys = items
                .iter()
                .map(|k| k.as_text().map(Arc::from))
                .collect::<Option<Vec<Arc<str>>>>()
                .ok_or_else(|| invalid(format!("`{name}` is not a list of keys")))?;
            Ok(KeySet::of(keys))
        }
    }
}

impl Store {
    /// An empty store.
    #[must_use]
    pub fn new() -> Store {
        Store::default()
    }

    /// The journal, oldest first.
    #[must_use]
    pub fn journal(&self) -> &[Record] {
        &self.journal
    }

    /// The owner of a decision key, if any author has proposed a decision on it.
    #[must_use]
    pub fn owner(&self, key: &str) -> Option<&str> {
        self.owners.get(key).map(|a| &**a)
    }

    /// Answers a commitments operation for `author` (the host's own record of the frame that
    /// asked, never the program's word).
    ///
    /// # Errors
    ///
    /// `Denied { by: attenuation }` for a write by another author on an owned key or outside
    /// `writable`; `Invalid` for a stale epoch, a bad status or a malformed request;
    /// `NotFound` for an unknown id; `Unsupported` for a built-in that is not a commitments
    /// one.
    pub fn operate(&mut self, author: &str, op: &Operation) -> Result<Value, HostError> {
        let author: Arc<str> = Arc::from(author);
        match &*op.builtin {
            "commitments.read" => Ok(self.read(&keys_arg(op, "derived_keys")?)),
            "commitments.propose" => {
                let basis = arg(op, "basis")
                    .and_then(Value::elements)
                    .unwrap_or_default();
                self.propose(
                    &author,
                    text_arg(op, "key")?,
                    text_arg(op, "kind_name")?,
                    arg(op, "statement").cloned().unwrap_or_default(),
                    basis,
                    text_arg(op, "taint")?,
                )
            }
            "commitments.cas" => {
                let epoch = arg(op, "expect_epoch")
                    .and_then(Value::as_int)
                    .ok_or_else(|| invalid("`cas` has no `expect_epoch`".to_owned()))?;
                self.cas(
                    &author,
                    &text_arg(op, "id")?,
                    epoch,
                    text_arg(op, "status_name")?,
                    &keys_arg(op, "writable")?,
                )
            }
            "commitments.supersede" => self.supersede(
                &author,
                &text_arg(op, "id")?,
                arg(op, "new").cloned().unwrap_or_default(),
                text_arg(op, "taint")?,
                &keys_arg(op, "writable")?,
            ),
            other => Err(HostError::unsupported(format!(
                "`{other}` is not a commitments operation"
            ))),
        }
    }

    /// Every entry on `keys`, oldest first, with its current status and its key's epoch.
    #[must_use]
    pub fn read(&self, keys: &KeySet) -> Value {
        let items = self
            .entries()
            .filter(|e| keys.has(&e.key))
            .map(|e| self.view(e))
            .collect();
        Value::list(items).unwrap_or_default()
    }

    /// Appends a proposal: a `decision` claims the key for its author, or is refused when
    /// another author owns it.
    ///
    /// # Errors
    ///
    /// `Denied { by: attenuation }` for a decision on another author's key; `Invalid` for an
    /// unknown kind.
    pub fn propose(
        &mut self,
        author: &Arc<str>,
        key: Arc<str>,
        kind: Arc<str>,
        statement: Value,
        basis: Vec<Value>,
        taint: Arc<str>,
    ) -> Result<Value, HostError> {
        if !KINDS.contains(&&*kind) {
            return Err(invalid(format!("`{kind}` is no commitment kind")));
        }
        if &*kind == "decision" {
            match self.owners.get(&key) {
                Some(owner) if owner != author => {
                    return Err(denied(format!(
                        "the decision key `{key}` is owned by `{owner}`: another writer may \
                         append only findings and questions there (C2)"
                    )));
                }
                Some(_) => {}
                None => {
                    self.owners.insert(Arc::clone(&key), Arc::clone(author));
                }
            }
        }
        let entry = Entry {
            id: Arc::from(format!("c{}", self.journal.len() + 1)),
            key,
            kind,
            statement,
            basis,
            author: Arc::clone(author),
            supersedes: None,
            taint,
        };
        Ok(self.append(entry))
    }

    /// Who may change an entry: its key's owner, else (an unowned key) the entry's author.
    fn may_change(&self, author: &str, e: &Entry) -> Result<(), HostError> {
        let holder = self.owners.get(&e.key).unwrap_or(&e.author);
        if &**holder == author {
            Ok(())
        } else {
            Err(denied(format!(
                "`{}` on `{}` is `{holder}`'s to change (C2)",
                e.id, e.key
            )))
        }
    }

    fn find(&self, id: &str, writable: &KeySet) -> Result<Entry, HostError> {
        let e = self
            .entries()
            .find(|e| &*e.id == id)
            .cloned()
            .ok_or_else(|| HostError::NotFound {
                message: format!("no commitment `{id}`"),
            })?;
        if !writable.has(&e.key) {
            return Err(denied(format!(
                "this frame may not write the commitment key `{}`",
                e.key
            )));
        }
        Ok(e)
    }

    /// Sets an entry's status when its key is still at `expect_epoch` (C3).
    ///
    /// # Errors
    ///
    /// `NotFound`, `Denied { by: attenuation }` (another author's key, or outside `writable`),
    /// or `Invalid` (a stale epoch, `superseded`, which only [`Store::supersede`] sets, or an
    /// unknown status).
    pub fn cas(
        &mut self,
        author: &Arc<str>,
        id: &str,
        expect_epoch: i64,
        status: Arc<str>,
        writable: &KeySet,
    ) -> Result<Value, HostError> {
        if !STATUSES.contains(&&*status) || &*status == "superseded" {
            return Err(invalid(format!(
                "`{status}` is not a status `cas` sets (`superseded` is `supersede`'s)"
            )));
        }
        let e = self.find(id, writable)?;
        self.may_change(author, &e)?;
        let at = self.epoch(&e.key);
        if at != expect_epoch {
            return Err(invalid(format!(
                "stale epoch (C3): `{}` is at epoch {at}, not {expect_epoch}; read it again",
                e.key
            )));
        }
        self.journal.push(Record::Status {
            id: Arc::clone(&e.id),
            status,
            author: Arc::clone(author),
        });
        self.bump(&e.key);
        Ok(self.view(&e))
    }

    /// Appends a replacement for an entry, which becomes `superseded`.
    ///
    /// # Errors
    ///
    /// `NotFound`, `Denied { by: attenuation }`, or `Invalid` for an entry already superseded.
    pub fn supersede(
        &mut self,
        author: &Arc<str>,
        id: &str,
        new: Value,
        taint: Arc<str>,
        writable: &KeySet,
    ) -> Result<Value, HostError> {
        let old = self.find(id, writable)?;
        self.may_change(author, &old)?;
        if &*self.status(&old.id) == "superseded" {
            return Err(invalid(format!("`{id}` is already superseded")));
        }
        self.journal.push(Record::Status {
            id: Arc::clone(&old.id),
            status: Arc::from("superseded"),
            author: Arc::clone(author),
        });
        let entry = Entry {
            id: Arc::from(format!("c{}", self.journal.len() + 1)),
            key: Arc::clone(&old.key),
            kind: Arc::clone(&old.kind),
            statement: new,
            basis: Vec::new(),
            author: Arc::clone(author),
            supersedes: Some(Arc::clone(&old.id)),
            taint,
        };
        Ok(self.append(entry))
    }

    fn append(&mut self, entry: Entry) -> Value {
        self.bump(&entry.key);
        let v = self.view(&entry);
        self.journal.push(Record::Entry(entry));
        // The view was taken before the push: its status is `proposed` either way.
        v
    }

    fn bump(&mut self, key: &Arc<str>) {
        *self.epochs.entry(Arc::clone(key)).or_insert(0) += 1;
    }

    fn epoch(&self, key: &str) -> i64 {
        self.epochs.get(key).copied().unwrap_or(0)
    }

    fn entries(&self) -> impl Iterator<Item = &Entry> {
        self.journal.iter().filter_map(|r| match r {
            Record::Entry(e) => Some(e),
            Record::Status { .. } => None,
        })
    }

    /// An entry's current status: its last status record's, else `proposed`.
    fn status(&self, id: &str) -> Arc<str> {
        self.journal
            .iter()
            .rev()
            .find_map(|r| match r {
                Record::Status { id: i, status, .. } if &**i == id => Some(Arc::clone(status)),
                _ => None,
            })
            .unwrap_or_else(|| Arc::from("proposed"))
    }

    /// An entry as a host answers it.
    fn view(&self, e: &Entry) -> Value {
        let supersedes = e
            .supersedes
            .as_ref()
            .map_or_else(Value::none, |s| Value::text(s));
        Value::record(vec![
            ("id", Value::text(&e.id)),
            ("key", Value::text(&e.key)),
            ("kind", Value::text(&e.kind)),
            ("statement", e.statement.clone()),
            ("basis", Value::list(e.basis.clone()).unwrap_or_default()),
            ("author", Value::text(&e.author)),
            ("epoch", Value::int(self.epoch(&e.key))),
            ("status", Value::text(&self.status(&e.id))),
            ("supersedes", supersedes),
            ("taint", Value::text(&e.taint)),
        ])
        .unwrap_or_default()
    }
}

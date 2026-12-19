//! The session's persistent store: `session`-scoped `cached` entries, `once` entries and
//! package `state` (chapter 03, "Persistent state"; chapter 06, `control`, "Caching"; chapter
//! 08, the `ratio_cache` and `ratio_state` events).
//!
//! A host keeps one [`SessionStore`] per agent for the life of the session and gives it to every
//! turn's evaluation ([`crate::Evaluation::with_store`]). At the end of a turn the evaluation
//! writes what changed into it; the host journals the records [`SessionStore::take_journal`]
//! returns (as `ratio_cache` and `ratio_state` events) and, on resume, gives them back with
//! [`SessionStore::restore`], oldest first.
//!
//! **Labels persist.** A stored value is its JSON with the labels of every node (leaves,
//! containers and object keys), so a value cached or stored while labelled comes back labelled
//! in a later turn or a resumed session. Every record is **sealed**: an HMAC-SHA-256, with the
//! session's key, over its kind, package, key, type digest, expiry and payload. A record whose
//! seal does not verify is refused, so a journal edited or replaced outside the daemon (a value
//! with its labels stripped, a value moved to another key or type) is never read back; a host
//! that loses or replaces its storage loses entries, never labels. The seal's domain includes the
//! store's epoch ([`SessionStore::with_epoch`]; 0 for [`SessionStore::new`]), so records sealed in
//! one epoch are refused by a store of another.
//!
//! **Bounds.** Cache records hold at most [`MAX_CACHE_BYTES`] of payload per session (the oldest
//! are evicted first; a larger value is not stored); a state record at most
//! [`MAX_STATE_BYTES`] of JSON (`state.set` refuses a larger value). A record line is refused
//! past those sizes before it is parsed.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::sync::{Mutex, PoisonError};

use crate::heap::Heap;
use crate::labels::Labels;
use crate::plist::List;
use crate::tape::json::{self, J};
use crate::value::{Fault, Json, Repr, Str, Value};

/// The most payload the session's cache records hold, in bytes (chapter 06: 1 MiB).
pub const MAX_CACHE_BYTES: usize = 1 << 20;
/// The most JSON a package's state holds (chapter 03: 64 KiB).
pub const MAX_STATE_BYTES: usize = 64 * 1024;
/// The longest record line restored: a payload at its limit, escaped, with the record's fields.
const MAX_LINE_BYTES: usize = 6 * MAX_CACHE_BYTES + 4096;
/// The deepest JSON a stored value nests (chapter 07: what `json.decode` accepts).
const MAX_STORED_DEPTH: usize = crate::json::MAX_JSON_DEPTH;

/// Why a store could not be made or a record restored.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoreError(pub String);

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "session store: {}", self.0)
    }
}

impl std::error::Error for StoreError {}

// ---- labelled JSON as text ----

/// Writes a `Json` value with the labels of every node as a flat token list (so the text nests
/// two deep whatever the value's depth): `["n",b]`, `["t",b]`, `["f",b]`, `["i",b,5]`,
/// `["d",b,"<f64 bits>"]`, `["s",b,"text"]`, `["a",b,n]` followed by its `n` elements, and
/// `["o",b,n]` followed by `n` key and value pairs; `b` is the node's label bits. `None` when
/// the text would pass `cap` bytes or a node is not JSON.
pub(crate) fn encode_json(v: &Value, cap: usize) -> Option<String> {
    let mut out = String::from("[");
    let mut first = true;
    let mut stack: Vec<Value> = vec![v.clone()];
    while let Some(v) = stack.pop() {
        crate::work::add(1);
        let Repr::Json(j) = &v.repr else {
            return None;
        };
        let bits = v.labels.bits();
        let tok = match &j.node {
            Json::Null => J::Arr(vec![J::Str("n".into()), J::Int(i64::from(bits))]),
            Json::Bool(b) => J::Arr(vec![
                J::Str(if *b { "t" } else { "f" }.into()),
                J::Int(i64::from(bits)),
            ]),
            Json::Int(i) => J::Arr(vec![
                J::Str("i".into()),
                J::Int(i64::from(bits)),
                J::Int(*i),
            ]),
            Json::Float(f) => J::Arr(vec![
                J::Str("d".into()),
                J::Int(i64::from(bits)),
                J::Str(format!("{:016x}", f.to_bits())),
            ]),
            Json::Str(s) => J::Arr(vec![
                J::Str("s".into()),
                J::Int(i64::from(bits)),
                J::Str(s.as_str().to_owned()),
            ]),
            Json::Array(l) => {
                let mut items = Vec::new();
                l.for_each(&mut |x| items.push(x.clone()));
                let n = items.len();
                stack.extend(items.into_iter().rev());
                J::Arr(vec![
                    J::Str("a".into()),
                    J::Int(i64::from(bits)),
                    J::Int(i64::try_from(n).ok()?),
                ])
            }
            Json::Object(entries) => {
                for (k, x) in entries.iter().rev() {
                    stack.push(x.clone());
                    // A key is written as a string node, with its own labels.
                    let key = Value::new_json(
                        &Heap::unmetered(),
                        Json::Str(Str::plain(k.as_text().unwrap_or(""))),
                    )
                    .ok()?
                    .with_labels(k.labels);
                    stack.push(key);
                }
                J::Arr(vec![
                    J::Str("o".into()),
                    J::Int(i64::from(bits)),
                    J::Int(i64::try_from(entries.len()).ok()?),
                ])
            }
        };
        if !first {
            out.push(',');
        }
        first = false;
        tok.write(&mut out);
        if out.len() > cap {
            return None;
        }
    }
    out.push(']');
    (out.len() <= cap).then_some(out)
}

/// A container being rebuilt by [`decode_json`].
enum Open {
    Array {
        labels: Labels,
        left: usize,
        items: Vec<Value>,
    },
    Object {
        labels: Labels,
        left: usize,
        key: Option<Value>,
        entries: Vec<(Value, Value)>,
    },
}

fn bad() -> Fault {
    Fault::Invalid("a malformed stored value".to_owned())
}

/// Reads back what [`encode_json`] wrote, charging `heap` for what it builds: every node keeps
/// its labels. Iterative, and refused deeper than JSON may nest.
#[allow(
    clippy::too_many_lines,
    reason = "an iterative decoder with an explicit stack: one arm per token kind"
)]
pub(crate) fn decode_json(heap: &Heap, text: &str) -> Result<Value, Fault> {
    let j = json::parse(text).map_err(|_| bad())?;
    let J::Arr(tokens) = j else { return Err(bad()) };
    let mut stack: Vec<Open> = Vec::new();
    let mut done: Option<Value> = None;
    for tok in &tokens {
        crate::work::add(1);
        if done.is_some() {
            return Err(bad());
        }
        let J::Arr(t) = tok else { return Err(bad()) };
        let (Some(J::Str(tag)), Some(J::Int(bits))) = (t.first(), t.get(1)) else {
            return Err(bad());
        };
        let labels = Labels::from_bits(u32::try_from(*bits).map_err(|_| bad())?);
        let count = || match t.get(2) {
            Some(J::Int(n)) => usize::try_from(*n).map_err(|_| bad()),
            _ => Err(bad()),
        };
        let mut node = match tag.as_str() {
            "n" => Some(Value::new_json(heap, Json::Null)?),
            "t" | "f" => Some(Value::new_json(heap, Json::Bool(tag == "t"))?),
            "i" => match t.get(2) {
                Some(J::Int(i)) => Some(Value::new_json(heap, Json::Int(*i))?),
                _ => return Err(bad()),
            },
            "d" => match t.get(2) {
                Some(J::Str(h)) => {
                    let b = u64::from_str_radix(h, 16).map_err(|_| bad())?;
                    Some(Value::new_json(heap, Json::Float(f64::from_bits(b)))?)
                }
                _ => return Err(bad()),
            },
            "s" => match t.get(2) {
                Some(J::Str(s)) => Some(Value::new_json(
                    heap,
                    Json::Str(Str::new(heap, s.clone())?),
                )?),
                _ => return Err(bad()),
            },
            "a" | "o" => {
                let n = count()?;
                if n > tokens.len() {
                    return Err(bad());
                }
                if stack.len() >= MAX_STORED_DEPTH {
                    return Err(Fault::Depth);
                }
                stack.push(if tag == "a" {
                    Open::Array {
                        labels,
                        left: n,
                        items: Vec::new(),
                    }
                } else {
                    Open::Object {
                        labels,
                        left: n,
                        key: None,
                        entries: Vec::new(),
                    }
                });
                None
            }
            _ => return Err(bad()),
        }
        .map(|v| v.with_labels(labels));
        // Close every container this node completes.
        loop {
            let finished = match stack.last_mut() {
                Some(Open::Array { left: 0, .. } | Open::Object { left: 0, .. }) => true,
                Some(Open::Array { left, items, .. }) => {
                    if let Some(v) = node.take() {
                        items.push(v);
                        *left -= 1;
                    }
                    *left == 0
                }
                Some(Open::Object {
                    left, key, entries, ..
                }) => {
                    if let Some(v) = node.take() {
                        match key.take() {
                            None => {
                                // A key: a string node, kept as text with its labels.
                                let Repr::Json(j) = &v.repr else {
                                    return Err(bad());
                                };
                                let Json::Str(s) = &j.node else {
                                    return Err(bad());
                                };
                                *key = Some(Value::from_str(s.clone()).with_labels(v.labels));
                            }
                            Some(k) => {
                                entries.push((k, v));
                                *left -= 1;
                            }
                        }
                    }
                    *left == 0 && key.is_none()
                }
                None => {
                    if let Some(v) = node.take() {
                        done = Some(v);
                    }
                    false
                }
            };
            if !finished {
                break;
            }
            let v = match stack.pop() {
                Some(Open::Array { labels, items, .. }) => {
                    let l = List::from_vec(heap, items)?;
                    Value::new_json(heap, Json::Array(l))?.with_labels(labels)
                }
                Some(Open::Object {
                    labels, entries, ..
                }) => Value::new_json(heap, Json::Object(entries.into()))?.with_labels(labels),
                None => return Err(bad()),
            };
            node = Some(v);
        }
    }
    if !stack.is_empty() {
        return Err(bad());
    }
    done.ok_or_else(bad)
}

/// The union of the labels anywhere in a stored value's text (its nodes' label bits).
pub(crate) fn text_labels(text: &str) -> Labels {
    let Ok(J::Arr(tokens)) = json::parse(text) else {
        return Labels::NONE;
    };
    tokens.iter().fold(Labels::NONE, |acc, t| match t {
        J::Arr(t) => match t.get(1) {
            Some(J::Int(b)) => acc | Labels::from_bits(u32::try_from(*b).unwrap_or(0)),
            _ => acc,
        },
        _ => acc,
    })
}

// ---- records ----

/// A `session`-scoped `cached` or `once` entry.
#[derive(Clone, Debug)]
pub(crate) struct CacheRecord {
    pub package: String,
    /// The entry's key digest (package, kind, key and type digest), hex.
    pub key: String,
    /// The type digest of its value, hex.
    pub ty: String,
    /// When it expires (UTC microseconds), if it does.
    pub expires: Option<i64>,
    /// The value: labelled JSON as [`encode_json`] writes it.
    pub value: String,
    seq: u64,
}

/// A package's stored state: its type digest and value, or `None` for the initialiser (after a
/// `state.reset`).
#[derive(Clone, Debug)]
pub(crate) struct StateRecord {
    pub ty: String,
    pub value: Option<String>,
}

#[derive(Debug, Default)]
struct Inner {
    cache: BTreeMap<u64, CacheRecord>,
    by_key: HashMap<String, u64>,
    cache_bytes: usize,
    states: HashMap<String, StateRecord>,
    /// The records waiting for `take_journal`, in the order they were written: only the
    /// newest for each cache key and each package (a replaced one leaves a hole, compacted as
    /// the holes grow).
    journal: Vec<Option<(Pending, String)>>,
    pending: HashMap<Pending, usize>,
    seq: u64,
}

/// What a pending journal record is about: a cache key, or a package's state.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Pending {
    Cache(String),
    State(String),
}

impl Inner {
    /// Evicts the oldest entries until `bytes` more fit; returns the keys evicted.
    fn evict_for(&mut self, bytes: usize) -> Vec<String> {
        let mut out = Vec::new();
        while self.cache_bytes + bytes > MAX_CACHE_BYTES {
            let Some((&seq, _)) = self.cache.iter().next() else {
                break;
            };
            if let Some(r) = self.cache.remove(&seq) {
                self.cache_bytes -= r.value.len();
                self.by_key.remove(&r.key);
                out.push(r.key);
            }
        }
        out
    }

    /// Queues `line` for the journal, replacing the pending record about the same thing.
    fn journal_push(&mut self, about: Pending, line: String) {
        if let Some(i) = self.pending.remove(&about)
            && let Some(slot) = self.journal.get_mut(i)
        {
            *slot = None;
        }
        self.pending.insert(about.clone(), self.journal.len());
        self.journal.push(Some((about, line)));
        if self.journal.len() > 2 * self.pending.len() + 16 {
            self.journal.retain(Option::is_some);
            for (i, slot) in self.journal.iter().enumerate() {
                if let Some((a, _)) = slot {
                    self.pending.insert(a.clone(), i);
                }
            }
        }
    }

    /// Stores an entry; returns the keys its room evicted.
    fn put_cache(&mut self, mut r: CacheRecord) -> Vec<String> {
        if r.value.len() > MAX_CACHE_BYTES {
            return Vec::new();
        }
        if let Some(old) = self.by_key.remove(&r.key)
            && let Some(o) = self.cache.remove(&old)
        {
            self.cache_bytes -= o.value.len();
        }
        let evicted = self.evict_for(r.value.len());
        self.seq += 1;
        r.seq = self.seq;
        self.cache_bytes += r.value.len();
        self.by_key.insert(r.key.clone(), r.seq);
        self.cache.insert(r.seq, r);
        evicted
    }
}

/// A session's persistent cache entries and package states (see the module documentation).
pub struct SessionStore {
    key: [u8; 32],
    epoch: u64,
    inner: Mutex<Inner>,
}

impl fmt::Debug for SessionStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let i = self.lock();
        f.debug_struct("SessionStore")
            .field("cache_entries", &i.cache.len())
            .field("cache_bytes", &i.cache_bytes)
            .field("states", &i.states.len())
            .finish_non_exhaustive()
    }
}

/// What a seal covers: the record's fields, each length-prefixed, after a domain tag. Epoch 0
/// is the tag every journal written before epochs existed carries (`ratio-store-1`); a later
/// epoch has a tag of its own that names the epoch, so a seal made in one epoch never verifies
/// in another, and the journal's format is unchanged.
fn sealed_text(epoch: u64, fields: &[&str]) -> Vec<u8> {
    let mut out = if epoch == 0 {
        b"ratio-store-1\0".to_vec()
    } else {
        let mut d = b"ratio-store-1e\0".to_vec();
        d.extend_from_slice(&epoch.to_le_bytes());
        d
    };
    for f in fields {
        out.extend_from_slice(&(f.len() as u64).to_le_bytes());
        out.extend_from_slice(f.as_bytes());
    }
    out
}

impl SessionStore {
    /// An empty store sealed with the session's key (Imperium's per-session HMAC key).
    ///
    /// # Errors
    ///
    /// An all-zero key, which seals nothing.
    pub fn new(key: [u8; 32]) -> Result<SessionStore, StoreError> {
        if key == [0; 32] {
            return Err(StoreError("an all-zero key".to_owned()));
        }
        Ok(SessionStore {
            key,
            epoch: 0,
            inner: Mutex::new(Inner::default()),
        })
    }

    /// An empty store whose seals are in `epoch` (a host's counter for a key it rotates, a
    /// session it forks, or any boundary across which journals must not be exchanged): a
    /// record sealed in one epoch is refused by a store of another, even under the same key.
    /// Epoch 0 is [`SessionStore::new`]'s, and seals exactly as it always did.
    ///
    /// # Errors
    ///
    /// An all-zero key, which seals nothing.
    pub fn with_epoch(key: [u8; 32], epoch: u64) -> Result<SessionStore, StoreError> {
        let mut store = SessionStore::new(key)?;
        store.epoch = epoch;
        Ok(store)
    }

    /// The epoch this store's seals are made and verified in.
    #[must_use]
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn seal(&self, fields: &[&str]) -> String {
        crate::tape::redaction_digest(&self.key, &sealed_text(self.epoch, fields)).hex()
    }

    fn cache_line(&self, r: &CacheRecord) -> String {
        let expires = r.expires.map_or_else(String::new, |e| e.to_string());
        let mac = self.seal(&["cache", &r.package, &r.key, &r.ty, &expires, &r.value]);
        let mut m = vec![
            ("ratio".to_owned(), J::Str("cache".to_owned())),
            ("package".to_owned(), J::Str(r.package.clone())),
            ("key".to_owned(), J::Str(r.key.clone())),
            ("type".to_owned(), J::Str(r.ty.clone())),
        ];
        m.push(("expires".to_owned(), r.expires.map_or(J::Null, J::Int)));
        m.push(("value".to_owned(), J::Str(r.value.clone())));
        m.push(("mac".to_owned(), J::Str(mac)));
        J::Obj(m).text()
    }

    /// The record of an eviction: a restore removes the entry, so restoring a journal never
    /// brings back what the store evicted, whatever records were coalesced away.
    fn evict_line(&self, key: &str) -> String {
        let mac = self.seal(&["evict", key]);
        J::Obj(vec![
            ("ratio".to_owned(), J::Str("evict".to_owned())),
            ("key".to_owned(), J::Str(key.to_owned())),
            ("mac".to_owned(), J::Str(mac)),
        ])
        .text()
    }

    fn state_line(&self, package: &str, r: &StateRecord) -> String {
        let value = r.value.clone().unwrap_or_default();
        let reset = if r.value.is_none() { "reset" } else { "value" };
        let mac = self.seal(&["state", package, &r.ty, reset, &value]);
        J::Obj(vec![
            ("ratio".to_owned(), J::Str("state".to_owned())),
            ("package".to_owned(), J::Str(package.to_owned())),
            ("type".to_owned(), J::Str(r.ty.clone())),
            ("value".to_owned(), r.value.clone().map_or(J::Null, J::Str)),
            ("mac".to_owned(), J::Str(mac)),
        ])
        .text()
    }

    /// Restores one journalled record (oldest first: a later state record replaces an earlier
    /// one, and cache records are evicted oldest first as they were written).
    ///
    /// # Errors
    ///
    /// A record that is malformed, over its size, or whose seal does not verify (it was not
    /// written by this session's store): it is left out.
    pub fn restore(&self, line: &str) -> Result<(), StoreError> {
        if line.len() > MAX_LINE_BYTES {
            return Err(StoreError("a record over the size limit".to_owned()));
        }
        let j = json::parse(line).map_err(StoreError)?;
        let s = |k: &str| {
            j.str(k)
                .map(str::to_owned)
                .ok_or_else(|| StoreError(format!("a record without `{k}`")))
        };
        let mac = s("mac")?;
        match j.str("ratio") {
            Some("cache") => {
                let expires = match j.get("expires") {
                    None | Some(J::Null) => None,
                    Some(J::Int(e)) => Some(*e),
                    Some(_) => return Err(StoreError("a malformed expiry".to_owned())),
                };
                let r = CacheRecord {
                    package: s("package")?,
                    key: s("key")?,
                    ty: s("type")?,
                    expires,
                    value: s("value")?,
                    seq: 0,
                };
                let e = expires.map_or_else(String::new, |e| e.to_string());
                if self.seal(&["cache", &r.package, &r.key, &r.ty, &e, &r.value]) != mac {
                    return Err(StoreError(
                        "a cache record whose seal does not verify".to_owned(),
                    ));
                }
                if r.value.len() > MAX_CACHE_BYTES {
                    return Err(StoreError("a cache record over 1 MiB".to_owned()));
                }
                let _ = self.lock().put_cache(r);
                Ok(())
            }
            Some("evict") => {
                let key = s("key")?;
                if self.seal(&["evict", &key]) != mac {
                    return Err(StoreError(
                        "an eviction record whose seal does not verify".to_owned(),
                    ));
                }
                let mut i = self.lock();
                if let Some(seq) = i.by_key.remove(&key)
                    && let Some(r) = i.cache.remove(&seq)
                {
                    i.cache_bytes -= r.value.len();
                }
                Ok(())
            }
            Some("state") => {
                let package = s("package")?;
                let ty = s("type")?;
                let value = match j.get("value") {
                    None | Some(J::Null) => None,
                    Some(J::Str(v)) => Some(v.clone()),
                    Some(_) => return Err(StoreError("a malformed state value".to_owned())),
                };
                let reset = if value.is_none() { "reset" } else { "value" };
                let v = value.clone().unwrap_or_default();
                if self.seal(&["state", &package, &ty, reset, &v]) != mac {
                    return Err(StoreError(
                        "a state record whose seal does not verify".to_owned(),
                    ));
                }
                if v.len() > MAX_LINE_BYTES {
                    return Err(StoreError("a state record over its size".to_owned()));
                }
                self.lock()
                    .states
                    .insert(package, StateRecord { ty, value });
                Ok(())
            }
            _ => Err(StoreError("not a store record".to_owned())),
        }
    }

    /// The records written since the last call, oldest first, for the host to journal
    /// (`ratio_cache`, `ratio_state`). A host must call it after every turn: the records wait
    /// here until it does (at most a turn's worth of cache records, 1 MiB, and one state per
    /// package each turn). They hold labelled values: the host redacts them like
    /// `ratio_effect` wherever they leave the daemon.
    #[must_use]
    ///
    /// Only the newest record about each cache key and each package is kept (in the order the
    /// records were written), and an entry the store evicted is journalled as an eviction, so
    /// restoring the coalesced journal gives the same store as restoring every record.
    pub fn take_journal(&self) -> Vec<String> {
        let mut i = self.lock();
        i.pending.clear();
        std::mem::take(&mut i.journal)
            .into_iter()
            .flatten()
            .map(|(_, line)| line)
            .collect()
    }

    /// Every record the store holds now, for a host that compacts its journal.
    #[must_use]
    pub fn snapshot(&self) -> Vec<String> {
        let i = self.lock();
        let mut out: Vec<String> = i.cache.values().map(|r| self.cache_line(r)).collect();
        let mut states: Vec<(&String, &StateRecord)> = i.states.iter().collect();
        states.sort_by(|a, b| a.0.cmp(b.0));
        out.extend(states.into_iter().map(|(p, r)| self.state_line(p, r)));
        out
    }

    /// The payload bytes the cache records hold.
    #[must_use]
    pub fn cache_bytes(&self) -> usize {
        self.lock().cache_bytes
    }

    /// The number of cache records.
    #[must_use]
    pub fn cache_len(&self) -> usize {
        self.lock().cache.len()
    }

    // ---- for the evaluation ----

    /// The name a cache entry is stored under: its internal key, keyed with the session's
    /// key (the journal never holds a plain digest of a possibly secret key).
    pub(crate) fn entry_key(&self, key: &[u8; 32]) -> String {
        let mut data = b"ratio-store-key-1\0".to_vec();
        data.extend_from_slice(key);
        crate::tape::redaction_digest(&self.key, &data).hex()
    }

    /// The entry for `key` (hex), if it is stored and has not expired at `now`.
    pub(crate) fn cache_get(&self, key: &str, now: i64) -> Option<CacheRecord> {
        let i = self.lock();
        let seq = i.by_key.get(key)?;
        let r = i.cache.get(seq)?;
        if r.expires.is_some_and(|e| e <= now) {
            return None;
        }
        Some(r.clone())
    }

    /// Stores an entry and journals it.
    pub(crate) fn cache_put(
        &self,
        package: &str,
        key: &str,
        ty: &str,
        expires: Option<i64>,
        value: String,
    ) {
        if value.len() > MAX_CACHE_BYTES {
            return;
        }
        let r = CacheRecord {
            package: package.to_owned(),
            key: key.to_owned(),
            ty: ty.to_owned(),
            expires,
            value,
            seq: 0,
        };
        let line = self.cache_line(&r);
        let key = r.key.clone();
        let mut i = self.lock();
        let evicted = i.put_cache(r);
        for k in evicted {
            let l = self.evict_line(&k);
            i.journal_push(Pending::Cache(k), l);
        }
        i.journal_push(Pending::Cache(key), line);
    }

    pub(crate) fn state_get(&self, package: &str) -> Option<StateRecord> {
        self.lock().states.get(package).cloned()
    }

    /// Replaces a package's state and journals it.
    pub(crate) fn state_put(&self, package: &str, r: StateRecord) {
        let line = self.state_line(package, &r);
        let mut i = self.lock();
        i.states.insert(package.to_owned(), r);
        i.journal_push(Pending::State(package.to_owned()), line);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn restored(lines: &[String]) -> Vec<String> {
        let s = SessionStore::new([6; 32]).unwrap();
        for l in lines {
            s.restore(l).unwrap();
        }
        s.snapshot()
    }

    #[test]
    fn the_journal_keeps_the_newest_record_per_key_and_package() {
        let s = SessionStore::new([6; 32]).unwrap();
        let mut every = Vec::new();
        for n in 0..10_000 {
            s.cache_put("p", "k", "t", None, format!("[[\"i\",0,{n}]]"));
            s.state_put(
                "p",
                StateRecord {
                    ty: "t".into(),
                    value: Some(format!("[[\"i\",0,{n}]]")),
                },
            );
            if n % 1000 == 999 {
                every.extend(s.take_journal());
            }
        }
        let s2 = SessionStore::new([6; 32]).unwrap();
        for n in 0..10_000 {
            s2.cache_put("p", "k", "t", None, format!("[[\"i\",0,{n}]]"));
            s2.state_put(
                "p",
                StateRecord {
                    ty: "t".into(),
                    value: Some(format!("[[\"i\",0,{n}]]")),
                },
            );
        }
        let coalesced = s2.take_journal();
        assert_eq!(coalesced.len(), 2);
        assert_eq!(restored(&coalesced), restored(&every));
        assert_eq!(restored(&coalesced), s2.snapshot());
    }

    #[test]
    fn an_evicted_entry_does_not_come_back_from_a_coalesced_journal() {
        let s = SessionStore::new([6; 32]).unwrap();
        let mut every = Vec::new();
        let big = |c: char| "x".repeat(300 * 1024).replace('x', &c.to_string());
        for (k, c) in [
            ("a", 'a'),
            ("b", 'b'),
            ("a", 'c'),
            ("c", 'd'),
            ("d", 'e'),
            ("b", 'f'),
        ] {
            s.cache_put("p", k, "t", None, big(c));
            every.extend(s.take_journal());
        }
        let s2 = SessionStore::new([6; 32]).unwrap();
        for (k, c) in [
            ("a", 'a'),
            ("b", 'b'),
            ("a", 'c'),
            ("c", 'd'),
            ("d", 'e'),
            ("b", 'f'),
        ] {
            s2.cache_put("p", k, "t", None, big(c));
        }
        let coalesced = s2.take_journal();
        assert_eq!(restored(&coalesced), s2.snapshot());
        assert_eq!(restored(&every), s2.snapshot());
        assert!(s2.cache_get("a", 0).is_none(), "`a` was evicted");
    }

    fn labelled_json() -> Value {
        let h = Heap::unmetered();
        let leaf = Value::new_json(&h, Json::Str(Str::plain("secret"))).unwrap();
        let leaf = leaf.with_labels(Labels::source(3));
        let n = Value::new_json(&h, Json::Int(7)).unwrap();
        let arr = Value::new_json(&h, Json::Array(List::from_vec(&h, vec![leaf, n]).unwrap()))
            .unwrap()
            .with_labels(Labels::source(1));
        let key = Value::text("k").with_labels(Labels::source(5));
        Value::new_json(&h, Json::Object(vec![(key, arr)].into())).unwrap()
    }

    #[test]
    fn labelled_json_round_trips_with_every_label() {
        let v = labelled_json();
        let text = encode_json(&v, 1 << 20).unwrap();
        let back = decode_json(&Heap::unmetered(), &text).unwrap();
        assert_eq!(back.scan(), v.scan());
        let Repr::Json(j) = &back.repr else { panic!() };
        let Json::Object(e) = &j.node else { panic!() };
        assert_eq!(e[0].0.labels, Labels::source(5));
        assert_eq!(e[0].1.labels, Labels::source(1));
        assert_eq!(text_labels(&text), v.scan());
    }

    #[test]
    fn epoch_zero_seals_as_the_store_always_did() {
        let key = [9; 32];
        let fields = ["cache", "user:app", "ab", "cd", "", "[[\"n\",4]]"];
        let mut legacy = b"ratio-store-1\0".to_vec();
        for f in fields {
            legacy.extend_from_slice(&(f.len() as u64).to_le_bytes());
            legacy.extend_from_slice(f.as_bytes());
        }
        let expect = crate::tape::redaction_digest(&key, &legacy).hex();
        assert_eq!(SessionStore::new(key).unwrap().seal(&fields), expect);
        assert_eq!(
            SessionStore::with_epoch(key, 0).unwrap().seal(&fields),
            expect
        );
        assert_eq!(SessionStore::with_epoch(key, 0).unwrap().epoch(), 0);
    }

    #[test]
    fn seals_of_different_epochs_never_verify_against_each_other() {
        let key = [9; 32];
        let a = SessionStore::with_epoch(key, 1).unwrap();
        a.cache_put("user:app", "ab", "cd", None, "[[\"n\",4]]".to_owned());
        a.state_put(
            "user:app",
            StateRecord {
                ty: "t".to_owned(),
                value: Some("[[\"n\",0]]".to_owned()),
            },
        );
        let lines = a.take_journal();
        assert_eq!(lines.len(), 2);
        // The same epoch and key restores them.
        let same = SessionStore::with_epoch(key, 1).unwrap();
        for l in &lines {
            same.restore(l).unwrap();
        }
        assert_eq!(same.cache_len(), 1);
        // Another epoch, or the unversioned epoch 0, refuses every record, under the same key.
        for epoch in [0, 2, u64::MAX] {
            let other = SessionStore::with_epoch(key, epoch).unwrap();
            for l in &lines {
                assert!(other.restore(l).is_err(), "epoch {epoch} accepted {l}");
            }
            assert_eq!(other.cache_len(), 0);
        }
        // And an epoch 0 record is refused by epoch 1.
        let zero = SessionStore::new(key).unwrap();
        zero.cache_put("user:app", "ab", "cd", None, "[[\"n\",4]]".to_owned());
        let zl = zero.take_journal();
        assert!(a.restore(&zl[0]).is_err());
        assert!(SessionStore::with_epoch([0; 32], 1).is_err());
    }

    #[test]
    fn a_record_must_carry_its_seal() {
        let s = SessionStore::new([9; 32]).unwrap();
        s.cache_put("user:app", "ab", "cd", None, "[[\"n\",4]]".to_owned());
        let lines = s.take_journal();
        assert_eq!(lines.len(), 1);
        let other = SessionStore::new([9; 32]).unwrap();
        other.restore(&lines[0]).unwrap();
        assert_eq!(other.cache_len(), 1);
        // The labels stripped (bits 4 to 0): the seal no longer verifies.
        let stripped = lines[0].replace("[[\\\"n\\\",4]]", "[[\\\"n\\\",0]]");
        assert_ne!(stripped, lines[0]);
        assert!(
            SessionStore::new([9; 32])
                .unwrap()
                .restore(&stripped)
                .is_err()
        );
        // Another session's key.
        assert!(
            SessionStore::new([8; 32])
                .unwrap()
                .restore(&lines[0])
                .is_err()
        );
    }

    #[test]
    fn the_cache_evicts_oldest_first_within_its_bound() {
        let s = SessionStore::new([1; 32]).unwrap();
        let big = "x".repeat(400 * 1024);
        for k in ["a", "b", "c"] {
            s.cache_put("p", k, "t", None, big.clone());
        }
        assert!(s.cache_bytes() <= MAX_CACHE_BYTES);
        assert!(s.cache_get("a", 0).is_none());
        assert!(s.cache_get("c", 0).is_some());
        assert!(s.cache_get("c", 0).is_some_and(|r| r.expires.is_none()));
    }
}

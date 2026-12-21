//! Cache lookups, `memo` and their producers.

use std::sync::Arc;

use ratio_ir::Loc;

use super::Machine;
use super::control::variant;
use super::state::{K, Mode};
use super::types::fault;
use crate::control::{CacheAnswer, ControlReq, Internal, Lookup, LookupKind, Note, Scope, digest};
use crate::error::{Class as ErrClass, Kind, RtError, raise};
use crate::host::EffectKey;
use crate::labels::Labels;
use crate::ops::steps_for;
use crate::prepare::{NodeId, Prepared};
use crate::value::{Fault, Repr, Value};

impl Machine {
    /// The lookup a `cached` or `once` call makes.
    pub(super) fn lookup_of(
        &mut self,
        node: NodeId,
        which: Internal,
        args: &[Option<Value>],
        ty: Option<u32>,
        loc: Loc,
    ) -> Result<Lookup, RtError> {
        let arg = |i: usize| args.get(i).cloned().flatten();
        let key = arg(0).unwrap_or_default();
        let f = arg(1).unwrap_or_default();
        let mut labels = key.quick();
        let (kind, ttl) = if which == Internal::Once {
            (LookupKind::Once, None)
        } else {
            let scope = self.cache_scope(arg(2), &mut labels, loc)?;
            let ttl = self.cache_ttl(arg(3), &mut labels, loc)?;
            (LookupKind::Cached(scope), ttl)
        };
        let Some(text) = key.as_text() else {
            return Err(raise(
                &self.p,
                Kind::Invalid,
                "a cache key is text",
                labels,
                loc,
            ));
        };
        let ty = ty.unwrap_or(0);
        // The key's text is hashed: charged on its length.
        self.charge(steps_for(text.len() as u64 + 32), loc)?;
        let type_digest = digest::digest(&self.p, ty);
        if kind.persistent() && type_digest.is_none() {
            return Err(raise(
                &self.p,
                Kind::Invalid,
                "a `session`-scoped or `once` value must be schema-able",
                labels,
                loc,
            ));
        }
        let type_digest = type_digest.unwrap_or([0; 32]);
        let package = self.namespace_of(loc);
        let frame = Arc::clone(&self.frames.top().ctx.path);
        let overlay_hash = self.overlay_pin.and_then(|pin| pin.overlay_hash);
        let digest_key = cache_key(
            kind,
            &package,
            &frame,
            text,
            &type_digest,
            overlay_hash.as_ref(),
        );
        let at = self.at(node);
        Ok(Lookup {
            kind,
            key: digest_key,
            labels,
            at,
            frame,
            ttl,
            ty: Some(ty),
            package,
            type_hex: crate::tape::hex(&type_digest),
            f,
            arg: None,
            loc,
        })
    }

    /// The `scope` argument of `cached` (the turn without it); its labels join `labels`.
    fn cache_scope(
        &self,
        arg: Option<Value>,
        labels: &mut Labels,
        loc: Loc,
    ) -> Result<Scope, RtError> {
        let Some(s) = arg else {
            return Ok(Scope::Turn);
        };
        *labels |= s.labels;
        match variant(self, &s).map(|(_, n, _)| n).as_deref() {
            Some("turn") => Ok(Scope::Turn),
            Some("frame") => Ok(Scope::Frame),
            Some("session") => Ok(Scope::Session),
            _ => Err(raise(
                &self.p,
                Kind::Invalid,
                "a malformed `CacheScope`",
                s.labels,
                loc,
            )),
        }
    }

    /// The `ttl` argument of `cached` in microseconds (none without it); its labels join
    /// `labels`.
    fn cache_ttl(
        &self,
        arg: Option<Value>,
        labels: &mut Labels,
        loc: Loc,
    ) -> Result<Option<i64>, RtError> {
        match arg {
            Some(t) if !t.is_none() => {
                *labels |= t.labels;
                match t.repr {
                    Repr::Duration(us) if us >= 0 => Ok(Some(us)),
                    _ => Err(raise(
                        &self.p,
                        Kind::Invalid,
                        "`ttl` must be a duration of at least 0",
                        t.labels,
                        loc,
                    )),
                }
            }
            _ => Ok(None),
        }
    }

    /// Suspends for the scheduler to look `l` up.
    pub(super) fn look_up(&mut self, l: Lookup) {
        let req = ControlReq::Cache(Box::new(l.clone()));
        self.ctl.push(K::CacheWait(Box::new(l)));
        self.mode = Mode::Control(req);
    }

    /// A `memo` function is called with `arg`: its argument's `hash.stable` first.
    pub(super) fn call_memo(
        &mut self,
        p: &Prepared,
        memo: &Value,
        args: crate::builtins::CallArgs,
        loc: Loc,
    ) {
        let arg = args
            .into_vec()
            .into_iter()
            .next()
            .flatten()
            .unwrap_or_default();
        let Some(stable) = crate::builtins::lookup("hash.stable") else {
            return self.invalid("`hash.stable` is missing", Labels::NONE, loc);
        };
        self.ctl.push(K::MemoArg {
            memo: memo.clone(),
            arg: arg.clone(),
            loc,
        });
        self.call_builtin(p, stable, &[Some(arg)], &[], loc);
    }

    /// A `memo` argument's digest is known: the lookup.
    pub(super) fn memo_lookup(&mut self, memo: &Value, arg: Value, digest: &Value, loc: Loc) {
        let Repr::Memo(m) = &memo.repr else {
            return self.invalid("not a `memo` function", Labels::NONE, loc);
        };
        let text = digest.as_text().unwrap_or("");
        let mut input = b"memo\0".to_vec();
        input.extend_from_slice(&m.id);
        input.extend_from_slice(text.as_bytes());
        let key = crate::builtins::blake3::hash(&input);
        let site = self.site_hint;
        let hash = self
            .p
            .hashes
            .get(loc.module as usize)
            .copied()
            .unwrap_or([0; 32]);
        let occurrence = self.frames.next_occ(site);
        let at = EffectKey {
            frame: Arc::clone(&self.frames.top().ctx.path),
            branch: Arc::from(self.frames.branch_path().as_str()),
            site: (hash, site),
            occurrence,
        };
        let l = Lookup {
            kind: LookupKind::Memo,
            key,
            // The argument decided which entry: its labels, deeply, and the function's.
            labels: digest.quick() | memo.labels,
            at,
            frame: Arc::clone(&self.frames.top().ctx.path),
            ttl: None,
            ty: None,
            package: self.namespace_of(loc),
            type_hex: String::new(),
            f: m.f.clone(),
            arg: Some(arg),
            loc,
        };
        self.look_up(l);
    }

    /// The scheduler answers the lookup this machine waits on.
    pub(crate) fn cache_answer(&mut self, a: CacheAnswer) {
        let arc = Arc::clone(&self.p);
        let p: &Prepared = &arc;
        let Some(K::CacheWait(l)) = self.ctl.pop() else {
            return self.invalid("no cache lookup is awaited", Labels::NONE, Loc::default());
        };
        let loc = l.at_loc();
        match a {
            CacheAnswer::Value(v) => self.deliver_hit(v.with_labels(l.labels), loc),
            CacheAnswer::Stored(text, extra) => {
                // A persistent entry's JSON, decoded at `T`: charged on its length first.
                if let Err(e) = self.charge(steps_for(text.len() as u64), loc) {
                    return self.fail(e);
                }
                match self.decode_stored(&text, l.ty.unwrap_or(0), loc) {
                    Ok(v) => self.deliver_hit(v.with_labels(l.labels | extra), loc),
                    Err(e) => self.fail(e),
                }
            }
            CacheAnswer::Compute { registered } => {
                let f = l.f.clone();
                let args: Vec<Option<Value>> = l.arg.clone().map(Some).into_iter().collect();
                self.ctl.push(K::Produce {
                    lookup: l,
                    registered,
                });
                self.invoke(p, &f, args.into(), &[], loc);
            }
            CacheAnswer::Fail(e) => self.fail(e),
        }
    }

    /// Labelled JSON from the store (or a tape), as a value of type `ty`.
    pub(crate) fn decode_stored(&self, text: &str, ty: u32, loc: Loc) -> Result<Value, RtError> {
        // The parse's working memory (the tokens) is charged for as long as it lives.
        let _scratch = self
            .heap
            .alloc((text.len() as u64).saturating_mul(8))
            .map_err(|_| fault(&self.p, Fault::Heap, Labels::NONE, loc))?;
        let j = crate::control::store::decode_json(&self.heap, text)
            .map_err(|f| fault(&self.p, f, Labels::NONE, loc))?;
        match crate::json::decode(&self.p, &self.heap, &j, ty) {
            Ok(Ok(v)) => Ok(v),
            Ok(Err(_)) => Err(raise(
                &self.p,
                Kind::Invalid,
                "a stored value no longer fits its type",
                j.quick(),
                loc,
            )),
            Err(f) => Err(fault(&self.p, f, j.quick(), loc)),
        }
    }

    /// A hit (or a producer's own result): refused in a frame without `secrets` when labelled.
    pub(super) fn deliver_hit(&mut self, v: Value, loc: Loc) {
        if self.refuses_secret(&v) {
            let e = raise(
                &self.p,
                Kind::Denied("sees"),
                "a cached value carrying a secret reached a frame whose `sees` lacks `secrets`",
                Labels::NONE,
                loc,
            );
            return self.fail(e);
        }
        self.mode = Mode::Ret(v);
    }

    /// A producer's `f` returned `v` (from `ret`).
    pub(super) fn produced(&mut self, l: &Lookup, registered: bool, v: Value) {
        let loc = l.at_loc();
        if registered {
            let json = if l.kind.persistent() {
                // Encoding the value for the session's store is paid for on its weight, in
                // record and replay alike.
                if let Err(e) = self.charge(steps_for(v.weight()), loc) {
                    // The producer failed after all.
                    self.notes.push(Note::Failed {
                        key: l.key,
                        at: l.at.clone(),
                        cancelled: false,
                    });
                    return self.fail(e);
                }
                crate::json::encode(&self.p, &self.heap, &v, l.ty.unwrap_or(0), &[], 0).ok()
            } else {
                None
            };
            self.notes.push(Note::Produced {
                key: l.key,
                at: l.at.clone(),
                value: v.clone(),
                json,
            });
        }
        self.deliver_hit(v.with_labels(l.labels), loc);
    }

    /// A producer's `f` raised (from `unwind`).
    pub(super) fn produce_failed(&mut self, l: &Lookup, registered: bool, e: &RtError) {
        if registered {
            self.notes.push(Note::Failed {
                key: l.key,
                at: l.at.clone(),
                cancelled: e.class == ErrClass::Cancelled,
            });
        }
    }

    /// What this machine has told the scheduler since the last call.
    pub(crate) fn take_notes(&mut self) -> Vec<Note> {
        std::mem::take(&mut self.notes)
    }

    // ---- state ----
}

impl Lookup {
    fn at_loc(&self) -> Loc {
        self.loc
    }
}

/// The digest a lookup is keyed by: the package, the built-in, the scope, the key text and the
/// value type's digest, each length-prefixed.
fn cache_key(
    kind: LookupKind,
    package: &str,
    frame: &str,
    text: &str,
    type_digest: &[u8; 32],
    overlay_hash: Option<&[u8; 32]>,
) -> [u8; 32] {
    let mut input = Vec::with_capacity(text.len() + 128);
    for part in [
        package.as_bytes(),
        match kind {
            LookupKind::Once => b"once",
            LookupKind::Cached(_) => b"cached",
            LookupKind::Memo => b"memo",
        },
        match kind {
            LookupKind::Cached(Scope::Frame) => frame.as_bytes(),
            LookupKind::Cached(Scope::Turn) => b"turn",
            _ => b"session",
        },
        text.as_bytes(),
        type_digest,
    ] {
        input.extend_from_slice(&(part.len() as u64).to_le_bytes());
        input.extend_from_slice(part);
    }
    if let Some(overlay_hash) = overlay_hash {
        input.extend_from_slice(&32u64.to_le_bytes());
        input.extend_from_slice(overlay_hash);
    }
    crate::builtins::blake3::hash(&input)
}

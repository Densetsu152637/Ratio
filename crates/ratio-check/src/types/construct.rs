//! Building types: constructors, rebuilding, substitution, resolution and erasure.

use std::collections::HashMap;

use super::{EnumId, Erase, Field, HAS_PARAM, HAS_VAR, Handle, ParamId, Ty, TypeId, Types};

impl Types {
    /// The type of `handle`.
    pub fn handle(&mut self, handle: Handle) -> TypeId {
        self.intern(Ty::Handle(handle))
    }

    /// The type of the parameter `param`.
    pub fn param(&mut self, param: ParamId) -> TypeId {
        self.intern(Ty::Param(param))
    }

    /// `T?`; `T??` is `T?`.
    pub fn option(&mut self, t: TypeId) -> TypeId {
        match self.get(t) {
            Ty::Option(_) | Ty::Error => t,
            _ => self.intern(Ty::Option(t)),
        }
    }

    /// The type `List<t>`.
    pub fn list(&mut self, t: TypeId) -> TypeId {
        self.wrap(t, Ty::List)
    }

    /// The type `Task<t>`.
    pub fn task(&mut self, t: TypeId) -> TypeId {
        self.wrap(t, Ty::Task)
    }

    /// The type `Secret<t>`.
    pub fn secret(&mut self, t: TypeId) -> TypeId {
        self.wrap(t, Ty::Secret)
    }

    /// `Computed<T>`.
    pub fn computed(&mut self, t: TypeId) -> TypeId {
        self.wrap(t, Ty::Computed)
    }

    fn wrap(&mut self, t: TypeId, make: fn(TypeId) -> Ty) -> TypeId {
        if t == TypeId::ERROR {
            return t;
        }
        self.intern(make(t))
    }

    /// The type `Map<k, v>`; an error type if either is one.
    pub fn map(&mut self, k: TypeId, v: TypeId) -> TypeId {
        if k == TypeId::ERROR || v == TypeId::ERROR {
            return TypeId::ERROR;
        }
        self.intern(Ty::Map(k, v))
    }

    /// A tuple; the empty tuple is `()`.
    pub fn tuple(&mut self, ts: Vec<TypeId>) -> TypeId {
        if ts.is_empty() {
            return TypeId::UNIT;
        }
        if ts.contains(&TypeId::ERROR) {
            return TypeId::ERROR;
        }
        self.intern(Ty::Tuple(ts.into()))
    }

    /// A record; the fields are sorted by name (names must be distinct).
    pub fn record(&mut self, mut fields: Vec<Field>) -> TypeId {
        if fields.iter().any(|f| f.ty == TypeId::ERROR) {
            return TypeId::ERROR;
        }
        fields.sort_by(|a, b| a.name.cmp(&b.name));
        self.intern(Ty::Record(fields.into()))
    }

    /// The enum `id` applied to `args`; an error type if an argument is one.
    pub fn enum_type(&mut self, id: EnumId, args: Vec<TypeId>) -> TypeId {
        if args.contains(&TypeId::ERROR) {
            return TypeId::ERROR;
        }
        self.intern(Ty::Enum(id, args.into()))
    }

    /// The function type from `params` to `ret`; an error type if any is one.
    pub fn function(&mut self, params: Vec<TypeId>, ret: TypeId) -> TypeId {
        if params.contains(&TypeId::ERROR) || ret == TypeId::ERROR {
            return TypeId::ERROR;
        }
        self.intern(Ty::Fn(params.into(), ret))
    }

    /// The harness type from `params` to `ret`; an error type if any is one.
    pub fn harness(&mut self, params: Vec<TypeId>, ret: TypeId) -> TypeId {
        if params.contains(&TypeId::ERROR) || ret == TypeId::ERROR {
            return TypeId::ERROR;
        }
        self.intern(Ty::Harness(params.into(), ret))
    }

    /// The type of the read-only field `name` of a `Quote` (chapter 03): `text` and `label` are
    /// untrusted text, `found` a list of integers, the rest integers.
    pub fn quote_field(&mut self, name: &str) -> Option<TypeId> {
        Some(match name {
            "text" | "label" => TypeId::UNTRUSTED_STR,
            "source" | "start" | "end" | "matches" => TypeId::INT,
            "found" => self.list(TypeId::INT),
            _ => return None,
        })
    }

    /// `Untrusted<T>`, mapped by structure (chapter 03, "`Untrusted<T>` is deep").
    pub fn untrusted(&mut self, t: TypeId) -> TypeId {
        if let Some(&done) = self.untrusted_memo.get(&t) {
            return done;
        }
        if !self.burn() {
            return TypeId::ERROR;
        }
        let mapped = match self.get(t).clone() {
            Ty::Str | Ty::UserText | Ty::Brief | Ty::UntrustedStr => TypeId::UNTRUSTED_STR,
            Ty::TrustedPrompt => TypeId::PROMPT,
            Ty::List(a) => {
                let a = self.untrusted(a);
                self.list(a)
            }
            Ty::Option(a) => {
                let a = self.untrusted(a);
                self.option(a)
            }
            Ty::Secret(a) => {
                let a = self.untrusted(a);
                self.secret(a)
            }
            Ty::Map(k, v) => {
                let (k, v) = (self.untrusted(k), self.untrusted(v));
                self.map(k, v)
            }
            Ty::Tuple(ts) => {
                let ts = ts.iter().map(|t| self.untrusted(*t)).collect();
                self.tuple(ts)
            }
            Ty::Record(fields) => {
                let fields = fields
                    .iter()
                    .map(|f| Field {
                        name: f.name.clone(),
                        ty: self.untrusted(f.ty),
                        optional: f.optional,
                    })
                    .collect();
                let mapped = self.record(fields);
                self.inherit_meta(t, mapped);
                mapped
            }
            Ty::Enum(id, _) if self.enum_def(id).unit_only() => t,
            Ty::Enum(..) | Ty::Param(_) | Ty::Var(_) => self.intern(Ty::Untrusted(t)),
            _ => t,
        };
        self.untrusted_memo.insert(t, mapped);
        mapped
    }

    /// `t` with every node rebuilt by `leaf` where it answers, through the constructors (so the
    /// result is normalised); `memo` keeps shared subtypes from being visited twice.
    pub(crate) fn rebuild(
        &mut self,
        t: TypeId,
        leaf: &mut dyn FnMut(&mut Types, &Ty) -> Option<TypeId>,
        memo: &mut HashMap<TypeId, TypeId>,
    ) -> TypeId {
        if self.nodes[t.0 as usize].flags & (HAS_VAR | HAS_PARAM) == 0 {
            return t;
        }
        if let Some(&done) = memo.get(&t) {
            return done;
        }
        if !self.burn() {
            return TypeId::ERROR;
        }
        let ty = self.get(t).clone();
        if let Some(done) = leaf(self, &ty) {
            memo.insert(t, done);
            return done;
        }
        let mut go = |types: &mut Types, t: TypeId| types.rebuild(t, leaf, memo);
        let done = match ty {
            Ty::Task(a) => {
                let a = go(self, a);
                self.task(a)
            }
            Ty::Computed(a) => {
                let a = go(self, a);
                self.computed(a)
            }
            Ty::Option(a) => {
                let a = go(self, a);
                self.option(a)
            }
            Ty::List(a) => {
                let a = go(self, a);
                self.list(a)
            }
            Ty::Secret(a) => {
                let a = go(self, a);
                self.secret(a)
            }
            Ty::Untrusted(a) => {
                let a = go(self, a);
                self.untrusted(a)
            }
            Ty::Map(k, v) => {
                let (k, v) = (go(self, k), go(self, v));
                self.map(k, v)
            }
            Ty::Tuple(ts) => {
                let ts = ts.iter().map(|t| go(self, *t)).collect();
                self.tuple(ts)
            }
            Ty::Record(fields) => {
                let fields = fields
                    .iter()
                    .map(|f| Field {
                        name: f.name.clone(),
                        ty: go(self, f.ty),
                        optional: f.optional,
                    })
                    .collect();
                let rebuilt = self.record(fields);
                self.inherit_meta(t, rebuilt);
                rebuilt
            }
            Ty::Enum(id, args) => {
                let args = args.iter().map(|t| go(self, *t)).collect();
                self.enum_type(id, args)
            }
            Ty::Fn(ps, r) => {
                let ps = ps.iter().map(|t| go(self, *t)).collect();
                let r = go(self, r);
                self.function(ps, r)
            }
            Ty::Harness(ps, r) => {
                let ps = ps.iter().map(|t| go(self, *t)).collect();
                let r = go(self, r);
                self.harness(ps, r)
            }
            _ => t,
        };
        memo.insert(t, done);
        done
    }

    /// `t` with the type parameters in `args` replaced.
    pub fn substitute(&mut self, t: TypeId, args: &[(ParamId, TypeId)]) -> TypeId {
        if args.is_empty() {
            return t;
        }
        let mut leaf = |_: &mut Types, ty: &Ty| match ty {
            Ty::Param(p) => args.iter().find(|(q, _)| q == p).map(|(_, a)| *a),
            _ => None,
        };
        self.rebuild(t, &mut leaf, &mut HashMap::new())
    }

    /// `t` with every bound inference variable replaced by its binding.
    pub(crate) fn resolve(&mut self, t: TypeId) -> TypeId {
        if !self.has_vars(t) {
            return t;
        }
        let mut leaf = |types: &mut Types, ty: &Ty| match ty {
            Ty::Var(v) => types.vars[v.0 as usize].binding.map(|b| types.resolve(b)),
            _ => None,
        };
        self.rebuild(t, &mut leaf, &mut HashMap::new())
    }

    /// `t` with the labels `what` names removed, by structure: for [`Erase::Trust`],
    /// `Untrusted<T>` becomes `T`, `Untrusted<Str>` and `Brief` become `Str` and `Prompt`
    /// becomes `TrustedPrompt`; for [`Erase::Secret`], `Secret<T>` becomes `T`. Memoised;
    /// out of budget, the error type.
    pub(crate) fn erase(&mut self, t: TypeId, what: Erase) -> TypeId {
        if what == Erase::Secret && !self.secret_inside(t) {
            return t;
        }
        if let Some(&done) = self.erase_memo.get(&(t, what)) {
            return done;
        }
        if !self.burn() {
            return TypeId::ERROR;
        }
        let go = |types: &mut Types, x: TypeId| types.erase(x, what);
        let done = match self.get(t).clone() {
            Ty::UntrustedStr | Ty::Brief if what == Erase::Trust => TypeId::STR,
            Ty::Prompt if what == Erase::Trust => TypeId::TRUSTED_PROMPT,
            Ty::Untrusted(a) if what == Erase::Trust => go(self, a),
            Ty::Secret(a) if what == Erase::Secret => go(self, a),
            Ty::Untrusted(a) => {
                let a = go(self, a);
                self.untrusted(a)
            }
            Ty::Secret(a) => {
                let a = go(self, a);
                self.secret(a)
            }
            Ty::Task(a) => {
                let a = go(self, a);
                self.task(a)
            }
            Ty::Computed(a) => {
                let a = go(self, a);
                self.computed(a)
            }
            Ty::Option(a) => {
                let a = go(self, a);
                self.option(a)
            }
            Ty::List(a) => {
                let a = go(self, a);
                self.list(a)
            }
            Ty::Map(k, v) => {
                let (k, v) = (go(self, k), go(self, v));
                self.map(k, v)
            }
            Ty::Tuple(ts) => {
                let ts = ts.iter().map(|t| go(self, *t)).collect();
                self.tuple(ts)
            }
            Ty::Record(fields) => {
                let fields = fields
                    .iter()
                    .map(|f| Field {
                        name: f.name.clone(),
                        ty: go(self, f.ty),
                        optional: f.optional,
                    })
                    .collect();
                self.record(fields)
            }
            Ty::Enum(id, args) => {
                let args = args.iter().map(|t| go(self, *t)).collect();
                self.enum_type(id, args)
            }
            Ty::Fn(ps, r) => {
                let ps = ps.iter().map(|t| go(self, *t)).collect();
                let r = go(self, r);
                self.function(ps, r)
            }
            Ty::Harness(ps, r) => {
                let ps = ps.iter().map(|t| go(self, *t)).collect();
                let r = go(self, r);
                self.harness(ps, r)
            }
            _ => t,
        };
        self.erase_memo.insert((t, what), done);
        done
    }
}

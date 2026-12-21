//! What a type holds: trusted text, verified, computed and quote values, payloads and kinds.

use std::collections::HashSet;

use super::{EnumId, ParamId, Ty, TypeId, Types};

impl Types {
    /// Whether a value of type `t` may hold trusted text (`Str`, `UserText`, `Brief` or a
    /// `TrustedPrompt`) anywhere, inside records, lists, options, maps, tuples and enum
    /// payloads included (chapter 07: a harness with such a parameter is not offerable to
    /// models). It fails closed: out of budget, and for every type whose contents it cannot
    /// see or that a model's JSON cannot give (a prompt, a type parameter, an unbound
    /// inference variable, an error, a handle, a task, a function or harness, a transcript, a
    /// tool name or set), `true`. `Untrusted<T>` holds none, whatever `T` is.
    pub fn holds_trusted_text(&mut self, t: TypeId) -> bool {
        let mut seen: HashSet<TypeId> = HashSet::new();
        let mut work = vec![t];
        while let Some(x) = work.pop() {
            if !seen.insert(x) {
                continue;
            }
            if !self.burn() {
                return true;
            }
            match self.get(x).clone() {
                // Trusted text, then what the walk cannot see into or a model cannot give.
                Ty::Str
                | Ty::UserText
                | Ty::Brief
                | Ty::TrustedPrompt
                | Ty::Prompt
                | Ty::Error
                | Ty::Param(_)
                | Ty::Handle(_)
                | Ty::Task(_)
                // A model's JSON cannot give one.
                | Ty::Computed(_)
                | Ty::Fn(..)
                | Ty::Harness(..)
                | Ty::Transcript
                | Ty::ToolName
                | Ty::ToolSet => return true,
                Ty::Var(v) => match self.binding_of(v) {
                    Some(b) => work.push(b),
                    None => return true,
                },
                Ty::Untrusted(inner) if !matches!(self.get(inner), Ty::Enum(..)) => {}
                Ty::Enum(id, _) => {
                    self.push_payloads(x, id, &mut work);
                }
                Ty::Untrusted(inner) if matches!(self.get(inner), Ty::Enum(..)) => {
                    let id = self.as_enum(x).unwrap_or(EnumId(0));
                    self.push_payloads(x, id, &mut work);
                }
                _ => work.extend(self.parts(x).into_iter().map(|(p, _)| p)),
            }
        }
        false
    }

    /// Whether a value of type `t` may hold a function or a harness anywhere, inside records,
    /// lists, options, maps, tuples and enum payloads included (chapter 03, "Effect classes": a
    /// body of the `model` class may not take one, since calling it could run any effect).
    /// Fails closed: out of budget, and for an unbound inference variable, `true`. A type
    /// parameter is opaque to the body (it cannot call a value of that type), so it holds
    /// none.
    pub fn holds_callable(&mut self, t: TypeId) -> bool {
        let mut seen: HashSet<TypeId> = HashSet::new();
        let mut work = vec![t];
        while let Some(x) = work.pop() {
            if !seen.insert(x) {
                continue;
            }
            if !self.burn() {
                return true;
            }
            match self.get(x).clone() {
                Ty::Fn(..) | Ty::Harness(..) => return true,
                Ty::Var(v) => match self.binding_of(v) {
                    Some(b) => work.push(b),
                    None => return true,
                },
                Ty::Enum(id, _) => {
                    self.push_payloads(x, id, &mut work);
                }
                Ty::Untrusted(inner) if matches!(self.get(inner), Ty::Enum(..)) => {
                    let id = self.as_enum(x).unwrap_or(EnumId(0));
                    self.push_payloads(x, id, &mut work);
                }
                _ => work.extend(self.parts(x).into_iter().map(|(p, _)| p)),
            }
        }
        false
    }

    /// Whether `t` is or holds a `Verified` anywhere (an enum's payloads included). Fails
    /// closed: out of budget, `true`.
    pub fn holds_verified(&mut self, t: TypeId) -> bool {
        let mut seen: HashSet<TypeId> = HashSet::new();
        let mut work = vec![t];
        while let Some(x) = work.pop() {
            if !seen.insert(x) {
                continue;
            }
            if !self.burn() {
                return true;
            }
            match self.get(x).clone() {
                Ty::Verified => return true,
                Ty::Enum(id, _) => {
                    self.push_payloads(x, id, &mut work);
                }
                Ty::Untrusted(inner) if matches!(self.get(inner), Ty::Enum(..)) => {
                    let id = self.as_enum(x).unwrap_or(EnumId(0));
                    self.push_payloads(x, id, &mut work);
                }
                _ => work.extend(self.parts(x).into_iter().map(|(p, _)| p)),
            }
        }
        false
    }

    /// Whether `t` is or holds a `ToolName` or `ToolSet` anywhere (a function's result and an
    /// enum's payloads included). Fails closed on an unbound inference variable and when out of
    /// budget; a type parameter holds none (its instance is checked where it is known).
    pub fn holds_tool_names(&mut self, t: TypeId) -> bool {
        let mut seen: HashSet<TypeId> = HashSet::new();
        let mut work = vec![t];
        while let Some(x) = work.pop() {
            if !seen.insert(x) {
                continue;
            }
            if !self.burn() {
                return true;
            }
            match self.get(x).clone() {
                Ty::ToolName | Ty::ToolSet => return true,
                Ty::Var(v) => match self.vars[v.0 as usize].binding {
                    Some(b) => work.push(b),
                    None => return true,
                },
                Ty::Enum(id, _) => {
                    self.push_payloads(x, id, &mut work);
                }
                Ty::Untrusted(inner) if matches!(self.get(inner), Ty::Enum(..)) => {
                    let id = self.as_enum(x).unwrap_or(EnumId(0));
                    self.push_payloads(x, id, &mut work);
                }
                _ => work.extend(self.parts(x).into_iter().map(|(p, _)| p)),
            }
        }
        false
    }

    /// Whether `t` is or holds a `Computed` anywhere (an enum's payloads included). Fails
    /// closed: out of budget, `true`.
    pub fn holds_computed(&mut self, t: TypeId) -> bool {
        let mut seen: HashSet<TypeId> = HashSet::new();
        let mut work = vec![t];
        while let Some(x) = work.pop() {
            if !seen.insert(x) {
                continue;
            }
            if !self.burn() {
                return true;
            }
            match self.get(x).clone() {
                Ty::Computed(_) => return true,
                Ty::Enum(id, _) => {
                    self.push_payloads(x, id, &mut work);
                }
                Ty::Untrusted(inner) if matches!(self.get(inner), Ty::Enum(..)) => {
                    let id = self.as_enum(x).unwrap_or(EnumId(0));
                    self.push_payloads(x, id, &mut work);
                }
                _ => work.extend(self.parts(x).into_iter().map(|(p, _)| p)),
            }
        }
        false
    }

    /// Whether this is the prelude's `Locked` enum, through an `Untrusted` wrapper too.
    pub(crate) fn is_locked(&self, t: TypeId) -> bool {
        self.locked_enum
            .is_some_and(|id| self.as_enum(t) == Some(id))
    }

    /// Whether `t` is or contains a genuine `Locked`, including in enum payloads.
    /// Fails closed when out of budget.
    pub(crate) fn holds_locked(&mut self, t: TypeId) -> bool {
        let mut seen = HashSet::new();
        let mut work = vec![t];
        while let Some(x) = work.pop() {
            if !seen.insert(x) {
                continue;
            }
            if !self.burn() || self.is_locked(x) {
                return true;
            }
            if let Some(id) = self.as_enum(x) {
                self.push_payloads(x, id, &mut work);
            } else {
                work.extend(self.parts(x).into_iter().map(|(p, _)| p));
            }
        }
        false
    }

    /// Whether `t` is or holds a `Quote` anywhere (an enum's payloads included). Fails closed:
    /// out of budget, `true`.
    pub fn holds_quote(&mut self, t: TypeId) -> bool {
        let mut seen: HashSet<TypeId> = HashSet::new();
        let mut work = vec![t];
        while let Some(x) = work.pop() {
            if !seen.insert(x) {
                continue;
            }
            if !self.burn() {
                return true;
            }
            match self.get(x).clone() {
                Ty::Quote => return true,
                Ty::Enum(id, _) => {
                    self.push_payloads(x, id, &mut work);
                }
                Ty::Untrusted(inner) if matches!(self.get(inner), Ty::Enum(..)) => {
                    let id = self.as_enum(x).unwrap_or(EnumId(0));
                    self.push_payloads(x, id, &mut work);
                }
                _ => work.extend(self.parts(x).into_iter().map(|(p, _)| p)),
            }
        }
        false
    }

    /// Pushes the payload type of every variant of enum `id` (as `x` instantiates it) onto `work`.
    fn push_payloads(&mut self, x: TypeId, id: EnumId, work: &mut Vec<TypeId>) {
        let variants = self.enum_def(id).variants.len();
        work.extend((0..variants).filter_map(|i| self.payload(x, i)));
    }

    /// The payload record of variant `index` of the enum type `t` (an `Enum` or an
    /// `Untrusted` enum), with the enum's arguments substituted.
    pub fn payload(&mut self, t: TypeId, index: usize) -> Option<TypeId> {
        let (id, args, untrusted) = match self.get(t) {
            Ty::Enum(id, args) => (*id, args.clone(), false),
            Ty::Untrusted(inner) => match self.get(*inner) {
                Ty::Enum(id, args) => (*id, args.clone(), true),
                _ => return None,
            },
            _ => return None,
        };
        let def = self.enum_def(id);
        let payload = def.variants.get(index)?.payload?;
        let pairs: Vec<(ParamId, TypeId)> = def
            .params
            .iter()
            .copied()
            .zip(args.iter().copied())
            .collect();
        let payload = self.substitute(payload, &pairs);
        Some(if untrusted {
            self.untrusted(payload)
        } else {
            payload
        })
    }

    /// The enum behind `t` (looking through `Untrusted`), if it is one.
    #[must_use]
    pub fn as_enum(&self, t: TypeId) -> Option<EnumId> {
        match self.get(t) {
            Ty::Enum(id, _) => Some(*id),
            Ty::Untrusted(inner) => match self.get(*inner) {
                Ty::Enum(id, _) => Some(*id),
                _ => None,
            },
            _ => None,
        }
    }

    /// Whether `t` is one of the text types (`Str`, `UserText`, `Brief`, `Untrusted<Str>`).
    #[must_use]
    pub fn is_text(&self, t: TypeId) -> bool {
        matches!(
            self.get(t),
            Ty::Str | Ty::UserText | Ty::Brief | Ty::UntrustedStr
        )
    }

    /// Whether `t` may be a map key (chapter 03: `Str`, `Untrusted<Str>`, `Int`, `Bool` or a
    /// unit-only enum; the other text types are `Str`s).
    #[must_use]
    pub fn is_map_key(&self, t: TypeId) -> bool {
        match self.get(t) {
            Ty::Error
            | Ty::Str
            | Ty::UserText
            | Ty::Brief
            | Ty::UntrustedStr
            | Ty::Int
            | Ty::Bool
            | Ty::Param(_)
            | Ty::Var(_) => true,
            Ty::Enum(id, _) => self.enum_def(*id).unit_only(),
            _ => false,
        }
    }
}

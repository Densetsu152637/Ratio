//! Effect requests and the call of a callee (items, built-ins, values).

use std::sync::Arc;

use ratio_ir::Loc;

use super::Machine;
use super::state::K;
use super::types::EffectRequest;
use crate::builtins::{CallArgs, Class, Resume};
use crate::error::{Kind, raise};
use crate::labels::Labels;
use crate::prepare::{NodeId, PCallee, PItemKind, PKind, Prepared};
use crate::value::Value;

impl Machine {
    /// An effect request at `site` in the current frame and branch, with the next occurrence.
    pub(super) fn effect_request(
        &mut self,
        builtin: Arc<str>,
        args: Vec<Option<Value>>,
        site: u32,
        loc: Loc,
        model: Option<Arc<crate::model::ModelSpec>>,
    ) -> EffectRequest {
        self.frames.flush(self.steps);
        let hash = self
            .p
            .hashes
            .get(loc.module as usize)
            .copied()
            .unwrap_or([0; 32]);
        let occurrence = self.frames.next_occ(site);
        self.effects += 1;
        EffectRequest {
            builtin,
            args,
            site: (hash, site),
            loc,
            frame: self.frames.top().ctx.clone(),
            branch: self.frames.branch_path(),
            occurrence,
            in_defer: self.ctl.iter().any(|k| matches!(k, K::Defers { .. })),
            model,
        }
    }

    /// Calls a function the interpreter made (stage 12), as a task.
    pub(super) fn call_native(
        &mut self,
        p: &Prepared,
        n: &Arc<crate::value::NativeData>,
        args: CallArgs,
        loc: Loc,
    ) {
        let args: Vec<Value> = args
            .into_vec()
            .into_iter()
            .map(Option::unwrap_or_default)
            .collect();
        let task = crate::model::native_task(n, args);
        self.ctl.push(K::Task {
            task,
            class: Class::Const,
            n: 0,
            loc,
        });
        self.drive_task(p, Resume::Start);
    }

    /// Makes the call `node` describes, with its callee value (for a call of a value) and its
    /// arguments in parameter order.
    pub(super) fn dispatch(
        &mut self,
        p: &Prepared,
        node: NodeId,
        f: Option<Value>,
        args: CallArgs,
    ) {
        let n = p.node(node);
        let loc = n.loc;
        let PKind::Call {
            callee, type_args, ..
        } = &n.kind
        else {
            return self.invalid("a call node that is not a call", Labels::NONE, loc);
        };
        self.site_hint = n.site;
        self.node_hint = node;
        {
            {
                match callee {
                    PCallee::Item(i) => match &p.items[*i as usize].kind {
                        PItemKind::Func(func) => self.enter(p, *func, args, &[], loc),
                        _ => self.invalid(
                            "a call of an item that is not a function",
                            Labels::NONE,
                            loc,
                        ),
                    },
                    PCallee::Builtin(b) => match Machine::in_place_target(p, node) {
                        Some(target) => self.call_in_place(p, *b, target, args, type_args, loc),
                        None => self.call_builtin(p, *b, &args, type_args, loc),
                    },
                    PCallee::Value(_) => {
                        let f = f.unwrap_or_default();
                        self.invoke(p, &f, args, type_args, loc);
                    }
                    PCallee::Missing(name) => {
                        let e = raise(
                            p,
                            Kind::Unsupported,
                            &format!("the built-in `{name}` arrives with a later stage"),
                            Labels::NONE,
                            loc,
                        );
                        self.fail(e);
                    }
                }
            }
        }
    }
}

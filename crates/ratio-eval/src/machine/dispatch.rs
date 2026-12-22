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

/// The most conversations whose Ratio tool offer is remembered at once.
const MAX_OFFERS: usize = 4096;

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
        let ratio_tools = if &*builtin == "model.chat" {
            self.ratio_offer(&args)
        } else {
            Vec::new()
        };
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
            ratio_tools,
        }
    }

    /// The Ratio tools a `model.chat` with these arguments offers in the current frame
    /// (R-HL/S1), remembered for its conversation so that only they are routed from its
    /// reply's calls. A chat that offers none forgets what the conversation's last one did.
    fn ratio_offer(&mut self, args: &[Option<Value>]) -> Vec<crate::host::RatioTool> {
        let Some(conv) = crate::ratio_tools::conv_of(args) else {
            return Vec::new();
        };
        let tools = args.get(1).cloned().flatten();
        let offer =
            crate::ratio_tools::offer(&self.p, &self.frames.top().ctx.scope.tools, tools.as_ref());
        let mut offers = self
            .shared
            .ratio_offers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if offer.is_empty() {
            offers.remove(&conv);
            return Vec::new();
        }
        // Bounded: past the limit no further conversation is remembered, so its calls go
        // to the engine, which refuses a tool it does not have (fails closed).
        if offers.len() >= MAX_OFFERS && !offers.contains_key(&conv) {
            return Vec::new();
        }
        offers.insert(
            conv,
            offer
                .iter()
                .map(|(t, item)| (std::sync::Arc::clone(&t.name), *item))
                .collect(),
        );
        offer.into_iter().map(|(t, _)| t).collect()
    }

    /// The routing of a dispatch whose calls include some to Ratio tools the conversation's
    /// last `model.chat` offered (R-HL/S1): a task to run in place of the host call. `None`
    /// when no call routes (the dispatch goes to the host as it is).
    pub(super) fn route_task(
        &self,
        builtin: &Arc<str>,
        args: &[Option<Value>],
        site: u32,
    ) -> Option<Box<dyn crate::builtins::Task>> {
        crate::ratio_tools::answered_index(builtin)?;
        let conv = crate::ratio_tools::conv_of(args)?;
        let offered = self
            .shared
            .ratio_offers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&conv)
            .cloned()?;
        let routed = crate::ratio_tools::routed(builtin, args, &offered);
        if routed.is_empty() {
            return None;
        }
        let repeated = routed
            .iter()
            .filter_map(|(c, _)| c.field("id")?.as_text().map(Arc::from))
            .filter(|id: &Arc<str>| crate::ratio_tools::repeats(&self.shared, conv, id))
            .collect();
        Some(Box::new(crate::ratio_tools::RouteTask::new(
            Arc::clone(builtin),
            args.to_vec(),
            routed,
            repeated,
            site,
        )))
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
        let task = crate::model::native_task(n, &args);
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
                        PItemKind::Slot { selected, .. } => {
                            self.enter_slot(p, *selected, args, loc);
                        }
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

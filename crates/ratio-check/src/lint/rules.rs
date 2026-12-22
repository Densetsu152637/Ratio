//! The stated rules of a call: sources, haystacks and formal-evaluation inputs.

use std::collections::HashMap;

use ratio_names::ModuleId;
use ratio_syntax::Span;
use ratio_syntax::ast::{self, Expr, ExprKind, FieldInit};

use crate::analysis::Effects;
use crate::check::{Checker, FnKind, FnSig, ItemSig};
use crate::stated::{self, Dep, Flow, Haystack, Row, STATED_EFFECTS, Src};
use crate::tables::{ArgSource, CallInfo, ItemRef, Key, Origin};
use crate::types::Ty;

use super::{
    Ground, SECRET_INSTANCE, St, bare, callback_exprs, literal_text, record_field, span_key,
};

pub(super) mod gate_callbacks;

impl Checker<'_> {
    /// The stated bits of a call's result, checking its inputs on the way: a built-in's
    /// ([`Checker::builtin_stated`]); a declaration's summary at its arguments, after checking
    /// the arguments for the parameters that reach a formal evaluation (a harness's result is
    /// stated); a call of a function value is stated.
    pub(super) fn call_stated(
        &self,
        st: &mut St<'_>,
        parts: &CallParts<'_>,
        effects: Effects,
    ) -> (Dep, Dep) {
        let Some(info) = parts.info else {
            return (Dep::STATED, Dep::STATED);
        };
        let Some(r) = info.callee else {
            return (Dep::STATED, Dep::STATED);
        };
        let ItemSig::Fn(sig) = self.sig(r) else {
            return (Dep::STATED, Dep::STATED);
        };
        let call = Call {
            span: parts.span,
            info,
            sig,
            args: parts.args,
            flows: parts.flows,
            recv: parts.recv,
            receiver: parts.receiver,
        };
        match r.origin {
            Origin::Std(_) => {
                let Some((module, name)) = self.builtin_names(r) else {
                    return (Dep::STATED, Dep::STATED);
                };
                self.builtin_stated(st, &call, module, name)
            }
            Origin::Module(m) => self.declared_stated(st, &call, (m, r), effects),
        }
    }

    /// The stated bits of a call of a declaration of a checked module: its summary at the
    /// arguments, after checking the arguments of the parameters that reach a formal evaluation.
    fn declared_stated(
        &self,
        st: &mut St<'_>,
        call: &Call<'_>,
        (m, r): (ModuleId, ItemRef),
        effects: Effects,
    ) -> (Dep, Dep) {
        let (span, sig) = (call.span, call.sig);
        let bits: Vec<(Dep, Dep)> = (0..sig.params.len())
            .map(|i| call.param(i).bits())
            .collect();
        let global = st.global;
        // A missing summary fails closed: a stated result, and every parameter reaches.
        let summary = global.summaries.get(&(m, r.index));
        let reach = summary.map_or_else(|| self.reach_all(r, global.formal), |s| s.reach);
        let result = summary.map_or((Dep::STATED, Dep::STATED), |s| s.result);
        self.check_reaching_args(st, call, r, &bits, reach);
        if sig.kind == FnKind::Harness {
            // A harness's result is stated. A `Computed` it returns is as stated as its
            // summary says, as a function's is, when the harness is known (in the
            // caller's package, called by name), so a harness's computed verdict
            // composes; a `Quote`, or anything from another package, stays stated.
            let same_package = global.packages.get(m.0) == Some(&st.package);
            let computed_only = self
                .table_of(st.module)
                .types
                .get(&Key::from(span))
                .is_some_and(|t| {
                    self.holds_evidence(*t, true, 0, &mut Vec::new())
                        && !self.holds_evidence(*t, false, 0, &mut Vec::new())
                });
            let q = if same_package && computed_only && summary.is_some() {
                result.1.subst(&bits)
            } else {
                Dep::STATED
            };
            return (Dep::STATED, q);
        }
        let mut s = result.0.subst(&bits);
        let q = result.1.subst(&bits);
        if effects.intersects(STATED_EFFECTS) {
            s |= Dep::STATED;
        }
        (s, q)
    }

    /// `C0058`: a stated argument passed for a parameter of `r` that reaches an input of a
    /// formal evaluation.
    fn check_reaching_args(
        &self,
        st: &mut St<'_>,
        call: &Call<'_>,
        r: ItemRef,
        bits: &[(Dep, Dep)],
        reach: Dep,
    ) {
        let callee_name =
            crate::check::item_name(&self.item(r).kind).map_or("the function", |n| n.name.as_str());
        for (i, quote) in reach.each_param() {
            let Some((value, haystack)) = bits.get(i).copied() else {
                continue;
            };
            let at = Self::param_expr(call.info, i, call.args, call.receiver)
                .map_or(call.span, |e| e.span);
            let pname = call.sig.params.get(i).map_or("", |p| p.name.as_str());
            let what = if quote {
                format!(
                    "this argument holds a `Quote` or `Computed` a model's choice or \
                     statement decided, and `{callee_name}`'s parameter `{pname}` reaches \
                     an input of a formal evaluation or a commitment key"
                )
            } else {
                format!(
                    "this argument is a value a model stated, and `{callee_name}`'s \
                     parameter `{pname}` reaches an input of a formal evaluation or a \
                     commitment key"
                )
            };
            Self::input(st, if quote { haystack } else { value }, at, &what);
        }
    }

    /// An input of a formal evaluation with bits `dep`: `C0058` when it is stated; a parameter
    /// bit makes the parameter reach one.
    fn input(st: &mut St<'_>, dep: Dep, at: Span, what: &str) {
        if dep.is_stated() && st.collect {
            st.stated_errors.push((
                at,
                format!(
                    "{what}: a value a model or another agent stated cannot become a computed \
                     value (pass evidence as a `Quote` of data no model wrote, or a `Computed`)"
                ),
            ));
        }
        st.reach |= dep.params();
    }

    /// A built-in's result bits (the default rule: every data argument's and every callback's
    /// result; a model's, another agent's or a chosen tool's result is stated, its quotes as
    /// stated as their haystack), the callback rows' parameters, `state`, and the inputs of the
    /// two formal built-ins.
    fn builtin_stated(
        &self,
        st: &mut St<'_>,
        call: &Call<'_>,
        module: &str,
        name: &str,
    ) -> (Dep, Dep) {
        let sig = call.sig;
        let row = stated::callbacks(module, name);
        let row_params = self.register_row_params(st, call, row);
        if st.collect {
            self.record_gate_callback(st, call, (module, name), row);
        }
        let out = self.default_flow(st, call, &row_params);
        let (mut s, mut q) = self.result_bits(st, call, module, name, out);
        let all_stated = match row {
            Some(Row::Stated | Row::Callbacks(_, true)) => true,
            Some(Row::Callbacks(_, false)) => false,
            None => sig.params.iter().any(|p| self.holds_fn(p.ty, 0)),
        };
        if all_stated {
            s = Dep::STATED;
            q = Dep::STATED;
        }
        self.state_rule(st, call, (module, name), out, (s, q))
    }

    /// The callback rows' parameters, for closures written at the call: records them for each
    /// closure (growing what the closure's parameters may hold) and returns, by parameter name,
    /// the bits of the rows that hold the callback itself.
    fn register_row_params(
        &self,
        st: &mut St<'_>,
        call: &Call<'_>,
        row: Option<Row>,
    ) -> HashMap<&'static str, Vec<(Dep, Dep)>> {
        let mut row_params: HashMap<&'static str, Vec<(Dep, Dep)>> = HashMap::new();
        let Some(Row::Callbacks(cbs, _)) = row else {
            return row_params;
        };
        for cb in cbs {
            let bits: Vec<(Dep, Dep)> = cb
                .params
                .iter()
                .map(|src| self.src_flow(st, call, *src).bits())
                .collect();
            if let Some(e) = Self::param_named(call.sig, cb.param)
                .and_then(|i| Self::param_expr(call.info, i, call.args, call.receiver))
            {
                for c in callback_exprs(e, cb.field) {
                    let key = span_key(c);
                    let entry = st.cb_params.entry(key).or_default();
                    if entry.len() < bits.len() {
                        entry.resize(bits.len(), (Dep::NONE, Dep::NONE));
                        st.changed_s = true;
                    }
                    for (have, add) in entry.iter_mut().zip(&bits) {
                        let next = (have.0 | add.0, have.1 | add.1);
                        if next != *have {
                            *have = next;
                            st.changed_s = true;
                        }
                    }
                }
            }
            if cb.field.is_none() {
                row_params.insert(cb.param, bits);
            }
        }
        row_params
    }

    /// The default rule: the join of every data argument's flow and every callback's result.
    fn default_flow(
        &self,
        st: &St<'_>,
        call: &Call<'_>,
        row_params: &HashMap<&'static str, Vec<(Dep, Dep)>>,
    ) -> Flow {
        let mut out = Flow::CLEAN;
        for (i, p) in call.sig.params.iter().enumerate() {
            if self.holds_fn(p.ty, 0) {
                if let Some(e) = Self::param_expr(call.info, i, call.args, call.receiver) {
                    let params = row_params.get(crate::builtins::builtin_name(&p.name));
                    out |= self.cb_result(st, e, params.map(Vec::as_slice));
                    // A record argument's data fields (`Stop.max_rounds`).
                    if !matches!(self.types.get(p.ty), Ty::Fn(..)) {
                        out |= Flow {
                            d: false,
                            ..call.param(i)
                        };
                    }
                }
            } else {
                out |= call.param(i);
            }
        }
        out
    }

    /// The value and quote bits of a built-in's result, from the default flow `out`.
    ///
    /// A named tool's result (a file read, an MCP tool the program names, a test run) is
    /// data: the tool is never a source of stated values. It still takes its arguments' bits
    /// under the default rule, or a tool that echoes what it is given (an MCP tool, a file at a
    /// path a model wrote) would turn a stated value into data.
    fn result_bits(
        &self,
        st: &St<'_>,
        call: &Call<'_>,
        module: &str,
        name: &str,
        out: Flow,
    ) -> (Dep, Dep) {
        let sig = call.sig;
        let (mut s, mut q) = out.bits();
        let result_ty = self
            .table_of(st.module)
            .types
            .get(&Key::from(call.span))
            .copied();
        let holds = |computed: bool| {
            result_ty.is_none_or(|t| self.holds_evidence(t, computed, 0, &mut Vec::new()))
        };
        let haystack = stated::haystack(module, name);
        if sig.traits.effects.intersects(STATED_EFFECTS) {
            s = Dep::STATED;
            q = match haystack {
                Some(h) => self.haystack_dep(st, call, h),
                None if (module, name) == ("think", "formalise") => Dep::NONE,
                None if holds(true) => Dep::STATED,
                None => Dep::NONE,
            };
        } else if let Some(h) = haystack {
            q = self.haystack_dep(st, call, h);
        } else if self.declares_quote(sig.ret, 0) {
            // It makes quotes and has no haystack row.
            q = Dep::STATED;
        }
        (s, q)
    }

    /// The rules of `state.get`, `state.set`, `state.update` and the two formal built-ins, on
    /// the result bits `(s, q)`; the other built-ins pass them through.
    fn state_rule(
        &self,
        st: &mut St<'_>,
        call: &Call<'_>,
        (module, name): (&str, &str),
        out: Flow,
        (mut s, mut q): (Dep, Dep),
    ) -> (Dep, Dep) {
        let global = st.global;
        let state = global.state.get(&st.package).copied().unwrap_or_default();
        let guard = st.sguard();
        match (module, name) {
            ("state", "get") => {
                s |= state.0;
                q |= state.1;
            }
            ("state", "set") => {
                let v = call.param(0);
                st.state_writes.0 |= v.s | guard;
                st.state_writes.1 |= v.q | guard;
            }
            ("state", "update") => {
                s |= state.0;
                q |= state.1;
                st.state_writes.0 |= out.s | guard;
                st.state_writes.1 |= out.q | guard;
            }
            ("formal", "eval") => {
                q = Dep::NONE;
                self.formal_inputs(st, call, false);
            }
            ("think", "formalise") => self.formal_inputs(st, call, true),
            ("commitments", "propose") => Self::key_input(st, call, "target"),
            ("commitments", "read") => Self::key_input(st, call, "keys"),
            _ => {}
        }
        (s, q)
    }

    /// A commitment key target (R-HL/S8, chapter 06 `commitments`): the interpreter derives
    /// keys from declared targets, never from model text, so a stated target, even one passed
    /// through `trust`, is `C0058`; a parameter bit makes the parameter reach one.
    fn key_input(st: &mut St<'_>, call: &Call<'_>, name: &str) {
        let Some(i) = Self::param_named(call.sig, name) else {
            return;
        };
        let f = call.param(i);
        let dep = f.s | f.q;
        if dep.is_stated() && st.collect {
            st.stated_errors.push((
                Self::arg_span(call, i),
                "the commitment key target is a value a model or another agent stated: a key is \
                 derived from a declared target, never from model text"
                    .to_owned(),
            ));
        }
        st.reach |= dep.params();
    }

    /// A callback row's source.
    fn src_flow(&self, st: &St<'_>, call: &Call<'_>, src: Src) -> Flow {
        let named = |n: &str| Self::param_named(call.sig, n);
        match src {
            Src::Arg(n) => named(n).map_or(Flow::CLEAN, |i| call.param(i)),
            Src::Clean => Flow::CLEAN,
            Src::Stated => Flow::stated(false),
            Src::Result(n) => named(n)
                .and_then(|i| Self::param_expr(call.info, i, call.args, call.receiver))
                .map_or(Flow::CLEAN, |e| self.cb_result(st, e, None)),
            Src::State => {
                let (s, q) = st
                    .global
                    .state
                    .get(&st.package)
                    .copied()
                    .unwrap_or_default();
                Flow { d: false, s, q }
            }
            Src::Minted => Flow {
                d: false,
                s: Dep::STATED,
                q: Dep::NONE,
            },
            Src::Join(xs) => xs
                .iter()
                .fold(Flow::CLEAN, |acc, x| acc | self.src_flow(st, call, *x)),
        }
    }

    /// The bits of the haystack of the quotes a quote-making built-in makes.
    fn haystack_dep(&self, st: &St<'_>, call: &Call<'_>, haystack: Haystack) -> Dep {
        let named = |n: &str| Self::param_named(call.sig, n);
        match haystack {
            Haystack::Arg(n) => named(n).map_or(Dep::STATED, |i| call.param(i).choice()),
            Haystack::Sections => {
                let ground = Self::sections_ground(call);
                let Some(prompt) = named("p")
                    .and_then(|i| Self::param_expr(call.info, i, call.args, call.receiver))
                else {
                    return Dep::STATED;
                };
                let Some(sections) = self.prompt_sections(st, bare(prompt)) else {
                    return Dep::STATED;
                };
                sections
                    .into_iter()
                    .filter(|(label, _)| match (&ground, label) {
                        (Ground::Labels(ls), Some(l)) => ls.contains(l),
                        _ => true,
                    })
                    .fold(Dep::NONE, |acc, (_, dep)| acc | dep)
            }
        }
    }

    /// What the options of a quote-making call say a quote is grounded in: the labels written
    /// in `opts.quote.ground`, none when it is absent, or unknown when it is not written out.
    fn sections_ground(call: &Call<'_>) -> Ground {
        let opts = Self::param_named(call.sig, "opts")
            .and_then(|i| Self::param_expr(call.info, i, call.args, call.receiver));
        let Some(opts) = opts else {
            return Ground::Absent;
        };
        if !matches!(bare(opts).kind, ExprKind::Record(_)) {
            return Ground::Unknown;
        }
        let Some(quote) = record_field(opts, "quote") else {
            return Ground::Absent;
        };
        if !matches!(bare(quote).kind, ExprKind::Record(_)) {
            return Ground::Unknown;
        }
        match record_field(quote, "ground").map(|g| &bare(g).kind) {
            None => Ground::Absent,
            Some(ExprKind::List(items)) => {
                let labels: Option<Vec<String>> = items
                    .iter()
                    .map(|item| {
                        if item.spread {
                            None
                        } else {
                            literal_text(&item.expr)
                        }
                    })
                    .collect();
                labels.map_or(Ground::Unknown, Ground::Labels)
            }
            Some(_) => Ground::Unknown,
        }
    }

    /// The labelled sections of the prompt `inner` (written out, or a call of a named prompt
    /// item, at its arguments) with their stated bits; `None` when they cannot be known.
    fn prompt_sections(&self, st: &St<'_>, inner: &Expr) -> Option<Vec<(Option<String>, Dep)>> {
        let mut sections = Vec::new();
        if let ExprKind::Prompt(body) = &inner.kind {
            self.sections(st, body, &mut sections);
            return Some(sections);
        }
        // A call of a named prompt item: its sections at the call's arguments.
        let info = self.table_of(st.module).calls.get(&Key::from(inner.span))?;
        let ItemRef {
            origin: Origin::Module(m),
            index,
        } = info.callee?
        else {
            return None;
        };
        let r = ItemRef {
            origin: Origin::Module(m),
            index,
        };
        let ItemSig::Fn(sig) = self.sig(r) else {
            return None;
        };
        if sig.kind != FnKind::Prompt {
            return None;
        }
        // Past the budget the summaries hold no sections: unknown, so stated.
        if st.global.gave_up {
            return None;
        }
        let summary = st.global.summaries.get(&(m, index))?;
        let inner_args: &[ast::Arg] = if let ExprKind::Call { args, .. } = &inner.kind {
            args
        } else {
            &[]
        };
        let bits: Vec<(Dep, Dep)> = (0..sig.params.len())
            .map(|i| match info.args.get(i) {
                Some(ArgSource::Arg(k)) => inner_args
                    .get(*k)
                    .and_then(|a| st.seen.get(&Key::from(a.value.span)))
                    .map_or((Dep::STATED, Dep::STATED), |f| f.bits()),
                Some(ArgSource::Default) => (Dep::NONE, Dep::NONE),
                _ => (Dep::STATED, Dep::STATED),
            })
            .collect();
        for (label, dep) in &summary.sections {
            sections.push((label.clone(), dep.subst(&bits)));
        }
        Some(sections)
    }

    /// The inputs of `formal.eval` (its object, operands and solver) or `think.formalise` (its
    /// operands, and the constants and solver of its options): none may be stated (`C0058`).
    fn formal_inputs(&self, st: &mut St<'_>, call: &Call<'_>, formalise: bool) {
        let named = |n: &str| Self::param_named(call.sig, n);
        if let Some(i) = named("operands") {
            self.formal_operands(st, call, i);
        }
        if formalise {
            if let Some(i) = named("formal") {
                Self::formalise_options(st, call, i);
            }
        } else {
            if let Some(i) = named("object") {
                Self::plain_input(st, call, i, "the object is a value a model stated");
            }
            if let Some(i) = named("via") {
                Self::plain_input(st, call, i, "the solver (`via`) is a value a model stated");
            }
        }
    }

    /// Where the argument at parameter `i` is written: its expression, else the call.
    fn arg_span(call: &Call<'_>, i: usize) -> Span {
        Self::param_expr(call.info, i, call.args, call.receiver).map_or(call.span, |e| e.span)
    }

    /// A parameter whose whole flow, stated or quoted, is forbidden.
    fn plain_input(st: &mut St<'_>, call: &Call<'_>, i: usize, what: &str) {
        let f = call.param(i);
        Self::input(st, f.s | f.q, Self::arg_span(call, i), what);
    }

    /// The `operands` of a formal call: each field of a record literal, else the whole value.
    fn formal_operands(&self, st: &mut St<'_>, call: &Call<'_>, i: usize) {
        if let Some(Expr {
            kind: ExprKind::Record(lit),
            ..
        }) = Self::param_expr(call.info, i, call.args, call.receiver).map(bare)
        {
            for f in &lit.fields {
                let (name, span) = match f {
                    FieldInit::Field { name, value } => (name.name.as_str(), value.span),
                    FieldInit::Shorthand(id) => (id.name.as_str(), id.span),
                    FieldInit::Spread(value) => ("..", value.span),
                };
                let flow = st.seen.get(&Key::from(span)).copied().unwrap_or(Flow::ALL);
                let evidence = self
                    .table_of(st.module)
                    .types
                    .get(&Key::from(span))
                    .is_some_and(|t| self.evidence_only(*t));
                if evidence {
                    Self::input(
                        st,
                        flow.q,
                        span,
                        &format!(
                            "the operand `{name}` holds a `Quote` whose haystack a model \
                             stated, or a value a model's statement chose"
                        ),
                    );
                } else {
                    Self::input(
                        st,
                        flow.s | flow.q,
                        span,
                        &format!("the operand `{name}` is a value a model stated"),
                    );
                }
            }
        } else {
            let flow = call.param(i);
            let at = Self::arg_span(call, i);
            let evidence = self
                .table_of(st.module)
                .types
                .get(&Key::from(at))
                .is_some_and(|t| {
                    if let Ty::Record(fields) = self.types.get(*t) {
                        fields.iter().all(|f| self.evidence_only(f.ty))
                    } else {
                        false
                    }
                });
            let dep = if evidence { flow.q } else { flow.s | flow.q };
            Self::input(st, dep, at, "the operands hold a value a model stated");
        }
    }

    /// The options of `think.formalise`: the constants and the solver.
    fn formalise_options(st: &mut St<'_>, call: &Call<'_>, i: usize) {
        match Self::param_expr(call.info, i, call.args, call.receiver) {
            Some(o) if matches!(bare(o).kind, ExprKind::Record(_)) => {
                for (field, what) in [
                    ("consts", "an element of `consts` is a value a model stated"),
                    ("via", "the solver (`via`) is a value a model stated"),
                ] {
                    if let Some(v) = record_field(o, field) {
                        let f = st
                            .seen
                            .get(&Key::from(v.span))
                            .copied()
                            .unwrap_or(Flow::ALL);
                        Self::input(st, f.s | f.q, v.span, what);
                    }
                }
            }
            Some(_) => Self::plain_input(
                st,
                call,
                i,
                "the options' `consts` or `via` hold a value a model stated",
            ),
            None => {}
        }
    }

    /// Notes a call of a generic declaration that may restore a value of its type parameters,
    /// for [`Checker::quote_instances`].
    pub(super) fn note_quote_instance(
        st: &mut St<'_>,
        span: Span,
        info: Option<&crate::tables::CallInfo>,
    ) {
        if let Some(info) = info
            && let Some(ItemRef {
                origin: Origin::Module(m),
                index,
            }) = info.callee
            && !info.type_args.is_empty()
            && let Some(kinds) = st
                .results
                .summaries
                .get(&(m, index))
                .map(|s| s.quote_generic)
            && kinds != 0
        {
            st.quotes.push((span, info.type_args.clone(), kinds));
        }
    }

    /// A trust site decided by a model's own signal (`C0053`): the site is audited
    /// already; this tells the reviewer what decided it.
    pub(super) fn trust_site(
        st: &mut St<'_>,
        span: Span,
        kind: crate::builtins::TrustKind,
        model_only: bool,
    ) {
        if st.collect && model_only {
            st.record_model_guards();
            st.trust.push((
                span,
                format!(
                    "this `{}` is guarded only by a condition derived from model or tool output                      (a model's confidence or answer decides the conversion); check the                      decision is meant to be the model's (`@allow(model_guard)` on the item                      silences this)",
                    kind.name()
                ),
            ));
        }
    }

    /// A statically secret value passed for a generic parameter of a declaration that may
    /// reach a secrecy sink ([`Effects::SINK`]) is refused (`C0037`): the callee's body is
    /// checked at its type parameter, which carries no label, so it cannot refuse the sink
    /// itself. A call whose type arguments hold a secret some other way (from the expected
    /// type, a turbofish) is refused at the call. (A parameter declared `Secret<…>` is checked
    /// in the callee; the built-in secrecy sinks refuse their own arguments.)
    pub(super) fn secret_into_generic(
        &self,
        st: &mut St<'_>,
        span: Span,
        receiver: Option<&Expr>,
        args: &[ast::Arg],
        info: Option<&crate::tables::CallInfo>,
    ) {
        let Some(info) = info else {
            return;
        };
        let Some(r) = info.callee else {
            return;
        };
        let (Origin::Module(_), ItemSig::Fn(sig)) = (r.origin, self.sig(r)) else {
            return;
        };
        let table = &self.table_of(st.module);
        let mut found = false;
        for (param, source) in sig.params.iter().zip(&info.args) {
            if !self.types.has_params(param.ty) {
                continue;
            }
            let at = match source {
                ArgSource::Arg(k) => args.get(*k).map(|a| a.value.span),
                ArgSource::Receiver => receiver.map(|e| e.span),
                ArgSource::Default => None,
            };
            let Some(at) = at else {
                continue;
            };
            if table
                .types
                .get(&Key::from(at))
                .is_some_and(|t| self.types.secret_inside(*t))
            {
                found = true;
                st.errors.push((
                    at,
                    format!(
                        "a secret cannot be passed for the generic parameter `{}` of a function \
                         that may reach a secrecy sink (a model, a tool, the network, a \
                         command, a write, delegation): it could send the secret on \
                         (`declassify` asks the user)",
                        param.name
                    ),
                ));
            }
        }
        if !found && info.type_args.iter().any(|t| self.types.secret_inside(*t)) {
            st.errors.push((span, SECRET_INSTANCE.to_owned()));
        }
    }
}

/// A call as the walk has it, before its callee is known to be a declaration with a
/// signature: what [`Checker::call_stated`] builds a [`Call`] from.
pub(super) struct CallParts<'c> {
    pub(super) span: Span,
    pub(super) info: Option<&'c CallInfo>,
    pub(super) args: &'c [ast::Arg],
    pub(super) flows: &'c [Flow],
    pub(super) recv: Flow,
    pub(super) receiver: Option<&'c Expr>,
}

/// A call being walked: what the stated rules read of it.
struct Call<'c> {
    span: Span,
    info: &'c CallInfo,
    sig: &'c FnSig,
    args: &'c [ast::Arg],
    flows: &'c [Flow],
    recv: Flow,
    receiver: Option<&'c Expr>,
}

impl Call<'_> {
    /// What fills parameter `i`: its argument's flow, the receiver's, or a default (clean).
    fn param(&self, i: usize) -> Flow {
        match self.info.args.get(i) {
            Some(ArgSource::Arg(k)) => self.flows.get(*k).copied().unwrap_or(Flow::ALL),
            Some(ArgSource::Receiver) => self.recv,
            Some(ArgSource::Default) | None => Flow::CLEAN,
        }
    }
}

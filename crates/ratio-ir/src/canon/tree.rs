//! Canonical expression, statement, pattern and prompt tree forms.

use std::fmt::Write as _;

use crate::ir::{
    ArgFrom, Arm, AssignOp, Callee, Catch, Expr, ExprKind, Func, ItemId, ListItem, Lit, Pattern,
    PlaceStep, PromptPart, RecordPart, RecordPat, Stmt, UnOp,
};

use super::{Writer, quote};

impl Writer<'_> {
    fn lit(&mut self, l: &Lit) {
        match l {
            Lit::Unit => self.out.push_str("(unit)"),
            Lit::None => self.out.push_str("(none)"),
            Lit::Bool(b) => {
                let _ = write!(self.out, "(bool {b})");
            }
            Lit::Int(v) => {
                let _ = write!(self.out, "(int {v})");
            }
            Lit::Float(v) => {
                let _ = write!(self.out, "(float {:016x})", v.to_bits());
            }
            Lit::Duration(v) => {
                let _ = write!(self.out, "(duration {v})");
            }
            Lit::Money(v) => {
                let _ = write!(self.out, "(money {v})");
            }
            Lit::Str(s) => {
                self.out.push_str("(str ");
                self.out.push_str(&quote(s));
                self.out.push(')');
            }
        }
    }

    fn exprs(&mut self, xs: &mut [Expr]) {
        for x in xs {
            self.out.push(' ');
            self.expr(x);
        }
    }

    fn opt(&mut self, x: Option<&mut Box<Expr>>) {
        match x {
            Some(x) => {
                self.out.push(' ');
                self.expr(x);
            }
            None => self.out.push_str(" -"),
        }
    }

    fn args(&mut self, args: &mut [Expr], order: &[ArgFrom], type_args: &[u32]) {
        self.out.push_str(" (args");
        self.exprs(args);
        self.out.push_str(") (order");
        for o in order {
            match o {
                ArgFrom::Written(i) => {
                    let _ = write!(self.out, " {i}");
                }
                ArgFrom::Default => self.out.push_str(" default"),
            }
        }
        self.out.push_str(") (types");
        for t in type_args {
            self.out.push(' ');
            self.ty(*t);
        }
        self.out.push(')');
    }

    pub(super) fn expr_inner(&mut self, e: &mut Expr) {
        e.id = self.next;
        self.next += 1;
        match &mut e.kind {
            ExprKind::Lit(l) => self.lit(l),
            ExprKind::Local(s) => self.local(*s),
            ExprKind::Item(id) => self.item_ref(*id),
            ExprKind::Builtin(n) => self.builtin_ref(n),
            ExprKind::Concat(xs) => self.sequence("concat", xs),
            ExprKind::Show { value, spec } => self.show(value, spec.as_deref()),
            ExprKind::Tuple(xs) => self.sequence("tuple", xs),
            ExprKind::List(items) => self.list(items),
            ExprKind::Record { parts, ty } => self.record(parts, *ty),
            ExprKind::Map(entries) => self.map(entries),
            ExprKind::Variant {
                enum_,
                index,
                payload,
            } => self.variant(*enum_, *index, payload.as_mut()),
            ExprKind::Block(stmts) => self.block(stmts),
            ExprKind::Unary(op, x) => self.unary(*op, x),
            ExprKind::Binary(op, a, b) => self.binary(op.name(), a, b),
            ExprKind::And(a, b) => self.pair("and", a, b),
            ExprKind::Or(a, b) => self.pair("or", a, b),
            ExprKind::Coalesce(a, b) => self.pair("coalesce", a, b),
            ExprKind::Is {
                value,
                enum_,
                index,
            } => self.is_variant(value, *enum_, *index),
            ExprKind::Call {
                callee,
                args,
                order,
                type_args,
            } => self.call(callee, args, order, type_args),
            ExprKind::Effect {
                builtin,
                args,
                order,
                type_args,
                trusted_prompt_result,
            } => self.effect(builtin, args, order, type_args, *trusted_prompt_result),
            ExprKind::Field { object, name } => self.field(object, name),
            ExprKind::OptChain { object, slot, then } => self.opt_chain(object, *slot, then),
            ExprKind::Index { object, index } => self.pair("index", object, index),
            ExprKind::If { cond, then, else_ } => self.if_expr(cond, then, else_.as_mut()),
            ExprKind::IfLet {
                pattern,
                value,
                unwrap,
                then,
                else_,
            } => self.if_let(pattern, value, *unwrap, then, else_.as_mut()),
            ExprKind::Match { scrutinee, arms } => self.match_expr(scrutinee, arms),
            ExprKind::For {
                pattern,
                iter,
                body,
            } => self.for_expr(pattern, iter, body),
            ExprKind::While { cond, body } => self.pair("while", cond, body),
            ExprKind::WhileLet {
                pattern,
                value,
                unwrap,
                body,
            } => self.while_let(pattern, value, *unwrap, body),
            ExprKind::Loop(b) => self.wrap_expr("loop", b),
            ExprKind::Repeat { count, body } => self.pair("repeat", count, body),
            ExprKind::Break(x) => self.jump("break", x.as_mut()),
            ExprKind::Continue => self.out.push_str("(continue)"),
            ExprKind::Return(x) => self.jump("return", x.as_mut()),
            ExprKind::Raise(x) => self.wrap_expr("raise", x),
            ExprKind::Try { body, catch } => self.try_expr(body, catch),
            ExprKind::Closure(f) => self.closure(f),
            ExprKind::Prompt { parts, trusted } => {
                if *trusted {
                    self.out.push_str("(trusted ");
                }
                self.prompt_expr(parts);
                if *trusted {
                    self.out.push(')');
                }
            }
            ExprKind::Par(xs) => self.sequence("par", xs),
            ExprKind::Race(xs) => self.sequence("race", xs),
            ExprKind::WithTimeout {
                duration,
                body,
                else_,
            } => self.timeout(duration, body, else_.as_mut()),
            ExprKind::With { config, body } => self.with_config(config, body),
            ExprKind::Override { call, config } => self.override_config(call, config),
            ExprKind::ToolName(n) => self.tool_name(n),
            ExprKind::ToolSet(x) => self.wrap_expr("tool-set", x),
        }
    }

    fn local(&mut self, slot: u32) {
        let _ = write!(self.out, "(local {slot})");
    }

    fn tool_name(&mut self, name: &str) {
        if let Some(report) = &mut self.behavior {
            report.tools.insert(name.to_owned());
        }
        let _ = write!(self.out, "(tool {})", quote(name));
    }

    fn match_expr(&mut self, scrutinee: &mut Expr, arms: &mut [Arm]) {
        self.out.push_str("(match ");
        self.expr(scrutinee);
        self.arms(arms);
        self.out.push(')');
    }

    fn closure(&mut self, f: &mut Func) {
        self.out.push_str("(closure ");
        self.func(f);
        self.out.push(')');
    }

    fn prompt_expr(&mut self, parts: &mut [PromptPart]) {
        let start = self.out.len();
        self.out.push_str("(prompt");
        if let Some(report) = &mut self.behavior {
            report.prompt_depth += 1;
        }
        self.prompt(parts);
        self.out.push(')');
        if let Some(report) = &mut self.behavior {
            report.prompt_depth -= 1;
            report.prompts.push(self.out[start..].to_owned());
        }
    }

    /// An item named by what it is: package, module path and item name.
    pub(super) fn item_ref(&mut self, id: ItemId) {
        if let Some(report) = &mut self.behavior
            && report.prompt_depth != 0
        {
            report.prompt_refs.insert(id);
        }
        let (pkg, path, items) = &self.names.modules[id.module as usize];
        let name = items
            .get(id.item as usize)
            .and_then(Clone::clone)
            .unwrap_or_else(|| format!("#{}", id.item));
        let _ = write!(
            self.out,
            "(item {} {} {})",
            quote(pkg),
            quote(path),
            quote(&name)
        );
    }

    /// A built-in, which the package then names for its prompt-text lines.
    fn builtin_ref(&mut self, name: &str) {
        self.used.insert(name.to_owned());
        let _ = write!(self.out, "(builtin {})", quote(name));
    }

    /// `(tag x y ..)`.
    fn sequence(&mut self, tag: &str, xs: &mut [Expr]) {
        self.out.push('(');
        self.out.push_str(tag);
        self.exprs(xs);
        self.out.push(')');
    }

    /// `(tag x)`.
    fn wrap_expr(&mut self, tag: &str, x: &mut Expr) {
        self.out.push('(');
        self.out.push_str(tag);
        self.out.push(' ');
        self.expr(x);
        self.out.push(')');
    }

    /// `(tag)` or `(tag x)`, for `break` and `return`.
    fn jump(&mut self, tag: &str, x: Option<&mut Box<Expr>>) {
        self.out.push('(');
        self.out.push_str(tag);
        self.opt(x);
        self.out.push(')');
    }

    fn show(&mut self, value: &mut Expr, spec: Option<&str>) {
        self.out.push_str("(show ");
        self.expr(value);
        if let Some(s) = spec {
            self.out.push(' ');
            self.out.push_str(&quote(s));
        }
        self.out.push(')');
    }

    fn list(&mut self, items: &mut [ListItem]) {
        self.out.push_str("(list");
        for item in items {
            match item {
                ListItem::One(x) => {
                    self.out.push(' ');
                    self.expr(x);
                }
                ListItem::Spread(x) => {
                    self.out.push_str(" (spread ");
                    self.expr(x);
                    self.out.push(')');
                }
            }
        }
        self.out.push(')');
    }

    fn record(&mut self, parts: &mut [RecordPart], ty: u32) {
        self.out.push_str("(record ");
        self.ty(ty);
        self.record_parts(parts);
        self.out.push(')');
    }

    fn map(&mut self, entries: &mut [(String, Expr)]) {
        self.out.push_str("(map");
        for (k, v) in entries {
            self.out.push_str(" (");
            self.out.push_str(&quote(k));
            self.out.push(' ');
            self.expr(v);
            self.out.push(')');
        }
        self.out.push(')');
    }

    fn variant(&mut self, enum_: u32, index: u32, payload: Option<&mut Box<Expr>>) {
        self.out.push_str("(variant ");
        self.en(enum_);
        let _ = write!(self.out, " {index}");
        self.opt(payload);
        self.out.push(')');
    }

    fn block(&mut self, stmts: &mut [Stmt]) {
        self.out.push_str("(block");
        for s in stmts {
            self.out.push(' ');
            self.stmt(s);
        }
        self.out.push(')');
    }

    fn unary(&mut self, op: UnOp, x: &mut Expr) {
        let tag = match op {
            UnOp::Neg => "(neg ",
            UnOp::Not => "(not ",
        };
        self.out.push_str(tag);
        self.expr(x);
        self.out.push(')');
    }

    fn binary(&mut self, op: &str, a: &mut Expr, b: &mut Expr) {
        let _ = write!(self.out, "(bin {} ", quote(op));
        self.expr(a);
        self.out.push(' ');
        self.expr(b);
        self.out.push(')');
    }

    fn is_variant(&mut self, value: &mut Expr, enum_: u32, index: u32) {
        self.out.push_str("(is ");
        self.expr(value);
        self.out.push(' ');
        self.en(enum_);
        let _ = write!(self.out, " {index})");
    }

    fn call(
        &mut self,
        callee: &mut Callee,
        args: &mut [Expr],
        order: &[ArgFrom],
        type_args: &[u32],
    ) {
        self.out.push_str("(call ");
        match callee {
            Callee::Item(id) => self.item_ref(*id),
            Callee::Builtin(n) => self.builtin_ref(n),
            Callee::Value(f) => {
                self.out.push_str("(value ");
                self.expr(f);
                self.out.push(')');
            }
        }
        self.args(args, order, type_args);
        self.out.push(')');
    }

    fn effect(
        &mut self,
        builtin: &str,
        args: &mut [Expr],
        order: &[ArgFrom],
        type_args: &[u32],
        trusted_prompt_result: bool,
    ) {
        self.used.insert(builtin.to_owned());
        if let Some(report) = &mut self.behavior {
            report.effects.insert(builtin.to_owned());
        }
        let _ = write!(self.out, "(effect {}", quote(builtin));
        if trusted_prompt_result {
            self.out.push_str(" trusted-prompt-result");
        }
        self.args(args, order, type_args);
        self.out.push(')');
    }

    fn field(&mut self, object: &mut Expr, name: &str) {
        self.out.push_str("(field ");
        self.expr(object);
        self.out.push(' ');
        self.out.push_str(&quote(name));
        self.out.push(')');
    }

    fn opt_chain(&mut self, object: &mut Expr, slot: u32, then: &mut Expr) {
        self.out.push_str("(opt ");
        self.expr(object);
        let _ = write!(self.out, " {slot} ");
        self.expr(then);
        self.out.push(')');
    }

    fn if_expr(&mut self, cond: &mut Expr, then: &mut Expr, else_: Option<&mut Box<Expr>>) {
        self.out.push_str("(if ");
        self.expr(cond);
        self.out.push(' ');
        self.expr(then);
        self.opt(else_);
        self.out.push(')');
    }

    fn if_let(
        &mut self,
        pattern: &Pattern,
        value: &mut Expr,
        unwrap: bool,
        then: &mut Expr,
        else_: Option<&mut Box<Expr>>,
    ) {
        self.out.push_str("(if-let ");
        self.pattern(pattern);
        self.out.push_str(if unwrap { " unwrap " } else { " " });
        self.expr(value);
        self.out.push(' ');
        self.expr(then);
        self.opt(else_);
        self.out.push(')');
    }

    fn for_expr(&mut self, pattern: &Pattern, iter: &mut Expr, body: &mut Expr) {
        self.out.push_str("(for ");
        self.pattern(pattern);
        self.out.push(' ');
        self.expr(iter);
        self.out.push(' ');
        self.expr(body);
        self.out.push(')');
    }

    fn while_let(&mut self, pattern: &Pattern, value: &mut Expr, unwrap: bool, body: &mut Expr) {
        self.out.push_str("(while-let ");
        self.pattern(pattern);
        self.out.push_str(if unwrap { " unwrap " } else { " " });
        self.expr(value);
        self.out.push(' ');
        self.expr(body);
        self.out.push(')');
    }

    fn try_expr(&mut self, body: &mut Expr, catch: &mut Catch) {
        self.out.push_str("(try ");
        self.expr(body);
        match catch {
            Catch::Arms(arms) => {
                self.out.push_str(" (arms");
                self.arms(arms);
                self.out.push(')');
            }
            Catch::Bind(slot, b) => {
                let _ = write!(self.out, " (bind {slot} ");
                self.expr(b);
                self.out.push(')');
            }
        }
        self.out.push(')');
    }

    fn timeout(&mut self, duration: &mut Expr, body: &mut Expr, else_: Option<&mut Box<Expr>>) {
        self.out.push_str("(timeout ");
        self.expr(duration);
        self.out.push(' ');
        self.expr(body);
        self.opt(else_);
        self.out.push(')');
    }

    fn pair(&mut self, tag: &str, a: &mut Expr, b: &mut Expr) {
        self.out.push('(');
        self.out.push_str(tag);
        self.out.push(' ');
        self.expr(a);
        self.out.push(' ');
        self.expr(b);
        self.out.push(')');
    }

    fn record_parts(&mut self, parts: &mut [RecordPart]) {
        for p in parts {
            match p {
                RecordPart::Field(n, x) => {
                    let start = self.out.len();
                    self.out.push_str(" (field ");
                    self.out.push_str(&quote(n));
                    self.out.push(' ');
                    self.expr(x);
                    self.out.push(')');
                    self.config_field(n, start);
                }
                RecordPart::Spread(x) => {
                    self.out.push_str(" (spread ");
                    self.expr(x);
                    self.out.push(')');
                }
            }
        }
    }

    fn arms(&mut self, arms: &mut [Arm]) {
        for a in arms {
            self.out.push_str(" (arm ");
            self.pattern(&a.pattern);
            match &mut a.guard {
                Some(g) => {
                    self.out.push_str(" (guard ");
                    self.expr(g);
                    self.out.push(')');
                }
                None => self.out.push_str(" -"),
            }
            self.out.push(' ');
            self.expr(&mut a.body);
            self.out.push(')');
        }
    }

    pub(super) fn prompt_inner(&mut self, parts: &mut [PromptPart]) {
        for p in parts {
            match p {
                PromptPart::Section(kind, xs) => {
                    let start = self.out.len();
                    let _ = write!(self.out, " ({}", kind.name());
                    self.exprs(xs);
                    self.out.push(')');
                    if matches!(
                        kind,
                        crate::SectionKind::System | crate::SectionKind::Instruct
                    ) && let Some(report) = &mut self.behavior
                    {
                        report
                            .instructions
                            .push(self.out[start..].trim_start().to_owned());
                    }
                }
                PromptPart::Format(t, _) => {
                    let _ = write!(self.out, " (format {})", quote(t));
                }
                PromptPart::If { cond, then, else_ } => {
                    self.out.push_str(" (if ");
                    self.expr(cond);
                    self.out.push_str(" (then");
                    self.prompt(then);
                    self.out.push_str(") (else");
                    self.prompt(else_);
                    self.out.push_str("))");
                }
                PromptPart::For {
                    pattern,
                    iter,
                    body,
                } => {
                    self.out.push_str(" (for ");
                    self.pattern(pattern);
                    self.out.push(' ');
                    self.expr(iter);
                    self.out.push_str(" (body");
                    self.prompt(body);
                    self.out.push_str("))");
                }
            }
        }
    }

    fn stmt(&mut self, s: &mut Stmt) {
        match s {
            Stmt::Let { pattern, value } => {
                self.out.push_str("(let ");
                self.pattern(pattern);
                self.out.push(' ');
                self.expr(value);
                self.out.push(')');
            }
            Stmt::Var { slot, value } => {
                let _ = write!(self.out, "(var {slot} ");
                self.expr(value);
                self.out.push(')');
            }
            Stmt::Assign {
                slot,
                path,
                op,
                value,
                ..
            } => {
                let op = match op {
                    AssignOp::Set => "=",
                    AssignOp::Add => "+=",
                    AssignOp::Sub => "-=",
                    AssignOp::Mul => "*=",
                    AssignOp::Div => "/=",
                };
                let _ = write!(self.out, "(assign {slot} (path");
                for step in path {
                    match step {
                        PlaceStep::Field(n) => {
                            self.out.push_str(" (field ");
                            self.out.push_str(&quote(n));
                            self.out.push(')');
                        }
                        PlaceStep::Index(x) => {
                            self.out.push_str(" (index ");
                            self.expr(x);
                            self.out.push(')');
                        }
                    }
                }
                let _ = write!(self.out, ") {} ", quote(op));
                self.expr(value);
                self.out.push(')');
            }
            Stmt::Defer(b) => {
                self.out.push_str("(defer ");
                self.expr(b);
                self.out.push(')');
            }
            Stmt::Expr(x) => {
                self.out.push_str("(expr ");
                self.expr(x);
                self.out.push(')');
            }
        }
    }

    pub(super) fn pattern_inner(&mut self, p: &Pattern) {
        match p {
            Pattern::Wild => self.out.push('_'),
            Pattern::Bind { slot, sub } => {
                let _ = write!(self.out, "(bind {slot}");
                if let Some(q) = sub {
                    self.out.push(' ');
                    self.pattern(q);
                }
                self.out.push(')');
            }
            Pattern::Lit(l) => {
                self.out.push_str("(lit ");
                self.lit(l);
                self.out.push(')');
            }
            Pattern::Variant {
                enum_,
                index,
                fields,
            } => self.variant_pattern(*enum_, *index, fields.as_ref()),
            Pattern::Tuple(ps) => self.patterns("tuple", ps),
            Pattern::List {
                before,
                rest,
                after,
            } => {
                let rest = rest.map(|slot| match slot {
                    Some(s) => format!(" (rest {s})"),
                    None => " (rest)".to_owned(),
                });
                self.list_pattern(before, rest.as_deref(), after);
            }
            Pattern::Record(rp) => self.record_pat(rp),
            Pattern::Or(ps) => self.patterns("or", ps),
        }
    }

    /// `(tag p q ..)`.
    fn patterns(&mut self, tag: &str, ps: &[Pattern]) {
        self.out.push('(');
        self.out.push_str(tag);
        for q in ps {
            self.out.push(' ');
            self.pattern(q);
        }
        self.out.push(')');
    }

    fn variant_pattern(&mut self, enum_: u32, index: u32, fields: Option<&RecordPat>) {
        self.out.push_str("(variant ");
        self.en(enum_);
        let _ = write!(self.out, " {index}");
        if let Some(rp) = fields {
            self.out.push(' ');
            self.record_pat(rp);
        }
        self.out.push(')');
    }

    /// A list pattern: the patterns before the rest, the rest's text (when it has one), the
    /// patterns after it.
    fn list_pattern(&mut self, before: &[Pattern], rest: Option<&str>, after: &[Pattern]) {
        self.out.push_str("(list");
        for q in before {
            self.out.push(' ');
            self.pattern(q);
        }
        self.out.extend(rest);
        for q in after {
            self.out.push(' ');
            self.pattern(q);
        }
        self.out.push(')');
    }

    fn record_pat(&mut self, rp: &RecordPat) {
        self.out.push_str("(record");
        for (n, q) in &rp.fields {
            self.out.push_str(" (");
            self.out.push_str(&quote(n));
            self.out.push(' ');
            self.pattern(q);
            self.out.push(')');
        }
        if rp.rest {
            self.out.push_str(" ..");
        }
        self.out.push(')');
    }
}

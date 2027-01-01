//! Preparing the kinds of expression whose children are prepared in a fixed order.

use std::sync::Arc;

use ratio_ir as ir;

use crate::builtins;
use crate::value::{Layout, Value};

use super::build::layout_from;
use super::nodes::{NodeId, PCallee, PCatch, PKind, PPart};
use super::preparer::Preparer;

/// A reference to the built-in `name`, or what a later stage implements.
pub(super) fn builtin_ref(name: &str) -> PKind {
    match builtins::lookup(name) {
        Some(b) => PKind::Builtin(b),
        None => PKind::Unsupported("a built-in function value a later stage implements"),
    }
}

impl Preparer<'_> {
    /// `a` then `b` prepared in that order, joined by `make`.
    pub(super) fn pair_with(
        &mut self,
        a: &ir::Expr,
        b: &ir::Expr,
        make: impl FnOnce(NodeId, NodeId) -> PKind,
    ) -> PKind {
        let a = self.expr(a);
        make(a, self.expr(b))
    }

    /// A reference to an item, or what was not lowered.
    pub(super) fn item_ref(&self, id: ir::ItemId) -> PKind {
        match self.item(id) {
            Some(i) => PKind::Item(i),
            None => PKind::Unsupported("a reference to an item that was not lowered"),
        }
    }

    /// A formatted interpolation part.
    pub(super) fn show(&mut self, value: &ir::Expr, spec: Option<&str>) -> PKind {
        let v = self.expr(value);
        PKind::Show(v, spec.map(Arc::from))
    }

    /// A list literal: each element, or a spread.
    pub(super) fn list(&mut self, items: &[ir::ListItem]) -> PKind {
        PKind::List(
            items
                .iter()
                .map(|i| match i {
                    ir::ListItem::One(x) => (false, self.expr(x)),
                    ir::ListItem::Spread(x) => (true, self.expr(x)),
                })
                .collect(),
        )
    }

    /// A record literal over a layout of the type's fields and any written field it lacks.
    pub(super) fn record(&mut self, parts: &[ir::RecordPart], ty: u32) -> PKind {
        // The record type's fields, and any written field it lacks (a configuration
        // record's type is synthesised from what is written).
        let mut names: Vec<Arc<str>> = layout_from(&self.program.types, ty).names.to_vec();
        for part in parts {
            if let ir::RecordPart::Field(n, _) = part
                && !names.iter().any(|x| &**x == n.as_str())
            {
                names.push(Arc::from(n.as_str()));
            }
        }
        names.sort();
        let layout = Arc::new(Layout {
            names: names.into_boxed_slice(),
        });
        let parts = parts
            .iter()
            .filter_map(|part| match part {
                ir::RecordPart::Field(n, x) => {
                    let v = self.expr(x);
                    let slot = layout.index(n)?;
                    Some(PPart::Field(u32::try_from(slot).ok()?, v))
                }
                ir::RecordPart::Spread(x) => Some(PPart::Spread(self.expr(x))),
            })
            .collect();
        PKind::Record { layout, parts }
    }

    /// A map literal.
    pub(super) fn map(&mut self, entries: &[(String, ir::Expr)]) -> PKind {
        PKind::Map(
            entries
                .iter()
                .map(|(k, x)| (Value::text(k), self.expr(x)))
                .collect(),
        )
    }

    /// An enum variant, with its payload if it has one.
    pub(super) fn variant(&mut self, enum_: u32, index: u32, payload: Option<&ir::Expr>) -> PKind {
        PKind::Variant {
            enum_,
            index,
            payload: payload.map(|x| self.expr(x)),
        }
    }

    /// A call: of a built-in the interpreter runs as an effect of its own, or of an item, a
    /// built-in or a value.
    pub(super) fn call(
        &mut self,
        callee: &ir::Callee,
        args: &[ir::Expr],
        order: &[ir::ArgFrom],
        type_args: &[u32],
    ) -> PKind {
        if let ir::Callee::Builtin(name) = callee
            && crate::control::scheduled(name)
        {
            // `par_fold` and `memo` are pure but need the frame, the branch and an
            // occurrence: the interpreter runs them as its own effects.
            return self.effect(name, args, order, type_args, false);
        }
        let callee = match callee {
            ir::Callee::Item(id) => match self.item(*id) {
                Some(i) => PCallee::Item(i),
                None => PCallee::Missing(Arc::from("an item that was not lowered")),
            },
            ir::Callee::Builtin(name) => match builtins::lookup(name) {
                Some(b) => PCallee::Builtin(b),
                None => PCallee::Missing(Arc::from(name.as_str())),
            },
            ir::Callee::Value(f) => PCallee::Value(self.expr(f)),
        };
        PKind::Call {
            callee,
            args: self.exprs(args),
            order: order.to_vec().into_boxed_slice(),
            type_args: type_args.to_vec().into_boxed_slice(),
            config: None,
        }
    }

    /// An effect of the built-in `name`.
    pub(super) fn effect(
        &mut self,
        name: &str,
        args: &[ir::Expr],
        order: &[ir::ArgFrom],
        type_args: &[u32],
        trusted_prompt_result: bool,
    ) -> PKind {
        PKind::Effect {
            name: Arc::from(name),
            args: self.exprs(args),
            order: order.to_vec().into_boxed_slice(),
            type_args: type_args.to_vec().into_boxed_slice(),
            trusted_prompt_result,
        }
    }

    /// `if cond { then } else { else_ }`.
    pub(super) fn if_kind(
        &mut self,
        cond: &ir::Expr,
        then: &ir::Expr,
        else_: Option<&ir::Expr>,
    ) -> PKind {
        let c = self.expr(cond);
        let t = self.expr(then);
        PKind::If(c, t, else_.map(|x| self.expr(x)))
    }

    /// `if let pattern = value { then } else { else_ }`.
    pub(super) fn if_let(
        &mut self,
        pattern: &ir::Pattern,
        value: &ir::Expr,
        unwrap: bool,
        then: &ir::Expr,
        else_: Option<&ir::Expr>,
    ) -> PKind {
        let pat = self.pat(pattern);
        let value = self.expr(value);
        let then = self.expr(then);
        PKind::IfLet {
            pat,
            value,
            unwrap,
            then,
            else_: else_.map(|x| self.expr(x)),
        }
    }

    /// `for pattern in iter { body }`.
    pub(super) fn for_loop(
        &mut self,
        pattern: &ir::Pattern,
        iter: &ir::Expr,
        body: &ir::Expr,
    ) -> PKind {
        let pat = self.pat(pattern);
        let iter = self.expr(iter);
        PKind::For(pat, iter, self.expr(body))
    }

    /// `while let pattern = value { body }`.
    pub(super) fn while_let(
        &mut self,
        pattern: &ir::Pattern,
        value: &ir::Expr,
        unwrap: bool,
        body: &ir::Expr,
    ) -> PKind {
        let pat = self.pat(pattern);
        let value = self.expr(value);
        PKind::WhileLet {
            pat,
            value,
            unwrap,
            body: self.expr(body),
        }
    }

    /// `try { body } catch ...`, by arms or by a binding.
    pub(super) fn try_kind(&mut self, body: &ir::Expr, catch: &ir::Catch) -> PKind {
        let b = self.expr(body);
        let c = match catch {
            ir::Catch::Arms(arms) => PCatch::Arms(self.arms(arms)),
            ir::Catch::Bind(slot, x) => PCatch::Bind(*slot, self.expr(x)),
        };
        PKind::Try(b, c)
    }

    /// `with_timeout duration { body } else { else_ }`.
    pub(super) fn with_timeout(
        &mut self,
        duration: &ir::Expr,
        body: &ir::Expr,
        else_: Option<&ir::Expr>,
    ) -> PKind {
        let d = self.expr(duration);
        let b = self.expr(body);
        PKind::Timeout(d, b, else_.map(|e| self.expr(e)))
    }

    /// A harness call with a configuration override, or what is not one.
    pub(super) fn override_call(&mut self, call: &ir::Expr, config: &ir::Expr) -> PKind {
        let c = self.expr(call);
        let cfg = self.config_expr(config);
        match &mut self.out.nodes[c as usize].kind {
            PKind::Call { config, .. } => {
                *config = Some(cfg);
                PKind::Override(c)
            }
            _ => PKind::Unsupported("overrides on something other than a harness call"),
        }
    }

    /// A `ToolSet` record is built from its written fields only: one with a spread is
    /// refused (`C0047`) rather than opened with the spread's tools dropped.
    pub(super) fn tool_set(&mut self, x: &ir::Expr) -> PKind {
        match &x.kind {
            ir::ExprKind::Record { parts, .. }
                if parts.iter().any(|p| matches!(p, ir::RecordPart::Spread(_))) =>
            {
                PKind::Invalid("a spread in a `ToolSet` record (the checker refuses it)")
            }
            _ => PKind::ToolSet(self.expr(x)),
        }
    }
}

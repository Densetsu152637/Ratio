//! The rules of an entry's section policy (chapter 04, "Section policies"; `C0070`), and which
//! frame budgets end a `model.loop` with no step cap (`C0069`).

use std::collections::BTreeSet;

use ratio_syntax::Span;
use ratio_syntax::ast::{Expr, ExprKind, FieldInit, ItemKind, Lit, RecordLit, UnaryOp};
use ratio_syntax::policy::FIELD;

use super::Body;
use crate::check::Checker;
use crate::diag::Code;
use crate::tables::{Key, Origin, Res};

/// The budget kinds a step of `model.loop` spends. `steps` counts the interpreter's own steps,
/// which every session caps, so it does not count as the bound a loop's author chose.
const LOOP_CAPS: [&str; 5] = ["tokens", "cost", "wall", "model_calls", "tool_calls"];

/// The sections every policy keeps: without them the model would work without its instructions
/// or without the user's message.
const REQUIRED: [&str; 2] = ["manifest", "turn"];

fn bare(mut e: &Expr) -> &Expr {
    while let ExprKind::Paren(inner) = &e.kind {
        e = inner;
    }
    e
}

fn is_none(e: &Expr) -> bool {
    matches!(bare(e).kind, ExprKind::Lit(Lit::None))
}

/// The field `name` of a record literal: its name's span, and its value unless it is a
/// shorthand.
fn written<'a>(record: &'a RecordLit, name: &str) -> Option<(Span, Option<&'a Expr>)> {
    record.fields.iter().find_map(|f| match f {
        FieldInit::Field { name: n, value } if n.name == name => Some((n.span, Some(value))),
        FieldInit::Shorthand(n) if n.name == name => Some((n.span, None)),
        _ => None,
    })
}

/// Whether a configuration writes a `budget` that ends a `model.loop` with no step cap. A budget
/// that is not a literal is taken at its word here; the interpreter checks the caps it holds.
pub(crate) fn caps_a_loop(config: &RecordLit) -> bool {
    match written(config, "budget") {
        None => false,
        Some((_, None)) => true,
        Some((_, Some(value))) => match &bare(value).kind {
            ExprKind::Lit(Lit::None) => false,
            ExprKind::Record(r) => r.fields.iter().any(|f| match f {
                FieldInit::Field { name, value } => {
                    LOOP_CAPS.contains(&name.name.as_str()) && !is_none(value)
                }
                FieldInit::Shorthand(name) => LOOP_CAPS.contains(&name.name.as_str()),
                FieldInit::Spread(_) => true,
            }),
            _ => true,
        },
    }
}

impl Checker<'_> {
    fn policy_error(&mut self, b: &Body, span: Span, message: String) {
        self.report(b.origin(), Code::ContextPolicy, span, message);
    }

    /// `sections` in a call's override or a `with` block.
    pub(super) fn misplaced_policy(&mut self, b: &Body, config: &RecordLit) {
        if let Some((span, _)) = written(config, FIELD) {
            self.policy_error(
                b,
                span,
                "a section policy belongs to an entry's own declaration, not to a call's \
                 override or a `with` block"
                    .to_owned(),
            );
        }
    }

    /// The rules of a harness's declared policy; `entry`: the harness is a `@turn` or `@task`.
    pub(super) fn section_policy_rules(&mut self, b: &Body, config: &RecordLit, entry: bool) {
        let Some((span, value)) = written(config, FIELD) else {
            return;
        };
        let main = written(config, "context")
            .and_then(|(_, v)| v)
            .is_some_and(|v| self.is_context_main(b, v.span));
        if !(entry && main) {
            self.policy_error(
                b,
                span,
                "a section policy is only for a `@turn` or `@task` entry that sets \
                 `context: main`: it assembles that entry's message"
                    .to_owned(),
            );
            return;
        }
        let Some(ExprKind::Record(policy)) = value.map(|v| &v.kind) else {
            self.policy_error(
                b,
                span,
                "write the section policy out as `context { … }`: its sections are checked here"
                    .to_owned(),
            );
            return;
        };
        let Some(parts) = written(policy, "parts")
            .and_then(|(_, v)| v)
            .and_then(|v| self.section_list(b, v))
        else {
            self.policy_error(
                b,
                span,
                "the sections of a policy are a list written out here".to_owned(),
            );
            return;
        };
        self.policy_sections(b, span, &parts, policy);
        if let Some(order) = written(policy, "order").and_then(|(_, v)| v) {
            self.policy_order(b, &parts, order);
        }
    }

    /// Which sections the policy names, and that a cap or keys belong to one of them.
    fn policy_sections(&mut self, b: &Body, span: Span, parts: &[String], policy: &RecordLit) {
        for required in REQUIRED {
            if !parts.iter().any(|p| p == required) {
                self.policy_error(b, span, format!("a section policy keeps `{required}`"));
            }
        }
        let mut seen = BTreeSet::new();
        for part in parts {
            if !seen.insert(part.as_str()) {
                self.policy_error(b, span, format!("the policy names `{part}` twice"));
            }
        }
        for name in ["memories", "commitments"] {
            let value = written(policy, name);
            if let Some((at, _)) = value
                && !seen.contains(name)
            {
                self.policy_error(b, at, format!("the policy does not name `{name}`"));
            }
            if value.is_none() && name == "commitments" && seen.contains(name) {
                self.policy_error(
                    b,
                    span,
                    "`commitments` names the keys it shows: `commitments(task.keys)`".to_owned(),
                );
            }
        }
        if let Some((_, Some(cap))) = written(policy, "memories")
            && let ExprKind::Unary {
                op: UnaryOp::Neg, ..
            } = &bare(cap).kind
        {
            self.policy_error(b, cap.span, "the memory cap is below 0".to_owned());
        }
    }

    /// An `order` is each of the policy's sections once: checked for a list written here and for
    /// every order a tunable constant admits. Any other expression is checked when the frame
    /// opens.
    fn policy_order(&mut self, b: &Body, parts: &[String], order: &Expr) {
        let mut want: Vec<&str> = parts.iter().map(String::as_str).collect();
        want.sort_unstable();
        let orders = self.section_orders(b, order);
        let wrong = orders.iter().any(|o| {
            let mut got: Vec<&str> = o.iter().map(String::as_str).collect();
            got.sort_unstable();
            got != want
        });
        if wrong {
            self.policy_error(
                b,
                order.span,
                "an order names each section of the policy once, and no other".to_owned(),
            );
        }
    }

    /// The sections a list literal names, as the checker resolved them; `None` for anything else.
    fn section_list(&self, b: &Body, e: &Expr) -> Option<Vec<String>> {
        let ExprKind::List(items) = &bare(e).kind else {
            return None;
        };
        let table = self.table_of(b.module);
        items
            .iter()
            .map(|item| {
                if item.spread {
                    return None;
                }
                match table.res.get(&Key::from(bare(&item.expr).span)) {
                    Some(&Res::Variant(e, i)) => {
                        Some(self.types.enum_def(e).variants.get(i)?.name.clone())
                    }
                    _ => None,
                }
            })
            .collect()
    }

    /// The orders an `order` expression can give, as far as the text shows: the list written
    /// there, or a constant of this package's default and declared alternatives.
    fn section_orders(&self, b: &Body, e: &Expr) -> Vec<Vec<String>> {
        if let Some(list) = self.section_list(b, e) {
            return vec![list];
        }
        let Some(Res::Item(r)) = self.table_of(b.module).res.get(&Key::from(bare(e).span)) else {
            return Vec::new();
        };
        let (Origin::Module(module), ItemKind::Const(decl)) = (r.origin, &self.item(*r).kind)
        else {
            return Vec::new();
        };
        let mut lists = vec![&decl.value];
        if let Some(tune) = &decl.tune
            && let ExprKind::List(choices) = &tune.range.kind
        {
            lists.extend(choices.iter().map(|c| &c.expr));
        }
        // The names of a constant's variants are resolved in its own module's table.
        let home = Body::new(module, super::Ret::Forbidden);
        lists
            .into_iter()
            .filter_map(|list| self.section_list(&home, list))
            .collect()
    }
}

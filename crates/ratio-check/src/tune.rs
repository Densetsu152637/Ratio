//! Checked, closure-bound tune declarations.

use std::collections::BTreeSet;

use ratio_names::{ModuleId, plain_text};
use ratio_syntax::ast::{BinaryOp, ConstDecl, Expr, ExprKind, ItemKind, Lit, TypeKind, UnaryOp};

use crate::check::Checker;
use crate::{Code, Origin};

/// A tunable constant's admissible inputs and model proposal opt-in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tune {
    pub evolvable: bool,
    pub range: Range,
}

/// The supported authored range forms.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Range {
    Int { first: i64, last: i64 },
    Text(BTreeSet<String>),
}

impl Tune {
    /// Read the literal contract. The checker also checks the default in the normal type system.
    pub fn from_decl(decl: &ConstDecl) -> Option<Self> {
        let marker = decl.tune.as_ref()?;
        let TypeKind::Named { path, args } = &decl.ty.as_ref()?.kind else {
            return None;
        };
        let [ty] = path.as_slice() else { return None };
        if !args.is_empty() {
            return None;
        }
        let range = match ty.name.as_str() {
            "Int" => integer_range(&marker.range, &decl.value)?,
            "Str" => text_range(&marker.range, &decl.value)?,
            _ => return None,
        };
        Some(Self {
            evolvable: marker.evolvable,
            range,
        })
    }

    /// Canonical contract for inclusion in the closure hash.
    pub fn canonical(&self) -> String {
        let range = match &self.range {
            Range::Int { first, last } => format!("Int {first}..={last}"),
            Range::Text(choices) => format!("Str {choices:?}"),
        };
        format!("{} {range}", self.evolvable)
    }
}

fn integer(expr: &Expr) -> Option<i64> {
    match &expr.kind {
        ExprKind::Lit(Lit::Int(n)) => Some(*n),
        ExprKind::Unary { op: UnaryOp::Neg, operand } => {
            let ExprKind::Lit(Lit::Int(n)) = &operand.kind else { return None };
            n.checked_neg()
        }
        _ => None,
    }
}

fn integer_range(expr: &Expr, default: &Expr) -> Option<Range> {
    let ExprKind::Binary { op, lhs, rhs } = &expr.kind else { return None };
    let first = integer(lhs)?;
    let end = integer(rhs)?;
    let last = match op {
        BinaryOp::Range => end.checked_sub(1)?,
        BinaryOp::RangeInclusive => end,
        _ => return None,
    };
    (first..=last)
        .contains(&integer(default)?)
        .then_some(Range::Int { first, last })
}

fn text(expr: &Expr) -> Option<String> {
    match &expr.kind {
        ExprKind::Lit(Lit::Str(value)) => plain_text(value),
        _ => None,
    }
}

fn text_range(expr: &Expr, default: &Expr) -> Option<Range> {
    let ExprKind::List(items) = &expr.kind else { return None };
    let choices = items
        .iter()
        .map(|entry| if entry.spread { None } else { text(&entry.expr) })
        .collect::<Option<BTreeSet<_>>>()?;
    choices.contains(&text(default)?).then_some(Range::Text(choices))
}

fn reserved_name(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "permissions" | "rules" | "mode" | "modes" | "paths" | "location" | "tools" |
        "imports" | "effects"
    )
}

impl Checker<'_> {
    pub(crate) fn check_tunes(&mut self, modules: &[ModuleId], has_canary: bool) {
        let mut names = BTreeSet::new();
        for &module in modules {
            for item in &self.module(module).ast.items {
                let ItemKind::Const(decl) = &item.kind else { continue };
                let Some(marker) = &decl.tune else { continue };
                let origin = Origin::Module(module);
                if reserved_name(&decl.name.name) {
                    self.report(origin, Code::Tune, item.span, "a tune cannot name a policy field".to_owned());
                }
                if !names.insert(decl.name.name.clone()) {
                    self.report(origin, Code::Tune, item.span, "duplicate package tune name".to_owned());
                }
                if Tune::from_decl(decl).is_none() {
                    self.report(origin, Code::Tune, item.span, "a tune needs a literal Int interval or Str choice list containing its default".to_owned());
                }
                if marker.evolvable && !has_canary {
                    self.report(origin, Code::Canary, item.span, "an evolvable tune requires a package canary".to_owned());
                }
                if marker.evolvable && item.attrs.iter().any(|attr| attr.name.name == "invariant") {
                    self.report(origin, Code::Tune, item.span, "an invariant cannot be evolvable".to_owned());
                }
            }
        }
    }
}

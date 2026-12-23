//! Review a validated S2 overlay against the defaults of its exact checked closure.

use ratio_check::{snake_case, tune::Literal};
use ratio_eval::overlay::{Overlay, TuneValue};
use ratio_ir::canon::{behavior_snapshot, quote};
use ratio_ir::{Expr, ExprKind, ItemKind, ListItem, Lit, Program, UnOp};

use super::{BehavioralDiff, GroupKind, UntrustedText, Version, empty};

/// One effective change to a checked tunable's value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TuningChange {
    pub name: UntrustedText,
    pub before: UntrustedText,
    pub after: UntrustedText,
}

/// Compare a checked version with an overlay loaded against the same package and closure.
/// All effective changes appear in `tuning`. Direct uses in prompt expressions also
/// appear as prompt changes. S2 prevents tunables from changing protected regions or
/// frame configuration and restricts evolvable strings to untrusted uses.
#[must_use]
pub fn overlay_diff(base: Version<'_>, overlay: &Overlay) -> Option<BehavioralDiff> {
    let package = base.program.packages.get(base.package)?;
    if !base.summary.clean
        || package.name != overlay.package()
        || package.closure_hash != overlay.pin().closure_hash
    {
        return None;
    }
    let snapshot = behavior_snapshot(base.program, base.package)?;
    let mut prompts = empty(GroupKind::Prompts);
    let mut tuning = Vec::new();
    for (name, proposed) in overlay.values() {
        let (module, item, default) = tune_default(&base, name)?;
        if &default == proposed {
            continue;
        }
        let before = display_value(&default);
        let after = display_value(proposed);
        if snapshot
            .prompt_refs
            .contains(&ratio_ir::ItemId { module, item })
        {
            prompts
                .removed
                .push(UntrustedText::new(format!("{name} = {before}")));
            prompts
                .added
                .push(UntrustedText::new(format!("{name} = {after}")));
        }
        tuning.push(TuningChange {
            name: UntrustedText::new(name.clone()),
            before: UntrustedText::new(before),
            after: UntrustedText::new(after),
        });
    }
    Some(BehavioralDiff {
        groups: [
            empty(GroupKind::InstructionText),
            empty(GroupKind::Effects),
            empty(GroupKind::Tools),
            prompts,
            empty(GroupKind::Budgets),
            empty(GroupKind::ProtectedRegions),
        ],
        tuning,
        // An overlay changes only declared tunables, and `tuning` lists each.
        uncovered: Vec::new(),
        lite_removed: Vec::new(),
    })
}

fn tune_default(base: &Version<'_>, name: &str) -> Option<(u32, u32, TuneValue)> {
    let Program {
        packages, modules, ..
    } = base.program;
    for &module in &packages.get(base.package)?.modules {
        for (index, item) in modules.get(module as usize)?.items.iter().enumerate() {
            let Some(item) = item else { continue };
            if item.name == name
                && let ItemKind::Const {
                    value,
                    tune: Some(tune),
                    ..
                } = &item.kind
                && tune.evolvable
            {
                return Some((
                    module,
                    u32::try_from(index).ok()?,
                    literal(base.program, value)?,
                ));
            }
        }
    }
    None
}

fn literal(program: &Program, expr: &Expr) -> Option<TuneValue> {
    if let ExprKind::List(items) = &expr.kind {
        return items
            .iter()
            .map(|item| {
                let ListItem::One(value) = item else {
                    return None;
                };
                scalar(program, value)
            })
            .collect::<Option<Vec<_>>>()
            .map(TuneValue::List);
    }
    match scalar(program, expr)? {
        Literal::Int(value) => Some(TuneValue::Int(value)),
        Literal::Text(value) => Some(TuneValue::Text(value)),
    }
}

fn scalar(program: &Program, expr: &Expr) -> Option<Literal> {
    match &expr.kind {
        ExprKind::Lit(Lit::Int(value)) => Some(Literal::Int(*value)),
        ExprKind::Lit(Lit::Str(value)) => Some(Literal::Text(value.clone())),
        ExprKind::Unary(UnOp::Neg, operand) => match operand.kind {
            ExprKind::Lit(Lit::Int(value)) => value.checked_neg().map(Literal::Int),
            _ => None,
        },
        ExprKind::Variant {
            enum_,
            index,
            payload: None,
        } => {
            let variant = program
                .enums
                .get(*enum_ as usize)?
                .variants
                .get(*index as usize)?;
            Some(Literal::Text(snake_case(&variant.name)))
        }
        _ => None,
    }
}

fn display_value(value: &TuneValue) -> String {
    match value {
        TuneValue::Int(value) => value.to_string(),
        TuneValue::Text(value) => quote(value),
        TuneValue::List(items) => {
            let items = items
                .iter()
                .map(|item| match item {
                    Literal::Int(value) => value.to_string(),
                    Literal::Text(value) => quote(value),
                })
                .collect::<Vec<_>>();
            format!("[{}]", items.join(", "))
        }
    }
}

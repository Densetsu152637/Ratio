//! FM-8 acceptance gates implemented by built-in callbacks.

use ratio_check::{ArgSource, Key};
use ratio_syntax::Span;
use ratio_syntax::ast::{BinaryOp, Expr, ExprKind, Lit, UnaryOp};

use super::Input;

/// Returns the written argument span when a resolved gate callback returns stated data.
pub(super) fn gate(input: &Input<'_>, expr: &Expr) -> Option<Span> {
    let table = input.table?;
    if table.stated_callbacks.is_empty() {
        return None;
    }
    let call = table.calls.get(&Key::from(expr.span))?;
    let builtin = input.checked.builtin_name(call.callee?)?;
    let (args, receiver) = match &expr.kind {
        ExprKind::Call { callee, args, .. } => {
            let receiver = match &callee.kind {
                ExprKind::Member { object, .. } => Some(object.as_ref()),
                _ => None,
            };
            (args.as_slice(), receiver)
        }
        ExprKind::Binary {
            op: BinaryOp::Pipe,
            lhs,
            rhs,
        } => {
            let args = match &rhs.kind {
                ExprKind::Call { args, .. } => args.as_slice(),
                _ => &[],
            };
            (args, Some(lhs.as_ref()))
        }
        _ => return None,
    };
    // The checked slots are in declaration order even when arguments are named or piped.
    let argument = |slot: usize| match call.args.get(slot)? {
        ArgSource::Arg(index) => args.get(*index).map(|arg| &arg.value),
        ArgSource::Receiver => receiver,
        ArgSource::Default => None,
    };
    let slot = match builtin.as_str() {
        "model.cascade" | "think.until" => 2,        // accept, stop
        "model.verify_example" | "think.check" => 1, // checks
        "think.refine" => 3,                         // stop
        "think.best_of" => {
            let count = argument(0)?;
            let early_stop = argument(4)?;
            let good_enough = argument(5)?;
            // A single sample exhausts the count before the runtime can compare its score.
            // A smaller count is rejected before sampling.
            if integer_literal(count).is_some_and(|n| n <= 1)
                || matches!(unparenthesized(early_stop), ExprKind::Lit(Lit::Bool(false)))
                || matches!(unparenthesized(good_enough), ExprKind::Lit(Lit::None))
            {
                return None;
            }
            2 // score
        }
        _ => return None,
    };
    let span = argument(slot)?.span;
    table
        .stated_callbacks
        .get(&Key::from(span))?
        .value
        .then_some(span)
}

fn integer_literal(expr: &Expr) -> Option<i64> {
    match unparenthesized(expr) {
        ExprKind::Lit(Lit::Int(n) | Lit::Quantity(n)) => Some(*n),
        ExprKind::Unary {
            op: UnaryOp::Neg,
            operand,
        } => match unparenthesized(operand) {
            ExprKind::Lit(Lit::Int(n) | Lit::Quantity(n)) => n.checked_neg(),
            _ => None,
        },
        _ => None,
    }
}

fn unparenthesized(mut expr: &Expr) -> &ExprKind {
    while let ExprKind::Paren(inner) = &expr.kind {
        expr = inner;
    }
    &expr.kind
}

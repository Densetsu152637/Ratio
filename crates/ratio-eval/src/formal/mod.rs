//! Formal objects (chapter 06, `formal.eval`; chapter 05, `think.formalise`): the evaluators that
//! make a `Computed`.
//!
//! A `Computed` is minted only here. The seam is three steps per kind (chapter 06, "Formal
//! objects"): check an object against the operands and the literal policy, charge for the work
//! before doing it, and evaluate. This module holds the `expr` kind: exact rationals over
//! `i128` ([`rational`]), operand preparation ([`operands`]) and the evaluator ([`expr`]). The
//! built-in `formal.eval` is the program's own object through the same evaluator, without a
//! literal policy.

pub(crate) mod expr;
pub(crate) mod operands;
pub(crate) mod rational;
#[cfg(test)]
mod tests;

use crate::error::{Kind, RtError, raise};
use crate::labels::Labels;
use crate::machine::Cx;
use crate::value::{Repr, Value};

use expr::{Out, Policy, Want};
use rational::Rat;

/// The codes of a formal error (`FormalCode`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(
    dead_code,
    reason = "the later kinds and the repair loop raise some codes"
)]
pub(crate) enum Code {
    Syntax,
    UnknownName,
    UnknownFunction,
    OperandType,
    ResultType,
    StatedLiteral,
    NoOperand,
    TooLarge,
    Evaluation,
    /// `trivial` (the `regex` kind), `rejected` (a `validate` message) and `solver` are raised by
    /// the kinds and the repair loop that come with their own changes.
    #[cfg_attr(
        not(test),
        allow(dead_code, reason = "the later kinds and the repair loop raise these")
    )]
    Trivial,
    #[cfg_attr(
        not(test),
        allow(dead_code, reason = "the later kinds and the repair loop raise these")
    )]
    Rejected,
    #[cfg_attr(
        not(test),
        allow(dead_code, reason = "the later kinds and the repair loop raise these")
    )]
    Solver,
}

impl Code {
    /// The name of the `FormalCode` variant.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Code::Syntax => "syntax",
            Code::UnknownName => "unknown_name",
            Code::UnknownFunction => "unknown_function",
            Code::OperandType => "operand_type",
            Code::ResultType => "result_type",
            Code::StatedLiteral => "stated_literal",
            Code::NoOperand => "no_operand",
            Code::Trivial => "trivial",
            Code::TooLarge => "too_large",
            Code::Evaluation => "evaluation",
            Code::Rejected => "rejected",
            Code::Solver => "solver",
        }
    }
}

/// A structured error of a formal object (`FormalError`): a code, a message, and the character
/// offsets of the object it is about.
#[derive(Clone, Debug)]
pub(crate) struct FormalError {
    pub code: Code,
    pub message: String,
    pub start: Option<usize>,
    pub end: Option<usize>,
    /// The name as the object wrote it (an unknown name or function).
    #[allow(dead_code, reason = "the repair loop reads it")]
    pub name: Option<String>,
}

impl FormalError {
    fn show(&self) -> String {
        let at = match (self.start, self.end) {
            (Some(s), Some(e)) => format!(" at {s}..{e}"),
            _ => String::new(),
        };
        format!("{}{at}: {}", self.code.name(), self.message)
    }
}

/// What `formal.eval`'s arguments cost before it does any work (chapter 06, "Budgets and step
/// charges"): operand preparation, `1 + n + E + ⌈Q / 16⌉`, and the parse, `1 + ⌈L / 16⌉` over the
/// object's `L` bytes. An operand record that already breaks a bound costs nothing: it is refused
/// before any work.
fn arguments_charge(object: &Value, operands: &Value) -> u64 {
    let Some((n, e, q)) = operands::measure(operands) else {
        return 0;
    };
    let len = object.as_text().map_or(0, str::len);
    operands::charge(n, e, q).saturating_add(expr::charge_parse(len))
}

/// The steps refused, as `Budget { which: steps }`.
fn budget(cx: &Cx<'_>) -> RtError {
    raise(
        cx.p,
        Kind::Budget("steps"),
        "the step limit was reached",
        Labels::NONE,
        cx.loc,
    )
}

fn invalid(cx: &Cx<'_>, message: &str, labels: Labels) -> RtError {
    raise(cx.p, Kind::Invalid, message, labels, cx.loc)
}

/// The errors of an object as one `Invalid` message.
fn invalid_errors(cx: &Cx<'_>, errors: &[FormalError], labels: Labels) -> RtError {
    let listed: Vec<String> = errors.iter().map(FormalError::show).collect();
    invalid(
        cx,
        &format!("`formal.eval` refused the object: {}", listed.join("; ")),
        labels,
    )
}

/// `formal.eval(kind, object, operands, via)`: the program's own object over the operands.
pub(crate) fn eval(
    cx: &mut Cx<'_>,
    kind: &Value,
    object: &Value,
    operands: &Value,
    via: Option<&Value>,
) -> Result<Value, RtError> {
    // Every operand's labels reach the result, used or not (the evaluator saw them all).
    let labels = kind.quick() | object.quick() | operands.quick();
    let kind_name = variant_name(cx, kind);
    if via.is_some_and(|v| !v.is_none()) {
        return Err(raise(
            cx.p,
            Kind::Unsupported,
            "`formal.eval` cannot call a solver yet: `via` arrives with the MCP seam",
            labels,
            cx.loc,
        ));
    }
    match kind_name.as_deref() {
        Some("expr") => {}
        Some("constraint") => {
            return Err(raise(
                cx.p,
                Kind::Unsupported,
                "a `constraint` object needs a solver (`via`)",
                labels,
                cx.loc,
            ));
        }
        Some("regex") => {
            return Err(raise(
                cx.p,
                Kind::Unsupported,
                "the `regex` evaluator arrives with a later change",
                labels,
                cx.loc,
            ));
        }
        _ => return Err(invalid(cx, "an unknown kind of formal object", labels)),
    }
    // `T` is the first type argument; the kind can produce an Int, a Float or a Bool.
    let want = match cx
        .type_args
        .first()
        .and_then(|t| cx.p.types.get(*t as usize))
    {
        Some(ratio_ir::Type::Int) => Want::Int,
        Some(ratio_ir::Type::Float) => Want::Float,
        Some(ratio_ir::Type::Bool) => Want::Bool,
        _ => {
            return Err(invalid(
                cx,
                "an `expr` object can produce an Int, a Float or a Bool",
                labels,
            ));
        }
    };
    let Some(text) = object.as_text() else {
        return Err(invalid(cx, "the object is not text", labels));
    };

    // The charge for the arguments is paid before any work is done on them.
    let pre = arguments_charge(object, operands);
    if pre > cx.steps_left {
        return Err(budget(cx));
    }
    cx.debit = pre;

    // Operand preparation: once, before anything is evaluated.
    let set = operands::prepare(operands).map_err(|r| {
        invalid(
            cx,
            &format!("`formal.eval` operand `{}`: {}", r.field, r.reason),
            labels,
        )
    })?;
    cx.work += set.elements() as u64 + set.len() as u64 + 1;

    let parsed = expr::parse(text, &set, &Policy::program())
        .map_err(|errors| invalid_errors(cx, &errors, labels))?;
    cx.work += parsed.nodes() as u64 + text.len() as u64;

    // The evaluation is charged before it runs.
    let owed = pre.saturating_add(expr::charge_eval(&parsed, &set));
    if owed > cx.steps_left {
        return Err(budget(cx));
    }
    cx.debit = owed;
    cx.work += owed;

    let done =
        expr::eval(&parsed, &set, want).map_err(|errors| invalid_errors(cx, &errors, labels))?;
    mint(cx, kind, text, parsed.used(), done, labels)
}

/// Makes the `Computed`: only an evaluator calls this.
fn mint(
    cx: &Cx<'_>,
    kind: &Value,
    object: &str,
    used: &[String],
    done: expr::Evaluated,
    labels: Labels,
) -> Result<Value, RtError> {
    let value = match done.value {
        Out::Int(i) => Value::int(i),
        Out::Float(f) => Value::float(f),
        Out::Bool(b) => Value::bool(b),
    };
    let fault = |f| cx.fault(f, labels);
    let by = crate::model::util_unit(cx.p, "Evaluator", "local").map_err(fault)?;
    let names = used
        .iter()
        .map(|n| Value::new_text(cx.heap, n.clone()))
        .collect::<Result<Vec<_>, _>>()
        .map_err(fault)?;
    let used = crate::plist::List::from_vec(cx.heap, names)
        .map(Value::new_list)
        .map_err(fault)?;
    let object = Value::new_text(cx.heap, object.to_owned()).map_err(fault)?;
    let exact = done.exact.map(|r: Rat| (r.numer(), r.denom()));
    let computed =
        Value::computed(cx.heap, value, kind.clone(), object, by, used, exact).map_err(fault)?;
    Ok(computed.with_labels(labels))
}

/// The name of the variant a unit enum value is.
fn variant_name(cx: &Cx<'_>, v: &Value) -> Option<String> {
    let Repr::Variant(e, i, _) = &v.repr else {
        return None;
    };
    cx.p.enums
        .get(*e as usize)?
        .variants
        .get(*i as usize)
        .map(|variant| variant.name.to_string())
}

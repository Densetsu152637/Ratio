//! Checked, closure-bound tune declarations.

use std::collections::BTreeSet;

use ratio_names::{ModuleId, plain_text};
use ratio_syntax::ast::{BinaryOp, ConstDecl, Expr, ExprKind, ItemKind, Lit, UnaryOp};

use crate::check::Checker;
use crate::{Code, EnumDef, Origin, Ty, TypeId, Types, snake_case};

/// Maximum enum choice count, list alternative count, and items in each list alternative.
pub const MAX_LIST_CHOICES: usize = 64;

/// A tunable constant's admissible inputs and model proposal opt-in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tune {
    pub evolvable: bool,
    pub range: Range,
}

/// A scalar literal in a list choice.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Literal {
    Int(i64),
    Text(String),
}

/// The declared scalar element type of a bounded list tune.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Element {
    Int,
    Text,
    Enum(String),
}

/// The supported authored range forms.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Range {
    Int {
        first: i64,
        last: i64,
    },
    Text(BTreeSet<String>),
    Enum {
        name: String,
        choices: BTreeSet<String>,
    },
    List {
        element: Element,
        choices: BTreeSet<Vec<Literal>>,
    },
}

impl Tune {
    /// Read the authored range against the constant's checked type.
    #[must_use]
    pub fn from_decl(decl: &ConstDecl, types: &Types, ty: TypeId) -> Option<Self> {
        let marker = decl.tune.as_ref()?;
        let range = match types.get(ty) {
            Ty::Int => integer_range(&marker.range, &decl.value)?,
            Ty::Str | Ty::UntrustedStr => text_range(&marker.range, &decl.value)?,
            Ty::Enum(id, args) if args.is_empty() => {
                enum_range(&marker.range, &decl.value, types.enum_def(*id))?
            }
            Ty::List(item) => list_range(&marker.range, &decl.value, types, *item)?,
            _ => return None,
        };
        Some(Self {
            evolvable: marker.evolvable,
            range,
        })
    }

    /// Canonical contract for inclusion in the closure hash.
    #[must_use]
    pub fn canonical(&self) -> String {
        let range = match &self.range {
            Range::Int { first, last } => format!("Int {first}..={last}"),
            Range::Text(choices) => format!("Str {choices:?}"),
            Range::Enum { name, choices } => format!("enum {name:?} {choices:?}"),
            Range::List { element, choices } => format!("list {element:?} {choices:?}"),
        };
        format!("{} {range}", self.evolvable)
    }
}

fn integer(expr: &Expr) -> Option<i64> {
    match &expr.kind {
        ExprKind::Lit(Lit::Int(n)) => Some(*n),
        ExprKind::Unary {
            op: UnaryOp::Neg,
            operand,
        } => {
            let ExprKind::Lit(Lit::Int(n)) = &operand.kind else {
                return None;
            };
            n.checked_neg()
        }
        _ => None,
    }
}

fn integer_range(expr: &Expr, default: &Expr) -> Option<Range> {
    let ExprKind::Binary { op, lhs, rhs } = &expr.kind else {
        return None;
    };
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

fn choices<T>(
    expr: &Expr,
    limit: usize,
    mut read: impl FnMut(&Expr) -> Option<T>,
) -> Option<Vec<T>> {
    let ExprKind::List(items) = &expr.kind else {
        return None;
    };
    if items.len() > limit {
        return None;
    }
    items
        .iter()
        .map(|item| if item.spread { None } else { read(&item.expr) })
        .collect()
}

fn text_range(expr: &Expr, default: &Expr) -> Option<Range> {
    let choices: BTreeSet<_> = choices(expr, usize::MAX, text)?.into_iter().collect();
    choices
        .contains(&text(default)?)
        .then_some(Range::Text(choices))
}

fn variant(expr: &Expr, def: &EnumDef) -> Option<String> {
    let name = match &expr.kind {
        ExprKind::Name(name)
        | ExprKind::Member {
            name,
            optional: false,
            ..
        } => &name.name,
        _ => return None,
    };
    def.variant(name)?;
    let json = snake_case(name);
    // The wire spelling must identify exactly one variant.
    (def.variants
        .iter()
        .filter(|v| snake_case(&v.name) == json)
        .count()
        == 1)
        .then_some(json)
}

fn enum_range(expr: &Expr, default: &Expr, def: &EnumDef) -> Option<Range> {
    if !def.unit_only() {
        return None;
    }
    let choices: BTreeSet<_> = choices(expr, MAX_LIST_CHOICES, |entry| variant(entry, def))?
        .into_iter()
        .collect();
    choices
        .contains(&variant(default, def)?)
        .then(|| Range::Enum {
            name: def.name.clone(),
            choices,
        })
}

fn list_range(expr: &Expr, default: &Expr, types: &Types, item: TypeId) -> Option<Range> {
    let element = match types.get(item) {
        Ty::Int => Element::Int,
        Ty::Str | Ty::UntrustedStr => Element::Text,
        Ty::Enum(id, args) if args.is_empty() && types.enum_def(*id).unit_only() => {
            Element::Enum(types.enum_def(*id).name.clone())
        }
        _ => return None,
    };
    let read_list = |list: &Expr| {
        choices(list, MAX_LIST_CHOICES, |entry| match types.get(item) {
            Ty::Int => integer(entry).map(Literal::Int),
            Ty::Str | Ty::UntrustedStr => text(entry).map(Literal::Text),
            Ty::Enum(id, _) => variant(entry, types.enum_def(*id)).map(Literal::Text),
            _ => None,
        })
    };
    let choices: BTreeSet<_> = choices(expr, MAX_LIST_CHOICES, &read_list)?
        .into_iter()
        .collect();
    choices
        .contains(&read_list(default)?)
        .then_some(Range::List { element, choices })
}

/// Choose the required type for an explicit choice list in a declaration.
pub(crate) fn range_element(decl: &ConstDecl, declared: TypeId, types: &Types) -> Option<TypeId> {
    let range = &decl.tune.as_ref()?.range;
    match &range.kind {
        ExprKind::List(_) => {
            Some(declared).filter(|t| matches!(types.get(*t), Ty::Str | Ty::Enum(..) | Ty::List(_)))
        }
        _ => None,
    }
}

fn reserved_name(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "permissions"
            | "rules"
            | "mode"
            | "modes"
            | "paths"
            | "location"
            | "tools"
            | "imports"
            | "effects"
    )
}

impl Checker<'_> {
    pub(crate) fn check_tunes(&mut self, modules: &[ModuleId], has_canary: bool) {
        let mut names = BTreeSet::new();
        for &module in modules {
            for (index, item) in self.module(module).ast.items.iter().enumerate() {
                let ItemKind::Const(decl) = &item.kind else {
                    continue;
                };
                let Some(marker) = &decl.tune else { continue };
                let origin = Origin::Module(module);
                if reserved_name(&decl.name.name) {
                    self.report(
                        origin,
                        Code::Tune,
                        item.span,
                        "a tune cannot name a policy field".to_owned(),
                    );
                }
                if !names.insert(decl.name.name.clone()) {
                    self.report(
                        origin,
                        Code::Tune,
                        item.span,
                        "duplicate package tune name".to_owned(),
                    );
                }
                let ty = self.table_of(module).items.get(index).copied().flatten();
                if ty
                    .and_then(|ty| Tune::from_decl(decl, &self.types, ty))
                    .is_none()
                {
                    self.report(
                        origin,
                        Code::Tune,
                        item.span,
                        "a tune needs a compatible literal range containing its default".to_owned(),
                    );
                }
                if marker.evolvable && !has_canary {
                    self.report(
                        origin,
                        Code::Canary,
                        item.span,
                        "an evolvable tune requires a package canary".to_owned(),
                    );
                }
                if marker.evolvable && item.attrs.iter().any(|attr| attr.name.name == "invariant") {
                    self.report(
                        origin,
                        Code::Tune,
                        item.span,
                        "an invariant cannot be evolvable".to_owned(),
                    );
                }
            }
        }
    }
}

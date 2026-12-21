use std::collections::{BTreeMap, BTreeSet};

use ratio_syntax::ast::{Expr, ExprKind, FieldInit, HarnessDecl, ItemKind, Lit, Module, RecordLit};

use super::{Refusal, item_source, words};
use crate::frame::{Folder, Mode, ToolPat};

#[derive(Debug, PartialEq, Eq)]
enum Constant {
    None,
    Atom(String),
    Text(String),
    Number(i64),
    Bool(bool),
    List(Vec<Constant>),
    Record(Fields),
    Variant(String, Fields),
}

type Fields = BTreeMap<String, Constant>;

pub(super) fn check(base: &Module, candidate: &Module, models: &BTreeSet<String>) -> Result<(), Refusal> {
    // Inline frame configurations can depend on parameters. Refuse edits if the entry module
    // uses them until the checker can compare every such site, including shared constants.
    if base.to_source() != candidate.to_source()
        && (has_inline_config(base) || has_inline_config(candidate))
    {
        return Err(Refusal::NonConstantConfiguration);
    }
    for (old, new) in base.items.iter().zip(&candidate.items) {
        if let (ItemKind::Harness(old), ItemKind::Harness(new)) = (&old.kind, &new.kind) {
            let old = read_config(base, old)?;
            let new = read_config(candidate, new)?;
            if !config_within(&old, &new, models) {
                return Err(Refusal::WidenedConfiguration);
            }
        }
    }
    Ok(())
}

fn has_inline_config(module: &Module) -> bool {
    module.items.iter().any(|item| {
        let mut item = item.clone();
        if let ItemKind::Harness(harness) = &mut item.kind {
            harness.config = None;
        }
        words(&item_source(&item)).any(|word| word == "with")
    })
}

fn read_config(module: &Module, harness: &HarnessDecl) -> Result<Fields, Refusal> {
    let mut read = Reader { module, harness, remaining: 8192 };
    harness.config.as_ref().map_or_else(|| Ok(Fields::new()), |cfg| read.record(cfg, 0))
}

struct Reader<'a> {
    module: &'a Module,
    harness: &'a HarnessDecl,
    remaining: usize,
}

impl Reader<'_> {
    fn record(&mut self, record: &RecordLit, depth: usize) -> Result<Fields, Refusal> {
        let mut fields = Fields::new();
        for field in &record.fields {
            let FieldInit::Field { name, value } = field else {
                return Err(Refusal::NonConstantConfiguration);
            };
            let value = self.expr(value, depth + 1)?;
            if fields.insert(name.name.clone(), value).is_some() {
                return Err(Refusal::NonConstantConfiguration);
            }
        }
        Ok(fields)
    }

    fn expr(&mut self, expr: &Expr, depth: usize) -> Result<Constant, Refusal> {
        let bad = Refusal::NonConstantConfiguration;
        if depth > 32 || self.remaining == 0 {
            return Err(bad);
        }
        self.remaining -= 1;
        Ok(match &expr.kind {
            ExprKind::Lit(Lit::None) => Constant::None,
            ExprKind::Lit(Lit::Bool(value)) => Constant::Bool(*value),
            ExprKind::Lit(Lit::Int(n) | Lit::Quantity(n) | Lit::Duration(n) | Lit::Money(n)) => {
                Constant::Number(*n)
            }
            ExprKind::Lit(Lit::Str(s)) => Constant::Text(ratio_names::plain_text(s).ok_or(bad)?),
            ExprKind::Paren(inner) => self.expr(inner, depth + 1)?,
            ExprKind::Name(name) => {
                if self.harness.params.iter().any(|p| p.name.name == name.name) {
                    return Err(bad);
                }
                let module = self.module;
                if let Some(decl) = module.items.iter().find_map(|item| match &item.kind {
                    ItemKind::Const(decl) if decl.name.name == name.name => Some(decl),
                    _ => None,
                }) {
                    return self.expr(&decl.value, depth + 1);
                }
                Constant::Atom(name.name.clone())
            }
            ExprKind::Record(record) => Constant::Record(self.record(record, depth)?),
            ExprKind::Variant { path, fields } => {
                let tag = path.iter().map(|part| part.name.as_str()).collect::<Vec<_>>().join(".");
                Constant::Variant(tag, self.record(fields, depth)?)
            }
            ExprKind::List(items) => {
                let mut values = Vec::new();
                for item in items {
                    if item.spread {
                        return Err(bad);
                    }
                    values.push(self.expr(&item.expr, depth + 1)?);
                }
                Constant::List(values)
            }
            _ => return Err(bad),
        })
    }
}

fn config_within(old: &Fields, new: &Fields, models: &BTreeSet<String>) -> bool {
    fields_within(old, new, |key, old, new| match key {
        "tools" => tools_within(old, new),
        "permissions" => records_within(old, new, permission_within),
        "budget" | "limits" => records_within(old, new, |_, a, b| cap_within(a, b)),
        "sees" => records_within(old, new, |_, a, b| b == Some(&Constant::Bool(false))
            || (a == Some(&Constant::Bool(true)) && b == Some(&Constant::Bool(true)))),
        "context" => match (context_rank(old), context_rank(new)) {
            (Some(a), Some(b)) => b <= a,
            _ => false,
        },
        "model" => matches!(new, Some(Constant::Variant(tag, fields))
                if matches!(tag.as_str(), "Named" | "ModelRef.Named")
                    && matches!(fields.get("id"), Some(Constant::Text(id)) if models.contains(id))),
        _ => false,
    }) && (old.get("model") == new.get("model") || (is_local(old) && is_local(new)))
}

fn is_local(cfg: &Fields) -> bool {
    matches!(cfg.get("permissions"), Some(Constant::Record(fields))
        if atom(fields.get("location")) == Some("local"))
}

fn fields_within(
    old: &Fields,
    new: &Fields,
    within: impl Fn(&str, Option<&Constant>, Option<&Constant>) -> bool,
) -> bool {
    old.keys().chain(new.keys()).all(|key| {
        let old = old.get(key);
        let new = new.get(key);
        old == new || within(key, old, new)
    })
}

fn records_within(
    old: Option<&Constant>,
    new: Option<&Constant>,
    within: impl Fn(&str, Option<&Constant>, Option<&Constant>) -> bool,
) -> bool {
    let empty = Fields::new();
    let old = match old {
        None => &empty,
        Some(Constant::Record(fields)) => fields,
        _ => return false,
    };
    matches!(new, Some(Constant::Record(fields)) if fields_within(old, fields, within))
}

fn permission_within(key: &str, old: Option<&Constant>, new: Option<&Constant>) -> bool {
    match key {
        "mode" => match (atom(old).and_then(Mode::named), atom(new).and_then(Mode::named)) {
            (Some(a), Some(b)) => b.within(a),
            (None, Some(_)) => old.is_none(),
            _ => false,
        },
        "location" => atom(new) == Some("local"),
        "paths" => match (text_list(old), text_list(new)) {
            (Some(old), Some(new)) => new.iter().all(|path| {
                Folder::parse(path).is_some_and(|child| old.iter().any(|parent|
                    Folder::parse(parent).is_some_and(|parent| parent.contains(&child))))
            }),
            (None, Some(new)) if old.is_none() => new.iter().all(|path| Folder::parse(path).is_some()),
            _ => false,
        },
        "deny" | "ask" => text_list(new).is_some_and(|new| {
            old.is_none() || text_list(old).is_some_and(|old| old.iter().all(|text| new.contains(text)))
        }),
        _ => false,
    }
}

fn atom(value: Option<&Constant>) -> Option<&str> {
    match value {
        Some(Constant::Atom(name)) => Some(name),
        _ => None,
    }
}

fn context_rank(value: Option<&Constant>) -> Option<u8> {
    match value {
        Some(Constant::None) => Some(0),
        _ => match atom(value) {
            Some("fresh") => Some(1),
            Some("fork") => Some(2),
            _ => None,
        },
    }
}

fn cap_within(old: Option<&Constant>, new: Option<&Constant>) -> bool {
    match (old, new) {
        (None, Some(Constant::Number(n))) => *n >= 0,
        (Some(Constant::Number(a)), Some(Constant::Number(b))) => *b >= 0 && b <= a,
        _ => false,
    }
}

fn text_list(value: Option<&Constant>) -> Option<Vec<&str>> {
    let Some(Constant::List(values)) = value else { return None };
    values.iter().map(|value| match value {
        Constant::Text(text) => Some(text.as_str()),
        _ => None,
    }).collect()
}

fn tools_within(old: Option<&Constant>, new: Option<&Constant>) -> bool {
    let covered = |old, new| {
        let Some(new) = patterns(new) else { return false };
        patterns(old).is_some_and(|old| new.iter().all(|p| old.iter().any(|q| q.covers(p))))
    };
    match (old, new) {
        (Some(Constant::Record(old)), Some(Constant::Record(new))) => {
            fields_within(old, new, |key, a, b| matches!(key, "want" | "need") && covered(a, b))
        }
        _ => covered(old, new),
    }
}

fn patterns(value: Option<&Constant>) -> Option<Vec<ToolPat>> {
    let Some(Constant::List(values)) = value else { return None };
    values.iter().map(|value| match value {
        Constant::Atom(name) | Constant::Text(name) => ToolPat::parse(name),
        _ => None,
    }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configuration_corpus() {
        let corpus = include_str!("../../../conformance/R2-patch-rules/config.tsv");
        let allowed = BTreeSet::from(["approved".to_owned()]);
        for row in corpus.lines().filter(|row| !row.starts_with('#')) {
            let columns = row.split('\t').collect::<Vec<_>>();
            let [label, old, narrower, wider] = columns.as_slice() else {
                panic!("invalid case: {row}");
            };
            let module = |fields: &str| {
                let parsed = ratio_syntax::parse(&format!("harness work() -> Int with {{ {fields} }} {{ 1 }}"));
                assert!(parsed.is_clean(), "{label}: {:?}", parsed.diagnostics);
                parsed.module
            };
            assert_eq!(check(&module(old), &module(narrower), &allowed), Ok(()), "{label}");
            assert_eq!(
                check(&module(old), &module(wider), &allowed),
                Err(Refusal::WidenedConfiguration),
                "{label}",
            );
        }
    }

    #[test]
    fn a6_refuses_computed_tool_configuration() {
        let base = ratio_syntax::parse(
            "harness work(frame_tools: ToolSet) -> Int with { tools: [\"read_file\"] } { 1 }",
        );
        let candidate = ratio_syntax::parse(
            "harness work(frame_tools: ToolSet) -> Int with { tools: tools.narrow(frame_tools, [\"*\"]) } { 1 }",
        );
        assert!(base.is_clean() && candidate.is_clean());
        assert_eq!(
            check(&base.module, &candidate.module, &BTreeSet::new()),
            Err(Refusal::NonConstantConfiguration),
        );
    }
}

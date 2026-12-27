use std::collections::{BTreeMap, BTreeSet};

use ratio_check::{Checked, Key, ModuleTable, Origin, Res};
use ratio_names::{Loaded, LoadedModule, ModuleId};
use ratio_syntax::ast::{Expr, ExprKind, FieldInit, HarnessDecl, ItemKind, Lit, Module, RecordLit};

use super::{Refusal, item_source};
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

pub(super) fn check(
    base: &Module,
    candidate: &Module,
    models: &BTreeSet<String>,
) -> Result<(), Refusal> {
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

pub(super) fn check_inline(
    base: &Loaded,
    base_check: &Checked,
    candidate: &Loaded,
    candidate_check: &Checked,
    models: &BTreeSet<String>,
) -> Result<(), Refusal> {
    let id = base.entry.ok_or(Refusal::Check)?;
    let snapshots = |loaded: &Loaded, checked: &Checked| {
        let entry = loaded.module(id).ok_or(Refusal::Check)?;
        let table = checked.table(id).ok_or(Refusal::Check)?;
        inline_snapshot(entry, id, table)
    };
    let (old, old_shells) = snapshots(base, base_check)?;
    let (new, new_shells) = snapshots(candidate, candidate_check)?;
    // Outside the configurations, keep the containing items equivalent. This binds each
    // configuration to the same branch and call even if another site has identical fields.
    if old_shells != new_shells || old.len() != new.len() {
        return Err(Refusal::WidenedConfiguration);
    }
    if old
        .iter()
        .zip(&new)
        .any(|(a, b)| !config_within(a, b, models))
    {
        return Err(Refusal::WidenedConfiguration);
    }
    Ok(())
}

fn inline_snapshot(
    entry: &LoadedModule,
    module: ModuleId,
    table: &ModuleTable,
) -> Result<(Vec<Fields>, BTreeMap<usize, String>), Refusal> {
    let mut configs = table.inline_configs.iter().collect::<Vec<_>>();
    configs.sort_unstable_by_key(|(key, _)| **key);
    let mut shells = BTreeMap::new();
    let mut fields = Vec::new();
    let mut source = entry.source.clone();
    for (key, record) in configs.into_iter().rev() {
        let items = &entry.ast.items;
        let upper = items.partition_point(|item| item.span.start <= key.start);
        let index = upper.checked_sub(1).ok_or(Refusal::Check)?;
        if key.end > items[index].span.end || source.get(key.start..key.end).is_none() {
            return Err(Refusal::Check);
        }
        let mut reader = Reader {
            module: &entry.ast,
            harness: None,
            resolution: Some((module, table)),
            remaining: 8192,
        };
        fields.push(reader.record(record, 0)?);
        source.replace_range(key.start..key.end, "{}");
        shells.insert(index, String::new());
    }
    if !shells.is_empty() {
        let parsed = ratio_syntax::parse(&source);
        if !parsed.is_clean() {
            return Err(Refusal::Check);
        }
        for (index, shell) in &mut shells {
            *shell = item_source(parsed.module.items.get(*index).ok_or(Refusal::Check)?);
        }
    }
    Ok((fields, shells))
}

fn read_config(module: &Module, harness: &HarnessDecl) -> Result<Fields, Refusal> {
    let mut read = Reader {
        module,
        harness: Some(harness),
        resolution: None,
        remaining: 8192,
    };
    harness
        .config
        .as_ref()
        .map_or_else(|| Ok(Fields::new()), |cfg| read.record(cfg, 0))
}

struct Reader<'a> {
    module: &'a Module,
    harness: Option<&'a HarnessDecl>,
    resolution: Option<(ModuleId, &'a ModuleTable)>,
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
                if self
                    .harness
                    .is_some_and(|h| h.params.iter().any(|p| p.name.name == name.name))
                {
                    return Err(bad);
                }
                let module = self.module;
                if let Some((id, table)) = self.resolution {
                    return match table.res.get(&Key::from(expr.span)) {
                        Some(Res::Variant(..)) => Ok(Constant::Atom(name.name.clone())),
                        Some(Res::Tool(tool)) => Ok(Constant::Atom(tool.clone())),
                        Some(Res::Item(item)) if item.origin == Origin::Module(id) => {
                            match module.items.get(item.index).map(|item| &item.kind) {
                                Some(ItemKind::Const(decl)) => self.expr(&decl.value, depth + 1),
                                _ => Err(bad),
                            }
                        }
                        _ => Err(bad),
                    };
                }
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
                let tag = path
                    .iter()
                    .map(|part| part.name.as_str())
                    .collect::<Vec<_>>()
                    .join(".");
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
        "sees" => records_within(old, new, |_, a, b| {
            b == Some(&Constant::Bool(false))
                || (a == Some(&Constant::Bool(true)) && b == Some(&Constant::Bool(true)))
        }),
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
        "mode" => match (
            atom(old).and_then(Mode::named),
            atom(new).and_then(Mode::named),
        ) {
            (Some(a), Some(b)) => b.within(a),
            (None, Some(_)) => old.is_none(),
            _ => false,
        },
        "location" => atom(new) == Some("local"),
        "paths" => match (text_list(old), text_list(new)) {
            (Some(old), Some(new)) => new.iter().all(|path| {
                Folder::parse(path).is_some_and(|child| {
                    old.iter().any(|parent| {
                        Folder::parse(parent).is_some_and(|parent| parent.contains(&child))
                    })
                })
            }),
            (None, Some(new)) if old.is_none() => {
                new.iter().all(|path| Folder::parse(path).is_some())
            }
            _ => false,
        },
        "deny" | "ask" => text_list(new).is_some_and(|new| {
            old.is_none()
                || text_list(old).is_some_and(|old| old.iter().all(|text| new.contains(text)))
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
    let Some(Constant::List(values)) = value else {
        return None;
    };
    values
        .iter()
        .map(|value| match value {
            Constant::Text(text) => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

fn tools_within(old: Option<&Constant>, new: Option<&Constant>) -> bool {
    let covered = |old: Option<&Constant>, new: Option<&Constant>| {
        let Some(new) = patterns(new) else {
            return false;
        };
        patterns(old).is_some_and(|old| new.iter().all(|p| old.iter().any(|q| q.covers(p))))
    };
    match (old, new) {
        (Some(Constant::Record(old)), Some(Constant::Record(new))) => {
            fields_within(old, new, |key, a, b| {
                matches!(key, "want" | "need") && covered(a, b)
            })
        }
        _ => covered(old, new),
    }
}

fn patterns(value: Option<&Constant>) -> Option<Vec<ToolPat>> {
    let Some(Constant::List(values)) = value else {
        return None;
    };
    values
        .iter()
        .map(|value| match value {
            Constant::Atom(name) | Constant::Text(name) => ToolPat::parse(name),
            _ => None,
        })
        .collect()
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
                let parsed = ratio_syntax::parse(&format!(
                    "harness work() -> Int with {{ {fields} }} {{ 1 }}"
                ));
                assert!(parsed.is_clean(), "{label}: {:?}", parsed.diagnostics);
                parsed.module
            };
            assert_eq!(
                check(&module(old), &module(narrower), &allowed),
                Ok(()),
                "{label}"
            );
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

//! Patterns: bindings, alternatives and record patterns.

use super::{Lowerer, Res_, internal};
use crate::ir::{Lit, Pattern, RecordPat};
use ratio_check::{Key, PatRes};
use ratio_syntax::Span;
use ratio_syntax::ast::{self, ListPattern, PatternKind, StrPart};
use std::collections::HashMap;

impl Lowerer<'_> {
    /// Lowers a pattern. `or_names` maps the names the first alternative of an enclosing
    /// or-pattern bound to their slots (the checker records only the first alternative's).
    pub(super) fn pattern(
        &mut self,
        p: &ast::Pattern,
        or_names: Option<&HashMap<String, u32>>,
    ) -> Res_<Pattern> {
        self.enter()?;
        let mut names = HashMap::new();
        let out = self.pattern_inner(p, or_names, &mut names);
        self.leave();
        out
    }

    fn bind_name(
        &mut self,
        key: Span,
        name: &str,
        or_names: Option<&HashMap<String, u32>>,
        names: &mut HashMap<String, u32>,
    ) -> Res_<u32> {
        if let Some(map) = or_names
            && let Some(&slot) = map.get(name)
        {
            return Ok(slot);
        }
        let slot = self.bound_at(key)?;
        names.insert(name.to_owned(), slot);
        Ok(slot)
    }

    fn pattern_inner(
        &mut self,
        p: &ast::Pattern,
        or_names: Option<&HashMap<String, u32>>,
        names: &mut HashMap<String, u32>,
    ) -> Res_<Pattern> {
        self.enter()?;
        let recorded = self.table().patterns.get(&Key::from(p.span)).copied();
        let out = match &p.kind {
            PatternKind::Error => return internal("an error pattern in a clean program"),
            PatternKind::Wildcard => Pattern::Wild,
            PatternKind::Lit(lit) => self.lit_pattern(lit, recorded)?,
            PatternKind::Name(id) => match recorded {
                Some(PatRes::Variant(en, index)) => Pattern::Variant {
                    enum_: self.enum_index(en)?,
                    index: u32::try_from(index).unwrap_or(u32::MAX),
                    fields: None,
                },
                _ => Pattern::Bind {
                    slot: self.bind_name(p.span, &id.name, or_names, names)?,
                    sub: None,
                },
            },
            PatternKind::Bind { name, pattern } => {
                let slot = self.bind_name(name.span, &name.name, or_names, names)?;
                let sub = self.pattern_inner(pattern, or_names, names)?;
                Pattern::Bind {
                    slot,
                    sub: Some(Box::new(sub)),
                }
            }
            PatternKind::Variant { fields, .. } => {
                self.variant_pattern(fields.as_ref(), recorded, or_names, names)?
            }
            PatternKind::Tuple(items) => {
                let out = items
                    .iter()
                    .map(|q| self.pattern_inner(q, or_names, names))
                    .collect::<Res_<Vec<_>>>()?;
                Pattern::Tuple(out)
            }
            PatternKind::List(items) => self.list_pattern(items, or_names, names)?,
            PatternKind::Record(rp) => Pattern::Record(self.record_pattern(rp, or_names, names)?),
            PatternKind::Or(alts) => self.or_pattern(alts, or_names, names)?,
        };
        self.leave();
        Ok(out)
    }

    /// A literal pattern, or the variant a literal-looking name resolved to.
    fn lit_pattern(&mut self, lit: &ast::Lit, recorded: Option<PatRes>) -> Res_<Pattern> {
        Ok(match (lit, recorded) {
            (_, Some(PatRes::Variant(en, index))) => Pattern::Variant {
                enum_: self.enum_index(en)?,
                index: u32::try_from(index).unwrap_or(u32::MAX),
                fields: None,
            },
            (ast::Lit::Int(v) | ast::Lit::Quantity(v), _) => Pattern::Lit(Lit::Int(*v)),
            (ast::Lit::Float(v), _) => Pattern::Lit(Lit::Float(*v)),
            (ast::Lit::Duration(v), _) => Pattern::Lit(Lit::Duration(*v)),
            (ast::Lit::Money(v), _) => Pattern::Lit(Lit::Money(*v)),
            (ast::Lit::Bool(v), _) => Pattern::Lit(Lit::Bool(*v)),
            (ast::Lit::None, _) => Pattern::Lit(Lit::None),
            (ast::Lit::Str(s), _) => {
                let text: String = s
                    .parts
                    .iter()
                    .map(|x| match x {
                        StrPart::Text(t) => t.as_str(),
                        StrPart::Interp { .. } => "",
                    })
                    .collect();
                Pattern::Lit(Lit::Str(text))
            }
        })
    }

    /// A variant pattern, with its payload's record pattern when it has one.
    fn variant_pattern(
        &mut self,
        fields: Option<&ast::RecordPattern>,
        recorded: Option<PatRes>,
        or_names: Option<&HashMap<String, u32>>,
        names: &mut HashMap<String, u32>,
    ) -> Res_<Pattern> {
        let Some(PatRes::Variant(en, index)) = recorded else {
            return internal("a variant pattern the checker did not resolve");
        };
        let fields = match fields {
            Some(rp) => Some(self.record_pattern(rp, or_names, names)?),
            None => None,
        };
        Ok(Pattern::Variant {
            enum_: self.enum_index(en)?,
            index: u32::try_from(index).unwrap_or(u32::MAX),
            fields,
        })
    }

    /// A list pattern: the patterns before and after an optional rest.
    fn list_pattern(
        &mut self,
        items: &[ListPattern],
        or_names: Option<&HashMap<String, u32>>,
        names: &mut HashMap<String, u32>,
    ) -> Res_<Pattern> {
        let mut before = Vec::new();
        let mut after = Vec::new();
        let mut rest = None;
        for item in items {
            match item {
                ListPattern::Pattern(q) => {
                    let q = self.pattern_inner(q, or_names, names)?;
                    if rest.is_some() {
                        after.push(q);
                    } else {
                        before.push(q);
                    }
                }
                ListPattern::Rest(name) => {
                    rest = Some(match name {
                        Some(n) => Some(self.bind_name(n.span, &n.name, or_names, names)?),
                        None => None,
                    });
                }
            }
        }
        Ok(Pattern::List {
            before,
            rest,
            after,
        })
    }

    /// An or-pattern: the first alternative's names are the ones the others must bind.
    fn or_pattern(
        &mut self,
        alts: &[ast::Pattern],
        or_names: Option<&HashMap<String, u32>>,
        names: &mut HashMap<String, u32>,
    ) -> Res_<Pattern> {
        let mut out = Vec::with_capacity(alts.len());
        let mut first: Option<HashMap<String, u32>> = None;
        for alt in alts {
            let mut own = HashMap::new();
            let map = first.as_ref().or(or_names);
            out.push(self.pattern_inner(alt, map, &mut own)?);
            if first.is_none() {
                let mut merged = or_names.cloned().unwrap_or_default();
                merged.extend(own.iter().map(|(k, v)| (k.clone(), *v)));
                names.extend(own);
                first = Some(merged);
            }
        }
        Ok(Pattern::Or(out))
    }

    fn record_pattern(
        &mut self,
        rp: &ast::RecordPattern,
        or_names: Option<&HashMap<String, u32>>,
        names: &mut HashMap<String, u32>,
    ) -> Res_<RecordPat> {
        let fields = rp
            .fields
            .iter()
            .map(|f| {
                let pat = match &f.pattern {
                    Some(q) => self.pattern_inner(q, or_names, names)?,
                    None => Pattern::Bind {
                        slot: self.bind_name(f.name.span, &f.name.name, or_names, names)?,
                        sub: None,
                    },
                };
                Ok((f.name.name.clone(), pat))
            })
            .collect::<Res_<Vec<_>>>()?;
        Ok(RecordPat {
            fields,
            rest: rp.rest,
        })
    }
}

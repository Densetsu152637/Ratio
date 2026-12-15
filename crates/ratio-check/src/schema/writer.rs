//! The JSON Schema writer: the JSON value being built and the walk of a type.

use std::collections::HashSet;

use crate::types::{FieldMeta, Ty, TypeId, Types};

use super::{
    MAX_SCHEMA_BYTES, MAX_SCHEMA_DEPTH, QUOTE_DESCRIPTION, SchemaError, Shape, json_string, shape,
    snake_case,
};

/// A record's properties and the names it requires.
type Props = (Vec<(String, J)>, Vec<String>);

/// A JSON value being built, serialised once complete.
pub(super) enum J {
    Obj(Vec<(&'static str, J)>),
    /// An object with arbitrary keys (`properties`, `$defs`).
    Map(Vec<(String, J)>),
    Arr(Vec<J>),
    Str(String),
    /// Raw JSON text (numbers, `true`, `false`, examples).
    Raw(String),
}

impl J {
    fn ty(name: &str) -> J {
        J::Obj(vec![("type", J::Str(name.to_owned()))])
    }

    pub(super) fn write(&self, out: &mut String) {
        match self {
            J::Obj(pairs) => {
                out.push('{');
                for (i, (k, v)) in pairs.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    json_string(k, out);
                    out.push(':');
                    v.write(out);
                }
                out.push('}');
            }
            J::Map(pairs) => {
                out.push('{');
                for (i, (k, v)) in pairs.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    json_string(k, out);
                    out.push(':');
                    v.write(out);
                }
                out.push('}');
            }
            J::Arr(items) => {
                out.push('[');
                for (i, v) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    v.write(out);
                }
                out.push(']');
            }
            J::Str(s) => json_string(s, out),
            J::Raw(r) => out.push_str(r),
        }
    }
}

pub(super) struct SchemaWriter<'t> {
    pub(super) types: &'t mut Types,
    /// Enums that contain themselves, with their `$defs` name.
    pub(super) defs: Vec<(TypeId, String)>,
    /// Bytes written so far, roughly, to bound the output.
    pub(super) size: usize,
}

impl SchemaWriter<'_> {
    fn grow(&mut self, by: usize) -> Result<(), SchemaError> {
        self.size += by;
        if self.size > MAX_SCHEMA_BYTES || !self.types.burn() {
            return Err(SchemaError::TooLarge);
        }
        Ok(())
    }

    /// The parts of `t` a schema walks into.
    fn parts(&mut self, t: TypeId) -> Result<Vec<TypeId>, SchemaError> {
        self.grow(1)?;
        match shape(self.types, t) {
            Shape::Parts(p) => Ok(p),
            Shape::Leaf => Ok(Vec::new()),
            Shape::Not(why) => Err(SchemaError::NotSchemaable(why.to_owned())),
        }
    }

    /// Finds the enums that contain themselves: every enum reachable from `t`, in the order
    /// first reached (breadth first), is recursive when a walk from its parts reaches it
    /// again. Each walk is linear in the shared structure, and all of them spend the budget.
    pub(super) fn find_recursive(&mut self, t: TypeId) -> Result<(), SchemaError> {
        let mut enums: Vec<TypeId> = Vec::new();
        let mut seen: HashSet<TypeId> = HashSet::new();
        let mut queue = std::collections::VecDeque::from([t]);
        while let Some(x) = queue.pop_front() {
            if !seen.insert(x) {
                continue;
            }
            if let Some(e) = self.enum_key(x).filter(|e| !enums.contains(e)) {
                enums.push(e);
            }
            queue.extend(self.parts(x)?);
        }
        for e in enums {
            let mut seen: HashSet<TypeId> = HashSet::new();
            let mut work = self.parts(e)?;
            let mut recursive = false;
            while let Some(x) = work.pop() {
                if self.enum_key(x) == Some(e) {
                    recursive = true;
                    break;
                }
                if seen.insert(x) {
                    work.extend(self.parts(x)?);
                }
            }
            if recursive {
                let base = self.types.display(e);
                let base: String = base
                    .chars()
                    .take_while(|c| c.is_alphanumeric() || *c == '_')
                    .collect();
                // The first of `Name`, `Name_2`, `Name_3`, … no earlier definition took.
                let used = |n: &str| self.defs.iter().any(|(_, d)| d == n);
                let mut name = base.clone();
                let mut k = 2usize;
                while used(&name) {
                    name = format!("{base}_{k}");
                    k += 1;
                }
                self.defs.push((e, name));
            }
        }
        Ok(())
    }

    /// The enum `t` is, without its trust label.
    fn enum_key(&self, t: TypeId) -> Option<TypeId> {
        match self.types.get(t) {
            Ty::Enum(..) => Some(t),
            Ty::Untrusted(inner) if matches!(self.types.get(*inner), Ty::Enum(..)) => Some(*inner),
            _ => None,
        }
    }

    pub(super) fn schema(&mut self, t: TypeId, depth: usize) -> Result<J, SchemaError> {
        if depth > MAX_SCHEMA_DEPTH {
            return Err(SchemaError::TooLarge);
        }
        self.grow(16)?;
        let def = self
            .enum_key(t)
            .and_then(|e| self.defs.iter().find(|(d, _)| *d == e));
        if let Some((_, name)) = def {
            return Ok(J::Obj(vec![("$ref", J::Str(format!("#/$defs/{name}")))]));
        }
        self.body(t, depth)
    }

    pub(super) fn body(&mut self, t: TypeId, depth: usize) -> Result<J, SchemaError> {
        let d = depth + 1;
        Ok(match self.types.get(t).clone() {
            Ty::Unit => J::ty("null"),
            Ty::Bool => J::ty("boolean"),
            Ty::Int => J::ty("integer"),
            Ty::Float => J::ty("number"),
            Ty::Str | Ty::UserText | Ty::Brief | Ty::UntrustedStr => J::ty("string"),
            Ty::Duration => J::Obj(vec![
                ("type", J::Str("string".to_owned())),
                ("pattern", J::Str("^[0-9]+(ms|s|m|h)$".to_owned())),
            ]),
            Ty::Money => J::Obj(vec![
                ("type", J::Str("string".to_owned())),
                ("pattern", J::Str("^\\$[0-9]+(\\.[0-9]{1,6})?$".to_owned())),
            ]),
            Ty::Quote => J::Obj(vec![
                ("type", J::Str("string".to_owned())),
                ("description", J::Str(QUOTE_DESCRIPTION.to_owned())),
                ("minLength", J::Raw("1".to_owned())),
            ]),
            Ty::Json => J::Obj(Vec::new()),
            Ty::Untrusted(a) | Ty::Secret(a) if self.enum_key(t).is_none() => self.schema(a, d)?,
            Ty::Option(a) => J::Obj(vec![(
                "anyOf",
                J::Arr(vec![self.schema(a, d)?, J::ty("null")]),
            )]),
            Ty::List(a) => J::Obj(vec![
                ("type", J::Str("array".to_owned())),
                ("items", self.schema(a, d)?),
            ]),
            Ty::Tuple(ts) => self.tuple_schema(&ts, d)?,
            Ty::Record(_) => self.record_schema(t, d)?,
            Ty::Map(k, v) => self.map_schema(k, v, d)?,
            Ty::Enum(..) | Ty::Untrusted(_) => self.enum_body(t, d)?,
            _ => {
                let shown = self.types.display(t);
                return Err(SchemaError::NotSchemaable(format!(
                    "`{shown}` has no schema"
                )));
            }
        })
    }

    /// A tuple: an array of its elements' schemas, of exactly that length.
    fn tuple_schema(&mut self, ts: &[TypeId], d: usize) -> Result<J, SchemaError> {
        let mut items = Vec::with_capacity(ts.len());
        for x in ts {
            items.push(self.schema(*x, d)?);
        }
        Ok(J::Obj(vec![
            ("type", J::Str("array".to_owned())),
            ("prefixItems", J::Arr(items)),
            ("items", J::Raw("false".to_owned())),
        ]))
    }

    /// A record: an object of its fields, with no others.
    fn record_schema(&mut self, t: TypeId, d: usize) -> Result<J, SchemaError> {
        let (props, required) = self.properties(t, d)?;
        Ok(J::Obj(vec![
            ("type", J::Str("object".to_owned())),
            ("properties", J::Map(props)),
            (
                "required",
                J::Arr(required.into_iter().map(J::Str).collect()),
            ),
            ("additionalProperties", J::Raw("false".to_owned())),
        ]))
    }

    /// A map: an object whose values are `v`, with the key type's names constrained.
    fn map_schema(&mut self, k: TypeId, v: TypeId, d: usize) -> Result<J, SchemaError> {
        let mut pairs = vec![
            ("type", J::Str("object".to_owned())),
            ("additionalProperties", self.schema(v, d)?),
        ];
        match self.types.get(k).clone() {
            Ty::Int => pairs.push((
                "propertyNames",
                J::Obj(vec![("pattern", J::Str("^-?[0-9]+$".to_owned()))]),
            )),
            Ty::Bool => pairs.push((
                "propertyNames",
                J::Obj(vec![(
                    "enum",
                    J::Arr(vec![J::Str("false".to_owned()), J::Str("true".to_owned())]),
                )]),
            )),
            Ty::Enum(id, _) => {
                let names = self
                    .types
                    .enum_def(id)
                    .variants
                    .iter()
                    .map(|v| J::Str(snake_case(&v.name)))
                    .collect();
                pairs.push(("propertyNames", J::Obj(vec![("enum", J::Arr(names))])));
            }
            _ => {}
        }
        Ok(J::Obj(pairs))
    }

    fn enum_body(&mut self, t: TypeId, depth: usize) -> Result<J, SchemaError> {
        let id = self
            .types
            .as_enum(t)
            .ok_or_else(|| SchemaError::NotSchemaable("not an enum".to_owned()))?;
        let def = self.types.enum_def(id).clone();
        if def.unit_only() {
            let names = def
                .variants
                .iter()
                .map(|v| J::Str(snake_case(&v.name)))
                .collect();
            return Ok(J::Obj(vec![
                ("type", J::Str("string".to_owned())),
                ("enum", J::Arr(names)),
            ]));
        }
        let mut cases = Vec::with_capacity(def.variants.len());
        for (i, v) in def.variants.iter().enumerate() {
            let kind = J::Obj(vec![("const", J::Str(snake_case(&v.name)))]);
            let mut props = vec![("kind".to_owned(), kind)];
            let mut required = vec!["kind".to_owned()];
            if let Some(p) = self.types.payload(t, i) {
                let (more, req) = self.properties(p, depth)?;
                props.extend(more);
                required.extend(req);
            }
            cases.push(J::Obj(vec![
                ("type", J::Str("object".to_owned())),
                ("properties", J::Map(props)),
                (
                    "required",
                    J::Arr(required.into_iter().map(J::Str).collect()),
                ),
                ("additionalProperties", J::Raw("false".to_owned())),
            ]));
        }
        Ok(J::Obj(vec![("oneOf", J::Arr(cases))]))
    }

    /// A record's properties and required names.
    fn properties(&mut self, t: TypeId, depth: usize) -> Result<Props, SchemaError> {
        let Ty::Record(fields) = self.types.get(t).clone() else {
            return Err(SchemaError::NotSchemaable("not a record".to_owned()));
        };
        let meta: Vec<FieldMeta> = self
            .types
            .field_meta(t)
            .map(<[FieldMeta]>::to_vec)
            .unwrap_or_default();
        let mut props = Vec::with_capacity(fields.len());
        let mut required = Vec::new();
        for (i, f) in fields.iter().enumerate() {
            let (inner, absent) = match self.types.get(f.ty) {
                Ty::Option(inner) => (*inner, true),
                _ => (f.ty, f.optional),
            };
            if !absent && !f.optional {
                required.push(f.name.to_string());
            }
            let mut schema = self.schema(inner, depth)?;
            if let Some(m) = meta.get(i) {
                refine(&mut schema, m);
            }
            self.grow(f.name.len())?;
            props.push((f.name.to_string(), schema));
        }
        Ok((props, required))
    }
}

/// Adds a field's description and refinements to its schema.
pub(super) fn refine(schema: &mut J, m: &FieldMeta) {
    let J::Obj(pairs) = schema else {
        return;
    };
    if let Some(d) = &m.description {
        // A `Quote` already has its fixed sentence: the field's own description follows it.
        match pairs.iter_mut().find(|(k, _)| *k == "description") {
            Some((_, J::Str(fixed))) => {
                fixed.push(' ');
                fixed.push_str(d);
            }
            _ => pairs.push(("description", J::Str(d.clone()))),
        }
    }
    if let Some((min, max)) = m.len {
        pairs.push(("minItems", J::Raw(min.to_string())));
        pairs.push(("maxItems", J::Raw(max.to_string())));
    }
    if let Some((min, max)) = &m.range {
        pairs.push(("minimum", J::Raw(min.clone())));
        pairs.push(("maximum", J::Raw(max.clone())));
    }
    if let Some(p) = &m.pattern {
        pairs.retain(|(k, _)| *k != "pattern");
        pairs.push(("pattern", J::Str(p.clone())));
    }
    if let Some(e) = &m.example {
        pairs.push(("examples", J::Arr(vec![J::Raw(e.clone())])));
    }
}

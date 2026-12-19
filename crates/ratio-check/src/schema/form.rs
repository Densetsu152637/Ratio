//! The canonical form of a type, written for its digest.

use std::collections::HashMap;

use crate::types::{Ty, TypeId, Types};

use super::{MAX_SCHEMA_BYTES, MAX_SCHEMA_DEPTH, SchemaError, json_string};

pub(super) struct FormWriter<'t> {
    pub(super) types: &'t mut Types,
    pub(super) out: String,
    /// The enums met, in order.
    pub(super) enums: Vec<TypeId>,
    pub(super) index: HashMap<TypeId, usize>,
}

impl FormWriter<'_> {
    fn push(&mut self, s: &str) -> Result<(), SchemaError> {
        self.out.push_str(s);
        if self.out.len() > MAX_SCHEMA_BYTES || !self.types.burn() {
            return Err(SchemaError::TooLarge);
        }
        Ok(())
    }

    pub(super) fn form(&mut self, t: TypeId, depth: usize) -> Result<(), SchemaError> {
        if depth > MAX_SCHEMA_DEPTH {
            return Err(SchemaError::TooLarge);
        }
        let d = depth + 1;
        match self.types.get(t).clone() {
            Ty::Unit => self.push("unit"),
            Ty::Bool => self.push("bool"),
            Ty::Int => self.push("int"),
            Ty::Float => self.push("float"),
            Ty::Duration => self.push("duration"),
            Ty::Money => self.push("money"),
            Ty::Str => self.push("str"),
            Ty::UserText => self.push("user_text"),
            Ty::Brief => self.push("brief"),
            Ty::UntrustedStr => self.push("untrusted(str)"),
            Ty::Json => self.push("json"),
            Ty::Quote => self.push("quote"),
            Ty::Verified => self.push("verified"),
            Ty::Untrusted(a) => self.wrap("untrusted(", a, d),
            Ty::Secret(a) => self.wrap("secret(", a, d),
            Ty::Computed(a) => self.wrap("computed(", a, d),
            Ty::Option(a) => self.wrap("opt(", a, d),
            Ty::List(a) => self.wrap("list(", a, d),
            Ty::Map(k, v) => {
                self.push("map(")?;
                self.form(k, d)?;
                self.push(",")?;
                self.form(v, d)?;
                self.push(")")
            }
            Ty::Tuple(ts) => {
                self.push("tuple(")?;
                for (i, x) in ts.iter().enumerate() {
                    if i > 0 {
                        self.push(",")?;
                    }
                    self.form(*x, d)?;
                }
                self.push(")")
            }
            Ty::Record(fields) => {
                self.push("record(")?;
                for (i, f) in fields.iter().enumerate() {
                    if i > 0 {
                        self.push(",")?;
                    }
                    let mut name = String::new();
                    json_string(&f.name, &mut name);
                    self.push(&name)?;
                    self.push(if f.optional { "?:" } else { ":" })?;
                    self.form(f.ty, d)?;
                }
                self.push(")")
            }
            Ty::Enum(..) => {
                let n = if let Some(n) = self.index.get(&t) {
                    *n
                } else {
                    let n = self.enums.len();
                    self.enums.push(t);
                    self.index.insert(t, n);
                    n
                };
                self.push(&format!("#{n}"))
            }
            _ => {
                let shown = self.types.display(t);
                Err(SchemaError::NotSchemaable(format!(
                    "`{shown}` has no digest"
                )))
            }
        }
    }

    fn wrap(&mut self, open: &str, inner: TypeId, depth: usize) -> Result<(), SchemaError> {
        self.push(open)?;
        self.form(inner, depth)?;
        self.push(")")
    }

    pub(super) fn def(&mut self, e: TypeId) -> Result<(), SchemaError> {
        let Some(id) = self.types.as_enum(e) else {
            return Err(SchemaError::NotSchemaable("not an enum".to_owned()));
        };
        let def = self.types.enum_def(id).clone();
        let mut name = String::new();
        json_string(&def.name, &mut name);
        self.push(&name)?;
        self.push("{")?;
        for (i, v) in def.variants.iter().enumerate() {
            if i > 0 {
                self.push(",")?;
            }
            let mut vname = String::new();
            json_string(&v.name, &mut vname);
            self.push(&vname)?;
            if let Some(p) = self.types.payload(e, i) {
                self.push(":")?;
                self.form(p, 1)?;
            }
        }
        self.push("}")
    }
}

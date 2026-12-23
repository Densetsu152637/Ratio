//! Type digests at run time (chapter 03, "Types are schemas"): `sha256` over the canonical
//! form of a type, written from the IR's types in the checker's format (`ratio_check::schema`,
//! "Type digests"): `ratio-type-1;`, the type's form, then `;#n=` and the definition of each
//! enum met, numbered in the order first met. The form keeps the labels (`Str` and
//! `Untrusted<Str>` differ) and leaves out descriptions and refinements, so a digest keys the
//! **structure** of values: `cached` and `once` entries and package state are keyed by it.
//!
//! The work is bounded: the form is at most [`MAX_FORM_BYTES`], nesting at most
//! [`MAX_FORM_DEPTH`], and each type's digest is computed once per program
//! ([`crate::Prepared`] keeps them).

use std::collections::HashMap;
use std::fmt::Write as _;

use ratio_ir::Type;

use crate::prepare::Prepared;

/// The longest canonical form written.
pub(crate) const MAX_FORM_BYTES: usize = 64 * 1024;
/// The deepest nesting written.
const MAX_FORM_DEPTH: usize = 256;

/// Type parameters bound while walking a generic enum's payload.
type Env = Vec<(String, u32)>;

struct Form<'p> {
    p: &'p Prepared,
    out: String,
    /// The enum instances met, in order: the enum and its resolved arguments.
    enums: Vec<(u32, Vec<u32>)>,
    index: HashMap<(u32, Vec<u32>), usize>,
}

fn resolve(p: &Prepared, mut ty: u32, env: &Env) -> Option<u32> {
    for _ in 0..64 {
        match p.types.get(ty as usize)? {
            Type::Param(name) => ty = env.iter().find(|(n, _)| n == name)?.1,
            _ => return Some(ty),
        }
    }
    None
}

impl Form<'_> {
    fn push(&mut self, s: &str) -> Option<()> {
        self.out.push_str(s);
        (self.out.len() <= MAX_FORM_BYTES).then_some(())
    }

    fn name(&mut self, s: &str) -> Option<()> {
        let mut q = String::new();
        crate::json::quote(s, &mut q);
        self.push(&q)
    }

    fn form(&mut self, ty: u32, env: &Env, depth: usize) -> Option<()> {
        if depth > MAX_FORM_DEPTH {
            return None;
        }
        let d = depth + 1;
        let ty = resolve(self.p, ty, env)?;
        match self.p.types.get(ty as usize)?.clone() {
            Type::Unit => self.push("unit"),
            Type::Bool => self.push("bool"),
            Type::Int => self.push("int"),
            Type::Float => self.push("float"),
            Type::Duration => self.push("duration"),
            Type::Money => self.push("money"),
            Type::Str => self.push("str"),
            Type::UserText => self.push("user_text"),
            Type::Brief => self.push("brief"),
            Type::UntrustedStr => self.push("untrusted(str)"),
            Type::Json => self.push("json"),
            Type::Quote => self.push("quote"),
            Type::Computed(a) => self.wrap("computed(", a, env, d),
            Type::Untrusted(a) => self.wrap("untrusted(", a, env, d),
            Type::Secret(a) => self.wrap("secret(", a, env, d),
            Type::Option(a) => self.wrap("opt(", a, env, d),
            Type::List(a) => self.wrap("list(", a, env, d),
            Type::Map(k, v) => {
                self.push("map(")?;
                self.form(k, env, d)?;
                self.push(",")?;
                self.form(v, env, d)?;
                self.push(")")
            }
            Type::Tuple(ts) => {
                self.push("tuple(")?;
                for (i, x) in ts.iter().enumerate() {
                    if i > 0 {
                        self.push(",")?;
                    }
                    self.form(*x, env, d)?;
                }
                self.push(")")
            }
            Type::Record(fields) => {
                self.push("record(")?;
                for (i, f) in fields.iter().enumerate() {
                    if i > 0 {
                        self.push(",")?;
                    }
                    self.name(&f.name)?;
                    self.push(if f.optional { "?:" } else { ":" })?;
                    self.form(f.ty, env, d)?;
                }
                self.push(")")
            }
            Type::Enum(e, args) => {
                let args: Vec<u32> = args
                    .iter()
                    .map(|a| resolve(self.p, *a, env))
                    .collect::<Option<_>>()?;
                let key = (e, args);
                let n = if let Some(n) = self.index.get(&key) {
                    *n
                } else {
                    let n = self.enums.len();
                    self.enums.push(key.clone());
                    self.index.insert(key, n);
                    n
                };
                self.push(&format!("#{n}"))
            }
            // Images (opaque attachments), functions, handles and prompts have no schema digest.
            _ => None,
        }
    }

    fn wrap(&mut self, open: &str, inner: u32, env: &Env, depth: usize) -> Option<()> {
        self.push(open)?;
        self.form(inner, env, depth)?;
        self.push(")")
    }

    fn def(&mut self, n: usize) -> Option<()> {
        let (e, args) = self.enums.get(n)?.clone();
        let en = self.p.enums.get(e as usize)?;
        let env: Env = en.params.iter().cloned().zip(args).collect();
        let name = en.name.to_string();
        let variants: Vec<(String, Option<u32>)> = en
            .variants
            .iter()
            .map(|v| (v.name.to_string(), v.payload_ty))
            .collect();
        self.name(&name)?;
        self.push("{")?;
        for (i, (vname, payload)) in variants.iter().enumerate() {
            if i > 0 {
                self.push(",")?;
            }
            self.name(vname)?;
            if let Some(t) = payload {
                self.push(":")?;
                self.form(*t, &env, 1)?;
            }
        }
        self.push("}")
    }
}

/// The canonical form of type `ty`, or `None` when it has none (not schema-able, too large or
/// too deep).
pub(crate) fn canonical_form(p: &Prepared, ty: u32) -> Option<String> {
    let mut f = Form {
        p,
        out: String::from("ratio-type-1;"),
        enums: Vec::new(),
        index: HashMap::new(),
    };
    f.form(ty, &Vec::new(), 0)?;
    let mut next = 0;
    while next < f.enums.len() {
        let _ = write!(f.out, ";#{next}=");
        f.def(next)?;
        next += 1;
    }
    (f.out.len() <= MAX_FORM_BYTES).then_some(f.out)
}

/// The type digest of `ty` (computed once per program), or `None` when it has none.
pub(crate) fn digest(p: &Prepared, ty: u32) -> Option<[u8; 32]> {
    let mut cache = p
        .digests
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(d) = cache.get(&ty) {
        return *d;
    }
    let d = canonical_form(p, ty).map(|f| ratio_check::sha256(f.as_bytes()));
    cache.insert(ty, d);
    d
}

/// Whether a value of type `ty` can hold trusted text (`Str`, `UserText`, `Brief`, a prompt, a
/// tool name, or a type this walk does not know: failing closed). Values read back from
/// somewhere the interpreter cannot authenticate (a replayed session-cache hit, state stored
/// under another type) are used only when every text position is already untrusted.
pub(crate) fn holds_trusted_text(p: &Prepared, ty: u32) -> bool {
    trusted_walk(p, ty, false)
}

/// As [`holds_trusted_text`], but `Json` and `Image` count as untrusted (chapter 03: they are
/// untrusted by construction), as for a model's `run_harness` arguments.
pub(crate) fn holds_trusted_text_in_arguments(p: &Prepared, ty: u32) -> bool {
    trusted_walk(p, ty, true)
}

fn trusted_walk(p: &Prepared, ty: u32, json_untrusted: bool) -> bool {
    fn walk(
        p: &Prepared,
        ty: u32,
        env: &Env,
        depth: usize,
        seen: &mut Vec<(u32, Vec<u32>)>,
        json_untrusted: bool,
    ) -> bool {
        if depth > MAX_FORM_DEPTH {
            return true;
        }
        let Some(ty) = resolve(p, ty, env) else {
            return true;
        };
        let Some(t) = p.types.get(ty as usize) else {
            return true;
        };
        let d = depth + 1;
        match t {
            Type::Unit
            | Type::Bool
            | Type::Int
            | Type::Float
            | Type::Duration
            | Type::Money
            | Type::Never
            | Type::UntrustedStr
            // A `Quote`'s text and label are untrusted, its numbers are not text.
            | Type::Quote
            | Type::Untrusted(_) => false,
            Type::Json | Type::Image if json_untrusted => false,
            Type::Secret(a) | Type::Option(a) | Type::List(a) => {
                walk(p, *a, env, d, seen, json_untrusted)
            }
            Type::Map(k, v) => {
                walk(p, *k, env, d, seen, json_untrusted)
                    || walk(p, *v, env, d, seen, json_untrusted)
            }
            Type::Tuple(ts) => ts.iter().any(|x| walk(p, *x, env, d, seen, json_untrusted)),
            Type::Record(fields) => fields
                .iter()
                .any(|f| walk(p, f.ty, env, d, seen, json_untrusted)),
            Type::Enum(e, args) => {
                let Some(args) = args
                    .iter()
                    .map(|a| resolve(p, *a, env))
                    .collect::<Option<Vec<u32>>>()
                else {
                    return true;
                };
                let key = (*e, args.clone());
                if seen.contains(&key) {
                    return false;
                }
                seen.push(key);
                let Some(en) = p.enums.get(*e as usize) else {
                    return true;
                };
                let env: Env = en.params.iter().cloned().zip(args).collect();
                en.variants
                    .iter()
                    .filter_map(|v| v.payload_ty)
                    .any(|t| walk(p, t, &env, d, seen, json_untrusted))
            }
            // Text, JSON (whose strings are whatever was written), prompts, tools, handles
            // and functions: trusted or unknown.
            _ => true,
        }
    }
    walk(p, ty, &Vec::new(), 0, &mut Vec::new(), json_untrusted)
}

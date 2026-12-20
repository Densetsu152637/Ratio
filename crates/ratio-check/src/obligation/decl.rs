//! Reading obligation declarations (RR6-O1): the effect kinds, the check and its pinned
//! arguments, and the hashes of the regions they protect.

use std::collections::{BTreeSet, HashMap};
use std::fmt::Write as _;

use ratio_names::ModuleId;
use ratio_syntax::Span;
use ratio_syntax::ast::{self, ExprKind, ItemKind, Lit, StrPart};

use crate::analysis::Effects;
use crate::check::{Checker, ItemSig};
use crate::diag::Code;
use crate::tables::{ItemRef, Origin, Res};
use crate::types::Ty;

/// The effect classes an obligation may name by a bare word.
const CLASSES: [(&str, Effects); 5] = [
    ("write", Effects::WRITE),
    ("command", Effects::COMMAND),
    ("network", Effects::NETWORK),
    ("delegate", Effects::DELEGATE),
    ("any_tool", Effects::ANY_TOOL),
];

/// One effect kind of an obligation.
#[derive(Clone, Debug)]
pub(super) enum Kind {
    /// A built-in, by its dotted path (`agents.spawn`).
    Builtin(ItemRef),
    /// An engine tool, by its name (`write_file`): every built-in that runs it.
    Tool(String),
    /// An effect class (`write`): every built-in that makes it.
    Class(Effects),
}

/// A checked obligation.
#[derive(Clone, Debug)]
pub(super) struct Ob {
    pub(super) kinds: Vec<Kind>,
    /// What the kinds may reach through a declaration of another package (for its summary).
    pub(super) classes: Effects,
    pub(super) tools: Vec<String>,
    pub(super) check: ItemRef,
    pub(super) check_name: String,
    /// The canonical form of each pinned argument.
    pub(super) args: Vec<String>,
    /// The roles a kind names (`write_file(path: file, content: change)`): for each such kind,
    /// each parameter's name with the index of the pinned argument it must be.
    pub(super) roles: Vec<(Kind, Vec<(String, usize)>)>,
    /// The canonical text: what the obligation's guarantee is keyed by.
    pub(super) text: String,
}

/// The canonical form of a pinned argument: a name, a field path of one, or a literal; `None`
/// for any other expression.
pub(super) fn canon_arg(e: &ast::Expr) -> Option<String> {
    match &e.kind {
        ExprKind::Paren(inner) => canon_arg(inner),
        ExprKind::Name(id) => Some(id.name.clone()),
        ExprKind::Member {
            object,
            name,
            optional: false,
        } => Some(format!("{}.{}", canon_arg(object)?, name.name)),
        ExprKind::Lit(Lit::Int(n)) => Some(n.to_string()),
        ExprKind::Lit(Lit::Bool(b)) => Some(b.to_string()),
        ExprKind::Lit(Lit::None) => Some("none".to_owned()),
        ExprKind::Lit(Lit::Str(s)) => {
            let mut text = String::new();
            for part in &s.parts {
                match part {
                    StrPart::Text(t) => text.push_str(t),
                    StrPart::Interp { .. } => return None,
                }
            }
            Some(format!("{text:?}"))
        }
        _ => None,
    }
}

/// The pinned arguments of an obligation in canonical form (`C0061` for one that is not a name,
/// a field of one or a literal).
fn pinned_args(decl: &ast::ObligationDecl, problems: &mut Vec<(Span, String)>) -> Vec<String> {
    let mut args = Vec::new();
    for a in &decl.args {
        match (&a.name, canon_arg(&a.value)) {
            (None, Some(c)) => args.push(c),
            _ => problems.push((
                a.value.span,
                "a pinned argument is positional and is a name, a field of one (`edit.path`)                  or a literal without interpolations"
                    .to_owned(),
            )),
        }
    }
    args
}

/// What [`Checker::read_kinds`] read from an obligation's kinds.
struct KindsRead<'a> {
    kinds: Vec<Kind>,
    classes: Effects,
    tools: Vec<String>,
    written: BTreeSet<String>,
    named_roles: Vec<(Kind, &'a [ast::Arg], String)>,
}

/// The leftmost name of a pinned argument, with the expression that writes it.
pub(super) fn root_name(e: &ast::Expr) -> Option<&ast::Expr> {
    match &e.kind {
        ExprKind::Paren(inner) => root_name(inner),
        ExprKind::Name(_) => Some(e),
        ExprKind::Member { object, .. } => root_name(object),
        _ => None,
    }
}

impl Checker<'_> {
    /// The obligations of module `m`, checked (`C0061` for a malformed one, which is then not
    /// enforced: the package is refused anyway).
    pub(super) fn read_obligations(&mut self, m: ModuleId) -> Vec<Ob> {
        let module = &self.loaded.modules[m.0].ast;
        let mut out = Vec::new();
        for item in &module.items {
            if let ItemKind::Obligation(decl) = &item.kind {
                let mut problems: Vec<(Span, String)> = Vec::new();
                if item.public || !item.attrs.is_empty() {
                    problems.push((
                        item.span,
                        "an obligation takes no `pub` and no attributes".to_owned(),
                    ));
                }
                let ob = self.read_obligation(m, item.span, decl, &mut problems);
                let ok = problems.is_empty();
                for (span, message) in problems {
                    self.report(Origin::Module(m), Code::ObligationDecl, span, message);
                }
                if ok && let Some(ob) = ob {
                    out.push(ob);
                }
            }
        }
        out
    }

    fn read_obligation(
        &mut self,
        m: ModuleId,
        span: Span,
        decl: &ast::ObligationDecl,
        problems: &mut Vec<(Span, String)>,
    ) -> Option<Ob> {
        let mut read = self.read_kinds(span, decl, problems);
        let check_name = decl.check.name.clone();
        let module = &self.loaded.modules[m.0].ast;
        let index = module.items.iter().position(|i| {
            matches!(&i.kind, ItemKind::Fn(d) if d.name.name == check_name)
                || matches!(&i.kind, ItemKind::Harness(d) if d.name.name == check_name)
        });
        let Some(index) = index else {
            problems.push((
                decl.check.span,
                format!("`{check_name}` names no function or harness of this module"),
            ));
            return None;
        };
        let check = ItemRef {
            origin: Origin::Module(m),
            index,
        };
        self.check_signature(check, decl, problems);
        if decl.dominates && !has_attr(&module.items[index], "invariant") {
            problems.push((
                decl.check.span,
                format!("`dominates` names an `@invariant` function, and `{check_name}` is none"),
            ));
        }
        let args = pinned_args(decl, problems);
        let roles = self.read_roles(&read.named_roles, &args, problems, &mut read.written);
        self.check_default_order(decl, &read.kinds, &args, problems);
        let form = if decl.dominates {
            "dominates"
        } else {
            "before"
        };
        let kinds_text: Vec<String> = read.written.into_iter().collect();
        let text = format!(
            "{form}({}) requires {check_name}({})",
            kinds_text.join(", "),
            args.join(", ")
        );
        read.tools.sort();
        read.tools.dedup();
        Some(Ob {
            kinds: read.kinds,
            classes: read.classes,
            tools: read.tools,
            check,
            check_name,
            args,
            roles,
            text,
        })
    }

    /// The effect kinds an obligation names, resolved (`C0061` for one that is no effect kind).
    fn read_kinds<'a>(
        &self,
        span: Span,
        decl: &'a ast::ObligationDecl,
        problems: &mut Vec<(Span, String)>,
    ) -> KindsRead<'a> {
        let mut read = KindsRead {
            kinds: Vec::new(),
            classes: Effects::NONE,
            tools: Vec::new(),
            written: BTreeSet::new(),
            named_roles: Vec::new(),
        };
        for (i, path) in decl.kinds.iter().enumerate() {
            let text: Vec<&str> = path.iter().map(|p| p.name.as_str()).collect();
            let text = text.join(".");
            let at = path.first().map_or(span, |p| p.span);
            match self.effect_kind(path) {
                Some((kind, class, tool)) => {
                    read.classes = read.classes.union(class);
                    read.tools.extend(tool);
                    if let Some(Some(role)) = decl.roles.get(i) {
                        read.named_roles
                            .push((kind.clone(), role.as_slice(), text.clone()));
                    } else {
                        read.written.insert(text);
                    }
                    read.kinds.push(kind);
                }
                None => problems.push((
                    at,
                    format!(
                        "`{text}` is no effect kind: write an effectful built-in's path                          (`agents.spawn`), an engine tool's name (`write_file`) or an effect                          class (`write`, `command`, `network`, `delegate`, `any_tool`)"
                    ),
                )),
            }
        }
        read
    }

    /// The check's signature against the obligation: it returns `Bool` and takes the pinned
    /// arguments.
    fn check_signature(
        &self,
        check: ItemRef,
        decl: &ast::ObligationDecl,
        problems: &mut Vec<(Span, String)>,
    ) {
        let check_name = &decl.check.name;
        let ItemSig::Fn(sig) = self.sig(check) else {
            return;
        };
        if !matches!(self.types.get(sig.ret), Ty::Bool) {
            problems.push((
                decl.check.span,
                format!(
                    "the check `{check_name}` must return `Bool`, the result that gates each                      effect"
                ),
            ));
        }
        if sig.params.len() != decl.args.len() {
            problems.push((
                decl.check.span,
                format!(
                    "the obligation pins {} argument(s), but `{check_name}` takes {}",
                    decl.args.len(),
                    sig.params.len()
                ),
            ));
        }
    }

    /// The roles of the kinds that name them, checked (`C0061`): a kind with roles is one
    /// built-in or one engine tool, each role is a named parameter of it, and each value is one of
    /// the pinned arguments. Each kind's text, with its roles sorted by name, goes into
    /// `written` (so the roles are in the obligation's key and hash).
    fn read_roles(
        &self,
        named: &[(Kind, &[ast::Arg], String)],
        args: &[String],
        problems: &mut Vec<(Span, String)>,
        written: &mut BTreeSet<String>,
    ) -> Vec<(Kind, Vec<(String, usize)>)> {
        let mut out = Vec::new();
        for (kind, role, text) in named {
            let params = self.kind_params(kind);
            let mut pairs: Vec<(String, usize)> = Vec::new();
            for a in *role {
                let Some(name) = &a.name else {
                    problems.push((
                        a.value.span,
                        "a role is written `parameter: pinned argument`".to_owned(),
                    ));
                    continue;
                };
                let Some(params) = &params else {
                    problems.push((
                        name.span,
                        format!(
                            "`{text}` names roles, so it must be one built-in or one engine tool"
                        ),
                    ));
                    continue;
                };
                if !params.contains(&name.name) {
                    problems.push((
                        name.span,
                        format!("`{}` is no parameter of `{text}`", name.name),
                    ));
                    continue;
                }
                if !self.kind_deciding(kind).contains(&name.name) {
                    problems.push((
                        name.span,
                        format!(
                            "`{}` does not decide what `{text}` does, so it can take no role",
                            name.name
                        ),
                    ));
                    continue;
                }
                let canon = canon_arg(&a.value);
                match canon.and_then(|c| args.iter().position(|p| *p == c)) {
                    Some(pin) => pairs.push((name.name.clone(), pin)),
                    None => problems.push((
                        a.value.span,
                        "a role's value is one of the obligation's pinned arguments".to_owned(),
                    )),
                }
            }
            pairs.sort();
            let shown: Vec<String> = pairs
                .iter()
                .map(|(n, pin)| format!("{n}: {}", args.get(*pin).cloned().unwrap_or_default()))
                .collect();
            written.insert(format!("{text}({})", shown.join(", ")));
            out.push((kind.clone(), pairs));
        }
        out
    }

    /// A kind with no roles takes the pinned arguments in order onto its deciding parameters,
    /// so a built-in or tool kind without roles must have as many deciding parameters as the
    /// obligation pins (N5, `C0061`); otherwise its roles must be named.
    fn check_default_order(
        &self,
        decl: &ast::ObligationDecl,
        kinds: &[Kind],
        args: &[String],
        problems: &mut Vec<(Span, String)>,
    ) {
        if kinds.len() != decl.kinds.len() {
            // A kind failed to resolve and is reported already.
            return;
        }
        for (i, (kind, path)) in kinds.iter().zip(&decl.kinds).enumerate() {
            if matches!(decl.roles.get(i), Some(Some(_))) || matches!(kind, Kind::Class(_)) {
                continue;
            }
            for r in self.kind_builtins(kind) {
                let deciding = self.counted_mask(r).iter().filter(|d| **d).count();
                if deciding != args.len() {
                    let text: Vec<&str> = path.iter().map(|p| p.name.as_str()).collect();
                    problems.push((
                        path.first().map_or(decl.check.span, |p| p.span),
                        format!(
                            "`{}` has {deciding} deciding parameter(s) and the obligation pins {}: \
                             name the roles (`{}(parameter: pinned, …)`)",
                            text.join("."),
                            args.len(),
                            text.join(".")
                        ),
                    ));
                    break;
                }
            }
        }
    }

    /// The built-ins a kind names: the built-in, or every built-in that runs the tool.
    fn kind_builtins(&self, kind: &Kind) -> Vec<ItemRef> {
        match kind {
            Kind::Builtin(r) => vec![*r],
            Kind::Tool(t) => {
                let mut out = Vec::new();
                for s in 0..self.std.len() {
                    for index in 0..self.std[s].module.items.len() {
                        let r = ItemRef {
                            origin: Origin::Std(s),
                            index,
                        };
                        if let ItemSig::Fn(sig) = self.sig(r)
                            && sig.traits.tools.contains(t)
                        {
                            out.push(r);
                        }
                    }
                }
                out
            }
            Kind::Class(_) => Vec::new(),
        }
    }

    /// The parameter names that decide what every built-in of a kind does.
    fn kind_deciding(&self, kind: &Kind) -> Vec<String> {
        let mut common: Option<Vec<String>> = None;
        for r in self.kind_builtins(kind) {
            let ItemSig::Fn(sig) = self.sig(r) else {
                continue;
            };
            let mask = self.deciding_mask(r);
            let these: Vec<String> = sig
                .params
                .iter()
                .zip(&mask)
                .filter(|(_, d)| **d)
                .map(|(p, _)| p.name.clone())
                .collect();
            common = Some(match common {
                None => these,
                Some(c) => c.into_iter().filter(|n| these.contains(n)).collect(),
            });
        }
        common.unwrap_or_default()
    }

    /// The parameter names every built-in of a kind takes: of the built-in, or of every
    /// built-in that runs the tool; `None` for an effect class.
    fn kind_params(&self, kind: &Kind) -> Option<Vec<String>> {
        let names = |r: ItemRef| match self.sig(r) {
            ItemSig::Fn(sig) => sig.params.iter().map(|p| p.name.clone()).collect(),
            _ => Vec::new(),
        };
        match kind {
            Kind::Builtin(r) => Some(names(*r)),
            Kind::Tool(t) => {
                let mut common: Option<Vec<String>> = None;
                for s in 0..self.std.len() {
                    for index in 0..self.std[s].module.items.len() {
                        let r = ItemRef {
                            origin: Origin::Std(s),
                            index,
                        };
                        if let ItemSig::Fn(sig) = self.sig(r)
                            && sig.traits.tools.contains(t)
                        {
                            let these = names(r);
                            common = Some(match common {
                                None => these,
                                Some(c) => c.into_iter().filter(|n| these.contains(n)).collect(),
                            });
                        }
                    }
                }
                common
            }
            Kind::Class(_) => None,
        }
    }

    /// An effect kind as written: what it is, its effect class, and the tools it runs.
    fn effect_kind(&self, path: &[ast::Ident]) -> Option<(Kind, Effects, Vec<String>)> {
        match path {
            [word] => {
                if let Some((_, class)) = CLASSES.iter().find(|(n, _)| *n == word.name) {
                    return Some((Kind::Class(*class), *class, Vec::new()));
                }
                let mut class = Effects::NONE;
                let mut found = false;
                for s in 0..self.std.len() {
                    for index in 0..self.std[s].module.items.len() {
                        let r = ItemRef {
                            origin: Origin::Std(s),
                            index,
                        };
                        if let ItemSig::Fn(sig) = self.sig(r)
                            && sig.traits.tools.contains(&word.name)
                        {
                            found = true;
                            class = class.union(sig.traits.effects);
                        }
                    }
                }
                found.then(|| {
                    (
                        Kind::Tool(word.name.clone()),
                        class,
                        vec![word.name.clone()],
                    )
                })
            }
            [module, name] => {
                let s = self.std.iter().position(|s| s.name == module.name)?;
                let index = *self.std[s].scope.get(&name.name)?;
                let r = ItemRef {
                    origin: Origin::Std(s),
                    index,
                };
                let ItemSig::Fn(sig) = self.sig(r) else {
                    return None;
                };
                if sig.traits.effects.is_empty() {
                    return None;
                }
                Some((
                    Kind::Builtin(r),
                    sig.traits.effects,
                    sig.traits.tools.clone(),
                ))
            }
            _ => None,
        }
    }

    /// The declarations of the package each declaration of module `m` names directly (the call
    /// graph restricted to one package), by item.
    pub(super) fn package_refs(
        &self,
        modules: &[ModuleId],
    ) -> HashMap<(ModuleId, usize), Vec<(ModuleId, usize)>> {
        let mut out: HashMap<(ModuleId, usize), Vec<(ModuleId, usize)>> = HashMap::new();
        for &m in modules {
            let mut starts: Vec<(usize, usize, usize)> = self.loaded.modules[m.0]
                .ast
                .items
                .iter()
                .enumerate()
                .map(|(i, it)| (it.span.start, it.span.end, i))
                .collect();
            starts.sort_unstable();
            let mut named: Vec<(usize, ItemRef)> = self.tables[m.0]
                .res
                .iter()
                .filter_map(|(k, r)| match r {
                    Res::Item(r) => Some((k.start, *r)),
                    _ => None,
                })
                .collect();
            named.sort_unstable_by_key(|(s, r)| (*s, r.index));
            for (at, r) in named {
                let Origin::Module(other) = r.origin else {
                    continue;
                };
                if !modules.contains(&other) {
                    continue;
                }
                let i = starts.partition_point(|(s, _, _)| *s <= at);
                if let Some(&(_, end, item)) = i.checked_sub(1).and_then(|i| starts.get(i))
                    && at < end
                {
                    out.entry((m, item)).or_default().push((other, r.index));
                }
            }
        }
        out
    }

    /// The hash of the region of item `index` of module `m`: its span-free tree and every
    /// declaration of its package it reaches, each with its module's path.
    pub(super) fn region_hash(
        &self,
        refs: &HashMap<(ModuleId, usize), Vec<(ModuleId, usize)>>,
        m: ModuleId,
        index: usize,
    ) -> [u8; 32] {
        let mut stack = vec![(m, index)];
        let mut visited = std::collections::HashSet::new();
        // By text, not by index, so adding an unrelated item does not move a region's hash.
        let mut parts: BTreeSet<(String, String)> = BTreeSet::new();
        while let Some((mm, i)) = stack.pop() {
            if !visited.insert((mm, i)) {
                continue;
            }
            let item = &self.loaded.modules[mm.0].ast.items[i];
            let one = ast::Module {
                meta: None,
                items: vec![item.clone()],
                span: item.span,
            };
            parts.insert((
                self.loaded.modules[mm.0].path.to_string(),
                ratio_syntax::dump(&one),
            ));
            if let Some(next) = refs.get(&(mm, i)) {
                stack.extend(next.iter().copied());
            }
        }
        let mut text = String::new();
        for (path, dump) in parts {
            let _ = writeln!(text, "region {path:?} {dump}");
        }
        crate::sha256::sha256(text.as_bytes())
    }
}

/// Whether `item` carries `@name`.
pub(super) fn has_attr(item: &ast::Item, name: &str) -> bool {
    item.attrs.iter().any(|a| a.name.name == name)
}

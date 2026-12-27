//! The rules. Two passes over a module: one gathers what the rules need to know about the whole
//! file (every name mentioned, which locals are assigned, where the parameters are), the second
//! finds the patterns. Rules are told apart by their code; levels and suppression are applied
//! afterwards (see `lib.rs`).

mod decisions;
mod entry;
mod gates;
mod respawn;

use std::collections::{HashMap, HashSet};

use ratio_check::{Checked, Key, LocalId, ModuleTable, Res, Ty};
use ratio_syntax::Span;
use ratio_syntax::ast::{
    AssignOp, Attribute, BinaryOp, Block, Catch, Condition, Else, Expr, ExprKind, FieldInit, Ident,
    ImportPath, Item, ItemKind, Lit, Module, Param, Pattern, PatternKind, Stmt, StmtKind, Type,
    TypeKind, UnaryOp,
};

use crate::fix::{Applicability, Edit, Fix};
use crate::visit::{self, Visit};

/// The work a file may cost: nodes visited. Far above any real file (the largest is 256 KiB).
pub(crate) const MAX_WORK: u64 = 4_000_000;

/// A finding before levels and suppression.
#[derive(Debug)]
pub(crate) struct Raw {
    pub code: &'static str,
    pub span: Span,
    pub message: String,
    pub fix: Option<Fix>,
    /// The top-level item it was found in.
    pub item: Option<usize>,
}

/// What the rules know about the module and the package around it.
pub(crate) struct Input<'a> {
    pub source: &'a str,
    pub module: &'a Module,
    pub table: Option<&'a ModuleTable>,
    pub checked: &'a Checked,
    pub max_depth: usize,
}

/// What the first pass learns about the file.
#[derive(Default)]
struct Facts {
    /// Every name the file mentions as a use (names, type heads, variant heads, patterns, and the
    /// member names of method calls and method stages, which may resolve to a function in scope).
    idents: HashSet<String>,
    /// Targets of plain assignments to a bare name: writes that do not read.
    write_only: HashSet<Key>,
    /// The root name of every assignment target.
    assigned_roots: Vec<Span>,
    /// Spans of parameters (functions, harnesses, prompts, function expressions).
    params: Vec<Span>,
    /// Spans of closure parameter patterns.
    closure_params: Vec<Span>,
}

struct Collect {
    facts: Facts,
    work: u64,
}

fn root_name(mut e: &Expr) -> Option<&Expr> {
    loop {
        match &e.kind {
            ExprKind::Member { object, .. } | ExprKind::Index { object, .. } => e = object.as_ref(),
            ExprKind::Name(_) => return Some(e),
            _ => return None,
        }
    }
}

impl Visit for Collect {
    fn expr(&mut self, e: &Expr) -> bool {
        self.work += 1;
        if self.work > MAX_WORK {
            return false;
        }
        match &e.kind {
            ExprKind::Name(id) => {
                self.facts.idents.insert(id.name.clone());
            }
            ExprKind::Variant { path, .. } => {
                if let Some(first) = path.first() {
                    self.facts.idents.insert(first.name.clone());
                }
            }
            ExprKind::Closure { params, .. } => {
                for p in params {
                    self.facts.closure_params.push(p.pattern.span);
                }
            }
            // `x.f(a)` and the stage `x |> .f(a)` may call a function `f` in scope (chapter 03).
            // Counting the name whether or not it resolves there can only hide a finding.
            ExprKind::Call { callee, .. } => {
                if let ExprKind::Member { name, .. } = &callee.kind {
                    self.facts.idents.insert(name.name.clone());
                }
            }
            ExprKind::Member { object, name, .. } if matches!(object.kind, ExprKind::Receiver) => {
                self.facts.idents.insert(name.name.clone());
            }
            _ => {}
        }
        true
    }

    fn ty(&mut self, t: &Type) {
        if let TypeKind::Named { path, .. } = &t.kind
            && let Some(first) = path.first()
        {
            self.facts.idents.insert(first.name.clone());
        }
    }

    fn pattern(&mut self, p: &Pattern) {
        match &p.kind {
            PatternKind::Name(id) => {
                self.facts.idents.insert(id.name.clone());
            }
            PatternKind::Variant { path, .. } => {
                if let Some(first) = path.first() {
                    self.facts.idents.insert(first.name.clone());
                }
            }
            _ => {}
        }
    }

    fn param(&mut self, p: &Param) {
        self.facts.params.push(p.span);
    }

    fn field_init(&mut self, f: &FieldInit) {
        if let FieldInit::Shorthand(id) = f {
            self.facts.idents.insert(id.name.clone());
        }
    }

    fn stmt(&mut self, s: &Stmt) {
        if let StmtKind::Assign { target, op, .. } = &s.kind
            && let Some(root) = root_name(target)
        {
            self.facts.assigned_roots.push(root.span);
            if matches!(op, AssignOp::Set) && matches!(target.kind, ExprKind::Name(_)) {
                self.facts.write_only.insert(Key::from(target.span));
            }
        }
    }
}

/// The rules' second pass.
struct Rules<'r, 'a> {
    input: &'r Input<'a>,
    facts: &'r Facts,
    uses: &'r HashMap<LocalId, u32>,
    assigned: &'r HashSet<LocalId>,
    out: Vec<Raw>,
    item: Option<usize>,
    depth: usize,
    work: u64,
    spent: bool,
    seen_reasons: HashSet<String>,
    seen_model_stated_gates: HashSet<Key>,
}

impl<'a> Rules<'_, 'a> {
    fn push(&mut self, code: &'static str, span: Span, message: String, fix: Option<Fix>) {
        self.out.push(Raw {
            code,
            span,
            message,
            fix,
            item: self.item,
        });
    }

    fn text(&self, span: Span) -> &'a str {
        let source: &'a str = self.input.source;
        source.get(span.start..span.end).unwrap_or("")
    }
}

fn contains(outer: Span, inner: Span) -> bool {
    outer.start <= inner.start && inner.end <= outer.end
}

fn snake_case(name: &str) -> bool {
    let body = name.trim_start_matches('_');
    body.chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

fn upper_camel(name: &str) -> bool {
    let body = name.trim_start_matches('_');
    body.chars().next().is_none_or(|c| c.is_ascii_uppercase()) && !body.contains('_')
}

fn jumps(e: &Expr) -> bool {
    matches!(
        e.kind,
        ExprKind::Return(_) | ExprKind::Break(_) | ExprKind::Continue | ExprKind::Raise(_)
    )
}

fn ends_in_jump(b: &Block) -> bool {
    matches!(b.stmts.last(), Some(Stmt { kind: StmtKind::Expr(e), .. }) if jumps(e))
}

fn empty_handler(e: &Expr) -> bool {
    matches!(&e.kind, ExprKind::Block(b) if b.stmts.is_empty())
}

fn bool_literal(e: &Expr) -> Option<bool> {
    match &e.kind {
        ExprKind::Lit(Lit::Bool(b)) => Some(*b),
        _ => None,
    }
}

fn primary(e: &Expr) -> bool {
    matches!(
        e.kind,
        ExprKind::Name(_)
            | ExprKind::Member { .. }
            | ExprKind::Call { .. }
            | ExprKind::Index { .. }
            | ExprKind::Paren(_)
            | ExprKind::Lit(_)
            | ExprKind::Unary {
                op: UnaryOp::Not,
                ..
            }
    )
}

/// Whether anything in `block` leaves the loop or the function (not looking into closures).
struct Exits(bool);

impl Visit for Exits {
    fn expr(&mut self, e: &Expr) -> bool {
        match &e.kind {
            ExprKind::Break(_)
            | ExprKind::Return(_)
            | ExprKind::Raise(_)
            | ExprKind::Propagate(_) => {
                self.0 = true;
                false
            }
            ExprKind::Closure { .. } | ExprKind::FnExpr { .. } => false,
            _ => !self.0,
        }
    }
}

/// What an import binds: its alias, or without a name list the last word of its name or its file
/// name, and each name of a list.
fn bound_names(import: &ratio_syntax::ast::Import) -> Vec<(String, Span)> {
    let mut bound: Vec<(String, Span)> = Vec::new();
    if let Some(alias) = &import.alias {
        bound.push((alias.name.clone(), alias.span));
    } else if import.names.is_none() {
        match &import.path {
            ImportPath::File(lit) => {
                if let Some(text) = ratio_names::plain_text(lit) {
                    let file = text.rsplit('/').next().unwrap_or(&text).to_owned();
                    let stem = file.strip_suffix(".ratio").unwrap_or(&file).to_owned();
                    bound.push((stem, lit.span));
                }
            }
            ImportPath::Source(name) => {
                if let Some(last) = name.parts.last().and_then(|p| p.last()) {
                    bound.push((last.name.clone(), name.span));
                }
            }
        }
    }
    bound.extend(
        import
            .names
            .iter()
            .flatten()
            .map(|n| (n.name.clone(), n.span)),
    );
    bound
}

fn names_of_allow(attr: &Attribute) -> Vec<(String, usize, Span)> {
    if attr.name.name != "allow" {
        return Vec::new();
    }
    let mut out = Vec::new();
    for (i, arg) in attr.args.iter().flatten().enumerate() {
        let name = match &arg.value.kind {
            ExprKind::Name(id) => Some(id.name.clone()),
            ExprKind::Lit(Lit::Str(s)) => ratio_names::plain_text(s),
            _ => None,
        };
        if let Some(name) = name {
            out.push((name, i, arg.value.span));
        }
    }
    out
}

/// The `@allow` names of an item: `(name, attribute index, argument index, argument span)`.
pub(crate) fn allows(item: &Item) -> Vec<(String, usize, usize, Span)> {
    let mut out = Vec::new();
    for (a, attr) in item.attrs.iter().enumerate() {
        for (name, i, span) in names_of_allow(attr) {
            out.push((name, a, i, span));
        }
    }
    out
}

/// A fix that removes argument `index` of an `@allow(...)`, or the whole attribute when it was
/// the only one.
pub(crate) fn remove_allow_arg(source: &str, attr: &Attribute, index: usize) -> Option<Fix> {
    let args = attr.args.as_ref()?;
    let (start, end) = if args.len() == 1 {
        let mut end = attr.span.end;
        let bytes = source.as_bytes();
        while matches!(bytes.get(end), Some(b' ' | b'\t')) {
            end += 1;
        }
        if bytes.get(end) == Some(&b'\r') && bytes.get(end + 1) == Some(&b'\n') {
            end += 2;
        } else if bytes.get(end) == Some(&b'\n') {
            end += 1;
        }
        (attr.span.start, end)
    } else if let (Some(this), Some(next)) = (args.get(index), args.get(index + 1)) {
        (this.value.span.start, next.value.span.start)
    } else {
        let prev = args.get(index.checked_sub(1)?)?;
        (prev.value.span.end, args.get(index)?.value.span.end)
    };
    Some(Fix {
        applicability: Applicability::Safe,
        edits: vec![Edit {
            start,
            end,
            replacement: String::new(),
        }],
    })
}

impl Rules<'_, '_> {
    fn model_stated_gate(&mut self, span: Span) {
        let key = Key::from(span);
        if self
            .input
            .table
            .is_some_and(|table| table.model_guard_spans.contains(&key))
            || !self.seen_model_stated_gates.insert(key)
        {
            return;
        }
        self.push(
            "W0201",
            span,
            "a model-stated value decides an acceptance gate. Route it through `think.formalise` or add `@allow(model_stated_gate)` with the reason in a nearby `///` comment"
                .to_owned(),
            None,
        );
    }

    /// `W0109` and `W0110`: how an item starts its agents, and how an entry starts its turn.
    fn agent_rules(&mut self, item: &Item) {
        for span in respawn::respawns(self.input, item) {
            self.push(
                "W0109",
                span,
                "this starts a second agent on the brief of a task that stopped unfinished: \
                 continue the first one with `agents.resume(report.task, …)`"
                    .to_owned(),
                None,
            );
        }
        if let Some(span) = entry::turn_not_appended(self.input, item, &mut self.work) {
            self.push(
                "W0110",
                span,
                "this entry takes the main conversation and never appends its turn: call \
                 `context.append_turn` or `context.append_task` before the first model call"
                    .to_owned(),
                None,
            );
        }
    }

    fn item_rules(&mut self, item: &Item) {
        match &item.kind {
            ItemKind::Import(import) => self.import(item, import),
            ItemKind::Fn(f) => {
                self.doc(item, &f.name, "function");
                self.naming(&f.name, "function", false);
                self.needless_return(&f.body);
                self.unused_item(item, &f.name, &[]);
                if !item.public {
                    self.unused_params(&f.params);
                }
                self.param_names(&f.params);
            }
            ItemKind::Harness(h) => {
                self.doc(item, &h.name, "harness");
                self.naming(&h.name, "harness", false);
                self.needless_return(&h.body);
                self.param_names(&h.params);
            }
            ItemKind::Prompt(p) => {
                self.doc(item, &p.name, "prompt");
                self.naming(&p.name, "prompt", false);
                self.unused_item(item, &p.name, &[]);
                self.param_names(&p.params);
            }
            ItemKind::Type(t) => {
                self.doc(item, &t.name, "type");
                self.naming(&t.name, "type", true);
                self.unused_item(item, &t.name, &[]);
            }
            ItemKind::Enum(e) => {
                self.doc(item, &e.name, "enum");
                self.naming(&e.name, "enum", true);
                let variants: Vec<&str> = e.variants.iter().map(|v| v.name.name.as_str()).collect();
                self.unused_item(item, &e.name, &variants);
                for v in &e.variants {
                    if v.fields.is_some() && !upper_camel(&v.name.name) {
                        let message = format!(
                            "the variant `{}` has a payload, so its name is `UpperCamel`",
                            v.name.name
                        );
                        self.push("W0001", v.name.span, message, None);
                    }
                }
            }
            ItemKind::Const(c) => self.unused_item(item, &c.name, &[]),
            ItemKind::State(_)
            | ItemKind::Test(_)
            | ItemKind::Protocol(_)
            | ItemKind::Slot(_)
            | ItemKind::Obligation(_) => {}
        }
    }

    fn doc(&mut self, item: &Item, name: &Ident, what: &str) {
        if item.public && item.docs.is_empty() {
            self.push(
                "W0002",
                name.span,
                format!(
                    "the `pub` {what} `{}` has no `///` documentation",
                    name.name
                ),
                None,
            );
        }
    }

    fn naming(&mut self, name: &Ident, what: &str, camel: bool) {
        let ok = if camel {
            upper_camel(&name.name)
        } else {
            snake_case(&name.name)
        };
        if !ok {
            let want = if camel { "UpperCamel" } else { "snake_case" };
            self.push(
                "W0001",
                name.span,
                format!("the {what} name `{}` should be `{want}`", name.name),
                None,
            );
        }
    }

    fn param_names(&mut self, params: &[Param]) {
        for p in params {
            self.naming(&p.name, "parameter", false);
        }
    }

    fn needless_return(&mut self, body: &Block) {
        if let Some(Stmt {
            kind: StmtKind::Expr(e),
            ..
        }) = body.stmts.last()
            && let ExprKind::Return(Some(inner)) = &e.kind
        {
            let replacement = self.text(inner.span).to_owned();
            let fix = Fix {
                applicability: Applicability::Safe,
                edits: vec![Edit {
                    start: e.span.start,
                    end: e.span.end,
                    replacement,
                }],
            };
            self.push(
                "W0003",
                e.span,
                "the last expression of a body is its value: drop the `return`".to_owned(),
                Some(fix),
            );
        }
    }

    fn unused_item(&mut self, item: &Item, name: &Ident, variants: &[&str]) {
        // Anything `pub`, and anything with an attribute besides `@allow` (an entry, a task, a
        // tool), is used from outside.
        // A `_` prefix says the item is unused on purpose.
        if item.public
            || item.attrs.iter().any(|a| a.name.name != "allow")
            || name.name == "main"
            || name.name.starts_with('_')
        {
            return;
        }
        let idents = &self.facts.idents;
        let used = idents.contains(&name.name) || variants.iter().any(|v| idents.contains(*v));
        if !used {
            self.push(
                "W0013",
                name.span,
                format!("`{}` is never used", name.name),
                None,
            );
        }
    }

    fn unused_params(&mut self, params: &[Param]) {
        let Some(table) = self.input.table else {
            return;
        };
        for p in params {
            if p.name.name.starts_with('_') {
                continue;
            }
            let found = table
                .locals
                .iter()
                .position(|l| l.name == p.name.name && contains(p.span, l.span));
            let Some(index) = found else { continue };
            let id = LocalId(u32::try_from(index).unwrap_or(u32::MAX));
            if self.uses.get(&id).copied().unwrap_or(0) == 0 {
                self.push(
                    "W0012",
                    p.name.span,
                    format!("the parameter `{}` is never read", p.name.name),
                    None,
                );
            }
        }
    }

    fn import(&mut self, item: &Item, import: &ratio_syntax::ast::Import) {
        // W0203: a plugin or user import with no version range.
        if let ImportPath::Source(name) = &import.path
            && let Some(source) = &name.source
            && matches!(source.name.as_str(), "plugin" | "user")
            && name.version.is_none()
        {
            self.push(
                "W0203",
                name.span,
                format!(
                    "the `{}:` import has no version range (`@\"^1\"`)",
                    source.name
                ),
                None,
            );
        }
        // W0010: what the import binds, and whether anything uses it.
        let bound = bound_names(import);
        let unused: Vec<&(String, Span)> = bound
            .iter()
            .filter(|(name, _)| !self.facts.idents.contains(name))
            .collect();
        if bound.is_empty() || unused.is_empty() {
            return;
        }
        if unused.len() == bound.len() {
            let fix = self.removal_fix(item);
            let names: Vec<&str> = bound.iter().map(|(n, _)| n.as_str()).collect();
            self.push(
                "W0010",
                item.span,
                format!("the import of `{}` is never used", names.join("`, `")),
                Some(fix),
            );
        } else {
            let found: Vec<(String, Span)> = unused.into_iter().cloned().collect();
            for (name, span) in found {
                self.push(
                    "W0010",
                    span,
                    format!("`{name}` is imported but never used"),
                    None,
                );
            }
        }
    }

    /// The fix that deletes an import item, its docs and attributes, and its line break.
    fn removal_fix(&self, item: &Item) -> Fix {
        let doc_starts = item.docs.iter().map(|doc| doc.span.start);
        let attr_starts = item.attrs.iter().map(|attr| attr.span.start);
        let start = doc_starts
            .chain(attr_starts)
            .fold(item.span.start, usize::min);
        let mut end = item.span.end;
        let bytes = self.input.source.as_bytes();
        while matches!(bytes.get(end), Some(b' ' | b'\t')) {
            end += 1;
        }
        if bytes.get(end) == Some(&b'\r') && bytes.get(end + 1) == Some(&b'\n') {
            end += 2;
        } else if bytes.get(end) == Some(&b'\n') {
            end += 1;
        }
        Fix {
            applicability: Applicability::Safe,
            edits: vec![Edit {
                start,
                end,
                replacement: String::new(),
            }],
        }
    }

    fn bool_compare(&mut self, e: &Expr, op: BinaryOp, other: &Expr, value: bool) {
        let is_bool = self
            .input
            .table
            .and_then(|t| t.type_at(other.span))
            .is_some_and(|t| matches!(self.input.checked.types.get(t), Ty::Bool));
        if !is_bool {
            return;
        }
        let negate = (op == BinaryOp::Eq) != value;
        let other_text = self.text(other.span);
        let replacement = if !negate {
            other_text.to_owned()
        } else if primary(other) {
            format!("not {other_text}")
        } else {
            format!("not ({other_text})")
        };
        let fix = Fix {
            applicability: Applicability::Safe,
            edits: vec![Edit {
                start: e.span.start,
                end: e.span.end,
                replacement: replacement.clone(),
            }],
        };
        self.push(
            "W0004",
            e.span,
            format!("a `Bool` compared with `{value}`: write `{replacement}`"),
            Some(fix),
        );
    }

    /// Whether `e` is a `Float` or a `Float?`: there `x != x` is the test for `NaN` (chapter 02).
    fn is_float(&self, e: &Expr) -> bool {
        let types = &self.input.checked.types;
        let Some(t) = self.input.table.and_then(|t| t.type_at(e.span)) else {
            return false;
        };
        match types.get(t) {
            Ty::Float => true,
            Ty::Option(inner) => matches!(types.get(*inner), Ty::Float),
            _ => false,
        }
    }

    fn inner_text(&self, b: &Block) -> &str {
        let t = self.text(b.span);
        t.strip_prefix('{')
            .and_then(|t| t.strip_suffix('}'))
            .unwrap_or(t)
            .trim()
    }

    /// `W0004` and the `W0103` of a name compared with itself.
    fn binary_rules(&mut self, e: &Expr, op: BinaryOp, lhs: &Expr, rhs: &Expr) {
        if matches!(op, BinaryOp::Eq | BinaryOp::Ne) {
            match (bool_literal(lhs), bool_literal(rhs)) {
                (None, Some(b)) => self.bool_compare(e, op, lhs, b),
                (Some(b), None) => self.bool_compare(e, op, rhs, b),
                _ => {}
            }
        }
        if matches!(
            op,
            BinaryOp::Eq | BinaryOp::Ne | BinaryOp::And | BinaryOp::Or
        ) && let (ExprKind::Name(a), ExprKind::Name(b)) = (&lhs.kind, &rhs.kind)
            && a.name == b.name
            && !(matches!(op, BinaryOp::Eq | BinaryOp::Ne) && self.is_float(lhs))
        {
            self.push(
                "W0103",
                e.span,
                format!("`{}` is compared with itself", a.name),
                None,
            );
        }
    }

    fn expr_rules(&mut self, e: &Expr) {
        match &e.kind {
            ExprKind::Binary { op, lhs, rhs } => self.binary_rules(e, *op, lhs, rhs),
            ExprKind::If { cond, then, else_ } => self.if_rules(cond, then, else_.as_deref()),
            ExprKind::While { cond, .. } => {
                if let Condition::Expr(c) = &**cond
                    && bool_literal(c) == Some(false)
                {
                    self.push(
                        "W0102",
                        c.span,
                        "the loop condition is always `false`".to_owned(),
                        None,
                    );
                }
            }
            ExprKind::Match { scrutinee, .. } => {
                if matches!(scrutinee.kind, ExprKind::Lit(_)) {
                    self.push(
                        "W0102",
                        scrutinee.span,
                        "this `match` is on a literal".to_owned(),
                        None,
                    );
                }
            }
            ExprKind::Try { catch, .. } => self.try_rules(e, catch),
            ExprKind::Loop(body) => {
                let mut exits = Exits(false);
                visit::walk_block(&mut exits, body, 0);
                if !exits.0 {
                    self.push(
                        "W0107",
                        e.span,
                        "this `loop` has no `break`, `return`, `raise` or `?`: it runs until the step limit"
                            .to_owned(),
                        None,
                    );
                }
            }
            ExprKind::Call { callee, args, .. } => self.reason(callee, args),
            _ => {}
        }
    }

    /// W0102 and W0103 on an `if`: a constant condition, two equal branches.
    fn if_rules(&mut self, cond: &Condition, then: &Block, else_: Option<&Else>) {
        if let Condition::Expr(c) = cond
            && let Some(b) = bool_literal(c)
        {
            self.push(
                "W0102",
                c.span,
                format!("the condition is always `{b}`"),
                None,
            );
        }
        if let Some(Else::Block(eb)) = else_
            && self.inner_text(then) == self.inner_text(eb)
        {
            self.push(
                "W0103",
                eb.span,
                "both branches of this `if` are the same".to_owned(),
                None,
            );
        }
    }

    /// W0105: a `catch` whose handlers are all empty.
    fn try_rules(&mut self, e: &Expr, catch: &Catch) {
        let empty = match catch {
            Catch::Arms(arms) => !arms.is_empty() && arms.iter().all(|a| empty_handler(&a.body)),
            Catch::Bind { body, .. } => body.stmts.is_empty(),
        };
        if empty {
            self.push(
                "W0105",
                e.span,
                "this `catch` silently drops the error".to_owned(),
                None,
            );
        }
    }

    fn reason(&mut self, callee: &Expr, args: &[ratio_syntax::ast::Arg]) {
        let ExprKind::Name(id) = &callee.kind else {
            return;
        };
        if !matches!(id.name.as_str(), "trust" | "as_task" | "declassify") {
            return;
        }
        let Some(arg) = args
            .iter()
            .find(|a| a.name.as_ref().is_some_and(|n| n.name == "because"))
        else {
            return;
        };
        let ExprKind::Lit(Lit::Str(lit)) = &arg.value.kind else {
            return;
        };
        let Some(text) = ratio_names::plain_text(lit) else {
            return;
        };
        let short = text.trim().chars().count() < 8;
        let repeated = !self.seen_reasons.insert(text);
        if short || repeated {
            let why = if short {
                "is under 8 characters"
            } else {
                "repeats the reason of another site in this file"
            };
            self.push(
                "W0202",
                arg.value.span,
                format!("the reason given to `{}` {why}", id.name),
                None,
            );
        }
    }

    fn block_rules(&mut self, b: &Block) {
        self.depth += 1;
        if self.depth == self.input.max_depth + 1 {
            self.push(
                "W0005",
                b.span,
                format!("blocks are nested more than {} deep", self.input.max_depth),
                None,
            );
        }
        for (i, s) in b.stmts.iter().enumerate() {
            let Some(next) = b.stmts.get(i + 1) else {
                break;
            };
            let StmtKind::Expr(e) = &s.kind else { continue };
            if jumps(e) {
                self.push(
                    "W0101",
                    next.span,
                    "this statement can never run: the one before it always leaves the block"
                        .to_owned(),
                    None,
                );
                break;
            }
            if let ExprKind::If { then, else_, .. } = &e.kind
                && let Some(els) = else_
                && let Else::Block(eb) = &**els
                && ends_in_jump(then)
            {
                self.push(
                    "W0006",
                    eb.span,
                    "the `then` branch always leaves, so the `else` is redundant".to_owned(),
                    None,
                );
            }
        }
    }

    /// The rules about locals: a binding never read, a `var` never assigned.
    fn locals(&mut self) {
        let Some(table) = self.input.table else {
            return;
        };
        for (index, local) in table.locals.iter().enumerate() {
            if local.name.starts_with('_') {
                continue;
            }
            let id = LocalId(u32::try_from(index).unwrap_or(u32::MAX));
            let is_param = self.facts.params.iter().any(|p| contains(*p, local.span))
                || self
                    .facts
                    .closure_params
                    .iter()
                    .any(|p| contains(*p, local.span));
            if is_param {
                continue;
            }
            let item = self
                .input
                .module
                .items
                .iter()
                .position(|it| contains(it.span, local.span));
            self.item = item;
            if self.uses.get(&id).copied().unwrap_or(0) == 0 {
                self.push(
                    "W0011",
                    local.span,
                    format!("`{}` is never read", local.name),
                    None,
                );
            }
            if local.mutable && !self.assigned.contains(&id) {
                self.push(
                    "W0014",
                    local.span,
                    format!(
                        "`{}` is a `var` that is never assigned: make it a `let`",
                        local.name
                    ),
                    None,
                );
            }
        }
        self.item = None;
    }
}

impl Visit for Rules<'_, '_> {
    fn block(&mut self, b: &Block) {
        self.block_rules(b);
    }

    fn leave_block(&mut self, _b: &Block) {
        self.depth = self.depth.saturating_sub(1);
    }

    fn stmt(&mut self, s: &Stmt) {
        match &s.kind {
            StmtKind::Let { pattern, .. } => {
                if let PatternKind::Name(id) = &pattern.kind {
                    self.naming(id, "binding", false);
                }
            }
            StmtKind::Var { name, .. } => self.naming(name, "binding", false),
            _ => {}
        }
    }

    fn expr(&mut self, e: &Expr) -> bool {
        self.work += 1;
        if self.work > MAX_WORK {
            self.spent = true;
        }
        if self.spent {
            return false;
        }
        self.expr_rules(e);
        if let Some(span) = gates::gate(self.input, e) {
            self.model_stated_gate(span);
        }
        true
    }

    fn too_deep(&mut self) {
        self.spent = true;
    }
}

/// Runs every rule over one module. Returns the findings (before levels and suppression) and
/// whether the work budget ran out.
pub(crate) fn run(input: &Input<'_>) -> (Vec<Raw>, bool) {
    let mut collect = Collect {
        facts: Facts::default(),
        work: 0,
    };
    visit::walk_module(&mut collect, input.module);
    if collect.work > MAX_WORK {
        return (Vec::new(), true);
    }
    let facts = collect.facts;
    let uses = input
        .table
        .map(|t| crate::facts::use_counts(t, &facts.write_only))
        .unwrap_or_default();
    let mut assigned: HashSet<LocalId> = HashSet::new();
    if let Some(table) = input.table {
        for span in &facts.assigned_roots {
            if let Some(Res::Local(id)) = table.res.get(&Key::from(*span)) {
                assigned.insert(*id);
            }
        }
    }
    let mut rules = Rules {
        input,
        facts: &facts,
        uses: &uses,
        assigned: &assigned,
        out: Vec::new(),
        item: None,
        depth: 0,
        work: 0,
        spent: false,
        seen_reasons: HashSet::new(),
        seen_model_stated_gates: HashSet::new(),
    };
    for (i, item) in input.module.items.iter().enumerate() {
        rules.item = Some(i);
        rules.depth = 0;
        rules.item_rules(item);
        visit::walk_item(&mut rules, item);
        if rules.spent {
            break;
        }
        for span in decisions::decisions(input, item, &mut rules.work) {
            rules.model_stated_gate(span);
        }
        rules.agent_rules(item);
        if rules.work > MAX_WORK {
            rules.spent = true;
            break;
        }
    }
    rules.item = None;
    if !rules.spent {
        rules.locals();
    }
    let mut out = rules.out;
    out.sort_by_key(|r| (r.span.start, r.span.end, r.code));
    // Callback exhaustion leaves some gate facts missing, but the available findings still apply.
    let spent = rules.spent || input.table.is_some_and(|table| table.gate_budget_exhausted);
    (out, spent)
}

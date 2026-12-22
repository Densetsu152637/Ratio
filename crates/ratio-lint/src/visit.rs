//! One shared walk over the syntax tree. An expression or pattern kind without a child handler
//! still reaches its visitor hook. Prompt section dispatch is exhaustive so new section kinds
//! require an explicit traversal decision.

use ratio_syntax::ast::{
    Arg, Arm, Block, Catch, CompClauseKind, Condition, Else, Expr, ExprKind, FieldInit, Item,
    ItemKind, ListPattern, Lit, Module, Param, Pattern, PatternKind, PromptBody, RecordLit,
    RecordPattern, Section, SectionKind, Stmt, StmtKind, StrPart, Type, TypeKind,
};

/// The deepest the walk goes (expressions and blocks counted together). The parser's own
/// nesting limit is far below it.
pub const MAX_WALK_DEPTH: usize = 4096;

/// What a pass wants to see. Every hook has a default that does nothing.
pub trait Visit {
    /// Before an item's parts.
    fn item(&mut self, _item: &Item) {}
    /// After an item's parts.
    fn leave_item(&mut self, _item: &Item) {}
    /// On entering a block.
    fn block(&mut self, _block: &Block) {}
    /// On leaving a block.
    fn leave_block(&mut self, _block: &Block) {}
    /// Before a statement's parts.
    fn stmt(&mut self, _stmt: &Stmt) {}
    /// Before an expression's parts; `false` skips them.
    fn expr(&mut self, _expr: &Expr) -> bool {
        true
    }
    /// On a pattern.
    fn pattern(&mut self, _pattern: &Pattern) {}
    /// On a type.
    fn ty(&mut self, _ty: &Type) {}
    /// On a function, harness, protocol method, prompt or function-expression parameter.
    fn param(&mut self, _param: &Param) {}
    /// On a field of a record literal or configuration.
    fn field_init(&mut self, _field: &FieldInit) {}
    /// When the walk stopped at [`MAX_WALK_DEPTH`].
    fn too_deep(&mut self) {}
}

/// Walks a whole module: its `meta` fields, then each item.
pub fn walk_module<V: Visit + ?Sized>(v: &mut V, module: &Module) {
    if let Some(meta) = &module.meta {
        for f in &meta.fields {
            walk_field(v, f, 0);
        }
    }
    for item in &module.items {
        walk_item(v, item);
    }
}

fn walk_params<V: Visit + ?Sized>(v: &mut V, params: &[Param], d: usize) {
    for p in params {
        v.param(p);
        walk_type(v, &p.ty);
        if let Some(default) = &p.default {
            walk_expr(v, default, d);
        }
    }
}

/// Walks one item.
pub fn walk_item<V: Visit + ?Sized>(v: &mut V, item: &Item) {
    v.item(item);
    match &item.kind {
        // An obligation's arguments are pinned shapes, read at each check site, not
        // expressions of the module's scope (R-HL/R6).
        ItemKind::Import(_) | ItemKind::Obligation(_) => {}
        // A slot has only identifier references, with no expression or type children.
        ItemKind::Slot(_) => {}
        ItemKind::Protocol(p) => {
            walk_params(v, &p.params, 0);
            walk_type(v, &p.ret);
        }
        ItemKind::Type(t) => walk_type(v, &t.ty),
        ItemKind::Enum(e) => {
            for variant in &e.variants {
                for f in variant.fields.iter().flatten() {
                    walk_type(v, &f.ty);
                }
            }
        }
        ItemKind::Const(c) => {
            if let Some(t) = &c.ty {
                walk_type(v, t);
            }
            walk_expr(v, &c.value, 0);
        }
        ItemKind::Fn(f) => {
            walk_params(v, &f.params, 0);
            if let Some(t) = &f.ret {
                walk_type(v, t);
            }
            walk_block(v, &f.body, 0);
            if let Some(w) = &f.where_ {
                walk_block(v, w, 0);
            }
        }
        ItemKind::Harness(h) => {
            walk_params(v, &h.params, 0);
            if let Some(t) = &h.ret {
                walk_type(v, t);
            }
            if let Some(config) = &h.config {
                walk_record(v, config, 0);
            }
            walk_block(v, &h.body, 0);
            if let Some(w) = &h.where_ {
                walk_block(v, w, 0);
            }
        }
        ItemKind::Prompt(p) => {
            walk_params(v, &p.params, 0);
            walk_prompt(v, &p.body, 0);
        }
        ItemKind::State(s) => {
            walk_type(v, &s.ty);
            walk_expr(v, &s.value, 0);
        }
        ItemKind::Test(t) => walk_block(v, &t.body, 0),
    }
    v.leave_item(item);
}

/// Walks a type.
pub fn walk_type<V: Visit + ?Sized>(v: &mut V, ty: &Type) {
    v.ty(ty);
    match &ty.kind {
        TypeKind::Named { args, .. } => {
            for a in args {
                walk_type(v, a);
            }
        }
        TypeKind::List(inner) | TypeKind::Option(inner) => walk_type(v, inner),
        TypeKind::Record(fields) => {
            for f in fields {
                walk_type(v, &f.ty);
            }
        }
        TypeKind::Tuple(items) => {
            for t in items {
                walk_type(v, t);
            }
        }
        TypeKind::Fn { params, ret } | TypeKind::Harness { params, ret } => {
            for t in params {
                walk_type(v, t);
            }
            walk_type(v, ret);
        }
        TypeKind::Error => {}
    }
}

/// Walks a block.
pub fn walk_block<V: Visit + ?Sized>(v: &mut V, block: &Block, d: usize) {
    if d > MAX_WALK_DEPTH {
        v.too_deep();
        return;
    }
    v.block(block);
    for s in &block.stmts {
        walk_stmt(v, s, d + 1);
    }
    v.leave_block(block);
}

fn walk_stmt<V: Visit + ?Sized>(v: &mut V, stmt: &Stmt, d: usize) {
    v.stmt(stmt);
    match &stmt.kind {
        StmtKind::Let { pattern, ty, value } => {
            walk_pattern(v, pattern);
            if let Some(t) = ty {
                walk_type(v, t);
            }
            walk_expr(v, value, d);
        }
        StmtKind::Var { ty, value, .. } => {
            if let Some(t) = ty {
                walk_type(v, t);
            }
            walk_expr(v, value, d);
        }
        StmtKind::Assign { target, value, .. } => {
            walk_expr(v, target, d);
            walk_expr(v, value, d);
        }
        StmtKind::Defer(b) => walk_block(v, b, d),
        StmtKind::Expr(e) => walk_expr(v, e, d),
        StmtKind::Bind { pattern, value } => {
            walk_pattern(v, pattern);
            walk_expr(v, value, d);
        }
    }
}

fn walk_field<V: Visit + ?Sized>(v: &mut V, f: &FieldInit, d: usize) {
    v.field_init(f);
    match f {
        FieldInit::Field { value, .. } | FieldInit::Spread(value) => walk_expr(v, value, d),
        FieldInit::Shorthand(_) => {}
    }
}

fn walk_record<V: Visit + ?Sized>(v: &mut V, r: &RecordLit, d: usize) {
    for f in &r.fields {
        walk_field(v, f, d);
    }
}

fn walk_args<V: Visit + ?Sized>(v: &mut V, args: &[Arg], d: usize) {
    for a in args {
        walk_expr(v, &a.value, d);
    }
}

fn walk_condition<V: Visit + ?Sized>(v: &mut V, c: &Condition, d: usize) {
    match c {
        Condition::Expr(e) => walk_expr(v, e, d),
        Condition::Let { pattern, value } => {
            walk_pattern(v, pattern);
            walk_expr(v, value, d);
        }
    }
}

fn walk_arms<V: Visit + ?Sized>(v: &mut V, arms: &[Arm], d: usize) {
    for arm in arms {
        walk_pattern(v, &arm.pattern);
        if let Some(g) = &arm.guard {
            walk_expr(v, g, d);
        }
        walk_expr(v, &arm.body, d);
    }
}

/// Walks an expression.
pub fn walk_expr<V: Visit + ?Sized>(v: &mut V, e: &Expr, d: usize) {
    if d > MAX_WALK_DEPTH {
        v.too_deep();
        return;
    }
    if !v.expr(e) {
        return;
    }
    walk_expr_children(v, &e.kind, d + 1);
}

/// The children of an operator or a collection; other kinds go on to `walk_control`.
fn walk_expr_children<V: Visit + ?Sized>(v: &mut V, kind: &ExprKind, d: usize) {
    match kind {
        ExprKind::Paren(x)
        | ExprKind::Raise(x)
        | ExprKind::Propagate(x)
        | ExprKind::Unary { operand: x, .. }
        | ExprKind::Member { object: x, .. }
        | ExprKind::Implicit { body: x, .. }
        | ExprKind::Return(Some(x))
        | ExprKind::Break(Some(x)) => walk_expr(v, x, d),
        ExprKind::Tuple(xs) | ExprKind::Par(xs) | ExprKind::Race(xs) => {
            for x in xs {
                walk_expr(v, x, d);
            }
        }
        ExprKind::List(items) => {
            for i in items {
                walk_expr(v, &i.expr, d);
            }
        }
        ExprKind::Record(r) | ExprKind::Variant { fields: r, .. } => walk_record(v, r, d),
        ExprKind::Block(b) | ExprKind::Loop(b) | ExprKind::Do(b) => walk_block(v, b, d),
        ExprKind::Binary { lhs, rhs, .. } => {
            walk_expr(v, lhs, d);
            walk_expr(v, rhs, d);
        }
        ExprKind::Call {
            callee,
            type_args,
            args,
        } => {
            walk_expr(v, callee, d);
            for t in type_args {
                walk_type(v, t);
            }
            walk_args(v, args, d);
        }
        ExprKind::Index { object, index } => {
            walk_expr(v, object, d);
            walk_expr(v, index, d);
        }
        ExprKind::WithOverride { call, config } => {
            walk_expr(v, call, d);
            walk_record(v, config, d);
        }
        _ => walk_control(v, kind, d),
    }
}

/// The children of a branch, a loop or a `try`; other kinds go on to `walk_scoped`.
fn walk_control<V: Visit + ?Sized>(v: &mut V, kind: &ExprKind, d: usize) {
    match kind {
        ExprKind::If { cond, then, else_ } => {
            walk_condition(v, cond, d);
            walk_block(v, then, d);
            match else_.as_deref() {
                Some(Else::If(x)) => walk_expr(v, x, d),
                Some(Else::Block(b)) => walk_block(v, b, d),
                None => {}
            }
        }
        ExprKind::Match { scrutinee, arms } => {
            walk_expr(v, scrutinee, d);
            walk_arms(v, arms, d);
        }
        ExprKind::For {
            pattern,
            iter,
            body,
        } => {
            walk_pattern(v, pattern);
            walk_expr(v, iter, d);
            walk_block(v, body, d);
        }
        ExprKind::While { cond, body } => {
            walk_condition(v, cond, d);
            walk_block(v, body, d);
        }
        ExprKind::Repeat { count, body } => {
            walk_expr(v, count, d);
            walk_block(v, body, d);
        }
        ExprKind::Try { body, catch } => {
            walk_block(v, body, d);
            match catch {
                Catch::Arms(arms) => walk_arms(v, arms, d),
                Catch::Bind { body, .. } => walk_block(v, body, d),
            }
        }
        _ => walk_scoped(v, kind, d),
    }
}

/// The children of a scoped configuration, a closure, a prompt, a comprehension or a string.
fn walk_scoped<V: Visit + ?Sized>(v: &mut V, kind: &ExprKind, d: usize) {
    match kind {
        ExprKind::WithTimeout {
            duration,
            body,
            else_,
        } => {
            walk_expr(v, duration, d);
            walk_block(v, body, d);
            if let Some(b) = else_ {
                walk_block(v, b, d);
            }
        }
        ExprKind::With { config, body } => {
            walk_record(v, config, d);
            walk_block(v, body, d);
        }
        ExprKind::Closure { params, body } => {
            for p in params {
                walk_pattern(v, &p.pattern);
                if let Some(t) = &p.ty {
                    walk_type(v, t);
                }
            }
            walk_expr(v, body, d);
        }
        ExprKind::FnExpr { params, ret, body } => {
            walk_params(v, params, d);
            if let Some(t) = ret {
                walk_type(v, t);
            }
            walk_block(v, body, d);
        }
        ExprKind::Prompt(body) => walk_prompt(v, body, d),
        ExprKind::Comprehension { element, clauses } => {
            walk_expr(v, element, d);
            for c in clauses {
                match &c.kind {
                    CompClauseKind::For { pattern, iter } => {
                        walk_pattern(v, pattern);
                        walk_expr(v, iter, d);
                    }
                    CompClauseKind::If(x) => walk_expr(v, x, d),
                }
            }
        }
        ExprKind::Lit(Lit::Str(s)) => {
            for part in &s.parts {
                if let StrPart::Interp { expr, .. } = part {
                    walk_expr(v, expr, d);
                }
            }
        }
        // Leaves (a name, a literal, `continue`, a placeholder, a receiver, an error), and any
        // kind a later slice adds: seen, not entered.
        _ => {}
    }
}

/// Walks a pattern.
pub fn walk_pattern<V: Visit + ?Sized>(v: &mut V, p: &Pattern) {
    v.pattern(p);
    match &p.kind {
        PatternKind::Bind { pattern, .. } => walk_pattern(v, pattern),
        PatternKind::Variant {
            fields: Some(r), ..
        }
        | PatternKind::Record(r) => walk_record_pattern(v, r),
        PatternKind::Tuple(ps) | PatternKind::Or(ps) => {
            for p in ps {
                walk_pattern(v, p);
            }
        }
        PatternKind::List(items) => {
            for i in items {
                if let ListPattern::Pattern(p) = i {
                    walk_pattern(v, p);
                }
            }
        }
        _ => {}
    }
}

fn walk_record_pattern<V: Visit + ?Sized>(v: &mut V, r: &RecordPattern) {
    for f in &r.fields {
        if let Some(p) = &f.pattern {
            walk_pattern(v, p);
        }
    }
}

fn walk_prompt<V: Visit + ?Sized>(v: &mut V, body: &PromptBody, d: usize) {
    if d > MAX_WALK_DEPTH {
        v.too_deep();
        return;
    }
    for s in &body.sections {
        walk_section(v, s, d + 1);
    }
}

fn walk_section<V: Visit + ?Sized>(v: &mut V, section: &Section, d: usize) {
    let Section {
        kind,
        priority,
        span: _,
    } = section;
    match kind {
        SectionKind::System(e)
        | SectionKind::Instruct(e)
        | SectionKind::Task(e)
        | SectionKind::Steps(e)
        | SectionKind::Context(e)
        | SectionKind::Note(e)
        | SectionKind::Include(e) => walk_expr(v, e, d),
        SectionKind::Data { value, label } | SectionKind::Image { value, label } => {
            walk_expr(v, value, d);
            if let Some(l) = label {
                walk_expr(v, l, d);
            }
        }
        SectionKind::Example { input, output } => {
            walk_expr(v, input, d);
            walk_expr(v, output, d);
        }
        SectionKind::Format(t) => walk_type(v, t),
        SectionKind::If { cond, then, else_ } => {
            walk_expr(v, cond, d);
            walk_prompt(v, then, d);
            if let Some(e) = else_ {
                walk_prompt(v, e, d);
            }
        }
        SectionKind::For {
            pattern,
            iter,
            body,
        } => {
            walk_pattern(v, pattern);
            walk_expr(v, iter, d);
            walk_prompt(v, body, d);
        }
        SectionKind::Examples { pool, args } => {
            walk_expr(v, pool, d);
            walk_args(v, args, d);
        }
    }
    if let Some(priority) = priority {
        walk_expr(v, &priority.value, d);
    }
}

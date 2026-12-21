//! The canonical serialisation of a package's IR, its node numbering, and the IR hash.
//!
//! The form is UTF-8 text: S-expressions with single spaces, one item per line. It names every
//! cross-reference by what it refers to, never by a load-order index: items as
//! `(item "<package>" "<path>" "<name>")`, built-ins by name, and types and enums by a number
//! local to the package, given in order of first reference and defined in a trailing
//! `defs` section (so a type shared by many nodes is written once and a recursive enum ends).
//! Integers are decimal, floats the 16 hexadecimal digits of their IEEE 754 bits, strings
//! quoted with `\\`, `\"`, `\n`, `\r`, `\t` and `\u{…}` for other control characters. Modules
//! are written in order of their paths and items in source order; source positions are left
//! out. Nothing in the form depends on the platform, pointer width or hash-map order.
//!
//! Writing the form also numbers the package's expressions in pre-order ([`crate::Expr::id`]):
//! with the package hash, a node's number is its site id.
//!
//! The hash is `sha256` over the form, which starts with `ratio-ir <IR_VERSION>` and
//! `stdlib <STDLIB_VERSION>` lines, and ends with a `prompts` line for each group of built-in
//! prompt texts the package uses ([`crate::prompts`], stage 12): changing a text changes the
//! hash of every package that relies on it, and of no other.
//!
//! **The test overlay** (slice T). Items marked [`crate::Item::test`] are left out of the form,
//! so the hash, and every site id, are those of the build without tests. They are written in a
//! second form of their own, after the package's, which goes on numbering from the package's
//! last node plus one (module by module in the form's module order, test by test in source
//! order): adding or editing a test never moves a package node. Its `sha256` is the package's
//! [`crate::Package::overlay_hash`].

use std::collections::HashMap;
use std::fmt::Write as _;

use crate::ir::{
    ArgFrom, Arm, AssignOp, Callee, Catch, Expr, ExprKind, Func, Item, ItemId, ItemKind, ListItem,
    Lit, Pattern, PlaceStep, Program, PromptPart, RecordPart, RecordPat, Stmt, Type, UnOp,
};
use crate::{IR_VERSION, STDLIB_VERSION};

mod behavior;
use behavior::ItemBehavior;
pub use behavior::{BehaviorSnapshot, ItemFragments, behavior_snapshot};

/// A string literal of the form.
#[must_use]
pub fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                let _ = write!(out, "\\u{{{:x}}}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Numbers every package's expressions and computes the packages' hashes, following the tree
/// at most `max_depth` deep (`None` when it is deeper).
pub(crate) fn finish(program: &mut Program, max_depth: usize) -> Option<()> {
    (0..program.packages.len()).try_for_each(|p| {
        let (text, overlay) = write_package(program, p, max_depth)?;
        program.packages[p].hash = ratio_check::sha256(text.as_bytes());
        program.packages[p].overlay_hash =
            overlay.map_or([0; 32], |o| ratio_check::sha256(o.as_bytes()));
        Some(())
    })
}

/// The canonical form of package `package` (an index into [`Program::packages`]); `None`
/// when the program is nested deeper than the writer follows on the stack it has (only when no
/// large stack can be started).
///
/// # Panics
///
/// If `package` is out of range.
#[must_use]
pub fn canonical_text(program: &Program, package: usize) -> Option<String> {
    // The writer (and the copy it numbers) recurses over the tree, whose depth the parser
    // bounds; it runs on a large stack as lowering does, with an explicit bound.
    crate::stack::run(|max_depth| {
        let mut copy = program.clone();
        write_package(&mut copy, package, max_depth).map(|(text, _)| text)
    })
    .flatten()
}

/// The canonical form of package `package`'s test overlay, numbered after the package's own
/// nodes; `None` when the package has no test items (or is nested too deeply to write).
///
/// # Panics
///
/// If `package` is out of range.
#[must_use]
pub fn overlay_text(program: &Program, package: usize) -> Option<String> {
    crate::stack::run(|max_depth| {
        let mut copy = program.clone();
        write_package(&mut copy, package, max_depth).and_then(|(_, overlay)| overlay)
    })
    .flatten()
}

/// The names the writer needs from modules other than the one being written.
struct Names {
    modules: Vec<(String, String, Vec<Option<String>>)>,
}

impl Names {
    fn of(program: &Program) -> Self {
        Names {
            modules: program
                .modules
                .iter()
                .map(|m| {
                    (
                        m.package.clone(),
                        m.path.clone(),
                        m.items
                            .iter()
                            .map(|i| i.as_ref().map(|i| i.name.clone()))
                            .collect(),
                    )
                })
                .collect(),
        }
    }
}

/// The package's form, and its test overlay's when it has test items.
fn write_package(
    program: &mut Program,
    package: usize,
    max_depth: usize,
) -> Option<(String, Option<String>)> {
    let names = Names::of(program);
    let mut order: Vec<u32> = program.packages[package].modules.clone();
    order.sort_by(|a, b| {
        names.modules[*a as usize]
            .1
            .cmp(&names.modules[*b as usize].1)
    });
    let enums = std::mem::take(&mut program.enums);
    let types = std::mem::take(&mut program.types);
    let mut w = Writer::new(&names, &enums, &types, 0, max_depth);
    w.header("ratio-ir", &program.packages[package].name);
    for &m in &order {
        let module = &mut program.modules[m as usize];
        let _ = writeln!(w.out, "module {}", quote(&module.path));
        for item in module
            .items
            .iter_mut()
            .flatten()
            .filter(|i| i.test.is_none())
        {
            w.item(item);
        }
    }
    // An additive kind (R-HL/R6): only a package with a guarantee writes these lines.
    w.out.extend(
        program.packages[package]
            .guarantees
            .iter()
            .map(|g| format!("guarantee {g}\n")),
    );
    w.defs();
    w.prompt_texts();
    let (out, too_deep, next) = (w.out, w.too_deep, w.next);
    // The overlay: its own form, numbered on from the package's last node.
    let (overlay, overlay_deep) = write_overlay(
        program,
        package,
        &order,
        Writer::new(&names, &enums, &types, next, max_depth),
    );
    program.enums = enums;
    program.types = types;
    (!too_deep && !overlay_deep).then_some((out, overlay))
}

/// The form of a package's test overlay with writer `o` (numbering on from the package's last
/// node), `None` when the package has no test items; and whether it was too deep to write.
fn write_overlay(
    program: &mut Program,
    package: usize,
    order: &[u32],
    mut o: Writer<'_>,
) -> (Option<String>, bool) {
    let has_tests = order.iter().any(|&m| {
        program.modules[m as usize]
            .items
            .iter()
            .flatten()
            .any(|i| i.test.is_some())
    });
    if !has_tests {
        return (None, false);
    }
    o.header("ratio-test-overlay", &program.packages[package].name);
    for &m in order {
        let module = &mut program.modules[m as usize];
        let _ = writeln!(o.out, "module {}", quote(&module.path));
        for item in module.items.iter_mut().flatten() {
            let Some(name) = &item.test else {
                continue;
            };
            let _ = write!(o.out, "test {} {} ", quote(name), quote(&item.name));
            if let ItemKind::Fn(f) = &mut item.kind {
                o.func(f);
            }
            o.out.push('\n');
        }
    }
    o.defs();
    o.prompt_texts();
    let deep = o.too_deep;
    (Some(o.out), deep)
}

struct Writer<'a> {
    out: String,
    next: u32,
    names: &'a Names,
    enums: &'a [crate::ir::EnumDef],
    types: &'a [Type],
    type_local: HashMap<u32, u32>,
    type_queue: Vec<u32>,
    enum_local: HashMap<u32, u32>,
    enum_queue: Vec<u32>,
    depth: usize,
    max_depth: usize,
    too_deep: bool,
    /// The built-ins the package names, for its prompt-text lines.
    used: std::collections::BTreeSet<String>,
    behavior: Option<ItemBehavior>,
}

impl<'a> Writer<'a> {
    fn new(
        names: &'a Names,
        enums: &'a [crate::ir::EnumDef],
        types: &'a [Type],
        next: u32,
        max_depth: usize,
    ) -> Self {
        Writer {
            out: String::new(),
            next,
            names,
            enums,
            types,
            type_local: HashMap::new(),
            type_queue: Vec::new(),
            enum_local: HashMap::new(),
            enum_queue: Vec::new(),
            depth: 0,
            max_depth,
            too_deep: false,
            used: std::collections::BTreeSet::new(),
            behavior: None,
        }
    }

    /// The first lines of a form: its kind and version, the library's version, the package.
    fn header(&mut self, kind: &str, package: &str) {
        let _ = writeln!(self.out, "{kind} {IR_VERSION}");
        let _ = writeln!(self.out, "stdlib {STDLIB_VERSION}");
        let _ = writeln!(self.out, "package {}", quote(package));
    }

    /// One item's line.
    fn item(&mut self, item: &mut Item) {
        self.out.push_str("item ");
        self.out.push_str(&quote(&item.name));
        if item.public {
            self.out.push_str(" pub");
        }
        self.out.push_str(" (attrs");
        self.out
            .extend(item.attrs.iter().map(|a| format!(" {}", quote(a))));
        self.out.push(')');
        self.item_kind(&mut item.kind);
        self.out.push('\n');
    }

    fn item_kind(&mut self, kind: &mut ItemKind) {
        match kind {
            ItemKind::Fn(f) => {
                self.out.push_str(" fn ");
                self.func(f);
            }
            ItemKind::Harness { func, config, tool } => {
                self.out.push_str(" harness ");
                self.func(func);
                if let Some(c) = config {
                    self.out.push_str(" (config ");
                    self.behavior_config(c);
                    self.out.push(')');
                }
                // An additive kind (R-HL/S1): only a `tool` declaration writes it, so every
                // other package's form and hash are unchanged (no `IR_VERSION` bump).
                if let Some(t) = tool {
                    let _ = write!(
                        self.out,
                        " (tool {} {})",
                        quote(&t.name),
                        quote(&t.description)
                    );
                }
            }
            ItemKind::Prompt(f) => {
                self.out.push_str(" prompt ");
                self.func(f);
            }
            ItemKind::Const { value, slots, tune } => {
                if let Some(tune) = tune {
                    let _ = write!(self.out, " (tune {})", quote(&tune.canonical()));
                }
                let _ = write!(self.out, " const (slots {slots}) ");
                self.expr(value);
            }
            ItemKind::State { value, slots } => {
                let _ = write!(self.out, " state (slots {slots}) ");
                self.expr(value);
            }
        }
    }

    /// Enters one level of the tree; `false` (and the form refused) beyond the bound.
    fn enter(&mut self) -> bool {
        self.depth += 1;
        if self.depth > self.max_depth {
            self.too_deep = true;
        }
        !self.too_deep
    }

    fn expr(&mut self, e: &mut Expr) {
        if self.enter() {
            self.expr_inner(e);
        }
        self.depth -= 1;
    }

    fn pattern(&mut self, p: &Pattern) {
        if self.enter() {
            self.pattern_inner(p);
        }
        self.depth -= 1;
    }

    fn prompt(&mut self, parts: &mut [PromptPart]) {
        if self.enter() {
            self.prompt_inner(parts);
        }
        self.depth -= 1;
    }

    fn ty(&mut self, global: u32) {
        let next = u32::try_from(self.type_local.len()).unwrap_or(u32::MAX);
        let local = *self.type_local.entry(global).or_insert_with(|| {
            self.type_queue.push(global);
            next
        });
        let _ = write!(self.out, "t{local}");
    }

    fn en(&mut self, global: u32) {
        let next = u32::try_from(self.enum_local.len()).unwrap_or(u32::MAX);
        let local = *self.enum_local.entry(global).or_insert_with(|| {
            self.enum_queue.push(global);
            next
        });
        let _ = write!(self.out, "e{local}");
    }

    /// The `defs` section: every type and enum referenced, in order of first reference.
    /// The built-in prompt texts the package uses (stage 12): a `framing` line when any
    /// built-in it names renders a prompt, then one line per built-in with texts of its own,
    /// in name order, each with the `sha256` of its texts ([`crate::prompts`]). A package that
    /// uses none has no such line, so its hash is unchanged.
    fn prompt_texts(&mut self) {
        if self.used.iter().any(|b| crate::prompts::uses_framing(b)) {
            let d = crate::prompts::framing_digest();
            let _ = writeln!(self.out, "prompts \"framing\" {}", ratio_check::hex(&d));
        }
        for b in &self.used {
            if let Some(p) = crate::prompts::of(b) {
                let d = crate::prompts::digest(p.texts);
                let _ = writeln!(self.out, "prompts {} {}", quote(b), ratio_check::hex(&d));
            }
        }
        // The texts a `Quote` adds to a request: only a package whose types name one has them
        // in its form, so every other package's hash is as it was.
        let quoted = self
            .type_queue
            .iter()
            .any(|g| matches!(self.types.get(*g as usize), Some(Type::Quote)));
        if quoted && let Some(p) = crate::prompts::of("quote") {
            let d = crate::prompts::digest(p.texts);
            let _ = writeln!(self.out, "prompts \"quote\" {}", ratio_check::hex(&d));
        }
    }

    fn defs(&mut self) {
        self.out.push_str("defs\n");
        let (mut ti, mut ei) = (0, 0);
        // Writing a definition can queue more, so the queues are read as they grow.
        loop {
            if let Some(&g) = self.type_queue.get(ti) {
                let _ = write!(self.out, "type t{ti} ");
                self.type_def(g);
                self.out.push('\n');
                ti += 1;
            } else if let Some(&g) = self.enum_queue.get(ei) {
                self.enum_def(ei, g);
                ei += 1;
            } else {
                break;
            }
        }
    }

    /// The line of the enum `g` (an index into the program's enums), local number `ei`.
    fn enum_def(&mut self, ei: usize, g: u32) {
        let def = &self.enums[g as usize];
        let _ = write!(
            self.out,
            "enum e{ei} {} {}",
            quote(&def.origin),
            quote(&def.name)
        );
        self.out.push_str(" (params");
        self.out
            .extend(def.params.iter().map(|p| format!(" {}", quote(p))));
        self.out.push(')');
        for v in &def.variants {
            self.out.push_str(" (variant ");
            self.out.push_str(&quote(&v.name));
            if let Some(p) = v.payload {
                self.out.push(' ');
                self.ty(p);
            }
            self.out.push(')');
        }
        self.out.push('\n');
    }

    fn type_def(&mut self, g: u32) {
        let t = self.types[g as usize].clone();
        let simple = |s: &str, out: &mut String| out.push_str(s);
        match t {
            Type::Error => simple("error", &mut self.out),
            Type::Never => simple("never", &mut self.out),
            Type::Unit => simple("unit", &mut self.out),
            Type::Bool => simple("bool", &mut self.out),
            Type::Int => simple("int", &mut self.out),
            Type::Float => simple("float", &mut self.out),
            Type::Duration => simple("duration", &mut self.out),
            Type::Money => simple("money", &mut self.out),
            Type::Str => simple("str", &mut self.out),
            Type::UserText => simple("user-text", &mut self.out),
            Type::Brief => simple("brief", &mut self.out),
            Type::UntrustedStr => simple("untrusted-str", &mut self.out),
            Type::Json => simple("json", &mut self.out),
            Type::Image => simple("image", &mut self.out),
            Type::Quote => simple("quote", &mut self.out),
            Type::Verified => simple("verified", &mut self.out),
            Type::Prompt => simple("prompt", &mut self.out),
            Type::TrustedPrompt => simple("trusted-prompt", &mut self.out),
            Type::Transcript => simple("transcript", &mut self.out),
            Type::Range => simple("range", &mut self.out),
            Type::ToolName => simple("tool-name", &mut self.out),
            Type::ToolSet => simple("tool-set", &mut self.out),
            Type::Handle(h) => {
                self.out.push_str("(handle ");
                self.out.push_str(&quote(&h));
                self.out.push(')');
            }
            Type::Task(x) => self.wrap("task", &[x]),
            Type::Computed(x) => self.wrap("computed", &[x]),
            Type::Option(x) => self.wrap("option", &[x]),
            Type::List(x) => self.wrap("list", &[x]),
            Type::Map(k, v) => self.wrap("map", &[k, v]),
            Type::Tuple(xs) => self.wrap("tuple", &xs),
            Type::Untrusted(x) => self.wrap("untrusted", &[x]),
            Type::Secret(x) => self.wrap("secret", &[x]),
            Type::Record(fields) => self.record_type(&fields),
            Type::Enum(e, args) => {
                self.out.push_str("(enum ");
                self.en(e);
                for a in args {
                    self.out.push(' ');
                    self.ty(a);
                }
                self.out.push(')');
            }
            Type::Fn(ps, r) => self.callable_type("(fn (", &ps, r),
            Type::Harness(ps, r) => self.callable_type("(harness (", &ps, r),
            Type::Param(n) => {
                self.out.push_str("(param ");
                self.out.push_str(&quote(&n));
                self.out.push(')');
            }
        }
    }

    fn record_type(&mut self, fields: &[crate::ir::FieldType]) {
        self.out.push_str("(record");
        for f in fields {
            self.out.push_str(" (field ");
            self.out.push_str(&quote(&f.name));
            self.out.push(' ');
            self.ty(f.ty);
            if f.optional {
                self.out.push_str(" opt");
            }
            if !f.meta.is_empty() {
                self.out.push_str(" (meta ");
                self.out.push_str(&quote(&f.meta));
                self.out.push(')');
            }
            self.out.push(')');
        }
        self.out.push(')');
    }

    /// A function or harness type: `open` is its opening, then the parameters and the result.
    fn callable_type(&mut self, open: &str, params: &[u32], result: u32) {
        self.out.push_str(open);
        for (i, p) in params.iter().enumerate() {
            if i > 0 {
                self.out.push(' ');
            }
            self.ty(*p);
        }
        self.out.push_str(") ");
        self.ty(result);
        self.out.push(')');
    }

    fn wrap(&mut self, tag: &str, xs: &[u32]) {
        self.out.push('(');
        self.out.push_str(tag);
        for x in xs {
            self.out.push(' ');
            self.ty(*x);
        }
        self.out.push(')');
    }

    fn func(&mut self, f: &mut Func) {
        let _ = write!(self.out, "(func (slots {}) (captures", f.slots);
        for (outer, own) in &f.captures {
            let _ = write!(self.out, " ({outer} {own})");
        }
        self.out.push_str(") (params");
        for p in &mut f.params {
            self.out.push_str(" (param ");
            self.pattern(&p.pattern);
            if let Some(d) = &mut p.default {
                self.out.push_str(" (default ");
                self.expr(d);
                self.out.push(')');
            }
            self.out.push(')');
        }
        self.out.push_str(") ");
        self.expr(&mut f.body);
        self.out.push(')');
    }

    fn lit(&mut self, l: &Lit) {
        match l {
            Lit::Unit => self.out.push_str("(unit)"),
            Lit::None => self.out.push_str("(none)"),
            Lit::Bool(b) => {
                let _ = write!(self.out, "(bool {b})");
            }
            Lit::Int(v) => {
                let _ = write!(self.out, "(int {v})");
            }
            Lit::Float(v) => {
                let _ = write!(self.out, "(float {:016x})", v.to_bits());
            }
            Lit::Duration(v) => {
                let _ = write!(self.out, "(duration {v})");
            }
            Lit::Money(v) => {
                let _ = write!(self.out, "(money {v})");
            }
            Lit::Str(s) => {
                self.out.push_str("(str ");
                self.out.push_str(&quote(s));
                self.out.push(')');
            }
        }
    }

    fn exprs(&mut self, xs: &mut [Expr]) {
        for x in xs {
            self.out.push(' ');
            self.expr(x);
        }
    }

    fn opt(&mut self, x: Option<&mut Box<Expr>>) {
        match x {
            Some(x) => {
                self.out.push(' ');
                self.expr(x);
            }
            None => self.out.push_str(" -"),
        }
    }

    fn args(&mut self, args: &mut [Expr], order: &[ArgFrom], type_args: &[u32]) {
        self.out.push_str(" (args");
        self.exprs(args);
        self.out.push_str(") (order");
        for o in order {
            match o {
                ArgFrom::Written(i) => {
                    let _ = write!(self.out, " {i}");
                }
                ArgFrom::Default => self.out.push_str(" default"),
            }
        }
        self.out.push_str(") (types");
        for t in type_args {
            self.out.push(' ');
            self.ty(*t);
        }
        self.out.push(')');
    }

    fn expr_inner(&mut self, e: &mut Expr) {
        e.id = self.next;
        self.next += 1;
        match &mut e.kind {
            ExprKind::Lit(l) => self.lit(l),
            ExprKind::Local(s) => self.local(*s),
            ExprKind::Item(id) => self.item_ref(*id),
            ExprKind::Builtin(n) => self.builtin_ref(n),
            ExprKind::Concat(xs) => self.sequence("concat", xs),
            ExprKind::Show { value, spec } => self.show(value, spec.as_deref()),
            ExprKind::Tuple(xs) => self.sequence("tuple", xs),
            ExprKind::List(items) => self.list(items),
            ExprKind::Record { parts, ty } => self.record(parts, *ty),
            ExprKind::Map(entries) => self.map(entries),
            ExprKind::Variant {
                enum_,
                index,
                payload,
            } => self.variant(*enum_, *index, payload.as_mut()),
            ExprKind::Block(stmts) => self.block(stmts),
            ExprKind::Unary(op, x) => self.unary(*op, x),
            ExprKind::Binary(op, a, b) => self.binary(op.name(), a, b),
            ExprKind::And(a, b) => self.pair("and", a, b),
            ExprKind::Or(a, b) => self.pair("or", a, b),
            ExprKind::Coalesce(a, b) => self.pair("coalesce", a, b),
            ExprKind::Is {
                value,
                enum_,
                index,
            } => self.is_variant(value, *enum_, *index),
            ExprKind::Call {
                callee,
                args,
                order,
                type_args,
            } => self.call(callee, args, order, type_args),
            ExprKind::Effect {
                builtin,
                args,
                order,
                type_args,
            } => self.effect(builtin, args, order, type_args),
            ExprKind::Field { object, name } => self.field(object, name),
            ExprKind::OptChain { object, slot, then } => self.opt_chain(object, *slot, then),
            ExprKind::Index { object, index } => self.pair("index", object, index),
            ExprKind::If { cond, then, else_ } => self.if_expr(cond, then, else_.as_mut()),
            ExprKind::IfLet {
                pattern,
                value,
                unwrap,
                then,
                else_,
            } => self.if_let(pattern, value, *unwrap, then, else_.as_mut()),
            ExprKind::Match { scrutinee, arms } => self.match_expr(scrutinee, arms),
            ExprKind::For {
                pattern,
                iter,
                body,
            } => self.for_expr(pattern, iter, body),
            ExprKind::While { cond, body } => self.pair("while", cond, body),
            ExprKind::WhileLet {
                pattern,
                value,
                unwrap,
                body,
            } => self.while_let(pattern, value, *unwrap, body),
            ExprKind::Loop(b) => self.wrap_expr("loop", b),
            ExprKind::Repeat { count, body } => self.pair("repeat", count, body),
            ExprKind::Break(x) => self.jump("break", x.as_mut()),
            ExprKind::Continue => self.out.push_str("(continue)"),
            ExprKind::Return(x) => self.jump("return", x.as_mut()),
            ExprKind::Raise(x) => self.wrap_expr("raise", x),
            ExprKind::Try { body, catch } => self.try_expr(body, catch),
            ExprKind::Closure(f) => self.closure(f),
            ExprKind::Prompt(parts) => self.prompt_expr(parts),
            ExprKind::Par(xs) => self.sequence("par", xs),
            ExprKind::Race(xs) => self.sequence("race", xs),
            ExprKind::WithTimeout {
                duration,
                body,
                else_,
            } => self.timeout(duration, body, else_.as_mut()),
            ExprKind::With { config, body } => self.with_config(config, body),
            ExprKind::Override { call, config } => self.override_config(call, config),
            ExprKind::ToolName(n) => self.tool_name(n),
            ExprKind::ToolSet(x) => self.wrap_expr("tool-set", x),
        }
    }

    fn local(&mut self, slot: u32) {
        let _ = write!(self.out, "(local {slot})");
    }

    fn tool_name(&mut self, name: &str) {
        if let Some(report) = &mut self.behavior {
            report.tools.insert(name.to_owned());
        }
        let _ = write!(self.out, "(tool {})", quote(name));
    }

    fn match_expr(&mut self, scrutinee: &mut Expr, arms: &mut [Arm]) {
        self.out.push_str("(match ");
        self.expr(scrutinee);
        self.arms(arms);
        self.out.push(')');
    }

    fn closure(&mut self, f: &mut Func) {
        self.out.push_str("(closure ");
        self.func(f);
        self.out.push(')');
    }

    fn prompt_expr(&mut self, parts: &mut [PromptPart]) {
        let start = self.out.len();
        self.out.push_str("(prompt");
        if let Some(report) = &mut self.behavior {
            report.prompt_depth += 1;
        }
        self.prompt(parts);
        self.out.push(')');
        if let Some(report) = &mut self.behavior {
            report.prompt_depth -= 1;
            report.prompts.push(self.out[start..].to_owned());
        }
    }

    /// An item named by what it is: package, module path and item name.
    fn item_ref(&mut self, id: ItemId) {
        if let Some(report) = &mut self.behavior
            && report.prompt_depth != 0
        {
            report.prompt_refs.insert(id);
        }
        let (pkg, path, items) = &self.names.modules[id.module as usize];
        let name = items
            .get(id.item as usize)
            .and_then(Clone::clone)
            .unwrap_or_else(|| format!("#{}", id.item));
        let _ = write!(
            self.out,
            "(item {} {} {})",
            quote(pkg),
            quote(path),
            quote(&name)
        );
    }

    /// A built-in, which the package then names for its prompt-text lines.
    fn builtin_ref(&mut self, name: &str) {
        self.used.insert(name.to_owned());
        let _ = write!(self.out, "(builtin {})", quote(name));
    }

    /// `(tag x y ..)`.
    fn sequence(&mut self, tag: &str, xs: &mut [Expr]) {
        self.out.push('(');
        self.out.push_str(tag);
        self.exprs(xs);
        self.out.push(')');
    }

    /// `(tag x)`.
    fn wrap_expr(&mut self, tag: &str, x: &mut Expr) {
        self.out.push('(');
        self.out.push_str(tag);
        self.out.push(' ');
        self.expr(x);
        self.out.push(')');
    }

    /// `(tag)` or `(tag x)`, for `break` and `return`.
    fn jump(&mut self, tag: &str, x: Option<&mut Box<Expr>>) {
        self.out.push('(');
        self.out.push_str(tag);
        self.opt(x);
        self.out.push(')');
    }

    fn show(&mut self, value: &mut Expr, spec: Option<&str>) {
        self.out.push_str("(show ");
        self.expr(value);
        if let Some(s) = spec {
            self.out.push(' ');
            self.out.push_str(&quote(s));
        }
        self.out.push(')');
    }

    fn list(&mut self, items: &mut [ListItem]) {
        self.out.push_str("(list");
        for item in items {
            match item {
                ListItem::One(x) => {
                    self.out.push(' ');
                    self.expr(x);
                }
                ListItem::Spread(x) => {
                    self.out.push_str(" (spread ");
                    self.expr(x);
                    self.out.push(')');
                }
            }
        }
        self.out.push(')');
    }

    fn record(&mut self, parts: &mut [RecordPart], ty: u32) {
        self.out.push_str("(record ");
        self.ty(ty);
        self.record_parts(parts);
        self.out.push(')');
    }

    fn map(&mut self, entries: &mut [(String, Expr)]) {
        self.out.push_str("(map");
        for (k, v) in entries {
            self.out.push_str(" (");
            self.out.push_str(&quote(k));
            self.out.push(' ');
            self.expr(v);
            self.out.push(')');
        }
        self.out.push(')');
    }

    fn variant(&mut self, enum_: u32, index: u32, payload: Option<&mut Box<Expr>>) {
        self.out.push_str("(variant ");
        self.en(enum_);
        let _ = write!(self.out, " {index}");
        self.opt(payload);
        self.out.push(')');
    }

    fn block(&mut self, stmts: &mut [Stmt]) {
        self.out.push_str("(block");
        for s in stmts {
            self.out.push(' ');
            self.stmt(s);
        }
        self.out.push(')');
    }

    fn unary(&mut self, op: UnOp, x: &mut Expr) {
        let tag = match op {
            UnOp::Neg => "(neg ",
            UnOp::Not => "(not ",
        };
        self.out.push_str(tag);
        self.expr(x);
        self.out.push(')');
    }

    fn binary(&mut self, op: &str, a: &mut Expr, b: &mut Expr) {
        let _ = write!(self.out, "(bin {} ", quote(op));
        self.expr(a);
        self.out.push(' ');
        self.expr(b);
        self.out.push(')');
    }

    fn is_variant(&mut self, value: &mut Expr, enum_: u32, index: u32) {
        self.out.push_str("(is ");
        self.expr(value);
        self.out.push(' ');
        self.en(enum_);
        let _ = write!(self.out, " {index})");
    }

    fn call(
        &mut self,
        callee: &mut Callee,
        args: &mut [Expr],
        order: &[ArgFrom],
        type_args: &[u32],
    ) {
        self.out.push_str("(call ");
        match callee {
            Callee::Item(id) => self.item_ref(*id),
            Callee::Builtin(n) => self.builtin_ref(n),
            Callee::Value(f) => {
                self.out.push_str("(value ");
                self.expr(f);
                self.out.push(')');
            }
        }
        self.args(args, order, type_args);
        self.out.push(')');
    }

    fn effect(&mut self, builtin: &str, args: &mut [Expr], order: &[ArgFrom], type_args: &[u32]) {
        self.used.insert(builtin.to_owned());
        if let Some(report) = &mut self.behavior {
            report.effects.insert(builtin.to_owned());
        }
        let _ = write!(self.out, "(effect {}", quote(builtin));
        self.args(args, order, type_args);
        self.out.push(')');
    }

    fn field(&mut self, object: &mut Expr, name: &str) {
        self.out.push_str("(field ");
        self.expr(object);
        self.out.push(' ');
        self.out.push_str(&quote(name));
        self.out.push(')');
    }

    fn opt_chain(&mut self, object: &mut Expr, slot: u32, then: &mut Expr) {
        self.out.push_str("(opt ");
        self.expr(object);
        let _ = write!(self.out, " {slot} ");
        self.expr(then);
        self.out.push(')');
    }

    fn if_expr(&mut self, cond: &mut Expr, then: &mut Expr, else_: Option<&mut Box<Expr>>) {
        self.out.push_str("(if ");
        self.expr(cond);
        self.out.push(' ');
        self.expr(then);
        self.opt(else_);
        self.out.push(')');
    }

    fn if_let(
        &mut self,
        pattern: &Pattern,
        value: &mut Expr,
        unwrap: bool,
        then: &mut Expr,
        else_: Option<&mut Box<Expr>>,
    ) {
        self.out.push_str("(if-let ");
        self.pattern(pattern);
        self.out.push_str(if unwrap { " unwrap " } else { " " });
        self.expr(value);
        self.out.push(' ');
        self.expr(then);
        self.opt(else_);
        self.out.push(')');
    }

    fn for_expr(&mut self, pattern: &Pattern, iter: &mut Expr, body: &mut Expr) {
        self.out.push_str("(for ");
        self.pattern(pattern);
        self.out.push(' ');
        self.expr(iter);
        self.out.push(' ');
        self.expr(body);
        self.out.push(')');
    }

    fn while_let(&mut self, pattern: &Pattern, value: &mut Expr, unwrap: bool, body: &mut Expr) {
        self.out.push_str("(while-let ");
        self.pattern(pattern);
        self.out.push_str(if unwrap { " unwrap " } else { " " });
        self.expr(value);
        self.out.push(' ');
        self.expr(body);
        self.out.push(')');
    }

    fn try_expr(&mut self, body: &mut Expr, catch: &mut Catch) {
        self.out.push_str("(try ");
        self.expr(body);
        match catch {
            Catch::Arms(arms) => {
                self.out.push_str(" (arms");
                self.arms(arms);
                self.out.push(')');
            }
            Catch::Bind(slot, b) => {
                let _ = write!(self.out, " (bind {slot} ");
                self.expr(b);
                self.out.push(')');
            }
        }
        self.out.push(')');
    }

    fn timeout(&mut self, duration: &mut Expr, body: &mut Expr, else_: Option<&mut Box<Expr>>) {
        self.out.push_str("(timeout ");
        self.expr(duration);
        self.out.push(' ');
        self.expr(body);
        self.opt(else_);
        self.out.push(')');
    }

    fn pair(&mut self, tag: &str, a: &mut Expr, b: &mut Expr) {
        self.out.push('(');
        self.out.push_str(tag);
        self.out.push(' ');
        self.expr(a);
        self.out.push(' ');
        self.expr(b);
        self.out.push(')');
    }

    fn record_parts(&mut self, parts: &mut [RecordPart]) {
        for p in parts {
            match p {
                RecordPart::Field(n, x) => {
                    let start = self.out.len();
                    self.out.push_str(" (field ");
                    self.out.push_str(&quote(n));
                    self.out.push(' ');
                    self.expr(x);
                    self.out.push(')');
                    self.config_field(n, start);
                }
                RecordPart::Spread(x) => {
                    self.out.push_str(" (spread ");
                    self.expr(x);
                    self.out.push(')');
                }
            }
        }
    }

    fn arms(&mut self, arms: &mut [Arm]) {
        for a in arms {
            self.out.push_str(" (arm ");
            self.pattern(&a.pattern);
            match &mut a.guard {
                Some(g) => {
                    self.out.push_str(" (guard ");
                    self.expr(g);
                    self.out.push(')');
                }
                None => self.out.push_str(" -"),
            }
            self.out.push(' ');
            self.expr(&mut a.body);
            self.out.push(')');
        }
    }

    fn prompt_inner(&mut self, parts: &mut [PromptPart]) {
        for p in parts {
            match p {
                PromptPart::Section(kind, xs) => {
                    let start = self.out.len();
                    let _ = write!(self.out, " ({}", kind.name());
                    self.exprs(xs);
                    self.out.push(')');
                    if matches!(kind, crate::SectionKind::System | crate::SectionKind::Instruct)
                        && let Some(report) = &mut self.behavior
                    {
                        report.instructions.push(self.out[start..].trim_start().to_owned());
                    }
                }
                PromptPart::Format(t, _) => {
                    let _ = write!(self.out, " (format {})", quote(t));
                }
                PromptPart::If { cond, then, else_ } => {
                    self.out.push_str(" (if ");
                    self.expr(cond);
                    self.out.push_str(" (then");
                    self.prompt(then);
                    self.out.push_str(") (else");
                    self.prompt(else_);
                    self.out.push_str("))");
                }
                PromptPart::For {
                    pattern,
                    iter,
                    body,
                } => {
                    self.out.push_str(" (for ");
                    self.pattern(pattern);
                    self.out.push(' ');
                    self.expr(iter);
                    self.out.push_str(" (body");
                    self.prompt(body);
                    self.out.push_str("))");
                }
            }
        }
    }

    fn stmt(&mut self, s: &mut Stmt) {
        match s {
            Stmt::Let { pattern, value } => {
                self.out.push_str("(let ");
                self.pattern(pattern);
                self.out.push(' ');
                self.expr(value);
                self.out.push(')');
            }
            Stmt::Var { slot, value } => {
                let _ = write!(self.out, "(var {slot} ");
                self.expr(value);
                self.out.push(')');
            }
            Stmt::Assign {
                slot,
                path,
                op,
                value,
                ..
            } => {
                let op = match op {
                    AssignOp::Set => "=",
                    AssignOp::Add => "+=",
                    AssignOp::Sub => "-=",
                    AssignOp::Mul => "*=",
                    AssignOp::Div => "/=",
                };
                let _ = write!(self.out, "(assign {slot} (path");
                for step in path {
                    match step {
                        PlaceStep::Field(n) => {
                            self.out.push_str(" (field ");
                            self.out.push_str(&quote(n));
                            self.out.push(')');
                        }
                        PlaceStep::Index(x) => {
                            self.out.push_str(" (index ");
                            self.expr(x);
                            self.out.push(')');
                        }
                    }
                }
                let _ = write!(self.out, ") {} ", quote(op));
                self.expr(value);
                self.out.push(')');
            }
            Stmt::Defer(b) => {
                self.out.push_str("(defer ");
                self.expr(b);
                self.out.push(')');
            }
            Stmt::Expr(x) => {
                self.out.push_str("(expr ");
                self.expr(x);
                self.out.push(')');
            }
        }
    }

    fn pattern_inner(&mut self, p: &Pattern) {
        match p {
            Pattern::Wild => self.out.push('_'),
            Pattern::Bind { slot, sub } => {
                let _ = write!(self.out, "(bind {slot}");
                if let Some(q) = sub {
                    self.out.push(' ');
                    self.pattern(q);
                }
                self.out.push(')');
            }
            Pattern::Lit(l) => {
                self.out.push_str("(lit ");
                self.lit(l);
                self.out.push(')');
            }
            Pattern::Variant {
                enum_,
                index,
                fields,
            } => self.variant_pattern(*enum_, *index, fields.as_ref()),
            Pattern::Tuple(ps) => self.patterns("tuple", ps),
            Pattern::List {
                before,
                rest,
                after,
            } => {
                let rest = rest.map(|slot| match slot {
                    Some(s) => format!(" (rest {s})"),
                    None => " (rest)".to_owned(),
                });
                self.list_pattern(before, rest.as_deref(), after);
            }
            Pattern::Record(rp) => self.record_pat(rp),
            Pattern::Or(ps) => self.patterns("or", ps),
        }
    }

    /// `(tag p q ..)`.
    fn patterns(&mut self, tag: &str, ps: &[Pattern]) {
        self.out.push('(');
        self.out.push_str(tag);
        for q in ps {
            self.out.push(' ');
            self.pattern(q);
        }
        self.out.push(')');
    }

    fn variant_pattern(&mut self, enum_: u32, index: u32, fields: Option<&RecordPat>) {
        self.out.push_str("(variant ");
        self.en(enum_);
        let _ = write!(self.out, " {index}");
        if let Some(rp) = fields {
            self.out.push(' ');
            self.record_pat(rp);
        }
        self.out.push(')');
    }

    /// A list pattern: the patterns before the rest, the rest's text (when it has one), the
    /// patterns after it.
    fn list_pattern(&mut self, before: &[Pattern], rest: Option<&str>, after: &[Pattern]) {
        self.out.push_str("(list");
        for q in before {
            self.out.push(' ');
            self.pattern(q);
        }
        self.out.extend(rest);
        for q in after {
            self.out.push(' ');
            self.pattern(q);
        }
        self.out.push(')');
    }

    fn record_pat(&mut self, rp: &RecordPat) {
        self.out.push_str("(record");
        for (n, q) in &rp.fields {
            self.out.push_str(" (");
            self.out.push_str(&quote(n));
            self.out.push(' ');
            self.pattern(q);
            self.out.push(')');
        }
        if rp.rest {
            self.out.push_str(" ..");
        }
        self.out.push(')');
    }
}

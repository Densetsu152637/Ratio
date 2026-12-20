//! Items, signatures, function bodies, blocks and statements.

use super::{Lowerer, Res_, internal};
use crate::ir::{
    AssignOp, Expr, ExprKind, Func, Item, ItemId, ItemKind, Param, Pattern, PlaceStep, Signature,
    Stmt, ToolDecl,
};
use ratio_check::{Key, Res, Ty};
use ratio_names::ModuleId;
use ratio_syntax::ast::{self};
use std::fmt::Write as _;

/// A field's schema refinements, canonically written.
pub(super) fn meta_text(m: &ratio_check::FieldMeta) -> String {
    let mut out = String::new();
    if let Some(d) = &m.description {
        out.push_str("desc=");
        out.push_str(&crate::canon::quote(d));
        out.push(' ');
    }
    if let Some((a, b)) = m.len {
        let _ = write!(out, "len={a},{b} ");
    }
    if let Some((a, b)) = &m.range {
        let _ = write!(
            out,
            "range={},{} ",
            crate::canon::quote(a),
            crate::canon::quote(b)
        );
    }
    if let Some(p) = &m.pattern {
        out.push_str("pattern=");
        out.push_str(&crate::canon::quote(p));
        out.push(' ');
    }
    if let Some(x) = &m.example {
        out.push_str("example=");
        out.push_str(&crate::canon::quote(x));
        out.push(' ');
    }
    out.trim_end().to_owned()
}

/// A written type, canonically spaced (for `format` sections).
pub(super) fn type_text(t: &ast::Type) -> String {
    let mut out = String::new();
    write_type(t, &mut out, 0);
    out
}

fn write_type(t: &ast::Type, out: &mut String, depth: usize) {
    use ast::TypeKind as T;
    if depth > 256 {
        out.push('…');
        return;
    }
    let list = |ts: &[ast::Type], out: &mut String| {
        for (i, x) in ts.iter().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            write_type(x, out, depth + 1);
        }
    };
    match &t.kind {
        T::Error => out.push('?'),
        T::Named { path, args } => {
            let names: Vec<&str> = path.iter().map(|i| i.name.as_str()).collect();
            out.push_str(&names.join("."));
            if !args.is_empty() {
                out.push('<');
                list(args, out);
                out.push('>');
            }
        }
        T::List(x) => {
            out.push('[');
            write_type(x, out, depth + 1);
            out.push(']');
        }
        T::Record(fields) => {
            out.push('{');
            for (i, f) in fields.iter().enumerate() {
                out.push_str(if i > 0 { ", " } else { " " });
                out.push_str(&f.name.name);
                if f.optional {
                    out.push('?');
                }
                out.push_str(": ");
                write_type(&f.ty, out, depth + 1);
            }
            out.push_str(" }");
        }
        T::Tuple(ts) => {
            out.push('(');
            list(ts, out);
            out.push(')');
        }
        T::Fn { params, ret } | T::Harness { params, ret } => {
            out.push_str(if matches!(t.kind, T::Fn { .. }) {
                "fn("
            } else {
                "harness("
            });
            list(params, out);
            out.push_str(") -> ");
            write_type(ret, out, depth + 1);
        }
        T::Option(x) => {
            write_type(x, out, depth + 1);
            out.push('?');
        }
    }
}

/// A tool's description: its documentation lines, each without its one leading space, joined
/// by line ends.
fn tool_description(docs: &[ast::Doc]) -> String {
    docs.iter()
        .map(|d| d.text.strip_prefix(' ').unwrap_or(&d.text))
        .collect::<Vec<_>>()
        .join("\n")
}

impl Lowerer<'_> {
    pub(super) fn item(&mut self, index: usize, item: &ast::Item) -> Res_<Option<Item>> {
        let attrs = item.attrs.iter().map(|a| a.name.name.clone()).collect();
        let mut test = None;
        let (name, kind) = match &item.kind {
            ast::ItemKind::Fn(d) => (
                d.name.name.clone(),
                ItemKind::Fn(self.func(&d.params, &d.body, d.where_.as_ref())?),
            ),
            ast::ItemKind::Harness(d) => {
                // The declared configuration is evaluated with the parameters bound, in the
                // harness's own frame (chapter 04), so it is lowered in that frame.
                self.push_frame();
                let params = self.params(&d.params)?;
                let config = match &d.config {
                    Some(c) => Some(self.record_lit(c, c.span)?),
                    None => None,
                };
                let body = self.body(&d.body, d.where_.as_ref())?;
                let frame = self.pop_frame()?;
                let func = Func {
                    params,
                    slots: frame.next,
                    captures: frame.captures,
                    body,
                };
                let tool = d.tool.then(|| ToolDecl {
                    name: self.loaded.modules[self.module.0]
                        .package
                        .name
                        .tool_name(&d.name.name),
                    description: tool_description(&item.docs),
                });
                (
                    d.name.name.clone(),
                    ItemKind::Harness { func, config, tool },
                )
            }
            ast::ItemKind::Prompt(d) => {
                self.push_frame();
                let params = self.params(&d.params)?;
                let body = self.prompt_expr(&d.body)?;
                let frame = self.pop_frame()?;
                (
                    d.name.name.clone(),
                    ItemKind::Prompt(Func {
                        params,
                        slots: frame.next,
                        captures: Vec::new(),
                        body,
                    }),
                )
            }
            ast::ItemKind::Const(d) => {
                self.push_frame();
                let value = self.expr(&d.value)?;
                let frame = self.pop_frame()?;
                (
                    d.name.name.clone(),
                    ItemKind::Const {
                        value,
                        slots: frame.next,
                    },
                )
            }
            ast::ItemKind::State(d) => {
                self.push_frame();
                let value = self.expr(&d.value)?;
                let frame = self.pop_frame()?;
                (
                    "state".to_owned(),
                    ItemKind::State {
                        value,
                        slots: frame.next,
                    },
                )
            }
            // A test, with tests on: a nullary function of its module (the overlay), so it sees
            // the module's private items as it was checked to.
            ast::ItemKind::Test(d) if self.tests => {
                test = Some(ratio_names::plain_text(&d.name).unwrap_or_default());
                (
                    format!("test@{index}"),
                    ItemKind::Fn(self.func(&[], &d.body, None)?),
                )
            }
            ast::ItemKind::Import(_)
            | ast::ItemKind::Type(_)
            | ast::ItemKind::Enum(_)
            | ast::ItemKind::Test(_)
            // An obligation is in the package's form as its guarantee line (`canon`).
            | ast::ItemKind::Obligation(_) => return Ok(None),
        };
        Ok(Some(Item {
            name,
            public: item.public,
            attrs,
            kind,
            test,
        }))
    }

    /// Records the signature of harness `index` of module `module`.
    pub(super) fn signature(
        &mut self,
        module: usize,
        index: usize,
        item: &ast::Item,
        decl: &ast::HarnessDecl,
    ) -> Res_<()> {
        let Some(Some(ty)) = self
            .checked
            .table(ModuleId(module))
            .map(|t| t.items.get(index).copied().flatten())
        else {
            return internal("a harness without a type");
        };
        let Ty::Harness(ps, ret) = self.checked.types.get(ty).clone() else {
            return internal("a harness whose type is not a harness type");
        };
        let mut params = Vec::with_capacity(ps.len());
        for (p, t) in decl.params.iter().zip(ps.iter()) {
            params.push((
                p.name.name.clone(),
                self.type_index(*t)?,
                p.default.is_some(),
            ));
        }
        let returns = self.type_index(ret)?;
        self.prog.signatures.push(Signature {
            item: ItemId {
                module: u32::try_from(module).unwrap_or(u32::MAX),
                item: u32::try_from(index).unwrap_or(u32::MAX),
            },
            public: item.public,
            entry: item
                .attrs
                .iter()
                .map(|a| a.name.name.as_str())
                .find(|a| matches!(*a, "turn" | "task"))
                .map(str::to_owned),
            params,
            returns,
        });
        Ok(())
    }

    fn params(&mut self, params: &[ast::Param]) -> Res_<Vec<Param>> {
        let mut out = Vec::with_capacity(params.len());
        for p in params {
            let slot = self.bound_at(p.name.span)?;
            out.push(Param {
                pattern: Pattern::Bind { slot, sub: None },
                default: None,
            });
        }
        // Defaults may read earlier parameters, so they are lowered once all are bound.
        for (p, param) in params.iter().zip(out.iter_mut()) {
            if let Some(d) = &p.default {
                param.default = Some(self.expr(d)?);
            }
        }
        Ok(out)
    }

    pub(super) fn func(
        &mut self,
        params: &[ast::Param],
        body: &ast::Block,
        where_: Option<&ast::Block>,
    ) -> Res_<Func> {
        self.push_frame();
        let params = self.params(params)?;
        let body = self.body(body, where_)?;
        let frame = self.pop_frame()?;
        Ok(Func {
            params,
            slots: frame.next,
            captures: frame.captures,
            body,
        })
    }

    /// An item's body: its `where` bindings first, in written order, then the body's
    /// statements, in one block.
    fn body(&mut self, b: &ast::Block, where_: Option<&ast::Block>) -> Res_<Expr> {
        let Some(w) = where_ else {
            return self.block(b);
        };
        let mut stmts = Vec::with_capacity(w.stmts.len() + b.stmts.len());
        for s in w.stmts.iter().chain(&b.stmts) {
            stmts.push(self.stmt(s)?);
        }
        Ok(self.expr_of(ExprKind::Block(stmts), b.span))
    }

    pub(super) fn block(&mut self, b: &ast::Block) -> Res_<Expr> {
        let mut stmts = Vec::with_capacity(b.stmts.len());
        for s in &b.stmts {
            stmts.push(self.stmt(s)?);
        }
        Ok(self.expr_of(ExprKind::Block(stmts), b.span))
    }

    pub(super) fn stmt(&mut self, s: &ast::Stmt) -> Res_<Stmt> {
        Ok(match &s.kind {
            ast::StmtKind::Let { pattern, value, .. } => {
                let value = self.expr(value)?;
                let pattern = self.pattern(pattern, None)?;
                Stmt::Let { pattern, value }
            }
            ast::StmtKind::Var { name, value, .. } => {
                let value = self.expr(value)?;
                let slot = self.bound_at(name.span)?;
                Stmt::Var { slot, value }
            }
            ast::StmtKind::Assign { target, op, value } => {
                let mut steps = Vec::new();
                let mut root = target;
                loop {
                    match &root.kind {
                        ast::ExprKind::Member { object, name, .. } => {
                            steps.push(PlaceStep::Field(name.name.clone()));
                            root = object;
                        }
                        ast::ExprKind::Index { object, index } => {
                            steps.push(PlaceStep::Index(self.expr(index)?));
                            root = object;
                        }
                        ast::ExprKind::Paren(inner) => root = inner,
                        _ => break,
                    }
                }
                steps.reverse();
                let slot = match self.table().res.get(&Key::from(root.span)).cloned() {
                    Some(Res::Local(id)) => self.local(id)?,
                    _ => return internal("an assignment to something that is not a local"),
                };
                let op = match op {
                    ast::AssignOp::Set => AssignOp::Set,
                    ast::AssignOp::Add => AssignOp::Add,
                    ast::AssignOp::Sub => AssignOp::Sub,
                    ast::AssignOp::Mul => AssignOp::Mul,
                    ast::AssignOp::Div => AssignOp::Div,
                };
                let value = self.expr(value)?;
                Stmt::Assign {
                    slot,
                    path: steps,
                    op,
                    value,
                    loc: self.loc(s.span),
                }
            }
            ast::StmtKind::Defer(b) => Stmt::Defer(self.block(b)?),
            ast::StmtKind::Expr(e) => Stmt::Expr(self.expr(e)?),
            ast::StmtKind::Bind { .. } => return internal("a bind outside a chain block"),
        })
    }
}

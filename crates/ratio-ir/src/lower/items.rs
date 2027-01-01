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

/// `ts` written comma-separated.
fn write_list(ts: &[ast::Type], out: &mut String, depth: usize) {
    for (i, x) in ts.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        write_type(x, out, depth + 1);
    }
}

fn write_record(fields: &[ast::FieldType], out: &mut String, depth: usize) {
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

fn write_type(t: &ast::Type, out: &mut String, depth: usize) {
    use ast::TypeKind as T;
    if depth > 256 {
        out.push('…');
        return;
    }
    match &t.kind {
        T::Error => out.push('?'),
        T::Named { path, args } => {
            let names: Vec<&str> = path.iter().map(|i| i.name.as_str()).collect();
            out.push_str(&names.join("."));
            if !args.is_empty() {
                out.push('<');
                write_list(args, out, depth);
                out.push('>');
            }
        }
        T::List(x) => {
            out.push('[');
            write_type(x, out, depth + 1);
            out.push(']');
        }
        T::Record(fields) => write_record(fields, out, depth),
        T::Tuple(ts) => {
            out.push('(');
            write_list(ts, out, depth);
            out.push(')');
        }
        T::Fn { params, ret } | T::Harness { params, ret } => {
            out.push_str(if matches!(t.kind, T::Fn { .. }) {
                "fn("
            } else {
                "harness("
            });
            write_list(params, out, depth);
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
            ast::ItemKind::Harness(d) => (d.name.name.clone(), self.harness_item(d, &item.docs)?),
            ast::ItemKind::Slot(d) => (d.name.name.clone(), self.slot_item(index, d)?),
            ast::ItemKind::Prompt(d) => (d.name.name.clone(), self.prompt_item(d)?),
            ast::ItemKind::Const(d) => {
                let (value, slots) = self.value_item(&d.value)?;
                let ty = self.table().items[index];
                let tune = ty.and_then(|ty| ratio_check::tune::Tune::from_decl(d, &self.checked.types, ty));
                let tune_type = if tune.as_ref().is_some_and(|tune| matches!(
                    tune.range, ratio_check::tune::Range::Enum { .. } | ratio_check::tune::Range::List { .. }
                )) {
                    ty.map(|ty| self.type_index(ty)).transpose()?
                } else {
                    None
                };
                (d.name.name.clone(), ItemKind::Const { value, slots, tune, tune_type })
            }
            ast::ItemKind::State(d) => {
                let (value, slots) = self.value_item(&d.value)?;
                ("state".to_owned(), ItemKind::State { value, slots })
            }
            // A test, with tests on: a nullary function of its module (the overlay), so it sees
            // the module's private items as it was checked to.
            ast::ItemKind::Test(d) if self.tests => {
                test = Some(ratio_names::plain_text(&d.name).unwrap_or_default());
                #[cfg(feature = "r6-token-pilot")]
                {
                    self.in_test_body = true;
                }
                let body = self.func(&[], &d.body, None);
                #[cfg(feature = "r6-token-pilot")]
                {
                    self.in_test_body = false;
                }
                (format!("test@{index}"), ItemKind::Fn(body?))
            }
            ast::ItemKind::Import(_)
            | ast::ItemKind::Type(_)
            | ast::ItemKind::Enum(_)
            | ast::ItemKind::Test(_)
            // An obligation is in the package's form as its guarantee line (`canon`).
            | ast::ItemKind::Protocol(_)
            | ast::ItemKind::Obligation(_) => return Ok(None),
        };
        if item.public && matches!(&item.kind, ast::ItemKind::Fn(_) | ast::ItemKind::Harness(_)) {
            let required = match &item.kind {
                ast::ItemKind::Fn(decl) => {
                    decl.params.iter().map(|p| p.default.is_none()).collect()
                }
                ast::ItemKind::Harness(decl) => {
                    decl.params.iter().map(|p| p.default.is_none()).collect()
                }
                _ => Vec::new(),
            };
            let signature = self.workflow_signature(index, required)?;
            self.prog.workflow_signatures.push(signature);
        }
        Ok(Some(Item {
            name,
            public: item.public,
            attrs,
            kind,
            test,
        }))
    }

    fn workflow_signature(
        &mut self,
        index: usize,
        required: Vec<bool>,
    ) -> Res_<crate::ir::WorkflowSignature> {
        let item = crate::ir::ItemId {
            module: u32::try_from(self.module.0).unwrap_or(u32::MAX),
            item: u32::try_from(index).unwrap_or(u32::MAX),
        };
        let Some(ty) = self.table().items.get(index).copied().flatten() else {
            return Ok(crate::ir::WorkflowSignature {
                item,
                input_digest: None,
                input_types: Vec::new(),
                required,
                output_digest: None,
                output_type: None,
                capabilities: Vec::new(),
                errors: Vec::new(),
            });
        };
        let (params, returns) = match self.checked.types.get(ty) {
            Ty::Fn(params, returns) | Ty::Harness(params, returns) => (params.clone(), *returns),
            _ => {
                return Ok(crate::ir::WorkflowSignature {
                    item,
                    input_digest: None,
                    input_types: Vec::new(),
                    required,
                    output_digest: None,
                    output_type: None,
                    capabilities: Vec::new(),
                    errors: Vec::new(),
                });
            }
        };
        let mut types = self.checked.types.clone();
        let input_digest = params
            .iter()
            .map(|param| ratio_check::canonical_form(&mut types, *param).ok())
            .collect::<Option<Vec<_>>>()
            .map(|schemas| {
                let mut bytes = Vec::new();
                for (index, schema) in schemas.into_iter().enumerate() {
                    bytes.extend_from_slice(&(schema.len() as u64).to_be_bytes());
                    bytes.extend_from_slice(schema.as_bytes());
                    bytes.push(u8::from(required.get(index).copied().unwrap_or(false)));
                }
                ratio_check::sha256(&bytes)
            });
        let output_digest = ratio_check::canonical_form(&mut types, returns)
            .ok()
            .map(|schema| ratio_check::sha256(schema.as_bytes()));
        let input_types = params
            .iter()
            .map(|param| self.type_index(*param))
            .collect::<Res_<Vec<_>>>()?;
        let output_type = self.type_index(returns)?;
        let mut capabilities = self
            .checked
            .summary(self.module, index)
            .map(|summary| {
                let mut values = summary
                    .effects
                    .names()
                    .into_iter()
                    .map(str::to_owned)
                    .collect::<Vec<_>>();
                values.extend(summary.tools.iter().map(|tool| format!("tool:{tool}")));
                values
            })
            .unwrap_or_default();
        capabilities.sort();
        capabilities.dedup();
        Ok(crate::ir::WorkflowSignature {
            item,
            input_digest,
            input_types,
            required,
            output_digest,
            output_type: Some(output_type),
            capabilities,
            errors: Vec::new(),
        })
    }

    /// A harness: the declared configuration is evaluated with the parameters bound, in the
    /// harness's own frame (chapter 04), so it is lowered in that frame.
    fn harness_item(&mut self, d: &ast::HarnessDecl, docs: &[ast::Doc]) -> Res_<ItemKind> {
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
            description: tool_description(docs),
        });
        Ok(ItemKind::Harness { func, config, tool })
    }

    fn slot_item(&mut self, index: usize, decl: &ast::SlotDecl) -> Res_<ItemKind> {
        let Some(default) = self.table().slot_defaults.get(&index) else {
            return internal("a slot without a default");
        };
        let ratio_check::Origin::Module(module) = default.origin else {
            return internal("a slot pointing to a builtin");
        };
        let default = ItemId {
            module: u32::try_from(module.0).unwrap_or(u32::MAX),
            item: u32::try_from(default.index).unwrap_or(u32::MAX),
        };
        let Some(ty) = self.table().items[index] else {
            return internal("a slot without a type");
        };
        Ok(ItemKind::Slot {
            default,
            protocol: decl.protocol.name.clone(),
            contract: self.type_index(ty)?,
            tune_rules: self.slot_tune_rules.take(),
        })
    }

    fn prompt_item(&mut self, d: &ast::PromptDecl) -> Res_<ItemKind> {
        self.push_frame();
        let params = self.params(&d.params)?;
        let body = self.prompt_expr(&d.body)?;
        let frame = self.pop_frame()?;
        Ok(ItemKind::Prompt(Func {
            params,
            slots: frame.next,
            captures: Vec::new(),
            body,
        }))
    }

    /// A constant's or state's initial value, lowered in a frame of its own, and the slots it
    /// uses.
    fn value_item(&mut self, value: &ast::Expr) -> Res_<(Expr, u32)> {
        self.push_frame();
        let value = self.expr(value)?;
        let frame = self.pop_frame()?;
        Ok((value, frame.next))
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
        let params = decl
            .params
            .iter()
            .zip(&ps)
            .map(|(p, t)| {
                Ok((
                    p.name.name.clone(),
                    self.type_index(*t)?,
                    p.default.is_some(),
                ))
            })
            .collect::<Res_<Vec<_>>>()?;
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
        let mut out = params
            .iter()
            .map(|p| {
                let slot = self.bound_at(p.name.span)?;
                Ok(Param {
                    pattern: Pattern::Bind { slot, sub: None },
                    default: None,
                })
            })
            .collect::<Res_<Vec<_>>>()?;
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
        let stmts = w
            .stmts
            .iter()
            .chain(&b.stmts)
            .map(|s| self.stmt(s))
            .collect::<Res_<Vec<_>>>()?;
        Ok(self.expr_of(ExprKind::Block(stmts), b.span))
    }

    pub(super) fn block(&mut self, b: &ast::Block) -> Res_<Expr> {
        let stmts = b
            .stmts
            .iter()
            .map(|s| self.stmt(s))
            .collect::<Res_<Vec<_>>>()?;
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

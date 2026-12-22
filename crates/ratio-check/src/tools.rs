//! The rules of `tool` declarations (R-HL/S1; chapter 06, *Ratio tools*; `C0060`).
//!
//! A `tool` is a `pub`, non-entry harness a model can call as a tool, by the name
//! `ratio__<package>__<tool>`. It is a specialisation of `run_harness`'s path and inherits its
//! rules: every argument a model writes is decoded deep-`Untrusted` through the parameter's
//! schema, so no parameter type may hold trusted text (`Str`, `UserText`, `Brief`,
//! `TrustedPrompt`), a secret or a `Quote`, and each must have a JSON form. Its result goes back
//! to the model as a tool result, so it must have a JSON form too and hold no secret. Its name
//! must fit model APIs (at most 64 bytes) and be the program's only tool by that name, so a call
//! names one tool. These rules hold for every source, `std`, user and authored alike.

use std::collections::HashMap;

use ratio_names::{MAX_TOOL_NAME, ModuleId};
use ratio_syntax::Span;
use ratio_syntax::ast::ItemKind;

use crate::check::Checker;
use crate::diag::Code;
use crate::tables::Origin;
use crate::types::{Ty, TypeId};

impl Checker<'_> {
    /// `C0060` on every `tool` item of the load.
    pub(crate) fn tool_rules(&mut self) {
        let loaded = self.loaded;
        let mut names: HashMap<String, (ModuleId, Span)> = HashMap::new();
        for (m, module) in loaded.modules.iter().enumerate() {
            if !self.checked.get(m).copied().unwrap_or(false) {
                continue;
            }
            let m = ModuleId(m);
            for (index, item) in module.ast.items.iter().enumerate() {
                let ItemKind::Harness(decl) = &item.kind else {
                    continue;
                };
                if !decl.tool {
                    continue;
                }
                let name = &decl.name.name;
                let at = decl.name.span;
                let mut problems: Vec<(Span, String)> = Vec::new();
                if !item.public {
                    problems.push((
                        at,
                        format!("the tool `{name}` must be `pub`: it is offered to models"),
                    ));
                }
                for attr in &item.attrs {
                    if matches!(attr.name.name.as_str(), "turn" | "task") {
                        problems.push((
                            attr.span,
                            format!(
                                "the tool `{name}` may not be an entry (`@{}`): a model calls it \
                                 as a function",
                                attr.name.name
                            ),
                        ));
                    }
                }
                // A missing result type is every harness's `C0024` already.
                if self.engine_tool_named(name) {
                    problems.push((
                        at,
                        format!(
                            "the tool `{name}` has the name of an engine tool: in a `ToolSet` the \
                             bare name would mean this tool, not the engine's; rename it"
                        ),
                    ));
                }
                let qualified = module.package.name.tool_name(name);
                if qualified.len() > MAX_TOOL_NAME {
                    problems.push((
                        at,
                        format!(
                            "the tool `{name}` is offered as `{qualified}`, which is longer than \
                             {MAX_TOOL_NAME} bytes"
                        ),
                    ));
                }
                match names.get(&qualified) {
                    Some(&(other, _)) => problems.push((
                        at,
                        format!(
                            "the tool `{name}` is offered as `{qualified}`, which a tool in `{}` \
                             is offered as too",
                            loaded.modules[other.0].describe()
                        ),
                    )),
                    None => {
                        names.insert(qualified, (m, at));
                    }
                }
                self.tool_type_problems(m, index, decl, &mut problems);
                for (span, message) in problems {
                    self.report(Origin::Module(m), Code::ToolDecl, span, message);
                }
            }
        }
    }

    /// The problems of a tool's parameter and result types (item `index` of module `m`).
    fn tool_type_problems(
        &mut self,
        m: ModuleId,
        index: usize,
        decl: &ratio_syntax::ast::HarnessDecl,
        problems: &mut Vec<(Span, String)>,
    ) {
        let name = &decl.name.name;
        let at = decl.name.span;
        let ty = self
            .tables
            .get(m.0)
            .and_then(|t| t.items.get(index).copied().flatten());
        if let Some(ty) = ty
            && let Ty::Harness(params, ret) = self.types.get(ty).clone()
        {
            for (p, t) in decl.params.iter().zip(params.iter()) {
                if let Some(why) = self.tool_param_problem(*t) {
                    problems.push((
                        p.span,
                        format!(
                            "the tool `{name}` cannot be offered to models: its \
                             parameter `{}` {why}",
                            p.name.name
                        ),
                    ));
                }
            }
            if decl.ret.is_some()
                && let Some(why) = self.tool_result_problem(ret)
            {
                let span = decl.ret.as_ref().map_or(at, |r| r.span);
                problems.push((
                    span,
                    format!("the tool `{name}` cannot be offered to models: its result {why}"),
                ));
            }
        }
    }

    /// Whether `name` is an engine tool's: a built-in of the `tools` module, or a tool a
    /// built-in's `@tool(…)` names.
    fn engine_tool_named(&self, name: &str) -> bool {
        self.std.iter().any(|m| {
            (m.name == "tools" && m.scope.contains_key(name))
                || m.module.items.iter().any(|i| {
                    crate::builtins::attr_words(&i.attrs, "tool")
                        .iter()
                        .any(|w| w == name)
                })
        })
    }

    /// Why a tool parameter of type `t` cannot take a model's argument, if it cannot: the
    /// `run_harness` rules (chapter 07, "Harnesses reached by models").
    fn tool_param_problem(&mut self, t: TypeId) -> Option<String> {
        if self.types.holds_locked(t) {
            return Some(
                "holds a `Locked`, which only commitment-checked refinement returns".to_owned(),
            );
        }
        if let Err(why) = crate::schema::schema_able(&mut self.types, t) {
            return Some(format!("has no JSON form a model could write ({why})"));
        }
        if self.types.secret_inside(t) {
            return Some("is a `Secret`, which a model's JSON never is".to_owned());
        }
        if self.types.holds_quote(t) {
            return Some(
                "holds a `Quote`, which a model's JSON cannot give: only checking a reply \
                 against its evidence makes one"
                    .to_owned(),
            );
        }
        if self.types.holds_computed(t) {
            return Some(
                "holds a `Computed`, which a model's JSON cannot give: only an evaluator makes \
                 one"
                .to_owned(),
            );
        }
        if self.types.holds_trusted_text(t) {
            return Some(format!(
                "holds trusted text (`{}`), but every argument a model writes is untrusted: take \
                 it as `Untrusted<…>`",
                self.types.display(t)
            ));
        }
        None
    }

    /// Why a tool's result of type `t` cannot go back to a model, if it cannot.
    fn tool_result_problem(&mut self, t: TypeId) -> Option<String> {
        if let Err(why) = crate::schema::schema_able(&mut self.types, t) {
            return Some(format!("has no JSON form to show the model ({why})"));
        }
        if self.types.secret_inside(t) {
            return Some("holds a `Secret`, which never goes back to a model".to_owned());
        }
        None
    }
}

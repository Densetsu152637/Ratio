//! Preparing a lowered program: the tables, the numbering of items and the fast paths.

use std::collections::HashMap;
use std::sync::Arc;

use ratio_ir as ir;

use crate::value::Layout;

use super::error::PrepareError;
use super::fast::{FastBody, fast_body};
use super::inplace::in_place_calls;
use super::items::{PEnum, PItem, PItemKind, PVariant, Runtime};
use super::nodes::FuncKind;
use super::preparer::Preparer;
use super::program::{LoadedPackage, Prepared};

/// Prepares a lowered program.
///
/// # Errors
///
/// When the program lacks the prelude enums (a lowering bug) or is too deep for the stack.
pub fn prepare(program: &ir::Program) -> Result<Arc<Prepared>, PrepareError> {
    crate::stack::run(|max_depth| prepare_on(program, max_depth))
        .unwrap_or(Err(PrepareError::TooDeep))
        .map(Arc::new)
}

/// The fast paths are on, except in a debug build run with `RATIO_FAST_PATHS=off` (how the
/// test suites run against the general walk).
fn fast_paths_default() -> bool {
    !(cfg!(debug_assertions) && std::env::var("RATIO_FAST_PATHS").is_ok_and(|v| v == "off"))
}

pub(super) fn layout_from(types: &[ir::Type], ty: u32) -> Arc<Layout> {
    let names = match types.get(ty as usize) {
        Some(ir::Type::Record(fields)) => {
            fields.iter().map(|f| Arc::from(f.name.as_str())).collect()
        }
        _ => Box::default(),
    };
    Arc::new(Layout { names })
}

/// The prepared form of each of the program's enums, in order.
fn enums_of(program: &ir::Program) -> Vec<PEnum> {
    program
        .enums
        .iter()
        .map(|e| PEnum {
            name: Arc::from(e.name.as_str()),
            params: e.params.clone(),
            unit_only: e.unit_only(),
            variants: e
                .variants
                .iter()
                .map(|v| PVariant {
                    name: Arc::from(v.name.as_str()),
                    json: Arc::from(ratio_check::snake_case(&v.name).as_str()),
                    payload: v.payload.map(|t| layout_from(&program.types, t)),
                    payload_ty: v.payload,
                })
                .collect(),
        })
        .collect()
}

/// The prelude enums and layouts the interpreter builds values of.
fn runtime_of(program: &ir::Program) -> Result<Runtime, PrepareError> {
    let find = |name: &'static str| {
        program
            .enums
            .iter()
            .position(|e| e.origin == "prelude" && e.name == name)
            .and_then(|i| u32::try_from(i).ok())
            .ok_or(PrepareError::MissingRuntime(name))
    };
    Ok(Runtime {
        error_kind: find("ErrorKind")?,
        budget_kind: find("BudgetKind")?,
        denied_by: find("DeniedBy")?,
        result: find("Result")?,
        diff_op: find("DiffOp")?,
        json_type: find("JsonType")?,
        violation: Arc::new(Layout {
            names: ["message", "pointer"].into_iter().map(Arc::from).collect(),
        }),
        error: Arc::new(Layout {
            names: ["data", "kind", "message", "site"]
                .into_iter()
                .map(Arc::from)
                .collect(),
        }),
        site: Arc::new(Layout {
            names: ["column", "file", "frame", "line"]
                .into_iter()
                .map(Arc::from)
                .collect(),
        }),
        prelude_enums: program
            .enums
            .iter()
            .enumerate()
            .filter(|(_, e)| e.origin == "prelude")
            .filter_map(|(i, e)| Some((e.name.clone(), u32::try_from(i).ok()?)))
            .collect(),
    })
}

/// A prepared program whose node, pattern, function, item and prompt tables are empty, to be
/// filled by the walk.
fn skeleton(program: &ir::Program, enums: Vec<PEnum>, rt: Runtime) -> Prepared {
    Prepared {
        nodes: Vec::new(),
        pats: Vec::new(),
        funcs: Vec::new(),
        items: Vec::new(),
        prompts: Vec::new(),
        enums,
        types: program.types.clone(),
        modules: program
            .modules
            .iter()
            .map(|m| (Arc::from(m.package.as_str()), Arc::from(m.path.as_str())))
            .collect(),
        lite: program.modules.iter().map(|m| m.lite).collect(),
        hashes: program
            .modules
            .iter()
            .map(|m| {
                program
                    .packages
                    .iter()
                    .find(|pk| pk.name == m.package)
                    .map_or([0; 32], |pk| pk.hash)
            })
            .collect(),
        closures: {
            let mut c: Vec<LoadedPackage> = program
                .packages
                .iter()
                .map(|pk| (Arc::from(pk.name.as_str()), pk.closure_hash))
                .collect();
            c.sort();
            c
        },
        signatures: HashMap::new(),
        workflow_signatures: HashMap::new(),
        tools: std::collections::BTreeMap::new(),
        authored: program
            .packages
            .iter()
            .filter(|pk| pk.authored)
            .map(|pk| Arc::from(pk.name.as_str()))
            .collect(),
        declared: std::collections::BTreeMap::new(),
        task_entries: std::collections::HashSet::new(),
        rt,
        by_name: HashMap::new(),
        by_package: HashMap::new(),
        slot_tune_selection: None,
        tunes: HashMap::new(),
        root: program.packages.first().map(|pk| pk.name.clone()),
        states: HashMap::new(),
        digests: std::sync::Mutex::new(HashMap::new()),
        in_place: HashMap::new(),
        fast: fast_paths_default(),
    }
}

fn prepare_on(program: &ir::Program, max_depth: usize) -> Result<Prepared, PrepareError> {
    let enums = enums_of(program);
    let rt = runtime_of(program)?;
    let mut p = Preparer {
        program,
        out: skeleton(program, enums, rt),
        item_index: HashMap::new(),
        depth: 0,
        max_depth,
        too_deep: false,
    };
    p.number_items();
    for signature in &program.workflow_signatures {
        if let Some(index) = p.item_index.get(&signature.item) {
            p.out.workflow_signatures.insert(*index, signature.clone());
        }
    }
    p.out.slot_tune_selection = super::slots::SlotTuneSelection::new(program, &p.item_index);
    p.prepare_items();
    p.record_signatures();
    let tools = p.tool_decls();
    let mut out = p.finish()?;
    out.tools = crate::ratio_tools::tool_table(&out, tools)?;
    Ok(out)
}

impl Preparer<'_> {
    /// Numbers the items first, so references resolve whatever their order.
    fn number_items(&mut self) {
        for (mi, m) in self.program.modules.iter().enumerate() {
            for (ii, item) in m.items.iter().enumerate() {
                if item.is_some() {
                    let index = u32::try_from(self.item_index.len()).unwrap_or(u32::MAX);
                    self.item_index.insert(
                        ir::ItemId {
                            module: u32::try_from(mi).unwrap_or(u32::MAX),
                            item: u32::try_from(ii).unwrap_or(u32::MAX),
                        },
                        index,
                    );
                }
            }
        }
    }

    /// Prepares every item and registers it by name and by package.
    fn prepare_items(&mut self) {
        let program = self.program;
        for (mi, m) in program.modules.iter().enumerate() {
            for item in m.items.iter().flatten() {
                let module = u32::try_from(mi).unwrap_or(u32::MAX);
                let kind = self.item_kind(item);
                let index = u32::try_from(self.out.items.len()).unwrap_or(u32::MAX);
                if matches!(kind, PItemKind::State { .. }) {
                    self.out.states.insert(Arc::from(m.package.as_str()), index);
                }
                self.out
                    .by_name
                    .insert((m.path.clone(), item.name.clone()), index);
                self.out.by_package.insert(
                    (m.package.clone(), m.path.clone(), item.name.clone()),
                    index,
                );
                if let ir::ItemKind::Const {
                    tune: Some(tune),
                    tune_type,
                    ..
                } = &item.kind
                    && tune.evolvable
                {
                    self.out
                        .tunes
                        .insert((m.package.clone(), item.name.clone()), (index, *tune_type));
                }
                let _ = module;
                self.out.items.push(PItem { kind });
            }
        }
    }

    /// The prepared kind of one item: its function, or its constant or state initialiser.
    fn item_kind(&mut self, item: &ir::Item) -> PItemKind {
        let name: Arc<str> = Arc::from(item.name.as_str());
        match &item.kind {
            ir::ItemKind::Fn(f) => PItemKind::Func(self.func(f, FuncKind::Fn, Arc::clone(&name))),
            ir::ItemKind::Harness { func, config, .. } => {
                let f = self.func(func, FuncKind::Harness, Arc::clone(&name));
                let config = config.as_ref().map(|c| self.config_expr(c));
                self.out.funcs[f as usize].config = config;
                PItemKind::Func(f)
            }
            ir::ItemKind::Slot { default, .. } => {
                let index = self.item_index.get(default).copied().unwrap_or(u32::MAX);
                PItemKind::Slot {
                    default: index,
                    selected: index,
                }
            }
            ir::ItemKind::Prompt(f) => {
                PItemKind::Func(self.func(f, FuncKind::Prompt, Arc::clone(&name)))
            }
            ir::ItemKind::Const { value, slots, .. } => PItemKind::Const {
                node: self.expr(value),
                slots: *slots,
            },
            ir::ItemKind::State { value, slots } => PItemKind::State {
                node: self.expr(value),
                slots: *slots,
            },
        }
    }

    /// Each `tool` declaration (R-HL/S1) with its harness's item index.
    fn tool_decls(&self) -> Vec<(u32, ir::ToolDecl)> {
        let mut out = Vec::new();
        for (mi, m) in self.program.modules.iter().enumerate() {
            for (ii, item) in m.items.iter().enumerate() {
                let Some(ir::Item {
                    kind:
                        ir::ItemKind::Harness {
                            tool: Some(decl), ..
                        },
                    ..
                }) = item
                else {
                    continue;
                };
                let id = ir::ItemId {
                    module: u32::try_from(mi).unwrap_or(u32::MAX),
                    item: u32::try_from(ii).unwrap_or(u32::MAX),
                };
                if let Some(&index) = self.item_index.get(&id) {
                    out.push((index, decl.clone()));
                }
            }
        }
        out
    }

    /// Records each signature against its item, and the packages' task entries.
    fn record_signatures(&mut self) {
        let program = self.program;
        for sig in &program.signatures {
            if let Some(&index) = self.item_index.get(&sig.item) {
                self.out.signatures.insert(index, sig.clone());
            }
            let module = program.modules.get(sig.item.module as usize);
            let item = module.and_then(|m| m.items.get(sig.item.item as usize)?.as_ref());
            if let (Some(m), Some(item)) = (module, item)
                && sig.entry.as_deref() == Some("task")
            {
                self.out.task_entries.insert((
                    Arc::from(m.package.as_str()),
                    Arc::from(format!("{}::{}", m.path, item.name)),
                ));
            }
        }
    }

    /// The prepared program, once walked: refused when the tree was too deep, else with the
    /// fast bodies of its simple functions and its in-place calls.
    fn finish(self) -> Result<Prepared, PrepareError> {
        if self.too_deep {
            return Err(PrepareError::TooDeep);
        }
        let mut out = self.out;
        let fast: Vec<Option<FastBody>> = out.funcs.iter().map(|f| fast_body(&out, f)).collect();
        for (f, body) in out.funcs.iter_mut().zip(fast) {
            f.fast = body;
        }
        out.in_place = in_place_calls(&out);
        Ok(out)
    }
}

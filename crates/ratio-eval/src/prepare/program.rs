//! The prepared program and its lookups.

use std::collections::HashMap;
use std::sync::Arc;

use ratio_ir as ir;

use crate::value::{Layout, Value};

use super::inplace::InPlace;
use super::items::{PEnum, PItem, Runtime};
use super::nodes::{FuncKind, NodeId, PFunc, PKind, PNode, PPat, PPrompt};

/// A program ready to run: the prepared form of every module of a lowered [`ir::Program`].
#[derive(Debug)]
pub struct Prepared {
    /// The expression arena.
    pub(crate) nodes: Vec<PNode>,
    /// The pattern arena.
    pub(crate) pats: Vec<PPat>,
    /// The functions, closures included.
    pub(crate) funcs: Vec<PFunc>,
    /// The items of every module, in module order.
    pub(crate) items: Vec<PItem>,
    /// The prompt bodies.
    pub(crate) prompts: Vec<Box<[PPrompt]>>,
    /// The enums of the program, the prelude's included.
    pub(crate) enums: Vec<PEnum>,
    /// The program's types.
    pub(crate) types: Vec<ir::Type>,
    /// `(package, path)` of each module.
    pub(crate) modules: Vec<(Arc<str>, Arc<str>)>,
    /// Whether each module is written in the Lite dialect (`dialect: lite`), by module index.
    pub(crate) lite: Vec<bool>,
    /// The IR hash of each module's package (the first half of a site id).
    pub(crate) hashes: Vec<[u8; 32]>,
    /// Each package's closure hash (chapter 07), sorted by package name.
    pub(crate) closures: Vec<LoadedPackage>,
    /// Each harness's signature, by its item index ([`Entry`]).
    pub(crate) signatures: HashMap<u32, ir::Signature>,
    /// Checked callable signatures for public workflow exports, by prepared item index.
    pub(crate) workflow_signatures: HashMap<u32, ir::WorkflowSignature>,
    /// The program's Ratio tools (R-HL/S1), by the name a model calls them by.
    pub(crate) tools: std::collections::BTreeMap<Arc<str>, crate::ratio_tools::PTool>,
    /// The authored packages of the program, by name (from their source, chapter 07).
    pub(crate) authored: std::collections::HashSet<Arc<str>>,
    /// The packages the host declared for `meta.harness`.
    pub(super) declared: std::collections::BTreeMap<Arc<str>, super::host_packages::Declared>,
    /// Every harness declared `@task`, as its frames' origin names it: `(package, key)`.
    pub(crate) task_entries: std::collections::HashSet<(Arc<str>, Arc<str>)>,
    /// The prelude enums and layouts the interpreter builds values of.
    pub(crate) rt: Runtime,
    pub(super) by_name: HashMap<(String, String), u32>,
    /// As `by_name`, by package too: two packages may each have a `main.ratio`.
    pub(super) by_package: HashMap<(String, String, String), u32>,
    pub(super) slot_tune_selection: Option<super::slots::SlotTuneSelection>,
    /// The package the program was loaded for (the first of the load): its entries are what a
    /// host selected, whatever its imports declare.
    pub(super) root: Option<String>,
    /// Each package's `state` item, by package name.
    pub(crate) states: HashMap<Arc<str>, u32>,
    /// The cache slot and optional runtime type of an evolvable tune, by package and name.
    pub(crate) tunes: HashMap<(String, String), (u32, Option<u32>)>,
    /// Type digests already computed, by type index (`crate::control::digest`).
    pub(crate) digests: std::sync::Mutex<HashMap<u32, Option<[u8; 32]>>>,
    /// The calls that may update a local's own value in place, by call node.
    pub(crate) in_place: HashMap<NodeId, InPlace>,
    /// Whether the machine takes its fast paths:
    /// on, except in tests that compare them with the general walk ([`Prepared::set_fast_paths`],
    /// or `RATIO_FAST_PATHS=off` in a debug build).
    pub(super) fast: bool,
}

/// A package a program holds: its name and IR hash.
pub type LoadedPackage = (Arc<str>, [u8; 32]);

/// What a host loads with a program ([`Prepared::loaded`]): what every frame's origin is
/// checked against.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LoadedProgram {
    /// The program's packages: name and IR hash.
    pub packages: Vec<LoadedPackage>,
    /// Every package's **closure hash** (chapter 07, "Authored harnesses"): its IR hash with
    /// those of every package it imports, transitively, their versions, the framing digest and
    /// the IR and closure format versions, sorted by package name. What Imperium pins an
    /// authored version by and keys caller-tier approvals on (`ratio::ir::closure`).
    pub closures: Vec<LoadedPackage>,
    /// Every harness, as its frames' origin.
    pub harnesses: Vec<crate::frame::FrameOrigin>,
    /// Every `with` block's site: its package's IR hash and its node.
    pub blocks: Vec<([u8; 32], u32)>,
}

impl Prepared {
    /// Checks actual positional values against the compiled workflow entry signature.
    ///
    /// This must run before starting the entry: host effects can occur as soon as its body
    /// executes.
    ///
    /// # Errors
    ///
    /// Returns `WorkflowValueError` if the entry has no checked signature, arguments are
    /// missing or extra, or any supplied value does not match its declared type.
    pub fn validate_workflow_args(
        &self,
        entry: Entry,
        args: &[Value],
    ) -> Result<(), WorkflowValueError> {
        let signature = self
            .workflow_signatures
            .get(&entry.0)
            .ok_or(WorkflowValueError)?;
        if args.len() > signature.input_types.len()
            || signature
                .required
                .iter()
                .enumerate()
                .any(|(i, required)| *required && i >= args.len())
        {
            return Err(WorkflowValueError);
        }
        let heap = crate::heap::Heap::unmetered();
        for (value, ty) in args.iter().zip(&signature.input_types) {
            self.validate_workflow_value(&heap, value, *ty)?;
        }
        Ok(())
    }

    /// Checks an actual returned value against the compiled workflow output type.
    ///
    /// # Errors
    ///
    /// Returns `WorkflowValueError` if the entry has no checked output signature or the value
    /// does not match it.
    pub fn validate_workflow_result(
        &self,
        entry: Entry,
        value: &Value,
    ) -> Result<(), WorkflowValueError> {
        let signature = self
            .workflow_signatures
            .get(&entry.0)
            .ok_or(WorkflowValueError)?;
        let ty = signature.output_type.ok_or(WorkflowValueError)?;
        let heap = crate::heap::Heap::unmetered();
        self.validate_workflow_value(&heap, value, ty)
    }

    fn validate_workflow_value(
        &self,
        heap: &crate::Heap,
        value: &Value,
        ty: u32,
    ) -> Result<(), WorkflowValueError> {
        let has_opaque = self.workflow_type_has_opaque(
            ty,
            &HashMap::new(),
            &mut std::collections::HashSet::new(),
        );
        if has_opaque {
            return self.validate_opaque_workflow_value(heap, value, ty, &HashMap::new(), 0);
        }
        self.validate_json_workflow_value(heap, value, ty)
    }

    fn validate_json_workflow_value(
        &self,
        heap: &crate::Heap,
        value: &Value,
        ty: u32,
    ) -> Result<(), WorkflowValueError> {
        let encoded =
            crate::json::encode(self, heap, value, ty, &[], 0).map_err(|_| WorkflowValueError)?;
        match crate::json::decode(self, heap, &encoded, ty).map_err(|_| WorkflowValueError)? {
            Ok(_) => Ok(()),
            Err(_) => Err(WorkflowValueError),
        }
    }

    fn workflow_type_has_opaque(
        &self,
        ty: u32,
        params: &HashMap<String, u32>,
        seen: &mut std::collections::HashSet<u32>,
    ) -> bool {
        let Some(kind) = self.types.get(ty as usize) else {
            return true;
        };
        if !seen.insert(ty) {
            return false;
        }
        let found = match kind {
            ir::Type::Image | ir::Type::TrustedPrompt => true,
            ir::Type::Option(inner)
            | ir::Type::List(inner)
            | ir::Type::Untrusted(inner)
            | ir::Type::Secret(inner)
            | ir::Type::Task(inner)
            | ir::Type::Computed(inner) => self.workflow_type_has_opaque(*inner, params, seen),
            ir::Type::Map(key, value) => {
                self.workflow_type_has_opaque(*key, params, seen)
                    || self.workflow_type_has_opaque(*value, params, seen)
            }
            ir::Type::Tuple(items) => items
                .iter()
                .any(|item| self.workflow_type_has_opaque(*item, params, seen)),
            ir::Type::Fn(items, result) | ir::Type::Harness(items, result) => {
                items
                    .iter()
                    .any(|item| self.workflow_type_has_opaque(*item, params, seen))
                    || self.workflow_type_has_opaque(*result, params, seen)
            }
            ir::Type::Record(fields) => fields
                .iter()
                .any(|field| self.workflow_type_has_opaque(field.ty, params, seen)),
            ir::Type::Enum(enum_, args) => {
                let Some(def) = self.enums.get(*enum_ as usize) else {
                    return true;
                };
                let bindings = def
                    .params
                    .iter()
                    .cloned()
                    .zip(args.iter().copied())
                    .collect::<HashMap<_, _>>();
                args.iter()
                    .any(|arg| self.workflow_type_has_opaque(*arg, params, seen))
                    || def
                        .variants
                        .iter()
                        .filter_map(|variant| variant.payload_ty)
                        .any(|payload| self.workflow_type_has_opaque(payload, &bindings, seen))
            }
            ir::Type::Param(name) => params
                .get(name)
                .is_some_and(|ty| self.workflow_type_has_opaque(*ty, params, seen)),
            _ => false,
        };
        seen.remove(&ty);
        found
    }

    fn validate_opaque_workflow_value(
        &self,
        heap: &crate::Heap,
        value: &Value,
        ty: u32,
        params: &HashMap<String, u32>,
        depth: usize,
    ) -> Result<(), WorkflowValueError> {
        if depth > 256 {
            return Err(WorkflowValueError);
        }
        let kind = self.types.get(ty as usize).ok_or(WorkflowValueError)?;
        match kind {
            ir::Type::Image => matches!(&value.repr, crate::value::Repr::Image(_))
                .then_some(())
                .ok_or(WorkflowValueError),
            ir::Type::TrustedPrompt => matches!(
                &value.repr,
                crate::value::Repr::Prompt(prompt) if prompt.trusted
            )
            .then_some(())
            .ok_or(WorkflowValueError),
            ir::Type::Option(inner) => {
                if value.is_none() {
                    Ok(())
                } else {
                    self.validate_nested_workflow_value(heap, value, *inner, params, depth + 1)
                }
            }
            ir::Type::Untrusted(inner) | ir::Type::Secret(inner) => {
                self.validate_nested_workflow_value(heap, value, *inner, params, depth + 1)
            }
            ir::Type::List(inner) => value
                .elements()
                .ok_or(WorkflowValueError)?
                .iter()
                .try_for_each(|item| {
                    self.validate_nested_workflow_value(heap, item, *inner, params, depth + 1)
                }),
            ir::Type::Tuple(items) => {
                let parts = value.parts().ok_or(WorkflowValueError)?;
                if parts.len() != items.len() {
                    return Err(WorkflowValueError);
                }
                items.iter().zip(&parts).try_for_each(|(inner, item)| {
                    self.validate_nested_workflow_value(heap, item, *inner, params, depth + 1)
                })
            }
            ir::Type::Record(fields) => {
                let crate::value::Repr::Record(record) = &value.repr else {
                    return Err(WorkflowValueError);
                };
                if record.layout.names.iter().any(|name| {
                    !fields
                        .iter()
                        .any(|field| field.name.as_str() == name.as_ref())
                }) {
                    return Err(WorkflowValueError);
                }
                fields
                    .iter()
                    .try_for_each(|field| match value.field(&field.name) {
                        Some(item) => self.validate_nested_workflow_value(
                            heap,
                            &item,
                            field.ty,
                            params,
                            depth + 1,
                        ),
                        None if field.optional => Ok(()),
                        None => Err(WorkflowValueError),
                    })
            }
            ir::Type::Map(key, item) => value
                .entries()
                .ok_or(WorkflowValueError)?
                .iter()
                .try_for_each(|(k, v)| {
                    self.validate_nested_workflow_value(heap, k, *key, params, depth + 1)?;
                    self.validate_nested_workflow_value(heap, v, *item, params, depth + 1)
                }),
            ir::Type::Enum(enum_, args) => {
                let (found_enum, index, payload) = match &value.repr {
                    crate::value::Repr::Variant(found, index, _) => (*found, *index, None),
                    crate::value::Repr::VariantP(variant) => {
                        (variant.enum_, variant.index, Some(&variant.payload))
                    }
                    _ => return Err(WorkflowValueError),
                };
                if found_enum != *enum_ {
                    return Err(WorkflowValueError);
                }
                let def = self.enums.get(*enum_ as usize).ok_or(WorkflowValueError)?;
                let payload_ty = self
                    .enum_payload_type(*enum_, index)
                    .ok_or(WorkflowValueError)?;
                match (payload_ty, payload) {
                    (Some(payload_ty), Some(payload)) => {
                        let bindings = def
                            .params
                            .iter()
                            .cloned()
                            .zip(args.iter().copied())
                            .collect::<HashMap<_, _>>();
                        self.validate_nested_workflow_value(
                            heap,
                            payload,
                            payload_ty,
                            &bindings,
                            depth + 1,
                        )
                    }
                    (None, None) => Ok(()),
                    _ => Err(WorkflowValueError),
                }
            }
            ir::Type::Param(name) => params
                .get(name)
                .copied()
                .ok_or(WorkflowValueError)
                .and_then(|inner| {
                    self.validate_nested_workflow_value(heap, value, inner, params, depth + 1)
                }),
            _ => self.validate_json_workflow_value(heap, value, ty),
        }
    }

    fn validate_nested_workflow_value(
        &self,
        heap: &crate::Heap,
        value: &Value,
        ty: u32,
        params: &HashMap<String, u32>,
        depth: usize,
    ) -> Result<(), WorkflowValueError> {
        if self.workflow_type_has_opaque(ty, params, &mut std::collections::HashSet::new()) {
            self.validate_opaque_workflow_value(heap, value, ty, params, depth)
        } else {
            self.validate_json_workflow_value(heap, value, ty)
        }
    }

    fn enum_payload_type(&self, enum_: u32, variant: u32) -> Option<Option<u32>> {
        // The Prepared enum table retains payload types and variant ordering.
        // Unit variants map to `Some(None)`; a missing enum or variant maps to `None`.
        self.enums
            .get(enum_ as usize)?
            .variants
            .get(variant as usize)
            .map(|variant| variant.payload_ty)
    }

    pub(crate) fn needs_typed_agent_reports(&self) -> bool {
        self.nodes.iter().any(|node| {
            matches!(&node.kind, PKind::Effect { name, .. } if crate::model::agent_reports::uses_reports(name))
        })
    }

    /// The origin of a harness frame entering function `func`: its package, the package's IR
    /// hash and its key (`<module path>::<name>`).
    pub(crate) fn harness_origin(&self, func: u32) -> crate::frame::FrameOrigin {
        let f = &self.funcs[func as usize];
        let module = self.node(f.body).loc.module as usize;
        let (package, path) = self
            .modules
            .get(module)
            .cloned()
            .unwrap_or_else(|| (Arc::from("?"), Arc::from("?")));
        crate::frame::FrameOrigin::Harness {
            package,
            entry_hash: self.hashes.get(module).copied().unwrap_or([0; 32]),
            key: Arc::from(format!("{path}::{}", f.name)),
        }
    }

    /// What a host loads when it loads this program: every package's name and IR hash, every
    /// harness it may enter (as the [`crate::frame::FrameOrigin::Harness`] its frames will
    /// carry; as an entry, the same identity in [`crate::frame::FrameOrigin::Entry`]), and the
    /// site of every `with` block (`(package IR hash, node)`), the only sites a block frame
    /// may claim.
    #[must_use]
    pub fn loaded(&self) -> LoadedProgram {
        let mut packages: Vec<LoadedPackage> = self
            .modules
            .iter()
            .zip(self.hashes.iter())
            .map(|((p, _), h)| (Arc::clone(p), *h))
            .collect();
        packages.sort();
        packages.dedup();
        let harnesses = (0..self.funcs.len())
            .filter(|&i| self.funcs[i].kind == FuncKind::Harness)
            .filter_map(|i| u32::try_from(i).ok())
            .map(|i| self.harness_origin(i))
            .collect();
        let blocks = self
            .nodes
            .iter()
            .filter(|n| matches!(n.kind, PKind::With(..)))
            .map(|n| {
                let hash = self
                    .hashes
                    .get(n.loc.module as usize)
                    .copied()
                    .unwrap_or([0; 32]);
                (hash, n.site)
            })
            .collect();
        LoadedProgram {
            packages,
            closures: self.closures.clone(),
            harnesses,
            blocks,
        }
    }

    /// Whether a frame of `origin` enters a harness of an authored package (chapter 07): from
    /// the package's source as the registry gave it, never from its name or text.
    #[must_use]
    pub fn is_authored(&self, origin: &crate::frame::FrameOrigin) -> bool {
        match origin {
            crate::frame::FrameOrigin::Entry { package, .. }
            | crate::frame::FrameOrigin::Harness { package, .. } => self.authored.contains(package),
            crate::frame::FrameOrigin::Session | crate::frame::FrameOrigin::Block { .. } => false,
        }
    }

    /// The qualified name of the package whose source holds `loc`, and whether it is authored
    /// (from its source, as for [`Prepared::is_authored`]): what `meta.setting` reads by, the
    /// package of the call site, never that of the calling frame. `None` for a location in no
    /// module of the program (the caller then treats it as authored: no setting).
    #[must_use]
    pub fn call_site_package(&self, loc: ir::Loc) -> Option<(Arc<str>, bool)> {
        let (package, _) = self.modules.get(loc.module as usize)?;
        Some((Arc::clone(package), self.authored.contains(package)))
    }

    /// Whether a frame of the harness running function `func` belongs to a file written in the
    /// Lite dialect: the module is the one the function's own body is in, read from the program,
    /// never from a name. Fails closed: a function or module the program does not hold is Lite.
    pub(crate) fn is_lite_func(&self, func: u32) -> bool {
        match self.funcs.get(func as usize) {
            Some(f) => self.is_lite_module(self.node(f.body).loc.module),
            None => true,
        }
    }

    /// Whether module `module` is written in the Lite dialect. Fails closed: a module the
    /// program does not hold is Lite, so its frame's tools are cut to the read tools.
    pub(crate) fn is_lite_module(&self, module: u32) -> bool {
        lite_flag(&self.lite, module as usize)
    }

    /// Whether `origin` enters a harness declared `@task` (an authored `@task` entry may use
    /// its own main conversation, chapter 07).
    pub(crate) fn is_task_entry(&self, origin: &crate::frame::FrameOrigin) -> bool {
        // Only as the evaluation's entry: a `@task` harness called as a plain harness (through
        // `meta.harness` or by name) is an ordinary authored frame.
        let crate::frame::FrameOrigin::Entry { package, key, .. } = origin else {
            return false;
        };
        self.task_entries
            .contains(&(Arc::clone(package), Arc::clone(key)))
    }

    /// The closure hash of the package named `package` (`authored:session/vote`), if the
    /// program holds it.
    #[must_use]
    pub fn closure_hash(&self, package: &str) -> Option<[u8; 32]> {
        self.closures
            .iter()
            .find(|(name, _)| &**name == package)
            .map(|(_, h)| *h)
    }

    /// Every item that can be looked up with [`Prepared::find`]: `(module path, name)`, in
    /// module and source order.
    #[must_use]
    pub fn item_names(&self) -> Vec<(String, String)> {
        let mut names: Vec<((String, String), u32)> =
            self.by_name.iter().map(|(k, v)| (k.clone(), *v)).collect();
        names.sort_by_key(|(_, v)| *v);
        names.into_iter().map(|(k, _)| k).collect()
    }

    /// A value of the prelude enum `enum_name` (`PermissionMode`, `Effort`, `StepStatus`,
    /// `PendingKind`, ...): its variant `variant`, with `payload` for a variant that has one.
    /// This is how a host builds the enum fields of an engine read's answer (`session.info`'s
    /// `mode` and `effort`, `session.plan`'s step `status`, `context.pending`'s `kind`): an
    /// enum value is the program's own (by its prepared index), so text in its place matches
    /// no variant. Every prelude enum is in every prepared program.
    ///
    /// A payload is a record (as [`Value::record`] builds) of the fields the variant declares.
    /// As in a record literal (which the checker refuses otherwise), an optional field may be
    /// left out and is then absent (`none`); every other declared field must be given. The host
    /// is responsible for the fields' types, as for every other answer.
    ///
    /// # Errors
    ///
    /// `Fault::Invalid` for an enum the prelude does not declare, a variant the enum lacks, a
    /// payload given to a unit variant or missing from one that has a payload, or a payload
    /// that is not a record, has a field the variant does not declare or leaves out a field
    /// that is not optional.
    pub fn enum_value(
        &self,
        enum_name: &str,
        variant: &str,
        payload: Option<Value>,
    ) -> Result<Value, crate::value::Fault> {
        let e = self
            .rt
            .prelude_enums
            .get(enum_name)
            .copied()
            .ok_or_else(|| {
                crate::value::Fault::Invalid(format!("the prelude has no enum `{enum_name}`"))
            })?;
        self.variant_value(e, variant, payload)
    }

    /// A value of the enum at index `e` (see [`Prepared::enum_value`], whose checks it makes):
    /// also how a tape restores a recorded variant.
    pub(crate) fn variant_value(
        &self,
        e: u32,
        variant: &str,
        payload: Option<Value>,
    ) -> Result<Value, crate::value::Fault> {
        use crate::value::Fault;
        let en = self
            .enums
            .get(e as usize)
            .ok_or_else(|| Fault::Invalid(format!("no enum at index {e}")))?;
        let enum_name = &*en.name;
        let i = en
            .variant(variant)
            .ok_or_else(|| Fault::Invalid(format!("`{enum_name}` has no variant `{variant}`")))?;
        let heap = crate::heap::Heap::unmetered();
        let weight = self.variant_weight(e, i);
        let payload = match (self.layout_of(e, i), payload) {
            (None, None) => None,
            (None, Some(_)) => {
                return Err(Fault::Invalid(format!(
                    "`{enum_name}.{variant}` has no payload"
                )));
            }
            (Some(_), None) => {
                return Err(Fault::Invalid(format!(
                    "`{enum_name}.{variant}` needs a payload"
                )));
            }
            (Some(layout), Some(given)) => {
                let crate::value::Repr::Record(r) = &given.repr else {
                    return Err(Fault::Invalid(format!(
                        "`{enum_name}.{variant}`'s payload must be a record"
                    )));
                };
                if let Some(extra) = r.layout.names.iter().find(|n| !layout.names.contains(n)) {
                    return Err(Fault::Invalid(format!(
                        "`{enum_name}.{variant}` has no field `{extra}`"
                    )));
                }
                // A declared field left out must be optional, as in a record literal.
                let declared = en.variants[i as usize].payload_ty.and_then(|t| {
                    match self.types.get(t as usize) {
                        Some(ir::Type::Record(fields)) => Some(fields),
                        _ => None,
                    }
                });
                if let Some(missing) = declared
                    .into_iter()
                    .flatten()
                    .find(|f| !f.optional && !r.layout.names.iter().any(|n| **n == *f.name))
                {
                    return Err(Fault::Invalid(format!(
                        "`{enum_name}.{variant}` needs its field `{}`",
                        missing.name
                    )));
                }
                let items = layout
                    .names
                    .iter()
                    .map(|n| given.field(n).unwrap_or_else(Value::none))
                    .collect();
                let rec = Value::new_record(&heap, Arc::clone(layout), items)?;
                Some(rec.with_labels(given.labels()))
            }
        };
        Value::new_variant(&heap, e, i, weight, payload)
    }

    /// The item called `name` in the module at `path` (of any package), if it is a function
    /// or constant the evaluator can run. When several packages have an item at the same path
    /// and name (a selected package and a package it imports, each with `main.ratio::turn`),
    /// which one this finds is unspecified: a host selecting an entry uses
    /// [`Prepared::find_root`] (or [`Prepared::find_in`]).
    #[must_use]
    pub fn find(&self, path: &str, name: &str) -> Option<Entry> {
        self.by_name
            .get(&(path.to_owned(), name.to_owned()))
            .map(|&i| Entry(i))
    }

    /// As [`Prepared::find`], in the package called `package`: what a program of several
    /// packages that share a module path needs (each has its own `main.ratio`).
    #[must_use]
    pub fn find_in(&self, package: &str, path: &str, name: &str) -> Option<Entry> {
        self.by_package
            .get(&(package.to_owned(), path.to_owned(), name.to_owned()))
            .map(|&i| Entry(i))
    }

    /// The package the program was loaded for (`user:app`, `std:emperor`): the first package of
    /// the load, whose entries a host selected. `None` for an empty program.
    #[must_use]
    pub fn root_package(&self) -> Option<&str> {
        self.root.as_deref()
    }

    /// As [`Prepared::find`], in the [root package](Prepared::root_package) only: the selected
    /// package's own entry, never a same-named item of a package it imports.
    #[must_use]
    pub fn find_root(&self, path: &str, name: &str) -> Option<Entry> {
        self.find_in(self.root.as_deref()?, path, name)
    }

    /// Whether the machine takes its fast paths: direct evaluation of simple callbacks,
    /// the frame credit, tuple-free map loops and in-place updates of a local's
    /// own list or map. Values, labels, errors and steps are the same either way; the
    /// heap's live total may run ahead by at most the frame credit's slack (in-place updates add nothing:
    /// their charges are the copy's).
    #[must_use]
    pub fn fast_paths(&self) -> bool {
        self.fast
    }

    /// Turns the fast paths on or off, for tests that compare them with the general walk
    /// (before the program is shared: `Arc::get_mut` on what [`prepare`] returned).
    #[doc(hidden)]
    pub fn set_fast_paths(&mut self, on: bool) {
        self.fast = on;
    }

    /// The node `id`.
    pub(crate) fn node(&self, id: NodeId) -> &PNode {
        &self.nodes[id as usize]
    }

    /// The length of a variant's name as a rendering writes it (its weight as a value).
    pub(crate) fn variant_weight(&self, enum_: u32, index: u32) -> u32 {
        self.enums
            .get(enum_ as usize)
            .and_then(|e| e.variants.get(index as usize))
            .map_or(0, |v| u32::try_from(v.json.len()).unwrap_or(u32::MAX))
    }

    /// The record layout of a variant's payload, when it has one.
    pub(crate) fn layout_of(&self, enum_: u32, index: u32) -> Option<&Arc<Layout>> {
        self.enums
            .get(enum_ as usize)?
            .variants
            .get(index as usize)?
            .payload
            .as_ref()
    }
}

/// An item to start an evaluation at (see [`Prepared::find`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry(pub(crate) u32);

/// A workflow argument or result did not satisfy its compiled signature.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkflowValueError;

impl std::fmt::Display for WorkflowValueError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("workflow value does not match its checked signature")
    }
}

impl std::error::Error for WorkflowValueError {}

/// The Lite flag of module `module` in `flags`; a module outside the table is Lite (fail closed).
fn lite_flag(flags: &[bool], module: usize) -> bool {
    flags.get(module).copied().unwrap_or(true)
}

#[cfg(test)]
mod lite_tests {
    use super::lite_flag;

    #[test]
    fn an_unresolvable_module_is_clamped_like_a_lite_one() {
        let flags = [false, true];
        assert!(!lite_flag(&flags, 0));
        assert!(lite_flag(&flags, 1));
        // Out of the table, and an empty table: the clamp applies.
        assert!(lite_flag(&flags, 2));
        assert!(lite_flag(&flags, usize::MAX));
        assert!(lite_flag(&[], 0));
    }
}

//! Pinned, source-qualified exports for reusable workflow libraries.
//!
//! A catalog checks every export against the lowered checked program before any selected entry
//! is invoked. The manifest digest covers selectors and call contracts; the package closure pin
//! binds those declarations to the exact checked package and its dependencies.

use std::collections::BTreeSet;
use std::sync::Arc;

use crate::{
    CancelToken, Finished, Host, Limits, Outcome, Prepared, frame::Session, interp::Entry, ir,
};

/// The entry category selected by a workflow host.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum WorkflowKind {
    /// A reusable agent task.
    Task,
    /// A user-facing turn entry.
    Turn,
    /// A deterministic verifier function.
    Verify,
}

impl WorkflowKind {
    const fn label(self) -> &'static str {
        match self {
            Self::Task => "task",
            Self::Turn => "turn",
            Self::Verify => "verify",
        }
    }
}

/// Checked call requirements that a host must match before invocation and after return.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkflowContract {
    /// Digest of the canonical input schema.
    pub input: [u8; 32],
    /// Whether each parameter is required, in declaration order.
    pub required: Vec<bool>,
    /// Digest of the canonical output schema.
    pub output: [u8; 32],
    /// Closed set of declared error names accepted from the entry.
    pub errors: Vec<String>,
    /// Capabilities the host must provide for this entry.
    pub capabilities: Vec<String>,
}

/// One library export. `path` is package-relative and is part of the qualified selector.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkflowExport {
    /// Export kind.
    pub kind: WorkflowKind,
    /// Stable public name within this library and kind.
    pub name: String,
    /// Package-relative Ratio module path.
    pub path: String,
    /// Input, output, error and capability contract.
    pub contract: WorkflowContract,
}

/// An immutable library manifest pinned to a checked package closure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkflowLibrary {
    source: String,
    version: String,
    package_digest: [u8; 32],
    digest: [u8; 32],
    exports: Vec<WorkflowExport>,
}

/// Why a library declaration or selection was rejected.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum WorkflowLibraryError {
    /// A source, version, name, path, or contract field is malformed.
    Malformed,
    /// An empty library cannot be selected.
    Empty,
    /// The same selector was declared more than once.
    Duplicate,
    /// More than one export matches a selector.
    Ambiguous,
    /// The selected source package or closure pin does not match the checked program.
    PackagePin,
    /// The requested manifest digest does not match the library.
    Digest,
    /// The requested export does not exist.
    Missing,
    /// The requested input or output schema does not match the checked contract.
    Contract,
    /// The host is missing one or more required capabilities.
    Capability,
    /// The returned error is not declared by the checked contract.
    UndeclaredError,
    /// Ratio could not start the checked entry.
    Invocation,
    /// JSON encoding exceeded the output heap budget or maximum string size.
    Heap,
    /// The checked workflow output type has no JSON representation.
    JsonUnsupported,
}

impl std::fmt::Display for WorkflowLibraryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let message = match self {
            Self::Malformed => "workflow library metadata is malformed",
            Self::Empty => "workflow library has no exports",
            Self::Duplicate => "workflow library has a duplicate export selector",
            Self::Ambiguous => "workflow export selector is ambiguous",
            Self::PackagePin => "workflow library package closure does not match",
            Self::Digest => "workflow library digest does not match",
            Self::Missing => "workflow export was not found",
            Self::Contract => "workflow call contract does not match",
            Self::Capability => "workflow host lacks a required capability",
            Self::UndeclaredError => "workflow returned an undeclared error",
            Self::Invocation => "workflow invocation could not start",
            Self::Heap => "workflow JSON result is over the heap limit",
            Self::JsonUnsupported => "workflow result type has no JSON representation",
        };
        f.write_str(message)
    }
}

impl std::error::Error for WorkflowLibraryError {}

impl WorkflowLibrary {
    /// Constructs a versioned library and computes its manifest digest.
    ///
    /// The caller stores [`Self::digest`] as the exact manifest pin used at selection time.
    ///
    /// # Errors
    ///
    /// Rejects malformed metadata, duplicate selectors and empty exports.
    pub fn new(
        source: impl Into<String>,
        version: impl Into<String>,
        package_digest: [u8; 32],
        mut exports: Vec<WorkflowExport>,
    ) -> Result<Self, WorkflowLibraryError> {
        let source = source.into();
        let version = version.into();
        let version = crate::names::Version::parse(&version)
            .ok_or(WorkflowLibraryError::Malformed)?
            .to_string();
        if source.trim().is_empty() || version.trim().is_empty() || package_digest == [0; 32] {
            return Err(WorkflowLibraryError::Malformed);
        }
        if exports.is_empty() {
            return Err(WorkflowLibraryError::Empty);
        }
        for export in &mut exports {
            export.contract.errors.sort();
            export.contract.capabilities.sort();
            if export.name.trim().is_empty()
                || export.path.trim().is_empty()
                || export.path.starts_with('/')
                || export
                    .path
                    .split('/')
                    .any(|part| part.is_empty() || part == "." || part == "..")
                || export.contract.input == [0; 32]
                || export.contract.output == [0; 32]
                || export
                    .contract
                    .errors
                    .iter()
                    .any(|value| value.trim().is_empty())
                || export
                    .contract
                    .capabilities
                    .iter()
                    .any(|value| value.trim().is_empty())
                || has_duplicates(&export.contract.errors)
                || has_duplicates(&export.contract.capabilities)
            {
                return Err(WorkflowLibraryError::Malformed);
            }
        }
        exports.sort_by(|a, b| (&a.kind, &a.name, &a.path).cmp(&(&b.kind, &b.name, &b.path)));
        if exports
            .windows(2)
            .any(|pair| pair[0].kind == pair[1].kind && pair[0].name == pair[1].name)
        {
            return Err(WorkflowLibraryError::Duplicate);
        }
        let digest = manifest_digest(&source, &version, package_digest, &exports);
        Ok(Self {
            source,
            version,
            package_digest,
            digest,
            exports,
        })
    }

    /// Source-qualified package name, such as `user:review` or `std:plan_execute_verify`.
    #[must_use]
    pub fn source(&self) -> &str {
        &self.source
    }

    /// Library version string.
    #[must_use]
    pub fn version(&self) -> &str {
        &self.version
    }

    /// Pinned checked package closure digest.
    #[must_use]
    pub const fn package_digest(&self) -> [u8; 32] {
        self.package_digest
    }

    /// Digest of the version, package pin and canonical export manifest.
    #[must_use]
    pub const fn digest(&self) -> [u8; 32] {
        self.digest
    }

    /// Canonically ordered exports.
    #[must_use]
    pub fn exports(&self) -> &[WorkflowExport] {
        &self.exports
    }
}

/// The inputs and execution resources for one checked workflow invocation.
pub struct WorkflowInvocation<'a> {
    /// Runtime values passed to the selected entry.
    pub args: Vec<crate::Value>,
    /// Schema digest declared for the input values.
    pub input_digest: [u8; 32],
    /// Host capabilities available during evaluation.
    pub capabilities: &'a BTreeSet<String>,
    /// Evaluation limits for this invocation.
    pub limits: Limits,
    /// Cancellation token for this invocation.
    pub cancel: CancelToken,
    /// Session in which the selected entry runs.
    pub session: &'a Session,
    /// Host used to resolve effects during evaluation.
    pub host: Arc<dyn Host>,
    /// Optional tape used to record or replay effects.
    pub tape: Option<Arc<dyn crate::tape::Tape>>,
}

/// A checked workflow result encoded for a host JSON boundary.
///
/// Labels are the union of every label in the returned value or error. Callers must check
/// them before exposing the JSON or error message outside the authorized trust boundary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkflowJsonOutcome {
    /// The checked return value as compact JSON with its aggregate labels.
    Returned { json: String, labels: crate::Labels },
    /// A declared raised error, retained as an error rather than converted into a result.
    Raised {
        kind: String,
        message: Option<String>,
        labels: crate::Labels,
    },
}

/// An export selected from a fully checked catalog.
#[derive(Clone)]
pub struct ResolvedWorkflow<'a> {
    library: &'a WorkflowLibrary,
    export: &'a WorkflowExport,
    entry: Entry,
    prepared: Arc<Prepared>,
}

impl<'a> ResolvedWorkflow<'a> {
    /// The source-qualified library that owns this export.
    #[must_use]
    pub fn library(&self) -> &'a WorkflowLibrary {
        self.library
    }

    /// The checked export declaration.
    #[must_use]
    pub fn export(&self) -> &'a WorkflowExport {
        self.export
    }

    /// Decodes a JSON object against this export's checked input signature.
    ///
    /// The supplied labels are attached to every decoded value. Parsing and value construction
    /// share `heap_limit`; JSON cannot construct opaque host values or trusted provenance.
    /// Unlike model `run_harness` decoding, this host boundary admits task and turn entries plus
    /// checked verify functions. It rejects JSON for any trusted or opaque input type.
    ///
    /// # Errors
    ///
    /// Rejects malformed JSON, duplicate or unknown keys, missing required arguments, schema
    /// mismatches, non-workflow entries, unsupported trusted/opaque inputs and heap exhaustion.
    pub fn decode_arguments_json(
        &self,
        source: &str,
        labels: crate::Labels,
        heap_limit: u64,
    ) -> Result<Vec<crate::Value>, crate::interp::args::WorkflowArgumentsError> {
        crate::interp::args::decode_workflow_arguments(
            &self.prepared,
            self.entry,
            source,
            labels,
            heap_limit,
        )
    }

    /// Validates and encodes a finished result for a JSON host boundary.
    ///
    /// The checked signature and declared error set are revalidated. The encoded output's byte
    /// length must fit `heap_limit` and Ratio's maximum string size. Aggregate secrecy labels
    /// remain attached to either result variant for the caller to enforce at its boundary.
    ///
    /// # Errors
    ///
    /// Rejects an invalid return type, an undeclared raised error, or an output over the heap
    /// or string limit.
    pub fn encode_result_json(
        &self,
        finished: &Finished,
        heap_limit: u64,
    ) -> Result<WorkflowJsonOutcome, WorkflowLibraryError> {
        match &finished.outcome {
            Outcome::Returned(value) => {
                if !crate::interp::args::workflow_result_json_supported(
                    &self.prepared,
                    self.entry,
                ) {
                    return Err(WorkflowLibraryError::JsonUnsupported);
                }
                self.prepared
                    .validate_workflow_result(self.entry, value)
                    .map_err(|_| WorkflowLibraryError::Contract)?;
                self.validate_result(Ok(self.export.contract.output))?;
                let json = crate::interp::to_json_text(&self.prepared, value);
                if json.len() > crate::interp::MAX_STR_BYTES || json.len() as u64 > heap_limit {
                    return Err(WorkflowLibraryError::Heap);
                }
                Ok(WorkflowJsonOutcome::Returned {
                    json,
                    labels: value.scan(),
                })
            }
            Outcome::Raised(error) => {
                let kind = error.kind(&self.prepared);
                self.validate_result(Err(&kind))?;
                let message = error.message();
                if message.as_ref().is_some_and(|text| {
                    text.len() > crate::interp::MAX_STR_BYTES || text.len() as u64 > heap_limit
                }) {
                    return Err(WorkflowLibraryError::Heap);
                }
                Ok(WorkflowJsonOutcome::Raised {
                    kind,
                    message,
                    labels: error.value().scan(),
                })
            }
        }
    }

    /// Checks the declared input contract and host capabilities before invocation.
    ///
    /// # Errors
    ///
    /// Rejects mismatched input contracts or unavailable capabilities.
    pub fn preflight(
        &self,
        input_digest: [u8; 32],
        capabilities: &BTreeSet<String>,
    ) -> Result<(), WorkflowLibraryError> {
        if input_digest != self.export.contract.input {
            return Err(WorkflowLibraryError::Contract);
        }
        if self
            .export
            .contract
            .capabilities
            .iter()
            .any(|item| !capabilities.contains(item))
        {
            return Err(WorkflowLibraryError::Capability);
        }
        Ok(())
    }

    /// Runs this export through the checked entry boundary and validates its result.
    ///
    /// Ratio checks actual argument values against the entry's compiled signature before the
    /// body runs. The pinned input digest and available capabilities are checked here first.
    /// When supplied, `tape` records or replays the evaluation through Ratio's effect boundary.
    ///
    /// # Errors
    ///
    /// Rejects a mismatched input contract, unavailable capability, invalid runtime arguments,
    /// an unsupported raised error, or an entry that cannot start.
    pub async fn invoke(
        &self,
        request: WorkflowInvocation<'_>,
    ) -> Result<Finished, WorkflowLibraryError> {
        self.preflight(request.input_digest, request.capabilities)?;
        self.prepared
            .validate_workflow_args(self.entry, &request.args)
            .map_err(|_| WorkflowLibraryError::Contract)?;
        let mut evaluation = crate::evaluate_with(
            Arc::clone(&self.prepared),
            self.entry,
            request.args,
            request.limits,
            request.cancel,
            request.session,
            request.host,
        )
        .map_err(|_| WorkflowLibraryError::Invocation)?;
        if let Some(tape) = request.tape {
            evaluation = evaluation.with_tape(tape);
        }
        let finished = evaluation.await;
        match &finished.outcome {
            Outcome::Returned(value) => {
                self.prepared
                    .validate_workflow_result(self.entry, value)
                    .map_err(|_| WorkflowLibraryError::Contract)?;
                self.validate_result(Ok(self.export.contract.output))?;
            }
            Outcome::Raised(error) => {
                let kind = error.kind(&self.prepared);
                self.validate_result(Err(&kind))?;
            }
        }
        Ok(finished)
    }

    /// Validates the returned schema digest or declared error after evaluation.
    ///
    /// # Errors
    ///
    /// Rejects an output with another schema or an undeclared error.
    pub fn validate_result(
        &self,
        output_digest: Result<[u8; 32], &str>,
    ) -> Result<(), WorkflowLibraryError> {
        match output_digest {
            Ok(digest) if digest == self.export.contract.output => Ok(()),
            Ok(_) => Err(WorkflowLibraryError::Contract),
            Err(error)
                if self
                    .export
                    .contract
                    .errors
                    .iter()
                    .any(|allowed| allowed == error) =>
            {
                Ok(())
            }
            Err(_) => Err(WorkflowLibraryError::UndeclaredError),
        }
    }
}

/// A validated set of libraries. Construction rejects every invalid export before selection.
pub struct WorkflowCatalog<'a> {
    libraries: &'a [WorkflowLibrary],
    entries: Vec<Vec<Entry>>,
    prepared: Arc<Prepared>,
}

impl<'a> WorkflowCatalog<'a> {
    /// Checks all manifests against the checked program and resolves all exports.
    ///
    /// # Errors
    ///
    /// Rejects missing or mismatched package pins, non-entry exports and ambiguity before a
    /// caller can invoke any entry.
    pub fn checked(
        program: &'a ir::Program,
        libraries: &'a [WorkflowLibrary],
    ) -> Result<Self, WorkflowLibraryError> {
        let prepared = crate::prepare(program).map_err(|_| WorkflowLibraryError::Missing)?;
        let mut entries = Vec::with_capacity(libraries.len());
        for (index, library) in libraries.iter().enumerate() {
            if libraries[..index]
                .iter()
                .any(|prior| prior.source == library.source && prior.version == library.version)
            {
                return Err(WorkflowLibraryError::Duplicate);
            }
            let package = program
                .packages
                .iter()
                .find(|package| package.name == library.source)
                .ok_or(WorkflowLibraryError::PackagePin)?;
            if package.closure_hash != library.package_digest {
                return Err(WorkflowLibraryError::PackagePin);
            }
            let mut resolved = Vec::with_capacity(library.exports.len());
            for export in &library.exports {
                let matches = program
                    .modules
                    .iter()
                    .enumerate()
                    .flat_map(|(module_index, module)| {
                        if module.package != library.source || module.path != export.path {
                            Vec::new()
                        } else {
                            module
                                .items
                                .iter()
                                .enumerate()
                                .filter_map(move |(item_index, item)| {
                                    let item = item.as_ref()?;
                                    if item.name != export.name || !item.public {
                                        return None;
                                    }
                                    let matches_kind = match export.kind {
                                        WorkflowKind::Task => {
                                            item.attrs.iter().any(|attr| attr == "task")
                                        }
                                        WorkflowKind::Turn => {
                                            item.attrs.iter().any(|attr| attr == "turn")
                                        }
                                        WorkflowKind::Verify => {
                                            matches!(&item.kind, ir::ItemKind::Fn(_))
                                        }
                                    };
                                    if !matches_kind {
                                        return None;
                                    }
                                    Some(ir::ItemId {
                                        module: u32::try_from(module_index).unwrap_or(u32::MAX),
                                        item: u32::try_from(item_index).unwrap_or(u32::MAX),
                                    })
                                })
                                .collect::<Vec<_>>()
                        }
                    })
                    .collect::<Vec<_>>();
                if matches.is_empty() {
                    return Err(WorkflowLibraryError::Missing);
                }
                if matches.len() != 1 {
                    return Err(WorkflowLibraryError::Ambiguous);
                }
                let evidence = program
                    .workflow_signatures
                    .iter()
                    .find(|signature| signature.item == matches[0])
                    .ok_or(WorkflowLibraryError::Contract)?;
                if evidence.input_digest != Some(export.contract.input)
                    || evidence.required != export.contract.required
                    || evidence.output_digest != Some(export.contract.output)
                    || evidence.capabilities != export.contract.capabilities
                    || export
                        .contract
                        .errors
                        .iter()
                        .any(|error| !evidence.errors.contains(error))
                {
                    return Err(WorkflowLibraryError::Contract);
                }
                let entry = prepared
                    .find_in(&library.source, &export.path, &export.name)
                    .ok_or(WorkflowLibraryError::Missing)?;
                resolved.push(entry);
            }
            entries.push(resolved);
        }
        Ok(Self {
            libraries,
            entries,
            prepared,
        })
    }

    /// Selects an export by package source, library version and digest, kind and name.
    ///
    /// # Errors
    ///
    /// Rejects a stale pin or missing/ambiguous selector.
    pub fn resolve(
        &'a self,
        source: &str,
        version: &str,
        digest: [u8; 32],
        kind: WorkflowKind,
        name: &str,
    ) -> Result<ResolvedWorkflow<'a>, WorkflowLibraryError> {
        let mut found = None;
        for (library_index, library) in self.libraries.iter().enumerate() {
            if library.source != source || library.version != version {
                continue;
            }
            if library.digest != digest {
                return Err(WorkflowLibraryError::Digest);
            }
            for (export_index, export) in library.exports.iter().enumerate() {
                if export.kind == kind && export.name == name {
                    if found.is_some() {
                        return Err(WorkflowLibraryError::Ambiguous);
                    }
                    found = Some((library_index, export_index));
                }
            }
        }
        let (library_index, export_index) = found.ok_or(WorkflowLibraryError::Missing)?;
        let library = &self.libraries[library_index];
        let export = &library.exports[export_index];
        let entry = self.entries[library_index][export_index];
        Ok(ResolvedWorkflow {
            library,
            export,
            entry,
            prepared: Arc::clone(&self.prepared),
        })
    }
}

fn has_duplicates(items: &[String]) -> bool {
    items.windows(2).any(|pair| pair[0] == pair[1])
}

fn manifest_digest(
    source: &str,
    version: &str,
    package: [u8; 32],
    exports: &[WorkflowExport],
) -> [u8; 32] {
    fn field(bytes: &mut Vec<u8>, value: &[u8]) {
        bytes.extend_from_slice(&(value.len() as u64).to_be_bytes());
        bytes.extend_from_slice(value);
    }
    let mut bytes = Vec::new();
    field(&mut bytes, b"ratio-workflow-library-v1");
    field(&mut bytes, source.as_bytes());
    field(&mut bytes, version.as_bytes());
    field(&mut bytes, &package);
    for export in exports {
        field(&mut bytes, export.kind.label().as_bytes());
        field(&mut bytes, export.name.as_bytes());
        field(&mut bytes, export.path.as_bytes());
        field(&mut bytes, &export.contract.input);
        field(
            &mut bytes,
            &(export.contract.required.len() as u64).to_be_bytes(),
        );
        for required in &export.contract.required {
            field(&mut bytes, &[u8::from(*required)]);
        }
        field(&mut bytes, &export.contract.output);
        field(
            &mut bytes,
            &(export.contract.errors.len() as u64).to_be_bytes(),
        );
        for error in &export.contract.errors {
            field(&mut bytes, error.as_bytes());
        }
        field(&mut bytes, b"capabilities");
        field(
            &mut bytes,
            &(export.contract.capabilities.len() as u64).to_be_bytes(),
        );
        for capability in &export.contract.capabilities {
            field(&mut bytes, capability.as_bytes());
        }
    }
    crate::checker::sha256(&bytes)
}

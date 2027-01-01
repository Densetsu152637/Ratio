//! Release-pinned workflow library manifests for Ratio's embedded standard packages.

use crate::{
    WorkflowContract, WorkflowExport, WorkflowKind, WorkflowLibrary, WorkflowLibraryError, ir,
};

const EXPORTS: &[(&str, WorkflowKind, &str)] = &[
    ("default", WorkflowKind::Task, "task"),
    ("default", WorkflowKind::Turn, "turn"),
    ("default", WorkflowKind::Turn, "turn_streaming"),
    ("consul_escalation", WorkflowKind::Task, "task"),
    ("consul_escalation", WorkflowKind::Turn, "turn"),
    ("deliberation", WorkflowKind::Verify, "assess"),
    ("plan_execute_verify", WorkflowKind::Turn, "turn"),
    ("self_consistency", WorkflowKind::Task, "solve"),
    ("self_consistency", WorkflowKind::Turn, "turn"),
    ("tdd_fix", WorkflowKind::Task, "fix"),
    ("workflow", WorkflowKind::Verify, "agent_options"),
];

/// Builds manifests for all seven standard packages embedded in this Ratio release.
///
/// `program` must be the lowered result of a clean check that loaded all seven packages, usually
/// through a user package importing each one. Each manifest uses the embedded package version
/// and matching checked package closure digest. This function only reads package and signature
/// metadata; it does not run any workflow.
///
/// # Errors
///
/// Returns [`WorkflowLibraryError::PackagePin`] if any embedded package is missing from the
/// checked program, or [`WorkflowLibraryError::Contract`] if an export lacks valid workflow
/// signature metadata.
pub fn std_workflow_libraries(
    program: &ir::Program,
) -> Result<Vec<WorkflowLibrary>, WorkflowLibraryError> {
    crate::std_packages()
        .iter()
        .map(|embedded| {
            let source = embedded.qualified_name();
            let package = program
                .packages
                .iter()
                .find(|package| package.name == source)
                .ok_or(WorkflowLibraryError::PackagePin)?;
            let version = embedded
                .version()
                .ok_or(WorkflowLibraryError::Malformed)?
                .to_string();
            let exports = EXPORTS
                .iter()
                .filter(|(name, _, _)| source.strip_prefix("std:") == Some(*name))
                .map(|(_, kind, name)| workflow_export(program, &source, *kind, name))
                .collect::<Result<Vec<_>, _>>()?;
            WorkflowLibrary::new(&source, version, package.closure_hash, exports)
        })
        .collect()
}

fn workflow_export(
    program: &ir::Program,
    source: &str,
    kind: WorkflowKind,
    name: &str,
) -> Result<WorkflowExport, WorkflowLibraryError> {
    let mut found = None;
    for (module_index, module) in program.modules.iter().enumerate() {
        if module.package != source {
            continue;
        }
        for (item_index, item) in module.items.iter().enumerate() {
            let Some(item) = item.as_ref() else {
                continue;
            };
            if item.public && item.name == name {
                if found.is_some() {
                    return Err(WorkflowLibraryError::Ambiguous);
                }
                found = Some((
                    ir::ItemId {
                        module: u32::try_from(module_index)
                            .map_err(|_| WorkflowLibraryError::Missing)?,
                        item: u32::try_from(item_index)
                            .map_err(|_| WorkflowLibraryError::Missing)?,
                    },
                    module.path.clone(),
                ));
            }
        }
    }
    let (item, path) = found.ok_or(WorkflowLibraryError::Missing)?;
    let signature = program
        .workflow_signatures
        .iter()
        .find(|signature| signature.item == item)
        .ok_or(WorkflowLibraryError::Contract)?;
    Ok(WorkflowExport {
        kind,
        name: name.to_owned(),
        path,
        contract: WorkflowContract {
            input: signature
                .input_digest
                .ok_or(WorkflowLibraryError::Contract)?,
            required: signature.required.clone(),
            output: signature
                .output_digest
                .ok_or(WorkflowLibraryError::Contract)?,
            errors: signature.errors.clone(),
            capabilities: signature.capabilities.clone(),
        },
    })
}

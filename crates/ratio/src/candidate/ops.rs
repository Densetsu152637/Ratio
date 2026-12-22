//! Model-facing candidate operations. A host supplies the authorized, checked base snapshot.

use std::collections::BTreeSet;

use crate::behavioral_diff::Version;
use crate::checker::tune::{Literal, Range};
use crate::host::{HostError, OpFamily, Operation};
use crate::interp::overlay::MAX_OVERLAY_BYTES;
use crate::interp::trusted_patch::{MAX_PATCH_BYTES, PatchOp, Proposal};
use crate::names::{Loaded, Registry};
use crate::{Labels, Prepared, Value};

use super::{CandidateId, CandidateStatus, CandidateStore, Knob, Rationale, harness_knobs};

const MAX_KNOB_BYTES: usize = 2048;

pub(super) fn arity(builtin: &str) -> Option<usize> {
    match builtin {
        "meta.harness_knobs" | "meta.candidate_status" => Some(1),
        "meta.propose_tool" => Some(2),
        "meta.propose_overlay" | "meta.propose_patch" => Some(4),
        _ => None,
    }
}

/// State chosen by the host, separate from the model's operation arguments.
pub struct OperationContext<'a> {
    pub prepared: &'a Prepared,
    pub base: Option<CheckedBase<'a>>,
    pub patch: Option<PatchContext<'a>>,
}

/// The exact checked package the host allows the model to inspect or overlay.
pub struct CheckedBase<'a> {
    pub name: &'a str,
    pub version: Version<'a>,
}

/// An authorized R2 target and the host's checker inputs for it.
pub struct PatchContext<'a> {
    pub name: &'a str,
    pub base_version: &'a str,
    pub registry: &'a dyn Registry,
    pub builtin: &'a dyn Registry,
    pub allowed_models: &'a BTreeSet<String>,
    pub canary: &'a dyn Fn(&Loaded) -> bool,
}

/// Handle a candidate operation without changing the current harness, pin or registry.
///
/// The store is session-owned. The caller selects checked bases from the allowed session
/// snapshot, and must give R2 the registry for the same snapshot as its base version.
///
/// # Errors
///
/// Refuses unsupported operations, malformed or labelled arguments, unavailable targets,
/// and proposals rejected by the candidate store.
pub fn dispatch(
    store: &mut CandidateStore,
    operation: &Operation,
    context: &OperationContext<'_>,
) -> Result<Value, HostError> {
    let arity = arity(&operation.builtin)
        .ok_or_else(|| HostError::unsupported("unknown candidate operation"))?;
    if operation.family != OpFamily::Meta
        || operation.secret
        || !operation.rendered.is_empty()
        || operation.args.len() != arity
        || operation
            .args
            .iter()
            .any(|(_, value)| value.may_be_labelled() && !value.scan().is_empty())
    {
        return Err(invalid());
    }
    match &*operation.builtin {
        "meta.harness_knobs" => {
            let base = checked_base(context, text(operation, "name")?)?;
            let knobs = harness_knobs(base).map_err(|_| refused())?;
            knob_listing(context.prepared, knobs)
        }
        "meta.propose_overlay" => {
            let base = checked_base(context, text(operation, "name")?)?;
            let values = argument(operation, "values")?;
            let document = overlay_document(context.prepared, &base, values)?;
            let rationale = rationale(operation)?;
            let id = store
                .propose_overlay(base, &document, rationale)
                .map_err(|_| refused())?;
            candidate_value(id)
        }
        "meta.propose_tool" => {
            // The source-only tool schema uses a standard, testable rationale.
            let rationale = Rationale::new(
                "The proposed tool may help complete the task.",
                "The held-out passing count will improve over the baseline.",
            )
            .map_err(|_| refused())?;
            let id = store
                .propose_tool(
                    text(operation, "name")?,
                    text(operation, "source")?,
                    rationale,
                )
                .map_err(|_| refused())?;
            candidate_value(id)
        }
        "meta.propose_patch" => propose_patch(store, operation, context),
        "meta.candidate_status" => {
            let id = argument(operation, "id")?
                .as_int()
                .and_then(|id| u64::try_from(id).ok())
                .ok_or_else(invalid)?;
            status_value(
                store
                    .candidate_status(CandidateId(id))
                    .ok_or_else(unavailable)?,
            )
        }
        _ => unreachable!("candidate operation was recognized above"),
    }
}

fn checked_base<'a>(context: &OperationContext<'a>, name: &str) -> Result<Version<'a>, HostError> {
    let base = context
        .base
        .as_ref()
        .filter(|base| base.name == name)
        .ok_or_else(unavailable)?;
    Ok(Version {
        program: base.version.program,
        package: base.version.package,
        summary: base.version.summary,
    })
}

fn argument<'a>(operation: &'a Operation, name: &str) -> Result<&'a Value, HostError> {
    operation
        .args
        .iter()
        .find(|(key, _)| &**key == name)
        .map(|(_, value)| value)
        .ok_or_else(invalid)
}

fn text<'a>(operation: &'a Operation, name: &str) -> Result<&'a str, HostError> {
    argument(operation, name)?.as_text().ok_or_else(invalid)
}

fn rationale(operation: &Operation) -> Result<Rationale, HostError> {
    Rationale::new(
        text(operation, "hypothesis")?,
        text(operation, "predicted_effect")?,
    )
    .map_err(|_| refused())
}

fn overlay_document(
    prepared: &Prepared,
    base: &Version<'_>,
    values: &Value,
) -> Result<String, HostError> {
    let package = base
        .program
        .packages
        .get(base.package)
        .ok_or_else(unavailable)?;
    if values.kind_name() != "Json" || values.weight() > MAX_OVERLAY_BYTES as u64 {
        return Err(invalid());
    }
    let values = ratio_eval::to_json_text(prepared, values);
    if !values.starts_with('{') {
        return Err(invalid());
    }
    let package_name = ratio_eval::to_json_text(prepared, &Value::text(&package.name));
    let document = format!(
        "{{\"package\":{package_name},\"base_closure_hash\":\"{}\",\"values\":{values}}}",
        package.closure_hash_hex()
    );
    if document.len() > MAX_OVERLAY_BYTES {
        return Err(invalid());
    }
    Ok(document)
}

fn propose_patch(
    store: &mut CandidateStore,
    operation: &Operation,
    context: &OperationContext<'_>,
) -> Result<Value, HostError> {
    let name = text(operation, "name")?;
    let patch = context
        .patch
        .as_ref()
        .filter(|patch| patch.name == name)
        .ok_or_else(unavailable)?;
    let values = argument(operation, "ops")?;
    if values.weight() > 2 * MAX_PATCH_BYTES as u64 {
        return Err(invalid());
    }
    let fields = values
        .elements()
        .ok_or_else(invalid)?
        .into_iter()
        .map(|op| {
            Ok((
                op.field("at").ok_or_else(invalid)?,
                op.field("replace").ok_or_else(invalid)?,
            ))
        })
        .collect::<Result<Vec<_>, HostError>>()?;
    let ops = fields
        .iter()
        .map(|(at, replace)| {
            Ok(PatchOp {
                at: at.as_text().ok_or_else(invalid)?,
                replace: replace.as_text().ok_or_else(invalid)?,
            })
        })
        .collect::<Result<Vec<_>, HostError>>()?;
    let id = store
        .propose_patch(
            patch.registry,
            patch.builtin,
            &Proposal {
                name,
                base_version: patch.base_version,
                ops: &ops,
            },
            patch.allowed_models,
            patch.canary,
            rationale(operation)?,
        )
        .map_err(|_| refused())?;
    candidate_value(id)
}

fn candidate_value(id: CandidateId) -> Result<Value, HostError> {
    i64::try_from(id.0).map(Value::int).map_err(|_| refused())
}

fn status_value(status: CandidateStatus) -> Result<Value, HostError> {
    let document = match status {
        CandidateStatus::Pending => r#"{"status":"pending"}"#.to_owned(),
        CandidateStatus::Evaluated(totals) => format!(
            "{{\"status\":\"evaluated\",\"cases\":{},\"passing\":{}}}",
            totals.cases, totals.passing
        ),
    };
    json(&document)
}

fn knob_listing(prepared: &Prepared, knobs: Vec<Knob>) -> Result<Value, HostError> {
    const COMPLETE: &str = "],\"truncated\":false}";
    const TRUNCATED: &str = "],\"truncated\":true}";
    let mut document = String::from("{\"knobs\":[");
    let mut truncated = false;
    for (index, knob) in knobs.into_iter().enumerate() {
        let entry = ratio_eval::to_json_text(prepared, &knob_value(knob)?);
        if document.len() + entry.len() + 1 + COMPLETE.len() > MAX_KNOB_BYTES {
            truncated = true;
            break;
        }
        if index > 0 {
            document.push(',');
        }
        document.push_str(&entry);
    }
    document.push_str(if truncated { TRUNCATED } else { COMPLETE });
    json(&document)
}

fn knob_value(knob: Knob) -> Result<Value, HostError> {
    let mut fields = vec![("name", Value::text(&knob.name))];
    match knob.range {
        Range::Int { first, last } => {
            fields.extend([
                ("kind", Value::text("int")),
                ("first", Value::int(first)),
                ("last", Value::int(last)),
            ]);
        }
        Range::Text(choices) | Range::Enum { choices, .. } => {
            let choices = Value::list(choices.iter().map(|text| Value::text(text)).collect())
                .map_err(|_| refused())?;
            fields.extend([("kind", Value::text("choice")), ("choices", choices)]);
        }
        Range::List { choices, .. } => {
            let choices = choices
                .into_iter()
                .map(|items| {
                    Value::list(
                        items
                            .into_iter()
                            .map(|item| match item {
                                Literal::Int(n) => Value::int(n),
                                Literal::Text(text) => Value::text(&text),
                            })
                            .collect(),
                    )
                })
                .collect::<Result<Vec<_>, _>>()
                .and_then(Value::list)
                .map_err(|_| refused())?;
            fields.extend([("kind", Value::text("list")), ("choices", choices)]);
        }
    }
    Value::record(fields).map_err(|_| refused())
}

fn json(document: &str) -> Result<Value, HostError> {
    Value::json_from_str(document, Labels::NONE).map_err(|_| refused())
}

fn invalid() -> HostError {
    HostError::Invalid {
        message: "invalid candidate operation arguments".into(),
    }
}

fn refused() -> HostError {
    HostError::Invalid {
        message: "candidate proposal was refused".into(),
    }
}

fn unavailable() -> HostError {
    HostError::NotFound {
        message: "candidate or authorized target unavailable".into(),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::candidate::{HeldOutAggregates, SessionKey};
    use crate::{Loader, MemoryRegistry, PackageId, PackageName, QualifiedName, RelPath, Source};

    fn prepared() -> Arc<Prepared> {
        let package = PackageId::new(Source::User, PackageName::parse("app").unwrap());
        let main = RelPath::parse("main.ratio").unwrap();
        let mut registry = MemoryRegistry::new();
        registry.set_entry(&package, main.clone());
        registry.add_file(&package, main, b"pub fn main() -> Int { 1 }".to_vec());
        let builtin = MemoryRegistry::new();
        let loaded =
            Loader::new(&registry, &builtin).load(&QualifiedName::parse("user:app").unwrap());
        let checked = crate::check(&loaded);
        let program = crate::lower(&loaded, &checked).unwrap();
        crate::prepare(&program).unwrap()
    }

    #[test]
    fn reports_only_status_and_held_out_counts() {
        let prepared = prepared();
        let pending = status_value(CandidateStatus::Pending).unwrap();
        assert_eq!(
            ratio_eval::to_json_text(&prepared, &pending),
            r#"{"status":"pending"}"#,
        );
        let evaluated = status_value(CandidateStatus::Evaluated(HeldOutAggregates {
            cases: 12,
            passing: 9,
        }))
        .unwrap();
        assert_eq!(
            ratio_eval::to_json_text(&prepared, &evaluated),
            r#"{"status":"evaluated","cases":12,"passing":9}"#,
        );
    }

    #[test]
    fn the_model_cannot_supply_a_patch_base_version() {
        let prepared = prepared();
        let mut store = CandidateStore::new(SessionKey::new([7; 32]));
        let error = dispatch(
            &mut store,
            &Operation {
                family: OpFamily::Meta,
                builtin: Arc::from("meta.propose_patch"),
                args: vec![
                    (Arc::from("name"), Value::text("user:app")),
                    (Arc::from("base_version"), Value::text("1.0.0")),
                    (Arc::from("ops"), Value::list(Vec::new()).unwrap()),
                    (Arc::from("hypothesis"), Value::text("latency will fall")),
                    (
                        Arc::from("predicted_effect"),
                        Value::text("one fewer model call"),
                    ),
                ],
                rendered: Vec::new(),
                secret: false,
            },
            &OperationContext {
                prepared: &prepared,
                base: None,
                patch: None,
            },
        )
        .unwrap_err();
        assert!(matches!(error, HostError::Invalid { .. }));
    }
}

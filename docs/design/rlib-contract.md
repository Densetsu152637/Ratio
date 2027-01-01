# Workflow library export contract

Ratio hosts can select a reusable workflow without relying on a profile or an implicit package
order. A `WorkflowLibrary` names one source-qualified package, its semantic version, the checked
package closure digest, and its exports. The constructor sorts exports and contract lists before
computing a stable manifest digest. Persist both the version and digest; selection requires both.

## Export kinds

Use `WorkflowKind::Task` for a public `@task` harness, `Turn` for a public `@turn` harness, and
`Verify` for a public function used to check a result. Each export declares one package
relative module path and name. Two libraries may export the same kind and name; callers select
with the source-qualified package plus version and digest. Duplicate names inside one library
and kind are rejected.

```ratio
@task
pub harness review(task: TaskInput) -> Report
  with { context: main }
{
  let conv = context.main()
  context.append_task(conv, task)
  { text: "reviewed", ok: true }
}
```

```ratio
@turn
pub harness turn(turn: Turn) -> Reply
  with { context: main }
{
  let conv = context.main()
  context.append_turn(conv, turn)
  { text: "ready" }
}
```

```ratio
pub fn verify(report: Report) -> Bool {
  report.ok
}
```

## Pinning and invocation

Build manifests from a clean checked/lowered program. Set `package_digest` to the owning
`ir::Package::closure_hash`; this binds the export to that source package and its imported
versions. The manifest digest additionally covers the library version, ordered selectors,
versioned checked-type identities for inputs and output, ordered required/defaulted parameter
flags, declared error names and required capability names. The lowerer carries those identities,
transitive effect/tool capabilities and supported error kinds on public callable items. Catalog
construction requires type and capability metadata to match exactly; declared errors must be a
subset of the checked error kinds. Runtime values that cannot be checked against their compiled
types fail closed. Type identities include complete record structure and nominal enum origins;
record aliases remain structural because Ratio's checked type system treats equal records as the
same type.

Construct `WorkflowCatalog::checked(program, libraries)` before invoking any export. It rejects
empty or malformed manifests, duplicate selectors, missing packages, closure mismatches and
exports that do not resolve uniquely to a public entry of the requested kind. Then resolve with
all five selector fields: source, version, manifest digest, kind and name.

Call `ResolvedWorkflow::invoke` with a `WorkflowInvocation` request containing `args`,
`input_digest`, `capabilities`, `limits`, `cancel`, `session`, `host`, and optional `tape`. It
checks the pinned input contract and capabilities before evaluation;
Ratio checks runtime argument values against the compiled signature before the body runs. Opaque
images are checked directly inside nested values; `TrustedPrompt` additionally requires
checker-derived trust provenance. `model.examples` preserves that provenance only for its
checked `TrustedPrompt` result and after validating every example's text and `Verified` proof.
Text and prompt values without that provenance fail closed, including values assembled by runtime
helpers that do not preserve a trust proof. The wrapper
validates the returned value against the compiled return type and rejects raised errors
outside the declared subset of checked `ErrorKind` variants. Tape recording or replay is supplied
through the same invocation. An input digest or capability mismatch returns before evaluation,
so the body cannot run.

The catalog does not make fresh model calls deterministic. Ratio's tape replay reproduces the
same pinned code and input against recorded model, tool and host observations; it returns the
same ordered decisions, outputs and failures without repeating those effects. Fresh observations
may differ.

See [`conformance/workflow-library`](../../conformance/workflow-library/README.md) for the three
entry kinds and selector cases.

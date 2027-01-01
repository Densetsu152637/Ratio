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
canonical input and output schema digests, declared error names and required capability names.
The lowerer carries compiler-derived input/output schema digests and transitive effect/tool
capabilities on public callable items. Catalog construction requires the declared metadata to
match this evidence exactly. Unsupported schemas and declared raised-error lists fail closed;
Ratio does not currently infer a closed set of raised errors for arbitrary functions.

Construct `WorkflowCatalog::checked(program, libraries)` before invoking any export. It rejects
empty or malformed manifests, duplicate selectors, missing packages, closure mismatches and
exports that do not resolve uniquely to a public entry of the requested kind. Then resolve with
all five selector fields: source, version, manifest digest, kind and name.

Call `ResolvedWorkflow::preflight` before evaluation with the actual input schema digest and the
host's available capabilities. After evaluation, call `validate_result` with the returned output
schema digest or error name. A mismatch is a failed contract and must be reported as such.

The catalog does not make fresh model calls deterministic. Ratio's tape replay reproduces the
same pinned code and input against recorded model, tool and host observations; it returns the
same ordered decisions, outputs and failures without repeating those effects. Fresh observations
may differ.

See [`conformance/workflow-library`](../../conformance/workflow-library/README.md) for the three
entry kinds and selector cases.

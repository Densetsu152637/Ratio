# Workflow library exports

The export contract has three entry kinds. Each example is a package-relative Ratio source file;
the manifest pairs its kind, public name and path with checked input/output schema digests,
declared errors and capabilities.

| Kind | Example | Checked Ratio declaration |
| --- | --- | --- |
| `task` | [`task.ratio`](task.ratio) | Public `@task` harness |
| `turn` | [`turn.ratio`](turn.ratio) | Public `@turn` harness |
| `verify` | [`verify.ratio`](verify.ratio) | Public pure verifier function |

Selectors include source-qualified library, version, manifest digest, kind and name. Identical
names in different libraries remain distinct. Construction and catalog checking reject empty,
malformed, duplicate, stale and unresolved exports before selection or invocation. The Rust
integration tests exercise those boundaries and the input/capability/output/error checks.

Tape replay is deterministic for the same pinned program, input and recorded observations. It
replays model/tool/host outcomes and ordered decisions without repeating their effects; it does
not predict fresh model output.

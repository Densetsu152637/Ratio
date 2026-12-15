# ratio-ir

The Ratio Core IR: the first half of stage 6 of the
[implementation plan](../../spec/10-implementation.md) (chapter 01, decision R2). Hosts do not
depend on this crate; the [`ratio` facade](../ratio/README.md) re-exports it as `ratio::ir`, with
`ratio::lower` and `ratio::IR_VERSION`.

## What it does

`lower(&loaded, &checked)` turns a cleanly checked load into a `Program`: every module, its
items (functions, harnesses, prompts, constants, `state`), and the enums and types the nodes
refer to. Only a clean check lowers (`LowerError::NotClean`); a node the checker's side tables
do not describe is an internal error, never a guess. The walk runs on a large stack with its own
depth bound, as the checker does.

The IR is a tree of expressions in which:

- every name is resolved: locals to per-function slots (captures first named by the closure),
  items to `ItemId`s, built-ins by the name a program writes (`list.push`);
- every effect is an explicit `ExprKind::Effect` node (a call of a built-in without `@pure` in
  the checker's table: `trust`, `model.generate`, `tools.*`, …);
- every loop is an explicit loop node (`For`, `While`, `WhileLet`, `Loop`, `Repeat`);
- the sugar is gone: `|>` and method calls are calls with their arguments in written order and
  an explicit parameter order (`ArgFrom`), interpolation is `Concat` of `Show` parts (with the
  format spec), `?.` is `OptChain`, record literals that build maps are `Map`, model names are
  `ModelRef.Named` variants.

`par`, `race`, `with timeout`, `with` and call overrides stay explicit nodes: their branch and
site ids are what effect keys will name (stage 11). A harness's declared configuration is
lowered in the harness's own frame, after its parameters, since it is evaluated with them
bound (chapter 04). Every program holds the prelude enums the interpreter builds values of
(`RUNTIME_ENUMS`) and those `meta`'s frame readers build (`FRAME_ENUMS`, stage 10); the
canonical form names only the enums a package refers to, so neither changes an IR hash.

## The canonical form and the hash

`canon::canonical_text(&program, package)` is the package's canonical serialisation: UTF-8
S-expressions, one item per line, modules in path order, items in source order. Every
cross-reference is written by what it names (`(item "user:app" "main.ratio" "score")`,
`(builtin "list.push")`); types and enums by numbers local to the package, defined once in a
trailing `defs` section in order of first reference; floats as their 16 hexadecimal IEEE 754
digits. Nothing depends on load order, the platform, pointer width or hash-map order, and source
positions are left out, so layout and comments do not change the hash.

Writing the form numbers the package's expressions in pre-order (`Expr::id`): with the package
hash, an expression's number is its **site id**. `Package::hash` is `sha256` over the form, which
starts with `ratio-ir <IR_VERSION>` and `stdlib <STDLIB_VERSION>` and ends with a `prompts` line
for each group of built-in prompt texts the package uses (`ratio_ir::prompts`, stage 12), so a
changed text changes the hash of the packages that use it and of no other. The lowering marks a
`task` section whose value is a `Brief` (`SectionKind::TaskBrief`), resolves a `format`
section's type, lowers a section's `priority` clause to an `include-inline` of
`model.prioritize` (`SectionKind::IncludeInline`: an `include` that adds no included mark, so
the section renders as written in place) and an `examples` section to an `include` of the
built-in the checker chose, and appends the result type of every model built-in that decodes its
reply to its type arguments. The interpreter's prepared form (`ratio-eval`) is built from the IR
and never hashed, so `IR_VERSION` does not cover it. `IR_VERSION` is 2 since stage 12, whose
`prompts` lines, `task-brief` section kind and result-typed model effects changed the form
(every hash of version 1 differs). Slice S's `include-inline` kind did not bump it: only a
package using the `priority` clause lowers to it, so every other package's form and hash are
unchanged (chapter 10, "Versions").

## Closure hashes

`closure::closure_text(&program, &loaded, package)` names a package's whole import closure, one
line each: `ratio-closure 1`, `ratio-ir <IR_VERSION>`, `stdlib <STDLIB_VERSION>`, `builtins <the
checker's built-in tables' digest>` (`ratio_check::builtins_digest`: every built-in's name,
signature and attributes, and the prelude), `authored-rules <AUTHORED_RULES_VERSION>`, `framing <the
framing rules' digest>`, `root "<package>"`, then `package "<name>" "<meta version>" <IR hash>`
for the package and every package its modules import, transitively, sorted by name.
`Package::closure_hash` is its `sha256`, set by `lower` (which refuses rather than leave a
placeholder). Each IR hash covers its package's items, types and prompt-text digests, so a change
anywhere in the closure, a version, the framing rules or the IR version changes the hash; other
packages of the load, load order and the platform do not. Chapter 07 pins authored versions and
keys caller-tier approvals by it. `Program::signatures` keeps every harness's parameter names,
types and defaults for a host's `run_harness` decoding; it is not part of the canonical form.

`tests/lowering_snapshot.rs` pins the IR hash, closure hash, overlay hash, canonical text and the
whole lowered program of every conformance program that checks cleanly (`RATIO_BLESS=1` rewrites
`tests/lowering_snapshot.txt`); a restructuring of the lowering must leave it unchanged.
`tests/hash.rs` holds a hash snapshot that CI checks on Linux, Windows and macOS, and checks that
layout does not change the hash, that meaning does, and that every expression has its own site.

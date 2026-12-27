# `meta`: introspection and loading harnesses

## The registry

| Built-in | Signature | Semantics | Fails with | Needs |
| --- | --- | --- | --- | --- |
| `meta.harnesses` | `(query: Str? = none) -> [HarnessInfo]` | Registered packages this package may load (chapter 03, trust follows source): `{ name: Untrusted<Str> (source-qualified), version: Untrusted<Str>, source: std \| user \| plugin \| project \| authored, description: Untrusted<Str>, entries: [turn \| task], public: [Signature], hash, trust_sites: Int, offered: Bool }`, best match first | — | `meta` |
| `meta.harness` | `<H>(name: Untrusted<Str>) -> H` | Loads a public harness of a **declared package** (below), checking that its signature is the harness type `H` the caller expects (`meta.harness::<harness(Str) -> Untrusted<Str>>("critics.strict")`). `name` is a lookup, not a sink (chapter 03), and may be untrusted: the engine asks the host, which answers with a declared package (source-qualified) and the name of one of its public harnesses; the engine checks them and builds the value itself. A harness of an authored or project package returns untrusted results: `H` matches it only with every part of its result that can hold text under `Untrusted`. A computed or `authored:` name also types the load for an untrusted result (`C0045`), and the result cannot be a function, harness, handle or task. The harness may only be called, never used as a function value (README, conventions), and `harnesses.check` follows the names it is called with | `NotFound` (not declared, or no such public harness), `Invalid` (signature differs; a malformed or labelled answer), `Denied` (trust rules), and the host's refusal | `meta` |
| `meta.has_harness` | `(name: Untrusted<Str>) -> Bool` | Whether `meta.harness` would find it (ignoring the signature) | — | `meta` |
| `meta.setting` | `(key: Str) -> Str?` | The value of `key` in `[harness.settings."<package>"]` of the **user's and the environment's** configuration, never a project's, so it is trusted text like `harness.select` (chapter 08), or `none` when unset. `<package>` is the qualified name of the package that contains the call (the call site, not the calling frame's package). `key` is an identifier: ASCII letters, digits and `_`, 1 to 64 characters, checked when it is a literal and otherwise when the call runs. The host reads the setting and answers at most 4 KiB; the answer is recorded on the tape and a replay takes it from the tape. **Model-written code cannot read a setting itself: an authored package always gets `none`**, without the host being asked. A package may pass its own setting on like any trusted value, so settings must not hold secrets | `Invalid` (key not an identifier; answer over 4 KiB) | `meta` |
| `meta.signature` | `<H>(h: H) -> Signature` | A harness's parameters and result, with their JSON Schemas: `{ name, params: [{ name, kind, schema, default? }], returns: { kind, schema } }` (`kind` is the type as Ratio writes it; every name and kind is `Untrusted<Str>`, since an author chose them) | — | `pure` |
| `meta.package` | `() -> PackageInfo` | This package: `{ name, version, hash, source, path }` (`name`, `version` and `path` are `Untrusted<Str>`) | — | `meta` |
| `meta.trust_sites` | `() -> [Site]` | Every `trust`, `as_task` and `declassify` site of this package and, transitively, of everything it imports or can load (what `harnesses.check` lists) | — | `meta` |
| `meta.author` | `(name: Str, source: Untrusted<Str>, description: Untrusted<Str>) -> AuthoredVersion` | Writes a new version of an **authored** harness package to the session's authored area (chapter 07): checks it (parse, types, taint, no trust sites), pins it by IR hash and journals it; returns `{ name: "authored:session/<name>", version: Int, closure_hash, diagnostics, diffs_from_previous }`. A package with errors is stored but not loadable; harnesses with trusted parameter types are marked not runnable by models | `Invalid` (too large, bad name), `Denied` | `tool:`*`write_harness`* |
| `meta.authored` | `() -> [AuthoredVersion]` | The authored packages of this session and environment, every version, newest first, with who wrote each (agent id) and its approval status | — | `meta` |
| `meta.harness_knobs` | `(name: Untrusted<Str>) -> Json` | Lists the authorized harness's evolvable knobs within the result size limit | `NotFound`, `Invalid` | `meta` |
| `meta.propose_overlay` | `(name: Untrusted<Str>, values: Json, hypothesis: Untrusted<Str>, predicted_effect: Untrusted<Str>) -> Int` | Stores a pending overlay pinned to the authorized base and returns a session-local candidate ID | `NotFound`, `Invalid` | `meta` |
| `meta.propose_tool` | `(name: Untrusted<Str>, source: Untrusted<Str>) -> Int` | Checks isolated authored tool source and stores a pending candidate with a host-defined prediction | `Invalid` | `meta` |
| `meta.propose_patch` | `(name: Untrusted<Str>, ops: [{ at: Untrusted<Str>, replace: Untrusted<Str> }], hypothesis: Untrusted<Str>, predicted_effect: Untrusted<Str>) -> Int` | Applies R2 rules using the host's authorized base and stores a pending patch candidate | `NotFound`, `Invalid` | `meta` |
| `meta.candidate_status` | `(id: Int) -> Json` | Returns pending status, or whether the candidate passes more held-out cases than its base. The host limits how many verdicts a session reads (chapter 11) | `NotFound`, `Invalid` | `meta` |

## Declared packages

The host declares the packages `meta.harness` may load **when the turn is prepared**. Each is
loaded, checked and lowered as an authored harness is (chapter 07) and linked into the one
prepared program, with its source imports and closure hash unchanged. At most 16 packages may be
declared, holding at most 256 KiB of source together (their own modules, not their imports); a
declared package may not add model tools. Nothing is loaded at run time: a name outside the
declared packages is a catchable error at no cost, and so is a wrong type or a refusing host. **A
package written during a turn is such a case: it is available from the next turn**, and the
message says so.

The tape records the host's answer and the closure hash of the package it named. A replay takes
both from the tape without asking the host; a closure hash that differs from the program's is
refused, and so is a recorded answer that names no closure hash, or a recorded load of a package
that is no longer declared; the evaluation does not continue.

Trust follows source (chapter 03) by the package that contains the call: a user, project, plugin or
authored package loads only its own package and packages it may import, with one exception: a user
package may also load a declared authored package, although it cannot import one. A `std` package
loads any declared package. Any other load is `Denied`, live, on replay and on resume. The results of
an authored or project harness stay untrusted whoever loads it, and a type argument that claims a
trusted result is `Invalid`. An answer that carries labels is `Invalid`. A host must run an authored
harness loaded this way in the contained tier (chapter 07).

## The frame

| Built-in | Signature | Semantics | Fails with | Needs |
| --- | --- | --- | --- | --- |
| `meta.frame` | `() -> FrameInfo` | `{ name, title, depth, path, model, effort, mode, location, attended, context: fresh \| fork \| none \| main, tools: Int }` (`name` is the harness's name; `harness` is a keyword; `name`, `title` and `path` are `Untrusted<Str>`) | — | `engine` |
| `meta.caller` | `() -> CallerInfo?` | The calling harness and call site, `{ name: Untrusted<Str>, site }`; `none` in an entry | — | `engine` |
| `meta.depth` | `() -> Int` | The frame depth (0 in an entry) | — | `engine` |
| `meta.limits` | `() -> FrameLimits` | The frame's caps (budget, depth, width, heap) after attenuation | — | `engine` |
| `meta.site` | `() -> Site` | The current source position and frame path (`Site.file` and `Site.frame` are `Untrusted<Str>`) | — | `pure` |
| `meta.permissions` | `() -> PermissionView` | `{ mode, location, paths: [Str], extra_rules: [Rule], tools: [Str] }` for this frame | — | `engine` |
| `meta.can` | `(tool: Str, arguments: Json = {}) -> Decision` | What the engine would decide for this call now, without running it: `run`, `ask` or `refuse`, with the reason (rule, mode, floor, profile, attenuation). Hooks and auto mode's classifier are not consulted, so `run` may still become `ask` or `blocked` at dispatch | — | `engine` |

## Evaluation

| Built-in | Signature | Semantics | Fails with | Needs |
| --- | --- | --- | --- | --- |
| `meta.evaluate` | `(candidate: Int) -> Untrusted<Str>` | Evaluate a positive candidate handle authorized by the host for this session. The host pins the suite, baseline, split and services. The answer is bounded JSON text containing only held-out aggregate counts, costs and scores | `Invalid` (malformed request or unavailable result), `Denied` (authorization or secrecy), `Unsupported` (host has no binding or cannot durably issue the call), `ToolFailed` (interrupted with no confirmed result) | `meta` |

A call must supply exactly one candidate handle. A suite argument is invalid in either
form, positional or named. The interpreter sends the request through `Host::operate` as
`OpFamily::Meta` with only `candidate`. The host must check the calling frame against
its own scope and authorize the handle for its own session before evaluating.

Replay uses the recorded answer. Resume may dispatch an unissued call once. For an
issued call without a tape answer, recovery requires the original result for the exact
session, effect key and candidate. If the host loses the binding that retained the
result, an independently verified answer from a durable host journal is required.
Without that answer, resume fails the call.

The answer says whether the capability canary passed (`canary_passed`). A missing or failed
canary leaves only that field and the held-out case count, so no score can be read as a pass.
Step counts and wall time are omitted, not rounded: exact totals would carry more about the
held-out split than an aggregate verdict needs. The host records the exact values.

Cancelling the operation or its session stops the evaluation and its child runs. The call ends
as `Cancelled`; the host retains that answer for the effect key and does not evaluate again,
and the tape carries it, so a replay has the same outcome.

## The environment

| Built-in | Signature | Semantics | Fails with | Needs |
| --- | --- | --- | --- | --- |
| `meta.tools` | `() -> [ToolInfo]` | The frame's tool universe: `{ name, source: builtin \| mcp \| plugin \| provider, offered: Bool, deferred: Bool, asks_by_default: Bool }`; descriptions of MCP and plugin tools are untrusted | — | `engine` |
| `meta.models` | `() -> [ModelCard]` | Every model in the table and the local model folders, with `allowed: Bool` for this frame's location | — | `engine` |
| `meta.engine` | `() -> EngineInfo` | `{ imperium_version, protocol_version, ratio_version, os }` | — | `engine` |
| `meta.ratio_version` | `() -> Str` | The language and standard library version (semver) | — | `pure` |
| `meta.features` | `() -> [Str]` | Optional engine features available in this session: `web_search`, `browser`, `media`, `knowledge_agents`, `tool_loading`, `code_mode`, `harness_agents`, `structured_output`, `logprobs`, … | — | `engine` |

## Model-facing harness tools

These are Imperium tools a **model** calls (defined in `imperium-protocol` and exported to
`schemas/tools/`), not Ratio built-ins, so they are not counted in the module's built-ins. They are
specified here because they are the model's side of `meta.harness` and `meta.author`.

| Tool | Parameters | Semantics | Refused when |
| --- | --- | --- | --- |
| `write_harness` | `name`, `source`, `description` | As `meta.author`: stores a new version of `authored:session/<name>`, checks it, pins it by closure hash, journals it (chapter 07). Runs without asking; a pseudo-tool for rules | The frame lacks the tool; size or count limits; a rule denies it |
| `run_harness` | `name` (qualified or bare), `arguments` (a JSON object) | Runs a `pub`, non-entry harness of a package in `harness.offered` or the session's authored areas as a child frame of the calling agent. **Every argument is decoded through the parameter schema as deep-`Untrusted`, whatever the harness's source.** A harness whose parameter types contain `Str`, `UserText`, `Brief` or `TrustedPrompt` anywhere is **not offerable**: it is refused at check time (reported "not runnable by models") and at offer time (absent from the tool's list of harnesses; a call by name is refused). Authored harnesses run at the tiers of chapter 07. The result is returned as the tool result (JSON of the declared result type), which the model reads as data | Not offered; trusted parameter types; arguments do not match the schema; contained tier impossible on the route; approval declined |

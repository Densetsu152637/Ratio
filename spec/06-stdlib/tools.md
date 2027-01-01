# `tools`: Imperium's tools

There is one built-in per Imperium tool. Each one builds the tool call the model would have made
and hands it to the engine's dispatch, so it is decided and run exactly as that call would be
(`docs/05-tools-and-isolation.md#permissions`): the frame's tool set, the permission profile, the
rules, the safety floor, the permission mode, `tool.before` and `tool.after` hooks (which may
block or rewrite it), approval, and the `tool_started` and `tool_finished` events. The arguments
are those of the tool's schema (`crates/imperium-tools/src/invocation.rs`,
`crates/imperium-protocol/schemas/tools/*.json`); Ratio adds only typed results and named
optional parameters.

A call the engine refuses raises `Denied { by }`; a tool that runs and reports failure raises
`ToolFailed` with the tool's message as untrusted text. The exception is `tools.dispatch`, which
runs calls a **model** chose and, like the native loop, turns every outcome into a tool result for
the model instead of raising.

Secret-labelled arguments (chapter 03) are refused at the sinks listed there (`run_command`, network tools, `call_tool`, `mcp_call`, non-secret writes) with `Denied { by: secrecy }`, by the host and again at dispatch.

A tool that is not offered in the session (web search turned off, no browser, no media backend, a
remote runtime without `glob`) raises `NotFound` naming the tool.

## Cancellation classes

Every tool has a **cancellation class**, which decides what happens to a call in flight when the
program cancels its branch (chapter 03). The host owns the table, the host contract tests check it
(chapter 10), and a tool the table does not list is `drain`.

| Class | Tools | On cancellation |
| --- | --- | --- |
| `abort` | `read_file`, `grep`, `glob`, `list_dir`; `web_search`, `web_fetch`; memory search and read; `run_command` only when the host's command classifier classified the command line as read-only; MCP tools that the **user's configuration** marks read-only | Stopped at once; the host acknowledges. A call that had already reached a remote server (`web_*`, MCP) is recorded `abandoned`, not `aborted`, because the remote side may still act on it |
| `drain` | Everything else: `write_file` and `edit_file`, `run_command` and `run_background` not classified read-only, the browser and preview tools, media tools, plugin tools, MCP tools not marked read-only by the user, `agents.merge`, `tools.install_extension` and the other extension and configuration tools, memory writes, session control | Runs to completion (or to its deadline); its result is discarded. An outstanding drain holds back its frame's close, later `drain`-class calls in the frame tree and the end of the turn (the drain fence, chapter 03) |

- A call waiting for an approval or a `tool.before` hook when it is cancelled is **withdrawn**,
  whatever its class (chapter 03). `tools.call_tool`, `tools.dispatch` and `tools.dispatch_all`
  take the class of the tool they run.
- **Read-only commands.** The command classifier is a conservative allowlist owned by the host
  (Imperium): a command line it does not recognise is not read-only. Until the host provides one,
  no command is read-only, so every `run_command` is `drain` and is stopped only at its deadline.
- **Read-only MCP tools.** Only the user's configuration can mark an MCP tool read-only. A server's
  own annotations never make a tool `abort`: the server is not trusted to describe itself.
- **A finite bound for every drain.** Every `drain`-class call finishes within at most 3600 s once
  started: its own timeout argument, the call's deadline, or the host's declared maximum for that
  tool, whichever is first, after which the host fails the call. A host tool that could run
  forever would turn the drain fence into an unbounded wait, so this is a requirement of the host
  contract, not a recommendation.
- `tools.command_stop` and every effect in a `defer` block are exempt from the drain fence.
- `session.control stop` is not cancellation: it drains every in-flight call whatever its class
  (chapter 01).

## Files

| Built-in | Signature | Semantics | Fails with | Needs |
| --- | --- | --- | --- | --- |
| `tools.read_file` | `(path: Untrusted<Str>, offset: Int? = none, limit: Int? = none) -> FileText` | Reads numbered lines (offset is 1-based); without `limit`, at most 2,000 lines and the read budget sized from the frame's context window; `more` and `next_offset` say how to continue. `text` is the content without line numbers | `NotFound`, `Denied`, `ToolFailed` (binary, folder) | `tool:read_file` |
| `tools.write_file` | `(path: Untrusted<Str>, content: Untrusted<Str>) -> Written` | Creates or replaces a file; `{ path, bytes, created }` | `Denied`, `ToolFailed` | `tool:write_file` |
| `tools.edit_file` | `(path: Untrusted<Str>, old: Untrusted<Str>, new: Untrusted<Str>) -> Written` | Replaces exactly one occurrence of `old`; it must match exactly and be unique | `ToolFailed` (no match, several), `Denied` | `tool:edit_file` |
| `tools.list_dir` | `(path: Untrusted<Str>, offset: Int = 0) -> Untrusted<Listing>` | Up to 500 entries, `{ entries: [{ name, dir: Bool }], more, next_offset? }` | `NotFound`, `Denied` | `tool:list_dir` |
| `tools.glob` | `(pattern: Str, path: Untrusted<Str>? = none, max_results: Int = 100, offset: Int = 0, include_ignored: Bool = false) -> Untrusted<Globbed>` | Files by name, sorted by path; `{ paths, more, next_offset?, hidden_by_rules: Int }` | `Denied`, `Invalid` (bad pattern) | `tool:glob` |
| `tools.grep` | `(pattern: Str, path: Untrusted<Str>? = none, glob: Str? = none, case_insensitive: Bool = false, context: Int = 0, max_results: Int = 100, offset: Int = 0, include_ignored: Bool = false) -> Untrusted<Grepped>` | Regular-expression search; the engine's `path:line:text` output parsed into `{ matches: [{ path, line, text, before: [Str], after: [Str] }], more, next_offset?, hidden_by_rules, raw }` | `Denied`, `Invalid` (bad regex) | `tool:grep` |

## Commands

| Built-in | Signature | Semantics | Fails with | Needs |
| --- | --- | --- | --- | --- |
| `tools.run_command` | `(command: Untrusted<Str>, timeout: Duration = 120s, check: Bool = false) -> Untrusted<CommandResult>` | Runs a shell line in the working folder under the session's isolation tier; `{ exit_code, stdout, stderr, timed_out }`. The host clamps `timeout` to 1 s to 3600 s, and the effective timeout is the smaller of that and the time left before the call's deadline (chapter 03). A non-zero exit is a normal result unless `check`, which raises `ToolFailed` | `Denied`, `Timeout` (only with `check`), `ToolFailed` (with `check`) | `tool:run_command` |
| `tools.run_background` | `(command: Untrusted<Str>) -> Process` | Starts the command in the background (`run_command` with `background: true`) and returns its handle at once. The frame that started it owns it; it is stopped when that frame's scope ends unless returned or stored in a handle-holding value passed out | `Denied`, `ToolFailed` (eight already running) | `tool:run_command` |
| `tools.command_output` | `(p: Process, since: Int? = none) -> Untrusted<ProcessOutput>` | Status (`running`, `exited { code }`, `stopped`) and output since the last read or byte `since`, at most 30,000 bytes; `next_since` continues | `NotFound` | `tool:command_output` |
| `tools.command_stop` | `(p: Process) -> ()` | Stops the process and everything it started; waits up to 10 s. Never waits behind the drain fence (below) | `NotFound` | `tool:command_stop` |

## Web and browser

| Built-in | Signature | Semantics | Fails with | Needs |
| --- | --- | --- | --- | --- |
| `tools.web_search` | `(query: Untrusted<Str>, count: Int = 10) -> Untrusted<[SearchHit]>` | `{ title, url, snippet }` per result from the configured provider. Searching never asks in Imperium; the query leaves the machine (see chapter 07, exfiltration) | `NotFound` (search off), `ToolFailed` | `tool:web_search` |
| `tools.web_fetch` | `(url: Untrusted<Str>, offset: Int? = none, limit: Int? = none) -> Untrusted<Page>` | A page as text, `{ url, final_url, title, text, more, next_offset? }`, under the domain, redirect and `robots.txt` rules and the cache | `Denied`, `ToolFailed` (refused by robots, non-text) | `tool:web_fetch` |
| `tools.browser_open` | `(url: Untrusted<Str>, new_tab: Bool = false) -> Untrusted<PageView>` | Opens a page in the agent's browser; `{ tab, url, title, text }` | `Denied`, `ToolFailed` | `tool:browser_open` |
| `tools.browser_read` | `() -> Untrusted<PageView>` | The active tab's text | `ToolFailed` (no browser) | `tool:browser_read` |
| `tools.browser_click` | `(selector: Untrusted<Str>) -> Untrusted<PageView>` | Clicks the element; asks unless allowed for the session | `Denied`, `ToolFailed` (no element) | `tool:browser_click` |
| `tools.browser_type` | `(selector: Untrusted<Str>, text: Untrusted<Str>, submit: Bool = false) -> Untrusted<PageView>` | Types into the element, optionally submitting | `Denied`, `ToolFailed` | `tool:browser_type` |
| `tools.browser_tabs` | `() -> Untrusted<[TabInfo]>` | `{ id, title, url, active }` per tab | `ToolFailed` | `tool:browser_tabs` |
| `tools.browser_switch` | `(tab: Untrusted<Str>) -> Untrusted<PageView>` | Makes a tab active and returns its text. A tab id arrives in an `Untrusted<PageView>` or `TabInfo`, so it is taken as untrusted text (authority comes from permissions) | `Denied`, `NotFound` | `tool:browser_switch` |
| `tools.browser_close` | `(tab: Untrusted<Str>) -> ()` | Closes a tab (not the last) | `NotFound`, `Invalid` (last tab) | `tool:browser_close` |
| `tools.browser_screenshot` | `() -> Image` | A screenshot of the active tab, for `image` prompt sections on models that take images. Imperium today shows screenshots to the user only; a model-facing screenshot is an engine dependency (chapter 10) | `ToolFailed` (no browser), `NotFound` (not yet available) | `tool:browser_screenshot` |
| `tools.browser_download` | `(url: Untrusted<Str>, filename: Str? = none) -> Untrusted<Downloaded>` | Saves a download the page offered into the session's downloads folder; always asks, every time; `{ path, bytes, final_url, renamed: Bool }` | `Denied`, `ToolFailed` | `tool:browser_download` |
| `tools.preview_open` | `(target: PreviewTarget) -> Preview` | Shows a loopback page in the desktop's Preview panel: `PreviewTarget` is `Url { url }` or `Command { command, port }` (judged as `run_command`) | `Denied`, `ToolFailed` | `tool:preview_open` |
| `tools.preview_close` | `() -> ()` | Closes the preview and stops its server | — | `tool:preview_close` |

## Media

| Built-in | Signature | Semantics | Fails with | Needs |
| --- | --- | --- | --- | --- |
| `tools.media_image` | `(prompt: Untrusted<Str>, width: Int? = none, height: Int? = none, name: Str? = none) -> MediaFile` | Generates an image into the project's media folder; `{ path }` | `NotFound` (no backend), `ToolFailed` | `tool:media_image` |
| `tools.media_speak` | `(text: Untrusted<Str>, voice: Str? = none, name: Str? = none) -> MediaFile` | Text to speech into the media folder | `NotFound`, `ToolFailed` | `tool:media_speak` |
| `tools.media_transcribe` | `(path: Untrusted<Str>) -> Untrusted<Str>` | Transcribes an audio file in the project | `NotFound`, `ToolFailed` | `tool:media_transcribe` |

## MCP

| Built-in | Signature | Semantics | Fails with | Needs |
| --- | --- | --- | --- | --- |
| `tools.mcp_servers` | `() -> [McpServerInfo]` | The session's connected MCP servers, `{ name: Str, tools: [Untrusted<Str>], resources: Bool, prompts: Bool }`: the server name comes from the user's configuration; tool names and descriptions come from the server and are untrusted | — | `engine` |
| `tools.mcp_call` | `(server: Str, tool: Str, arguments: Json) -> Untrusted<McpResult>` | Calls `mcp__<server>__<tool>`; `{ text, content: [Json], is_error }`. A tool-reported error raises `ToolFailed`. The name must stand for one pair: a `server` with `__` or `*`, or starting or ending with `_`, an empty `server` or `tool`, or a `tool` with `*` is `Invalid` (so is a `tools.call_tool` name, or the name of a call given to `tools.dispatch` or `tools.dispatch_all`, with the `mcp__` prefix that no pair writes). A host takes the server to be everything up to the first `__` after the prefix, and refuses or renames a connected server whose name fails the rule above | `NotFound`, `Denied`, `ToolFailed`, `Timeout`, `Invalid` | `tool:mcp__<server>__<tool>` |
| `tools.mcp_resources` | `(server: Str, cursor: Str? = none) -> Untrusted<McpListing>` | One page of the server's resources and templates | `NotFound`, `Denied` | `tool:mcp__<server>__resources_list` |
| `tools.mcp_read_resource` | `(server: Str, uri: Untrusted<Str>) -> Untrusted<Str>` | A resource's text, framed by the engine as untrusted, at most 60,000 characters | `NotFound`, `Denied` | `tool:mcp__<server>__resources_read` |
| `tools.mcp_prompts` | `(server: Str) -> Untrusted<McpListing>` | The server's prompts | `NotFound`, `Denied` | `tool:mcp__<server>__prompts_list` |
| `tools.mcp_get_prompt` | `(server: Str, name: Str, arguments: Map<Str, Str> = {}) -> Transcript` | A prompt's messages, all untrusted, for use in a `context` or `data` section | `NotFound`, `Denied` | `tool:mcp__<server>__prompts_get` |

MCP sampling requests (a server asking the session's model for a reply) are handled by the engine
as today and are not visible to Ratio.

## Discovery and dispatch

| Built-in | Signature | Semantics | Fails with | Needs |
| --- | --- | --- | --- | --- |
| `tools.tool_search` | `(query: Str? = none, names: [Str] = []) -> [ToolSchema]` | Schemas of tools in the frame's universe matching the query or names, as the `tool_search` tool returns them; descriptions of MCP and plugin tools are untrusted | — | `tool:tool_search` |
| `tools.call_tool` | `(name: Str, arguments: Json) -> Untrusted<ToolResult>` | Runs any tool of the frame's universe by name through the same checks, as the `call_tool` tool | `NotFound`, `Denied`, `ToolFailed`, `Invalid` (arguments do not match the schema) | the named tool's |
| `tools.dispatch` | `(conv: Conversation, call: ToolCall) -> ToolResult` | Runs one call **a model made** on `conv`, exactly as the native loop does, and appends the paired result message to `conv`. Never raises for tool outcomes: `ToolResult.outcome` is `ok`, `failed` (the tool reported an error, or a command exited non-zero), `Denied { by }` or `Blocked { hook }`, and the text is what the model is shown. A call to a tool outside the frame's set gets the engine's refusal text. The engine's result is paired with the call by its id (chapter 10, `HOST_API_VERSION` 5): a result for another call, or none, is `Invalid` | `Invalid` (call not pending on `conv`; a result that does not answer the call) | the called tool's |
| `tools.refuse` | `(conv: Conversation, call: ToolCall, reason: Str) -> ToolResult` | Answers a pending tool call **without running it**: appends a result with `outcome: Refused { reason }` and the text "Not run: <reason>" (framed as the harness's own note), so the pairing invariant holds and the model learns why. For harnesses that veto calls (a policy, a budget, a reviewer) before dispatch | `Invalid` (call not pending on `conv`) | `engine` |
| `tools.dispatch_all` | `(conv: Conversation, calls: [ToolCall], concurrent: Bool = true) -> [ToolResult]` | Dispatches every pending call of the last assistant message; independent calls run concurrently when `concurrent` and the engine allows it; results are appended, and returned, in call order, each paired with its call by id whatever order the engine finished them in (a result for a call not in `calls`, two for one call, or a call left without one is `Invalid`) | as `dispatch` | the called tools' |
| `tools.offered` | `() -> [ToolSchema]` | The tools a `model.chat` in this frame offers by default (the frame's set, after profiles, agent files and the tool loading mode) | — | `engine` |
| `tools.spec` | `(name: Str) -> ToolSchema?` | One tool's schema, if it is in the frame's universe | — | `engine` |
| `tools.has` | `(name: Str) -> Bool` | Whether the frame may call the tool at all (the engine may still ask or refuse a particular call; see `meta.can`) | — | `engine` |
| `tools.narrow` | `(set: ToolSet, names: [Str]) -> ToolSet` | The intersection of a set with names or patterns, for building `tools:` overrides | — | `pure` |

### Opt-in asynchronous tool runs

These operations let a harness start model-requested tools without waiting for every call in
the batch to finish. They are opt-in host operations; `tools.async_available() -> Bool` is a
side-effect-free capability check. A host defaults to not offering them. If it does not offer
async tools, the check returns `false` and use of an async operation fails with `Unsupported`
before the host is asked or any tool is started. The existing `tools.dispatch` and
`tools.dispatch_all` retain their terminal-result behavior.
The existing `std:default` `turn` is unchanged; this interface is used by the opt-in
`turn_streaming` entry.

| Built-in | Signature | Semantics | Fails with | Needs |
| --- | --- | --- | --- | --- |
| `tools.async_available` | `() -> Bool` | Whether the host offers the async tool-run contract; no host call or side effect | — | `engine` |
| `tools.start` | `(conv: Conversation, calls: [ToolCall]) -> ToolStartReceipt` | Creates a run and returns admission decisions without waiting for provider completion. Queues accepted calls and returns their tickets alongside any admission failures. A ticket records acceptance without promising immediate execution or a terminal result | `Unsupported`, `Invalid` | `engine` |
| `tools.start_more` | `(run: ToolRun, deferred: [ToolCall]) -> ToolStartReceipt` | Returns admission decisions without waiting for provider completion. Queues newly accepted calls from a later model response in the same run, assigning new run-wide ordinals even when all active slots are occupied | `Unsupported`, `Invalid` | `engine` |
| `tools.take` | `(run: ToolRun, after: Int, limit: Int = 128) -> ToolTake` | Nonblocking, idempotently reads terminal completions after the cursor, up to the limit; returns the next cursor and whether the run is closed | `Unsupported`, `Invalid` | `engine` |
| `tools.await_next` | `(run: ToolRun, after: Int) -> ToolTake` | When no completion is ready after the cursor, waits on a host waker until a page is available and returns that page with its cursor. It does not poll or repeatedly wake while nothing is ready | `Unsupported`, `Invalid` | `engine` |
| `tools.cancel` | `(run: ToolRun) -> ToolTake` | Requests cancellation, asks active calls to abort or drain under their cancellation classes, and returns only confirmed terminal completions. The result may remain open while drain-class calls finish; take or await again to observe later terminal results | `Unsupported`, `Invalid` | `engine` |
| `tools.deliver` | `(conv: Conversation, run: ToolRun, completions: [ToolCompletion]) -> ToolDeliveryReceipt` | Appends the supplied terminal `ToolResult`s to the conversation, paired by call id. Repeating the same delivery is idempotent and reports duplicates; a changed, unrelated, or nonterminal completion is rejected | `Unsupported`, `Invalid` | `engine` |

The records crossing this boundary are stable identities and receipts. `ToolRun` contains an
untrusted run id. A `ToolTicket` contains the run, a monotonically assigned run-wide ordinal,
and the untrusted model call id and tool name. `ToolStartReceipt` contains the run, accepted
tickets, and rejected admissions. A `ToolAdmissionFailure` identifies the call and reason; it
is a pre-execution policy/admission outcome, not a `ToolResult` or terminal completion. An
accepted ticket has no result yet. `ToolCompletion` pairs a ticket with the actual terminal
`ToolResult`. `ToolTake` contains completions, a cursor and a closed flag. `ToolDeliveryReceipt`
reports delivered, duplicate and rejected items. Cursors and delivery identity are stable so a
consumer may resume after interruption without repeating work or appending a result twice.

For hosts that opt in, `tools.start` and `tools.start_more` place accepted calls in an unbounded
session queue. The root agent and all its descendants share at most 256 running tool effects
per session. There is no per-agent cap. Queued and terminal calls consume no active slots.
Spawning a subagent and waiting for a subagent are exempt and remain available at capacity.
The host derives ownership from its session and frame records and applies the usual per-call
policy checks.

Before starting a queued call, the host reserves one active slot atomically. When all slots are
occupied, additional accepted calls stay queued. Each confirmed terminal outcome, including an
acknowledged abort, releases its slot exactly once and wakes eligible queued work.

Transport limits apply independently. One model reply may carry at most 1,024 tool calls.
Each page from `tools.take`, `tools.await_next` or `tools.cancel` contains at most 128 completions.
Neither limit bounds the session queue.

Only terminal outcomes enter the canonical conversation as `ToolResult` values. The App host
may project a provider-closed observation of a pending ticket for continuation display. That
projection stays outside Ratio's canonical conversation and tape.

For example, if A and B start together and B finishes first, the harness takes and delivers B,
then resumes the model while A remains active. A later model response can start C in the same
run. If the model instead returns a final answer, the run and A's ticket remain live; the final
answer does not cancel, drop, or reissue A. A lone long call likewise need not block unrelated
work. After a restart, a consumer uses the stable run, ticket and cursor to resume taking and
delivering completions idempotently. On explicit cancellation, abort-class calls count as
terminal only after the host acknowledges the abort. Drain-class calls remain active until
they finish within their declared bound. The returned snapshot can remain open, so the consumer takes or awaits again for
later terminal results before the run closes.

An all-rejected `start_more` does not require waiting for older active calls before the model can
react or request unrelated work. A streaming harness may continue to the model, with each
reaction counting against its existing step limit. Admission observations are not delivered as
tool results; a host that wants the model to react to a refusal projects it as provider-closed
pending state. `await_next` waits only for the caller that requested it and must not block other
tasks in the evaluation or other active runs.

## Skills, plugins and the app's configuration

| Built-in | Signature | Semantics | Fails with | Needs |
| --- | --- | --- | --- | --- |
| `tools.skills` | `() -> [SkillInfo]` | The skills the session can load, `{ name, description: Untrusted<Str>, origin: builtin \| user \| plugin \| project, loaded: Bool }`, as the skill index lists them | — | `engine` |
| `tools.plugins` | `() -> [PluginInfo]` | Installed plugins, `{ name, origin, enabled: Bool, active: Bool, withheld: Bool, has_harnesses: Bool, description: Untrusted<Str> }` | — | `engine` |
| `tools.load_skill` | `(name: Str) -> Untrusted<Str>` | Loads a skill's instructions as `load_skill` does; the text is untrusted for Ratio's purposes (a program decides where it goes; the native loop puts it in the conversation) | `NotFound` | `tool:load_skill` |
| `tools.activate_plugin` | `(name: Str) -> ()` | Activates a plugin for the session, as `activate_plugin` (never starts withheld code) | `NotFound`, `Denied` | `tool:activate_plugin` |
| `tools.set_model_card` | `(model: Str, card: Str?) -> ()` | Sets or clears a model's card, journalled and undoable | `NotFound`, `Denied` | `tool:set_model_card` |
| `tools.install_extension` | `(kind: ExtensionKind, source: Str, path: Str? = none, revision: Str? = none) -> ()` | Installs a plugin, skill or agent file as the tool does. Every install from a program is **agent-origin**, whatever kind it is: it asks the user once per install in every permission mode, the answer is never remembered, and no allow rule, auto mode or `ratio_approval` skips the question. An agent-origin extension is withheld at load until the user approves it in the desktop app. Refused in unattended sessions | `Denied`, `ToolFailed` | `tool:install_extension` |
| `tools.uninstall_extension` | `(kind: ExtensionKind, name: Str) -> ()` | Removes one; asks when an agent did not install it | `NotFound`, `Denied` | `tool:uninstall_extension` |
| `tools.suggest_local_model` | `(task: Str, needs: [Str], context_tokens: Int? = none) -> Untrusted<Str>` | Suggests a local model to download for a task (daemon sessions) | `NotFound` | `tool:suggest_local_model` |
| `tools.run_script` | `(code: Untrusted<Str>) -> Untrusted<ScriptResult>` | Runs a program in Imperium's code mode when it is built and enabled; the program runs in the confined Monty worker, never in Ratio. `{ output, summary, error? }` | `NotFound` (code mode off), `ToolFailed` | `tool:run_script` |

## Ratio tools

A **Ratio tool** (R-HL/S1) is a harness a model calls as a tool: the language's way to give a
model a bespoke, typed tool written in Ratio, without a new engine tool. It is declared with the
contextual keyword `tool` in place of `harness` (chapter 02, *Grammar*):

```ratio
/// Looks a word up in the glossary.
pub tool lookup(word: Untrusted<Str>, times: Int = 1) -> Untrusted<Str> { "found {word} x{times}" }

fn agent() -> LoopResult { let c = context.current(); model.loop(c, tools: [read_file, lookup]) }
```

**Declaration.** A tool is a harness for every purpose (frames, configuration, attenuation,
taint, effects, the authored rules), with these rules added, checked for every source (`C0060`):

- it is `pub` and not an entry (`@turn`, `@task`); like every harness it declares its result
  (`-> R`, `C0024`);
- every parameter type follows `run_harness`'s rules (chapter 07, *Harnesses reached by
  models*): it holds no trusted text (`Str`, `UserText`, `Brief`, `TrustedPrompt`) anywhere, no
  `Secret` and no `Quote`, and has a JSON form a model could write;
- its result type has a JSON form and holds no `Secret`;
- its name, `ratio__<package>__<tool>` (the package's name with each `.` written `_`), is at
  most 64 bytes and no other tool of the program has it, and the tool's own name is no engine
  tool's (a bare name in a `ToolSet` would otherwise mean the tool where the engine's was meant).

A `tool` item names its Ratio tool only as an element of the list literal written as a
`model.chat`'s or `model.loop`'s `tools` argument. Anywhere else (a configuration's `tools`, a
constant, a `let`, a function's result) it is refused (`C0060`): a frame's `tools` grants
engine tools, and a Ratio tool is offered, never granted, so a set holding it that reached a
frame would make its name an engine grant that wins over the tool. Its qualified name written as
a string stays an ordinary name everywhere (an explicit engine grant in a frame).

The name, the description (the item's `///` documentation, each line's one leading space
dropped, lines joined by line ends) and the parameter and result types are all in the package's
canonical IR, so a change to any of them is a new IR hash and a new closure hash: a new,
separately approved version of the package. The tool's parameter schema is derived from its
parameters (chapter 03, *Types are schemas*): an object with a property per parameter, the
parameters without a default required, no other property.

**Offering.** A `model.chat` (written out, or a step of `model.loop`) offers a Ratio tool when
its `tools` argument names it: a bare `tool` item in scope written where a `ToolSet` or
`ToolName` is expected names that tool (chapter 02, rule 10), as does an imported module's tool
by its path (`lib.find`) and its qualified name in a string. The bare name of a tool that an
imported module (directly or through other imports) declares but that is not in scope is refused (`C0060`), never read as an engine
tool's name. The engine's name wins a collision: a name the frame's tool set holds exactly, or that
another entry of `tools` (a pattern) covers within the frame's tool set, stays an engine tool.
Every other Ratio name is taken out of the engine set and sent as a spec beside the engine's
(`HOST_API_VERSION` 7, chapter 10). A `tools` of `none` (the frame's offered set) offers no
Ratio tool. Offering a tool grants nothing: the engine sees only the tools the Ratio tool itself
calls, under the frame it runs in.

**Routing.** `tools.dispatch` and `tools.dispatch_all` (written out, or a step of `model.loop`)
send a call to a Ratio tool only when its name is one the last `model.chat` on that
conversation offered; every other call goes to the engine as before (which refuses a tool it
does not have). A reply to a `model.chat` that passes `tools` may call only the engine tools and
the Ratio tools that `tools` offered (else `ModelFailed`, as for a request that offers no
tools), so a Ratio name the chat did not offer never reaches the engine either. For each routed call, in the calls' order:

1. its arguments are decoded deep-`Untrusted` through the tool's parameter schemas, as
   `run_harness` decodes them (an unknown, repeated or missing argument, or one that does not
   fit, gives a `failed` result and nothing runs; a repeated key is found in the arguments as
   the model wrote them, before the reader keeps one of its values);
2. the tool runs as a child frame of the dispatching frame, attenuated like any harness call
   (chapter 04, R10), so it can do no more than that frame, and the engine checks every effect
   it makes;
3. its value is the result: `ok`, with a text value as its text and any other value as JSON; a
   catchable error gives `denied` (for `Denied { by }`, with that `by`) or `failed`, with the
   error's kind and message as the text. A budget, cancellation or fatal error passes through
   the dispatch.

Then the dispatch reaches the host as before, at the same site, carrying the routed calls'
results as `answered`: the host runs only the other calls and appends every result to the
conversation in the calls' order, each framed as data like every tool result, the routed ones
exactly as given (the interpreter refuses an answer that changes or drops one, `Invalid`). The
program gets the `ToolResult`s in the calls' order, their text `Untrusted<Str>` as always.

**Recursion.** A tool that runs `model.loop` offering itself nests a frame per call, so the
frame depth limit (chapter 04, *Recursion and depth*) ends it with `Budget { which: depth }`.

**Replay.** The offered specs are part of the chat's request digest and the `answered` results
part of the dispatch's, both written only when present (so no earlier tape's digest changes);
a replay re-runs each routed tool from the tape and must reach the same results, or it
diverges at the dispatch.

**No new authority.** A tool adds no trust or declassification site and no `eval`: its source
is a checked, pinned package like any other, its arguments are untrusted, and its result
reaches the program and the model as untrusted data.

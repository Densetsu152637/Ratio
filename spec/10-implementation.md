# 10 Implementation plan

## Decision R15: a language repository, and Imperium as a host

Ratio is built as a language in its own repository (`Densetsu152637/Ratio`), with its own
Cargo workspace, toolchain, CI and releases. Imperium does not contain the interpreter; it
depends on the released `ratio` library and implements the `Host` trait against its engine, as
any other host could. This is the user's decision: Ratio is a language with its own build chain,
and Imperium uses the engine it provides to run harnesses.

**Crates** (in `crates/` of this repository):

| Crate (package) | Library | Contents |
| --- | --- | --- |
| `ratio-lang` | `ratio` | The public facade: everything a host uses, re-exported from the crates below. The only crate Imperium depends on |
| `ratio-syntax` | `ratio_syntax` | The token reader (stage 1) and, from stage 2, the parser, AST and canonical printer |
| `ratio-names` | `ratio_names` | Modules and names (stage 3): sources, imports, source-qualified names and the registry trait |
| `ratio-check` | `ratio_check` | The type checker with schemas and taint (stages 4 and 5) |
| `ratio-ir` | `ratio_ir` | The Core IR (stage 6): lowering, site ids, the canonical form and the IR hash |
| `ratio-eval` | `ratio_eval` | The core interpreter and built-ins, frames, the host boundary, the scheduler and the tape |
| `ratio-lint` | `ratio_lint` | The lint rules behind `ratio lint` (stage L) |
| `ratio-cli` | (binary `ratio`) | The `ratio` command |

The built-in packages' sources (`std:default`, `std:consul_escalation` and the rest) live in
`std/` at the root of this repository, one folder per package, and the facade embeds them in the
library at build time, so a host gets exactly the `std` of the release it depends on. Each package folder
holds its entry `main.ratio` and any other `.ratio` files it imports by path; the entry's `meta`
has `name: "std:<folder name>"`, a `version` (`MAJOR.MINOR.PATCH`) and a `description`; `ratio
check --std std/<name>` checks a folder as that package. The layout is in `std/README.md`.

The facade's package is `ratio-lang` because a bare `ratio` may be taken on crates.io; its library
is `ratio`, so code reads `ratio::lex`, `ratio::Host`. The crates depend on no Imperium crate
(not even `imperium-protocol`): tool schemas reach a program at run time through its frame
(`FrameCtx`), and the prompt framing rules of chapter 05 are implemented here and checked against
the engine's by shared test vectors (below).

Dependency direction, across the two repositories:

```text
  Ratio repository                         │  Imperium repository
                                           │
 ratio-syntax ◀── … ◀── ratio-lang ◀───────┼── imperium-engine ◀── imperium-core ◀── imperium-cli
                        (facade: Host,     │   (RatioHost,          (registry, pinning,  (flags,
                         check, run, tape) │    harness switch)      BudgetGate,          commands)
                                           │                         protocol)
```

This keeps the language testable without a daemon (a scripted host implements the trait), keeps
the engine the only place that holds authority, versions the language with its specification,
and lets the engine change without touching the language.

Rejected: a crate inside the Imperium workspace (the plan of earlier drafts, `imperium-ratio`,
where stage 1 first landed as Imperium pull request 314). The specification and its
implementation would live in different repositories and need a pinned revision to stay in step,
and the language could not be built, tested or released without the whole agent. Rejected:
putting the interpreter inside `imperium-engine` (untestable without the agent). Rejected: a
separate process (chapter 01).

### The `Host` trait

The host's methods take `&self`, or `self: Arc<Self>` for the asynchronous ones: concurrent
branches hold the host at once and their effects run concurrently (two critics' model calls
really overlap). Implementations use interior mutability (per-conversation locks, atomic
ledgers, a lock-free event channel), and the order of effects on one conversation is serialised
by that conversation's lock, not by the trait. The asynchronous methods return a `HostFuture`, a
boxed `Send + 'static` future: the trait is object-safe (a host is held as `Arc<dyn Host>`), the
future borrows nothing (the interpreter keeps many in flight; a host may spawn them on its
runtime), and the library needs no async runtime and no `async_trait`.

`HOST_API_VERSION` 15 adds opt-in asynchronous tool runs with session-wide active-effect
capacity. `Host::offers_async_tools()` defaults
to `false`; a supporting host implements the typed `start_tools`, `start_more_tools`,
`take_tools`, `await_tools_next`, `cancel_tools` and `deliver_tools` methods used by
`tools.start`, `tools.start_more`, `tools.take`, `tools.await_next`, `tools.cancel` and
`tools.deliver`. These methods carry the frame and effect context and return typed host futures.
`tools.async_available()` is a side-effect-free preflight. On an unsupported
host it returns `false`, and the async operations fail with `Unsupported` before any tool effect.
`tools.dispatch` and `tools.dispatch_all` keep their existing behavior.

A run assigns each accepted call a stable `ToolTicket` with a run-wide ordinal and the model's
call id and tool name. Admission receipts distinguish accepted tickets from rejected admissions;
a rejection is a per-call admission failure, not a terminal `ToolResult`, while acceptance never
fabricates a pending `ToolResult`. A completion carries the ticket and the actual terminal
`ToolResult`. The host accepts calls into an unbounded session queue. Only running tool effects
consume the shared session capacity of 256 across the parent agent and every child agent; there
is no per-agent cap. The host derives and binds session and agent ownership from its own records
for start, wait, cancellation and delivery; run ids and caller arguments do not choose owners.
Queued and terminal calls do not consume
active slots. On a confirmed terminal state, including an acknowledged abort, the host refunds
the slot exactly once and wakes eligible queued work. Agent creation and wait operations remain
serviceable while all slots are occupied. `start_more` adds fresh calls from a later model
response to the same run and ordinal sequence without checking active capacity at queue admission.

`take` is cursor-based and idempotent. `await_next` is waker-driven and waits for an available
page instead of polling. Delivery pairs actual terminal results with conversation calls;
repeating an identical delivery is acknowledged as a duplicate, while a mismatched or changed
delivery is rejected. Cancellation requests abort for abort-class calls and drain for
drain-class calls. Abort calls count as terminal only after host acknowledgement; drain calls
remain outstanding until they finish within their bound. The `ToolTake` returned by cancellation
may have `closed: false`; the caller takes or awaits again for later terminal completions. These
identities and cursors let a resumed consumer continue without repeating a tool effect or
appending a result twice. `TapeHost` records these operations through the existing `Operation`/
`Value` entries. Replay uses the recorded operations and outcomes and does not call the live host
methods or launch live tools. No tape event or schema fields are added, so `TAPE_VERSION` remains
10.

The intended continuation is observable in the B-before-A case: start A and B, take and deliver
B when it finishes first, then let the model continue while A remains active. A later response
may start C on that run. A final model response leaves A's ticket pending and retained; it neither
cancels nor reissues it. A single long-running call must not prevent independent work. These
requirements apply while the session has 256 active effects, after restart, and during explicit
cancellation. A page returned by `take`, `await_next` or `cancel` is capped at 128 completions;
that page size does not limit queued work, sessions, agents or active effects.
The App-owned provider-closed continuation projection may observe pending host tickets for
display, but it never adds a provisional `ToolResult` to Ratio's canonical conversation or tape.

```rust
pub type HostFuture<T> = Pin<Box<dyn Future<Output = T> + Send + 'static>>;

pub trait Host: Send + Sync + 'static {
    // Models
    fn generate(self: Arc<Self>, frame: FrameCtx, cx: EffectCtx, req: ModelRequest) -> HostFuture<Result<ModelResponse, HostError>>;
    fn embed(self: Arc<Self>, frame: FrameCtx, cx: EffectCtx, texts: Vec<Labelled<String>>, model: Option<ModelRef>) -> HostFuture<Result<Vec<Vec<f32>>, HostError>>;
    fn count_tokens(self: Arc<Self>, frame: FrameCtx, cx: Option<EffectCtx>, model: ModelRef, what: Countable) -> HostFuture<Result<TokenCount, HostError>>;
    fn resolve_model(&self, frame: &FrameCtx, model: &ModelRef) -> Result<ModelCard, HostError>;
    // Tools: every call carries the frame's scope and the arguments' secrecy flag;
    // the engine enforces both before its own checks
    fn call_tool(self: Arc<Self>, frame: FrameCtx, cx: EffectCtx, call: ToolInvocation) -> HostFuture<Result<ToolOutcome, HostError>>;
    fn tool_class(&self, frame: &FrameCtx, tool: &str) -> ToolClass;
    fn is_secret_path(&self, frame: &FrameCtx, path: &str) -> bool;
    fn source_labels(&self, frame: &FrameCtx, builtin: &str, args: &[(Arc<str>, Value)]) -> Labels;
    // Conversations (engine-owned, append-only, any number per agent)
    fn conversation(&self, frame: &FrameCtx, which: ConvSelector) -> Result<ConvId, HostError>;
    fn conversation_digest(&self, frame: &FrameCtx, conv: ConvId) -> Result<Digest, HostError>;
    fn conversation_labels(&self, frame: &FrameCtx, conv: ConvId) -> Result<Labels, HostError>;
    fn chat(self: Arc<Self>, frame: FrameCtx, cx: EffectCtx, conv: ConvId, req: ChatRequest) -> HostFuture<Result<ModelResponse, HostError>>;
    // Frames
    fn open_frame(&self, parent: &FrameCtx, child: &FrameCtx) -> Result<(), HostError>;
    fn close_frame(&self, frame: &FrameCtx, outcome: FrameOutcome);
    // The engine: agents, memory, session, context, eval, time (typed by their stages)
    fn operate(self: Arc<Self>, frame: FrameCtx, cx: EffectCtx, op: Operation) -> HostFuture<Result<Value, HostError>>;
    fn approve(self: Arc<Self>, frame: FrameCtx, cx: EffectCtx, req: ApprovalRequest) -> HostFuture<Result<bool, HostError>>;
    // Recorded, authority-free
    fn now(&self) -> Instant;
    fn seed(&self) -> [u8; 32];
    fn timer(&self, at: Instant) -> HostFuture<()>;
    fn emit(&self, frame: &FrameCtx, event: RatioEvent) -> Result<(), HostError>;
}
```

Every value crossing the trait carries its secrecy labels (`Value`s their own; text is
`Labelled<T>`). They are checked against the sinks of chapter 03 twice, once on each side of the
boundary: in Ratio by a guard the interpreter wraps around every host and calls every host
method through (no host can opt out of it), and in Imperium by the engine's dispatch, from the
per-call secrecy flag. The guard's rules fail closed: they are read from the checker's table of
built-ins, a tool or operation is a sink unless the table marks it as keeping its arguments on
the machine, and a built-in without a rule reaches no host. The labelled parts of an approval's
text and of a question the user is asked reach the host as `[secret: <label source>]`.
`session.ask`, `declassify` and the other built-ins the user answers are never answered from a
tape (chapter 01).

`FrameCtx` carries the frame path (the key by which a host finds its own record of the frame),
its parent's path, its kind and harness name, the attenuated scope (tools, permission mode,
extra rules, paths, location, budgets, `sees`, depth, width, attended), the ledger handle and the
settings, and its **origin**, filled by Ratio from the IR and consistent with its kind: a harness
entry (its package, that package's IR hash and its key), a `with` block at a site (its package's
IR hash and node), or a harness (the same identity as an entry). A host verifies every kind
against its own knowledge: it accepts a harness frame only of a harness it loaded, a block only
at a `with` site it loaded (so a harness call passed off as a block fails whatever node it
claims), and an entry's frame only for the entry it started itself, once, at its session's
path, without ever replacing or closing its own record of the session. It also keeps one live frame per path (the entry the host started, on its session's record, excepted), and a child's path is its parent's followed by exactly one element: any branch elements (`c<site>#<occurrence>.b<index>`), then `<harness>@s<site>#<occurrence>` naming the frame's harness, a block's site being its origin's. Every frame kind is thus verified against what was loaded and started. A
documented residual, in the scope of stage 24's review: which open frame an effect belongs to is
still Ratio's word, because the host finds a call's scope by its frame's path; a Ratio bug there
could give a call the scope of another open frame, never one wider than a frame the host opened
and checked. The ledger handle and the settings carry no authority (the host keeps its budgets
and applies its policy itself). The
evaluation and every host future may be polled from an executor other than the host's own, so
a host on an async runtime spawns its own work and returns a `Send` future. The tape is a wrapper (`TapeHost`) that records or
replays every input-bearing call by effect key and numbers the turn's scheduling events
(chapter 01); because keys depend on frame paths, frames are built before the tape (stage order
below).

**Effects, cancellation and deadlines.** `EffectCtx` carries the effect's key, a cancellation
token and its **deadline** (chapter 03: the earliest enclosing `with timeout` deadline and the end
of the frame's `wall` budget). A host bounds every call by the deadline. `tool_class` returns a
tool's `ToolClass`: its cancellation class (`abort` or `drain`, chapter 06, `tools`) and, for a
`drain`-class tool, its declared maximum running time, at most 3600 s. When the token fires, the
host ends the call by its class and reports how it ended: `aborted` (acknowledged), `abandoned`
(an `abort` call that had reached a remote server), `drained` (it ran to the end; its result is
discarded) or `withdrawn` (it was still waiting for an approval or a hook, and never ran); the
interpreter records each outcome on the turn sequence. Withdrawal is atomic with the user's
answer. These are **host-contract requirements**: every `drain`-class call must finish within its
bound once started, or the drain fence of chapter 03 could wait without end. The interpreter
does not rely on them alone: it fails a `drain` call at its declared bound itself (an outstanding
one then releases the fence, recorded `failed`), and lets the scope of a cancelled `abort` call
the host has not acknowledged within `ABORT_GRACE` (30 s) return (recorded `unacknowledged`,
charged all its reservation held); each of these bounds is the earlier of the host's `timer` and
the interpreter's own clock. `count_tokens` counts a `Countable` (text, or a request rendered
by the interpreter) for a given model, asynchronously (an exact tokenizer may be), and answers a
`TokenCount { tokens, method: Exact | Calibrated | Estimated }`; equal input and model give an
equal count. It has two callers, told apart by its effect context: **admission** counts a model
call's input with `cx: None` (the count is the call's, has no effect of its own and is never
recorded; a failure is the model call's error), and the count and the `ModelCard` from
`resolve_model` (its maximum output, window, prices and decoding capabilities) are the inputs of
admission by reservation (chapter 04), recorded with each admission, so a replay takes the
recorded count and never asks again (a count without an effect context reaching the tape in
replay is a `Replay` divergence); **a program's count** (`model.count_tokens`) passes
`Some(cx)` with its own effect key, is an input-bearing effect, and is taped as a `count` entry
(the request digest covers the model and what is counted) that a replay answers after checking
the digest. **A host never sends labelled input off the machine to count it** (to a remote
tokenizer or a provider's counting endpoint), whatever carries it: a labelled `Countable`, or a
labelled conversation counted through `operate` (`model.count_tokens` of a conversation,
`context.tokens`); it counts it locally, with method `Calibrated` or `Estimated`. The guard
refuses every count of a secret for a hosted model, admission's included (an embedding's texts
are counted before the embedding is checked), and `model.count_tokens` of a labelled
conversation for a hosted model, as it would a model call of it (`Denied { by: secrecy }`), so a
count carries a secret no further than a model call could; a conversation count whose `x` is not
a conversation id is `Invalid`. **The guard decides on the identity the host uses.** A model
request's labels include those of the frame settings the host builds it from (`model`,
`effort`, `thinking`, `sampling`, `system`, `system_append`), and a labelled request reaches a
model only when the selector the host reads (`opts.model`, else the frame's `model`) names
exactly the request's model and its card is `local`: a selector the guard cannot bind to one
model (`ModelRef.session`, `inherit`, `Routed`) counts as hosted. A chat's `conv` option, when
given, must name the conversation the call carries (`Invalid` otherwise). A host keeps its counts
deterministic per text and model (a contract test: equal input, equal count), since
`model.fit` (chapter 05, *Fitting a prompt*) decides from them, one `count` entry per unit, and
replay checks the decision it recomputes against the tape's `fit` event. `conversation_digest` returns the head of a conversation's chained
digest (chapter 01). Stage 11a ships `HOST_API_VERSION` 1, validated by the `RatioHost` spike;
the operations still carried by `operate` are typed by the stages that implement them, each a
version bump. Stage 11b ships `HOST_API_VERSION` 2: the trait gains `wall_clock` (returning a
`WallClock`: UTC microseconds and the local zone's offset, with a default that reads the system
clock in UTC), and what an evaluation gives its host gains `Suspend::Control` (requests the
scheduler answers, opaque to hosts), `Finished::notices` and the session store
(`SessionStore`, given to each turn with `Evaluation::with_store`; the host must take its journal
after every turn). It also ships `TAPE_VERSION` 2 (chapter 01, "Tape storage"). `rate_limit` and
`trace.span` are still carried by `operate` in 11b. Stage 12 ships `HOST_API_VERSION` 3:
`ModelRequest` carries the rendered prompt (`rendered`, with each part's trust and labels) in
place of `prompt`, and gains `schema`, `attempt`, `temperature`, `logprobs` and `raw`;
`ModelResponse` gains `tokens` (`TokenLogprob`s) and `finish` (`Finish`: `Done`, `MaxTokens`,
`Cancelled`); `Countable::Prompt` becomes `Countable::Rendered`; the trait gains `stream`
(returning a `ModelStream` of `StreamItem`s: `Delta`, `End(StreamEnd { usage, finish })` or
`Failed(error, usage?)`, with a default that answers through `generate` in one delta); and
`FrameCtx` gains `main_system: Option<MainSystem>` (`Replace` from `system`, `Append` from
`system_append`), an entry's `context: main` system prompt, and `Settings` gains
`system_append`. It also ships
`TAPE_VERSION` 3 and `IR_VERSION` 2 (below). Slice D ships `HOST_API_VERSION` 4, every change in one bump: `Card` gains `structured` (`Structured`: `None`,
`JsonSchema`, `Grammar`; what the backend can enforce of a schema, filled by the host per
endpoint kind and model) and `logprobs`; `ModelRequest` gains `require_schema`
(`GenOpts.decoding: constrained`: the host enforces the schema or fails before sending with
`Unsupported`, nothing spent; never set without a schema; `prompted` is `schema: None`);
`ModelResponse` gains `constrained` (`Option<Mechanism>`: `Native` or `Grammar`, the mechanism
that enforced the schema; a claim for a request without a schema is refused); `count_tokens`
becomes typed (above); and every prompt crosses the trait rendered (below): `ChatRequest` gains
`instructions` (`model.chat_as`'s, a `Rendered`), `schema`, `require_schema` and `attempt`, and
`Operation` gains `rendered` (its prompt-valued arguments, by name). The host contract suite
checks that a `require_schema` request on a card that enforces no schema is refused before it is
sent, that a reply to a request without a schema claims no mechanism, and that counts are
deterministic. `HOST_API_VERSION` 12 adds the loop watch of `model.generate_watched` (chapter 05, *The loop watch*): a host feeds a watched request's reasoning deltas to `LoopDetector` in memory, acts on `ModelRequest::loop_watch` (`force_answer` or stop, with the seed offset and temperature delta of a resample) and reports `ModelResponse::loop_signal`; `Card::reasoning_stream` says whether its backend can. The reasoning text does not cross the boundary, and a recorded reply holds `loop: { n, repeats }` only when the signal was found. R-HL/S7 ships `HOST_API_VERSION` 11, an entry's section policy (chapter 04): the interpreter adds the argument `policy` to `context.append_turn` and `context.append_task` (`{ sections: [Str], memories: Int?, commitments: [Str] }`, the section names in order, the cap and the derived keys), only for a host that answers `Host::offers_context_policy`; any other is refused with `Unsupported` before it is asked, so a policy is never silently ignored. `ratio::context_policy` reads the argument and holds the reference assembler, which refuses to assemble a message without a manifest. The policy is in the request's digest; an append without one is unchanged and `TAPE_VERSION` stays 10. `HOST_API_VERSION` 10 counts a compactor's model calls against the run's budget: `EffectCtx` gains `compactor` (a `CompactorMeter`), where a host records the usage of each model call its compactor makes while it answers a call, for `context.compact`, `context.safe_point` or implicitly before a model call, before the call's future resolves, whether or not the call then succeeds. The completion charges them with the call: their calls, tokens and cost are added to the call's own, except for `context.compact`, whose own charge of one model call is a floor (the larger of each amount counts). `context.safe_point` is admitted for one model call, like `context.compact`, so it is refused when the frame has none left; one that does not compact is charged nothing. Admission reserves only the one call, so what a compactor reports can take a ledger past its cap, and the next admission is then refused. A stream's meter is not read. The recorded completion holds the charged amounts, so replay needs no report, and a tape recorded before version 10, with no admission for a safe point, replays without one. R-HL/S9 ships `HOST_API_VERSION` 9: private refinement begins and commits go only through default-deny `Host::operate_refinement`, never generic `operate`; default-deny read-only `refinement_snapshot` and `verify_refinement_commit` hooks verify receipts against host-owned turn identity, frame, exact effect and operation. A supporting host revalidates exact read and write targets and atomically journals the CAS result with that turn and effect before success. `TAPE_VERSION` stays 10. R-HL/S8 ships `HOST_API_VERSION` 8, the `commitments` operations (chapter 06, `commitments`): `OpFamily::Commitments`, and `Scope` gains `commitments` (a `CommitmentCaps` of read and write `KeySet`s) which `check_within` checks (reads as `sees`, writes as the dimension `commitments`). Each request carries what the interpreter derived: `key` (`propose`), `derived_keys` (`read`; `none` is every key the frame sees), `writable` (`cas`, `supersede`; `none` is every key), the enum names `kind_name` and `status_name` as text, and a write's `taint` (`untrusted`). The host's store is append-only with one owner per decision key and compare and set on the key's epoch, takes the author from its own record of the frame, and answers entries as records of text (`ratio_eval::commitments::store` is the reference); the interpreter builds the program's `Commitment`s, dropping entries outside the frame's read keys. No earlier request changes; `TAPE_VERSION` stays 10. R-HL/S1 ships `HOST_API_VERSION` 7, Ratio tools (chapter 06, `tools`, *Ratio tools*): `ChatRequest` gains `ratio_tools` (`Vec<RatioTool>`, each `{ name, description, parameters }`, the parameters a JSON Schema text), the specs a host sends beside the engine's tool specs (never a name in `ChatRequest::tools`); the trait gains `offers_ratio_tools` (default `false`), and `evaluate_with` refuses a program that declares a tool on a host that does not offer them (`StartError::RatioTools`), before anything runs; and a `tools.dispatch` or `tools.dispatch_all` whose calls include routed ones carries the argument `answered` (a typed tool answer, `ToolInvocation::answered`), whose calls the host does not run: it appends each given result for its call and answers with it unchanged among the others' (the interpreter refuses a changed or missing one, `Invalid`). The chat's request digest gains `~ratio_tools` and the dispatch's `answered`, each only when present, so every earlier tape replays; `TAPE_VERSION` stays 10. R-TC ships `HOST_API_VERSION` 6, the hard thinking cap: `ModelRequest` and `ChatRequest` gain `thinking_cap` (`Option<u64>`, the resolved `thinking.budget_tokens`) and `Card` gains `thinking_cap` (whether the backend can enforce one; a host that cannot is warned about once per site). R-HOST5 ships `HOST_API_VERSION` 5, a model's tool calls: `ModelResponse` gains
`tool_calls` (`Vec<ToolCall>`, each `{ id, name, arguments }` with the arguments as the JSON text
the model wrote, a `Labelled<String>`, in the model's order) and `Finish` gains `ToolCalls`;
`ChatRequest` gains `tools` (`Option<ToolSet>`: a `model.chat`'s `tools` argument met with the
frame's tool set, `None` when it passes none and the host offers the frame's offered set, the
empty set for `model.chat_as`; the host sends the specs of the tools the set allows, never one
outside the frame's scope); and a host answers `tools.dispatch` and `tools.dispatch_all` with
`ToolOutcome::result` and `ToolOutcome::results`, and `tools.refuse` with
`ToolResult::into_value`, each `ToolResult` carrying `call_id`, `name`, a `CallOutcome` (`Ok`,
`Failed`, `Denied { by }`, `Blocked { hook }`, `Refused { reason }`) and its text with its labels
(`ToolInvocation::tool_calls` and `tool_calls_in` read the calls a request carries). The
interpreter pairs results with calls by id and gives the program its `ToolResult` records in
the calls' order: a result whose id no call has, two results for one call, and a call left
without one, are refused (`Invalid`). A reply's calls must have non-empty, distinct ids, JSON
arguments and number at most 1,024 (`MAX_TOOL_CALLS`), else the call fails (`ModelFailed`); the
guard refuses (`ModelFailed`) a reply with tool calls to a request that offers no tools (every
`ModelRequest`, and a `ChatRequest` whose `tools` is the empty set), and a reply to a
`ChatRequest` that names its `tools` when a call names a tool neither that set nor its
`ratio_tools` offers: only a request with no `tools` offers the frame's whole scope. The calls' ids, names and
arguments carry the reply's labels and the arguments' own. A host's own value for those
built-ins (not a typed answer) is passed on as before.

**No host renders a `Prompt`.** This is binding on every host: the interpreter renders every
`Prompt` value by chapter 05's rules, framing rule 6 included, before it crosses the `Host` trait,
and a host sends, counts and appends only what it is given rendered (a `Rendered`, each part with
its trust and labels). A host never reads a `Prompt` value's sections or renders one with its own
code, since it could not apply rules the interpreter keeps on the value (which sections an
`include` brought, for one). Since `HOST_API_VERSION` 4 no `Prompt` value crosses the trait:
`model.chat_as`'s `instructions` reach the host as `ChatRequest::instructions` (with the
`format` part), `model.count_tokens`'s prompt as `Countable::Rendered`, and the `Prompt`
arguments of engine built-ins (`context.new`'s `system`, `context.append_user`'s `content`,
`context.fits`'s `extra`) as `Operation::rendered`, by parameter name, never among the
arguments. The guard refuses (`Invalid`) any request that would still hand a host a `Prompt`
value, in an argument or anywhere in the data of one. A request digest covers a rendered prompt
by its canonical text, including ordered image metadata when present.

Host API version 9 adds ordered image attachments and opt-in typed agent reports. The tape
format stays at version 10.

### Scopes, culling and screenshot answers (host API version 13)

A host that keeps task scopes answers `offers_scoped_context` with `true` and is then asked for
`context.scope_open`, `scope_close`, `recall`, `cull_candidates` and `cull` through `operate`.
The default is `false`, and each of those built-ins is then `Unsupported` before the host is asked,
so a host of an earlier version refuses them. `Value::host_image` builds the image a host answers
`tools.browser_screenshot` with; a tape stores that answer (chapter 05, "On the tape").

A host also answers `meta.harness` through `operate` with a record `{ package, harness }`: a package
it declared when it prepared the turn and one of its public harnesses, without labels (chapter 06,
`meta`, *Declared packages*).

### Image model operations (host API version 9)

An image-capable host opts in for a resolved model through `supports_images(frame, model)`.
The rendered user message includes typed image attachments in `Part.image`, in order among
its text parts. The interpreter uses `generate_images`, `stream_images`, `chat_images`
and `count_image_tokens` for image requests. Hosts default to `Unsupported`. They count
all text and image input exactly, enforce the secrecy flag, and keep image payloads out of
logs and tape data. A host that retains image parts in a conversation checks the selected
model's capability and the conversation's secrecy again on later calls.

The canonical rendered prompt carries each image's MIME type, dimensions and SHA-256
digest in dispatch order. The canonical encoding of a text-only prompt stays the same.
Chapter 05 describes limits, unsupported paths and the attachments required on replay.

### Streaming tape recording

`TapeHost::record_to` sends each line to a `TapeSink` as the evaluation records it. The sink
must accept complete lines durably and in order. A host gets the header first, write-ahead
lines before host effects and blobs before entries that name them. A failed append stops
streaming while the in-memory record continues. The host must record that failure so it
can rule out resuming from the incomplete journal after a restart. `resumable()` is true
only while an intact, non-headless prefix is available from that sink.

`tape::verify_prefix` validates a version-10 journal cut with the same per-line checks as
whole replay and lists the effects whose answers or final outcomes have yet to be recorded.

### Typed agent report operations (host API version 9)

Hosts opt in with `offers_typed_agent_reports()`. The engine uses the same permissions and
scope as `spawn_agent` and `await_tasks`, including the frame's tools, rules, paths, location,
mode, sees and budget. The engine intersects a profile and spawn options with that frame.

- `agents.spawn_as` supplies `brief`, optional `package`, `opts`, `repairs` and the JSON
  `report_schema`. The host starts the task with that schema for `submit_report` and returns
  the nonempty task ID as text.
- `agents.join_as` supplies the task ID as `task`, optional `timeout`, `report_schema`, and
  the zero-based `attempt`. The host waits for a submission from that task and returns a
  JSON `Value`, preserving its labels. For an attempt after zero, forward the supplied
  `violations` to the submitting agent as validation feedback before awaiting the next
  submission. Match the task to the schema from its spawn and enforce its repair limit.
  A repair request must never spawn another task.

`agents.reports_available` exposes the host capability and records the decision for replay.
The portable `agents.delegate_report` form uses typed delegation when available. For an
unavailable typed host, it uses `agents.delegate` with the same spawn options and passes the
successful plain report to `model.extract` as untrusted input. The fallback's model request
is subject to the same frame, including its location and model-call budget.

The interpreter decodes every submission using the report type's refinements and raises
`SchemaMismatch` when the last allowed submission is invalid. It withholds feedback on
labelled reports. Both operations are input-bearing, so complete tape replay provides the
same submissions and validation decisions without invoking the host operations.

### Typed spawn context (host API version 15)

`SpawnOpts` adds an optional typed `context` selection to the existing spawn request. Omission
preserves the legacy eligible prefix within the caller's effective scope. `Fresh` selects an
empty context. `Excerpt { transcript }` passes the existing immutable `Transcript` value from
`context.excerpt`; it is not converted to a brief string, and the child still owns its `main`
conversation. There is no full-parent fork option.

This is carried inside the existing `agents.spawn_as` options value, not a new host operation.
Before provider effects, the host must validate the discriminant and shape, preserve labels, and
verify that the selected messages are an authorized ordered subset of the current parent
conversation, with allowed roles, coherent tool-call/result pairs, and no cross-frame or secret
content. Ownership comes from the parent request; a caller cannot supply owner identifiers to
widen access. Invalid selections fail closed.

The existing effect record binds the canonical request digest, including the typed context
selection. Tape version 10 remains sufficient: tapes store that request digest, not the transcript
text, and replay verifies the same selection without storing or rendering its contents in tape
diagnostics.

## What it touches in Imperium

Everything in this section is Imperium-side work: it lives in the Imperium repository and is done
there, against a released version of `ratio-lang` (see the repository split below).

### Engine seams (owned by the research session: dependencies to coordinate)

| Seam | Today | Needed |
| --- | --- | --- |
| **Turn seam** (`agent/turn.rs`) | The turn loop is the native loop | A `TurnDriver` chosen from the agent's harness. The work before the agent (input guard for oversized inputs, attachments, slash commands, `prompt.submit` hooks, compaction on a model switch, checkpoints, the harness aids' de-reference call **charged to the turn's budget**, `turn_started`) stays in the engine and runs before either driver; the work after (`turn_completed`, conversation save, `turns.jsonl`, the entry-obligation checks of chapter 01) runs after either |
| **Multi-conversation support** (`agent/turn.rs`, agent state) | One conversation per agent (the root's, or a subagent's kept one) | Conversation handles: an agent may own several conversations (harness frames, `context.new`, forks, `fork_at`); model calls, safe points and dispatch work on any of them; rollback within the current turn |
| **Dispatch on any conversation** (`agent/tools.rs`) | `run_tool` appends to the agent's conversation | Dispatch of a model's calls on a given conversation handle, preserving call and result pairing there |
| **Structured outcome** (`agent/tools.rs`) | `run_tool` returns text for the model | A `ToolOutcome`: `ok`, `failed` (tool error or non-zero exit), `denied { by }`, `blocked { hook }`, plus the text; a `CallScope` (frame tool set, mode meet, extra deny and ask rules, paths, location, secrecy flag) checked before every other check; tool-call provenance (`harness` field) for hooks and events |
| **Compaction** (`agent/compaction.rs`, `compact.rs`) | Compacts the root conversation (and subagents' at resume) | Callable for any engine-owned conversation, with a `focus` line, carrying pinned ranges verbatim like kept context |
| **Prompts** (`agent/prompts.rs`) | Assembles the system prompts | `system_default(role)` as a function; the framing helpers (`HARNESS_TAGS` defusing) callable for prompt sections; the per-spawn `prompt` framed when placed in a subagent's system prompt |
| **Model requests** (`imperium-models` `chat.rs`) | Chat Completions with tools and effort | `response_format` / JSON Schema, llama.cpp `json_schema`, vLLM guided JSON; sampling (`top_k`, `min_p`, `seed`, `stop`, penalties, `n`, `logprobs`); `tool_choice`; image parts; a completions route; capability flags per endpoint |
| **Memory** (`imperium-memory`) | Search, read, write tools; automatic recall | Recall with caller-supplied text; `private` entries (for `Secret`); proposals when `memory.approve` lands |
| **Eval runs** (`imperium-core` `eval*`) | `imperium run` with variants and subagent replay | `--harness`, `--subagent-harness`, `--ratio-tape`, output schema v2, `ratio.trust` in runs |

### Other Imperium changes

| Area | Change | Owner |
| --- | --- | --- |
| Workspace `Cargo.toml` | A dependency on `ratio-lang` at a release tag of the Ratio repository (below); the earlier `crates/imperium-ratio` is removed in favour of it | This work |
| `imperium-engine` `agent/ratio_host.rs` (new) | `RatioHost`: `Host` over the agent's chat clients, conversations, dispatch, compactor, agent records and events | This work |
| `imperium-engine` agent state and delegation | Harness agents (ephemeral records, ids, slot holders, Agents panel rows); **per-task budgets** carved from the spawning frame; **cancelling a running subagent** (today only paused ones can be cancelled); `spawn_agent` `harness`, `prompt`, `workflow` | This work, reviewed with the research session |
| `imperium-core` budgets | `BudgetGate` lives in `imperium-core`: frame ledgers debit it through a handle the daemon gives the engine; per-task sub-ledgers | This work, reviewed with the research session |
| `imperium-policy` | Permission-mode `meet`; the **safety floor extended to file-tool paths** for harness source folders and authored areas (today it matches command lines and fixed secret files); the pseudo-tools' defaults; secrecy refusals at dispatch | This work |
| `imperium-extensions` (plugins) | A plugin with `harnesses/` counts as code-running: withheld until approved through the existing challenge, approval pinned by content hash; agent files from plugins and projects restricted to their own source or `harness.offered` | This work |
| `imperium-automation` | Automation prompts (auto-fix, schedules, project agents) carry embedded CI logs, comments and issue bodies as structured payloads, not inside the message text | This work, reviewed with the automation owner |
| `imperium-web` | A model-facing browser screenshot (`browser_screenshot`) returning an image part | This work |
| `imperium-protocol` | Events, methods, tools `write_harness` and `run_harness`, `SessionSummary.harness`, `spawn_agent` schema fields (status `planned` until built), a protocol minor bump; the Emperor repository is told of the schema changes | This work |
| `imperium-config` | `[harness] select`, `offered`; `[ratio]` | This work |
| `imperium-core` (daemon) | Harness registry, source-qualified names, loading, pinning by hash, authored areas, `harnesses.list`, `check`, `source`, `replay`, `set_harness`, journal replay of `ratio_*` events | This work |
| Hooks (`imperium-extensions`) | `harness.call`, `harness.return`, `harness.authored`; `harness` field in tool payloads | This work |
| `imperium-cli` | `imperium harness list`, `check`, `test` and `replay`; `/harness` in `imperium chat` | This work |
| Desktop (`apps/desktop`) | Harness picker, Agents panel rows for harness agents, authored harness list and approval, live harness view | This work (client stages) |
| Imperium docs | `docs/03`, `05`, `06`, `10`, `12` (the status of harness selection, the Consul escalation workflow and code mode), a new `docs/2x-ratio.md` pointing at the specification of the Ratio release in use, the protocol reference | This work, with each stage |

## Where the specification lives

The specification lives in this repository (`spec/`), next to the implementation, so the two
change together: a language change is one pull request that edits the chapter, the code and the
conformance files. There is no pinned specification revision. Instead the implementation checks
that it agrees with the text beside it:

- `ratio::SPEC_DRAFT` must equal the draft on the version line of `spec/README.md`;
- every conformance directory names, in `conformance/spec-map.txt`, the chapters and headings it
  tests, and CI fails when one of them does not exist;
- from stage 7, a script generates `conformance/builtins.txt` (every built-in of chapter 06 with
  its signature, its Needs column and, for pure data built-ins, its cost class) and CI fails when
  the checked-in file differs.

Imperium pins the language by pinning a release of this repository (below); the specification of
that release is the one it implements.

## The repository split and the boundary

### Who owns what

| Ratio repository | Imperium repository |
| --- | --- |
| The language: token reader, parser, modules and names, checker, schemas and taint, IR and its hash, interpreter | `RatioHost`: the `Host` trait implemented against the engine seams (conversations, models, dispatch, agents, memory, session, context, tools) |
| The standard library's built-ins (chapter 06) and their behaviour against the `Host` trait | The daemon's harness registry, source roots and their trust, pinning by hash, switching, the `[harness]` and `[ratio]` settings |
| Frames, attenuation, budget ledgers, `sees` | Gates and floors: the safety floor on harness folders, plugin approval, agent-file restrictions, trusted projects |
| The tape (`TapeHost`), scheduling choices, structured concurrency, cancellation | The protocol: methods, events, redaction at the daemon boundary, challenges |
| The `Host` trait and every type that crosses it | The desktop: approval dialogs, harness picker, Agents panel rows, live harness view |
| The test hosts, `ScriptedHost` and `TapeHost`, and the host contract tests | Headless evaluation (`imperium run --harness`) and the parity suite |
| The conformance suite, `builtins.txt` and its drift check, the framing test vectors | Engine tests with the scripted OpenAI-compatible endpoint |
| The built-in packages' source (`std:default`, `std:consul_escalation`, and the rest), in `std/` and embedded in the library | Selecting them, and the parity run that decides the default switch |
| The specification | Imperium's own documentation of the integration (`docs/2x-ratio.md`) |

### The public API

The `ratio` library (package `ratio-lang`) is Ratio's only public API. A host uses it to load and
check packages through a source registry trait the host implements, to run an entry (`@turn`,
`@task`) with a `Host`, to record and replay tapes, and to read IR hashes, closure hashes, source
maps and diagnostics. Everything else, including the crates behind the facade, is internal and
may change in any release.

A host selects an entry of the package it loaded with `Prepared::find_root(path, name)`: the
first package of the load (`Prepared::root_package`), never a same-named item of a package it
imports (a selected `std:emperor` importing `std:consul`, both with `main.ratio::turn`).
`Prepared::find(path, name)` searches every package, and which of several same-named items it
finds is unspecified; `Prepared::find_in(package, path, name)` names the package.

A host builds a value of a prelude enum with `Prepared::enum_value(enum, variant, payload)`:
the enum fields of an engine read's answer (`session.info`'s `mode` and `effort`,
`session.plan`'s step `status`, `context.pending`'s `kind`) and of an entry's argument
(`TaskInput.access`). An enum value is the program's own, by its prepared index, so text in its
place matches no variant (`is` and `match` see none). Every prelude enum is in every prepared
program, whether or not the program names it. A payload is a record of fields the variant
declares; as in a record literal (which the checker refuses otherwise), only an optional field
may be left out, and it is then absent. An enum the prelude lacks, a variant the enum lacks, a
payload on a unit variant, none where one is needed, a payload that is not a record, has an
undeclared field or leaves out a field that is not optional is refused (`Fault::Invalid`). The
host answers each field's type itself, as for every other answer. The tape writes such a value
by its names (`TAPE_VERSION` 10, *Versions*).

A host builds a `Json` value (an `eval.task`'s `raw`, an `eval.fixture`) from JSON text with
`ratio::Value::json_from_str(text, labels)`, by `json.parse`'s rules and limits (at most 16 MiB of
text, nesting at most 128, at most 1,000,000 elements in a container, integers that fit `Int` as
integers and every other number a finite `Float`), on a heap of `JSON_FROM_STR_HEAP` (64 MiB).
`Json` is untrusted by construction (chapter 03), so the value takes no trust setting; `labels`
are its secrecy labels, on every node, key and string, as the host's source rules label what it
read (`Host::source_labels`).

A host shows or snapshots a prompt with `ratio::render_prompt(&prepared, &value)`: the messages
and text a plain text request sends for that `Prompt` value (`model.generate`, `generate_n`,
`logprobs`, `model.stream` and `model.render`, by the same framing rules, so its `Rendered::hash`
is `model.prompt_hash`), with no model call and nothing charged. It is not every request: a typed
call (`generate_as`, `chat_as`) adds a `format` part for its schema, a built-in with prompt texts
of its own builds its own request, and a repair changes the attempts after the first. There is no
frame, so the interpreter's secrecy refusal is not applied: the result carries each part's labels
(`Rendered::labels`), and a host that displays or stores it applies its own secrecy rule. A host
prints and hashes a package's frozen texts with `ratio::constant_texts(&program, package)`: the
top-level `const` texts and the `system`, `instruct`, `task` and `note` texts of its `prompt` items
that the source fixes (a text that interpolates a run-time value has no one text and is not
listed), each with its module, item and position (`ConstText::name` is `module::item` for a
constant and `module::item.kind[n]` for a section, unique in the package) and a hash,
`sha256:<hex of the text's UTF-8 bytes>` (`ConstText::hash`). There is no hash of the whole list:
a host hashes the names and per-text hashes in the order given. A host that rotates
a session's key, or forks a session, gives its `SessionStore` an epoch
(`SessionStore::with_epoch(key, epoch)`): the epoch is part of every record's seal, so a
journal sealed in one epoch is refused by a store of another even under the same key. Epoch 0 is
`SessionStore::new`, and seals as it always did. None of the three changes a hash, the tape or
journal format, or a version.

A host that runs a suite makes its runs with `ratio::suite::run` and a `RunHost` (non-exhaustive):
`Scripted` (each task's `ratio_fixtures.model`), `Replay` (recorded tapes) or `Live { make, keep }`.
`run` makes its runs one at a time, in task id then run index order; an engine that wants parallel
runs would build the `RunResult`s itself, which this release does not support through `Live`. For
a live run `make` is called once per run, just before it starts, with a `LiveRun` (non-exhaustive:
the suite, the task, the run's index and seed, the scope of its session and the origin of the
entry about to start) and gives back a `LiveHost`: the `Host` the entry runs against. Ratio builds
the run's `Session` itself, from that scope and the root `turn`, so a host cannot widen the scope
or the budget; the host answers the headless task's operations itself (chapter 06, *Scored
suites*; `TestingHost::headless` is the reference) and tells its session the entry has started
(`start_entry(origin)` on a `ScriptedHost`). Ratio wraps the host in a recording host that
captures the run's `eval.score`, `eval.label` and `eval.expect` calls (the only notes the scorer
reads) as the program makes them and the host answers them, so scores, expectations and labels
come from the same source as in a scripted run and a host cannot forge them; no part of the
report is trusted host output. Ratio records the run's tape over the host, so usage is the tape's
completions, as in a scripted or replayed run, and does the rest: the entry's argument, the
outcome, the scoring and the report. The report, its `expected.json` form and its comparison with
a baseline are therefore the same code on every path, and a live run of the same replies gives the
scripted report byte for byte. A replay of a live run's tapes gives the live report when the
replaying host labels as the live one did; replay labels replies by `TestingHost`'s source rules,
so a live host whose rules label differently can give a replay report that differs. A replay does
not call the host again; Ratio takes the same notes from the program's calls as the tape answers
them, so a `"self"`-scored suite replays with the scores it was recorded with. The seam is one enum variant rather than a result builder, because a
builder would hand the host the scorer's arguments, the labelled-reply refusal and the report's
rounding to rebuild, and any difference would break comparison. A host that seeds its own
generators, or checks one, derives the seeds with `ratio::suite::run_seed(suite, task, run)`
(SHA-256 of `ratio-suite`, the suite's name, a zero byte, the task's id and the run index as four
little-endian bytes) and the scorer's with `ratio::suite::scorer_seed(task)`, which is
`run_seed("score", task, 0)`; the test vectors in `crates/ratio-eval/src/suite/tests.rs` pin both.

### Versions

- **Semantic versioning** of `ratio-lang`. Before 1.0, a minor bump (`0.x` to `0.x+1`) may break
  the API and a patch never does. 1.0 follows the stage 24 security review.
- **`ratio::HOST_API_VERSION`** (an integer, from stage 11a) changes whenever the `Host` trait or
  a type crossing it changes. `RatioHost` asserts the version it was written for at compile time,
  so a bump that Imperium has not adapted to fails to build rather than misbehaving.
- **`ratio::IR_VERSION`** (an integer, from stage 6) changes whenever the canonical IR
  serialisation, the IR hash or the effect keys (frame and branch paths included) change. Harness
  hashes from another IR version are not comparable. The prepared form (chapter 01) is not
  covered: it is never serialised or hashed. `IR_VERSION` 1 is fixed at the first release
  (`v0.1.0`); changes to the IR before it do not bump it. `IR_VERSION` 2 (stage 12): the
  canonical form gains `prompts` lines (each built-in prompt text a package uses, and the
  `framing` digest of the framing rules), the `task-brief` section kind, and the result type as
  the last type argument of a decoding model effect. The bump is for a change to the
  canonical form, hash or effect keys of a package that could already be written: an additive
  IR kind that only a new source form lowers to leaves every existing package's form, hash and
  keys as they were, so it does not bump `IR_VERSION`; a package that uses the new form gets a
  hash no earlier package had, since the kind's name is in its canonical form. An older library
  cannot misread such a kind: there is no reader of the canonical IR (it is written only to be
  hashed, and every library lowers from source), and an older parser refuses the source form
  itself (`P0001`). The first such kind is `include-inline` (slice S), what a section's
  `priority` clause lowers to; the second is `tool` (R-HL/S1), the `(tool "<name>"
  "<description>")` a `tool` declaration's harness item carries.
- **`ratio::TAPE_VERSION`** (an integer, from stage 11a) changes whenever the tape's file format
  changes (its header, entry encoding or label encoding). The first version covers the format of
  chapter 01: entries for input-bearing effects only, the numbered turn-sequence events, blob
  lines named by BLAKE3 digest, the end-of-turn reply digest, `full` mode's digest-only entries
  and labels stored with every value or blob reference. Compression (`.jsonl.zst`) is a property
  of the file, applied by the host that writes and reads it, not a format version.
  `TAPE_VERSION` 2 (stage 11b) adds the wall-clock readings, the budget readings, the state
  digests, `par_fold`'s delivery order (fold events) and the single-flight cache events (miss,
  wait, cycle, hit, done, promote and leave);
  `TAPE_VERSION` 3 (stage 12) adds stream entries (marked `"t": "stream"`, holding
  `{ deltas, finish, usage[, message] }`, the usage being what the stream was charged, each
  field bounded and every stream entry checked on load) and the frame
  event's `system` record (`{ kind: replace | append, digest }`, an entry's `context: main` system
  prompt; any other shape is refused on load, and replay checks both);
  `TAPE_VERSION` 4 (slice R) adds the `cap` event of a cascade's `budget` node (its name, the key
  of the cascade's first call; the frame it is opened under; its caps, `tokens`, `cost` and
  `model_calls` only), admissions and refusals that name the node as their `frame`, `"by":"cap"`
  on a refusal the node itself gave, and rated model entries `{ text, tokens?, usage: { input,
  output, cost }, model }`. On load the node is rebuilt under its frame and every admission and
  refusal naming it checked, `"by":"cap"` included; a node named twice, below an unknown frame or
  with another cap, a token list of more than 65,536 entries and a log probability that is not
  finite or is above 0 are refused. In replay the program's `budget` must equal the event's caps,
  each attempt's recorded admission must name the node, and a rated entry's `model` must be the
  name the replaying host resolves;
  `TAPE_VERSION` 5 (slice D) adds the card's decoding capabilities to an admission's `model`
  record (`"structured": "none" | "json_schema" | "grammar"`, `"logprobs"`; another value is
  refused on load), which replay checks against the card the replaying host resolves (a
  difference is a `Replay` divergence); the mechanism on a model entry (`{ text, tokens?,
  mechanism }`), checked in replay against the rebuilt request (a mechanism for a request that
  sent no schema is a `Replay` divergence at its key); and `count` entries, a program's
  `model.count_tokens` (`"q"`: the digest of the model and what is counted; `"v"`:
  `{ method, tokens }`), answered in replay after the digest check;
  `TAPE_VERSION` 6 (slice C) adds the `fit` event, a `model.fit`'s decision under the call's key:
  `{ units, budget, trims: [[index, how], …], tokens }`. On load `units` is at most 512, the
  trim indexes are strictly increasing and below `units`, each `how` is `dropped`, `truncated` or
  `summarised`, `tokens` is at most `budget`, and a key named twice is refused; in replay the
  call recomputes the decision from the recorded counts and a difference, or no event, is a
  `Replay` error naming the key. `TAPE_VERSION` 7 (slice X) adds the `select` event, a `model.examples`' (or `model.examples_framed`'s) choice under the call's key: `{ pool, n, chosen: [index, …] }`, `pool` the BLAKE3 digest of the pool chosen from (64 hex digits), `n` its size (1 to 10,000) and `chosen` the indexes taken, in the order rendered (at most 16, distinct, each below `n`). On load any other shape and a key named twice are refused; in replay the call recomputes the choice from the recorded embeddings and a difference, or no event, is a `Replay` error naming the key. `TAPE_VERSION` 8 changes the entry of a plain `model.chat`: it holds the host's reply facts, `{ text, usage: { input, output, cost }, finish, model }` with `finish` one of `stop`, `length` or `cancelled`, not the program's `ModelReply`; live and replay both build the `ModelReply` from those facts, so a replay returns the same usage and finish, and an entry that is plain text (version 7) is read as that text with zero usage and `stop`. A tape of any other version, a version 7 tape included, is refused by its version. `TAPE_VERSION` 9 (`HOST_API_VERSION` 5) records a model's tool calls and their results: a plain `model.chat` entry gains `tool_calls: [{ id, name, arguments }]` (the arguments as labelled JSON text) when the reply has some, and `finish` may be `tool_calls`; a typed `tools.dispatch`, `tools.dispatch_all` or `tools.refuse` answer is taped as the host gave it, `{ tool_results: [{ call_id, name, outcome, by?, hook?, reason?, text }] }`, and live and replay both build the program's `ToolResult`s from it. Version 9 only adds to version 8's entries, so a version 8 tape still reads and replays; any other version is refused by its version. `TAPE_VERSION` 10 (R-LOOP) writes an enum value in a host answer (one built with `Prepared::enum_value`) by its enum's and its variant's names, `["e", "<Enum>", "<variant>"]`, with the payload record after them for a variant that has one, and replay rebuilds it in the replaying program (an enum or variant the program lacks, or a payload the variant does not declare, is a `Replay` error); a recording that cannot write an answer fails the turn rather than leaving its entry out, which only a replay would find missing. Request and output digests are unchanged. A version 9 reader refuses such a tape, so the version moves; versions 8 and 9 hold no enum value and still read and replay. Version 10 is also the version of resume by replay (R-27), the two landing in it together. Stage 27 slice S1 (`TAPE_VERSION` stays 10) settles every line resume by replay needs, before 1.0 freezes the format: the write-ahead `issue` event (`{ key, b }`, `b` the built-in's name, 1 to 256 bytes of letters, digits, `_` and `.`) recorded immediately before every input-bearing call that has no admission (an operation, `session.ask` included; an approval or `declassify`; a program's count), the `timer` event (`{ branch, scope, us }`) at every `with timeout` scope entry, the `sleep` event (`{ branch, effects, steps, us }`) at every sleep or retry backoff, and the lines a resumed turn writes: `resume` (`{ us }`), `interrupted` (`{ key, how }`, `how` one of `answered`, `failed` and `reissued`), `honoured` (`{ key }`) and the `ended` outcome `interrupted` (chapter 01, *The turn sequence*, gives their rules); `us` is microseconds since the turn started, never decreasing. On load every entry but a `cache` one must follow its call's `admit` or `issue`. Versions 8 and 9 still read and replay; a version 10 line in one of them is refused; `RESUMES_TAPE_VERSIONS` (`[10]`) lists the versions a turn can be resumed from. It is separate from
  `IR_VERSION`: a tape is replayable only when both match, because its keys come from the IR and
  its encoding from the tape format.
  WF-R/CORE adds the v10 `agent_refuse` event, with fields in order `{ key, limiter }`: the
  canonical base effect key and the exact limiting frame path. It is written only when an
  enclosing `max_agents` cap refuses an agent start, with no reservation or host operation.
  This is additive within v10; readers with the event continue to read earlier v10 tapes,
  while older v10 readers may reject a tape containing it.
- **What Imperium records.** Every pin (`harness_changed`) records the `ratio-lang` version and
  `IR_VERSION` with the hashes, and every tape's header records the `ratio-lang` version,
  `IR_VERSION` and `TAPE_VERSION`. After a bump that changes `IR_VERSION`, every pinned package
  must be re-selected. A pinned `std:` package whose hash the new release no longer ships (its
  source changed, or the IR did) is a **pin miss**: at the session's next turn the user gets a
  notice and the session runs `native` until they re-select, which shows the diff as any
  re-selection does. Replay refuses a tape whose `IR_VERSION` or `TAPE_VERSION` differs from the
  running library's, naming both (a `TAPE_VERSION` the library still reads excepted: versions 8
  and 9 under version 10).
- **A version notice for user and plugin pins.** A pinned `user:` or `plugin:` package whose
  recorded `ratio-lang` version differs from the running one (with the same `IR_VERSION`, so the
  pin still holds) keeps running, and each session using it gets one notice naming the package,
  the recorded version and the running one, so the user knows the package now runs on a library
  it was not selected with and can re-check or re-select it. The notice is per session, at the
  first turn that runs the package, and never repeats within that session.
- `ratio::SPEC_DRAFT` names the specification draft and `ratio::STAGE` the stage reached.

### How Imperium pins Ratio

- Releases are tags `vX.Y.Z` on `main`, made only from a commit whose CI is green. The release
  workflow (`.github/workflows/release.yml`) runs on every pushed tag and fails, publishing
  nothing, unless the tagged commit is on `main`, its CI run succeeded, and the workspace version
  equals the tag; otherwise it creates the GitHub release. Only that workflow creates a release:
  the repository ruleset protects `v*` tags (only the maintainer may create them, and nobody may
  move or delete them), so a release cannot be made for a tag by another route. The ruleset is a
  repository setting the maintainer creates, not code (`CONTRIBUTING.md`, "Releases").
- The first release, `v0.1.0`, is tagged after the workspace lands on `main`.
- Imperium depends on a tag: `ratio-lang = { git = "https://github.com/Densetsu152637/Ratio",
  tag = "vX.Y.Z" }`, and its `Cargo.lock` records the commit. Publishing to crates.io, and
  reserving the crate names there, is deferred: it needs the user's account. Until then the
  crates are `publish = false`.
- A version bump in Imperium is its own pull request naming the tag and the stages it brings.
  Before tagging a release that changes `HOST_API_VERSION`, `IR_VERSION` or `TAPE_VERSION`, the
  Imperium bump is opened as a **draft** pull request against the candidate commit (`rev = "…"`)
  and must pass Imperium's CI; it switches to the tag once the tag exists.
- **Local development across both repositories** uses a Cargo patch in Imperium's workspace,
  `[patch."https://github.com/Densetsu152637/Ratio"] ratio-lang = { path = "…" }`, in a local
  commit that is never merged.
- **Imperium's CI checks the source.** A check in Imperium's CI fails when `ratio-lang` resolves
  from anything but a `tag` of this repository: a `path`, a `[patch]` entry or a `branch` fails
  always, and a `rev` fails on any pull request that is not a draft. A tag alone is not enough:
  the check also requires a **GitHub release** for that tag, which only the release workflow
  creates, and only for a commit on `main` whose CI passed, so a tag pushed by any other route
  (or a release that failed its checks) never reaches Imperium's build.
- A language change never starts in Imperium: it is a pull request here first, then a release,
  then a bump there.

### Where cross-repository tests live

- **Here:** everything that needs only the language: unit, property and conformance tests, the
  `ScriptedHost` and `TapeHost` tests, replay determinism, secrecy invariants at the guard, and
  the **host contract tests**, a suite exported by the facade (behind a `host-tests` feature)
  that is generic over any `Host` and checks what every host must do: refuse a child frame whose
  scope is not within its parent's (each dimension of the attenuation row below), refuse labelled
  values at every sink, preserve per-conversation order, honour cancellation, and answer recorded
  effects identically under the tape. It runs here against `ScriptedHost`.
  - **Cancellation cases.** An `abort` call is acknowledged within a bound and its scope returns;
    a remote `abort` call is `abandoned`; every `drain`-class tool in the host's table declares a
    bound of at most 3600 s, and a scripted never-ending drain call is failed at it, after which
    the fence releases; `race` returns before a losing `drain` write finishes, while the enclosing
    harness call, later writes in the frame tree and the turn wait for it; a nested harness frame
    inside a cancelled scope closes at once and its write is re-parented; `defer` effects and
    `tools.command_stop` are not fenced; a `run_command` not classified read-only is not aborted
    by a `race` and is killed when an enclosing `with timeout` fires; an unlisted tool, and an MCP
    tool whose server claims read-only without user configuration, are `drain`; an
    approval-pending call is withdrawn and never runs, and an answer after the withdrawal changes
    no session approval and records no denial; `session.control stop` drains every in-flight
    call; the host receives every deadline.
  - **A host-supplied fixture.** The suite cannot know a host's internals, so the host provides
    a fixture: a constructor for a fresh host in a known state, the names of its sink tools (at
    least one network tool, one command tool and one write tool), and a scripted model endpoint
    the host's model calls reach.
  - **Unguarded sink cases.** The sink and frame cases drive the host directly, through the raw
    `Host` trait without Ratio's guard, so they test the host's own checks; a host that relied on
    the guard would fail them. The frame cases include the consistent forgery of a harness frame
    as a block, at a path where the host itself started a harness.
  - **Script operations.** Every host but the testing host answers `eval.script_model` and
    `eval.script_tool` with `Invalid` (the `scripts` case; the interpreter refuses
    `eval.script_agent` and `eval.agent_calls` outside a test before any host is asked): only the test runner's testing host
    decides them.
  - **What runs where.** The suite holds the cases a host can be driven through with its own
    tools: frames, sinks, and the host-level cancellation cases (abort, abandon, the drain
    bound, deadlines, withdrawal, session stop). The cases that need a program to cancel its own
    calls (`race` and the drain fence, re-parenting, `defer`, a command killed by a timeout but
    not by a `race`) are the interpreter's own tests, against `ScriptedHost`.
- **Here, shared:** the prompt framing vectors (`conformance/framing/`, from stage 12), inputs
  and expected rendered text for every framing rule of chapter 05; and the quote vectors
  (`conformance/quote/`, draft 0.38), sources, a quote, options and the expected hit for every rule
  of the match of chapter 05, "Quoted fields", so a filter written elsewhere (a Python filter of
  training traces, say) agrees with the interpreter.
- **In Imperium:** the host contract tests run against `RatioHost`; the framing vectors run
  against the engine's own framing helpers, so the native loop and Ratio frame text identically;
  the engine, daemon, protocol, client, headless-eval and parity tests.

### Security requirements by side

The requirements of chapters 03 and 07 are unchanged; each has an owner. Attenuation and the
other authority checks are enforced on both sides, and the engine's check is the boundary
(chapter 07, T3): a Ratio bug there is caught in Imperium. Secrecy is different. The engine
checks sinks from the labels the interpreter reports, so its check catches a bug in Ratio's guard
but not a bug in **label propagation**: a value whose label the interpreter dropped reaches the
engine unlabelled. Propagation is Ratio's alone, a residual risk covered by the propagation
tests of stages 6 and 11 and the secrecy invariants, and explicitly in the scope of the stage 24
review.

| Requirement | Ratio | Imperium |
| --- | --- | --- |
| No `eval`, no ambient authority; every effect through the `Host` | Owns: the interpreter has no other path to the outside world | Implements the trait; holds all authority |
| Memory safety of the interpreter | Owns: safe Rust, `unsafe_code = "forbid"` in every crate | — |
| Taint typing, sinks, `Brief`, `TrustedPrompt`, monomorphic `trust` and `as_task`, the effect rule for built-ins | Owns: the checker and the conformance suite | Applies `ratio.trust` at selection |
| Secrecy labels on values and their propagation | Owns, alone: no Imperium check can restore a dropped label (residual risk, stage 24 scope) | Labels conversations and engine state; journals labels |
| Secrecy sinks | Enforces at the guard, from the labels | Enforces at dispatch from the per-call flag, which comes from the same labels: it catches a guard bug, not a propagation bug; owns redaction, the per-session HMAC key, and the declassify and `secrets: true` challenges |
| Tape secrecy and replay trust | `TapeHost` records every value's labels and restores them on replay, adding any label the replaying session's source rules set (never removing one); replayed effect results are untrusted exactly as live ones are; effect keys carry no values; replay verifies the turn sequence against the tape alone (ledgers, step totals, cache waits, cancellation outcomes) and every blob against its digest | Redacts tape files (`--ratio-tape`) like events; journals `ratio_effect` and redacts it when streamed; redacts labelled values and the `harness` field's values in hook payloads |
| Attenuation (tools, modes, rules, paths, location, budgets, `sees`, depth) | Computes every frame's scope as the meet of its caller's and its request | **The boundary**: `RatioHost::open_frame` verifies independently that the child scope is within the parent's in every dimension (tool set, mode meet, rules, paths, location, budgets, `sees`, depth) and refuses otherwise. It checks against **Imperium's own record** of the parent's scope, looked up by the parent's frame path, never against the scope in the `FrameCtx` that Ratio passes in, so a Ratio bug that widens a `FrameCtx` cannot widen a child. Dispatch enforces the scope (`CallScope`) before its own checks |
| Extension installs (`tools.install_extension`) | No other path: a program can install only through this built-in, and no frame, `with` override or `ratio_approval` can widen or pre-approve it | Owns: the dispatch floor (every install from a program is agent-origin and asks the user per install, in every mode, never remembered, not skipped by allow rules, auto mode or `ratio_approval`; refused in unattended sessions) and load-time withholding (an agent-origin extension stays off until the user approves it in the desktop app) |
| Interpreter limits (steps, heap, call depth, nesting, interpolation, JSON, strings, collections, branches, tape size) | Owns | Sets configured values within the maxima |
| Session budgets (tokens, cost, wall clock), approvals, unattended refusals, the permission broker | Admission by reservation with the effective `max_tokens` and the reply floor; debits frame ledgers through the host | Owns: `BudgetGate` (including the refusal of a hosted model without an explicitly configured price under any cost cap, from stage 13; the card it gives a `local` model has price 0, which counts as priced), the broker, the unattended rules |
| Cancellation (classes, the drain fence, withdrawal, deadlines) | Owns the scheduler's side: cancellation points, re-parenting and the fence, withdrawal and outcomes on the tape, deadlines in `EffectCtx`, the contract tests (each `drain` tool declares a bound of at most 3600 s and is failed there) | Owns the class table, the read-only command classifier (a conservative allowlist, stage 17; until then no command is read-only), read-only MCP tools from user configuration only, the drain clamps (MCP `timeout_s`, browser tools), atomic withdrawal in the broker, abortable dispatch |
| Source loading: imports without escape or links, source size limits | Owns: the loader, given source roots | Decides which roots exist and their trust |
| Authored harnesses | Owns the authored rules in the checker (no trust sites, untrusted parameters, forced taint), the run-time rules of authored frames (error rewrite, cache and state namespace, the main conversation and `secrets` refusals), closure hashes and the decoding of `run_harness` arguments | Owns storage, `write_harness` and `run_harness`, the contained tier, and approvals keyed by closure hash |
| Plugins, project sources, the safety floor on harness folders | — | Owns |
| Prompt framing | Owns the rules (chapter 05) and the vectors, and renders every `Prompt` before it crosses the trait | Runs the vectors against the engine's helpers; never renders a `Prompt` value itself |
| The security review (stage 24) | Reviews this repository | Reviews the engine bindings, gates, clients and redaction |

## Stages

Each stage is one pull request of about 800 changed lines (code and tests; documentation on top)
in the repository named in the **Repo** column: Ratio stages against `main` here, Imperium stages
against Imperium's `experimental`, behind `ratio.enabled = false` until the security review. A
stage marked **Both** is a Ratio pull request and release first, then an Imperium pull request
that bumps the dependency. Every stage keeps its repository's checks green **in CI**. Each stage's
documentation updates ship in the same pull request.

Stages 1 to 12 are Ratio's and merge without anything from Imperium. Stage 11 is two pull
requests, 11a and 11b, to keep each near the size above. Stage 11a also includes a throwaway
`RatioHost` spike in Imperium, built against the candidate commit and never merged, to validate
the `Host` trait against the real engine before the release that fixes it. Of the 28 stages, 26
are committed; 27 is optional and 28 waits on the code-mode decision (chapter 08).

| # | Stage | Repo | Delivers | Tests (all in CI) |
| --- | --- | --- | --- | --- |
| 1 | Token reader | Ratio | Lexer with the mode stack (code, strings, nested interpolations), quantity, duration and money literals, contextual keywords, semicolon insertion by innermost delimiter | Token corpus: every literal form, nested interpolations, insertion in every delimiter kind, line-start `with` and `else`, attribute-only lines (no insertion), variant literals across lines |
| 2 | Parser | Ratio | The whole grammar; AST with spans; diagnostics with file, line, column and a caret; error recovery; nesting limits; a canonical printer | Parse corpus for every production and disambiguation rule; printer round trip (for printed text within the source limit) as a property test; nesting-limit tests |
| 3 | Modules and names | Ratio | Source roots, imports by path (no escape, no links), source-qualified names with areas (`authored:session/x`) and trust order, the registry trait (Imperium's daemon registry implements it in stage 18), name resolution, prelude | Resolution corpus; shadowing refused across trust levels; import-trust rules per source |
| 4 | Type checker | Ratio | Records, enums, options, tuples, generics on functions, subtyping (`Never`, `UserText`, `Brief`, `TrustedPrompt`), contextual variants, variant literals, exhaustiveness, turbofish, constant evaluation rules | `conformance/types/`: accepted and rejected programs with diagnostic codes |
| 5 | Schemas and taint | Ratio | Schema derivation and type digests; `Untrusted` mapping, abstract generics, sinks, `Brief` and `TrustedPrompt` inference; monomorphic `trust` and `as_task`; transitive trust sites; guarded-effect lint; static `Secret<T>` where the label is known; `harnesses.check` as a library call | One rejected program per sink and one accepted per allowed flow; a property test that generated programs never produce a `TrustedPrompt` or `task` section from untrusted sources; schema and digest snapshots |
| 6 | IR and core interpreter | Ratio | Lowering with site ids; canonical serialisation and IR hash; `IR_VERSION`; the prepared form (never hashed); the evaluator for the pure language with **run-time secrecy labels** on values and their propagation (including through `Json`), and label summaries; `Send + Sync` values; the persistent representations of chapter 06 (`data`) and charging by cost class; steps, heap and call-depth accounting, with a yield at every 1,000-step checkpoint; `Cancelled` and `Budget` rules; branch restrictions | `conformance/eval/`; hash stability snapshots across platforms, computed from the canonical IR and unchanged when the prepared form changes; label propagation tests for every operator; the `steps` expectation, one file per cost class; a property that no container with a labelled leaf has a clear summary bit (including values whose labels a replay adds and values restored from a `ratio_cache` entry), and that the debug-build sink scan agrees with the bit; a runtime test in which a second scripted session keeps progressing (by a progress counter) while the first runs a 5,000,000-step pure loop on a single-threaded runtime |
| 7 | Data I | Ratio | `text`, `re`; each built-in's cost class; the bounded pool for large built-ins with its per-session in-flight cap | One conformance test per built-in, with each row's failures and label propagation; debug-build work counters stay within a fixed multiple of each built-in's charge; offloadable built-ins return identical values, labels and charges below and above the threshold; a cancelled branch's pool job keeps its place in the cap, its steps and its heap until it finishes, and its heap is accounted before dispatch; a built-in whose input-size charge exceeds the steps left raises `Budget { which: steps }` without running (in stages 7 to 9, including `text.similarity` on large inputs) |
| 8 | Data II | Ratio | `json`, `list`, `map` | As stage 7; a loop of N pushes or sets is charged at most O(N log N) steps |
| 9 | Data III | Ratio | `math`, `hash`, `diff`, `template`, `vec`, `path`, `url`, `codec` | As stage 7; `diff.lines` charged on line counts plus both inputs' characters, debited before running, so `diff.lines` on large inputs raises `Budget { which: steps }` without running when the steps left cannot pay; float determinism with fixed bit patterns |
| 10 | Frames | Ratio | Frame model and frame paths; configuration evaluation and merge; attenuation (tools, mode meet, rules, paths, location, budgets, `sees`, depth, width counting running branches, attended); the budget ledger with admission by reservation, the effective `max_tokens`, the reply floor and the refusal of unpriced hosted models under a cost cap; the shared `steps` ledger; context modes; `Question` crossing frames; `meta` | Attenuation monotonicity property; ledger tests: concurrent model calls never exceed a token cap, in the frame or in a child frame with a lower cap, and the `max_tokens` sent equals the formula; a request with `max_tokens: 1` is admitted with one output token reserved whatever `min_reply_tokens` says; an admission below the floor waits for a held reservation and is refused when none is held; an unpriced hosted model under a cost cap raises `Budget { which: cost }`, and one with a configured price of 0 is admitted; `sees` refusals, including labelled values entering frames without `secrets` |
| 11a | Host, tape and scheduler | Ratio (spike in Imperium) | The `&self` `Host` trait with `Labelled<T>` values, `EffectCtx` (key, cancellation token, deadline), `tool_class` and `conversation_digest`, and the sink guard; `HOST_API_VERSION` and `TAPE_VERSION`; the host contract tests and their fixture, with the cancellation cases and the finite bound on every `drain`-class tool; the throwaway `RatioHost` spike in Imperium against the candidate commit; `ScriptedHost`; `TapeHost` with effect keys built from frame and branch paths, the turn sequence and verified replay (ledgers, step totals, cancellation outcomes; a `budget_left()` or `spent()` reading is a recorded decision, checked against the rebuilt ledgers like an admission; the replaying run's own ledgers hold each recorded reservation and charge each recorded completion's actual amount, never the replaying host's report, and a frame opens with the room the rebuilt ledgers give at its `frame` event), entries for input-bearing effects only, suppression and the reply digest, blobs and the label union; per-branch random generators; the scheduler: `par`, `par_map`, `race`, `timeout`, width with parked branches and admission in branch-path order, cancellation by class, withdrawal, re-parenting and the drain fence, deadlines | Replay determinism property under random completion orders with budgets just below total demand, the rebuilt ledgers verifying at every sequence number; the replay's ledgers equal the recording's at every effect, frame opening and frame close of random sequential programs, and a frame opened after sequential calls or beside a running sibling replays with its recorded budgets; replay of one fixed tape under permuted resolution orders passes every check; altering any sequence number, refusal, reading, recorded input count, card limit, price, step total, drained or withdrawn entry, or blob in a way that changes a recorded decision or breaks the tape's consistency with itself raises `Replay`; record-then-replay gives identical event streams; replayed values keep their labels, gain those the replaying session's rules set, and are untrusted; a change only to an output-only effect fails the reply digest, and replay makes no live `session.stream`, `session.emit` or log call; `replay/keys-retry-in-par-map`, `replay/budget-par-exhaustion`, `replay/crafted-tape-steps`, `replay/par-sibling-cancel-points`; `eval/width-nested-fanout` at width 2; running branches never exceed the width and start in branch-path order; tape size regression; real concurrency; every secrecy sink refuses a labelled value at the guard and, in the contract suite, at the unguarded host; the contract suite's frame and cancellation cases; a labelled blob in a headless tape is named by the redaction digest only |
| 11b | Control, `rand`, `time`, `state` | Ratio | `control`, with `par_fold` and single-flight `cached`, `memo` and `once` whose session entries keep labels; `rand`; `time`; `state` | `par_fold` in index order, in completion order (record, then replay under another order), after `Stop` (branches not started make no model call) and with a raise in `step`; a `check-error` for `state.set` in `step` and a `runtime-error Invalid` for `model.chat` in `step` on an outside conversation; eight branches on one `cached` key make one model call; a failing producer promotes the first waiter in branch-path order; crossed keys complete; `eval/width-single-flight` completes; record then replay of cache events under permuted orders; a tape whose wait names another key's producer, a producer with no earlier miss, a cycle or the waiter's ancestor raises `Replay`; a labelled cached value reaching a frame without `secrets` raises `Denied { by: sees }`, and one stored with `scope: session` or `once` is labelled when read back in a later turn; `eval/rand-par-branches` draws identical values under permuted orders with no per-draw tape entries |
| 12 | Model and think | Ratio | Prompt rendering with the framing rules of chapter 05 and the shared framing vectors (`conformance/framing/`); `model.*` and `think.*`, including `model.stream`'s `until` with deltas on the tape and `early_stop` for `think.self_consistency` and `think.best_of`; structured generation and repair; built-in prompt texts in the hash | Scripted-host tests per built-in; prompt rendering snapshots; a scripted stream of five deltas stopped by `until` after the third (the host sees a cancellation, the text is three deltas, and replay repeats the text and the callbacks); a `check-error` for an effectful `until`; self-consistency with `early_stop` and a scripted majority after four samples makes fewer than `n` model calls. Slice C (draft 0.37) adds context budgets: `model.prioritize`, `model.fit`, the section priority, the `fit` event and `TAPE_VERSION` 6; its tests are the `conformance/eval/budgets/` files (estimate counts, no host), `conformance/tests/fit-budgets.ratio` (the test runner, which replays each test's own tape) and the scripted-host tests in `crates/ratio-eval/tests/fit.rs` (exact counts, summaries, labels, replay). Slice G1 (draft 0.38) adds quote-checked fields: `Quote`, `GenOpts.quote`, `text.locate`, `Rated.quotes`, `C0054` and `C0055`; its tests are the `conformance/quote/` vectors and files, the checker files for the two codes, and the scripted-host tests in `crates/ratio-eval/tests/quote.rs`. Slice S adds the section sugar `priority n` and `examples`: no tape or host change and no new built-in, the section kind `include-inline` (no `IR_VERSION` change: additive), `P0014` and `C0059`; its tests are `conformance/syntax/parse-prompts.ratio`, `perr-priority-*.ratio` and `perr-examples-positional.ratio`, `conformance/types/` (`ok-section-sugar.ratio`, `err-priority-*.ratio`, `err-examples-*.ratio`), `conformance/eval/budgets/sugar-*.ratio`, `conformance/taint/err-stated-priority.ratio` and `err-stated-examples-haystack.ratio` (the stated analysis reads the sugar as the calls written out), the sugar equivalences in `crates/ratio-ir/tests/sugar.rs` and the generated trees of `crates/ratio-syntax/tests/roundtrip.rs`. Slice G2 (draft 0.39) adds `think.answer_from`; its tests are `conformance/eval/grounding/` and the scripted-host tests in `crates/ratio-eval/tests/answer_from.rs`. Slice TC (draft 0.48) adds the hard thinking cap on `HOST_API_VERSION` 6; its tests are `conformance/tests/thinking-cap.ratio` and the scripted-host tests in `crates/ratio-eval/tests/thinking_cap.rs`. Slice NL (draft 0.46) adds `think.needs_lookup`; its tests are `conformance/tests/needs-lookup.ratio`, `conformance/eval/needs-lookup-*.ratio`, `conformance/taint/err-needs-lookup-answer.ratio`, `conformance/taint/warn-needs-lookup-guard.ratio` and the scripted-host tests in `crates/ratio-eval/tests/model.rs` |
| 13 | Engine host Ia: conversations and models | Imperium | The `ratio-lang` dependency at a release tag; `RatioHost` model calls; the host contract tests and framing vectors run against it; multi-conversation support with handles, forks and rollback; safe points; harness agents and their events; conversation labelling and its journal event; the conversation digest chain; deadlines as request timeouts; `BudgetGate`'s refusal of a hosted model without an explicitly configured price under any cost cap (a `local` model's card has price 0, which counts as priced). **Needs the turn, multi-conversation, prompts and model-request seams** | Engine tests with the scripted OpenAI-compatible endpoint of `crates/imperium-cli/tests/headless_eval.rs`, extended for `response_format`, `tool_choice`, image parts and logprobs; the host contract suite against `RatioHost`, including `open_frame` refusing a child scope wider than its parent in each dimension (tools, mode, rules, paths, location, budgets, `sees`, depth), also when the parent `FrameCtx` passed in has been forged wider than Imperium's record of that frame; under a cost cap, `BudgetGate` refuses an unpriced hosted model with `Budget { which: cost }` and admits a hosted model with a configured price of 0 and a `local` model; over random append and rollback sequences, the conversation digest chain equals a full recomputation |
| 14 | Engine host Ib: dispatch | Imperium | Dispatch on any conversation with `CallScope`, structured outcomes, `tools.refuse`, compaction calls (local-only for labelled conversations), secrecy checks at dispatch from the per-call flag; the class table, abortable dispatch, the drain clamps (MCP `timeout_s`, browser tools) and atomic approve-or-withdraw in the broker. **Needs the dispatch, outcome and compaction seams** | One test per permission path, each the twin of a native-loop test; dispatch refuses labelled arguments even when the host is bypassed; dispatch refuses a call outside the frame's `CallScope` when a test forges a frame wider than its parent; the contract suite's cancellation cases against `RatioHost` |
| 15 | Engine host II: agents | Imperium | `agents.*` gated by tool names; per-task budgets carved from frames; cancelling running subagents; writer worktrees and `agent_merge`; secrecy on briefs and questions | Delegation limits and rules refuse as the engine does; budget carving; cancel tests |
| 16 | Engine host IIIa: memory and session | Imperium | `memory.*` (private entries as a secret source), `session.*` with pseudo-tools, `ratio_approval`, `declassify`, checkpoints, branches, rewinds; the command rule for secret paths (floor-style parsing of command lines) | One engine test per built-in group; pseudo-tool rules apply |
| 17 | Engine host IIIb: context and tools | Imperium | `context.*` extras (pins, artefacts, chunks), every `tools.*` built-in including `browser_screenshot`, `eval.run_tests`; `tools.install_extension` as an agent-origin install; read-only MCP tools from the user's configuration, and the read-only command classifier (a conservative allowlist) | One engine test per built-in group; `tools.install_extension` asks on every install in every mode, with an allow rule present, in auto mode and after an earlier approval, is not covered by `ratio_approval`, leaves the extension withheld until desktop approval, and is refused in an unattended session; an unrecognised or compound command line (`cat a; rm b`, a redirect) is `drain`; a read-only MCP flag from a project's files is ignored |
| 18 | Harness switch and surfaces | Imperium | Registry and loading in the daemon; pinning by hash and re-selection; `[harness]` and `[ratio]` settings; `session.create` and `set_harness`; agent file and `spawn_agent` fields; turn payloads from automation; protocol methods and events with **redaction at the daemon boundary**: the per-session HMAC key, `[secret: <digest>]` substitution in every outgoing event and result, `session.subscribe` `secrets: true` and `declassify_conversation` only through the desktop app's single-use challenge and native dialog (never the CLI, never in unattended sessions, never to paired phones); labels on engine state (plan, aids' state, titles including auto-titles, authored source) journalled, carried and redacted; hooks; CLI | Protocol tests; a changed file does not take effect until re-selected; the model cannot name a package outside `harness.offered`; no labelled value leaves the daemon unredacted to a client that did not ask, never to a paired phone, never in an unattended session; the HMAC key never leaves the daemon; **an agent's command that runs the `imperium` CLI (or connects as any client) to declassify or to subscribe with `secrets: true` is refused**; a labelled plan or title is redacted in every client and phone view |
| 19 | Headless evaluation | Imperium | `--harness`, `--subagent-harness`, tape files with secret redaction and optional zstd compression, output schema v2. **Needs the eval-runs seam** | Headless runs on the scripted endpoint; tape record and replay through the CLI |
| 20 | Floor and plugin gates | Imperium | Safety floor on file-tool paths for harness folders and authored areas; plugin-with-harnesses withheld and hash-pinned; agent-file source restriction; `ratio.trusted_projects` | A write to a harness folder asks every time in every mode; an unapproved plugin's harnesses do not load; an update is withheld again |
| 21 | Authored and offered harnesses | Both | Ratio (the checker): the authored rules (no trust sites, untrusted parameters for `run_harness`, results forced untrusted), the not-offerable rule for harnesses with trusted parameters, closure hashes, `meta.author`. Imperium: `write_harness`, `run_harness` (deep-untrusted arguments for every source), authored areas and their qualified names, the contained tier with the pinned model and provider-side tools off, caller-tier approvals keyed by closure hash and scoped to authority, journal events | A contained harness cannot write, run commands, reach the network, use provider-side tools or see secrets; a route that cannot disable provider tools is refused; a new closure hash or a wider authority asks again; self-use never exceeds the caller |
| 22 | Security-relevant clients | Imperium | The desktop's approval dialogs (authored caller tier with the whole closure, diffs and summary, untrusted rendering; persistence; plugin-harness approval), the clients' handling of redacted values (the daemon side is stage 18), the labelled-conversation banner with its three recovery paths, and the **live harness view** (`harnesses.source`, `harness_site` subscription and throttling, replay stepping) | Client tests against recorded event streams: authored source never rendered as markdown or links; redacted values stay redacted; throttle tests |
| 23 | Built-in packages and parity | Both | Ratio: the packages' source in `std/`, embedded by the facade, and the examples as conformance programs. Imperium: the parity suite. The packages: `std:default`, `std:consul_escalation`, `std:plan_execute_verify`, `std:self_consistency`, `std:tdd_fix`; the examples as conformance programs; the **parity suite** as defined in chapter 08, run with the default configuration | The parity suite; Consul escalation scenarios (each kind of rejection, per task, within a turn; takeover continues the conversation; independent critic after takeover; plan critique before execution when `update_plan` is alone; a question reaches the dispatcher) |
| 24 | Security review and hardening | Both | One review across both repositories (the ownership table above says which side fixes what). The independent review (chapter 07's gate), **after** stages 13 to 23, so it covers the engine bindings, the gates, authored harnesses, the dialogs, the live view and redaction; fixes; limit tests; parser and checker robustness properties in normal CI, `cargo fuzz` on the nightly schedule; default limits set from measurements of the examples; `ratio.enabled` may default to true only after this stage | The review's regression tests, limit tests, robustness properties |
| 25 | Remaining clients | Imperium | The harness picker, Agents panel rows for harness agents, the authored list | Client tests against recorded event streams |
| 26 | Default switch | Imperium | After one release cycle of opt-in use with the parity suite green, `harness.select` defaults to `std:default` (the user's decision); the native loop stays selectable for one more release | The parity suite on every pull request |
| 27 (optional) | Resume by replay | Both | Ratio: resuming an entry from a tape, in six slices: S1 the format (`TAPE_VERSION` 10: write-ahead `issue`, `timer`, `sleep`, `resume`, `interrupted`, `honoured`, the `interrupted` outcome, and their `verify` rules), S2 the tape sink, S3 prefix verification and loading, S4 the resumed run, S5 interrupted calls, S6 the harness and conformance cases. S1 lands before 1.0 freezes `TAPE_VERSION` (the edge R-27/S1 → R-1.0). Imperium: the journal and restart wiring. After a daemon restart mid-turn, re-run the entry from the journal's tape to rebuild the interpreter state, then continue live | Restart tests: the resumed turn makes no duplicate tool calls. S1: a recorded version 10 tape has an `issue` before every approval, `declassify`, `session.ask`, count and operation entry; versions 8 and 9 still replay; hand-built joined tapes for the interrupted-call, cancelled-call, approval, time and deferred-decision scenarios verify as complete tapes, and the version 10 rules refuse what a resumed run never writes (`crates/ratio-eval/tests/resume_format.rs`) |
| 28 (pending the code-mode decision) | Harnesses from code mode | Imperium | Option B of chapter 08 if the user chooses it, after code mode's own security review | As specified with the decision |

**Stage L, `ratio lint`** is lettered, as stage C is, so it adds no number to the table. It is a
Ratio pull request series: a lint engine and the `W` diagnostic series ([Lint rules](#lint-rules)),
the `ratio lint` command, and `conformance/lint/`. It lands in groups (the engine and its first
rule, configuration and suppression, the style, usage and suspicious-pattern rules, the command
and its `--fix` write path, the boundary tests, and the dogfood run over `std/`); the rules that
need slice S, slice F or the language-ready notice follow them.

## The conformance suite

`conformance/` at the root of this repository holds `.ratio` files grouped by chapter (`syntax`, `names`, `types`,
`taint`, `secrecy`, `eval`, `data` (one file per built-in of `data`), `frames`, `replay`, `authored`, `examples`). Each
file starts with expectation lines:

```ratio
// expect: ok                                   (checks and runs; value printed as JSON)
// expect: value {"winner": "42", "agreement": 0.6}
// expect: check-ok                             (checks without a diagnostic)
// expect: check-error C0004 at 7:13            (a checker diagnostic and position; one line each)
// expect: check-warning C0031 at 4:7           (a checker warning)
// expect: runtime-error SchemaMismatch
// expect: steps 1042                           (the interpreter steps the run is charged, exactly)
// fixture: model replies.json                  (scripted model replies for this file)
```

An `eval` file runs its `fn main()` with no arguments, the default limits and no host (stage 6):
`ok` and `value` say it returns (`value` with its result as compact JSON, object keys in any
order), `runtime-error` names the kind it raises, and `steps` is the number of interpreter steps
it is charged, as chapter 07 ("Resource limits") counts them.

An `examples` file (stage 23) is a folder `conformance/examples/<NN-name>/` with its entry
`main.ratio`: header lines `// expect: check-ok` (or `check-error`/`check-warning` lines) and
`// source: <chapter file> <n>`, a blank line, then the program exactly as the `n`th `ratio`
block of that chapter prints it. An example named `std:<name>` is checked as that built-in
package, any other as a `user:` package; the facade's `tests/examples.rs` runs them and fails when
a file differs from its block or a block of chapter 09 (or `std:default` in chapter 08) has no
file.

The token reader's expectations (stage 1) are:

```ratio
// expect: lex-ok                               (read without a diagnostic)
// expect: lex-error L0004 at 2:7               (a lexical diagnostic and position; one line each, in order)
// tokens: kw:let ident:x = int:1 ;!            (the tokens, in the notation below; lines join)
// option: max_nesting 2                        (a reader limit: max_source_bytes, max_nesting,
//                                                 max_interpolation_depth or max_diagnostics)
```

The parser's expectations (stage 2), for a file without a `lex-` expectation:

```ratio
// expect: parse-ok                             (read and parsed without a diagnostic)
// expect: parse-error P0001 at 3:5             (a parse diagnostic and position; one line each, in order)
// tree: (module (item (fn f …)))               (the span-free tree dump; lines join)
```

`parse-ok` and `parse-error` take the same `option:` lines as the token reader. `tree:` is the
span-free dump of the parsed tree (`ratio_syntax::dump`, one line, notation in that module's
documentation); several `tree:` lines join with a space, and a file with `tree:` needs a
`parse-ok` or `parse-error` line. The diagnostics a `parse-` expectation lists are all of the
parse's, the token reader's included, in order.

The header is every line at the top of the file that starts with `//` and a space; each must be one of these
directives (a misspelt one fails the file), and the first other line starts the program. Line
numbers count the header. In the `tokens:` notation a keyword is `kw:let`, a contextual keyword
`ctx:task`, an identifier `ident:x`, literals `int:1`, `qty:1500`, `float:0.5`, `dur:500000us`
(microseconds), `money:500000u` (millionths of a dollar), strings `str[ text:"…" interp[ … ]interp
]str` (`str3[` for a long string, `raw:"…"` and `raw3:"…"` for raw ones, `spec:"…"` for a format
spec), `doc:"…"` a documentation comment, `{block`, `{record`, `{prompt`, `{enum` and `{match`
an opening brace and what it opens, `;!` an inserted semicolon, and other punctuation as written.

The lexical diagnostic codes (chapter 02 defines the rules, chapter 07 the limits):

| Code | Diagnostic |
| --- | --- |
| `L0001` | A character that starts no token (including `!` and `&`, and a `$` not starting an amount) |
| `L0002` | A string not closed before the end of its line (short strings) or of the source |
| `L0003` | An unknown or malformed escape, or a `\` at the end of a line |
| `L0004` | A carriage return not followed by a line feed, in code, a comment or a string |
| `L0005` | A lone `}` in string text |
| `L0006` | A line break inside an interpolation of a short string |
| `L0007` | An interpolation not closed before the end of the source |
| `L0008` | Letters after a number that are not a unit, or a misplaced `_` separator |
| `L0009` | A number outside its range (64-bit signed; a duration in microseconds; a finite float) |
| `L0010` | A quantity, duration or amount of money that cannot be exact |
| `L0011` | Interpolations nested deeper than the limit |
| `L0012` | Brackets, blocks and interpolations nested deeper than the limit; reading stops |
| `L0013` | A source larger than the limit; nothing is read |
| `L0014` | A closing delimiter that matches nothing, or an opening one never closed |
| `L0015` | More diagnostics than the limit (100); it marks where the next one was found, and reading stops |
| `L0016` | A `{`, `}` or line break in a format spec |

The parse diagnostic codes (chapter 02 defines the rules; the limit is chapter 07's):

| Code | Diagnostic |
| --- | --- |
| `P0001` | A token the grammar does not allow where it is (unexpected token) |
| `P0002` | Expressions, types and patterns nested deeper than `max_nesting`; parsing stops |
| `P0003` | A `{` the token reader read as one kind (rule 1) where the grammar needs another (wrong brace) |
| `P0004` | The left side of an assignment is not a place |
| `P0005` | A second comparison or range operator in a row (`a < b < c`, `0..1..2`) |
| `P0006` | Attributes, documentation or `pub` where they do not apply (misplaced modifier) |
| `P0007` | More parse diagnostics than the limit (100); it marks where the next one was found, and parsing stops |
| `P0008` | A block head whose `{` is on the next line (head split across lines) |
| `P0009` | A positional argument after a named one |
| `P0010` | Internal error: the parser could not run (no source triggers it; the module is empty) |
| `P0011` | A second `_` in one implicit closure (`f(_, _)`, `_ + _`; chapter 02, rule 12) |
| `P0012` | A `_` with nothing around it to make a closure of (`let f = _`, `xs \|> _`) |
| `P0013` | A `where` block holding something other than `let` statements |
| `P0014` | A misplaced `priority` clause: a second one on a section, or one after a prompt `if` or `for` (slice S; the number is provisional until the slice merges) |

The name diagnostic codes (stage 3; chapter 03 defines the rules, chapter 07 the limits; `N0020`
and `N0021` are warnings):

| Code | Diagnostic |
| --- | --- |
| `N0001` | An import path that is not a plain relative path to a `.ratio` file |
| `N0002` | An import path whose `..` leaves the package's source root |
| `N0003` | An import path that is, or passes through, a link |
| `N0004` | No file at an import path |
| `N0005` | No package by that name (a bare name looks in `std` and `user` only) |
| `N0006` | A malformed source-qualified name or version range |
| `N0007` | An import the trust rules refuse |
| `N0008` | A package whose `meta` version is missing or outside the import's range |
| `N0009` | An import cycle |
| `N0010` | A file or package over its size limit |
| `N0011` | More files, packages or registry calls, or a longer import chain, than the limits |
| `N0012` | A second definition of a name in a module |
| `N0013` | An import list naming something the module does not define |
| `N0014` | An import list naming an item that is not `pub` |
| `N0015` | Two paths of a package that differ only in letter case |
| `N0016` | A file the registry could not read, or that is not UTF-8 |
| `N0017` | An imported module with syntax errors |
| `N0018` | An import that binds no name (the file name is not an identifier); `as` is needed |
| `N0019` | `pub` on an import (imports are not re-exported) |
| `N0020` | Warning: a name that shadows a standard module |
| `N0021` | Warning: a name that shadows `trust`, `as_task` or `declassify` |

The checker's diagnostic codes (stages 4 and 5; chapters 02 and 03 define the rules, chapter 07
the limits; `C0031`, `C0032`, `C0039`, `C0053` and `C0063` are warnings):

| Code | Diagnostic |
| --- | --- |
| `C0001` | A name that is no local, item, import or prelude name; a type or module used as a value |
| `C0002` | A type name that resolves to no type |
| `C0003` | Type arguments that do not fit a type (the wrong number, or some on a type that takes none) |
| `C0004` | A value whose type is not a subtype of the type expected where it stands |
| `C0005` | No such field, module member or method |
| `C0006` | A record literal or pattern whose fields do not match the record type (missing, extra or repeated) |
| `C0007` | An unknown variant, or a variant literal whose fields do not match its payload |
| `C0008` | A bare variant name that several enums in scope define |
| `C0009` | A `match` that is not exhaustive (the message names a missing case) |
| `C0010` | A refutable pattern where an irrefutable one is needed (`let`, `for`, parameters) |
| `C0011` | A pattern that cannot match a value of its type |
| `C0012` | Arguments that do not fit the parameters (too many, too few, unknown or repeated names), or a `model.cascade` with neither `accept` nor `min_confidence` |
| `C0013` | A call of something that is not a function or harness |
| `C0014` | A type parameter or closure parameter whose type cannot be inferred |
| `C0015` | Type arguments that do not fit a function's type parameters or their bounds, including a built-in's per-kind result types and the operand record's bound (`formal`; draft 0.41 erratum) |
| `C0016` | An effect in a constant expression (`const`, `state`, a harness's configuration) |
| `C0017` | A constant whose value depends on itself |
| `C0018` | A type alias that refers to itself |
| `C0019` | An assignment to something that is not a `var`, or to a `var` a closure captured |
| `C0020` | Branches or elements with no common supertype |
| `C0021` | `return`, `break` or `continue` outside a function or loop, or `break` with a value outside `loop` |
| `C0022` | A type deeper than the limit, nesting or on-demand chains over the limit, or the check's work budget spent |
| `C0023` | A `match` too large to check for exhaustiveness within its bound |
| `C0024` | A harness without a return type |
| `C0025` | A call override (`with { … }`) on a call whose callee is not a harness |
| `C0026` | An operator applied to operands it does not take |
| `C0027` | A map key type that is not `Str`, `Untrusted<Str>`, `Int`, `Bool` or a unit-only enum |
| `C0028` | A tuple with more than eight elements |
| `C0029` | A member of another module that is not `pub` |
| `C0030` | A name declared twice (variant, field, parameter, type parameter) or bound twice in a pattern |
| `C0031` | Warning: a `let` that shadows an earlier binding (lint `shadowed_binding`) |
| `C0032` | Warning: a local binding that shadows a standard module |
| `C0033` | Type parameters on an enum a program declares (only functions and type aliases are generic) |
| `C0034` | A member of a standard module the checker has no signature for |
| `C0035` | Untrusted text, a `Brief` or an untrusted prompt where trusted text is required: an instruction position, a `task` section (a `Brief` only), any trusted type (a value that would fit but for its trust labels) |
| `C0036` | `trust`, `as_task` or `declassify` at a type that is or holds a type parameter, or a built-in that may only be called, used as a function value |
| `C0037` | A statically secret value (`Secret<T>`) where an unlabelled value is required, at a secrecy sink, or reaching a generic function that may reach a secrecy sink |
| `C0038` | A type that must be schema-able and is not, or a schema attribute that does not fit its field (including a `@pattern` outside the common regular-expression syntax) |
| `C0039` | Warning: a condition derived from model or tool output is the only guard on an effect that writes, runs a command, delegates, reaches the network or runs a model-chosen tool (lint `model_guard`) |
| `C0040` | `state.set`, `state.update` or `state.reset` inside a branch of `par`, `race`, `par_map`, `par_map_settled` or `par_fold`, or inside `par_fold`'s `step`, directly or through a function or harness called there |
| `C0041` | An effect in `model.stream`'s `until` (directly, or through a function or harness called there), or in its `on_text` other than `session.stream` and logging; or a callback whose effects cannot be checked (neither a closure written in place nor a named function, or one that calls a function value) |
| `C0042` | A `trust`, `as_task` or `declassify` site in an authored package, or in a module it imports (reported at the import that reaches it) |
| `C0043` | `@turn` on a harness of an authored package, a declared `context` other than `fresh`, `fork` or `none` on one that is not a `@task` entry, or `context.main()` in an authored package outside a `@task` entry's body |
| `C0044` | A `pub` harness of an authored package that is not an entry, with a parameter type that holds trusted text (`Str`, `UserText`, `Brief`, `TrustedPrompt`, or a type whose contents cannot be seen) anywhere: not runnable by models |
| `C0045` | `meta.harness::<H>` whose result type holds trusted text where the harness it loads may be authored (an `authored:` name, or a computed one) or the caller is an authored package |
| `C0046` | `system_append` outside a harness's declared configuration that sets `context: main` (an entry's own frame), or beside `system` in it |
| `C0047` | A `..` spread in a configuration record (a harness's declared `with { … }`, a call override `f(x) with { … }` or a `with { … } { … }` block) or in a record literal built as a `ToolSet` |
| `C0048` | `e?` where `e` is not a `Result` (on an option: `x ?? d` or `x.ok_or(err)?`; chapter 03, "Errors") |
| `C0049` | A chain block's bind whose source is not a `Result` or an option, or not of the first bind's kind; a chain block without a final value |
| `C0050` | A value of a chain block's kind dropped in it, or a `Result` chain's final value that is itself a `Result` |
| `C0051` | Warning: `x<-y` (a comparison) in a block nested in a `do` block, where it cannot bind |
| `C0052` | `list.comprehend` named in source (what comprehensions lower to), `model.prioritize_inline` named in source (no built-in: the unmarked include a section's `priority` clause lowers to), or `maybe.unwrap_or` used other than called |
| `C0053` | Warning: a trust site (`trust`, `as_task`, `declassify`) guarded only by conditions derived from model or tool output, such as a model's confidence (lint `model_guard`) |
| `C0054` | A `Quote` where nothing can check one: a type holding it in `json.decode`, a package's `state`, an entry's parameters or result (`@turn`, `@task`), or the value of `cached`, `memo` or `once`; a `Quote` spread with `..`; a generic function that may reach one of these at a type parameter, instantiated at a type holding a `Quote` (it reaches only through generic callers) |
| `C0056` | A `Verified` where nothing can check one: spread with `..`, a package's `state`, an entry's parameters or result, or the value of `cached`, `memo` or `once`, also through a generic function instantiated at a type holding one (slice X) |
| `C0055` | A `Quote` in the result type of a call with no evidence to check it against: `model.chat_as`, `think.steps` with `lower: single` written (or named as a function value); a generic function that may reach one at a type parameter, instantiated at a type holding a `Quote` |
| `C0057` | A `Computed` where nothing can check one: a type holding it in `json.decode`, a model reply's type, a package's `state`, an entry's parameters or result, or the value of `cached`, `memo` or `once`; a `Computed` spread with `..`; a generic function that may reach one of these at a type parameter, instantiated at a type holding a `Computed` (slice F). A harness with a `Computed` parameter is not offerable to `run_harness`: that is `ratio::offerable`'s report, not this code |
| `C0058` | A value a model or another agent stated (chapter 03, *Stated values*) as an input of a formal evaluation: an operand of `formal.eval` or `think.formalise`, the haystack of a `Quote` operand, an element of `consts`, the `object` of `formal.eval`, or `via`; a commitment key target (`commitments.propose`'s `target`, `commitments.read`'s `keys`), through `trust` too; an argument for a parameter that reaches one; a function with such a parameter named as a value |
| `C0059` | A `priority` clause on a section that is never trimmed (`system`, `instruct`, `task`, `format`, `steps`, `note`), or whose value is an integer literal, or a negated one (`-1`), outside 1 to 9 (slice S). The number is provisional until the slice merges |
| `C0060` | A `tool` declaration a model cannot be offered (chapter 06, `tools`, *Ratio tools*): not `pub`, an entry (`@turn`, `@task`), a parameter whose type holds trusted text, a `Secret` or a `Quote` or has no JSON form, a result with no JSON form or holding a `Secret`, a name (`ratio__<package>__<tool>`) over 64 bytes, a name another tool of the program has, a tool with an engine tool's name, a `tool` item named anywhere but an element of the list written as a `model.chat`'s or `model.loop`'s `tools`, or the bare name of a tool that a module of the import closure declares and that is not in scope |
| `C0061` | A malformed obligation or obligation attribute (chapter 07, *Obligations and invariants*): an unknown effect kind, a check that is no `Bool` `fn` or `harness` of the module, pinned arguments that are not positional names, field paths of one or literals, or whose count differs from the check's parameters, `dominates` naming no `@invariant` function, `pub` or attributes on the obligation, an `@invariant` that is not on a `fn` or `harness` or takes arguments, an `@exempt` that names no obligation's check |
| `C0062` | An effect site of an obligation's kinds that no gate of its check dominates (chapter 07), or a check written inside a `try` body |
| `C0063` | Warning, in a package with an obligation or an invariant: a gate (a `return`, `raise`, `break` or `continue`, a `tools.refuse`, a watched effect) decided by a constant, by a closure that captures one, or by a model call (lint `obligation_guard`) |
| `C0064` | A `canary` in a `meta` header that is not a plain, non-empty string (chapter 07); later also a package with an evolvable knob or a slot and no canary |
| `C0065` | In a file whose `meta` header says `dialect: lite`, a built-in outside the Lite table (chapter 02, *Dialects*), however it is named (by path, as a method, in a pipe or as a value); or a `dialect` value that is neither `lite` nor `full` |
| `C0066` | An effect class other than `model` (`effects: x`), or a `fn` or harness declared `effects: model` whose body makes an effect outside the class (chapter 03, *Effect classes*): directly, in a closure it writes, through a function, prompt or harness it uses, by calling a harness value, or by taking a parameter whose type holds a function or a harness |
| `C0067` | A duplicate tune name, an invalid tune range or default, or an evolvable tune in a protected dependency path |
| `C0068` | An invalid delegation slot or protocol contract |
| `C0069` | A `model.loop` whose `max_steps` is `none`, or may be, with neither a `guard` nor a `budget` of `tokens`, `cost`, `wall`, `model_calls` or `tool_calls` on a frame written around it (chapter 06, `model`) |
| `C0070` | A section policy (`context { … }`, the configuration field `sections`) that is not a `@turn` or `@task` entry's own with `context: main`, leaves out `manifest` or `turn`, names a section twice, caps the memories below 0, or takes an order that is not its own sections (chapter 04, *Section policies*) |
| `C0071` | The `nudge` of `model.generate_watched` that is not a string literal without interpolation or a `const`, or the built-in named as a value (chapter 05, *The loop watch*) |
| `C0072` | A scripting built-in of the testing host (`eval.script_model`, `eval.script_tool`, `eval.script_agent`, `eval.agent_calls`) named outside a `test` block (chapter 06, `eval`, *Scripting the host in tests*) |

The lint diagnostic codes (stage L, `ratio lint`; the rules are under [Lint rules](#lint-rules)).
Lint adds only `W` codes. A `W` finding never changes what `ratio check` accepts, and the checker
never reads one. Codes are stable and are never repurposed. A retired rule remains in the registry
as retired and silent, so its code stays reserved and produces no findings.

| Code | Lint name | Default | Diagnostic |
| --- | --- | --- | --- |
| `W0001` | `naming_case` | info | An identifier that does not follow chapter 02's naming convention |
| `W0002` | `missing_doc` | info | A `pub` harness, function, type, enum or prompt with no `///` |
| `W0003` | `needless_return` | warn | `return e` as the last statement of a function or harness body |
| `W0004` | `bool_literal_compare` | warn | `x == true`, `x != false`, `x == false` or `x != true` on a `Bool` |
| `W0005` | `deep_nesting` | info | Blocks nested deeper than the option `max_depth` (default 6) |
| `W0006` | `redundant_else` | info | An `else` after a branch that always returns, breaks, continues or raises |
| `W0010` | `unused_import` | warn | An import whose name (or each selected name) is never used; a method call `x.f()` or a stage `\|> .f()` uses `f` |
| `W0011` | `unused_binding` | warn | A `let`, `var` or pattern variable that is never read; `_`-prefixed names are exempt |
| `W0012` | `unused_param` | info | A parameter of a private function that is never read |
| `W0013` | `unused_item` | warn | A private function, constant, type, enum or prompt that is never named (a method call `x.f()` or a stage `\|> .f()` names `f`); `_`-prefixed names are exempt |
| `W0014` | `var_never_assigned` | info | A `var` that is never assigned after its declaration |
| `W0101` | `unreachable_code` | warn | A statement after `return`, `break`, `continue` or `raise` |
| `W0102` | `constant_condition` | warn | `if true`, `if false`, `while false`, a `match` on a literal |
| `W0103` | `identical_branches` | warn | Both branches of an `if` are the same text; `a == a`, `a and a` on a plain name, except `a == a` and `a != a` on a `Float` or `Float?` (the `NaN` test, chapter 02) |
| `W0105` | `empty_catch` | warn | A `catch` whose handler is an empty block `{}` |
| `W0107` | `unbounded_loop` | warn | A `loop` with no `break`, `return`, `raise` or `?` in it |
| `W0109` | `respawn_unfinished` | warn | `agents.spawn` or a delegation, where a report's `unfinished` holds, of the brief that report's task was started with |
| `W0110` | `turn_not_appended` | warn | A `@turn` or `@task` entry with `context: main` that never calls `context.append_turn` or `context.append_task`, directly or in a function of its file |
| `W0201` | `model_stated_gate` | warn | a model-stated value decides an acceptance gate |
| `W0202` | `trust_reason_trivial` | warn | `trust`, `as_task` or `declassify` whose `because:` is a literal under 8 characters, or repeats another site's literal |
| `W0203` | `unpinned_import` | info | A `plugin:` or `user:` import with no version range |
| `W0901` | `unused_suppression` | warn | An `@allow(lint)` argument that silenced nothing; not reported in a file whose work budget ran out |
| `W0902` | `too_many_findings` | info | The per-file finding cap was reached; later findings are dropped |
| `W0903` | `budget_spent` | warn | Some lint checks for the file were incomplete |

Registered later in stage L, and not yet in this table: `W0104`, `W0106` and `W0108`.

A single test runner runs every file with the scripted host. In stages 1 and 2 it is the syntax
crate's runner, `crates/ratio-syntax/tests/conformance.rs`, which understands `lex-ok`,
`lex-error`, `tokens:`, `parse-ok`, `parse-error`, `tree:` and `option:` lines and skips the later
stages' expectations; every `L` code has at least one `lex-error` file and every `P` code at least
one `parse-error` file. From stage 3, `conformance/names/` holds **worlds**: one folder per world,
then one per source root (`std/`, `user/`, `project/`, `plugin/<plugin>/`, `authored/session/`,
`authored/env/`), then one per package with its entry file `main.ratio`. The names runner,
`crates/ratio-names/tests/conformance.rs`, loads the one entry file of each world that says
`// expect: resolve-ok`, or lists `// expect: resolve-error N0007 at 3:8 [in <file>]` and
`// expect: resolve-warning …` lines (all of the load's diagnostics, in any order); the syntax
runner treats these as later-stage expectations. Every `N` code has a world, except those only a
host or a limit can trigger (`N0003`, `N0010`, `N0011`, `N0016`), which the crate's tests cover.
From stage 4, the types runner, `crates/ratio-check/tests/conformance.rs`, checks
`conformance/types/`: each file is a package of one file, and each folder a package whose
`main.ratio` imports the others by path. The entry says `// expect: check-ok`, or lists
`// expect: check-error C0004 at 7:13 [in <file>]` and `// expect: check-warning …` lines (all of
the checker's diagnostics, in any order); the package must load cleanly. From stage 5 the same
runner also checks `conformance/taint/`: one refused program per sink, one accepted program per
allowed flow, trust sites, static secrets, schema-ability and the guarded-effect lint. Every `C`
code has at least one file in the two directories.
From slice T, `ratio test <path>` (the CLI over `ratio::test::run`; `--filter`, `--update-golden`,
`--json`, `--keep-tapes`, `--strict-script`, `--jobs`, `--with <path>` (repeatable: other packages registered
beside the one under test so its imports resolve; they are checked, a check error in one blocks the
run, their tests do not run; one named like the target or an earlier one is registered as `<name>_2`; refused with an embedded `--std` name; a folder named like an
embedded built-in package overlays it), and `--std` with a folder or an embedded
package's name; exit 0 when every selected test passed, 1 when one did not or the package has
check errors, 2 for a usage error or an unreadable path) runs `conformance/tests/`: each file or
folder is a package whose header says `// expect: test-pass <n>` and one
`// expect: test-fail "<name>" <kind>` line per test that does not pass (`<kind>` an `ErrorKind`
name, or `expectation`, `golden`, `script` or `nondeterministic`), or lists the `check-error`
lines that keep its tests from running; the report is the same for `--jobs 1` and `--jobs 4`.
`ratio eval <suite.json>` (slices T and E, over `ratio::suite`; `--harness`, `--host scripted`,
`--replay <dir>`, `--keep-tapes <dir>`, `--baseline <report>`, `--json`, `--no-wall`; exit 0 when
the suite ran, 1 when a package or scorer has errors or a baseline does not compare, 2 for a usage
error or an unreadable file) runs `conformance/suites/`: each folder is a package under test
with its `evals/`, or a scorer, or a set of suite files run with `--harness`, and each suite that
has an `expected.json` (or `<name>.expected.json`) gives that report byte for byte, wall times
left out. The corpus holds a scripted suite of three tasks over a separate scorer package and its
comparison with a baseline of one regressed task; a `@task` entry scored by `"self"` with an error
run and a secret reply; a scorer that calls `model.judge`; a labelled reply refused before the
scorer; scorers whose score is above 1, below 0 or `NaN`; and a scorer given the kind a raised run
failed with, payload included. The CLI tests (`crates/ratio-cli/tests/cli.rs`) also run every refusal of a baseline that does not compare (task set, scorer,
scorer hash, runs, `pass_at`, limits, budget), the same report twice and its comparison with
itself, a replay under a changed prompt, and a scorer inside the package under test. Live
scoring is the engine's (chapter 08, *Running a suite live*): a host that builds `RunResult`s
formats nothing itself.
From stage L, `ratio lint` runs `conformance/lint/` (the lint runner,
`crates/ratio-lint/tests/conformance.rs`; the header lines are described under
[Lint rules](#lint-rules)); the syntax runner treats these as later-stage expectations.
`conformance/spec-map.txt` names the chapters each directory tests (above). Three coverage checks
keep the suite honest:

- `builtins.txt` (generated from chapter 06, above) lists every built-in. The
  runner fails if a listed built-in has no conformance file using it, or if the interpreter
  registers a built-in the list does not have, or if a registered signature differs from the
  listed one.
- **The effect rule check.** For every built-in whose Needs column is not `pure`, the runner
  derives its declared return type and fails if any string position in it is trusted, unless the
  specification marks that position as an engine-generated identifier (chapter 03). This catches a
  built-in that returns model- or tool-written text as `Str`.
- Every diagnostic code the checker can emit has at least one `check-error` file.
- **Secrecy invariants.** Property tests over random sequences of appends, tool results, model
  replies, `clear_stale`, compactions, rollbacks, forks and branches check that no unlabelled
  message follows a labelled message it was produced after, that labelled engine state (plan,
  aids' state, title, authored source) stays labelled through forks, branches, kept-context blocks
  and compaction, and that re-injecting it labels the receiving conversation.

## Lint rules

`ratio lint` (stage L) is advice. `ratio check` decides what may load and run; lint never changes
what `check` accepts or prints, and no host consults a `W` finding to load, pin or approve a
package. The test for where a rule lives: if breaking it makes a program unsafe or ill-typed it is
a `C` code; if a careful author could write it on purpose it is a lint.

**Order.** `ratio lint` runs the check front end first and prints its diagnostics unchanged. A
package with any `P`, `N` or `C` error gets nothing more from lint and exits with `check`'s status.
Otherwise lint runs its rules over every module of the named package (not the packages it
imports).

**Model-stated acceptance gates (`model_stated_gate`, `W0201`).** Warn when a value whose
provenance says a model stated it decides an acceptance gate. Recognize only direct resolved calls
to `model.cascade`, `think.check`, `model.verify_example`, `think.refine`, `think.until` and
`think.best_of`, including their equivalent pipe forms. The gate argument is respectively the
accept result, `Check.run` result, `Stop.until` result, or the actual score callback result compared
with `good_enough`. For `think.best_of`, the sample count and other named counters are not that
score. Also recognize a returned verdict record from a function or harness when it has a `Bool`
field named `ok`, `pass`, `passed` or `accepted`. The lint follows local record aliases and spreads
it can trace. A public suite scorer's direct read of its `RunRecord.ok` parameter is also a gate.
For control flow, recognize a stated condition or selector that chooses between variants of the
same resolved enum. The recognized outcomes are accept or accepted, and retry or escalate. The lint
does not perform arbitrary symbolic execution. If provenance analysis of a gate callback exhausts
its budget, W0201 omits findings it cannot establish. Independent W0201 findings already
established remain. Model-stated provenance is independent of `Derived`/`Untrusted` flow.
Computed-only and non-stated values are silent, but a model-authored mixed tiebreaker can still
warn. `@allow(model_stated_gate)` and `@allow(model_guard)` on the enclosing item silence this rule.
Deduplicate an identical `C0039` or `C0053` guard span, and emit the same W0201 site only once per
module. Distinct sites remain separate findings.

**Names and levels.** Each rule has a code in the `W` series and a snake_case lint name, which is
the key in configuration and the argument of `@allow`. A rule is at one level: `allow` (off),
`info`, `warn` or `deny`; the registry gives each rule's default. Only `deny` makes the exit status
1; `info` does not count toward `--max-warnings`. The checker warnings that carry a lint name
(`shadowed_binding`, `C0031`; `model_guard`, `C0039` and `C0053`; `obligation_guard`, `C0063`) are configurable in
`ratio lint` too: at the configured level lint's line replaces the checker's (one line per
finding), `deny` prints it as an error, and `allow` hides it in lint's output only. `ratio check`
always prints its warning.

**Suppression.** `@allow(lint_name)` on the enclosing item silences that lint inside the item and
nothing else; it cannot silence a `C` error. Lint names and tool names share the `@allow`
namespace; an argument that is no known lint name is a tool name. Adding or removing an `@allow`
changes the package's IR hash. A name in `@allow` that silenced nothing is `W0901`. A command-line
level (`--allow`, `--warn`, `--deny`) beats `@allow`, with one exception for now: the checker
itself honours `@allow(model_guard)` and reports nothing for the site, so `--deny model_guard` (or
`--warn`) cannot bring such a site back until the checker exposes its guarded sites to lint (part
two, below).

**Configuration.** `ratio-lint.json` at the package root (found only there) holds `version` (1),
`levels` (lint name to level), `paths` (a list of `glob` and `levels`, later wins; the glob language
is `*`, `**` and `?`, matched against the module's path in the package) and `options` (`deep_nesting`
takes `max_depth`). Unknown or duplicate keys, unknown lint names, a file over 64 KiB or nested
deeper than 8 are refused (exit status 2). Precedence, highest first: the command line, `@allow` on
the item, per-path configuration, package configuration, the registry default. The configuration
can only change lint levels, so a package can silence its own warnings; the summary counts what was
silenced and `--no-config` shows everything.

**Fixes.** A finding may carry a fix: a set of text edits and an applicability. `safe` means
meaning-preserving and re-checks clean in memory; `suggested` is shown and applied only with
`--fix-suggested`. A `safe` fix may change the IR hash (removing an import or editing `@allow`
does), so `--fix` reports every file whose hash changed: an approval pinned to a hash must be
renewed. `--fix` needs a clean `check`, writes only the named package's files and never touches a
`std:` package. It works in rounds in memory: it applies the fixes that do not overlap, re-checks
and re-lints the whole package, and repeats until no fix applies (at most 8 rounds), so one run
reaches the result a second run would (`return x == true` becomes `x`). If fixes still apply after
the eighth round, it writes what it has and says on standard error that the result is not a
fixed point. If a fixed text would not
parse or the package would not re-check, it abandons the whole package: no file of it is written.
Otherwise it writes every changed file or none: each must still be a plain file holding the text
that was read, every new text is written to a synced temp file beside its file, with the file's
permissions, before any is renamed into place. Each file is read once more just before its rename;
if it changed since the check, or a rename fails, nothing more is renamed and the files already
replaced get their old text back, so a concurrent edit is never overwritten.
`--dry-run` prints the changes as a diff and writes nothing; with `--json` the diff goes to
standard error, so standard output stays JSON lines.

**Command line.**

```text
ratio lint [--json] [--std] [--config <file> | --no-config]
           [--allow <name|code>]... [--warn <name|code>]... [--deny <name|code>]...
           [--max-warnings <n>] [--fix [--dry-run] [--fix-suggested]] <path>...
ratio lint --list [--json]
ratio lint --explain <name|code>
```

Exit status: 0 when there is no check error, no `deny` finding and the warnings are within
`--max-warnings`; 1 for a check error, a `deny` finding, `--max-warnings` exceeded or a fix
abandoned; 2 for a usage error, a bad configuration, an unreadable path or an unknown name given to
`--explain`.

**Limits.** Lint is linear in the syntax tree. Each file has a work budget (`W0903` when spent, never a panic), a cap of 1000 findings (`W0902`), and the configuration is capped at 64 KiB. When callback provenance analysis exhausts its budget, the affected gate's W0201 result is unknown and omitted. Findings already established for independent gates remain in the output.

**Conformance.** `conformance/lint/<group>/` holds one-file packages and folders as `types/`
does. A file's header lists its findings: `// expect: lint-ok`, `// expect: lint W0004 at 7:13`
(one line per finding; an optional `level deny` words), `// expect: lint-fix W0004 -> name.fixed.ratio`,
`// expect: lint-blocked C0004` (the package has this check error; lint says nothing more),
`// config: {json}`, `// flags: --deny missing_doc`, `// only: W0004 W0010` (compare the findings
of these codes only) and `// near-miss: W0004` (the file must not fire these codes; with
`lint-ok` it is that rule's near miss). Every registered `W` code has at least one file that fires
it and one near miss that must not.

**Part two.** Stage L's first pull request leaves these to the second: the fix of `W0006`; the
`suggested` fixes of `W0001`, `W0011` and `W0014` (until then `--fix-suggested` has nothing of
theirs to apply); `W0901` for a `ratio-lint.json` entry that silenced nothing; and the checker's
guarded-site facts that let `--deny model_guard` re-emit a site under `@allow(model_guard)`.

## Testing principles

- **CI is the gate.** Unit, property and conformance tests run in this repository's CI on Linux
  and Windows. Engine, parity and client tests run in Imperium's CI. Nothing needs a local model,
  a GPU or a network; a local `cargo test` here is an ordinary build.
- **A fake model, never a real one.** The scripted host (in this repository) and the scripted
  OpenAI-compatible endpoint (for engine tests) answer from fixtures; they also check the
  requests they receive, so a test fails when a prompt or schema changes unexpectedly.
- **Twins of existing tests.** Every permission path the native loop is tested on gets a Ratio
  twin, so attenuation and dispatch cannot drift from the engine.
- **Determinism is tested, not assumed.** Replay and completion-order properties run on every
  pull request, including replay of one fixed tape under randomly permuted resolution orders.

## Rollout

1. Stages 1 to 12 land here, released as `ratio-lang` versions that nothing in Imperium selects
   yet (`ratio.enabled = false`, no switch).
2. Stages 13 to 23 make Ratio selectable in headless runs and, with `ratio.enabled = true`, in
   sessions; documentation marks it experimental. Stage 23 ships the built-in packages, so the Consul escalation
   workflow becomes usable by selecting `std:consul_escalation`.
3. Stage 24's review decides whether `ratio.enabled` defaults to true.
4. Stage 26 switches the default harness to `std:default` after a release cycle of parity.

Rollback at any point: set `ratio.enabled = false`; sessions using a package fall back to
`native` at their next turn with a notice.

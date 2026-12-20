# R-HL/S1: `tool` declarations (design record)

Status: implemented in spec draft 0.50, `HOST_API_VERSION` 7. Date: 2026-12-20. The design is
S1 of the harness-language programme (Imperium-Research `docs/ratio/design/harness-language.md`);
the normative text is chapter 06, `tools`, *Ratio tools*.

## Decision

A Ratio tool is a harness declared with the contextual keyword `tool`: a `pub`, non-entry
harness that a model calls as a tool named `ratio__<package>__<tool>`. It is a specialisation of
`run_harness`'s path and inherits every rule of it, so the permission system is unchanged: the
engine sees only the tools the Ratio tool itself calls, under the frame it runs in.

| Question | Choice | Why |
| --- | --- | --- |
| Syntax | `tool` contextual at an item's head, parsed as a harness with a flag | No new reserved word (`tool` stays a name everywhere else); every harness rule applies unchanged |
| Static rules | `C0060`: `pub`, not an entry, `run_harness`'s parameter rules, a result with a JSON form and no secret, a name of at most 64 bytes unique in the program | A model's arguments are untrusted; a call must name one tool |
| Versioning | `(tool "<name>" "<description>")` in the canonical IR, an additive kind | A changed tool is a new IR and closure hash, so a new, separately approved version; no existing hash changes, no `IR_VERSION` bump |
| Offering | A `tools` entry naming the tool's qualified name (the checker writes it for a bare `tool` item) | Ratio tools are never offered implicitly; `tools: none` offers none |
| Collisions | The engine's name wins: an exact name in the frame's tool set, or a pattern of `tools` covering it within the frame | Decided by the interpreter from what it already knows, so no host round trip and no tape change |
| Routing | Only to tools the last `model.chat` on that conversation offered | A model cannot reach a tool the program did not offer it |
| Execution | A child frame of the dispatching frame, attenuated like any harness call | Attenuation only: a tool can never do more than its caller |
| Results | `ok` with text or JSON; catchable errors `denied` or `failed`; budgets pass through | Data-framed tool results, `Untrusted<Str>` to the program; the depth limit bounds recursion |
| Host seam | `ChatRequest::ratio_tools`, `Host::offers_ratio_tools`, a dispatch's `answered` | The host appends the routed results with the others and runs none of them; a host that cannot is refused at load |
| Replay | The offer is in the chat's request digest, `answered` in the dispatch's, both only when present | A replay re-runs each tool and must reach the same results; earlier tapes keep their digests |

## Rejected

- **A reserved keyword `tool`.** It would break programs that use the name.
- **Host-decided collisions reported back in the reply.** It needs a tape format change for a
  case the interpreter can decide itself.
- **Routing by name alone.** A model could then call any tool of the program, offered or not.

## Not in this node

The host side (sending the specs, the approval UI showing a tool's `harnesses.check` summary
keyed by closure hash, `HarnessInfo::tool`) is HL-AI/S1 in Imperium-AI, which pins this revision.

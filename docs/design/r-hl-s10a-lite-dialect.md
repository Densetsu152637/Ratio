# R-HL/S10A: the Lite dialect (design record)

Status: implemented in spec draft 0.52. Date: 2026-12-20. S10a of the harness-language programme
(Imperium-Research `docs/ratio/design/harness-language.md`); the normative text is chapter 02,
*Dialects*. The experiment (RS10A-L4: Qwen3.5-9B writes 20 small harnesses with the full spec
excerpt, the Lite reference, and the Lite reference plus a grammar) is not part of this change; the
outcome line of the node records it when it is run.

## Decision

`meta { dialect: lite }` makes the checker refuse every built-in outside a 40-entry table
(`ratio_check::dialect::LITE_BUILTINS`) with `C0065`. Nothing else differs at check time, so Lite is a strict
subset and not a fork; at run time the engine also cuts every Lite frame's tools to the four read
tools.

| Question | Choice | Why |
| --- | --- | --- |
| Where the dialect lives | A field of the file's `meta` header, read by the checker | The header was a free record nothing read: no grammar change, and a file carries its own dialect |
| What it can change | What the checker refuses, and the tools of a Lite frame at run time; the flag is on the lowered module, outside the canonical form | The same file without the field has the same IR and closure hashes and runs the same, except that a Lite frame's tools are cut to the read tools (a test runs both and compares hash, steps and value) |
| Authority | Unchanged: it can only remove names, and the frame's attenuation is what bounds a harness | A dialect that added anything would widen; this one cannot |
| Where it is enforced | At the three places a program writes a built-in's name: a path call, a method call, a name used as a value (and a std constant) | One rule for `text.upper(s)`, `s.upper()` and `list.map(xs, text.upper)`; a built-in the checker writes itself (a comprehension, an interpolation, `?`) is not refused |
| Scope | The file's own header and the names that file writes; an import is checked under its own header | A Lite file may call a full file's function: the callee's authority is the frame's, not the dialect's |
| The table | Models' own loop and structured generation, the frame's own conversation (`context.current`, `context.append_user`), the five read tools, nine `text`, twelve `list`, two `think`, two `eval`, four checks | Enough for a small harness that reads files and answers; no write, command, network, delegation, state, trust site, concurrency or session reach |
| Reference | `ratio doc --dialect lite`, generated from `LITE_BUILTINS` and the checker's own signature tables (about 650 tokens) | It cannot drift: a signature or an entry changes the text, and a test holds it under 2,000 tokens (one per four bytes) |
| Diagnostic | One new code `C0065`, also for a `dialect` value that is neither `lite` nor `full` | A refusal names the built-in and says what Lite admits |

| Tool names | In `ToolName`/`ToolSet` positions only `read_file`, `list_dir`, `glob`, `grep`; no pattern; no `tool` item (declaring or naming) | Review F1: a tool set is a second namespace beside the built-ins, and a model-written file must not offer write, command, network or MCP tools |
| Frame configuration | `context` is `fresh`/`none`, `sees` empty | Review F2: `context: main` would make `context.current()` the main conversation |
| Duplicate field | A second `dialect` is `C0065` | Review F3: order must not decide the dialect |
| Token rule (RS10A-L2) | One token per four bytes, rounded up (the engine's fallback rate), about 650 for the reference | Named in the node outcome so "the project tokenizer" is not read as a model tokenizer |

| Inherited, passed and imported tool sets | The engine intersects every Lite frame (harness, entry, block) with the four read tools after attenuation; the checker refuses `model.loop` without `tools` and a tool-set item of a full module as early diagnostics | Reviews D1, D4, E1, E2: the checker alone kept leaking (a `with` that writes no `tools`, a set through a parameter). The dialect is a `lite` flag on the IR module, outside the canonical form and every hash; `attenuate`'s one caller (`FrameStack::open`) applies the meet. A Lite `fn` is not a frame and runs under its caller's frame |

## Rejected

- **A separate grammar or a different file extension.** It would split the ecosystem; a header field
  keeps one language and one parser.
- **Refusing syntax (closures, `par`-like constructs) as well.** The sugar lowers to built-ins the
  author did not write; refusing it would punish idiom without removing any authority.
- **A per-call allowlist in the model's tool.** The table is checked statically, before any run.

## Coordination

R-HL/R6 (the obligations checker) takes `C0061` to `C0064` and spec draft 0.51; this change takes
`C0065` and draft 0.52, so the two merge by taking both entries in the code table, the README
version line and the draft notes.

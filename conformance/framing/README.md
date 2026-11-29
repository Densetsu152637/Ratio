# Framing vectors

The shared prompt framing vectors of chapter 05 (stage 12): inputs and the expected rendered
text for every framing rule. Ratio's test (`crates/ratio-eval/tests/framing.rs`) runs them
against `ratio_eval::prompt::framing` and `ratio_eval::prompt::render_plain`; Imperium runs them
against the engine's own framing helpers (stage 13), so the native loop and Ratio frame text
identically.

`vectors.jsonl` holds one JSON object per line, with `name`, `rule` (the rule it pins, in
words), `kind`, the inputs, and `expect`:

| `kind` | Inputs | `expect` |
| --- | --- | --- |
| `defuse` | `text`, optional `own` (the block's own tag) | the defused text |
| `label` | `label` | the cleaned label (in a `data` block) |
| `data` | `label`, `text` | the framed `data` block |
| `task` | `text` | another agent's framed `task` block |
| `render` | `sections`: objects of one key each (`system`, `instruct`, `task`, `brief`, `data` with `label`, `example` `[input, output]`, `steps` `[…]`, `note`, `format`, `context` `[role, text]`) | `{ system, messages: [{ role, text }] }` |

The rules, as the vectors pin them (the lists are `ratio_ir::prompts`'s, and the `framing`
digest in the IR hash covers them):

- Defusing inserts `\` right after an opener that could start a tag or a marker, and changes
  nothing else. The tag openers are `<`, `＜` (U+FF1C) and `﹤` (U+FE64); the bracket opener is
  `[`.
- After a tag opener, zero-width characters (U+200B, U+200C, U+200D, U+2060, U+FEFF) are
  skipped; a role bar `|` or `｜` (U+FF5C) then defuses it (`<|im_start|>`, `<｜User｜>`).
- Otherwise zero-width characters and one slash (`/` or `／`, U+FF0F) are skipped, then
  whitespace and zero-width characters; more than 16 of these defuse the opener whatever
  follows.
- Then the name: the longest run of ASCII letters, digits and `_`, zero-width characters
  inside it skipped. A tag opener is defused when the name, or its part before its first
  zero-width character, is (ASCII case-insensitively) a harness tag (`assistant`, `context`,
  `data`, `example`, `format`, `image`, `instruct`, `instructions`, `note`, `steps`, `system`,
  `task`, `tool`, `tool_call`, `tool_result`, `untrusted`, `user`), a chat-template marker
  (`s`, `sys`, `start_of_turn`, `end_of_turn`, `think`) or the block's own tag; a bracket
  opener when it is `inst`.
- A label loses its control characters and `"` quotes, is cut at 200 characters, then defused.
- A `data` block is the data line, `<data label="…">`, the defused text and `</data>`; another
  agent's `task` is the task line, `<task from="agent">`, the defused text and `</task>`.
- `system` sections join with blank lines in the system message; the other sections render in
  written order into the final user message, joined with blank lines; `context` messages come
  before it, and a transcript's system message becomes a prior user turn holding it framed as
  data.

The file is generated, with the expected texts computed by an implementation of the rules
separate from Ratio's; regenerate it when a rule changes, in the same pull request as the
specification and the code.

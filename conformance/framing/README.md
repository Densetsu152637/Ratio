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

The rules, as the vectors pin them:

- An opening or closing tag of a name in `HARNESS_TAGS`, or of the block's own tag, is defused
  (`<name` becomes `<\name`, `</name` becomes `<\/name`), ASCII case-insensitively, when the
  name is followed by anything but a letter, digit or `_`, or by the end of the text.
- A chat-template marker `<|` becomes `<\|`.
- A label loses its control characters and `"` quotes, is cut at 200 characters, then defused.
- A `data` block is the data line, `<data label="…">`, the defused text and `</data>`; another
  agent's `task` is the task line, `<task from="agent">`, the defused text and `</task>`.
- `system` sections join with blank lines in the system message; the other sections render in
  written order into the final user message, joined with blank lines; `context` messages come
  before it.

The file is generated, with the expected texts computed by an implementation of the rules
separate from Ratio's; regenerate it when a rule changes, in the same pull request as the
specification and the code.

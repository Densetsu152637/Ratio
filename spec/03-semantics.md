# 03 Semantics

## Values

| Kind | Types | Notes |
| --- | --- | --- |
| Unit | `()` | The value of statements and of blocks ending in one |
| Scalars | `Bool`, `Int`, `Float`, `Duration`, `Money` | `Int` is 64-bit signed, overflow raises `Invalid`; `Duration` is whole microseconds (a literal is a whole number of its unit, converted to microseconds and range-checked there, chapter 02); `Money` is exact to 1e-6 USD |
| Text | `Str`, `UserText`, `Brief`, `Untrusted<Str>` | Unicode scalar values; indexes and lengths count characters, not bytes. `UserText` and `Brief` are text with a known origin (below) |
| Images | `Image` | Opaque `{ mime, width, height }` plus bytes from accepted attachments and browser screenshots; always untrusted. Only PNG and JPEG image values are accepted, with at most 4 MiB of bytes, 4,096 pixels on either side, and 8,388,608 pixels total. Programs can pass images to typed prompt/model operations but cannot inspect or construct pixel bytes or encode them through generic JSON. |
| Options | `T?` | `none` or a `T`; `T??` is `T?` |
| Lists | `[T]` | Persistent vectors; indexing out of range raises `Invalid` (use `list.get` for `T?`) |
| Tuples | `(A, B, …)` | Fixed arity, at most 8 |
| Records | `{ a: A, b?: B }` | Structural; a field declared with `?` may be absent, and reads as `B?` |
| Maps | `Map<K, V>` | Ordered by key; persistent, with O(log n) lookup, update and removal (chapter 06, `data`); `K` is `Str`, `Untrusted<Str>`, `Int`, `Bool` or a unit-only enum. Where a `Map<Str, V>` is expected, a record literal (`{ attempt: "2" }`) builds one |
| Enums | `enum E { A, B { x: Int } }` | Nominal tagged unions; variant payloads are records |
| Functions | `fn(A, B) -> C` | Named functions and closures; harnesses are functions of a special kind (chapter 04) |
| Prompts | `Prompt`, `TrustedPrompt` | Built from sections (chapter 05); `TrustedPrompt` holds trusted text only |
| Dynamic | `Json` | Any JSON value; must be decoded through a schema before typed use |
| Handles | `Conversation`, `Task<T>`, `Process`, `Scratchpad`, `Mark`, `Pin`, `Artefact`, `Checkpoint` | References to things the engine owns; see below |

All values are **immutable**. "Updating" a record makes a new one (`{ ..r, x: 1 }`); `list.push`
returns a new list. Persistent structures make this cheap; chapter 06 (`data`) gives the complexities they must have.

**Handles** are the only references. A handle names something the engine owns and keeps (a
conversation, a subagent task, a background process, a stored artefact). Operations on a handle
are effects. A handle cannot be put in `state` or a cache, encoded to JSON, or returned from a
harness to a caller in a different frame, except `Task<T>` and `Artefact` (which the engine tracks
per session) and `Conversation`, which crosses frames only as a `Transcript` snapshot value.

## Types

### Decision R5: static types with local inference and one dynamic escape

Every binding, parameter, field and return has a type known before the program runs. Function
and harness signatures are written out; local `let` and `var` bindings and closure parameters are
inferred (bidirectional checking: the expected type flows into closures and literals). Generic
type parameters are allowed on functions and type aliases; harnesses are monomorphic, because a
harness signature is a contract recorded in the registry and used to derive schemas. Enums a
program declares are not generic; only built-in enums (`Result<T>`, `Fold<A>`, chapter 06) may
be generic.

Records are structural: two record types with the same fields are the same type. A record value
must have exactly the declared fields (no width subtyping), and a required field may stand
where the same field is declared optional; spread against a declared record type takes only the
fields it declares, so it builds narrower records explicitly. Enums are nominal. `Quote` (below)
is an opaque built-in: it has its own type digest, its fields are read-only, it cannot be built
by a literal, a spread or a conversion, and it is never equal in type to a record with the same
fields; the record rule above does not apply to it.

**Subtyping** is deliberately small:

- `T` is a subtype of `T?`.
- `Never`, the type of `raise`, `return`, `break` and `continue`, is a subtype of every type, so
  `else { raise … }` fits any branch type.
- `T` is a subtype of `Untrusted<T>` (trusted data may always be treated as untrusted).
- `UserText` is a subtype of `Str`; `Str` is a subtype of `Brief`; `Brief` is a subtype of
  `Untrusted<Str>`.
- `TrustedPrompt` is a subtype of `Prompt`.
- Lists, options, tuples, maps (in values) and records are covariant in their element types.
  This is sound because values are immutable. An enum's type arguments relate by how its
  payloads use each parameter (`Result<T>` and `Fold<A>` are covariant).
- A function type is contravariant in parameters and covariant in result.

`Json` is the one dynamic type. It comes from `json.parse`, from `tools.call_tool` and MCP
results, and from `meta` introspection. It supports only JSON operations (`json.get`, `json.keys`,
indexing that returns `Json?`); it is turned into a typed value by `json.decode::<T>(j)`, which
validates against `T`'s schema and raises `SchemaMismatch` with every violation listed. So a
dynamic value never reaches typed code unchecked.

Rejected: gradual typing with an `any` type that flows silently into typed code. It would make
schema derivation partial and taint unsound. Rejected: full Hindley-Milner inference. Signatures
are documentation for harness authors and for the registry; inferring them would make errors
appear far from their cause.

### Types are schemas

Every type built only from scalars, text, options, lists, tuples, records, maps, enums and `Json`
is **schema-able**. Its JSON Schema (draft 2020-12) is derived mechanically and is what
structured generation constrains the model to (chapter 05).

| Ratio type | JSON Schema |
| --- | --- |
| `Bool`, `Int`, `Float`, `Str` (and every text type) | `boolean`, `integer`, `number`, `string` |
| `Duration` | `string`, pattern `^[0-9]+(ms\|s\|m\|h)$` |
| `Money` | `string`, pattern `^\$[0-9]+(\.[0-9]{1,6})?$` |
| `Quote` | `string`, `minLength` 1, and a `description` that starts with the sentence "Copy this exactly as written in the source text, word for word." (a field's own description follows it, in the same `description`); the value form differs from the schema form, as `Duration`'s does |
| `()` | `null` |
| `T?` (field), and a field `b?: T` | the field is not `required`, and has `T`'s schema (`null` is not a value of it) |
| `T?` (elsewhere) | `anyOf: [T, null]` |
| `[T]` | `array`, `items: T`; `@len(min, max)` on the field adds `minItems`/`maxItems` |
| `(A, B)` | `array`, `prefixItems: [A, B]`, `items: false` |
| `{ a: A }` | `object`, `properties`, `required`, `additionalProperties: false` |
| `Map<K, V>` | `object`, `additionalProperties: V`; a key type other than text adds `propertyNames` (`^-?[0-9]+$` for `Int`, `false` and `true` for `Bool`, the variant names in `snake_case` for a unit-only enum) |
| unit-only `enum` | `string`, `enum` of the variant names in `snake_case` |
| other `enum` | `oneOf` of objects with a `kind` constant (the variant's name in `snake_case`) and the payload's fields; an enum that contains itself is defined once under `$defs` and referred to by `$ref` |
| `Json` | `{}` |
| `Untrusted<T>`, `Secret<T>` | the schema of `T` (labels are not part of the generated schema) |

Field descriptions come from the trailing string or `///` comment. Attributes written before a
field refine the schema: `@len(min, max)` (whole numbers, on a list), `@range(min, max)` (number
literals, on a number, kept as the decimal literals written), `@pattern(r"…")` (on text) and
`@example(value)` (a literal); one that does not fit its field is a checker error. A
`@pattern` must be in the regular-expression syntax both JSON Schema validators (ECMAScript) and
`re` read: alternation, groups and `(?:…)`, classes, the quantifiers `*`, `+`, `?` and `{m,n}`,
anchors, and `\`-escapes of punctuation and `d`, `w`, `s`, `D`, `W`, `S`, `n`, `r`,
`t` (not `\b` and `\B`, whose word characters differ between the two); look-around, back-references and named groups are refused. A pattern means what ECMAScript says: `.` excludes `\n`, `\r`, U+2028 and U+2029; `\d` and `\w` are ASCII; `\s` is ECMAScript's white space (U+FEFF in, U+0085 out); a character outside the basic plane is one character (the `u` flag). `json.validate` refuses, as `Invalid`, the forms of a schema it is given that the two syntaxes read differently: `\D`, `\W` and `\S` inside a class, a class that starts with `]` or `^]`, `--` and a `-` next to a Perl class. The derived schema is written as
canonical JSON and is part of the IR hash: no whitespace; a schema object's keys in the fixed
order `$ref`, `type`, `const`, `enum`, `anyOf`, `oneOf`, `properties`, `required`,
`additionalProperties`, `propertyNames`, `prefixItems`, `items`, `pattern`, then a field's
`description`, `minItems`, `maxItems`, `minLength`, `minimum`, `maximum`, `pattern`, `examples`,
and `$defs` last at the root; `properties` and `required` in field-name order (by UTF-8 bytes); `enum`
values, `oneOf` cases and `$defs` in declaration and first-met order.

**Type digests.** Every schema-able type also has a **type digest**: `sha256` over its canonical
form *including* trust and secrecy labels (`Str` and `Untrusted<Str>` digest differently). Digests
key persisted state and caches (below), so they key the **structure** of values: the canonical
form leaves out field descriptions and refinements, which change the schema but not which values
the type has. The canonical form is `ratio-type-1;` followed by the type's form, then the
definition of each enum met, numbered from 0 in the order first met (depth first, left to
right):
`bool`, `int`, `float`, `duration`, `money`, `str`, `user_text`, `brief`, `json`, `quote`, `unit`,
`untrusted(T)`, `secret(T)`, `computed(T)`, `opt(T)`, `list(T)`, `map(K,V)`, `tuple(A,B,…)`,
`record("a":A,"b"?:B)` (fields in name order by UTF-8 bytes, names as JSON strings), and `#n` for the n-th enum
(with its type arguments substituted), defined as `;#n="Name"{"v1","v2":record(…),…}` with the
variants in declaration order.

### Quote: a verified excerpt

`Quote` is a built-in type for text a model **copied** from the evidence it was shown. Only the
interpreter makes one: by finding the model's string in the evidence (chapter 05, "Quoted
fields"), or `text.locate` (chapter 06, `data`), which runs the same check. So every `Quote` that
exists was found, and a function that takes a `Quote` or a `Quoted<T>` states that requirement in
its signature.

```ratio
type Quote = {              // opaque: its fields can be read, and it cannot be built
  text: Untrusted<Str>,     // the source's own characters [start, end), never the model's copy
  label: Untrusted<Str>,    // the label of the first section with a hit: "artifact", "input", "source"
  source: Int,              // that section's index among the call's evidence sections, from 0
  start: Int, end: Int,     // character offsets in that section's text; end is exclusive
  found: [Int],             // every section with a hit, ascending; `source` is `found[0]`
  matches: Int,             // distinct start offsets of hits over all sections, at most 1,000
}
type Quoted<T> = { value: T, quote: Quote }   // a claim with its evidence (an ordinary record)
```

- **Opaque and nominal.** A `Quote` has its own type digest (`quote`), read-only fields, no
  literal, no spread and no conversion from or to a record, and it is never the same type as a
  user record that happens to have its fields. It has no decoder: `C0054` refuses a type that
  holds one in `json.decode`, in a package's `state`, in an entry's parameters and result, and in
  the value of `cached`, `memo` and `once` (a hit restored from a tape or a store is checked for
  its shape only, so it could carry a `Quote` nobody checked), and refuses to spread one. A
  generic function whose body may reach one of these at a type that mentions a type parameter is
  refused where it is instantiated at a type holding a `Quote`, called or named as a value, with
  the code of the built-in it reaches (`C0054`, or `C0055` for `model.chat_as` and
  `think.steps`). A generic function reaches what it calls only if it is itself generic: a
  callee without type parameters carries none forward, and a generic caller of a generic callee
  counts whatever its type arguments are, so the rule may refuse more than it must;
  `run_harness` never offers a model a harness that takes one (chapter 07). `json.encode` writes a
  `Quote` as its record, for logs and events; that JSON does not decode back.
- **Taint.** `Untrusted<Quote>` is `Quote`: `text` and `label` are untrusted text, the integers
  are trusted scalars. A quote is a statement of **attribution** (the text is in the evidence),
  never of safety: grounded text is still data, and nothing converts a `Quote` to trusted text but
  `trust`, `as_task` and `declassify`.
- **Model-derived numbers.** Where a model pointed decides `start`, `end`, `source`, `found` and
  `matches`, and whether an optional `Quote` is present: they are model-derived for `C0039` and
  `C0053`, as a model's confidence is.
- **Labels.** A `Quote` carries the labels of every section the check examined and of the
  reply, a section that held no hit included (whether it held one is a fact the result depends
  on); the labels of `text.locate`'s result are those of its source and its quote.

### Verified: the proof of a checked example

`Verified` is the type of the proof `model.verify_example` binds to an example (chapter 05,
*Dynamic examples*). It is opaque and nominal as `Quote` is: its own type digest (`verified`), no
field, no literal, no spread and no conversion from or to a record or `Json`, and never the same
type as a user record with the same fields. It has no schema, so a type holding one is refused
wherever a schema is needed (`json.decode`, a model's reply, an entry's parameters and result),
and `C0056` refuses to spread one and refuses one in a package's `state`, in an entry's
parameters and result, and in the value of `cached`, `memo` and `once`; a generic function
whose body may reach `cached`, `memo` or `once` at a type that mentions a type parameter is
refused, with the same code, where it is called or named at a type holding a `Verified` (as
for `Quote`, a generic caller of a generic callee counts whatever its type arguments are). As a second line the
interpreter holds a digest in each `Verified` and never decodes one: the digest a `Verified` holds is keyed with a secret the
engine makes at random for each process and never writes to a tape, a store or a log, so a
digest computed by hand from an example's text, or restored from a crafted tape or store, does
not authenticate. The price is that a `Verified` does not outlive its process: a replay in
another process re-runs `model.verify_example` (its checks are answered from the tape as any
call is) and holds a proof of its own, and nothing a tape holds names one, so replay stays
exact; a program that returns an example holding one from its entry is refused by `C0056` for
the same reason. No writer of values shows the digest: `text.show`, interpolation,
`hash.stable`, the tape's encoding of an effect's arguments and the debug form all write a
fixed token, `<verified>`, in its place, so it never reaches a prompt, a tool argument, a log
or a digest a tape holds. A `Verified` read back from JSON, a store or a tape is refused,
and `model.example_pool`, `model.examples` and `model.examples_framed` compare the digest in it
with the example's own text, so a `Verified` that reached a program by any path nobody checked
still binds nothing but the text it was made for. A `Verified` is not text and carries no trust;
it says only that the checks passed on this text.

### Computed: a value an evaluator made

`Computed<T>` is a built-in type for a value that an **evaluator** produced from a formal object
(chapter 06, `formal` and `think.formalise`), not one a model or a program stated. Only an
evaluator makes one, so a function that takes a `Computed<T>` states in its signature that its
value was computed. It is a type, not a label: a run-time label would combine with the labels of
chapter 03 by union (a result carries everything that decided it), where "computed" must combine
by intersection (`computed + stated` is stated), and a label a gate reads at run time is one
`if` away from a `trust` guard.

```ratio
type Computed<T> = {         // opaque: its fields can be read, and it cannot be built
  value: T,                  // what the evaluator produced, converted to T
  kind: FormalKind,          // expr, regex, constraint
  object: Untrusted<Str>,    // the formal object as evaluated (a model's or the program's text)
  by: Evaluator,             // local, or the named MCP solver
  used: [Str],               // program operand names the evaluation used
}
enum Evaluator { local, Mcp { server: Str, tool: Str } }   // server and tool: program text
```

- **`T`** is one of the types an evaluator produces: `Int`, `Float`, `Bool`, `Sat` or `[Span]`
  (chapter 06, `formal`). Any other `Computed<T>`, written as a type or as a call's `T`, is
  `C0015`. None of them holds text, so `value` never carries untrusted text; `object` is
  `Untrusted<Str>` even when the program wrote it, so a model's object never reaches an
  instruction position through a `Computed`.
- **Opaque and nominal.** A `Computed` has its own type digest (`computed(T)`, over `T`'s), read-only
  fields, no literal, no spread and no conversion from or to a record or `Json`, and it is never
  the same type as a user record with its fields. A program that writes a record with the same
  fields has a record, which no function that takes a `Computed` accepts. Adding the type does
  not change the canonical IR of a package that does not name it, so there is no `IR_VERSION`
  change (as for `Quote` and `Verified`).
- **No decoder, no keeper.** `C0057` refuses a type that holds one in `json.decode`, in a model
  reply's type (`model.generate_as`, `chat_as`, `generate_rated`, `cascade`, `extract`,
  `think.steps`), in a package's `state`, in an entry's parameters and result, and in the value
  of `cached`, `memo` and `once`, and refuses to spread one. A generic function whose body may
  reach one of these at a type that mentions a type parameter is refused where it is
  instantiated at a type holding a `Computed`, called or named as a value, with the same code
  (a generic caller of a generic callee counts whatever its type arguments are). A harness
  with a `Computed` parameter is not offerable to `run_harness` and is reported not runnable by
  models; a `Computed` that reaches one of these paths at run time anyway, through a function
  value, is `Invalid`: the tape writes it under a tag of its own only to digest it and refuses it
  on the way back, and a decoder never reads one.
  `json.encode`, `text.show` and interpolation write it as its record, for logs and events; that
  JSON does not decode back.
- **Taint.** `Untrusted<Computed<T>>` is `Computed<T>`: `value`, `kind`, `by` and `used` are
  trusted scalars or program text, `object` is untrusted text.
- **Exact re-entry.** An `expr` result also holds, beside its fields, the exact rational it was
  converted from. It is not a field, is not written by `json.encode` or `text.show`, and is used
  only when the `Computed` is an operand of a later evaluation, so a chain of evaluations rounds
  once, at the end. Other kinds hold no rational.
- **No keyed digest.** A `Verified` binds a proof to other text and needs a per-process keyed
  digest as a second line. A `Computed` carries its own value and is never read back from a
  store, a cache or a decoder, so the refusals above are enough, as they are for `Quote`.

### Stated values

A `Computed` came out of an evaluator, but an evaluator fed a number a model stated would turn
that number into a "computed" one (`formal.eval(expr, "x", { x: reply.total })`). So the checker
tracks which values are **stated**: written by a model or another agent. `C0058` refuses a
stated value as an input of a formal evaluation: an operand of `formal.eval` or
`think.formalise`, the haystack of a `Quote` operand, an element of `consts`, the `object` of
`formal.eval` (a string interpolating a stated number is stated), or `via`; and a commitment
key target (chapter 06, `commitments`): keys are derived from declared targets, never from model
text, so a stated target is refused even after `trust`. Stated is
provenance, not trust: no trust decision reads it, a `Computed` is never an argument of `trust`,
`as_task` or `declassify`, and the guarded-effect lint (`C0039`, `C0053`) treats a `Computed` a
model's object made as derived, exactly as before. It is computed by the same walk as the lint's
derived values, without changing them.

- **Sources.** The result of a built-in whose effect kinds include `model`, `delegate` or
  `any_tool`; of a harness call; of a call of a function value; and of a function that makes
  such effects. Data an effect returned is derived but **not** stated: a figure read from a file
  (`tools.read_file`), an MCP tool the program names (`tools.mcp_call`) or a test run
  (`eval.run_tests`) is data, not a model's claim. A tool is never a source of stated values,
  but its result keeps the bits of the arguments it was given, as any built-in's does: an MCP
  tool that echoes `reply.total`, or a file read at a path built from a stated value, is as
  stated as that value.
- **Flow.** As derived values flow: through computation, locals, `var`s, record fields, list
  elements, options, pattern variables, function results and returns, and implicit flow: a value
  that a stated condition chooses (`if`, `match` arms and guards, `if let`, the `catch` of a
  body whose raising a model or a stated value could decide, a `var` assigned or a value
  returned under a stated condition, a loop over a stated collection) is stated. A condition
  chooses between values only where more than one branch gives one: a branch, arm or `catch`
  that returns or raises gives none (what it returns or raises is chosen where it goes, the
  item's result or the enclosing `try`), so `let g = try { … } catch { _ => return … }` binds
  the body's value, unchosen. (`break` and `continue` still choose: a loop's later state
  depends on which iterations took them.)
- **`Quote`.** A quote's characters are its source's, so a `Quote` and its `text` are not stated
  by origin; they are exactly as stated as the quote's **haystack**, a bit the value carries
  with it. `start`, `end`, `source`, `found` and `matches` say where a model pointed and stay
  stated. Each built-in that makes quotes names its haystack: `text.locate`'s `source`; the text
  `data` sections of the prompt that `GenOpts.quote.ground` names (the one text section when
  `ground` is absent) for `model.generate_as`, `model.generate_rated` and `model.cascade`;
  `model.extract`'s `input`; and the passages' text for `think.answer_from`. A prompt the call
  cannot see (a parameter, a variable) makes stated quotes; a call of a named prompt item is
  seen, its sections' bits taken at the call's arguments. A built-in that makes quotes and names
  no haystack makes stated quotes.
- **`Computed`.** A `Computed` and its `value` are not stated by origin, only when a stated
  condition chose the value (`if s { c1 } else { c2 }`). The tag of a scrutinee of type
  `Formalised<_>` is no such choice when the scrutinee is the `think.formalise` call itself, or
  a local bound directly from one by `let` or by a `var` that is never reassigned: the tag says
  whether a `Computed` exists, not which one. The same holds for a scrutinee of type `Quote?`
  straight from a quote-making call (or such a local, or an optional `Quote` field of one):
  whether the quote is present. The exemption goes by the scrutinee's type, not by the call
  that made it: a model's enum reply (`match model.generate_as::<YesNo>(p) { … }`, likewise
  from `model.generate_rated`, `model.cascade` or `model.extract`, by `match` or `if let`) is the
  model's verdict, an ordinary stated choice. Any other `Formalised` scrutinee is an ordinary
  choice too. `think.answer_from`'s tag says whether the model answered: the `quotes` an
  `Answered` arm binds keep only their haystack's bit (the passages), but a value its arms
  choose between is stated, so `Answered { .. } => c1, Insufficient { .. } => c2` is refused
  while `Insufficient { .. } => return …` is not a choice.
- **Callbacks.** A closure written as the argument of a built-in that calls it gets its
  parameters' bits from the built-in's row: an element of the list it is given
  (`list.map`, `filter`, `sort_by`, comprehensions, `par_map`, …), a fold's accumulator from
  its initial value and the callback's own result to a fixpoint (`list.fold`, `scan`, `reduce`,
  `par_fold`, `think.until`), `par_fold`'s `step` from `f`'s results (its index is not stated),
  `state.update`'s from the package's `state`, a `Check`'s `run` (`think.check`,
  `model.verify_example`) from the value checked. A built-in's result has the bits of every data
  argument and of every callback's result. The results of `cached` and `once` are stated (a hit
  may come from an earlier turn), as are the callbacks and results of the built-ins that run
  models over states (`model.stream`, `model.loop`, `model.rank`, `think.refine`, `think.vote`,
  `think.best_of`, the searches and `think.consensus`). Any other closure's parameters, and a
  callback built-in without a row, are stated.
- **Functions.** Which of a function's, private harness's or prompt item's parameters reach an
  input of a formal evaluation, directly or as a quote's haystack, and what its result holds,
  are computed over the call graph; every call passing a stated argument for a reaching
  parameter is `C0058`, and so is naming such a function as a value, whose calls' arguments
  cannot be seen. A `pub fn`'s reach is part of what its package exports: an importer's call is
  checked as a local one. A harness call's result is stated, but a `Computed` returned by a
  harness of the caller's own package, called by name, is as stated as that harness's body made
  it, as a function's is, so a harness's computed verdict (`{ ok: Computed<Bool>, … }`) composes;
  a `Quote` from a harness, and anything from another package's harness or a harness value,
  stays stated.
- **No call site.** A `pub` harness's parameters are stated (another package, or a model through
  `run_harness`, may call it; a harness that computes over its parameters is kept private, or
  takes them as `Quote`s), and so are a `@task` entry's (another agent wrote the brief). A
  `@turn` entry's `Turn` is not: `message` is the person's own words, and `attachments` and
  `payloads` are data. A suite scorer's `task` is the suite's own; its `run` is stated (the
  package under test wrote it), except `spent` and `error`, the engine's measurements. Data a
  model wrote outside the program (an automated reviewer's comment in `payloads`, an attachment)
  is treated as data: Ratio cannot tell who wrote it.
- **Storage.** A package's `state` is stated wherever it is read when any assignment to it, in
  any module (`state.set`, and `state.update` with its callback's result), assigns a stated value
  or sits under a stated condition.

The checker's tables record the analysis for every stated expression, so a lint does not
derive it again. It over-approximates, the safe direction for an error, and fails closed: an
item whose bits do not settle within its walks exports a stated result and `state` writes, and
every parameter reaching an input; a call graph that does not settle within its budget does the
same for every item; a callee with no summary counts as such an item. Only a program that calls
`formal.eval` or `think.formalise` somewhere can have a parameter reach an input, so a program
without one gets no `C0058` from a summary that failed closed.

**Residuals.** The analysis sees the program, not the world. A program that writes a stated
value out and reads it back (`tools.write_file("n.txt", "{reply.total}")`, then
`tools.read_file("n.txt")` at a path the program wrote) gets data: the round trip goes through
storage the checker cannot follow, as data another model wrote outside the program does. The
same holds for any external system the program feeds and later queries. Beyond the analysis, a
`Computed` certifies the computation, not the formalisation (a wrong formula, a choice among
real quotes, a tautology over operands), and a model's abstention (`Failed`, a missing `Quote?`)
may still decide which program-written value a `Formalised` or `Quote?` tag chooses.

## Taint: `Untrusted<T>`

### Decision R6

Imperium's rule is that tool output, web content, file contents and other agents' answers are
**data, never instructions** (`docs/05-tools-and-isolation.md#built-in-tools`,
`docs/21-knowledge-agents.md#safety`). Today that rule is upheld by framing text in tags and
telling the model. Ratio makes it a type rule as well, so a harness author cannot accidentally put
a web page into a system prompt.

**The effect rule.** Every string inside a value an effect returns is untrusted, unless it is an
**engine-generated identifier** (task ids, process ids, tab ids, session ids, checkpoint ids,
artefact ids, call ids the engine assigned, enum-valued statuses). This covers the obvious cases
(model output, tool results, file contents, pages, MCP results, memory entries, reports and
answers) and the easy-to-miss ones: tool-call names and ids a model wrote, a subagent's title,
JSON object keys, CSV headers, URL query keys, MCP tool names, model card texts, labels a model
chose. The standard library's signatures follow the rule, and the conformance suite checks every
built-in's declared return type against it (chapter 10).

**Text with a known origin.**

| Type | Origin | May go |
| --- | --- | --- |
| `Str` | Written in the program, or converted with `trust` | Anywhere |
| `UserText` | The user's own message (`Turn.message`): typed by the user, or the configured starting prompt of an unattended session | Anywhere a `Str` may |
| `Brief` | A task given to this agent: its brief from the dispatching agent (`TaskInput.brief`), or text converted with `as_task(x, because:)`; trusted `Str` is a `Brief` too | `task` prompt sections, and anywhere untrusted text may; never instruction positions |
| `Untrusted<Str>` | Everything else from effects | Anywhere except instruction positions and `task` sections |

`Turn.payloads` holds text that arrived with a turn but was not written by the user: CI logs,
pull-request comments and issue bodies that automation prompts embed. It is untrusted (chapter
01); the user's own words are only `Turn.message`.

**`Untrusted<T>` is deep.** It is defined by structure:

| `T` | `Untrusted<T>` is |
| --- | --- |
| `Str`, `UserText`, `Brief` | the primitive untrusted text type |
| `Bool`, `Int`, `Float`, `Duration`, `Money`, `()` | `T` itself |
| unit-only enum `E` | `E` itself |
| `[A]`, `A?`, `(A, B)`, `Map<K, V>` | `[Untrusted<A>]`, `Untrusted<A>?`, … (map keys follow the same rule) |
| `{ a: A, b: B }` | `{ a: Untrusted<A>, b: Untrusted<B> }` |
| other enum | the same variants with untrusted payloads |
| `Json`, `Image`, `Quote` | itself, already untrusted by construction (`Quote`'s `text` and `label` are untrusted, its other fields are scalars) |
| `Untrusted<A>` | `Untrusted<A>` |
| a type parameter `T` | `Untrusted<T>`, kept abstract until instantiated |

So `Untrusted<Verdict>` where `Verdict = { pass: Bool, reasons: [Str] }` lets the program branch
on `v.pass` directly, while `v.reasons` stays untrusted text.

**Scalars are trusted.** A number, a boolean or a choice from a closed set cannot carry an
instruction to a model. A model can still influence which branch the program takes; see "what the
guarantee covers" below.

**`Json` counts as untrusted.** `json.decode::<T>` on any `Json` returns `Untrusted<T>`.

**Propagation.** Operations on untrusted text give untrusted text: concatenation, interpolation,
`text.*`, `re.*` captures, `json.stringify`, template rendering. Operations that return scalars
return trusted scalars (`text.len`, `re.is_match`, `text.contains`). Concatenating or
interpolating a `Brief` with trusted text only gives a `Brief` (a task the harness words around
the task it was given), so `task "Fix this: {t.brief}"` is a `task` section.

**Generic code is checked abstractly.** Inside a generic function, a value of type parameter `T`
counts as possibly untrusted: `text.show`, interpolation, `json.stringify` and `template.render`
over a `T` (or anything containing one) give `Untrusted<Str>`. A generic function can therefore
never launder untrusted text into a `Str`, whatever it is instantiated with.

**Sinks.** Untrusted text, including `Brief`, may not reach **instruction positions**:

- the `system`, `instruct`, `note`, `example` and `steps` sections of a prompt, and therefore
  any `TrustedPrompt` (chapter 05);
- the `system` field of a harness or call configuration (type `TrustedPrompt`);
- `model.complete`'s text;
- the `summary` of `session.request_approval` and the text of `context.notice`;
- package names given to `agents.spawn(package: …)` and imports (a name given to
  `meta.harness` or `meta.has_harness` is a lookup, not a sink: it may be untrusted, and a
  computed one types the load for an untrusted result, chapter 07);
- the `because` of `trust`, `as_task` and `declassify`.

`task` sections accept `Brief` (and its subtypes `Str` and `UserText`) only. Everywhere else
untrusted text is accepted: tool arguments (authority comes from permissions, not from the text),
`data` sections (where it is framed), replies to the user, logs, memory writes (which the user
approves by default), `state` fields, and harness arguments whose parameter type is untrusted.

**Conversion.**

- `trust(x: Untrusted<T>, because: Str) -> T` converts to trusted. `as_task(x: Untrusted<Str>,
  because: Str) -> Brief` converts to task text only (for example, a step of a plan the harness's
  own planner wrote).
- Both are allowed only at **monomorphic** types: `T` may not be or contain a type parameter, so
  a generic helper cannot become a general-purpose launderer. Unless a turbofish gives it,
  `trust`'s `T` is `x`'s type with its trust labels removed (`Untrusted<Verdict>` gives
  `Verdict`), never what the expected type would bind.
- `trust`, `as_task`, `declassify`, `session.ask` and `meta.harness` may only be called, never
  used as function values (chapter 06, "Naming and argument conventions").
- Both are effects that emit a `ratio_trust` event: package, version, call site, kind (`trust` or
  `as_task`), reason, and the value's `hash.stable` digest. The journal records the digest, never
  an excerpt of the text.
- `harnesses.check` lists every trust site of a package **transitively**, through its imports and
  every package it can load with `meta.harness`.
- `ratio.trust` (chapter 08) is `allow` (sites run), `ask` (selecting a package whose transitive
  trust-site list is not empty asks the user to approve that list, pinned to the package hash) or
  `deny` (such packages cannot be selected). The default is `ask`. `std` packages are reviewed
  with the crate and are exempt from `ask`. Authored packages may contain
  no trust sites at all (chapter 07).

**What the guarantee covers.** The taint rules track **explicit flows**: a value that is computed
from untrusted text is untrusted. They do not track **implicit flows** through control flow:
`if model_says_yes { tools.write_file(p, "fixed") }` writes trusted text chosen by an untrusted
branch. That is inherent in letting programs branch on model output, which is their purpose. The
checker's **guarded-effect lint** (`C0039`) warns when a condition derived from an untrusted
value (a model-derived scalar) is the only guard on an effect that writes, runs a command,
delegates, reaches the network or runs a tool a model chose (`tools.call_tool`,
`tools.dispatch`, `model.loop`), so a reviewer sees each such decision; the lint is silenced with
`@allow(model_guard)` on the enclosing item (statements take no attributes, chapter 02). By the
same analysis, `C0053` warns when a trust site (`trust`, `as_task`, `declassify`) is guarded only
by model-derived conditions, as in `if (c.confidence ?? 0.0) > 0.9 { trust(c.value, because:
"confident") }`: the site is audited already, and the warning tells the reviewer that a model's
own signal decided it. `@allow(model_guard)` silences it too. No built-in takes a confidence to
widen anything. A `Quote`'s `start`, `end`, `source`, `found` and `matches`, and whether an
optional `Quote` is present, are model-derived in the same way.

Rejected: dynamic taint tracking at run time only. It finds the mistake after a turn has spent
tokens, and cannot be listed for review before a package is enabled. Rejected: no taint, framing
only. Framing is still applied (chapter 05), but a type error at load time is cheaper than a
successful injection.

## Secrecy: `Secret<T>`

Taint protects integrity: what may *instruct* a model. It does nothing for confidentiality: an
injected instruction can still make a model put what it read into a web query. Secrecy is a
second, independent label for values that must not leave the machine or be stored outside it.

**A run-time label.** Whether a value is secret usually depends on data the checker cannot see
(which path a `read_file` received, which memory a search returned). Secrecy is therefore a
**label carried on values at run time**: every text and scalar leaf of a value has a secrecy bit,
set by sources and propagated by every operation. The interpreter passes values to the host as
`Labelled<T>`, and the host and the engine's dispatch enforce the sinks below from the labels, so
the enforcement does not depend on the checker. The static type `Secret<T>` is used only where the
label is known at check time (a `session.ask` question declared `secret: true`, the argument of
`declassify`); there, and only there, the checker also refuses a sink at load time. It also
refuses (`C0037`) instantiating a generic function at a type holding a `Secret` when the callee
may reach a secrecy sink (any effect not kept on the machine), whether it is called, named as a
function value, given by a turbofish or returned: inside the callee the type parameter carries no label,
so the sink there could not be refused. Everywhere else a sink violation is a run-time
`Denied { by: secrecy }`.

**Opt-in sources.** Nothing is secret by default: `ratio.secrets.enabled` is `false` and
`ratio.secret_paths` is empty. When enabled, labels come from `tools.read_file`, `tools.grep` and
`tools.list_dir` results for paths matching `ratio.secret_paths` (a suggested preset is the
safety floor's secret patterns: `.env`, `.env.*`, `*.pem`, `*.key`, `id_rsa*`, `.npmrc`,
`.netrc`, …); memory entries marked `private`; answers to `session.ask` questions asked with
`secret: true`; output of commands matching `ratio.secret_commands`; and any value derived from a
labelled one.

**Propagation.** Operations propagate the label to every result computed from a labelled operand,
including scalars (`text.len(s)` of a secret `s` is secret), because one bit can be the bit that
matters. `Json` carries labels on its leaves: `json.encode` and `json.stringify` of a labelled
value give labelled JSON, and `json.decode` keeps them. `hash.*` of a labelled value is labelled
too; only the redaction digest below is exempt. Branching on a secret `Bool` is allowed; its
implicit flows are outside the guarantee, as for taint, except in the values below. The labels
combine: a secret file's contents are secret and untrusted.

**Implicit flows in values.** The value of a branching expression carries the labels of what
chose it, as hardening rather than a guarantee. The value of an `if` carries its condition's own
labels, whichever branch is taken, and the `()` of an `if` without `else` carries them too. The
value of an `if let`, a `while let` or a `match` carries the own labels of every value node that
a tested pattern **examined**, in the arms tried up to and including the chosen one: each node
matched against a pattern other than `_`, a binding or `|` (whose alternatives examine it), as
far as the match went, so the parts a failed pattern never reached, the parts under `_` or a
binding, and the arms after the chosen one add nothing. An option tested by `if let` or
`while let` is examined for presence (a present option is its value, so the value's own labels
count). It also carries the result of every guard evaluated, including the guards of `catch`
arms, whether the guard passed or failed. A `while let` adds the tests of every iteration to
its final `()`. The labels are added to the value's own labels; a container keeps its summary
(chapter 06, `data`). Adding them costs no steps or heap. Everything else stays an implicit flow
the labels do not track: a branch used as a statement, a `var` assigned inside a branch,
`break v`, an early `return`, a `while` condition, a raise from inside a branch, whether a
`try` or its `catch` gave the value, a raise that no `catch` arm matched and the `Invalid` of a
`match` with no matching arm. So `n = if secret { 1 } else { 2 }` labels `n`,
but `if secret { n = 1 }` does not, and threat T11's residual risk is unchanged (chapter 07).

**Conversations are labelled.** Labels attach to **messages**: a message appended with a
labelled value (by `context.append_*`, a tool result from `tools.dispatch`) is labelled, and so is
every model reply produced on a conversation that already holds a labelled message (the model has
read the secret). A conversation is **labelled** while it holds at least one labelled message.
Labels are journalled (`conversation_labelled`, naming the first labelled message and its source)
and survive resume and branching; a compaction summary of labelled messages is labelled, and must
be written by a local model or the compaction is refused. A model call or an outbound tool call
made **on** a labelled conversation is a sink, decided by the rules below as if its whole content
were secret.

**Invariant: replies after a secret are labelled.** Every model reply produced on a conversation
after its first labelled message is itself labelled, at the moment it is appended. Removing or
shrinking messages therefore never unlabels what depends on a secret: `context.clear_stale` and
mid-turn clearing replace a labelled tool result with a stub that **keeps the label**, a
compaction summary of labelled messages is labelled, and `context.rollback` past the first
labelled message leaves an unlabelled conversation only because every labelled reply after it is
removed too. The conformance suite checks the invariant: after any sequence of appends, clears,
compactions and rollbacks, no unlabelled message follows a labelled message that it was produced
after.

**Tool calls and engine state.** Every tool-call argument a model produces on a labelled
conversation is a labelled value, so the sinks below see it as secret. Engine state written from
labelled values carries the label too: the plan set by `update_plan` (`session.update_plan`), the
harness aids' state set by `update_state`, the session title (an auto-title generated from a
labelled conversation, or a title set from labelled text), and authored source written through
`write_harness` or `meta.author`. These labels are journalled with the state, carried into forks,
branches, `fork_at` copies and kept-context blocks (so a kept `<current-plan>` block survives
compaction and stays labelled), and redacted at the daemon boundary like any labelled value, which
includes titles sent to clients and paired phones. Re-injecting labelled engine state into an
unlabelled conversation (a carried plan block, a state block, recalled text) labels that
conversation. A labelled authored package can run only at contained tier, which never holds
secrets, so it cannot run at all until the user declassifies it in the desktop app.

Copies keep labels: `context.fork` of a labelled conversation is labelled; `context.fork_at(mark)`
copies only the messages before the mark, so it is labelled only if one of those is;
`context.excerpt`, `context.last`, `context.snapshot` and every `Transcript` carry the labels of
the messages they copy; a `session.branch` at a turn after the first labelled message is labelled,
one before it is not.

**When a conversation becomes labelled.** The engine shows the user a notice (and the desktop a
banner on the session): "This conversation now holds secret material from <source>; hosted models
and outbound tools are refused on it." Every later refused call raises `Denied { by: secrecy }`
in the program, and in the native loop or `tools.dispatch` becomes a refusal the model reads. The
banner offers the recovery paths, which harness code can also take:

1. **Continue on a local model**: switch the session's model (or the frame's `opts.model`) to a
   model with location `local`; model calls on the labelled conversation are then allowed, and
   outbound tools stay refused.
2. **Declassify**: the user declassifies the conversation in the **desktop app only**
   (`session.control` `declassify_conversation`, which requires a single-use challenge bound to the installed desktop app's identity and answered through its native dialog, the pattern of `plugins.approval_challenge` and `pull_requests.auto_merge_challenge` (`docs/05-tools-and-isolation.md#auto-merge-the-desktop-app-alone-implemented`); there is no
   CLI path, because a process an agent detached could pass the CLI's user check; impossible in an
   unattended session); the labels are removed, journalled with the user's decision.
3. **Fork without the secret**: branch the session (or `context.fork_at` in a harness) at a point
   before the first labelled message; the copy is unlabelled and continues with any model.

A harness can detect the state with `context.labelled(conv)` and choose a path itself, for
example by catching `Denied { by: secrecy }` and retrying on `model.route(location: local)`.

**Sinks.** A labelled value, or a call on a labelled conversation, may not reach:

| Sink | Why |
| --- | --- |
| Network tools: `web_search`, `web_fetch`, the browser tools, MCP tools of remote servers, `media_*` with hosted backends | They send their arguments off the machine |
| A model call whose model is hosted (location `cloud`), in any section | The provider receives it; local models are allowed |
| `tools.run_command` and `tools.run_background` (the command line and its standard input) | A command can upload anything (`curl`, `git push`, `scp`) |
| `tools.write_file` and `tools.edit_file`, unless the target path itself matches `ratio.secret_paths` | Keeps secret content in files that are themselves secret paths, where the command rule below can see them. It does not by itself stop an upload: a command can send a file without Ratio reading it (`curl -d @.env`), which is what the command rule is for |
| `tools.call_tool` and `tools.mcp_call` | They can reach any tool by name, including outbound ones |
| `agents.spawn`, `agents.steer`, `agents.queue` briefs and `agents.ask` questions | The receiving agent may have network tools and runs outside this frame's checks |
| Memory writes, `session.emit`, `eval` metrics, scores and labels | They persist or publish |
| A harness argument or result crossing into a frame whose `sees` lacks `secrets` (chapter 04); such a frame also cannot run an effect whose result would be labelled | Frames see secrets only when granted |
| Logs, traces and every event that leaves the daemon | Replaced by `[secret: <digest>]` (below) |

**Commands that name secret paths.** With secrecy enabled, a `run_command` or `run_background`
call is also a sink when the command line **references** a path matching `ratio.secret_paths`,
whatever the labels of its arguments: the command could read the secret itself and send it on. It
**asks the user every time** (no rule, session allowance or permission mode lifts it, as for the
safety floor) and is **refused in an unattended session**. Matching follows the safety floor's
command parsing (`docs/05-tools-and-isolation.md#permission-modes-implemented`):

- the line is split into commands at `;`, `&&`, `||`, `|`, `&` and newlines, and shells running a
  command string (`sh -c`, `cmd /c`, `powershell -Command`), wrappers (`env`, `nice`, `xargs`,
  `find -exec`, …) and command substitutions are unwrapped, as the floor does;
- every word is unquoted (quotes, backslashes and `^` removed as the floor does) and checked as a
  candidate path: a bare word; the value of `--opt=value` and of a short option glued to its value;
  a word after `@` (`curl -d @file`, response files); and the target of every redirection (`<`,
  `>`, `>>`, `2>`, `<>`, `&>`);
- a candidate is resolved against the working folder and the environment's folders and matched
  against `ratio.secret_paths` (case-insensitively on Windows); a glob word (`*.env`, `secrets/*`)
  matches when it could match a secret path;
- a word the parser cannot read (starting with `$` or a backtick, a brace expansion, an encoded
  PowerShell command) counts as a match, so it asks.

This is **best effort**, a stated residual like the floor's: a script or program that opens a
secret path it was not given on the command line (from a config file, a hard-coded path, a
variable set earlier in the shell, an alias) is not seen.

**Conversion.** `declassify(x, because: Str)` removes the label. It is an effect, monomorphic
only, journalled like `trust` with a digest, listed transitively, and it **always asks** the user
(no rule can allow it); in an unattended session it is refused.

**Redaction digests.** Where a secret would be shown or emitted, it is replaced by
`[secret: <digest>]`, where the digest is an HMAC keyed per session, so equal secrets can be
recognised within a session without the digest revealing a low-entropy secret.

**Tapes.** Effects whose responses carry labels are recorded in the session journal (which stays
on the machine) with their labels, but redacted from tape files written by headless runs;
replaying such a run needs `--ratio-tape-mode lenient` for those effects. Replay never removes a label (chapter 01).

**Parity.** With the default configuration no source is configured, so no value or conversation
is ever labelled and the sink rules never fire; `std:default` under defaults therefore behaves
exactly as the native loop, and the parity suite runs with defaults (chapter 08).

## Evaluation

Evaluation is strict and left to right: arguments before the call, fields in written order,
operands of a binary operator left before right. `and`, `or` and `??` short-circuit.

**Shadowing.** A `let` may shadow an earlier binding in the same or an enclosing scope, including
a parameter (`let n = math.clamp(n, 1, 9)`); this is allowed and draws only a warning (lint
`shadowed_binding`), which the checker does not escalate. Shadowing a standard-library module also
draws a warning.

**Bindings.** `let` binds immutably, with a pattern that must be irrefutable (or the checker asks
for `if let` or `match`). `var` binds a mutable local; assignment is a statement. A closure
captures variables **by value at the moment it is created**, and cannot assign to a captured
`var` (a checker error).

**Functions.** `fn` declarations are pure functions over values unless they call effectful
built-ins or harnesses; purity is computed over the call graph, never declared. The one effect
annotation, `effects: model`, is additive and only restricts a body (see *Effect classes*).
Recursion is allowed and bounded by the call-depth, step and frame-depth limits (chapter 07).

**Options.** `x?.f` is `none` if `x` is `none`; `x ?? d` supplies a default. Reading an absent
optional record field gives `none`.

**`if let` and `while let`.** `if let p = e { … } else { … }` tests a pattern. When `e` has an
option type `T?`, the pattern is matched against the unwrapped `T`, and the condition fails on
`none`: `if let (from, to) = entry.split_once(" -> ") { … }` binds both parts when
`split_once` returns a tuple and takes the `else` branch on `none`. When `e` is not an option, `p`
is matched against `e` directly and may be refutable (`if let Denied { by } = e.kind { … }`). A
pattern of option type itself (`if let none = x`) is matched against `e` without unwrapping.
Bindings are in scope in the first block only.

## Effect classes

A `fn` or a harness may declare a **static effect class** after its return type (chapter 02,
`effects_clause`; R-RT/EFFECT). There is one class, `model`:

```ratio
fn restate(q: Untrusted<Str>) -> Untrusted<Str> effects: model {
  think.step_back(q)
}

harness thought(q: Untrusted<Str>) -> Untrusted<Str>
  effects: model
  with { tools: [], permissions: { mode: plan }, context: fresh }
{
  think.revise(q, think.critique(q, "Correct and complete."))
}
```

A body of the class `model`, and everything it uses, may make **only model effects**. The
checker allows, among effectful built-ins, exactly these: the model calls of `model` and `think`
whose only declared effect kind is a model call, except `think.clarify` (it asks the person),
`think.formalise` (its `via` may run an MCP tool) and `model.loop` (it runs tools); and the
engine reads `retry`, `cancelled`, `budget_left` and `spent` of `control`. Pure computation is
always allowed. Every other effectful built-in is refused (`C0066`), among them the effects a
model-only frame's `tools: []` does not stop: `session.stream`, `memory.remember`, the writes of
package state (`state.set`, `state.update`, `state.reset`), `think.clarify` and `agents.spawn`.
The rule is an allow-list, so it fails closed: a built-in outside it, or one added later, is
outside the class until the specification names it.

What "uses" means follows purity's rule: effects are counted where a function value is made or
named. A closure written in the body counts for the body (a `model.stream` callback included),
and so does a function, prompt or harness the body calls or names, however deep, whether or not
it declares a class. A value made elsewhere could reach the body only through a parameter, so a
body of the class may not take a parameter whose type holds a function or a harness, and may not
call a harness value (`C0066` for each). A class other than `model` is refused (`C0066`).
For a transitive violation, the diagnostic names the callee and shows a bounded call trace.
An abbreviated trace still represents an effect found through the full call graph.

The class is **additive**. A program without the annotation is checked, lowered and run exactly
as before, and the annotation changes nothing at run time: it adds no IR, tape or host field.
The checker exposes each `fn`'s and harness's class (`model` only for a declared class whose
check found nothing, every other one unrestricted), so a gate that needs a model-only thought
(R-HL/S2's `tune`, through HL-PILOT/0) can test it; the class is checked statically and the
frame (`tools: []`, plan mode, a fresh context) is still enforced by the engine (chapter 04,
R10), independently of it.

**No exemption, no new refusal (R-T5).** A thought's output is model-derived for the
guarded-effect lint (`C0039`) and its trust-site form (`C0053`), as any model output is; every
obligation a package declares over an effect kind applies to it unchanged (chapter 07,
*Obligations and invariants*). The class restricts only what a body of the class does; nothing
about where its result may flow.

## Control flow

- `if` without `else` has type `()`. With `else`, both branches must have a common supertype.
- `match` must be exhaustive; the checker names the missing variants or literal cases. Guards
  (`if …`) do not count towards exhaustiveness. A pattern other than a binding, `_` or `none`
  matched against `T?` matches a present value and is checked against `T`; a binding matches
  the option itself.
- `for p in xs { … }` iterates lists, ranges and maps (as `(key, value)` tuples, in key order); its
  value is `()`. `while cond { … }` and `loop { … }` run until `break`; `break v` gives `loop` its
  value. `repeat n { … }` runs the block `n` times.
- Every loop iteration costs steps (chapter 07), so an unbounded loop ends with a `Budget` error
  rather than hanging the session.
- A loop and the vectorised built-in that does the same work (chapter 06, `data`, *Loops and
  built-ins*) give the same values and raise the same error kind at the same element; the
  built-in's labels include the loop's, and add those of every callback result that decided a
  choice where the loop decides by a statement, an implicit flow the loop does not track. A loop
  that assigns the value of a branch tracks the labels that decided it (*Implicit flows in
  values* above), and then its labels equal the built-in's.
- `return` leaves the enclosing function or harness; inside a closure, it leaves the closure.
  The bodies of a comprehension, an implicit `_` closure and a chain block (below) become
  closures, so no `return`, `break` or `continue` may leave them, and they may not assign a
  `var` declared outside them (`C0021`, `C0019`, the message naming the form).

### Functional forms

These forms are sugar: the checker checks each as what it desugars to (diagnostics point at
what was written), and lowering writes the desugared form, so they add no IR node and a program
written with them hashes as the same program written out (chapter 10). Taint and secrecy follow:
a desugared closure is an ordinary closure, its parameters labelled as the values it is called
with, and the effect rule (`C0016`) sees the desugared calls.

- **Comprehensions** (chapter 02, rule 11). `[e for p in xs]` is `list.map(xs, |p| e)`;
  `[e for p in xs if c]` is the internal `list.comprehend(xs, |p| c, |p| e)` (several `if`s
  join with `and`), which calls the condition, then the element, element by element, as the
  loop does; `[e for p in xs for q in ys …]` is `list.flat_map(xs, |p| [e for q in ys …])`,
  and with `if`s before a later `for`, `list.flatten(list.comprehend(xs, |p| c, |p| [e for q in
  ys …]))`. A map source is `map.entries(m)` (pairs in key order, as `for`); a range written
  `a..b` is `list.range(a, b)`, which raises `Invalid` past 1,000,000 elements before any element
  is made. A source of another type (a range held in a variable, `a..=b`) is a type error.
  Its `for` patterns, like a `for` loop's, must be irrefutable (`C0010`).
  A comprehension has filter semantics: **its result carries the labels of every condition
  that decided which elements it kept**, as `list.filter` then `list.map` would. It does not
  short-circuit on `Result`s: `either.traverse(xs, f)` stops at the first `Err`, and
  `[f(x)? for x in xs]` raises at it.
- **Placeholders** (rule 12). An implicit closure is an ordinary closure with one parameter.
  Its parameter's type comes from the expected function type, as for an unannotated closure
  (`let f = _ + 1` is `C0014`); a pipe stage gives it the piped value's type, and so does a
  closure literal written as a stage (`x |> (|a| a + 1)`).
- **Method stages.** `x |> .m(a)` is `x.m(a)`.
- **Composition.** On function values, `f.then(g)` and `g.compose(f)` are `|a| g(f(a))`: the
  receiver and the argument are evaluated once, in written order, into fresh locals, and the
  closure calls them (with the labels a call of a labelled function value adds). `g` takes one
  argument; `f` any number.
- **`where`.** `fn f(…) -> T { body } where { let a = …; let b = … }` places the `let`s at
  the start of the body, in written order, after the parameters are bound: they see the
  parameters and the earlier bindings, and the body sees them all. Evaluation is strict, so the
  bindings must be effect-free, as a constant is (`C0016`, which also refuses calling a function
  value there): eager evaluation is then unobservable but for its steps and an error a binding
  raises.
- **`unwrap_or`.** `x.unwrap_or(d)` and `maybe.unwrap_or(x, d)` on an option are `x ?? d`, lazy
  in `d` (chapter 06, `maybe`); `maybe.unwrap_or` cannot be used as a value (`C0052`).

## Errors

### Decision R7: exceptions with a closed set of kinds

Effects fail often and for reasons a harness must tell apart (the user declined; the test
failed; the model returned garbage; the budget ran out). Ratio uses exceptions so that the common
path stays short, with a **closed** set of kinds so that `catch` arms are exhaustive and every
failure has a known shape.

```ratio
type Error = {
  kind: ErrorKind,
  message: Untrusted<Str>,     // may quote tool or model output
  data: Json,                  // kind-specific details, documented per kind
  site: Site,                  // file, line, column, frame path (untrusted names)
}
```

| `ErrorKind` | Raised when | Catchable |
| --- | --- | --- |
| `Denied { by }` | A call was refused: `by` is `rule`, `mode`, `floor`, `user`, `hook`, `profile`, `attenuation`, `unattended`, `secrecy` or `sees` | Yes |
| `ToolFailed` | A tool ran and reported failure (`data`: tool, exit code, output excerpt) | Yes |
| `ModelFailed` | An endpoint error, an empty reply, a refusal, or a reply that could not be parsed as tool calls | Yes |
| `RateLimited` | A usage limit the session's resume policy chose not to wait out | Yes |
| `SchemaMismatch` | Structured output or `json.decode` did not match the schema after repairs (`data`: violations; a violation may be a `Quote` not found in the evidence, with a pointer and a fixed message, chapter 05) | Yes |
| `Budget { which }` | `tokens`, `cost`, `steps`, `wall`, `model_calls`, `tool_calls`, `depth`, `call_depth`, `heap`, `width` ran out | Only outside the scope whose budget ran out |
| `Timeout` | A `with timeout` or a `timeout:` argument elapsed | Yes |
| `Cancelled` | The session was stopped for good, a `race` sibling won, a `par` sibling failed, or a `par_fold` stopped | No (observed by `defer`) |
| `Assertion` | `assert` failed | Yes |
| `NotFound` | A named thing does not exist (file, memory, agent, harness, model) | Yes |
| `Invalid` | A bad argument, an out-of-range index, an integer overflow, a malformed regex | Yes, except a branch-restriction violation (below) |
| `Unsupported` | The backend cannot do what was asked (logprobs on an endpoint without them) | Yes |
| `Replay` | A replay run diverged from its tape | No |
| `Question { question, options }` | A callee needs an answer it cannot get (chapter 04) | Yes |
| `User { tag }` | `raise fail("tag", message)` | Yes |

```ratio
let report = try {
  tools.run_command("cargo test -q", check: true)
} catch {
  e if e.kind is ToolFailed => json.decode::<CommandResult>(e.data),
  e if e.kind is Denied => raise fail("no-tests", "running tests was refused"),
}
```

`try { … } catch e { … }` binds the error for a single arm. Uncaught kinds in an arms form
propagate. `result(|| expr)` evaluates `expr` and returns `Result<T>` (`Ok { value }` or
`Err { error }`), which is how fan-out collects per-branch outcomes without stopping at the first
failure.

**`?`.** `e?`, for `e: Result<T>`, is `either.or_raise(e)`: the `Ok` value, or exactly
`raise e.error` (the error value gains the `Result`'s own labels). It is the bridge back from
`Result` values to raised errors, as `result` is the bridge the other way: `result(|| r?)`
equals `r` in value. Being a raise, it behaves as one everywhere: in a closure it leaves the
closure's call (a `list.map` stops there), in a `par` or `par_map` branch it fails the branch,
in `par_fold`'s `step` it turns an `Err` outcome into fail-fast, and inside `result(|| …)` it is
caught back into an `Err`. Only a `Result` takes it (`C0048`): an option has no error to raise
(`x ?? d`, `x.ok_or(err)?`). Its charge is the call and the `const` built-in.

**Chain blocks.** A `do` block holding a bind (`pattern <- e`, chapter 02, rule 13) chains
`Result`s or options: `do { a <- f(x); b <- g(a); h(b) }`.

- Its kind is its first bind's source's: `Result<_>` or an option; every bind must be of that
  kind (`.ok()`, `.ok_or(err)` convert), else `C0049`.
- It desugars to `either.and_then(e1, |p1| { s1…; either.and_then(e2, |p2| { s2…; Ok { value:
  e } }) })`, the statements before the first bind running first (`maybe.and_then` and a bare
  `e` for an option chain, where an option value passes through: `T??` is `T?`). A closure body
  is a block only when statements stand between its bind and the next. A bind's pattern, like
  a `for` pattern and a closure parameter, must be irrefutable (`C0010`).
- It ends with its value, an expression after its last bind (`C0049`). A `Result` chain's
  value that is itself a `Result`, and a value of the chain's kind dropped anywhere in it (a
  statement, a branch of an `if` without `else`, a loop body), are refused (`C0050`): bind it
  (`_ <- e`) or ignore it (`let _ = e`), so no `Err` is dropped silently.
- Raises inside propagate as raises: the chain short-circuits on `Err` values (and `none`)
  only; wrap it in `result(|| …)` to reify those too. `return` keeps its meaning of leaving the
  function, so it may not appear in a chain block, nor `break` or `continue`; a `var` declared
  before a bind is captured by value by the closures after it, and assigning it after the bind
  is refused, naming the bind.
- Each `and_then` adds its receiver's own labels, so the chain's result carries the labels of
  every bind that decided it.

**Equivalence (E-7 to E-9).** Four spellings of one computation: A, the chain block; B, its
combinators; C, `result(|| { let a = f(x)?; let b = g(a)?; h(b) })`; D, explicit `match`es.
When no expression raises, their values are equal and the first failing step, in written order,
returns its `Error` unchanged (kind, message, data, site) in all four; A and B are one IR, so
their labels and steps are equal exactly; B's labels contain C's, which contain D's (equal when
the final value depends on every bound value). When an expression raises, A, B and D propagate
the raise and C returns it as an `Err`. `x.unwrap_or(d)` is `x ?? d` in value, labels and steps
(E-8). `either.traverse(xs, f)`, `result(|| list.map(xs, |x| f(x)?))` and the loop pushing
`f(x)?` inside `result` agree on value and on the first failing index, and none calls `f` after
it (E-9).

**The guarded-effect lint and these forms (`C0039`).** The forms hide a branch inside a call,
and the lint sees it: the callback of a branching combinator (`either.map`, `and_then`,
`map_err`, `or_else`, `unwrap_or_else`, and the `maybe` rows with a callback) is guarded by its
receiver, a model-only guard when the receiver is derived; the statements after a `?` on a
derived `Result` are guarded by it; a chain block follows from its desugaring (what follows a
bind is guarded by its source); in a comprehension an `if` clause guards its element and every
later clause, and the `for` patterns' bindings are derived, as closure parameters are.

**Budgets cannot be swallowed where they run out.** A `Budget` error raised because the budget of
a scope ran out (a harness call's, or a `with { budget: … }` block's) cannot be caught inside that
scope, only by the code that opened it. When a scope's cap equals what its enclosing scope has
left, the enclosing scope's is the one that ran out (the outermost of equal caps binds).

**Cancellation cannot be swallowed.** `Cancelled` passes through `catch`. `defer { … }` blocks run
on every exit from their scope (normal, error, cancellation) in reverse order; a `defer` block may
make effects that release resources (`command_stop`), and those effects are exempt from
cancellation but bounded by a 10-second grace period. They are also exempt from the drain fence
(below), so a write made in a `defer` block may run concurrently with an outstanding drain:
`defer` blocks are for releasing resources, not for writing.

## Concurrency

### Decision R8: structured concurrency only

Concurrency serves fan-out: several critics, several samples, several searches, several
independent tool calls. Ratio offers it only in forms whose lifetimes nest in the code:

| Form | Value | Semantics |
| --- | --- | --- |
| `par { a; b; c }` | `(A, B, C)` | Runs the expressions concurrently; returns their values in written order. If one raises, the others are cancelled and the error propagates |
| `par_map(xs, f, limit: n)` | `[B]` | Applies `f` to each element with at most `n` running at once (default 4); results by index; fail-fast like `par` |
| `par_map_settled(xs, f, limit: n)` | `[Result<B>]` | As `par_map` but never fails fast; every element gets a result |
| `race { a; b }` | common supertype | Returns the first to finish successfully; cancels the rest; if all fail, raises the failure of the **first branch in written order** |
| `par_fold(xs, f, init: a, step: s)` | `Folded<A>` | Runs `f` over `xs` as `par_map` does and delivers each outcome, with its index, to `step` one at a time; stops early, cancelling the rest, when `step` returns `Stop` (chapter 06, `control`) |
| `with timeout d { … } else { … }` | block's type | Cancels the block after `d`; runs `else` instead, or raises `Timeout` without one |
| `agents.spawn(…)` | `Task<T>` | An engine subagent; the only thing that can outlive its creating scope (chapter 06, `agents`) |

**Branch restrictions.** Inside a branch of `par`, `race`, `par_map`, `par_map_settled` or
`par_fold`, inside `par_fold`'s `step` (which runs in the caller while branches are live), and in
any function or harness these call, the checker forbids, and the interpreter refuses with
`Invalid`:

- assigning to any `var` declared outside the branch (closures already capture by value; this
  rule also covers `par { … }` blocks, which are not closures);
- `state.set`, `state.update` and `state.reset`;
- appending to, or running a model on, a conversation that was not created inside the branch (for
  `step`, inside that `step` call).

The checker does not yet refuse the first rule (`var`s assigned inside a branch); the interpreter
does, at run time. The checker refuses the second as `C0040`: a state write written in a branch or
in `step`, or a function or harness called there that writes state, directly or through what it
calls (a function value made outside the branch is refused at run time only). A violation is a defect of the program, not a recoverable failure: its
`Invalid` is fatal to the evaluation, and no `catch`, `result` or sibling `race` branch can
swallow it.

**Implementation model.** All branches of a frame tree run on the agent's own task as futures; the
interpreter has no threads. Pure evaluation is cooperative, yielding at every 1,000-step
checkpoint (chapter 01); effects are where branches interleave, and the host runs them
concurrently (chapter 10: `Host` takes `&self`).

**Determinism.** Results are combined in program order. The outcomes that depend on timing are
**scheduling choices**, and each is an event on the tape's turn sequence (chapter 01): which
`race` branch won; which `par` branch failed first; whether a `timeout` fired; the cancellation
point of every cancelled branch, whatever cancelled it (a `race` loss, a failing `par` sibling, a
`par_fold` stop, a fired timeout, a steps exhaustion in a sibling), recorded as
`(effect index, step count)` within the branch; how each cancelled call ended (below); timer
readings (`time.now`, `time.since`, `eval.timer`); cache events (`cached`, `memo`, `once`,
chapter 06); `par_fold`'s deliveries in completion order; and budget admissions, refusals and
readings (chapter 04). In replay, cancelled branches replay their recorded effects and are
cancelled at the recorded point, so the same effects are consumed in the same order, and replay
checks every event against the tape alone.

**Width and admission.** At most `limits.width` branches **run** at once per frame tree
(default 16). A branch runs while it is evaluating or awaiting a host effect (a model or tool call,
`agents.await`, `time.sleep`, `rate_limit`). A branch that waits for anything else, its own child
branches or a single-flight cache producer (chapter 06, `control`), is **parked** and releases its
slot; when its wait ends it takes a slot back ahead of other waiters. Every slot holder therefore
awaits only evaluation or host effects, which complete without any other branch's help, so nested
fan-out never deadlocks on the width. Branches waiting for a slot start in lexicographic order of
their branch paths (chapter 01): program order, depth first. The `limit:` of `par([…])`,
`par_map`, `par_map_settled` and `par_fold` is a per-construct cap inside the width, and the
parallel built-ins (`model.generate_n`, `think.self_consistency`, `think.best_of`, `think.debate`,
`think.beam_search`) count against the width the same way. Admission changes only when branches
start, never keys or results, and is not recorded. Every branch draws on the same budgets as its
frame; a scoped budget block inside each branch gives each its own share (chapter 06, `control`).

**Cancellation** reaches a branch at its next effect boundary or at its next 1,000 steps,
whichever is first. A model request in flight is aborted. A background process the branch started
is stopped unless it was handed out of the scope. A tool call in flight ends by its tool's
**cancellation class** (chapter 06, `tools`):

- an `abort`-class call is stopped at once and the host acknowledges it; a call that had already
  reached a remote server (`web_*`, MCP) is recorded `abandoned` rather than `aborted`, because the
  remote side may still act on it; a call the host has not acknowledged within `ABORT_GRACE`
  (30 s) is recorded `unacknowledged`, charged all it reserved, and its scope returns;
- a `drain`-class call runs to completion (or to its deadline) and its result is discarded;
- a call still waiting for an approval or a `tool.before` hook is **withdrawn**, whatever its
  class. The host resolves a withdrawal racing the user's answer atomically: either the answer is
  taken first (the call is approved, starts, and is then cancelled by its class) or the withdrawal
  is (the call never runs). An answer that arrives for a withdrawn prompt is discarded entirely,
  including any "allow for this session" choice in it, and is never remembered as a denial.

None of these outcomes is returned to the program; each is an event on the turn sequence with the
call's key (and, for a drained call, the digest of its discarded response), and replay verifies
that the same calls end the same way.

**Deadlines.** Every host effect carries a deadline: the earliest of the enclosing `with timeout`
deadlines and the end of the frame's `wall` budget, measured from the start of the evaluation. The host bounds the call by it (request
timeouts for models and MCP calls; `run_command`'s effective timeout is the smaller of its
argument and the time left), so a command is killed when an enclosing timeout fires, exactly as
its own timeout would kill it. A response caused by a deadline (`Timeout`, or `timed_out: true`
from `run_command`) is recorded like any other. Replay ignores deadlines.

**The drain fence.** An **outstanding drain** is a `drain`-class call that was running when its
scope was cancelled and that the cancelled scope left running; a `drain`-class call in flight in a
live scope is an ordinary call. A cancelled scope completes as soon as its `abort` calls have
acknowledged; it does not wait for its outstanding drains. They are **re-parented** to the nearest
enclosing frame that is not itself being cancelled (or to the turn, when every frame is), an event
on the turn sequence; their reservations already sit on that frame's ledgers and its ancestors',
so only ownership moves, and harness frames inside the cancelled scope close at once. The owning
frame's **drain fence** then holds back, until its outstanding drains have finished:

- the frame's own close (its harness call cannot return);
- every later `drain`-class call anywhere in the same frame tree, which waits before it starts, so
  a new write never races a stale one;
- the completion of the turn.

Each outstanding drain keeps its reservation until it finishes and is then debited its actual
charge, so cancellation never yields free or unbounded spend. Effects in `defer` blocks and
`tools.command_stop` never wait behind the fence: they release resources, and stopping a stuck
process must not queue behind the call it would end. The fence cannot deadlock: every outstanding
drain is already running in the host (a call waiting for approval was withdrawn, not drained) and
finishes within its finite bound (chapter 10, host contract) without any action by the program,
and the calls the fence holds back have not started.

**Session stop** is not cancellation: `session.control stop` drains every in-flight tool call
whatever its class and holds the interpreter future (chapter 01).

Rejected: unstructured `spawn`/`await` of local tasks. Lifetimes escape the code, cancellation
and budgets become guesswork, and a forgotten task keeps spending after the turn ends.

## Modules and imports

- A **package** is its entry file and the files it imports. A file is a module; its `pub` items
  are visible to importers, everything else is private.
- `import "./lib/critics.ratio" as critics` imports a file by path, relative to the importing
  file. The path must stay inside the package's **source root** (the folder its entry file was
  found in); `..` that leaves it, absolute paths, and symbolic links are refused.
- An import binds its alias; without an alias or a list, the last word of its name or its file
  name; `{ a, b }` binds those public items, and the module only with an alias. `pub` does not
  apply to imports. A path's components hold only ASCII letters, digits, `_`, `-` and `.`, none
  ending in a dot or naming a device (`con`); paths differing only in case are refused. A package
  name is ASCII identifiers (letters, digits and `_`; not keywords) joined by `.`, so every
  package can be named in an import, and a plugin name one such identifier; each is at most 128 bytes and never
  a device name.
- `import std:debate`, `import user:critics.strict`, `import plugin:acme/review` import a
  registered package by **source-qualified name**; `@"^1.2"` pins a semver range (`^`, `~` or
  `=` with one to three numbers, `=` needing three), checked against the package's `meta`
  `version`. A bare name (`import debate`) resolves to `std`, then `user`: a lower-trust package
  never shadows a higher-trust one, and a plugin, project or authored package is reached only by
  its qualified name.
- The standard library modules (`model`, `think`, `tools`, `agents`, `memory`, `context`,
  `session`, `state`, `data` and its submodules, `control`, `eval`, `meta`) are in scope in every
  file without an import. The `data` submodules (`text`, `list`, `map`, `json`, …) are also in
  scope by their short names. Method syntax `x.f(a)` resolves to the module of `x`'s type first,
  then to a function `f` in scope whose first parameter accepts `x`.
- Import cycles are errors. Name resolution is lexical: a local binding shadows an import, which
  shadows the prelude; the checker warns on shadowing a standard module or `trust`, `as_task`
  or `declassify`.
- **Trust follows source.** A package may import only the standard library, built-in (`std`)
  packages, files in its own source root, and registered packages as follows: a user package may import user, plugin and project packages by qualified
  name; a plugin package only `std` and its own plugin's; a project package only `std` and its own
  project's; an authored package only `std` and authored packages of the same area.

## Persistent state

A package may declare one `state`:

```ratio
state: { rejections: Map<Str, Int>, plan: Untrusted<Plan>? } = { rejections: {}, plan: none }
```

- The type must be schema-able and contain no handles. The initialiser is a constant expression.
- `state.get()` returns the current value; `state.set(v)`, `state.update(|s| …)` and
  `state.reset()` replace it. Changes are visible at once in the turn and are written when the
  turn ends: one `ratio_state` event with the JSON and the type digest, if the value changed.
- State belongs to **one agent**: the session root's for a `@turn` entry; each subagent's own for
  a `@task` entry. A frame reads it only if its `sees` includes `state` (chapter 04).
- At most 64 KiB of JSON. A larger value raises `Invalid` at `state.set`.
- A replay writes no state, and reads state from the replaying session's store only, never from
  a tape: the tape records the digest of the stored state the turn started from, and a replay from
  a store holding anything else diverges (chapter 01).
- On resume after a restart, the newest `ratio_state` event is read back. A branch or a rewind of
  the conversation keeps the state as of its cut point.
- **Type changes.** When the stored type digest equals the declared type's, the value is used.
  Otherwise the JSON is decoded as `Untrusted<T>` of the declared type: if `T` contains no trusted
  text (every text position is already untrusted), that value is used; otherwise the state is
  reset to the initialiser with a notice. Stored untrusted text never comes back as trusted.

The same digest rule keys caches: `cached` and `once` entries are keyed by `(package, key, type
digest)`, so a value cached as `Untrusted<Str>` is never returned where a `Str` is expected.
Caches keep secrecy labels too: a session-scoped entry (`ratio_cache`) stores the labels of every
leaf with the value and a hit restores them, so a value cached while labelled comes back labelled
in a later turn or a resumed session; and a hit that would deliver a labelled value to a frame
whose `sees` lacks `secrets` raises `Denied { by: sees }` (chapter 04).

## Tests

`test "name" { … }` blocks run for `ratio test` (chapter 10), `imperium harness test` and
`harnesses.check` with `test: true`, all through the library's runner (`ratio::test::run`), so
all three report the same results. Tests never run in a session.

**The test build.** Lowering with tests lowers each block as a nullary function of the module it
is written in (so it sees that module's private items), in the item slot the block occupies,
marked as a test: the **overlay**. The canonical serialisation leaves the overlay out, so the IR
hash, the closure hash and every effect key are those of the build without tests; the overlay's
nodes are numbered after every node of the package (from its last index plus one, modules in the
canonical order of their paths, blocks in source order), so every package node keeps its site
id. Adding or editing a test never changes a package hash. The overlay has its own digest; the
**build hash** is `sha256(IR hash ‖ closure hash ‖ overlay digest)`. Tests of a module other than the entry
are collected too, and named `<module path>::<name>`; tests are reported in module order, then
source order.

**What a test runs in.** Each test is the entry of a session at the path `test@<index>`, with
chapter 07's default limits, no budget but what its `with` blocks set, unattended (so
`session.ask` and `think.clarify` raise `Question`), `sees` only `secrets` (so a test can hold a
labelled value and check where it may go; a test has no authority, so nothing widens), and the
seed `sha256("ratio-test" ‖ build hash ‖ name)`. Every effect is answered by the **testing host**
from the test's own script (chapter 06, `eval`): model calls from `eval.script_model`, tools from
`eval.script_tool` (no tool ever runs; a tool call with no scripted result fails the test),
typed subagents from `eval.script_agent` (no agent ever runs; an unscripted call fails the test,
and `eval.agent_calls` reads what each call asked, as the host received it),
fixtures and goldens from the package's folders. Its wall clock starts at 2026-01-01T00:00:00Z at
the start of each test and of its replay and advances a millisecond at every reading; its
timers fire at once. Its models are hosted (a labelled prompt to one is refused), except those
named `local` or `local:<name>`, which are local. It answers `trust` and `as_task` with the
value, so tests do not exercise an engine's trust-site policy.

**Ordering under concurrency.** A script call (`eval.script_model`, `eval.script_tool`,
`eval.script_agent`), or `eval.agent_calls`, made in a
concurrent branch (`par`, `race`, `par_map`, `par_map_settled`, `par_fold`, or a built-in's
branches) raises `Invalid`: scripts are written at the test's top level. A model or tool call
made in a concurrent branch takes only a reply that names it (by `when`, `attempt` or `sample`);
when none does, or several that differ do, the test fails ("script this call with `when`"). So
which branch gets which reply never depends on timing.

**Outcome.** A test passes when it returns, the script answered every call, every `eval.golden`
matched, every `eval.expect` passed and, with `--strict-script`, every scripted reply and result
was used. It fails on an uncaught error (its kind, message and site), an unanswered call, a
golden mismatch (a line diff, cut at 200 lines) or the first failed expectation. **Every test
runs twice:** recorded into an in-memory tape, then replayed from it under a permuted completion
order against a fresh testing host; the outcome, the step total and every recorded decision must
agree, else the test fails as `nondeterministic`.

# `data`: values and text

The data modules are pure unless a row says otherwise: they cost interpreter steps, by the cost
class below, and nothing else. They are in scope
by their short names (`text.trim(s)`, `list.map(xs, f)`), and every function whose first
parameter is a value of the module's type can be called as a method (`s.trim()`, `xs.map(f)`);
a method of the receiver's module wins over a user function of the same name.

**Taint in signatures.** `S` stands for `Str` or `Untrusted<Str>`: a function given untrusted
text returns untrusted text (chapter 03), and a function returning only scalars returns trusted
scalars. `T`, `K`, `V` are type parameters.

**Needs** is `pure` for every row except where the Fails column also says `effect` (and the
[`formal`](#formal) rows, which have a Needs column of their own). `Num` stands
for any of `Int`, `Float`, `Duration` and `Money` where the operation is meaningful (the checker
rejects, say, `Money * Money`).

| Submodule | Covers | Built-ins |
| --- | --- | --- |
| [`text`](#text) | Strings | 45 |
| [`re`](#re) | Regular expressions | 9 |
| [`json`](#json) | JSON, schemas, pointers, patches | 14 |
| [`list`](#list) | Lists | 50 |
| [`map`](#map) | Ordered maps | 15 |
| [`math`](#math) | Numbers and statistics | 27 |
| [`rand`](#rand) | Seeded, recorded randomness | 7 |
| [`time`](#time) | Clock, durations, dates | 12 |
| [`hash`](#hash) | Digests | 4 |
| [`diff`](#diff) | Diffs and patches | 5 |
| [`template`](#template) | Logic-less templates | 2 |
| [`vec`](#vec) | Embedding vectors | 7 |
| [`path`](#path) | Path strings | 8 |
| [`url`](#url) | URLs | 5 |
| [`codec`](#codec) | Base64, hex, CSV | 6 |
| [`either`](#either) | Combinators on `Result<T>` | 13 |
| [`maybe`](#maybe) | Combinators on options `T?` | 9 |
| [`formal`](#formal) | Evaluating formal objects | 1 |

## Cost classes and representations

Each pure built-in has a **cost class** and is charged `1 + ⌈w / 64⌉` steps, where `w` is the
class's work over the size n of its inputs (characters of text, elements of lists, entries of
maps, nodes of JSON) and the size m of its output. Callbacks charge their own steps as any code
does.

| Class | Work `w` | Built-ins |
| --- | --- | --- |
| `const` | 1 | `text.len`, `text.is_empty`, `list.len`, `list.is_empty`, `list.first`, `list.last`, `map.len`, `map.is_empty`, `json.type_of`; every `math` built-in on scalars (`abs`, `sign`, `min`, `max`, `clamp`, `floor`, `ceil`, `round`, `trunc`, `to_float`, `sqrt`, `pow`, `exp`, `ln`, `log2`, `log10`, `is_nan`); `time.add`, `time.diff`, `time.date`, `time.duration`, `time.seconds`, `time.show`; every `either` and `maybe` built-in but the two that walk a list, which are `linear` (`either.map`, `either.and_then`, `either.map_err`, `either.or_else`, `either.unwrap_or`, `either.unwrap_or_else`, `either.or_raise`, `either.ok`, `either.is_ok`, `either.is_err`, `either.zip`, `maybe.map`, `maybe.and_then`, `maybe.or_else`, `maybe.unwrap_or_else`, `maybe.ok_or`, `maybe.filter`, `maybe.zip`, `maybe.is_some`, `maybe.is_none`), whose callbacks charge their own steps |
| `log` | ⌈log2(n + 1)⌉; for a map built-in, times the key's size \|k\|, since every comparison walks the key (so are `m[k]`, `k in m` and `m[k] = v`) | `list.push`, `list.get`, `list.insert`, `list.remove_at`, `list.slice`, `list.take`, `list.drop`, `list.concat`, `map.get`, `map.has`, `map.set`, `map.remove`, `map.update` |
| `nlogn` | n · ⌈log2(n + 1)⌉; where a built-in compares whole elements (`list.sort`, `list.unique`, `map.from`) n is their total weight W, since every comparison walks the values; `list.sort_by`, `list.unique_by`, `list.group_by` and `map.count_by` add W · ⌈log2(n + 1)⌉ for keys of total weight W | `list.sort`, `list.sort_by`, `list.unique`, `list.unique_by`, `list.group_by`, `map.from`, `map.count_by`, `math.median`, `math.percentile`, `math.mode`, `vec.top_k` |
| `product` | n₁ · n₂ + c₁ + c₂: the product of the sizes of its two inputs (lines for `diff.lines` and `diff.unified`, words for `diff.words`, nodes for `json.diff` and `json.validate` (the instance's and the schema's), and for `json.patch` the document plus the operations against the operations, since each operation may copy a path through the document; characters for `text.similarity`; for a `re` built-in, the text's characters plus one and the compiled pattern's size, under [`re`](#re), where an iteration's later work and the output are debited as they are done) plus the character counts c₁ and c₂ of both inputs, all debited before running | `text.similarity`, `diff.lines`, `diff.words`, `diff.unified`, `json.diff`, `json.validate`, `json.patch`, `re.is_match`, `re.find`, `re.find_all`, `re.captures`, `re.captures_all`, `re.replace`, `re.replace_all`, `re.split` |
| `output` | m; for `text.pad_start` and `text.pad_end`, plus the fill's characters | `list.range`, `list.repeat`, `text.repeat`, `text.pad_start`, `text.pad_end` |
| `linear` | n + m | Every other pure built-in of this page (for example `list.map`, `list.scan`, `list.filter`, `text.split`, `text.contains`, `text.replace`, `json.parse`, `hash.stable`, `template.render`) |

**Charged before running.** The part of a charge that follows from the arguments (the class's
work over the input sizes, and for `output` built-ins the output size the arguments fix) is debited
before the built-in runs; when it exceeds the steps left, the built-in raises
`Budget { which: steps }` without running, so a `product` built-in over large inputs never runs
unpaid. A `linear` built-in's output part is debited when it returns.

Text concatenation and string interpolation are charged `linear` in the result; build long text
with `text.join` or a prompt rather than by repeated concatenation. A prompt's `include` is
charged `linear` in the sections and values it copies. Where a built-in compares or walks values
(`list.contains`, `assert_eq`, `text.show`), their size is their weight (chapter 07, "Resource
limits"), not their element count.

**Charges never depend on representation state.** An implementation may update a uniquely owned
value in place, but uniqueness depends on how long sibling branches hold references, which is
timing; charges depend only on sizes, so they are deterministic (chapter 07).

**Loops and built-ins.** A **canonical loop** of a vectorised form is the loop this chapter
would write for it: index order, one call of the callback per element, the accumulator updated
with the same operator, stopping where the built-in stops (`any`, `all`, `find`, `take_while`).
A built-in is compared with its canonical loop on the same arguments, and an implementation must
keep these relations (the equivalence corpus, `conformance/equiv/`, tests them):

- **Values (E-1).** The results are structurally equal for `list.map`, `map_indexed`, `filter`,
  `filter_map`, `flat_map`, `fold`, `reduce`, `find`, `find_index`, `any`, `all`, `count`,
  `partition`, `take_while`, `contains`, `index_of`, `sum`, `min`, `max`, `min_by`, `max_by`,
  `scan`, `zip_with`, `zip`, `enumerate`, `flatten`, `reverse`, `unique`, `unique_by` and `group_by`; `map.keys`,
  `values`, `entries`, `map_values`, `filter` and `count_by`; and `vec.dot`, `vec.add` and `vec.mean`. (The
  sorts, slices and constructors have no canonical loop.) `Float` results are bit-identical,
  because both sum in index order with plain IEEE 754 binary64 operations and no fused
  multiply-add. A built-in whose row names a summation method gives the bits of that method in
  index order (`math.mean`, `variance`, `stdev`, `softmax`, `entropy`, `vec.norm`, `normalize`,
  `cosine` and `vec.top_k`; see `math` and `vec` below); every other `Float`
  aggregate gives the bits of the naive index-order loop. Those methods differ from a naive loop
  but are still deterministic: a fixed order of plain binary64 operations, the same bits on
  every machine and in replay (E-2).
- **Labels (E-3).** The built-in's labels contain the loop's, at every level: the result's own
  labels, each element's, and the summary. They are equal when the loop takes no decision on a
  labelled value (no `if`, `match`, `while` condition, `break` or `continue` decided by a
  labelled value) and the container has no labels of its own. The built-in carries more in
  exactly two cases, both implicit flows the loop does not track: (a) the labels of callback
  results that decided a choice (`filter`, `find`, `any`, `all`, `count`, `partition`,
  `take_while`, the sort keys); (b) the container's own labels on an empty or length-dependent
  result (`list.sum([])` carries the list's own labels; the loop's `0` does not). Case (a) is
  an implicit flow only when the loop decides by a statement (an `if` that assigns inside its
  branch, a `break`): a loop that assigns the value of a branch (`out = if p(x) { … } else
  { out }`, `n = match … { … }`) tracks the labels that decided it (chapter 03, *Implicit flows
  in values*), and its labels equal the built-in's (corpus pairs 33a and 33b). A pure
  aggregate's result carries `xs.quick()`, which equals the union of what the loop's accumulator
  collects for a non-empty list.
- **Errors (E-4).** The same error **kind** is raised at the same **element**: the first, in
  index order, whose callback or operation fails, and nothing after it runs. Messages and
  sites may differ. Three budgets are exempt, because the forms are charged differently:
  `Budget { which: steps }` (a built-in debits its class charge before its first callback, so
  it can raise earlier when the charge does not fit, or later when its per-element steps are
  fewer, and effects made before the raise may differ); `Budget { which: heap }` (the forms
  allocate differently, so the point of exhaustion may differ); and `Budget { which:
  call_depth }` (a built-in may count its own call, so a callback may run one call deeper than
  a loop body and raise where the loop does not; a built-in never exhausts the depth later than
  the loop). `par_map` and `par_fold` raise the first failure in the turn sequence (recorded,
  chapter 04), which equals `list.map`'s when at most one element fails; `par_map_settled`
  returns every outcome by index.
- **Steps (E-5).** For a pure built-in with canonical loop `L` over `n ≥ 1` elements and charge
  weight `w`, the steps are `1 + ⌈w/64⌉` (plus `⌈m/64⌉` for a `linear` output of `m`), at most
  the loop's, since the loop pays `n + 1` iteration steps and at least a pattern and a body node
  per element. For a callback built-in the steps are at most the loop's plus
  `1 + ⌈n/64⌉ + ⌈m/64⌉`: the callback's nodes replace the loop body's, and its parameter
  patterns cost what the loop's pattern and iteration step cost. Both stay within the work bound
  of chapter 07.
- **Determinism (E-6).** Every form's value, labels, steps and heap peak depend only on the
  program, its data and the engine version. Offloading and implementation optimisations change
  no value, label or step; they may change heap peaks within stated bounds, so a `Budget {
  which: heap }` point on a tape is valid for the engine version that recorded it. `par_map` and
  `par_fold` record what depends on timing (chapter 04).
- **Chains (E-7).** `either.and_then(f(x), |a| either.and_then(g(a), |b| Ok { value: h(b) }))`,
  `result(|| { let a = f(x)?; let b = g(a)?; h(b) })` and explicit `match`es compute the same
  value when no expression raises, and the first failing step, in written order, returns its
  `Error` unchanged (kind, message, data and site). The combinator form's labels equal the
  `match` form's (each `and_then` adds its receiver's own labels, and each `match` the own
  labels of the variant its patterns examined, chapter 03), and contain the `result` form's;
  all three are equal when the final value depends on every bound value. When an expression raises, the combinators and the `match`es
  propagate the raise and `result` returns it as an `Err`.
- **Options (E-8).** `x.unwrap_or(d)` is `x ?? d`: lazy in `d`, and the same in value, labels
  and steps (one IR). `maybe.map(x, f)` equals `if let v = x { f(v) } else { none }` in value and
  labels: the `if let` examines whether `x` is present, so its value carries `x`'s own labels, as
  `maybe.map`'s does (chapter 03, *Implicit flows in values*).
- **Lists of results (E-9).** `either.traverse(xs, f)`, `result(|| list.map(xs, |x| either.or_raise(f(x))))`
  and the loop that pushes `f(x)?` inside `result` agree on the value and on the first failing
  index, and none calls `f` after it. `either.sequence(list.map(xs, f))` agrees on the value
  but calls `f` on every element.

**Representations.** The charges rest on these, which every implementation must provide, with its
work per built-in within a constant factor of the built-in's class:

- lists are persistent vectors with O(log n) push, get, set, slice and concatenation (a relaxed
  radix-balanced tree);
- maps are persistent ordered maps with O(log n) get, set and remove and in-order iteration;
- records have a fixed layout with O(1) field access (their types are static);
- `Str` is immutable UTF-8 that caches its character count and an all-ASCII flag, so `text.len`
  is O(1) and character-indexed slicing of ASCII text needs no scan;
- every container keeps a **label summary**: a bit set whenever any leaf inside it may carry a
  secrecy label, maintained on construction. The bit may be set when no leaf is labelled (after the
  labelled part was sliced away, say) but is never clear when one is, so a clear bit lets the sink
  guard and the `sees` check skip the value in O(1), and a set bit falls back to scanning the
  leaves. Debug builds also scan at every sink and assert that the scan agrees with the bit. Leaf
  labels (chapter 03) keep their meaning; the summary is representation only.

## `text`

Lengths and indexes count Unicode scalar values. Case mapping is Unicode's default, locale-free.

| Built-in | Signature | Semantics | Fails with |
| --- | --- | --- | --- |
| `text.len` | `(s: S) -> Int` | Number of characters | — |
| `text.is_empty` | `(s: S) -> Bool` | `len == 0` | — |
| `text.lower` | `(s: S) -> S` | Lower case | — |
| `text.upper` | `(s: S) -> S` | Upper case | — |
| `text.trim` | `(s: S) -> S` | Removes leading and trailing whitespace | — |
| `text.trim_start` | `(s: S) -> S` | Removes leading whitespace | — |
| `text.trim_end` | `(s: S) -> S` | Removes trailing whitespace | — |
| `text.contains` | `(s: S, part: S) -> Bool` | Substring test | — |
| `text.starts_with` | `(s: S, prefix: S) -> Bool` | Prefix test | — |
| `text.ends_with` | `(s: S, suffix: S) -> Bool` | Suffix test | — |
| `text.find` | `(s: S, part: S, from: Int = 0) -> Int?` | Index of the first occurrence at or after `from` (a negative `from` counts as 0) | — |
| `text.rfind` | `(s: S, part: S) -> Int?` | Index of the last occurrence | — |
| `text.count` | `(s: S, part: S) -> Int` | Non-overlapping occurrences | `Invalid` (empty `part`) |
| `text.slice` | `(s: S, start: Int, end: Int? = none) -> S` | Characters `start..end`; negative indexes count from the end; clamped to the string | — |
| `text.truncate` | `(s: S, max: Int, marker: Str = "…") -> S` | At most `max` characters including the marker, cut at a character boundary | `Invalid` (`max` < marker length) |
| `text.split` | `(s: S, sep: S, limit: Int? = none) -> [S]` | Splits on every `sep` (at most `limit` parts) | `Invalid` (empty `sep`, `limit` below 1) |
| `text.split_once` | `(s: S, sep: S) -> (S, S)?` | Splits at the first `sep` | — |
| `text.lines` | `(s: S) -> [S]` | Splits on `\n` and `\r\n`; no trailing empty line | — |
| `text.words` | `(s: S) -> [S]` | Splits on Unicode whitespace, dropping empties | — |
| `text.chars` | `(s: S) -> [S]` | One string per character | — |
| `text.join` | `(parts: [S], sep: S = "") -> S` | Joins with a separator | — |
| `text.replace` | `(s: S, from: S, to: S) -> S` | Replaces every occurrence | `Invalid` (empty `from`) |
| `text.replace_first` | `(s: S, from: S, to: S) -> S` | Replaces the first occurrence | `Invalid` (empty `from`) |
| `text.repeat` | `(s: S, n: Int) -> S` | `n` copies (result at most 16 MiB) | `Invalid` |
| `text.reverse` | `(s: S) -> S` | Characters in reverse order | — |
| `text.pad_start` | `(s: S, width: Int, fill: Str = " ") -> S` | Left pad to `width` characters, repeating `fill` (an empty `fill` leaves `s` as it is) | — |
| `text.pad_end` | `(s: S, width: Int, fill: Str = " ") -> S` | Right pad to `width` characters, as `pad_start` | — |
| `text.before` | `(s: S, sep: S) -> S` | Text before the first `sep`, or all of `s` | — |
| `text.after` | `(s: S, sep: S) -> S` | Text after the first `sep`, or empty | — |
| `text.before_last` | `(s: S, sep: S) -> S` | Text before the last `sep`, or all of `s` | — |
| `text.after_last` | `(s: S, sep: S) -> S` | Text after the last `sep`, or empty | — |
| `text.strip_prefix` | `(s: S, prefix: S) -> S?` | `s` without the prefix, or `none` | — |
| `text.strip_suffix` | `(s: S, suffix: S) -> S?` | `s` without the suffix, or `none` | — |
| `text.trim_end_matches` | `(s: S, suffix: S) -> S` | `s` with every trailing repetition of `suffix` removed (`"1.00."` without `"."` is `"1.00"`) | `Invalid` (empty `suffix`) |
| `text.dedent` | `(s: S) -> S` | Removes the common leading whitespace of non-blank lines | — |
| `text.indent` | `(s: S, prefix: Str = "  ") -> S` | Prefixes every non-blank line | — |
| `text.wrap` | `(s: S, width: Int = 80) -> S` | Re-flows paragraphs to `width`, never splitting words | — |
| `text.number_lines` | `(s: S, start: Int = 1) -> S` | Prefixes each line with its number and a tab, as `read_file` shows files | — |
| `text.show` | `<T>(v: T) -> S` | A human-readable rendering: text as is, scalars in literal form, records and lists as compact JSON; untrusted if `v` holds untrusted text | — |
| `text.parse_int` | `(s: S) -> Int?` | A decimal integer, surrounding whitespace allowed | — |
| `text.parse_float` | `(s: S) -> Float?` | A decimal or exponent float | — |
| `text.similarity` | `(a: S, b: S) -> Float` | 1 minus normalised Levenshtein distance, 0..1 | — |
| `text.extract_json` | `(s: S) -> Json?` | The first complete JSON object or array in the text (code fences tolerated), trying at most the first 32 `{` or `[`; used by repair loops | — |
| `text.code_blocks` | `(s: S, lang: Str? = none) -> [CodeBlock<S>]` | Fenced code blocks in Markdown, `{ lang?: S, code: S }`, optionally only one language | — |
| `text.locate` | `(source: S, quote: Untrusted<Str>, exact: Bool = false, label: Str = "source") -> Quote?` | The `Quote` for `quote` in `source`, by the match rule of chapter 05, "Quoted fields" (white space, ignorables and curly quotes and dashes folded unless `exact`; case kept; the source as it is and as framing would show it), with `found` of one and `label` as the quote's `label`; `none` when the text is not there, is empty, or is shorter than 4 or longer than 400 characters after normalising. At most 4 MiB of `source` (`Invalid`). The labels of the result, `none` included, are those of `source` and `quote`; it is always untrusted | `Invalid` |
| `text.quote` | `(s: S, label: Str = "data") -> Untrusted<Str>` | The text framed and defused exactly as a `data` section would render it, for building framed text by hand; the result is always untrusted | — |

## `re`

Rust `regex` syntax, in which each search runs in time linear in the input, so no pattern can
hang the interpreter. Patterns are at most 4 KiB and are compiled once per call site.
`Match<S>`, `Captures<S>` and `CodeBlock<S>` take the text type of the call, so the parts of
untrusted text are untrusted. `with` is a keyword, so it is passed by position only.

**Charges.** A `re` built-in is `product`: n₁ is the text's characters plus one and n₂ the
compiled program's size times one plus the capture slots the search tracks (none for
`re.is_match`, the match's span for `find`, `find_all` and `split`, every group's for the
`captures` built-ins and for a replacement that refers to groups); c is the compile work (a few
units per pattern character and the counted compile steps, one per node compiled with every
repeated copy walked again, charged whether or not the pattern was already compiled, and the
steps taken before the refusal for a pattern that does not compile) plus the
characters of the text and of `with`. Iterating (`find_all`, `captures_all`, `replace_all`,
`split`) searches again from each match's end, which a pathological pattern can make quadratic,
as in Rust's `regex`: work past a fixed multiple of the charge is debited as it is done, so the
call raises `Budget { which: steps }` when the steps left cannot pay. The output is debited as it
is built, one unit per element and per character.

| Built-in | Signature | Semantics | Fails with |
| --- | --- | --- | --- |
| `re.is_match` | `(pattern: Str, s: S) -> Bool` | Whether the pattern matches anywhere | `Invalid` (bad pattern) |
| `re.find` | `(pattern: Str, s: S) -> Match<S>?` | The first match, `{ text: S, start, end }` (character indexes) | `Invalid` |
| `re.find_all` | `(pattern: Str, s: S, limit: Int = 1000) -> [Match<S>]` | Non-overlapping matches in order | `Invalid` |
| `re.captures` | `(pattern: Str, s: S) -> Captures<S>?` | Groups of the first match: `{ groups: [S?], named: Map<Str, S> }` | `Invalid` |
| `re.captures_all` | `(pattern: Str, s: S, limit: Int = 1000) -> [Captures<S>]` | Groups of every match | `Invalid` |
| `re.replace` | `(pattern: Str, s: S, with: S) -> S` | Replaces the first match; `$1` and `${name}` refer to groups | `Invalid` |
| `re.replace_all` | `(pattern: Str, s: S, with: S) -> S` | Replaces every match | `Invalid` |
| `re.split` | `(pattern: Str, s: S) -> [S]` | Splits on matches | `Invalid` |
| `re.escape` | `(s: Str) -> Str` | The text as a literal pattern | — |

## `json`

| Built-in | Signature | Semantics | Fails with |
| --- | --- | --- | --- |
| `json.parse` | `(s: S) -> Json` | Parses JSON text (at most 16 MiB, nesting at most 128) | `Invalid` (with line and column) |
| `json.stringify` | `<T>(v: T, pretty: Bool = false) -> S` | Encodes any schema-able value (a record's keys in field-name order, a map's in key order, an object's in document order); untrusted if `v` holds untrusted text (the checker types the result `Untrusted<Str>`) | `Invalid` (handles, functions) |
| `json.decode` | `<T>(j: Json) -> Untrusted<T>` | Validates against `T`'s schema and converts | `SchemaMismatch` (every violation) |
| `json.encode` | `<T>(v: T) -> Json` | A schema-able value as `Json`; secrecy labels stay on the leaves (chapter 03) | `Invalid` |
| `json.schema` | `<T>() -> Json` | `T`'s derived JSON Schema (chapter 03) | — |
| `json.validate` | `(j: Json, schema: Json) -> [Violation]` | Validates against any JSON Schema (draft 2020-12, no remote references: a `$ref` names a place in the same schema; `unevaluated*` and `format` are ignored); `Violation` per violation. A `pattern` is read as ECMAScript reads it within chapter 03's `@pattern` subset, and a negated Perl class inside a class, a class that starts with `]` and a `-` next to a Perl class are refused. Past a fixed multiple of its charge the walk raises `Budget { which: steps }` | `Invalid` (bad schema, a refused pattern) |
| `json.get` | `(j: Json, pointer: Str) -> Json?` | RFC 6901 pointer lookup | `Invalid` (bad pointer) |
| `json.set` | `(j: Json, pointer: Str, v: Json) -> Json` | A copy with the value at the pointer replaced or added | `Invalid` |
| `json.keys` | `(j: Json) -> [Untrusted<Str>]` | An object's keys in document order; empty for non-objects. Keys come from the data and are untrusted | — |
| `json.type_of` | `(j: Json) -> JsonType` | `null`, `bool`, `number`, `string`, `array`, `object` (the variants of `JsonType`, chapter 06 shared types) | — |
| `json.merge` | `(a: Json, b: Json) -> Json` | RFC 7396 merge patch of `b` onto `a` | — |
| `json.patch` | `(j: Json, ops: Json) -> Json` | Applies an RFC 6902 patch | `Invalid` (failed `test`, bad path) |
| `json.diff` | `(a: Json, b: Json) -> Json` | An RFC 6902 patch turning `a` into `b` | — |
| `json.equal` | `(a: Json, b: Json) -> Bool` | Semantic equality (object key order ignored, numbers compared by value) | — |

## `list`

| Built-in | Signature | Semantics | Fails with |
| --- | --- | --- | --- |
| `list.len` | `<T>(xs: [T]) -> Int` | Length | — |
| `list.is_empty` | `<T>(xs: [T]) -> Bool` | `len == 0` | — |
| `list.get` | `<T>(xs: [T], i: Int) -> T?` | Element `i` (negative counts from the end) | — |
| `list.first` | `<T>(xs: [T]) -> T?` | First element | — |
| `list.last` | `<T>(xs: [T]) -> T?` | Last element | — |
| `list.push` | `<T>(xs: [T], x: T) -> [T]` | A new list with `x` appended | — |
| `list.insert` | `<T>(xs: [T], i: Int, x: T) -> [T]` | A new list with `x` at `i`, for `i` in `0..=len`; a negative `i` is out of range | `Invalid` (out of range) |
| `list.remove_at` | `<T>(xs: [T], i: Int) -> [T]` | A new list without element `i`, for `i` in `0..len`; a negative `i` is out of range | `Invalid` (out of range) |
| `list.concat` | `<T>(xs: [T], ys: [T]) -> [T]` | `xs` then `ys` (also `xs + ys`) | — |
| `list.flatten` | `<T>(xss: [[T]]) -> [T]` | One level of nesting removed | — |
| `list.range` | `(start: Int, end: Int, step: Int = 1) -> [Int]` | `start..end` by `step` (at most 1,000,000 elements) | `Invalid` (`step` 0) |
| `list.repeat` | `<T>(x: T, n: Int) -> [T]` | `n` copies | `Invalid` |
| `list.map` | `<T, U>(xs: [T], f: fn(T) -> U) -> [U]` | Applies `f` in order (sequentially; see `par_map` for concurrency) | Errors of `f` |
| `list.map_indexed` | `<T, U>(xs: [T], f: fn(Int, T) -> U) -> [U]` | With indexes | Errors of `f` |
| `list.filter` | `<T>(xs: [T], f: fn(T) -> Bool) -> [T]` | Elements for which `f` holds | Errors of `f` |
| `list.filter_map` | `<T, U>(xs: [T], f: fn(T) -> U?) -> [U]` | Maps and drops `none` | Errors of `f` |
| `list.flat_map` | `<T, U>(xs: [T], f: fn(T) -> [U]) -> [U]` | Maps and flattens | Errors of `f` |
| `list.fold` | `<T, A>(xs: [T], init: A, f: fn(A, T) -> A) -> A` | Left fold | Errors of `f` |
| `list.reduce` | `<T>(xs: [T], f: fn(T, T) -> T) -> T?` | Fold from the first element; `none` when empty | Errors of `f` |
| `list.find` | `<T>(xs: [T], f: fn(T) -> Bool) -> T?` | First element for which `f` holds | Errors of `f` |
| `list.find_index` | `<T>(xs: [T], f: fn(T) -> Bool) -> Int?` | Its index | Errors of `f` |
| `list.index_of` | `<T>(xs: [T], x: T) -> Int?` | Index of the first element equal to `x` | — |
| `list.contains` | `<T>(xs: [T], x: T) -> Bool` | Membership (also `x in xs`) | — |
| `list.any` | `<T>(xs: [T], f: fn(T) -> Bool) -> Bool` | Whether `f` holds for some element (stops early) | Errors of `f` |
| `list.all` | `<T>(xs: [T], f: fn(T) -> Bool) -> Bool` | Whether it holds for all (stops early) | Errors of `f` |
| `list.count` | `<T>(xs: [T], f: fn(T) -> Bool) -> Int` | How many satisfy `f` | Errors of `f` |
| `list.sum` | `(xs: [Num]) -> Num` | Sum of `Int`, `Float`, `Duration` or `Money`, in index order with plain `+` (the bits of the loop) | `Invalid` (overflow) |
| `list.min` | `<T>(xs: [T]) -> T?` | Smallest by natural order | — |
| `list.max` | `<T>(xs: [T]) -> T?` | Largest by natural order | — |
| `list.min_by` | `<T, K>(xs: [T], key: fn(T) -> K) -> T?` | Smallest by key (first on ties) | Errors of `key` |
| `list.max_by` | `<T, K>(xs: [T], key: fn(T) -> K) -> T?` | Largest by key (first on ties) | Errors of `key` |
| `list.sort` | `<T>(xs: [T]) -> [T]` | Stable sort by natural order (`NaN` last) | — |
| `list.sort_by` | `<T, K>(xs: [T], key: fn(T) -> K, descending: Bool = false) -> [T]` | Stable sort by key | Errors of `key` |
| `list.reverse` | `<T>(xs: [T]) -> [T]` | Reversed | — |
| `list.unique` | `<T>(xs: [T]) -> [T]` | First occurrence of each value, in order; values are equal when their natural order says so (so every `NaN` is one value) | — |
| `list.unique_by` | `<T, K>(xs: [T], key: fn(T) -> K) -> [T]` | First occurrence of each key | Errors of `key` |
| `list.group_by` | `<T, K>(xs: [T], key: fn(T) -> K) -> Map<K, [T]>` | Groups by key, order kept within groups; keys are equal as for `list.unique` | Errors of `key` |
| `list.partition` | `<T>(xs: [T], f: fn(T) -> Bool) -> ([T], [T])` | Those that satisfy `f`, and the rest | Errors of `f` |
| `list.chunk` | `<T>(xs: [T], size: Int) -> [[T]]` | Consecutive groups of `size` (last may be shorter) | `Invalid` (`size` < 1) |
| `list.window` | `<T>(xs: [T], size: Int) -> [[T]]` | Sliding windows of `size` elements (none when `size` > len) | `Invalid` (`size` < 1) |
| `list.zip` | `<A, B>(xs: [A], ys: [B]) -> [(A, B)]` | Pairs up to the shorter length | — |
| `list.unzip` | `<A, B>(ps: [(A, B)]) -> ([A], [B])` | Splits pairs | — |
| `list.enumerate` | `<T>(xs: [T]) -> [(Int, T)]` | With indexes | — |
| `list.take` | `<T>(xs: [T], n: Int) -> [T]` | First `n` | — |
| `list.drop` | `<T>(xs: [T], n: Int) -> [T]` | All but the first `n` | — |
| `list.take_while` | `<T>(xs: [T], f: fn(T) -> Bool) -> [T]` | Longest prefix satisfying `f` | Errors of `f` |
| `list.slice` | `<T>(xs: [T], start: Int, end: Int? = none) -> [T]` | Elements `start..end`, negative from the end, clamped | — |
| `list.scan` | `<T, A>(xs: [T], init: A, f: fn(A, T) -> A) -> [A]` | The running accumulator after each element: `fold` that keeps every step, one result per element (`init` itself is not in the result) | Errors of `f` |
| `list.zip_with` | `<A, B, C>(xs: [A], ys: [B], f: fn(A, B) -> C) -> [C]` | `f` on the pairs, up to the shorter length | Errors of `f` |
| `list.comprehend` | `<T, U>(xs: [T], keep: fn(T) -> Bool, f: fn(T) -> U) -> [U]` | **Internal**: what a comprehension with `if` clauses lowers to; programs do not name it (`C0052`). For each element in order, `keep`, and `f` only when `keep` returned `true` (the order of a loop's condition and element) | Errors of `keep` and `f` |

`scan` and `zip_with` are `linear` callback built-ins that call `f` once per element or pair in
index order and stop at the first error. `comprehend` has `filter` semantics: its result's own
labels are the list's and those of every `keep` result, so it is labelled as `filter` then `map`
would be (the pattern of a comprehension that does not match raises `Invalid`, as in `for`).
*Loops and built-ins* above gives the labels and steps of all three.

## `map`

Keys are `Str`, `Int`, `Bool` or unit-only enums; iteration is in key order. An empty record
literal `{}` is an empty map where a map is expected.

| Built-in | Signature | Semantics | Fails with |
| --- | --- | --- | --- |
| `map.from` | `<K, V>(pairs: [(K, V)]) -> Map<K, V>` | Builds a map; later pairs win; keys are equal as for `list.unique` | — |
| `map.len` | `<K, V>(m: Map<K, V>) -> Int` | Number of keys | — |
| `map.is_empty` | `<K, V>(m: Map<K, V>) -> Bool` | No keys | — |
| `map.get` | `<K, V>(m: Map<K, V>, k: K) -> V?` | Value for a key (also `m[k]`, which raises `NotFound`) | — |
| `map.has` | `<K, V>(m: Map<K, V>, k: K) -> Bool` | Key present (also `k in m`) | — |
| `map.set` | `<K, V>(m: Map<K, V>, k: K, v: V) -> Map<K, V>` | A copy with the key set | — |
| `map.remove` | `<K, V>(m: Map<K, V>, k: K) -> Map<K, V>` | A copy without the key | — |
| `map.update` | `<K, V>(m: Map<K, V>, k: K, f: fn(V) -> V, default: V) -> Map<K, V>` | Applies `f` to the value, or to `default` when absent | Errors of `f` |
| `map.keys` | `<K, V>(m: Map<K, V>) -> [K]` | Keys in order | — |
| `map.values` | `<K, V>(m: Map<K, V>) -> [V]` | Values in key order | — |
| `map.entries` | `<K, V>(m: Map<K, V>) -> [(K, V)]` | Pairs in key order | — |
| `map.merge` | `<K, V>(a: Map<K, V>, b: Map<K, V>) -> Map<K, V>` | Union; `b` wins on shared keys | — |
| `map.map_values` | `<K, V, W>(m: Map<K, V>, f: fn(V) -> W) -> Map<K, W>` | Transforms values | Errors of `f` |
| `map.filter` | `<K, V>(m: Map<K, V>, f: fn(K, V) -> Bool) -> Map<K, V>` | Keeps entries for which `f` holds | Errors of `f` |
| `map.count_by` | `<T, K>(xs: [T], key: fn(T) -> K) -> Map<K, Int>` | How many elements per key | Errors of `key` |

## `math`

IEEE 754 binary64 throughout, no fused operations, so results are identical on every machine.
Sums inside `mean`, `variance`, `stdev`, `softmax` and `entropy` are Neumaier-compensated, in
index order, falling back to the plain sum once a partial sum is infinite; `mean`, when the total overflows
although every element is finite, sums each element divided by the count instead; `mean` of
`[Int]` converts each element to `Float` first (so it cannot overflow, and is inexact past
2^53). Their bits are fixed but differ from a naive loop's (see *Loops and built-ins* above).

| Built-in | Signature | Semantics | Fails with |
| --- | --- | --- | --- |
| `math.abs` | `(x: Num) -> Num` | Absolute value | `Invalid` (`Int` minimum) |
| `math.sign` | `(x: Num) -> Int` | -1, 0 or 1 | — |
| `math.min` | `(a: Num, b: Num) -> Num` | Smaller | — |
| `math.max` | `(a: Num, b: Num) -> Num` | Larger | — |
| `math.clamp` | `(x: Num, lo: Num, hi: Num) -> Num` | `x` limited to `lo..=hi` | `Invalid` (`lo` > `hi`) |
| `math.floor` | `(x: Float) -> Int` | Rounds down | `Invalid` (out of range, `NaN`) |
| `math.ceil` | `(x: Float) -> Int` | Rounds up | `Invalid` |
| `math.round` | `(x: Float, digits: Int = 0) -> Float` | Half away from zero, to `digits` decimals | — |
| `math.trunc` | `(x: Float) -> Int` | Toward zero | `Invalid` |
| `math.to_float` | `(x: Int) -> Float` | Exact conversion where representable, else nearest | — |
| `math.sqrt` | `(x: Float) -> Float` | Square root (`NaN` for negatives) | — |
| `math.pow` | `(x: Num, y: Num) -> Num` | Power; `Int` to a non-negative `Int` stays `Int` | `Invalid` (overflow) |
| `math.exp` | `(x: Float) -> Float` | e to the `x` | — |
| `math.ln` | `(x: Float) -> Float` | Natural logarithm | — |
| `math.log2` | `(x: Float) -> Float` | Base-2 logarithm | — |
| `math.log10` | `(x: Float) -> Float` | Base-10 logarithm | — |
| `math.is_nan` | `(x: Float) -> Bool` | Whether `x` is `NaN` | — |
| `math.mean` | `(xs: [Num]) -> Float?` | Arithmetic mean | — |
| `math.median` | `(xs: [Num]) -> Float?` | Median (mean of the middle two for even lengths) | — |
| `math.mode` | `<T>(xs: [T]) -> T?` | Most frequent value, first on ties | — |
| `math.variance` | `(xs: [Num], sample: Bool = true) -> Float?` | Variance | — |
| `math.stdev` | `(xs: [Num], sample: Bool = true) -> Float?` | Standard deviation | — |
| `math.percentile` | `(xs: [Num], p: Float) -> Float?` | Linear-interpolated percentile, `p` in 0..100 | `Invalid` (`p` out of range) |
| `math.softmax` | `(xs: [Float], temperature: Float = 1.0) -> [Float]` | Softmax, computed stably | `Invalid` (temperature ≤ 0) |
| `math.argmax` | `(xs: [Num]) -> Int?` | Index of the largest (first on ties) | — |
| `math.argmin` | `(xs: [Num]) -> Int?` | Index of the smallest (first on ties) | — |
| `math.entropy` | `(ps: [Float]) -> Float` | Shannon entropy in bits of a distribution (normalised first) | `Invalid` (negative) |

**Notes.** `Num` for `pow` is `Int` or `Float`: `Duration` and `Money` raise `Invalid`, as does
an `Int` to a negative `Int` (it cannot stay an `Int`). A statistic over `Duration` or `Money`
(`mean`, `median`, `variance`, `stdev`, `percentile`) is in seconds or whole currency units, as
`Float`; over `Int`, `Int` converts to `Float`. `argmax`, `argmin` skip `NaN`; `mean`, `median`,
`mode`, `percentile` and the rest of the list statistics are `none` for an empty list;
`variance` and `stdev` of one element are `none` when `sample`. `math.round` rounds half away
from zero on the exact binary value (`round(2.675, 2)` is `2.67`); a negative `digits` rounds to
tens, hundreds, and so on; a `NaN` result is the canonical quiet `NaN`. `exp`, `ln`, `log2`,
`log10` and `pow` are computed from the operations IEEE 754 specifies exactly, accurate to under
one unit in the last place, and their bits are fixed by the specification of the implementation
(chapter 10, stage 9), so they are the same on every machine.

## `rand`

Every `rand` built-in is an **effect**: it draws from its branch's own generator (ChaCha20, seeded
with `H(turn seed, frame path, branch path)`, chapter 01). Draws are a function of the turn's
recorded seed and the drawing branch's position alone, so they need no tape entries, a replayed run
draws the same values, and two live runs with the same model answers draw the same values whatever
the order in which concurrent branches run. Sequential code has one branch path and is unaffected.

| Built-in | Signature | Semantics | Fails with |
| --- | --- | --- | --- |
| `rand.int` | `(lo: Int, hi: Int) -> Int` | Uniform in `lo..hi` (excluding `hi`) | `Invalid` (empty range); `effect` |
| `rand.float` | `() -> Float` | Uniform in `[0, 1)` | `effect` |
| `rand.bool` | `(p: Float = 0.5) -> Bool` | `true` with probability `p` | `Invalid`; `effect` |
| `rand.choice` | `<T>(xs: [T]) -> T` | One element | `Invalid` (empty); `effect` |
| `rand.sample` | `<T>(xs: [T], k: Int) -> [T]` | `k` distinct elements, in random order | `Invalid` (`k` > len); `effect` |
| `rand.shuffle` | `<T>(xs: [T]) -> [T]` | A random permutation | `effect` |
| `rand.uuid` | `() -> Str` | A version 4 UUID from the generator | `effect` |

## `time`

`Instant` is a UTC timestamp in microseconds. Reading the clock is an **effect** (recorded).

**Zones, formats and dates.** The pure functions (`add`, `diff`, `format`, `parse`, `date`,
`duration`, `seconds`, `show`) carry no zone database: a zone is `UTC` (or `Z`) or a fixed offset
(`+02:00`, `-0530`), and anything else, an IANA name or `local`, is `Invalid`. `local` is
`time.today`'s alone, answered with the host's offset (`Host::wall_clock`). `format` writes
`%Y` `%m` `%d` `%e` `%H` `%M` `%S` `%f` (microseconds, six digits) `%j` `%y` `%a` `%A` `%b` `%B`
`%z` (`+0200`) `%Z` (`UTC` or `+02:00`) `%F` `%T` `%s` and `%%`; any other sequence is `Invalid`.
`parse` reads `%Y` `%m` `%d` `%H` `%M` `%S` `%f` `%z` (also `Z`) and `%%` with the literal text
between them, and answers `none` for text that does not match or is not a date. `Date.weekday` is
the ISO day: Monday is 1 and Sunday 7. `show` writes hours, minutes and seconds with the zero parts
left out (`1h 4m 3s`), up to three decimals of a second, and below a second `250ms` or `40µs`.

| Built-in | Signature | Semantics | Fails with |
| --- | --- | --- | --- |
| `time.now` | `() -> Instant` | The current time | `effect` |
| `time.since` | `(t: Instant) -> Duration` | Time elapsed since `t` | `effect` |
| `time.sleep` | `(d: Duration) -> ()` | Waits; counts against `wall`; returns at once in replay | `effect` |
| `time.today` | `(tz: Str = "local") -> Date` | Today's date in a time zone (`local`, `UTC` or a fixed offset) | `Invalid` (zone); `effect` |
| `time.add` | `(t: Instant, d: Duration) -> Instant` | `t + d` | `Invalid` (overflow) |
| `time.diff` | `(a: Instant, b: Instant) -> Duration` | `a - b` (may be negative) | — |
| `time.format` | `(t: Instant, fmt: Str = "%Y-%m-%dT%H:%M:%SZ", tz: Str = "UTC") -> Str` | `strftime`-style formatting | `Invalid` |
| `time.parse` | `(s: S, fmt: Str = "%Y-%m-%dT%H:%M:%S%z") -> Instant?` | Parses a timestamp | `Invalid` (bad format) |
| `time.date` | `(t: Instant, tz: Str = "UTC") -> Date` | `{ year, month, day, hour, minute, second, weekday }` | `Invalid` |
| `time.duration` | `(seconds: Float) -> Duration` | A duration from seconds | `Invalid` (negative, overflow) |
| `time.seconds` | `(d: Duration) -> Float` | A duration in seconds | — |
| `time.show` | `(d: Duration) -> Str` | `1h 4m 3s` style | — |

## `hash`

| Built-in | Signature | Semantics | Fails with |
| --- | --- | --- | --- |
| `hash.sha256` | `(s: S) -> Str` | Lower-case hex SHA-256 of the UTF-8 bytes | — |
| `hash.blake3` | `(s: S) -> Str` | Lower-case hex BLAKE3 | — |
| `hash.stable` | `<T>(v: T) -> Str` | `sha256:` over the value's canonical JSON (keys sorted, no spaces, a field holding `none` left out, `-0.0` written as `0.0`; a non-finite `Float` has none); equal values hash equal across runs and machines | `Invalid` (handles, functions) |
| `hash.short` | `<T>(v: T, n: Int = 8) -> Str` | The first `n` hex digits of `stable`, after its `sha256:`; `n` is limited to 0..64 | — |

`hash.stable` is charged for the canonical text it writes as well, as `text.show` is: a number
weighs 1 but writes up to 24 bytes.

## `diff`

| Built-in | Signature | Semantics | Fails with |
| --- | --- | --- | --- |
| `diff.lines` | `(a: S, b: S) -> Diff<S>` | A line diff, a shortest edit script (deletions before insertions in a changed run), `[{ op: equal \| insert \| delete, text: S }]` | — |
| `diff.words` | `(a: S, b: S) -> Diff<S>` | A word diff | — |
| `diff.unified` | `(a: S, b: S, context: Int = 3, from: Str = "a", to: Str = "b") -> S` | A unified diff | — |
| `diff.apply` | `(text: S, patch: S) -> S` | Applies a unified diff exactly (no fuzz); untrusted if either is | `Invalid` (hunk does not apply, with the hunk) |
| `diff.stats` | `<T>(d: Diff<T>) -> DiffStats` | `{ added, removed, unchanged }` lines | — |

Lines are those of `text.lines` and words those of `text.words`, so line endings and a missing
final newline do not show in a diff; `diff.apply`'s result ends with a newline when its text did
(or was empty). `diff.unified` raises `Invalid` for a negative `context` and for a `from` or `to`
with a line break; `diff.apply` refuses a patch for more than one file. Myers' algorithm is not
required: its time is `O((n + m) · d)`, above the `product` class's bound on very unequal
inputs; the implementation finds a shortest script by a linear-space dynamic program in at most
twice that bound.

## `template`

Logic-less templates (a Mustache subset: `{{name}}`, `{{a.b}}`, `{{#list}}…{{/list}}`,
`{{^empty}}…{{/empty}}`), for text that must be filled from data, not for prompts (use prompt
sections). No partials, no lambdas, no HTML escaping.

| Built-in | Signature | Semantics | Fails with |
| --- | --- | --- | --- |
| `template.render` | `<T>(tpl: Str, vars: T) -> S` | Fills the template from a record or map; untrusted if any filled value is | `Invalid` (syntax, missing name) |
| `template.names` | `(tpl: Str) -> [Str]` | The names the template refers to | `Invalid` |

**Notes.** `{{.}}` is the current value (a list of scalars renders with `{{#xs}}{{.}}{{/xs}}`).
A name is looked up in the innermost scope, then outward. A section over a list renders once
per element; over another truthy value once with it as the scope. Falsy: `none`, `false`, `""`,
`[]` and `{}`, and a name that is not there (a record's absent optional field cannot be told
from a misspelt one). A plain tag whose name is missing or `none`, or whose value is not text or
a scalar, raises `Invalid`. Comments, `{{{raw}}}`, partials and standalone-line trimming do not
exist. `render` is `Untrusted<Str>` in the checker's table: the rule "untrusted if any filled
value is" cannot be written there, and the sound reading is taken. A walk that does more than
`n + m` work (a section that writes nothing, over two lists) is charged for it before it runs.

## `vec`

`Vector` is `[Float]`. Mismatched dimensions raise `Invalid`. `dot` and `add` sum in index order
with plain operations (the bits of the loop). `mean` sums each component in index order with
plain `+`, then divides by the count (the bits of the loop). `norm` and `normalize` rescale by
the largest component when the plain sum of squares is not finite or is below 1e-290; `cosine`
rescales when the dot product is not finite, or the product of the two sums of squares is not
finite or is below 1e-290; it is clamped to `[-1, 1]` and is 0.0 for a zero vector. `top_k` scores as
`cosine` does.

| Built-in | Signature | Semantics | Fails with |
| --- | --- | --- | --- |
| `vec.dot` | `(a: Vector, b: Vector) -> Float` | Dot product | `Invalid` |
| `vec.norm` | `(a: Vector) -> Float` | Euclidean length | — |
| `vec.normalize` | `(a: Vector) -> Vector` | Unit length | `Invalid` (zero vector) |
| `vec.cosine` | `(a: Vector, b: Vector) -> Float` | Cosine similarity | `Invalid` |
| `vec.add` | `(a: Vector, b: Vector) -> Vector` | Element-wise sum | `Invalid` |
| `vec.mean` | `(vs: [Vector]) -> Vector?` | Element-wise mean | `Invalid` |
| `vec.top_k` | `(query: Vector, vs: [Vector], k: Int = 5) -> [(Int, Float)]` | Indexes and cosine scores of the `k` nearest, best first (stable on ties) | `Invalid` |

## `path`

Lexical operations on path strings. They never touch the file system; the engine resolves paths.
Both `/` and `\` are separators on input; output uses `/`.

| Built-in | Signature | Semantics | Fails with |
| --- | --- | --- | --- |
| `path.join` | `(parts: [S]) -> S` | Joins with `/`, collapsing repeated separators | — |
| `path.parent` | `(p: S) -> S?` | The path without its last component | — |
| `path.name` | `(p: S) -> S` | The last component | — |
| `path.stem` | `(p: S) -> S` | The last component without its extension | — |
| `path.ext` | `(p: S) -> S?` | The extension without the dot | — |
| `path.normalize` | `(p: S) -> S` | Removes `.` and resolves `..` lexically | — |
| `path.is_absolute` | `(p: S) -> Bool` | Starts with `/`, a drive letter or a UNC prefix | — |
| `path.relative_to` | `(p: S, base: S) -> S?` | `p` relative to `base`, lexically; `none` when not under it | — |

`normalize` keeps a `./` in front of a relative path whose first component reads as a drive (a letter and a colon), so that resolving `a/../C:/x` away does not make a drive path; `relative_to` returns `none` when the rest would start with such a component, or with `..`.

## `url`

| Built-in | Signature | Semantics | Fails with |
| --- | --- | --- | --- |
| `url.parse` | `(s: S) -> Url<S>?` | `{ scheme, host, port?, path, query: Map<S, S>, fragment? }` (query keys come from the URL, so they carry its trust), parsed as the WHATWG parser does (the one `web_fetch` uses) | — |
| `url.host` | `(s: S) -> S?` | The host, lower case, ASCII form | — |
| `url.with_query` | `(s: S, params: Map<Str, S>) -> S` | Adds or replaces query parameters, encoded | `Invalid` (not a URL) |
| `url.encode` | `(s: S) -> S` | Percent-encodes a component | — |
| `url.decode` | `(s: S) -> S?` | Decodes a component; `none` for invalid UTF-8 | — |

`url.parse` is the strict subset of the WHATWG parser: `none` for whitespace, a backslash, a
non-ASCII host (IDNA is not processed: give `xn--` names), a second `@`, a port over 65,535, a
`file:` URL with user information, a port or a drive-letter host, an `http`-like URL with no
host or without `//`, and a URL over 8 KiB. User information is validated and dropped. Hosts of
special schemes that end in a number are IPv4 addresses in dotted decimal; IPv6 hosts are
compressed in brackets; default ports are left out; `localhost` is the empty host of a `file`
URL. The last of repeated query keys wins. `url.host` is lower case for every scheme (`url.parse`
keeps a non-special host's case, as the standard does). `url.with_query` edits the original
text.

## `codec`

| Built-in | Signature | Semantics | Fails with |
| --- | --- | --- | --- |
| `codec.base64_encode` | `(s: S) -> S` | Standard Base64 of the UTF-8 bytes | — |
| `codec.base64_decode` | `(s: S) -> S?` | Decodes Base64 to UTF-8 text; `none` when not valid or not UTF-8 | — |
| `codec.hex_encode` | `(s: S) -> S` | Lower-case hex of the UTF-8 bytes | — |
| `codec.hex_decode` | `(s: S) -> S?` | Decodes hex to UTF-8 text | — |
| `codec.csv_parse` | `(s: S, header: Bool = true, delimiter: Str = ",") -> [Map<S, S>]` | RFC 4180 CSV into rows (keys from the header, which carry the text's trust; else `c1`, `c2`, …) | `Invalid` (ragged rows, with the line) |
| `codec.csv_write` | `(rows: [Map<Str, S>], delimiter: Str = ",") -> S` | Rows to CSV, header from the first row's keys | `Invalid` (missing keys) |

`csv_parse` is strict: a record with a different field count than the header (or the first
record), a repeated header name, an unterminated or misplaced quote and a lone `\r` raise
`Invalid` with the line; an empty line is a record of one empty field. `csv_write` writes `\r\n`
after each record, takes its header from the first row's keys in key order and ignores keys a
later row has beyond them.

## `either`

Combinators on `Result<T>` (chapter 03, "Errors"; the shared type is in the
[README](README.md)), after Haskell's `Data.Either`. The receiver is the first
parameter, so every row is also a method: `r.map(f).and_then(g).unwrap_or(d)`. `Result` keeps
the fixed `Error`: there is no `Result<T, E>`.

| Built-in | Signature | Semantics | Fails with |
| --- | --- | --- | --- |
| `either.map` | `<T, U>(r: Result<T>, f: fn(T) -> U) -> Result<U>` | `Ok { f(v) }` for an `Ok { v }`, else `r` | Errors of `f` |
| `either.and_then` | `<T, U>(r: Result<T>, f: fn(T) -> Result<U>) -> Result<U>` | `f(v)` for an `Ok { v }`, else `r` | Errors of `f` |
| `either.map_err` | `<T>(r: Result<T>, f: fn(Error) -> Error) -> Result<T>` | `Err { f(e) }` for an `Err { e }`, else `r` | Errors of `f` |
| `either.or_else` | `<T>(r: Result<T>, f: fn(Error) -> Result<T>) -> Result<T>` | `f(e)` for an `Err { e }`, else `r` | Errors of `f` |
| `either.unwrap_or` | `<T>(r: Result<T>, d: T) -> T` | The `Ok` value, else `d` (evaluated by the call, as any argument) | — |
| `either.unwrap_or_else` | `<T>(r: Result<T>, f: fn(Error) -> T) -> T` | The `Ok` value, else `f(e)` | Errors of `f` |
| `either.or_raise` | `<T>(r: Result<T>) -> T` | The `Ok` value, else `raise e`: exactly the error the `Err` holds | The error in the `Err` |
| `either.ok` | `<T>(r: Result<T>) -> T?` | The `Ok` value, else `none` | — |
| `either.is_ok` | `<T>(r: Result<T>) -> Bool` | Whether it is an `Ok` | — |
| `either.is_err` | `<T>(r: Result<T>) -> Bool` | Whether it is an `Err` | — |
| `either.zip` | `<A, B>(a: Result<A>, b: Result<B>) -> Result<(A, B)>` | The first `Err` in argument order, else `Ok { (x, y) }` | — |
| `either.sequence` | `<T>(rs: [Result<T>]) -> Result<[T]>` | The first `Err` by index, else `Ok` of the values; reads no element past the `Err` | — |
| `either.traverse` | `<T, U>(xs: [T], f: fn(T) -> Result<U>) -> Result<[U]>` | `either.sequence` of `f` on each element, calling `f` in index order and **not** after the first `Err` | Errors of `f` |

**Labels.** Every result carries the labels of everything that decided it. `Lr`, the receiver's
own labels (which variant it is), is added to whatever a row returns on either branch, and a
value read out of the receiver takes `Lr` as a value read out of any container does; a `Result`
a row returns as it is (the `Err` that `map` passes on) keeps its labels. `or_raise` adds `Lr` to
the raised error value's own labels, so its kind, message and data read as labelled. `zip`
carries both receivers' labels. `sequence` and `traverse` carry the list's own labels and the
own labels of every element or callback result read, up to and including the first `Err`
(which index failed first depends on each one before it).

**Steps.** Every row but `sequence` and `traverse` is `const`; a callback charges its own
steps as any code does. `sequence` and `traverse` are `linear` and stop early as `list.any`
does; the output part of an `Ok` is its list's length. `either.sequence(par_map_settled(xs, f))`
is `par_map` without cancellation, whose error is the first by index.

## `maybe`

Combinators on options `T?`, after Haskell's `Data.Maybe`. The receiver is the first parameter,
so every row is also a method (`x.map(f)` on an option is `maybe.map`; `x?.map(f)` keeps its
meaning of optional chaining and is `list.map` on a present list, say).

| Built-in | Signature | Semantics | Fails with |
| --- | --- | --- | --- |
| `maybe.map` | `<T, U>(x: T?, f: fn(T) -> U) -> U?` | `f(v)` for a present `v`, else `none` (a `U` that is itself an option collapses: `T??` is `T?`) | Errors of `f` |
| `maybe.and_then` | `<T, U>(x: T?, f: fn(T) -> U?) -> U?` | `f(v)` for a present `v`, else `none` | Errors of `f` |
| `maybe.or_else` | `<T>(x: T?, f: fn() -> T?) -> T?` | `x` if present, else `f()` | Errors of `f` |
| `maybe.unwrap_or_else` | `<T>(x: T?, f: fn() -> T) -> T` | The present value, else `f()` | Errors of `f` |
| `maybe.ok_or` | `<T>(x: T?, err: Error) -> Result<T>` | `Ok { v }` for a present `v`, else `Err { err }` | — |
| `maybe.filter` | `<T>(x: T?, p: fn(T) -> Bool) -> T?` | `x` if it is present and `p` holds for it, else `none` | Errors of `p` |
| `maybe.zip` | `<A, B>(a: A?, b: B?) -> (A, B)?` | `(x, y)` when both are present, else `none` | — |
| `maybe.is_some` | `<T>(x: T?) -> Bool` | Whether it is present | — |
| `maybe.is_none` | `<T>(x: T?) -> Bool` | Whether it is `none` | — |

`unwrap_or` is not a built-in: the checker resolves the method `x.unwrap_or(d)` and the call
`maybe.unwrap_or(x, d)` to `x ?? d`, so that `d` is evaluated only when `x` is `none` (naming it
as a function value is a check error, `C0052`).

**Labels.** The receiver's labels `Lx` (the present value's own labels, or those of the `none`)
are added to every result. `filter` adds the labels of `p`'s result too, since it decided what
was kept. A value that passes through keeps its own labels. **Steps.** Every row is `const`;
a callback charges its own steps as any code does.

## `formal`

A formal object is text in a small language that an **evaluator**, not a model, runs: an
arithmetic expression, a regular expression or a set of constraints. `formal.eval` runs one the
program wrote; `think.formalise` (chapter 06, `think`) asks a model to write it. Both give a
`Computed<T>` (chapter 03), a value only an evaluator makes. Unlike the other submodules of
`data`, `formal.eval` may call a solver, so its Needs says so.

| Built-in | Signature | Semantics | Fails with | Needs |
| --- | --- | --- | --- | --- |
| `formal.eval` | `<T, Operands>(kind: FormalKind, object: Str, operands: Operands, via: Solver? = none) -> Computed<T>` | Evaluates a program-written `object` over the `operands`, by the same evaluator and rules as one attempt of `think.formalise`, without a literal policy: the program's own numbers, `true` and `false` are its own. A gate compares with it, so no model writes the test | `Invalid` (a `T` the kind cannot produce, an operand the kind cannot take, a bound exceeded, an `object` with an error), `Unsupported` (`constraint` without `via`), `ToolFailed`, `Denied` | `pure`, or `tool:mcp__<server>__<tool>` with `via` |

`Operands` is a built-in bound on a record type, checked as other bounds are (`C0015`): every
field is an `Int`, `Float`, `Bool`, `Quote`, `Computed<Int>`, `Computed<Float>`,
`Computed<Bool>`, a list of one of these, or, for `regex` only, text (`Str` or `Untrusted<Str>`,
exactly one field, the subject). At most 64 fields; the field names are the names the object may
use. The result type `T` per kind is `Int`, `Float` or `Bool` for `expr`; `Bool`, `Int` or
`[Span]` for `regex`; `Bool` or `Sat` for `constraint`. When `kind` is written as a variant, the
checker refuses a `T` the kind cannot produce and an operand record of another shape (`C0015`);
otherwise a call that does not fit is `Invalid` before any evaluation.

The shared types are in the [README](README.md): `FormalKind`, `FormalOpts`, `Solver`,
`Literals`, `FormalCode`, `FormalError`, `FormalWhy`, `Formalised`, `Sat`, `Span` and
`Evaluator`. The evaluators of the kinds are specified with the built-ins that use them as each
is built; until a kind's evaluator exists its calls raise `Unsupported`: `regex`, `constraint`
and `via` do so in this draft.

**Secrecy and effects.** `formal.eval` over the local evaluator keeps its arguments on the
machine and is no secrecy sink; the solver route (`via`) is a tool call and so a sink, refused
labelled values by the engine as any `tools.mcp_call` is. The result carries the labels of the
object and of **every** operand, used or not.

### The `expr` evaluator

The `expr` kind is evaluated locally, by exact arithmetic, the same on every platform: no
floating-point library is called, and no result depends on the machine.

**Grammar** (built-in text; `if` is a form of the whole object or of a parenthesised part):

```ebnf
expr  = "if" , expr , "then" , expr , "else" , expr | or ;
or    = and , { "or" , and } ;           and = not , { "and" , not } ;
not   = [ "not" ] , cmp ;                cmp = sum , [ ( "==" | "!=" | "<" | "<=" | ">" | ">=" ) , sum ] ;
sum   = prod , { ( "+" | "-" ) , prod } ; prod = unary , { ( "*" | "/" ) , unary } ;
unary = [ "-" ] , pow ;                  pow = atom , [ "^" , unary ] ;
atom  = number | "true" | "false" | name | name , "(" , [ expr , { "," , expr } ] , ")" | "(" , expr , ")" ;
number = digit , { digit } , [ "." , digit , { digit } ] ;
```

White space separates tokens and is otherwise ignored. A name is an ASCII letter or `_` followed
by letters, digits and `_`; the words `if`, `then`, `else`, `or`, `and`, `not`, `true` and
`false` are not names. A comparison does not chain, and `-x ^ 2` is `-(x ^ 2)`.

**Functions.** `abs(x)`, `floor(x)`, `ceil(x)`, `round(x, digits)` (half away from zero, as
`math.round`, with `digits` an integer from -38 to 38), `clamp(x, lo, hi)` (`lo` above `hi` is an
`evaluation` error), `min` and `max` (a list, or two or more numbers), and `sum`, `mean` and
`count` of a list operand. A list operand is only ever the argument of these. `^` takes an
integer exponent of magnitude at most 64. There is no `sqrt`, `ln`, `exp` or trigonometry: their
results are not exact rationals, and a platform's library would differ.

**Arithmetic is exact.** A number is a rational over `i128`: a numerator of magnitude at most
`i128::MAX` and a positive denominator, reduced after every operation. A result that is
representable is never refused for an intermediate that is not (sums and comparisons use 256-bit
intermediates). A numerator or denominator that no longer fits is an `evaluation` error naming
the operation, never a rounding. Division by zero, `mean` and `min` or `max` of an empty list, a
zero to a negative power, an exponent that is not an integer of magnitude at most 64, and
`clamp` with `lo > hi` are `evaluation` errors. `and`, `or` and `if` read only the branch they
need, so a division by zero in an untaken branch is not an error. A decimal written in the
object or in a `Quote` is exact, so `0.1 + 0.2 == 0.3` is `true`.

**Operands.** Each operand is converted once, before anything is evaluated, and bounded; a value
that breaks a bound alone is `Invalid` here, naming the field. An `Int` is itself; a `Float` is
the exact dyadic rational it is, and a `NaN`, an infinity, or a `Float` whose numerator or
denominator does not fit 127 bits (`1e300`, `1e-300`) is refused; a `Bool` is a boolean; a list
holds numbers; more than 64 fields or 10,000 list elements in all is refused; a `Computed`
number enters with the exact rational it was converted from, so a chain of evaluations rounds
once, at the end (`g * 3` over the `Computed<Float>` of `1 / 3` is exactly `1`). A `Quote` is
read as a number by one grammar over its `text`: an optional sign (`-`, `+` or U+2212), digits
with optional thousands separators `,` in groups of three (the first group of one to three
digits), an optional `.` and fraction digits, and nothing else (no exponent, `%`, currency sign
or white space). A quote that is not a number is `Invalid`: the program chose the operand.

**The result** converts to `T`. `Float`: the nearest binary64, ties to even. `Int`: only an
integral result within the 64-bit signed range (`-2^63` is accepted, `2^63` is not; nothing wraps
or saturates). `Bool`: only a comparison or boolean. Any other pairing is a `result_type` error.

**Bounds.** An object has at most 4,000 characters (`FormalOpts.max_chars`), 512 nodes (every
literal, name, operator, call and `if`), and nests at most 64 deep (the object is level 1; each
parenthesis, call argument, `if` part and exponent is one deeper). Over a bound is `too_large`.

**Checks and errors.** An object is checked before it runs, and every error found is reported
with a `FormalCode` and the character offsets of the object it is about: `syntax`,
`unknown_name`, `unknown_function`, `operand_type` (a type or an arity that does not fit),
`stated_literal` (only for a model's object), `no_operand` (the program gave operands and the
object names none), `too_large`, `evaluation` and `result_type`. For `formal.eval` the errors are
listed in the message of an `Invalid`. A model's object (`think.formalise`) is also checked
against the literal policy: `true` and `false` are `stated_literal` under every policy; under
`small` the numbers `0` to `10`, `100` and `1000` and the `consts` are allowed, under `listed`
only the `consts`, under `none` none (a literal matches a constant when the binary64 nearest to
the decimal it is written as is that constant).

**`Computed`.** The result's `object` is the text evaluated, `kind` is `expr`, `by` is `local`
and `used` lists the operand names the object refers to, in first-use order (an operand in an
untaken branch included).

**Steps.** Before anything runs: operand preparation, `1 + n + E + ⌈Q / 16⌉` over `n` fields,
`E` list elements and `Q` bytes of `Quote` text, and the parse, `1 + ⌈L / 16⌉` over the object's
`L` bytes. Once the object is parsed and before it is evaluated: `4 × nodes + E`, where `E` is the list elements the object's list calls read (each call counts its whole list, so `sum(xs) + sum(xs)` reads it twice, and a list the object never reads costs nothing here). An operand
record that already breaks a bound costs nothing. A charge the steps left cannot pay is
`Budget { which: steps }` before the work.

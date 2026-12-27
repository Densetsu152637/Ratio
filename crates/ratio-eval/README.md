# ratio-eval

Ratio's core interpreter: the second half of stage 6 of the
[implementation plan](../../spec/10-implementation.md), stage 7's data built-ins (`text`,
`re`), cost classes and offload pool, the `json`, `list` and `map` built-ins of stage 8
([below](#stage-8-json-list-and-map)), and stage 11b's `control`, `rand`, `time` and `state`
([below](#control-rand-time-and-state-stage-11b)), and stage 12's `model` and `think`
([below](#model-and-think-stage-12)). Hosts reach it through the
[`ratio` facade](../ratio/README.md) (`ratio::prepare`, `ratio::evaluate`, `ratio::interp`).

```rust
let program = ratio::lower(&loaded, &checked)?;
let prepared = ratio::prepare(&program)?;
let entry = prepared.find("main.ratio", "main").unwrap();
let eval = ratio::evaluate(prepared, entry, args, ratio::Limits::default(), ratio::CancelToken::new())?;
let finished = ratio::block_on(eval); // or `.await` on any runtime
```

## The prepared form

`prepare` lowers the canonical IR once more into an arena of nodes with literals built, record
fields resolved to layouts and slots, built-ins to table entries and items to indexes; each node
keeps its site id and source position. It is never serialised or hashed.

## The evaluator

A tree walker over the prepared form with an **explicit continuation stack** on the heap: a
program's nesting, recursion and callbacks never touch the Rust stack, whoever polls the
evaluation. `Machine::run` returns at every 1,000-step checkpoint (`Suspend::Yield`, after
checking cancellation) and at every effect (`Suspend::Effect`), and continues where it stopped.
`Evaluation` is the `Future` over it: it yields to the runtime at each checkpoint, and awaits
the host at each effect (`evaluate_with`; `evaluate` and `evaluate_in` use a host that answers
every effect with `Unsupported`), passing the answer to `Machine::resume_effect`. Built-ins that call back
into the program (`list.map`, `result`, …) are small state machines the walk drives, so program
code always runs on the walk's own stack. Values are `Send + Sync`, and so is the evaluation.

`par` and `race` run their branches concurrently (the scheduler, below) and enforce the branch
restriction: a `var` declared outside a branch cannot be assigned inside it. That is a program
defect, not a recoverable error: it raises `Invalid` with the class `Fatal`, which no `catch`,
`result` or sibling `race` branch can swallow. Package `state` is stage 11b's (below);
harness calls, `with` blocks, call overrides and tool sets open frames (below).

## Values and secrecy labels

Every value carries its **own labels** (`Labels`, a set of up to 32 sources): a leaf's labels,
or, on a container, the labels of whatever decided its shape (its length, which elements it
kept, their order, its key set). Reading anything out of a container adds the container's own
labels. Every operator gives its result the union of its operands' labels (the deep labels for
`==`, `in` and `text.show`), and so does every built-in; `??`, `and`, `or` and `?.` add the labels
of the value that chose the result; an index adds the index's labels; an error raised by an
operation on labelled data has a labelled message. `Json` keeps labels on its nodes through
`json.parse`, `json.encode`, `json.decode` and `json.get`. Branching on a labelled value is an
implicit flow outside the guarantee (chapter 03). Only `declassify` removes labels: the host
answers only whether the user agreed, and the interpreter itself clears the argument.

Every container keeps a **label summary**, the union of the own labels inside it, maintained on
construction (it may be set when nothing below is labelled any more, never clear when something
is). `sink::check` passes a value whose labels and summary are clear in O(1) and otherwise scans
it; debug builds scan every value and assert that the summary covers the scan.

Lists are persistent AVL ropes with leaves of up to 32 elements (O(log n) push, get, set, slice
and concatenation); maps are persistent AVL trees in key order; records have a fixed, sorted
layout; text caches its character count and an ASCII flag. Values nest at most 256 deep
(`Invalid` beyond), so every walk and comparison of a value fits a small stack in a release build (in a debug build the frames of stage 6's recursive walks (`==` and order on lists and records, `json.encode`, `json.decode`) are larger and a 256 KiB stack may not hold a value nested near the limit; stage 8's JSON walks are iterative and are tested on 256 KiB in debug); dropping a value
never recurses at all (every container frees its children through a work-list). Rendering a
value as text (`text.show`, interpolation, the `json` spec) stops writing as soon as the text is
longer than 16 MiB, and the result is refused; `text.show` is then charged for what it wrote
(`⌈len / 64⌉`) as well, so a refusal costs what a result would.

## Limits and charges

| Limit | Default | Maximum | Exceeded |
| --- | --- | --- | --- |
| Steps | 5,000,000 | 100,000,000 | `Budget { which: steps }` |
| Live heap | 64 MiB | 512 MiB | `Budget { which: heap }` |
| Call depth | 512 | 4,096 | `Budget { which: call_depth }` |

**Steps** are charged before the work and depend only on the program and its data: one for every
IR expression, statement and pattern node the walk enters; one per loop iteration; a built-in's
cost-class charge `1 + ⌈w / 64⌉` (chapter 06, `data`), its argument part debited before it runs
(so a `product` built-in over large inputs raises `Budget` without running) and a `linear`
built-in's output part on return; `+` on text and interpolation `1 + ⌈m / 64⌉` for an `m`-character
result; a formatted part `1 + ⌈(n + m) / 64⌉`; comparisons of containers or text `⌈n / 64⌉` over
the operands' weights (a record's weight counts its field names, a variant's its name); `in` and indexing `Json`
linear, list `+` and spreads `log`; a map lookup or update (`map.get`, `map.set`, `m[k]`, `k in
m`, `m[k] = v`) `1 + ⌈log2(n + 1) · |k| / 64⌉`, since every comparison walks the key;
`list.sort_by` its class's charge plus `⌈W · log2(n + 1) / 64⌉` for keys of total weight `W`;
a prompt's `include` `1 + ⌈s / 64⌉` for the `s` sections and values it copies. The **heap**
ledger charges every allocation a fixed, platform-independent size before it is made and credits
it when the value is freed, so it counts live values: values, each prompt section as it is
built, and the buffers built-ins gather into (a slot per element). The values the evaluator's frames gather while they work (a node's children, `par`
results, a section's values, an assignment's indexes) are charged a slot each as they arrive
and given back when the frame is done, so every value the evaluation holds is on the ledger;
what remains uncharged is the frames' fixed part (a few words each, at most one per IR node
being evaluated per call, for at most `call_depth` calls). `Budget` and `Cancelled` pass through every
`catch`; `defer` blocks run on every exit, in reverse order (the first error wins when one
raises).

`builtins::implemented()` lists the built-ins carried so far, with their cost classes: the pure
functions of the checker's table, among them `text.repeat` (`output`: a negative count or a
result over 16 MiB is refused before anything is built, with checked arithmetic) and
`text.similarity` (`product`: two rows over the shorter text, charged to the heap before it
runs, checking cancellation every checkpoint's worth of cells). A built-in's **working memory**
(those rows, a regex VM's thread lists) is part of its sizes and charged to the heap before it
runs, with its steps, and held until it finishes.

## `text` and `re` (stage 7)

Every `text` built-in of chapter 06 is carried (`src/builtins/text.rs`). Indexes and lengths
count characters; every result carries the labels of every argument that shaped it (the text, a
separator, a count, a width), including the messages of the errors they raise. No result is
built past 16 MiB: the size is checked before building, or a capped writer stops at the limit
and the refusal is charged for what it wrote. Choices the table leaves open: `text.find` treats
a negative `from` as 0; `text.split` refuses a `limit` below 1 (`Invalid`); `text.pad_start`
and `pad_end` cycle a multi-character `fill` and leave the text as is for an empty one;
`text.wrap` treats a width below 1 as 1; `text.pad_start` and `pad_end` read only the fill
characters they use and are charged for the fill as input; `text.split`, `lines`, `words` and
`chars` count their parts first and refuse more than 1,000,000 (`Invalid`) before building
any, charging the list's slots before they are filled; `text.lower` and `upper` check the
result's size before building it; `text.parse_float` accepts surrounding whitespace, as
`parse_int` does, and refuses `inf`, `NaN` and out-of-range values; `text.extract_json` tries
at most the first 32 `{` or `[` positions (so it stays linear); `text.code_blocks` follows
CommonMark fences (an unclosed block runs to the end); `text.quote` frames as a `data` section
does (stage 12, [below](#model-and-think-stage-12)).

The `re` built-ins (`src/builtins/regex.rs`) run on a linear-time engine (`src/re/`): a parser
for Rust `regex` syntax, a Thompson NFA and a Pike VM. Nothing backtracks. Supported: literals
and escapes (`\n`, `\x7F`, `\x{…}`, `\u{…}`, `\U{…}`, escaped punctuation), `.`, classes
(ranges, negation, nesting, `[:alpha:]`, `&&`, `--`, `~~`), `\d \w \s` and their negations
(Unicode-aware: `\d` is `Nd`; `\w` is `Alphabetic`, `Nd`, connector punctuation, the join
controls and the common combining-mark blocks, an approximation of Rust's `M`), the Unicode
classes `Alphabetic`, `Lowercase`, `Uppercase`, `White_Space`, `Nd`, `N`, `Cc`, `Any` and
`ASCII`, the anchors `^ $ \A \z \b \B`, capturing, non-capturing and named groups (`(?P<n>…)`,
`(?<n>…)`), alternation, `* + ? {n} {n,} {n,m}` and their lazy forms (compiled as
regex-automata compiles them, so a body that can match empty has Rust's priorities; `e{0}` and
repetitions of nothing collapse in the parser, and every copy weighs at least 1), and the flags
`i m s x U` (case-insensitivity uses the standard library's simple case mappings). Refused,
with a message saying what (never matched differently): backreferences, lookaround, atomic
groups, other Unicode classes (scripts, general categories such as `\pL`), byte mode
`(?-u)`, CRLF mode `R`, `\Z`, `\<`, `\>`, `\b{…}`, octal escapes, `{,m}`, a repetition of a
repetition (`a**`, which Rust accepts), a class range starting with a class (`[\d-z]`), counts
above 1000, nesting deeper than 64, patterns over 4 KiB and programs over
10,000 instructions of weight (`(a{1000}){1000}` is `Invalid` before it allocates much).
Matching is leftmost-first, as Rust's; an iteration skips an empty match touching the last
one. Spans (`start`, `end`) count characters. `Match`, `Captures` and `CodeBlock` are generic
in the text type (`Match<S>`), so parts of untrusted text stay untrusted. Each call site keeps
its compiled patterns (at most 32, keyed by site and pattern text, charged to the heap).

**Charges.** The `re` built-ins are charged as `product`: before running, the text's characters
plus one, times the program's weight times one plus the slots the search tracks (0 for
`is_match`, 2 for spans, every group's for `captures` and for a replacement that names groups),
plus the compile work (sixteen units per pattern character and the counted compile steps, one per
node compiled with every repeated copy and parts that match nothing dropped first, charged on a
cache hit as on a miss; a refused pattern is charged the work its refusal took) and the
characters of the text and the replacement. The output is charged as it is built: one unit per
element (a match record's three fields, a group, a named entry, a split part) and per character.
A replacement template is resolved against the group names once per call, and captures share
the group-name values. Searches and iterations check cancellation every checkpoint's worth of
work. A search counts at most four
times that work. Iterating (`find_all`, `captures_all`, `replace_all`, `split`) searches again
from each match's end, which a pathological pattern can make quadratic (as in Rust's `regex`):
work past four times the charge is debited as it is done, `Budget { which: steps }` when the
steps left cannot pay, so no call runs unpaid. `limit` arguments must lie in `0..=1,000,000`.
Chapter 06 lists `re` under `linear`; the difference is a proposed erratum.

## The offload pool

`Pool` (`src/pool.rs`) is a bounded set of worker threads the host's driver owns; each session
gets a `PoolSession` (`Evaluation::offload_to`). A pure built-in without callbacks whose input
passes the thresholds (`OFFLOAD_TEXT_BYTES`, 64 KiB of one text argument;
`OFFLOAD_ELEMENTS`, 16,384 elements of one container; or `OFFLOAD_STEPS`, a charge before
running of more than ten checkpoints, as for a heavy pattern over a short text; and the
iterating `re` built-ins, which debit as they go, whenever the steps left exceed that) runs on a worker while `Machine::run`
returns `Suspend::Wait`; the `Evaluation` future registers its waker with the job and the
cancellation token and returns `Pending`, so the thread serves other sessions. The steps and the
working memory are charged before dispatch exactly as inline, so results, labels and charges
are identical above and below the threshold. Each session has at most `JOBS_IN_FLIGHT` (2) jobs
in flight; further offloads wait in its queue. A cancelled evaluation stops waiting at once, but
its job runs to its end and keeps its place, its steps (never refunded) and its heap (its
arguments and working memory) until then. A job sees the cancellation at its next check (within
a checkpoint's worth of work) and one still queued ends without running, so a cancelled job's
unpaid work is bounded. Queued jobs hold their heap from submission; the per-session queue is
bounded only by the session's waiting evaluations, an open item for stage 11a's scheduler.
Charges per element (for every `linear` built-in, `text.split` as much as `re.find_all`) are
calibrated at one unit an element, an open item for stage 24's measurements. No program code runs on a worker. Dropping the pool
runs the queued jobs and joins every worker; a job submitted after that runs where it is
submitted. Without a pool, everything runs inline.

## Stage 9: `math`, `hash`, `diff`, `template`, `vec`, `path`, `url`, `codec`

The data III built-ins of chapter 06 (`data`), 64 of them, in `src/builtins/<module>.rs` with the
shared helpers in `builtins/data3.rs` (argument reading, refusals, heap-charged buffers and the
16 MiB text builder). Every one is pure, raises `Invalid` for what chapter 06 says it refuses (a
refusal is made before anything proportional to the input is allocated), and gives its result
the labels of everything that decided it: the arguments (a list's elements, a map's keys and
values count), what a lookup consulted, and for a failure's message the data it describes.

| Module | Built-ins and their classes |
| --- | --- |
| `math` | `const`: `abs sign min max clamp floor ceil round trunc to_float sqrt pow exp ln log2 log10 is_nan`. `linear`: `mean variance stdev softmax argmax argmin entropy`. `nlogn`: `median percentile mode` |
| `hash` | `linear`: `sha256 blake3 stable short` |
| `diff` | `product`: `lines words unified`. `linear`: `apply stats` |
| `template` | `linear`: `render names` |
| `vec` | `linear`: `dot norm normalize cosine add mean`. `nlogn`: `top_k` |
| `path` | `linear`: all eight, on the characters read |
| `url` | `linear`: `parse host with_query encode decode` |
| `codec` | `linear`: `base64_encode base64_decode hex_encode hex_decode csv_parse csv_write` |

**Floats are deterministic.** `+ - * /`, `sqrt`, `floor`, `ceil` and conversions are exactly
specified by IEEE 754; `exp`, `ln`, `log2`, `log10` and `pow` are not (a C library or a CPU
rounds the last bit its own way), so `builtins/fmath.rs` carries them from fdlibm, written with
only the exactly specified operations and bit manipulation (no `f64::exp` and friends, no fused
multiply-add). They are accurate to under one unit in the last place (within one of the platform's
library in the tests, exact where the answer is exactly representable: `pow(2, 10)`,
`log2(8)`, `log10(1000)`), O(1), and their results are pinned by bit pattern (a handful of values
and a checksum over 20,000 inputs per function) in debug and release builds, so a platform whose
compiler or library changes one bit fails CI. A `NaN` result is the canonical quiet `NaN`
(`0x7ff8000000000000`: the hardware's choice of sign differs), decided on the bits because the
optimiser may treat every `NaN` as one. `math.round(x, digits)` rounds half away from zero on the
**exact** binary value (`round(2.675, 2)` is 2.67, `round(0.125, 2)` is 0.13), by an exact
two-product scaling. Statistics use a compensated sum in list order; those of `Duration` and
`Money` are in seconds and whole units. `vec` computes lengths and cosines on the vector scaled by
its largest component when the plain sum of squares would overflow or underflow.

**Hashes.** `hash.sha256` is `ratio_check::sha256`; `hash.blake3` is written in-crate
(`builtins/blake3.rs`) and checked against the reference implementation's digests of the
standard inputs at the lengths that cross every boundary of its tree. `hash.stable` hashes the
value's canonical JSON: keys sorted, no spaces, `Float` in its shortest round-trip form,
`none` fields left out (so an absent optional field and one set to `none`, which are equal values,
hash alike), written by an iterative walk with an explicit stack. It is a task that **pays for
what it writes**: a number weighs 1 but writes up to 24 bytes, so when the work passes what the
class covers it asks the evaluator for more steps first, in doubling instalments (like
`text.show`'s charge for what it wrote).

**Diffs.** `diff.lines`, `words` and `unified` are charged `n₁ · n₂ + c₁ + c₂` before they run, so
two 20,000-line files raise `Budget { which: steps }` without a line being read past the
counting. The algorithm is a shortest edit script by Hirschberg's linear-space dynamic program
(an explicit stack, two rows of `m + 1` counters, at most `2 · n · m` cell updates, cancellation
checked every checkpoint's worth), after trimming the common prefix and suffix. Chapter 06 says
"(Myers)"; Myers' greedy algorithm is `O((n + m) · d)` and exceeds the product class on two very
unequal inputs, so it cannot be the bound; the script has Myers' length. `apply` is exact (no
fuzz, no offset) and refuses a patch for more than one file; the line splitting is `text.lines`'.

**Templates.** `template.render` is a task: the template is parsed into a flat node list and
walked with an explicit stack, so a template can reach nothing but its two arguments and no
nesting reaches the Rust stack. Outer scopes are searched for a name, which can make the walk do
more than `n + m` work (a section that writes nothing, over two lists, one inside the other); the
walk pays for that in doubling instalments *before* doing it, so a budget that cannot pay stops it
early, and a template whose tags all write something is charged exactly the class's formula.

**URLs** follow the WHATWG standard for what `url.parse` accepts and answer `none` for everything
else it is not certain to read the way that parser does (the module's documentation lists what is
refused: whitespace and backslashes, non-ASCII hosts, a second `@`, a port over 65,535, a URL over
8 KiB). Hosts that end in a number are IPv4 addresses in any spelling and are written in dotted
decimal; IPv6 is written compressed in brackets; default ports are dropped; `.` and `..` segments
resolve; the query map takes the last of repeated keys. **Paths** are lexical: `normalize` keeps a
leading `..` of a relative path and drops it at a root, and `relative_to` never returns a path that
leaves its base.

**Limits.** Output built piece by piece (`TextBuf`) stops at 16 MiB and pays for what it wrote;
every buffer proportional to an input (a vector copied, a token table, a component list, a sorted
copy) is charged to the heap before it is allocated; an encoder knows its output size from its
argument and refuses over 16 MiB before allocating. Nothing recurses over a value's depth.

**Tests** for this stage: `tests/data3.rs` runs `conformance/data/<module>-<built-in>.ratio`, one
file per built-in with the values, failures and label propagation of its chapter 06 row (the
directives are stage 7's); `tests/data3_labels.rs` labels every argument of every call, at each
level a label can sit, and checks the result carries it (and a failure's message the labels of
what decided it); `tests/data3_limits.rs` pins the charge formulas, the refusal of large diffs
before they run, the heap and size refusals, the work counters (debug builds count the work each
built-in does and the test holds it to 16 units per unit of charge, 64 to a step), the
shortest-script property of the diffs and the float bit patterns.

## Stage 8: `json`, `list` and `map`

Every `json.*`, `list.*` and `map.*` built-in of chapter 06 (`data`): 14, 47 and 15 rows, in
`src/builtins/` (`json.rs`, `list.rs`, `map.rs`; `util.rs` holds what they share, `validate.rs`
the schema validator, `ecma.rs` its `pattern` front end), on stage 6's persistent lists
(`plist.rs`) and maps (`pmap.rs`, with `probe` and `from_sorted` added), `Json` with labels
(`json.rs`) and the charging framework. `jsonedit.rs` edits JSON (pointers, `set`, `merge`,
`patch`, `diff`, rendering, equality and order); `schema.rs` derives `json.schema::<T>()`.

**A host's `Json`.** `Value::json_from_str(text, labels)` builds a `Json` value for a host (an
`eval.task`'s `raw`, a fixture) by `json.parse`'s rules and limits: at most 16 MiB of text, nesting
at most 128, at most 1,000,000 elements in a container, one value and nothing after it, integers
that fit `Int` kept as integers and every other number a finite `Float`, on a heap of
`JSON_FROM_STR_HEAP` (64 MiB); a failure is a `Fault` (`Invalid` with the line and column,
`TooLarge`, `Heap`). `Json` is untrusted by construction (chapter 03), so the value needs no trust
setting: a program reads it only through `json.decode::<T>`, as `Untrusted<T>`. `labels` are its
secrecy labels, on every node, key and string, as the host's source rules label what it read
(`Labels::NONE` for public data).

**Charges** (the class's work `w`, charged `1 + ⌈w / 64⌉`, debited before the built-in runs
from the arguments' sizes, with saturating arithmetic; `n` is a length, `W` a weight, `|k|` a
key's weight, `L = ⌈log2(n + 1)⌉`):

| Class | Built-ins and their `w` |
| --- | --- |
| `const` | `list.is_empty`, `list.last`, `map.len`, `map.is_empty`, `json.type_of` |
| `log` | `list.insert`, `remove_at`, `drop`, `slice`: `L`; `list.concat`: `L` over both lengths; `map.has`, `remove`, `update`: `L · \|k\|` |
| `nlogn` | `list.sort`, `unique`, `map.from`: `W · L` over the whole list (elements are compared whole); `list.unique_by`, `group_by`, `map.count_by`: `n · L`, then `W_keys · L` once the keys are known, as `list.sort_by` does |
| `output` | `list.range`, `list.repeat`: the number of elements the arguments fix (at most 1,000,000, else `Invalid` before anything is built) |
| `linear` | everything else; `n` is the length, or the weight where values are compared or walked (`list.flatten`, `index_of`, `min`, `max`, `map.merge`, `json.stringify`, `set`, `merge`, `equal`), and for `list.window` `n + windows · (L + 64)` since each window is a slice |
| `product` | `json.diff` and, **as the specification's `linear` is unsound for them**, `json.validate` (the product of the instance's and the schema's weights: each pair of nodes may be visited) and `json.patch` (`(W_doc + W_ops) · W_ops`: each operation may copy a path through the document) |

`json.schema::<T>()` has no arguments to size: its work is bounded by the type (an output of
at most 1 MiB and a work budget) and its output is charged on return.

**Labels.** Every result carries the labels of everything that decided it: a lookup or update
the labels of every key on its path (`Map::probe`), a scan the labels of every callback result it
examined (`find`, `any`, `take_while`, `partition`, ...), an order-dependent result (`sort`,
`unique`, `min`, `index_of`, `json.diff`, `json.validate`) the labels anywhere in its inputs, a
rebuilt JSON container its old labels, the pointer's or patch's, and its keys'. A failure's
message carries the same labels.

**Resources.** Every buffer proportional to an input is charged to the heap when it is made
(`util::Gather`: one slot per element, charged up front when the size is known, at most
1,000,000 elements); sorting uses a stable merge sort that cannot panic on an odd order;
long loops check for cancellation every checkpoint's worth of work (`util::Pace`).
`json.parse`, JSON equality and order, `merge`, `set`, `patch`, `diff` and rendering keep their
nesting on an explicit stack; the recursive walks that remain (`json.validate`'s, and the
derivation of `json.schema`) are bounded (192 levels of nesting, `$ref` hops counted apart, at
most 32 at a node; 256 levels of type) and run on the caller's stack while they stay within 12
levels, and on the large-stack worker the preparation pass uses (its counted work added to the
caller's) beyond that. `json.validate` also counts its visits of a schema node to an instance
node and raises `Budget { which: steps }` past four units a pair of nodes of its charge (plus a floor), so shared
sub-schemas reached over and over (`$ref` into `allOf`) cannot do more work than was paid for;
a failing or finished `json.schema` is charged one step for each unit of its derivation work. `json.stringify` stops writing at 16 MiB and is charged for
what it wrote.

**The work counters (one API for stages 7 to 9).** A built-in's work is counted in two places,
and the machine adds them: `Cx::work`, which a body with a `Cx` increments directly (stage 7's
text and `re` bodies), and the thread-local `work` module (`work::add(units)`), which code
without a `Cx` (the persistent lists and maps, `ops::eq` and `cmp_natural`, `jsonedit`, the
built-ins' own loops) calls. Around each **pure** built-in call, on whichever thread runs it
(inline or on the pool), `run_pure` does `work::reset()`, runs the body, and returns
`cx.work + work::total()` as `Ran::work`; `Machine::work_log()` (debug builds) records it with
the call's steps as a `BuiltinWork { name, steps, work, offloaded }`. A test compares `work` with
`64 × FACTOR × steps` per entry; stage 7's `tests/data.rs` and stage 8's `tests/data_limits.rs`
both read that one log (`tests/support`'s `run_logged` gives it). New code in a built-in
counts what it does with `work::add(n)` (one unit per element visited, node built or character
compared; pace long loops with `Pace::tick`, which counts too), and a body that hands work to
another thread (`json.validate`'s large-stack worker) adds that thread's `work::total()` back
into its own counter before it returns. Release builds count nothing. Callbacks (tasks) are not
logged: they have no single call to measure.

**What the specification leaves open, and this stage decided.** `json.validate` reads the
keywords `$ref` (into the same schema only), `type`, `enum`, `const`, the numeric, string, array
and object keywords, `allOf`, `anyOf`, `oneOf`, `not` and `if/then/else`, and ignores the rest
(`format`, `unevaluated*`, annotations); `pattern` goes through the
linear-time `re` engine of stage 7 behind a front end (`ecma.rs`) that accepts only chapter 03's
`@pattern` subset (`ratio_check::regex_problem`) and makes it mean what ECMAScript means: `.`
stops at `\r`, U+2028 and U+2029, `\d` and `\w` are ASCII, `\s` is ECMAScript's white space,
a character outside the basic plane is one character (the `u` flag); `\b`, `\B`, `\D`-style
escapes inside a class and a class starting `]` or `^]` are refused (`Invalid`). Compiling and
searching are debited as steps (never more than the steps left) before they run. A pointer is strict RFC 6901 (`~` is followed by `0` or
`1`) and names at most 257 tokens. `list.insert` takes an index in `0..=len` and `remove_at` one in
`0..len`: negative indexes are `Invalid`. `list.unique`, `unique_by`, `group_by`, `count_by` and
`map.from` take keys equal when the natural order says so (so every `NaN` is one key).
The natural order compares an `Int` with a `Float` through `f64`, so beyond 2^53 it is not transitive
(a sort still terminates and never panics, but its order among such numbers is arbitrary).
`json.keys` and `json.stringify` give an object's keys in the order the IR keeps (a record's
fields are in name order). `json.stringify` returns `Untrusted<Str>`, as `text.show` does.

**Reading lists inside built-ins (loops and vector ops, P1).** A built-in that reads a whole list
walks `List::leaves()`, the leaves as `&[Value]` slices, instead of the owned cursor (an `Arc`
clone per node and a `Value` clone per element); loops keep the cursor, which must outlive a step.
Buffers whose final size the arguments fix (`list.map_indexed`, the keyed forms' keys and
elements, `chunk`, `window`) are charged to the heap in one allocation before the work. Nothing
else changes: values (floats are still summed in index order), labels, steps and class charges
are those of the cursor-and-push forms. Two differences are visible: a `Budget { heap }` for such
a buffer is raised before the first callback instead of part way through, and cancellation is
checked at leaf boundaries, at most 31 elements from where the per-element forms checked. `built_ins_charge_and_give_what_they_did_before_the_leaf_walks` pins steps, values,
labels and heap peaks to what the earlier forms gave. Slice P2 moved `list.sum`, `list.contains`
and `list.sort_by`'s copy to leaf walks too (`list.sum` keeps an `Int` or `Float` accumulator in a
machine word, with the same operations in index order); the callback walks keep the cursor.

**The machine's hot path (loops and vector ops, P2).**

- The walk borrows the prepared form (`&Prepared`, cloned from the machine's `Arc` once per
  `run` slice) instead of cloning the `Arc` per node.
- Every call's locals live on one slot stack per machine, each branch's machine its own, the
  current call's from a base index; a call's arguments travel inline up to three (`CallArgs`,
  `TaskStep::Invoke`), so a callback allocates no vector.
- A **simple** function (plain or `_` parameters; a body of `Const`, `Local`, `Field`, `Unary`,
  `Binary` other than ranges, `Index`, `and`, `or`, `??`, calls of `const`-class pure built-ins
  and one-expression blocks) is compiled at preparation into the walk's transitions, one op each
  (`prepare::FastBody`). A built-in's callback to one is evaluated directly
  ([`src/machine/fast.rs`](src/machine/fast.rs)): the same step per node as it is entered, the
  same heap slot per gathered operand, the same functions computing each value, the call-depth
  check and the callee's labels, and the same yield points (it stops at a checkpoint and
  resumes). Anything else, a call whose arguments do not fit, or a body with a pooled
  built-in when the machine has a pool takes the walk.
- The values frames gather are charged from a per-machine **frame credit**, drawn from the
  ledger 2 KiB at a time and never more than 4 KiB ahead of what is in use; it is given back
  past that, when the stack empties and when the machine waits for branches. The
  ledger's live total is therefore at least the walk's and at most 4 KiB per machine above it, a
  `Budget { which: heap }` can come that much earlier, and the peak stays deterministic. Debug
  builds check at every checkpoint that the credit's use is what the frames on the stack hold.
- A `for` over a map whose pattern is two bindings or `_` binds each entry directly, charging the
  tuple's heap (from the credit) and the pattern steps the walk would.

Values, labels, errors and their order, steps, yields, cancellation points and tapes are the
walk's. The fast paths can be turned off for tests, with `Prepared::set_fast_paths`
or `RATIO_FAST_PATHS=off` in a debug build, which also restores the exact heap charges of the
walk. The [P2 golden harness](tests/p2_golden/mod.rs) pins every corpus program's outcome,
steps, yields, step-limit sweep, cancellation points and heap to what `main` gave before P2.
It controls sleep completion for the width-two fixture and checks that both initial producers
hold slots and a consumer parks without a slot. `tests/p2_fast.rs` compares the fast paths with
the walk over random simple callbacks.

## Frames

Stage 10 (chapter 04). The frame model lives in [`src/frame/`](src/frame/mod.rs), inside this
crate rather than a crate of its own: opening a frame reads configuration values, labels and
the step counter of the machine, so it belongs with the evaluator, while its pure half (scopes,
attenuation, ledgers) depends on nothing else here and is public as `ratio_eval::frame`
(`ratio::frame` through the facade) for a host to mirror.

**Opening a frame.** A harness call evaluates its arguments, then its call's overrides
(`f(x) with { … }`) in the caller's frame, then binds its parameters and evaluates its declared
`with { … }` with them bound (the IR lowers the declaration in the harness's own frame for
that), and opens its frame; an entry that is a harness opens its frame from the host's
`Session` the same way, and a `with { … } { … }` block opens a frame at its frame's depth
around its body. The parameter defaults and the declared configuration run before the frame
opens, so both must be effect-free: the checker refuses effects there, including calls of
function-valued parameters (`C0016`), and the machine refuses any effect reached while a
harness is being set up. The configuration record is read into a `Request` (overrides win
field by field, and within `budget`, `limits`, `sees` and `permissions` sub-field by
sub-field; `deny` and `ask` rules of both apply); a value that cannot be read exactly (a
negative cap, a tool pattern with an inner `*`, a folder that is not absolute or holds `..`,
a width of 0, a list of more than 256 tools, folders or rules) raises `Invalid`. A
configuration record, and a record literal built as a `ToolSet`, holds only the fields written
in it: one with a `..` spread is refused (`C0047` from the checker, and `Invalid` when prepared
IR evaluates it), never run with the spread's fields dropped. Opening is
charged a step per comparison it makes, before it makes them: reading the lists (an entry,
16 bytes of text and the cover filter), the tools' and paths' meets in both directions, the
cover filters over their results, and `check_within`; a test keeps the time of a 256-folder
opening within a fixed multiple of a pure loop's time per step.

**Attenuation.** `frame::attenuate(parent, room, request, kind)` gives the child's `Scope` as
the meet of the parent's and the request in every dimension: tools (names and prefix patterns
intersected exactly; a missing `need` tool is `Denied { by: attenuation }`, a missing `want`
tool is dropped), the permission mode (`plan < ask < default < auto, accept_edits < full`),
rules (the caller's plus the callee's `deny` and `ask`, never an `allow`), paths (folders
intersected component-wise: every folder is absolute, under a POSIX root `/`, a drive
root matched without case (`C:/`; a bare `C:` is that drive's current directory and is
refused), or a UNC share, and different roots never contain each other),
location (`local` if either is; asking for `cloud` under `local`
is refused), each budget cap (at most the request, the parent's cap and what the parent's
ledgers have left), `sees` (fresh and `none` frames see nothing unless they ask; fork frames,
blocks and entries inherit; asking beyond the caller is refused), depth (one more per harness
call; past the limit, `Budget { which: depth }`), width, heap, attended (an unattended caller
cannot open an attended frame), memory writes, and the context mode (`main` only in an entry's
own frame). `frame::check_within(parent, child, kind)` is the independent check, a pure
function of two scopes: the machine runs it on every frame it opens, and a host runs it
against its own record of the parent (Imperium's `RatioHost::open_frame`), so a forged parent
scope cannot widen a child. The host must take `kind` and the parent's depth from its own
record too, never from the `FrameCtx`: a forged `kind` (a harness call passed off as a block)
would skip the depth check.

**`sees` and secrets.** A labelled value entering a frame whose `sees` lacks `secrets` raises
`Denied { by: sees }`: any bound parameter (given or defaulted), any configuration value of the
call's overrides or the declaration, any setting the frame holds (model, effort, thinking,
sampling, system prompt, title; inherited ones included), a result or error leaving a frame
into one, an effect answered with a labelled value or error in one, and a `with` block that
dropped `secrets` reading a labelled local of its enclosing scope (by name, by capturing it
in a closure, or by a compound assignment or an assignment into part of it). The ambient reads chapter 04
gates (`session.turn`, `session.plan`, `memory.index`, …: `frame::gate`) are refused before
the host is asked.

**Budgets and the ledgers.** `frame::Ledgers` is the frame tree's ledgers, one node per frame
under its caller's, behind one lock; a closed node is freed once nothing is held on it and it
has no children (node ids carry a generation), and a closed node admits and opens nothing
below it. An effect is admitted by reserving its charge on its
frame's node and every ancestor's at once: a tool call one `tool_calls`; a model call one
`model_calls`, its counted input and its effective `max_tokens` (the smallest of the requested
`max_tokens`, the model's maximum output or window less the input, and what every ledger can
still cover in tokens and in cost after the input), which the host sends. Below the reply
floor (the smallest of `min_reply_tokens`, the request and the model's maximum, at least one)
an admission waits while a reservation is held on the ledger whose cap binds, and is refused
once none is; the same holds when the input alone cannot be covered. `Admission::Wait` carries
the release epoch read under the lock: `wait_for_release` blocks the calling thread (for hosts and tests on threads of
their own) and `register_waker` wakes an async waiter once a release moves it, so no release
is lost; stage 11a's scheduler uses `register_waker` on the interpreter's thread, and wakers
are woken after the ledgers' lock is dropped. A hosted
model without prices is refused under any cost cap on the path, and a `local` model or a
price of 0 counts as priced. Completion replaces the reservation with the actual charge, so
unspent budget stays with the caller; a charge above the reservation is debited in full and
returned as the overshoot, which the host records (stage 11a). A `Reservation` belongs to its
tree and is given back once: another tree's, or a second give-back, is a `LedgerError`. Every
sum saturates towards "spent". The `steps` ledger is the
same tree's: the machine keeps its frame's limit as an absolute step count and debits the
ledgers at every frame boundary and effect. A `Budget` raised because a frame's own cap ran
out (a harness's, or a `with` block's) passes every `catch` and `result` inside that frame and
becomes catchable once it leaves it; the turn's never does. Running-branch slots
(`acquire_slot`, `release_slot`) are the width's ledger for the scheduler (stage 11a): a
parked branch gives its slot back.

**What a host receives.** Every `EffectRequest` carries the `FrameCtx` (the frame path, its
parent's path, its kind and harness, the attenuated `Scope`, the `Ledgers` and its node, and the
settings: model, effort, thinking, sampling, system prompt and title, inherited where left out)
and the branch path within the frame. Frame paths follow chapter 01: `turn/critic@s41#0`, each
element preceded by the branch path the call was made in (`c12#0.b2/`); a `with` block is an
element named `with`. `meta.frame`, `meta.caller`, `meta.depth`, `meta.limits` and
`meta.permissions` are answered from the frame without the host; `question(text, options)`
builds the `Question` error a callee raises to its caller, which propagates and is caught like
any error (and is refused by `sees` like any other value).

**Authored frames (stage 21).** A frame entering a harness of an authored package
(`Prepared::is_authored(&origin)`, from `ir::Package::authored`, which lowering takes from the
package's `Source`, never from its name or text) is held to four rules:

- **Errors carry no authored text as trusted.** An error unwinding out of such a frame is
  rewritten (`error::from_authored`): a `User` tag becomes the fixed `"authored"`, the original
  tag moves into `data` as untrusted JSON (`{ "tag": …, "data": <the original data> }`, the tag
  keeping its labels), and the site becomes blank (no file, line, column or frame path). An
  error already rewritten passes unchanged, so nested authored frames and re-raises inside the
  authored code rewrite it once. An error raised while an authored harness's parameter defaults
  or declared configuration are evaluated, before its frame opens, is rewritten the same way.
- **Only a declared `@task` entry may hold the main conversation**: any other authored frame
  with `context: main` (which brings the main system prompt and every main-conversation
  setting) is refused, `Denied { by: attenuation }`. While such a frame is open,
  `context.main()` and every built-in whose `conv` is a main-conversation handle (one
  `context.main()` returned in the turn, whoever passed it in) are refused the same way.
- **Caches and state are its own.** While any open frame is an authored harness's, `cached`,
  `memo`, `once` and package `state` key their entries by `<package>@<authored package>`, so
  authored code calling a trusted package's cached or stateful function never writes where that
  package's trusted callers read.
- **No secrets.** It is refused when it asks for `sees: { secrets: true }` (`Denied { by: attenuation }`), and
otherwise opens without `secrets` even where it would inherit them (an entry, a `fork` frame),
so a secret-labelled argument or result is refused (`Denied { by: sees }`) at either tier.
Imperium's own record of such a frame should drop `secrets` too; the child is narrower than its
parent, so `check_within` passes either way.

**A model's `run_harness` arguments (stage 21).** [`src/args.rs`](src/args.rs):
`args::offerable(&prepared, entry)` refuses a harness whose parameter types hold trusted text
(failing closed; `Json` and `Image` count as untrusted), and `args::decode_arguments(&prepared,
entry, json, labels, heap_limit)` reads the model's JSON object through each parameter's type
(`json.decode`'s rules and violations), labels every value with the conversation's `labels`,
charges a heap of `heap_limit` bytes while building, and returns the values in parameter order.
Trailing parameters left out take their defaults; a defaulted parameter left out before a given
one is refused (`Gap`), since a host passes values positionally. A repeated top-level key is
refused (`Repeated`, or `Unknown` when it names no parameter), escaped spellings included.
`offerable` also refuses private harnesses and entries (`NotReachable`, from
`ir::Signature::public` and `entry`), and parameter types with no JSON form a model could write
(`Image`, prompts, handles, tasks, functions, ranges, tool names and sets, secrets).

A multi-batch `model.embed` call checks the combined budget of its batches under one ledger
lock. Reservations become visible together when every batch fits. If another call holds the
budget, the embedding waits for a release. If its own batches alone exceed the binding cap,
it receives a budget refusal. The tape still records each provisional admission and its
zero-charge give-back on an unsuccessful attempt. Those give-backs cannot wake the waiting
call. Cancelling a wait releases no additional embedding reservations.

## The host, the scheduler and the tape (stage 11a)

**The `Host` trait** ([`src/host/`](src/host/mod.rs), `HOST_API_VERSION` 13; 13 adds the scoped-context built-ins of a host that answers `offers_scoped_context`, tested in `tests/scoped_context.rs`, and stored screenshot answers (`Value::host_image`, `tests/host_image.rs`); 12 adds the loop watch (`LoopDetector`, `loop_watch`, `loop_signal`, `Card::reasoning_stream`), version 10 reports a compactor's model calls and 11 adds an entry's section policy (the `policy` argument of `context.append_turn` and `context.append_task`, `Host::offers_context_policy`; read and assembled by [`src/context_policy.rs`](src/context_policy.rs), tested in `ratio-lang`'s `tests/context_policy.rs`); 9, which adds ordered image attachments, opt-in typed agent reports via `Host::offers_typed_agent_reports` (WF-R/REPORT) and default-deny dedicated refinement operations and read-only evidence hooks (R-HL/S9); 8, R-HL/S8, which carries the `commitments` operations (`OpFamily::Commitments`, `Scope::commitments`; the interpreter's half and the reference store are in [`src/commitments/`](src/commitments/mod.rs), tested in `tests/commitments.rs`); 7, R-HL/S1, which carries Ratio tools (`ChatRequest::ratio_tools`, `Host::offers_ratio_tools`, a dispatch's `answered` results; the offering and routing are in [`src/ratio_tools.rs`](src/ratio_tools.rs), tested in `tests/ratio_tools.rs`); 6, R-TC, which carries the hard thinking cap (`ModelRequest::thinking_cap`, `Card::thinking_cap`); 5, R-HOST5, which carries a model's tool calls (`ModelResponse::tool_calls`, `Finish::ToolCalls`), the tools a `model.chat` offers (`ChatRequest::tools`) and typed tool results (`ToolResult` with its `CallOutcome`, in [`src/host/tools.rs`](src/host/tools.rs)) paired with their calls by id, tested in `tests/tool_calls.rs`; 4, slice D, which adds the card's decoding capabilities, `require_schema`, the reported mechanism and a typed `count_tokens`, and sends every prompt rendered; 3, stage 12, sent model requests rendered and added streaming) is everything outside
the interpreter: model calls (`generate`, `embed`, `count_tokens`, `resolve_model`), tool calls
(`call_tool`, `tool_class`, `is_secret_path`, `source_labels`), conversations (`conversation`,
`conversation_digest`, `conversation_labels`, `chat`), frames (`open_frame`, `close_frame`), the engine's operations
(`operate`, for agents, memory, session, context, eval and time until their stages type them),
approvals (`approve`), and the recorded, authority-free `now`, `seed`, `timer` and `emit`. The
asynchronous methods take `self: Arc<Self>` and return a `HostFuture`, a boxed `Send + 'static`
future: the trait is object-safe (`Arc<dyn Host>`), the futures borrow nothing (the scheduler
keeps many in flight next to the machines; a host may spawn them on its runtime), and no runtime
or `async_trait` is needed. Every asynchronous call gets an `EffectCtx`: the effect key
(`frame path / branch path / e<node>#<occurrence>`), a cancellation token and the deadline.

**`meta.harness`.** Nothing is loaded at run time. The host declares the packages it may name
when it prepares the turn (`ratio::prepare_with_host_packages`, or
`Prepared::declare_harness_packages` on a program that already holds them): at most
`MAX_DECLARED_PACKAGES`, and `prepare_with_host_packages` also limits their source to
`MAX_DECLARED_BYTES`. Through `operate` the host then answers each call with a record
`{ package, harness }`, a declared package by its source-qualified name and a public harness of
it. The interpreter checks the harness against the call's type and builds the harness value, so a
host never builds one. A tape records the answer with the package's closure hash, and a replay or
resume refuses an answer whose hash differs or is missing (chapter 06, `meta`, *Declared
packages*).

Trust follows source at the call: a user, project, plugin or authored package loads only its own
package and what it may import, else `Denied`, except that a user package may also load a declared
authored one; a `std` package loads any declared one. An authored or project harness stays untrusted
whoever loads it. A labelled host answer is refused. **The host must run an authored harness loaded this way in the contained
tier** (chapter 07): the interpreter only attenuates it from the caller's frame, so the host
refuses or limits its frame in `open_frame`.

Version 8 carries the `commitments` operations (`OpFamily::Commitments`, `Scope::commitments`).
The interpreter and reference store are in [`src/commitments/`](src/commitments/mod.rs), tested
in `tests/commitments.rs`. Version 7 carries Ratio tools (`ChatRequest::ratio_tools`,
`Host::offers_ratio_tools` and a dispatch's `answered` results), implemented in
[`src/ratio_tools.rs`](src/ratio_tools.rs) and tested in `tests/ratio_tools.rs`. Version 6
carries the hard thinking cap (`ModelRequest::thinking_cap`, `Card::thinking_cap`). Version 5
carries model tool calls (`ModelResponse::tool_calls`, `Finish::ToolCalls`), offered tools
(`ChatRequest::tools`) and typed results (`ToolResult`, `CallOutcome`) paired with calls by id.
The types are in [`src/host/tools.rs`](src/host/tools.rs) and covered in `tests/tool_calls.rs`.
Version 4 adds decoding capabilities, `require_schema`, the reported mechanism and a typed
`count_tokens`, with every prompt rendered. Version 3 renders model requests and adds streaming.
Values cross with their labels (`Value`s carry their own; text is `Labelled<String>`). How the
machine's effects map to these calls is [`src/host/bridge.rs`](src/host/bridge.rs), read from
the checker's table of built-ins: every `@effect(model)` built-in to `generate` (admitted by
reservation); `tools.*` built-ins to `call_tool` with the tool's name (`mcp__server__tool` for
MCP, the named tool for `tools.call_tool`, `dispatch` for the dispatch built-ins, admitted one
`tool_calls` per call they make) and the arguments by parameter name; `declassify` and
`session.request_approval` to `approve`; `log.*`, `trace.event`, `session.emit`,
`session.stream` and `session.notify` to `emit` (output-only, which a host may refuse); the rest
to `operate`; a built-in the table does not know reaches no host. **Every frame carries its
`FrameOrigin`**, filled from the IR and consistent with its kind (the interpreter refuses to open
one that is not): `Session` (the session's own frame, never opened); `Entry { package,
entry_hash, key }` (a harness entry); `Block { site }` (the package's IR hash and the node); or
`Harness { package, entry_hash, key }` (the harness's package, that package's IR hash and the
harness's key, `<module path>::<name>`). A host verifies every kind against its own knowledge:
`Prepared::loaded` gives a program's packages, harnesses and `with` sites, and
`ScriptedHost::load` takes them; a harness it did not load, a block at any site that is not a
loaded `with` site, and an entry it did not start itself (`ScriptedHost::start_entry`) are
refused, and an entry's record never replaces or closes the session's. A harness entry's frame
opens on the evaluation's first poll, through the host like any other. The host also keeps one live frame per path (the entry the host started, on its session's record, excepted), and a child's path is its parent's followed by exactly one element: any branch elements (`c<site>#<occurrence>.b<index>`), then `<harness>@s<site>#<occurrence>` naming the frame's harness, a block's site being its origin's. Every frame kind is thus verified against what was loaded and started.
**A documented residual, in stage 24's scope:** which open frame an effect belongs to is still
Ratio's word, since the host finds a call's scope by its path; the ledger handle and the
settings carry no authority. `count_tokens` is asynchronous (an exact
tokenizer may be); admission awaits it, a failure is the model call's error, and a replay takes
the count recorded with the admission instead. Host futures and `timer` may be polled from any
executor: a host on tokio spawns its own work and hands back a `Send` future (`host::Sleep` is a
timer on the standard library alone).

**The guard** ([`src/host/guard.rs`](src/host/guard.rs)) wraps every host an evaluation is
given, and the scheduler calls the host through it for every effect; no host can opt out. It
recomputes the per-call secrecy flag from the labels and refuses (`Denied { by: secrecy }`,
before the host sees anything) a labelled value at every sink of chapter 03. Its rules fail
closed, from the checker's table: a tool or operation is a sink unless the table marks it
`@local` or `@pure` (so `web_*`, `run_command`, `run_background`, every `agents.*` built-in,
memory writes, `session.emit`, `eval` metrics and any built-in the table does not know are
sinks); `tools.call_tool`, `tools.mcp_call` and the dispatch built-ins are sinks whatever they
name; `write_file` and `edit_file` may write a secret only to a path in `ratio.secret_paths`;
a model whose card does not say `local` may receive no secret (a prompt's sections included,
so a secret reaching a hosted model through a prompt's `data` is refused at run time), and
neither may a call on a labelled conversation (`conversation_labels`; an unreadable one counts
as labelled). Logs, traces and streams pass with the flag set, for the host to redact. The
labelled parts of an approval's summary and detail, and of a `@user` built-in's arguments (`session.ask`'s
questions), reach the host as `[secret: source N]`. It
also repeats `frame::check_within` on every frame it forwards.

**The scheduler** ([`src/driver.rs`](src/driver.rs)) is the `Evaluation` future. `par { … }`,
`race { … }`, `par([…])`, `race([…])`, `par_map` and `par_map_settled` suspend their machine
(`Suspend::Branches`, [`src/fork.rs`](src/fork.rs)); each branch becomes a machine of its own
(`Machine::spawn`: the same program, heap ledger and frames with the branch element on the
path, the locals it may read, its own step count), and the construct is answered with
`Machine::join`. All the tasks are polled on the thread that polls the evaluation, and their
effects run concurrently as host futures. A task holds a running slot on its frame's ledgers
while it evaluates or awaits a host effect; a task waiting for its branches is parked and gives
its slot back, and resumes ahead of every other waiter. Waiting branches start in branch-path
order within each construct's `limit:` (default 4 for `par_map`). Every tool call is admitted
with one `tool_calls` and every model call by reservation (`count_tokens`, the card from
`resolve_model`, the effective `max_tokens` the request is sent with; below the reply floor it
waits on `Ledgers::register_waker`, never blocking the thread); a refusal raises `Budget`.
Branches debit the same ledgers between their slices, so a frame's `steps` cap binds them all.

A branch is cancelled (a race lost, a `par` sibling failed, its construct cancelled) at its next
effect boundary or checkpoint. An `abort` call in flight is stopped and the branch waits for the
host's acknowledgement; a `drain` call is left running as an outstanding drain, re-parented to
the frame of the nearest enclosing construct whose task is not itself being cancelled (or the
turn's), and the branch unwinds at once, so harness frames inside the cancelled scope close at
once. The fence (`fork::Fence`) then holds that frame's close (the machine reports
`Suspend::Fence`), every later `drain`-class call of the frame tree (`defer` blocks and
`tools.command_stop` excepted) and the end of the turn, until the drain finishes and is debited
its actual charge. The scheduler bounds calls itself, whatever the host does: a `drain` call
(an engine write operation too) is failed at its declared bound (at most 3600 s; an
outstanding one releases the fence there, recorded `failed`), and a cancelled `abort` call the
host has not acknowledged within `ABORT_GRACE` (30 s) is recorded `unacknowledged`, charged
all its reservation held, and its scope returns. Each bound is the earlier of the host's timer and
Ratio's own clock, so a host whose timer never fires cannot lift it. Effects in `defer` blocks are not cancelled. `with timeout d { … } else { … }`
and `timeout(d, f)` are scopes of their machine (no branch element on the path): the scheduler
sets the deadline when it first sees the scope, arms the host's `timer`, and fires the scope by
cancelling it, which unwinds to it (running `defer` blocks) and becomes the `else` block or
`Timeout`. Every effect carries the earliest deadline of its scopes, its ancestors' and its
frame's `wall` budget (measured from the start of the evaluation). A `return`, `break` or
`continue` cannot leave a branch (`Invalid`).

**`ScriptedHost`** ([`src/scripted.rs`](src/scripted.rs)) answers from scripts: a tool table
(class, declared bound, behaviour: a reply, a delay, a failure, never, a barrier that answers
only under real concurrency, a sequence, answers by first argument, an approval gate), model
replies and cards, operation and approval answers, secret paths and the session's scope. It
checks frames against its own records (a forged parent or kind is refused), enforces the sinks
from the per-call flag as an engine's dispatch does, honours tokens by class, bounds calls by
deadlines and declared bounds, and records what it saw (calls with their start and end times
and deadlines, outcomes, events, frames). `jitter(seed)` delays answers by pseudo-random numbers
of polls, for random completion orders. `setting(package, key, value)` sets what
`[harness.settings."<package>"]` holds, for `meta.setting` to be answered from (a key not set is `none`).

**`meta.setting(key)`** is an engine operation (`Host::operate`, family `Meta`, built-in
`"meta.setting"`) with two arguments: `key` and, added by the engine, `package`, the qualified name
of the package that contains the call (the call site, never the calling frame's). The host answers
from `[harness.settings."<package>"]` of the **user's and the environment's** configuration only,
never a project's: text of at most 4 KiB, or `none` for an unset key (a longer answer, or anything
else, raises `Invalid`). The engine checks the key (`ratio_check::is_setting_key`: ASCII letters,
digits and `_`, 1 to 64 characters; else `Invalid`, the host not asked), answers `none` itself,
without asking the host, for an authored package (`Prepared::call_site_package`), and bounds the
answer before it is recorded or used, so a replay takes it from the tape and a crafted tape entry
is bounded the same way. Model-written code cannot read a setting itself (an authored package gets
`none`); a package may pass its own setting on like any trusted value, so settings must not hold
secrets.

**The contract suite** ([`src/host_tests.rs`](src/host_tests.rs), feature `host-tests`) is what
every host must do, driven through the raw trait without the guard: `frames` (a child wider than
its parent in any dimension is refused, against the host's record, also under a forged parent
or kind), `sinks` (the network, command and write tools and a hosted model refuse a call with
the secrecy flag set) and `cancellation` (an abort call is aborted, a remote one abandoned,
every listed tool declares a bound of at most 3600 s and unlisted or server-claimed read-only
tools are `drain`, a never-ending drain call is failed at its bound, a call ends at its
deadline, an approval-pending call is withdrawn and a later answer changes nothing, an answer
first runs the call, a session stop drains). A host supplies a `Fixture`; `ScriptedFixture` is
`ScriptedHost`'s. The scheduler's own cancellation cases (race and the fence, re-parenting,
`defer`, a command killed by its timeout but not by a race) are `tests/scheduler.rs`.

**The tape** ([`src/tape/`](src/tape/mod.rs), `TAPE_VERSION` 10 since an enum value in a host answer is taped by its enum's and variant's names (`["e","PendingKind","steering"]`) and rebuilt in the program on replay, an answer that cannot be written failing the turn, versions 8 and 9 still reading; 9 since a model's tool calls (on a `model.chat` entry) and typed tool results (`{ tool_results: [...] }`) are taped, a version 8 tape still reading and replaying; 8 since a plain `model.chat` is taped as the host's reply facts (text, usage, finish) and the `ModelReply` is built from them live and in replay; 7, slice X, which added the `select` event of a `model.examples`' choice (`src/model/examples.rs`: pools are verified, one `model.embed` per pool and per query, the cosine of `vec.cosine`, the choice compared in replay); 6, slice C, added the `fit` event of a `model.fit`'s decision; 5, slice D, added the card's decoding capabilities to `admit`, the mechanism to model entries and `count` entries; 4, slice R, added the `cap` event of a cascade's `budget` node; 3, stage 12, added streamed entries and the entry's system prompt, its kind and digest) is a JSON Lines file
(uncompressed: `.jsonl.zst` compression is the host's, applied to the file): a header (tape and
IR versions, the library version, the mode, the turn's seed, the session frame's caps and
width), blob lines (a body above 1 KiB, once, named by its BLAKE3 digest; in a headless tape a
labelled body, an answer's or an error's, is not stored and is named only by the redaction
digest, HMAC-SHA-256 with the session's key (a redacted error keeps only its kind and labels), which `RecordOptions::new` requires and refuses when all zero; in a headless tape
every request, output and reply digest over labelled data is keyed the same way, `k:<hmac>`),
entry lines for input-bearing effects (key, request digest over the built-in and
its named arguments without labels, and the value or error with its labels), event lines
numbered on one turn sequence, digest-only lines for output-only effects in `full` mode, and the
end line with the reply digest. The events: frame opens with their caps, admissions with their
reservation and the inputs of their arithmetic, waits, refusals, completions, each branch's step
total, cancellation points `(effects, steps)`, how cancelled calls ended (a drained call's
discarded answer is its entry), re-parentings, race winners, failing `par` branches, fired
timeouts and branches that never started. Approvals and every `@user` built-in (`session.ask`) are never answered from a tape: a replay asks the user live, under its own
session's rules, and a declassification's request digest covers a keyed digest of what was
declassified. Recording stops at the size limit (64 MiB, blobs and held events counted); the
tape then says it was truncated and replay refuses it. `TapeHost::record` writes it; `TapeHost::replay`
loads it within fixed bounds (64 MiB, 2^20 lines, nesting 64, numbers of at most 20 digits,
every path-like field at most 16 KiB and 512 `/`-segments, every line but a blob's at most
64 KiB (a large error answer is stored in a blob too), at most 131,072 branch totals with
4,194,304 path segments in all, which a turn can never pass since the scheduler ends one that
would start more branches; the
interpreter refuses to open a frame or start a branch whose path would pass 15 KiB or 504
segments, so it never records a longer one),
checks every blob against its digest and the versions, then verifies it against itself:
numbered without gaps; the ledgers rebuilt from the frame events reproduce every admission (its
held amounts and effective `max_tokens`), refusal (by the same budget) and completion in
sequence order, every frame event's path a frame path below its parent (the parent's, then
branch segments, then one frame segment) and each admission and refusal in the frame its key
names, or a cascade's in its node under that frame (and replay checks it again before holding on that frame's ledgers); and when the turn
starts, the header's root, root caps and width must be the replaying session's frame's; the step totals stay within the turn's limit; every outcome agrees with the
entries. In replay, effects are answered by key after the request digest is checked (lenient
mode falls through to a live call), answers wait permuted numbers of polls when asked,
admissions, refusals, cancellation points, timeouts, winners and failing branches come from the
tape, each branch stops at its recorded step total, the replay's own ledgers hold what each
recorded admission held and charge what each recorded completion charged (never what the
replaying host reports: a replayed answer carries no usage; a completion the tape lacks
diverges), a frame opens with the room its parent's ledgers had at its `frame` event (rebuilt
from the tape's ledger events in sequence order, `steps` and `wall` from the tape's caps), so it
opens with its recorded budgets whatever order the replay resolves its siblings in,
output-only effects are suppressed (the
replay never calls `emit`), replayed values keep their labels and gain those the replaying
host's source rules give them (`Host::source_labels`), and the reply digest is compared at the
end. Any failure raises `Replay`.

**Per-branch random generators** ([`src/rng.rs`](src/rng.rs)): `ChaCha20` keyed by
`BLAKE3(seed, frame path, 0, branch path)`, which stage 11b's `rand` draws from. BLAKE3 is
[`src/builtins/blake3.rs`](src/builtins/blake3.rs), the same file stage 9's `hash` uses.

## Control, `rand`, `time` and `state` (stage 11b)

Stage 11b runs the rest of chapter 06's `control` (`par_fold`; single-flight `cached`, `memo`
and `once`; `retry`, `fallback`, `ensure`, `cancelled`, `budget_left`, `spent`), `rand`, `time`
and package `state` ([`src/control/`](src/control/mod.rs); the machine's half in
[`src/machine/control.rs`](src/machine/control.rs) and its siblings `random`, `clock`, `retry`,
`cache`, `package_state` and `fold`, the scheduler's in
[`src/driver/control.rs`](src/driver/control.rs)). None of them reaches a host. The machine
answers `rand`, `state`, `cancelled()` and makes `memo`'s function values; it suspends with
`Suspend::Control` (opaque to hosts) for a cache lookup, a clock or budget reading and a wait,
which the scheduler answers. `par_fold` and `memo` are `@pure` in the checker's table, but they
need the frame, the branch and an occurrence, so the preparation makes their calls effect nodes.

**`par_fold`** is a construct of the scheduler, like `par_map_settled`: `f` runs over the list as
branches within the width and `limit:` (default 4), and each outcome reaches `step` as a
`Result`, one at a time, in a **step machine** of its own: the caller's frames with the branch
element `c<site>#<occurrence>.fold` on the top frame's path, one level deeper (so the branch
restrictions hold in `step`), kept across calls so its occurrences, its random generator and its
step count go on from one call to the next. It takes a slot ahead of the branches waiting to start
while it runs and gives it back between calls. With `order: index`, outcome *i* is delivered
once 0 to *i*−1 have been; with `order: completion`, as they complete, each delivery a `fold`
event on the turn sequence, and a replay delivers in the recorded order. `Stop` and a raise in
`step` close the construct: running branches are cancelled at recorded points and branches not
started never start (`skipped` events), so they make no model call. A branch's `Cancelled`,
`Replay`, `Budget` or fatal outcome is not delivered: it ends the fold and propagates. `delivered`
and `stopped` carry the labels of the list, the order and every `Fold` value `step` returned.

**The branch restrictions.** A state write in a branch or in `step` is a program defect: fatal
`Invalid` at run time, and `C0040` from the checker (below). A built-in that appends to or runs
a model on a conversation, any built-in neither `@local` nor `@pure` whose first parameter is
`conv` (the table's traits, so a new one is covered), is refused with a fatal `Invalid` inside a
branch or `step` unless the conversation was made there (by `context.new`, `context.fork` or
`context.fork_at`; for `step`, in that call): `model.chat` on a conversation made outside is
refused before the host is asked.

**Single flight.** `cached` and `once` key an entry by BLAKE3 over its package, kind, scope (and
frame path for `frame` scope), key and type digest; `memo` by its function's id (the frame,
branch, site and occurrence of the `memo` call) and its argument's `hash.stable`. The
**type digest** is `sha256` of the canonical form of chapter 03 written from the IR's types
([`src/control/digest.rs`](src/control/digest.rs), the checker's format), computed once per type
and program. A lookup is charged on its key's length. The scheduler holds, per key, the stored
value (turn and frame scopes, a heap charge each, at most 65,536 entries a turn; a frame's
entries go when it closes) or the **flight** computing it: one producer and its waiters, parked
without a slot until the producer ends. A producer that succeeds stores the value and answers
every waiter; one that fails or is cancelled promotes the waiter first in branch-path order,
which computes in its turn (errors are not cached). A waiter's cancellation ends only its wait.
A branch that looks up the key it is computing raises `Invalid`. A lookup whose wait would close
a cycle in the wait-for graph ([`src/control/graph.rs`](src/control/graph.rs): open waits and
the ancestry the branch labels imply) computes without becoming the producer; the search visits
at most a fixed amount of the graph (4,096 units, a unit per producer or wait plus one per 64
bytes of its label) and past that answers "cycle", so a lookup costs a constant. Every result
carries the labels of what decided it (the key, `scope`, `ttl`, a `memo` argument deeply), and a
hit, single-flight or not, that would deliver a labelled value to a frame whose `sees` lacks
`secrets` raises `Denied { by: sees }`.

**Cache events and their verification.** Every miss, wait, hit (`from` a producer, or `store`),
cycle-avoiding computation, producer end (`ok`, `failed`, `cancelled`), promotion and cancelled
wait is an event on the turn sequence (`cache_miss`, `cache_wait`, `cache_hit`, `cache_cycle`,
`cache_done`, `cache_promote`, `cache_leave`), naming the lookup (`at`, its effect key), its
branch and the key by the tape's digest of its internal name (keyed with the session's key when
the key is labelled in a headless tape). A tape is verified against these events alone when it
loads, in time linear in the tape (each event costs at most one bounded search): every lookup is
decided once and made below the branch it names; a miss finds no producer open; a wait names
its key's open producer (so not another key's, not one without an earlier miss, not one that
ended), its branch waits for one thing at a time, and it closes no cycle with the open waits and
the ancestry edges (so it never names the waiter's own ancestor); a cycle-avoiding computation
did close one; a promotion follows its producer's failure or cancellation and takes the first
open wait in branch-path order; a hit names a producer of its key that succeeded, or a store
entry on the tape; at the end no producer or wait is open. Any failure is `Replay`. In replay a
lookup follows its recorded decision: a wait or hit takes its producer's value once that
producer ends in this run (at once if it has), a producer that ends otherwise than recorded is a
divergence, and a failed producer's waiters follow the recorded promotions (the chains are
compressed as they are followed).

**The session store** ([`src/control/store.rs`](src/control/store.rs), `SessionStore`, public; a
host must take its journal after every turn, since the records wait there until it does) holds
`session`-scoped `cached` entries, `once` entries and package states. A host keeps one per agent
for the session and gives it to each turn's evaluation (`Evaluation::with_store`); at the end of
a turn (never in a replay) the evaluation writes what changed, and the host journals the records
`take_journal` returns (`ratio_cache`, `ratio_state`, and eviction records) and gives them back
with `restore` on resume. The journal keeps only the newest pending record per cache key and per
package, and journals every eviction, so restoring it gives the store it describes. A value is stored as its JSON with the **labels of every node** (leaves, containers and
object keys) in a flat token list that nests two deep whatever the value's depth, and a hit
restores each label where it was. Every record is **sealed** with HMAC-SHA-256 under the
session's key over its kind, package, key, type digest, expiry and payload, and the entry's name
in the store is itself keyed, so a journal edited or replaced outside the daemon (labels
stripped, a value moved to another key or type) is refused when restored, and a host that loses
its storage loses entries, never labels. Cache records hold at most 1 MiB in all (the oldest are
evicted; a larger value is not stored, and the turn's queue of writes is held to the same
bound); state at most 64 KiB of JSON (`state.set` refuses more, paying for what it wrote).

**Replay and the store.** A session-store hit records its value on the tape. A replay takes it
from there only when the value's type holds no trusted text; a value that can hold trusted text
(`Str`, `UserText`, `Brief`, a prompt, a tool name, `Json` or anything unknown) must come from
the replaying session's own sealed store, or the replay diverges, so a crafted tape cannot forge
trusted text through a cache. Package state is never read from a tape: the turn records the
digest of each package's stored state as it starts (`state` events), and a replay against a
store holding anything else diverges.

**`state`.** `state.get` reads the package's current value: the turn's, else the store's when
its type digest is the declared type's, else, when the stored type differs and the declared type
holds no trusted text, the stored JSON decoded at the declared type, else the initialiser (with a
notice in `Finished::notices`). Reads need `sees.state` (gated before anything is read) and are
refused (`Denied { by: sees }`) when labelled in a frame without `secrets`. Writes (`set`,
`update`, `reset`) also need `sees.state` and a frame that is, past `with` blocks, an entry's own
or a `fork` frame of one (`Denied { by: attenuation }` otherwise), outside any concurrent branch
(fatal `Invalid`). Changes are visible at once and written when the turn ends.

**`rand`** draws from the top frame's generator in its branch (`rng.rs`), made at its first draw:
a function of the turn's seed (the host's, the tape's in replay), the frame path and the branch
path alone, so draws need no tape entries and do not depend on the order branches run in.
`rand.int` is uniform without modulo bias, `float` has 53 bits, `sample` and `shuffle` are a
partial Fisher–Yates over a heap-charged copy (charged linear), `uuid` is version 4. Results carry
the labels of the arguments that shaped them.

**`time`.** `now`, `since` and `today` read the host's wall clock (`Host::wall_clock`, a new
method with a default that reads the system clock in UTC; the trait's version is unchanged), each
reading a `clock` event, and a replay takes the recorded one. `sleep` waits on the earlier of the
host's timer and Ratio's own clock, at most until the effect deadline (its scope fires there),
holding its slot, and returns at once in replay. The pure functions (`add`, `diff`, `format`,
`parse`, `date`, `duration`, `seconds`, `show`, [`src/builtins/time.rs`](src/builtins/time.rs))
know `UTC` and fixed offsets only: without a zone database an IANA name is `Invalid`, and
`local` is `today`'s alone (the host's offset). Formats are `strftime`-style on a fixed set;
`weekday` is ISO (Monday 1).

**The rest of `control`.** `retry` calls `f` until it returns or raises a kind not in `on`
(never `Denied`, `Budget` or `Cancelled`), waiting between attempts by `backoff` with jitter from
the branch's generator (between half the delay and all of it); `fallback` tries each function in
order on the listed kinds; `ensure` unwraps or raises `Assertion`; `cancelled()` says whether this
branch's cancellation has been delivered; `budget_left()` and `spent()` read the frame's ledgers,
each a `reading` event that verification checks against the rebuilt ledgers (tokens, cost, model
and tool calls) and a replay answers from. `rate_limit` and `trace.span` are not run yet (open
items).

## `model` and `think` (stage 12)

**Prompt rendering** ([`src/prompt/`](src/prompt/mod.rs)) turns a `Prompt` value into the
messages a request sends, by the rules of chapter 05: `system` sections go to the system
message, joined with blank lines; the other sections render in written order into the final
user message, joined with blank lines; `context` sections become prior messages (a
transcript's system message a prior user turn holding it framed as data; a `context: Prompt`
argument's sections are rendered in place, each keeping its trust). An **included** prompt's
`context` is never a prior turn (framing rule 6): sections an `include` copies are marked as
included (`Section::included`, kept through nested includes, copies and relabelling, and part
of prompt equality; the splice of a `priority` clause, the section kind `include-inline`, adds
no mark and removes none, so the section the clause follows renders as written), and the
renderer frames each message of an included `context` as data
labelled with its role (`included_turn_label`; a system message once, as `system`), in place in
the final user message. A `context: Prompt` argument (`Renderer::include_prompt`) is rendered
by the same path, every `context` of it treated as included; its system text becomes trusted
user text as before. Since this fix a program that includes a prompt with a `context` renders,
and hashes (`model.prompt_hash`, cache keys, tape request digests), differently: its forged
turns are now data. Every
rendered part keeps whether it is the program's own trusted text or framed data (and the labels
of the values it came from), so a host sends each in the channel it belongs to.
[`prompt::framing`](src/prompt/framing.rs) holds the helpers the engine must match. Defusing
inserts `\` right after an opener that could start a tag or a marker, structurally. A tag
opener (`<`, `＜`, `﹤`) is read past tab, line feed, carriage return and space, a run of
slashes (`/`, `／`) and those four again, and stays live only before the end of the text, an
ASCII digit, or one of ``"#$%&'()*+,-.:;<=>?@[\]^`{}~``, `/` and space: a safe set
(`TAG_SKIP`, `TAG_LIVE`), so every other character, each control (vertical tab and form feed
included), letter, `_`, `|`, `!` and non-ASCII one, defuses it (`Vec<T>` becomes `Vec<\T>` and `a < b` becomes `a <\ b`, fail closed;
`a < 1`, `<=` and `<>` stay). A bracket opener (`[`, `［`) is read past a gap, an optional slash
and a gap, then defused before a folded name among `inst`, `system_prompt`, `available_tools`,
`tool_calls`, `tool_results`, `tool_content` and `think`; its gap characters are `White_Space`,
every `Default_Ignorable_Code_Point`, the other `Cf` characters and the main combining-mark
blocks. More than 16 characters skipped after either opener defuse it. A label loses its control characters and quotes, is cut
at 200 characters, then defused. The tables are `ratio_ir::prompts`'s and are part of the
`framing` digest; `conformance/framing/gen.py` is the separate reference that writes the
vectors. A `data` block is the data line, `<data label="…">`, the defused text
and `</data>`; a `task` whose value is a `Brief` from elsewhere (the lowering marks it from its
static type) is the task line, `<task from="agent">`, the text and `</task>`; non-text data is
compact JSON. `format T` renders `T`'s JSON Schema. A prompt with no user content is `Invalid`.
An `image` section renders as an ordered user attachment and requires a model for which
the host reports `supports_images`. Image requests use the image-specific Host methods.
`Rendered::canonical`, which `model.prompt_hash` hashes (`sha256:`), includes ordered
image metadata and digests without the payloads. `text.quote` frames exactly as a `data` section.
`render_plain` renders text sections without a program, for the shared framing vectors
(`conformance/framing/`, run by `tests/framing.rs` with adversarial property tests) and for an
engine checking its own helpers.

**Built-in prompt texts** are in `ratio_ir::prompts`: the framing lines and headings, and each
built-in's instructions. A package's canonical IR form ends with a `prompts` line for each group
of texts it uses (with their `sha256`), so changing a text changes the hash of every package
that relies on it and of no other.

**Model calls** ([`src/model/`](src/model/mod.rs)). Every `model.*` and `think.*` built-in that
asks a model is a task the machine drives: it renders its request and makes each model call as
an effect of its own, with its own key (the built-in's site and the next occurrence, or a
branch's path for a sample), so every call is admitted by reservation, charged and taped like any
other. The host receives the rendered request (`ModelRequest::rendered`; `HOST_API_VERSION` 3),
with the JSON Schema of a structured call, the attempt number, a default temperature
(`generate_n`'s 0.8) and the `logprobs` and `raw` switches. **Structured generation** takes the
first JSON value of the reply (code fences tolerated; a bare word for a string schema), decodes
it at the call's type (the lowering appends the result type of every decoding built-in to its
type arguments) and runs the built-in's own checks (a critique that passes with a blocker, a
plan step that depends on a later one, a replan that drops a done step, scores outside 0..1, a
citation of no evidence, a list of the wrong length); a violation asks again with the reply and
the violations as framed data, at most `opts.repairs` times (default 2 where chapter 06 says
`×1..3`, else 0; at most 8), and then raises `SchemaMismatch` with the violations.

**Secrecy.** The labels of every argument and every reply are on the result and on every
error the task raises, so a model output derived from a secret is secret. A request that holds
a secret is refused in a frame whose `sees` lacks `secrets` (`Denied { by: sees }`) before it is
made, and the guard refuses it to a hosted model (`Denied { by: secrecy }`). An embedding of a
secret is labelled too. An embedding is admitted as `⌈n / 16⌉` model calls, each for its share
of the input the host's tokenizer counts.

**`model.stream`** is one model call, admitted once. The scheduler keeps the host's stream
([`Host::stream`], whose default answers through `generate`) open between deltas: the opening
effect is answered with the first item, and the task asks for each next item, or cancels the
request when `until` holds, with control effects of its own (`src/driver/stream.rs`). The
stream's tape entry is written when it closes, under the opening key: every delta, how it ended
and what it used, so replay delivers the same deltas, the callbacks run as they did, and the
replaying stream checks it is stopped where it was (`Replay` otherwise). A cancelled request is
charged what the host reports, one the host does not end within the abort grace all it held, an
overrun what the host reports, and a failure without a report the text it delivered (a token per
four bytes); the entry holds that charge, and a replay charges the same. At most 65,536 deltas and
16 MiB. While a stream is open its branch runs only its callbacks' pure work (checkpoints,
built-ins on the pool, constructs whose branches are held to the same rule, cache lookups and
readings), `session.stream` and logging; any other effect abandons the stream and raises
`Invalid`. The checker refuses such a callback first (`C0041`), and refuses any callback it
cannot see into (a function value passed in or bound with `let`, a call of a function value
inside one), so the run-time check is defence in depth.

**`think`.** The callback built-ins are tasks too: `vote`, `self_consistency` and `best_of`
(sampling in batches, each a settled construct of its own: one batch of `n`, or with
`early_stop` batches of `n − m` for a vote and `⌈n / 2⌉` for `best_of`, one at a time without
`parallel`, so the samples after the stop never start, the same number live and in replay),
`debate` (each round's sides in parallel, through bound calls), `refine`, `until`, `check`,
`tree_search`, `beam_search` (each level's expansions in parallel) and `mcts`; a task's result
carries the labels of everything its callbacks returned. `consensus`, `confidence` and the
structured built-ins ask through the model task.

**The main conversation's system prompt.** An entry's own frame with `context: main` whose
configuration sets `system` or `system_append` carries that trusted prompt's rendered text in
`FrameCtx::main_system`, a `MainSystem`: `Replace(text)` from `system`, which the host uses as
the whole system prompt, or `Append(text)` from `system_append`, which the host adds as a
trusted section after its own assembled prompt (what `context.system_default` returns). The
host applies either before the turn's first model call on the main conversation; neither grants
authority. `system_append` is the frame's own setting, never inherited. Anywhere else (a
harness call, a block, an override, an entry without `context: main`), or beside `system`, it is
refused with `Invalid` when the frame opens, as the checker refuses it first (`C0046`); a
labelled or untrusted one is refused as a labelled `system` is (`Denied`). The tape's `frame`
event records `"system":{"kind":"replace"|"append","digest":"<blake3 hex>"}` (`TAPE_VERSION`
3); a tape whose record has another shape is refused when it loads, and replay verifies both the
kind and the digest. `ScriptedHost::main_systems` returns each applied `MainSystem`.

**Confidence, rated replies and cascades** (slice R,
[`src/model/cascade.rs`](src/model/cascade.rs)). With `opts.sampling.logprobs` (any value
from 1; opt-in, so a request without it, its digest and its tape are unchanged),
`model.classify` and `model.choose` ask for log probabilities and keep the reply's tokens.
`first_json_span` reports, with the decoded value, the raw byte range of a top-level JSON
string's contents (between its quotes; code fences and leading whitespace count in the
offsets) or of a bare word. The label's tokens are those whose byte range (cumulative token
lengths, which must concatenate to the reply) overlaps it, and the confidence is
`exp(Σ logprob)` over them, summed in index order with the deterministic `exp` of `math.exp`.
It is `none` when the raw text there is not exactly the label (an escape such as `"b\u0075g"`),
and `none` with one `log.warn` per site in the evaluation when the tokens are missing, more
than 65,536, not finite or above 0, or do not spell the reply. The tokens are charged
`⌈t / 64⌉` steps with the parse. `model.generate_rated::<T>` is `generate_as` with log
probabilities asked: `Rated<T>` with the confidence `exp(mean logprob)` over the reply that
validated (repairs' tokens excluded; a unit-only enum's is the label confidence), the model
that answered, the usage summed over every call (repairs included; `cached_tokens`,
`reasoning_tokens` and `duration` are not reported through the host, so 0, `none` and 0 s),
and the number of calls. A rated call's taped entry is `{ text, tokens?, usage: { input,
output, cost }, model }`; replay reads the usage back from it.

`model.cascade::<T>` runs one rated attempt per tier, `opts.model` set to the tier, every call
an effect at the cascade's site with its attempt number continuing across tiers. A candidate is
accepted when its confidence reaches `min_confidence` (a candidate without one fails) and
`accept`, asked only for a candidate past the threshold, returns `true`. `SchemaMismatch` after
the repairs, `ModelFailed` and the attempt's own `Timeout` escalate; everything else propagates
(an enclosing timeout and a frame's `Budget` are not catchable inside, so the cascade never sees
them). The first accepted candidate is returned; with none, the most recent candidate
(`exhausted`), or the last tier's error. `budget` (`tokens`, `cost`, `model_calls`) is a
`CapNode`: the scheduler opens a ledger node under the frame's at the cascade's first call,
records it as the tape's `cap` event (named by that call's key), admits every attempt against it
and its ancestors, and marks a refusal the node itself gave, which it raises as a catchable
`Budget`; the cascade then returns its most recent candidate (`stopped: budget`) or raises it.
Replay checks the program's `budget` against the `cap` event and takes the node's refusals from
`"by":"cap"`; loading a tape rebuilds the node and checks every admission and that marker.
`carry: true` adds the rejected candidate's reply, framed as data, to the next tier's prompt.
Tests: `tests/cascade.rs`.

**`model.loop`** ([`src/model/agent.rs`](src/model/agent.rs), R-LOOP) is a task over the
host API 5 seams: each step makes `model.chat(conv, tools, opts)` and, for a reply with tool
calls, `tools.dispatch_all(conv, calls, concurrent)` as plain host calls at the loop's call
site (`TaskStep::Host`), so each is admitted, permission-checked, guarded and taped as the
written-out call and a replay drives the loop from those entries. It ends on a reply without
calls (`done`) unless `context.pending(conv)` (asked then, as `std:default`'s `run` does) holds a
steering message, which keeps it going for another step; when `until` holds after a step that
dispatched calls (`until`); when the `guard` finds the steps repeating (`looping`), unless
`context.pending(conv)`, asked then too, holds a steering message, which starts the guard afresh;
or after `max_steps` model calls (`max_steps`, the last step's calls answered). A host builds the enum
values engine reads return (`session.info`, `session.plan`, `context.pending`) with
`Prepared::enum_value`; every prelude enum is in every prepared program. Tests:
`tests/model_loop.rs` (including Imperium's Aedile harness as a fixture).

**Not in this stage:** `think.scratchpad`, `think.note` and `think.notes` arrive with a later stage
(`Unsupported`). `think.clarify` and the engine reads (`window`, `resolve`, `list`, `current`,
`can_reason`, and `model.count_tokens` of a conversation) are host operations.

**Constrained decoding and the typed count** (slice D;
`HOST_API_VERSION` 4, `TAPE_VERSION` 8). The model card says what the backend can
enforce of a schema (`Card::structured`: `None`, `JsonSchema`, `Grammar`) and whether it gives
log probabilities. `GenOpts.decoding` ([`src/model/ask.rs`](src/model/ask.rs)) decides what a
structured request sends: `auto` (absent) sends the schema; `prompted` sends none (the rendered
`format` part still holds it, so the rendered request and its prompt hash never depend on the
backend); `constrained` sends it with `ModelRequest::require_schema`, and the scheduler refuses
it before counting or admitting anything (`Unsupported`) on a card that enforces none
([`src/driver.rs`](src/driver.rs), `decoding_check`). A schema over 64 KiB or 1,024 enum members
is `Invalid` under `constrained` and not sent under `auto` (one warning per site). The host
reports the mechanism it used (`ModelResponse::constrained`); the task refuses a claim for a
request that sent no schema, and a `constrained` reply without one (`Unsupported`), and keeps it
for `Rated.mechanism`; replies are validated and repaired whatever the host said. On the tape
the admission's `model` record carries the card's `structured` and `logprobs`, checked in replay
against the card the replaying host resolves; a model entry carries the mechanism, checked in
replay against the rebuilt request (`Replay` at its key). `Host::count_tokens` takes the model
and an `Option<EffectCtx>`: admission counts with `None` (never recorded; a `None` count in
replay is a divergence), and `model.count_tokens` of text or a prompt is a program's count, an
effect with `Some(cx)` answered `{ method, tokens }`, taped as a `count` entry and replayed from
it after its digest check; its result carries what it counted's labels. **No host renders a
`Prompt`:** `model.chat_as` is evaluated, its instructions (with the `format` part) rendered here
and sent as `ChatRequest::instructions` with its schema; `context.new`, `context.append_user`
and `context.fits` send their prompt arguments rendered in `Operation::rendered`
([`src/host/bridge.rs`](src/host/bridge.rs), `prompt_param`); the guard refuses a `Prompt` value
anywhere else in a request (`Invalid`). The contract suite ([`src/host_tests.rs`](src/host_tests.rs),
`decoding`) checks a host's side. Tests: `tests/decoding.rs` (which also pins the request digests
of the calls that existed before, and of the `conformance/tests/` cases).

### Quoted fields (slice G1)

A `Quote` in a structured reply's type is checked against the evidence by
[`src/model/quote.rs`](src/model/quote.rs): the match rule (normalising white space, ignorables
and quote and dash forms; a Knuth-Morris-Pratt search over code points, in the text as the program
has it and as the model was shown it, whose inserted `\` come from
`prompt::framing::defuse_inserts`), the plan of a call (its evidence sections, `ground`, the
bounds) and `model.resolve_quotes`, an internal pure built-in that does the work of one reply's
quotes so a large check offloads to the pool like any large built-in, with the same value, labels
and charges. `ModelTask` runs the reply in three steps: decode its shape (the quote strings are
collected, a schema failure repairs as before), charge and resolve the quotes, decode again with
the outcomes (`json::QuoteMode`: a quote not found is a violation, repaired while repairs remain;
after the last attempt it is absent where its position can be, and `SchemaMismatch` where it
cannot). `Rated.quotes` carries the counts; `GenOpts.quote` is left out of a request's digest
(`host::bridge::model_digest_args`). A prompt section keeps the length `model.fit` cut it to
(`Section::kept`), so the marker is no evidence. `text.locate` is the same check as a pure
built-in. Tests: `tests/quote.rs`, the shared vectors of `conformance/quote/`, and the unit tests
of `quote.rs`.

### Answering from passages (slice G2)

`think.answer_from` is a task of its own ([`src/model/answer.rs`](src/model/answer.rs)) that drives
smaller ones, as `model.fit` drives its summary: a nested `model.fit` (with `truncate`) when
`tokens` is given, a `ModelTask` for the answer (a fixed schema; the excerpts are plain strings),
the quote resolver of `quote.rs` over the passages that were shown, at most one repair call for
excerpts, and with `verify` a `ModelTask` for `think.verify` over the excerpts. The priorities, the
abstention order and the derived `cites` are in chapter 06, `think`. `passages` is among the
arguments `host::bridge` keeps out of a request's options, so a passage's `id` and `source` reach
no host. Tests: `tests/answer_from.rs`, `conformance/eval/grounding/`.

### The knowledge-gap probe (slice NL)

`think.needs_lookup` is a job of the model task (`NeedsLookup` in
[`src/model/think.rs`](src/model/think.rs)): `n` closed-book text requests made one after another
(the built-in instruction and the question as data, temperature 0.8 unless the frame or `opts`
sets one; `effect_task` passes the frame's `sampling` so that a temperature of 0 or a fixed seed
is warned about once per site, as agreement then says nothing), each asking for log
probabilities only under `min_confidence`. A text request that asks for them keeps the reply's
tokens for its job and is no error without them (`Out::Text` in `ask.rs`), unlike
`model.logprobs`, which is `Unsupported` without. The job groups the answers' normalised keys as
`think.uncertainty` does, takes the most common (the earliest on ties) and its first answer's
`exp(mean logprob)` (`ask::mean_confidence`), decides `unknown`, `disagree`, `unconfident` or
`known` in that order, and charges the grouping and the tokens it read before giving the result.
No tape entry of its own: replay reads back the recorded replies. Tests: `tests/model.rs`
(`think_needs_lookup_*`), `conformance/tests/needs-lookup.ratio`, `conformance/eval/needs-lookup-*`.

## The test runner and scored suites (slice T)

[`src/testing.rs`](src/testing.rs) is `ratio test`'s library half: the **testing host** (a
`ScriptedHost` with strict branches, instant timers and a reset clock, plus the script
operations, the fixture reader and the golden store of [`src/testing/files.rs`](src/testing/files.rs),
with its confinement) and the runner, which records each test of a program lowered with
`ratio_ir::lower_tests` and replays it under a permuted completion order. The guard refuses
`eval.script_model`, `eval.script_tool`, `eval.script_agent` and `eval.agent_calls` unless the evaluation carries the test flag
(`Evaluation::for_tests`, crate-private: only the runner sets it), and in concurrent branches;
`ScriptedHost` answers them `Invalid`, as the contract suite's `scripts` case requires of every
host. `ScriptedHost::script` queues `Scripted` replies matched by `when`, `attempt` and `sample`.
[`src/suite.rs`](src/suite.rs) runs scored suites and compares reports (slice E added
`SuiteReport::stats` and the text forms `SuiteReport::to_text` and `Comparison::to_text`).
[docs/testing.md](../../docs/testing.md) has the rules; `tests/testing.rs` tests them.

## Tests

`tests/data_ii.rs` runs the `json.*`, `list.*` and `map.*` files of `conformance/data/`, one file per `json`, `list` and `map` row (values,
failures, steps, and label propagation for each argument: `labels NAME: args`), and checks that
the files cover the chapter's tables; `tests/data_limits.rs` holds the debug-build work counters
against each built-in's charge, the refusal without running (`Budget { which: steps }`), the
O(N log N) loops of pushes and sets, hostile nesting on a 256 KiB stack, cancellation and the
heap; `tests/data_review.rs` holds the regressions of the security review (a bounded `$ref` walk, labels of `patch` paths and composite keys, ECMAScript patterns, linear record `==`); `tests/data_props.rs` compares the built-ins with `Vec` and `BTreeMap` models and
round-trips random JSON through `diff`, `patch`, `set` and `get`; `tests/schema.rs` compares
`json.schema` with the checker's own derivation byte for byte.
`tests/conformance.rs` runs `conformance/eval/` (`ok`, `value`, `runtime-error` and `steps`
expectations); `tests/labels.rs` covers label propagation for every operator and built-in,
`Json`, `declassify` and the sink check; `src/properties.rs` checks the persistent structures
against models and the summary property (including labels a replay adds; the `ratio_cache`
restore is the session store's encoding since stage 11b, node for node); `tests/limits.rs` covers the cost classes, the heap ledger,
call and value depth, hostile programs on a 256 KiB stack, cancellation, and a 5,000,000-step
loop that lets a second session progress on a single-threaded executor.

Stage 7: `tests/conformance.rs` also runs `conformance/data/`, one file per `text` and `re`
built-in, with secret-labelled arguments (`// arg:`) and the labels of each result element
(`// expect: labels`); `tests/data.rs` checks that every built-in's counted work (the debug-build
`Machine::work_log`) stays within 8 × 64 units per charged step, that offloaded calls give the
same values, labels, steps and heap peak as inline ones (at threshold 0 over the whole corpus,
and at the default threshold), that a charge the steps left cannot pay raises `Budget` without
running (`text.similarity`, `re.find_all`), that a quadratic iteration pays as it goes, and that
ReDoS probes (`(a+)+$`, `(a|a)*b`, `(.*a){20}`, …) finish on 1 MiB of `a`s; `src/re/` and
`src/pool.rs` unit-test the engine (syntax, refusals, the size limit) and the pool (the cap,
shutdown, panics); `src/offload_tests.rs` checks that a cancelled branch's job keeps its place,
steps and heap until it ends, and that a waiting evaluation is woken when its job finishes.

Frames: `conformance.rs` also runs `conformance/frames/` (harness calls, configuration and
overrides, attenuation of tools, modes, locations, `sees`, attended and context, scoped
`steps` and depth budgets caught only outside their scope, questions, `meta`, frame paths);
`tests/attenuation.rs` is the monotonicity property over random parents and requests in every
dimension (with a folder-containment oracle written over the source strings, independent of
`Folder::contains`), the check refusing a child widened in any dimension and a child of a
forged parent, and the folder rules; `tests/ledgers.rs` checks the effective `max_tokens` formula, the reply floor, unpriced
models under cost caps, and that concurrent model calls never pass a token cap (in a frame or a
child frame with a lower cap) under a deterministic interleaving harness and under threads;
`tests/frames.rs` covers the `sees` refusals of labelled arguments, results and errors, the
frame context effects carry, and harness entries in a host's session; `tests/regressions.rs`
holds the security review's probes (effects in defaults and configuration, secrets in
settings and in blocks, bounded and charged opening, freed ledger nodes, which scope catches a
`Budget`).

Stage 11a: `tests/scheduler.rs` (real concurrency through a barrier only concurrent calls pass;
running branches never above the width and starting in branch-path order; nested fan-out at
width 2; a `race` returning before a losing `drain` write, which a later write and the turn wait
for; a cancelled nested harness closing at once with its write re-parented; a `defer` write not
fenced; a command killed when its timeout fires, with the deadline the host received, and not
aborted by a `race`; an abort call aborted; concurrent calls never passing a `tool_calls` cap;
every secrecy sink refused at the guard before the host, and the allowed flows passing with the
flag set); `tests/contract.rs` (the contract suite against `ScriptedHost`, and the guard refusing
in front of a host that checks nothing); `tests/replay.rs` (`conformance/replay/` recorded under
four completion orders and replayed under three permutations each, with identical results and
event streams, and the crafted step totals; the determinism property over sixteen completion
orders with budgets below demand; every divergence mutation: a sequence number, a refusal, an
input count, a card limit, a price, a step total, a drained and a withdrawn outcome, a blob;
suppression and the reply digest, and `full` mode; labels kept and gained in replay; labelled
blobs of a headless tape named by the redaction digest only; crafted tapes; the tape's size);
`tests/replay_ledgers.rs` (a probe host between the evaluation and the tape host snapshots the
ledgers at every effect, frame opening and close: a frame opened after sequential model and tool
calls, and one opened beside a running sibling, replay with their recorded budgets; for forty
random sequential programs of tool, model, stream, embedding and harness calls in nested blocks
whose budgets refuse some calls, the replay's ledgers equal the recording's at every point, in
order and permuted; a crafted tape that moves an admission to a roomier frame, or into a fabricated frame
whose path is a branch's, or a cascade's attempt (or its node) out of the cascade's frame, is
refused when it loads; a header with roomier root caps or another
width diverges); `tests/json_from_str.rs` (a host's `Json` read as `json.parse` would, its
labels on every part, its limits, and its decode untrusted);
`conformance/eval/width-nested-fanout.ratio`; and `src/rng.rs`'s `ChaCha20` vector.

The [embedding resume test](tests/resume_multi_hold.rs) checks that a second cut during a batched
retry settles only the holds from that attempt and that the completed tape replays.

The security review of stage 11a, round 1: `tests/review_11a.rs` (every model built-in guarded and
admitted; the guard failing closed; approvals never answered from a tape; keyed digests in
headless tapes and the required key; truncated tapes refused; the scheduler bounding drains and
unacknowledged aborts on a host that breaks the contract; frame kinds from the host's own
knowledge; approvals redacted; labelled conversations refused to hosted models).

Stage 11b: `tests/control.rs` (eight branches on one `cached` key make one model call; a failing
producer promotes the first waiter in branch-path order; crossed keys complete, and a lookup below
its own key's producer computes; a branch looking up the key it computes raises `Invalid`; a
labelled hit in a frame without `secrets` is `Denied { by: sees }`; `session` and `once` entries,
and package state, come back labelled in a later turn of a resumed session, and a stripped label
does not restore; record then replay of cache events under permuted orders; crafted tapes whose
wait names another key's producer, a producer without its miss, the waiter's own ancestor or a
cycle raise `Replay`; `par_fold` in index order, in completion order replayed in the recorded
order, after `Stop` (branches not started make no model call) and with a raise in `step`;
`model.chat` in `step` on an outside conversation is `Invalid`; `rand` draws identical under
permuted orders with no tape entries; clock and budget readings recorded and verified; state read
from the session's store, never a tape; labelled keys keyed in headless tapes; `memo`, `retry`,
`fallback`, `ensure`, `time`); `conformance/eval/width-single-flight.ratio` and
`rand-par-branches.ratio`, also recorded and replayed under permuted orders; `src/control/`'s
unit tests (the wait-for graph, the store's seals and eviction, labelled JSON round trips); the
`ratio_cache` restore property in `src/properties.rs`; and the checker's `C0040`
(`conformance/types/err-state-write-in-branch.ratio`).

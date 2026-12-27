# `commitments`: shared findings, decisions and questions

A commitment is a short, typed conclusion that several frames or agents working on one task
share: a **finding**, a **decision** or a **question** about a **key** (a declared name, a source
path or a symbol). The store is the host's, kept for the session beside the scope store; it is
append-only, with one owner per decision key, and every operation is on the tape. This is the
language form of the context-chunking conclusions store (rules C1 to C9 of
`docs/context-chunking/design.md` in Imperium-Research); the family is called `commitments`
because "ledger" already names a frame's budget ledgers in Ratio (chapter 04).

```ratio
enum KeyTarget { Key { name: Str }, Path { path: Str }, Symbol { name: Str } }
enum CommitmentView { all, Keys { keys: [KeyTarget] } }
enum CommitmentKind { finding, decision, question }
enum CommitmentStatus { proposed, accepted, contested, superseded, stale }
type Commitment = {
  id: Str, key: Str, kind: CommitmentKind, statement: Untrusted<Str>, basis: [Untrusted<Str>],
  author: Str, epoch: Int, status: CommitmentStatus, supersedes: Str?, untrusted: Bool,
}
```

| Built-in | Signature | Semantics | Fails with | Needs |
| --- | --- | --- | --- | --- |
| `commitments.read` | `(keys: [KeyTarget]? = none) -> [Commitment]` | Every entry on the keys named (each within the frame's `sees`), or on every key the frame sees, oldest first, each with its current status and its key's epoch. Entries outside the frame's read keys are never returned | `Denied { by: sees }` (a key outside `sees`, or a frame that sees no key), `Invalid` (a target that does not normalise) | `sees:commitments` |
| `commitments.propose` | `(target: KeyTarget, kind: CommitmentKind, statement: Untrusted<Str>, basis: [Untrusted<Str>] = []) -> Commitment` | Appends an entry with status `proposed` on the target's key. A `decision` claims an unowned key for the frame; on a key another frame owns it is refused (findings and questions are not) | `Denied { by: attenuation }` (a key outside the frame's `commitments`, or another frame's decision key), `Invalid` | `commitments.write` |
| `commitments.cas` | `(id: Str, expect_epoch: Int, status: CommitmentStatus) -> Commitment` | Sets an entry's status if its key is still at `expect_epoch` (compare and set); only the key's owner (or, on an unowned key, the entry's author) may. `superseded` is `supersede`'s | `Denied { by: attenuation }`, `Invalid` (a stale epoch, `superseded`), `NotFound` | `commitments.write` |
| `commitments.supersede` | `(id: Str, new: Untrusted<Str>) -> Commitment` | Appends a replacement on the same key and kind, with `supersedes` set to `id`, and marks `id` `superseded`; who may is as for `cas` | `Denied { by: attenuation }`, `Invalid` (already superseded), `NotFound` | `commitments.write` |

## Keys

**Keys are derived by the interpreter from declared targets, never from model text.** A key is
the normal form of a `KeyTarget`, computed before the host is asked:

- `Key { name }` gives `key:` and the name's segments (split at `.`, `/` and `::`), each
  lowercased with `_` at every word boundary and for `-`, `_` and spaces, joined by `.`:
  `auth.tokenFormat`, `Auth/TokenFormat`, `auth::token-format` and `auth.token_format` are all
  `key:auth.token_format`, so synonyms cannot split an owner's claim.
- `Symbol { name }` gives `symbol:` and the same segments joined by `::`.
- `Path { path }` gives `path:` and the path with `\` read as `/`, empty and `.` segments dropped,
  each segment lowercased; a segment holds ASCII letters, digits, `.`, `_` and `-` only, and a
  `..` segment is refused.

A target that is not ASCII, holds another character, is empty or has an empty segment, or whose
key passes 256 bytes, is `Invalid`. A program's own enum named `KeyTarget` is not one.

The checker refuses, with `C0058`, a key target (`propose`'s `target`, `read`'s `keys`) that a
model or another agent stated, directly, through `trust`, or through a parameter of a function
that reaches a key (chapter 03, *Stated values*). A constant, text the program computes from its
own values, and a path a tool reported are declared targets.

## Authority

- **Reads** are gated by the frame's `sees: { commitments: … }`, a `CommitmentView`: `all`, or
  `CommitmentView.Keys { keys }`. An entry's own frame sees every key its session grants; a `fork`
  frame inherits its caller's; a `fresh` or `none` frame sees none unless its configuration asks
  (chapter 04, *What a callee sees*).
- **Writes** are gated by the frame's `commitments` capability (a `HarnessConfig` field, also a
  `CommitmentView`), attenuated like tools: a frame inherits its caller's, and asks for at most
  those keys. A request for a key the caller lacks, either way, is `Denied { by: attenuation }`
  when the frame opens; it is never silently dropped.
- The host is handed the derived keys (`key`, `derived_keys`) and the keys the frame may write
  (`writable`) and enforces them again (chapter 10, host API 8).

## The store

The host's store keeps these rules; the reference store (`ratio_eval::commitments::store`) is
what the testing host answers from:

- **Append-only.** A proposal or a replacement appends an entry; a status change appends a status
  record. Nothing is edited or removed.
- **One owner per decision key (C2).** The first frame to propose a `decision` on a key owns it.
  Others may append findings and questions there, but not decisions, and may not change the
  status of the key's entries or supersede them. The author is the host's own record of the
  frame, never a value the program gives.
- **Compare and set (C3).** Each key has an epoch, raised by every write on it; a `cas` carrying
  another epoch is refused, and the frame reads again.
- **Stale basis (C4).** A host that tracks the chunks a basis names marks dependent entries
  `stale` when one changes (host API, not checked here).

## Taint

A commitment's statement is data. It is `Untrusted<Str>` when read back, whoever wrote it, and
every entry a Ratio frame writes is stored with the taint `untrusted`, since a frame's statement
is a worker's own conclusion (C7). The entry keeps that label through status changes, and a
replacement carries the taint of its own write; `Commitment.untrusted` is `true` unless the host
marks the entry trusted (an authoritative result), and a missing or unknown taint reads as
untrusted. A statement shown to a model is framed as data like any untrusted value (chapter 05).
`propose`, `cas` and `supersede` are secrecy sinks: a commitment is shared with other agents, so a
secret statement is refused (`Denied { by: secrecy }`).

## Tape

Every `commitments` operation is an input-bearing effect: the request, with the keys and taint
the interpreter added, is digested, and the host's answer is taped as the host gave it. In replay
the program gets the same `Commitment` values without asking a host, and a request that differs
(a changed key, statement or epoch) diverges.

## Model refinement receipts

Phase-one `model.generate_as` refinement uses a separate host-attested receipt protocol; it is
not a `commitments` write and does not expose a tool. After projecting the free fields, the host
resolves the literal selectors against an authoritative snapshot and returns a receipt bound to
the frame, effect identity, selected fields and targets, and the historical snapshot request
digest. The constrained model request is bound to the locked model specification and exact
snapshot object schema. Its decoded replacements and the historical journal outcome are also
bound to the receipt.

The host must authenticate a successful journal result before any `Superseded` result is
returned. Replacement writes use atomic compare-and-set; if every selected value is kept, no
write occurs. A result may be replayed only from the recorded receipt and journal outcome for
the same request. Replay never falls through to a live host operation, including lenient replay.
Refinement requires a Host API v9 implementation that supports these operations.
If an issued private operation has no recorded result, resume fails without issuing it again.

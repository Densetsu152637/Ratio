<!-- markdownlint-disable MD041 -->
### What you must do

- **Host API version 13.** Change a compile-time assertion on `ratio::HOST_API_VERSION` to 13. A
  host that wraps another forwards `Host::offers_scoped_context`.
- **Accept stored hashes again.** Closure, program and scorer hashes of 0.11.0 no longer match,
  because the built-in tables and the prelude changed (`context` gains five built-ins), for every
  program, including one that uses none of them. IR hashes do not change for that reason.
  Re-evaluate and re-accept every stored approval: otherwise a tuned overlay is not installed
  (`OverlayMismatch`), a candidate patch is `StaleBase`, and a pinned authored candidate is not
  admitted (`WrongCandidate`). Evaluation reports from 0.11.0 do not compare with new ones.
- **Re-record tapes that pin a hash.** A tape recorded under a tuned overlay by an earlier version
  names the old base closure hash, which the program no longer has.

### Added

- `context.scope_open`, `context.scope_close`, `context.recall`, `context.cull_candidates` and
  `context.cull`, with the `CullCandidate` record. A host opts in with
  `Host::offers_scoped_context`; on any other host each raises `Unsupported` and the host is not
  asked. Recalled text is `Untrusted<Str>`.
- `Value::host_image` builds the image a host answers `tools.browser_screenshot` with, within the
  limits of every image. A tape stores that answer, bytes included, and replays it. Other answers
  holding an image still cannot be recorded.
- `meta.harness` loads harnesses of packages the host declares when it prepares a turn
  (`prepare_with_host_packages`, at most 16 packages and 256 KiB of source). The host answers a
  record `{ package, harness }`; a tape records it with the closure hash, and a recorded answer
  without one is refused. A load follows
  the trust rules of imports for the calling package (`std` packages may load any declared one,
  and `user` packages also a declared authored one, whose results stay untrusted and which the host
  must run in the contained tier; any other load of what the caller may not import is `Denied`),
  and a labelled host answer is refused. A package written
  during a turn is available from the next one.

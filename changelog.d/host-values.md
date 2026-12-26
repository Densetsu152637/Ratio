<!-- markdownlint-disable MD041 -->
### What you must do

- **Host API version 13.** Change a compile-time assertion on `ratio::HOST_API_VERSION` to 13. A
  host that wraps another forwards `Host::offers_scoped_context`.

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
  record `{ package, harness }`; a tape records it with the closure hash. A package written
  during a turn is available from the next one.

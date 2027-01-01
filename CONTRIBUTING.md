# Contributing to Ratio

## Language changes start in the specification

A change to the language edits `spec/` and, in the same pull request, the implementation and the
conformance files that test it. A change that only touches the specification bumps its draft
(`spec/README.md`'s version line and `ratio::SPEC_DRAFT`, which a test keeps equal) and records
what changed at the top of `spec/README.md`.

## Building

- Rust 1.89 or newer (the MSRV); `rust-toolchain.toml` pins the toolchain CI uses (1.99.1, with
  `rustfmt` and `clippy`). Bumping it is a pull request that changes that file and the
  workflows' `toolchain:` lines together.
- Edition 2024, resolver 3. Every crate inherits the workspace's lints: `unsafe_code = "forbid"`,
  and `clippy::all` plus `clippy::pedantic` as warnings, which CI turns into errors. Silence a
  pedantic lint only locally, with `#[allow(…, reason = "…")]`.
- The crates have no dependencies outside the workspace. Adding one needs a reason in the pull
  request.
- Every crate is `publish = false` until crates.io publishing is set up.

## Checks

CI (`.github/workflows/ci.yml`) runs on pull requests, merge groups, nightly, pushes to `train/**`,
and explicit promotion dispatches (not on pushes to `main`, `experimental` or a release branch).

| Job | What it runs |
| --- | --- |
| `rust` (Linux and Windows) | `scripts/check-rust.sh`: `cargo fmt --all --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`, and the tests under `cargo nextest` plus the doctests (the whole workspace; on a pull request the affected packages, see "Faster CI") |
| `conformance` | The conformance runner (`cargo test -p ratio-syntax --test conformance`) and the check that the corpus and the specification agree (`cargo test -p ratio-lang --test spec`) |
| `msrv` | `cargo +1.89 check --workspace --all-targets --locked` |
| `docs` | markdownlint over every Markdown file (`.markdownlint-cli2.jsonc`), and `scripts/ci/check-links.py` for relative links and heading anchors |
| `license` | `scripts/ci/check-license.py`: `LICENSE` is the AGPL + No AI License and every crate inherits `LicenseRef-AGPL-3.0-No-AI` |
| `workflows` | actionlint (the image pinned by digest), and the runner-routing guard with its tests |
| `CI gate` | Requires the checks selected for this run. A full-suite run must pass every OS leg, conformance and MSRV as well as the always-run checks |
| `CI gate (experimental)` | Requires the Linux quick lane and always-run checks for PRs into `experimental`; no OS Rust legs are scheduled |
| `promotion proof` | On a promotion dispatch, verifies the exact PR/head/merge/base/tree tuple, full-suite jobs and intentional quick-lane skips |

An experimental merge opens or reuses a same-repository PR into `main`. The promotion writer checks
the live PR, branch tips, synthetic merge SHA and tree, dispatches the complete main suite for that
exact candidate, and requests a normal PR merge only after its dynamic `promotion proof` and `CI gate`
pass. See [promotion details](docs/promotion.md). These dispatches do not enable macOS or phone tests.

### Dependency updates

GitHub reads [.github/dependabot.yml](.github/dependabot.yml) from the default branch,
`experimental`. After merge, check the Dependabot update logs for both the root Cargo workspace
and GitHub Actions. Weekly version updates target `experimental` and group minor and patch
updates by ecosystem. Review major upgrades separately. Security updates follow the repository's
security settings.

Review the lockfile for Rust 1.89 compatibility and check each action's pinned commit against its
upstream release. A minor version change in a pre-1.0 crate can break callers. Keep the normal PR
checks and manual merge process. Ratio has no pinned dependency on another Imperium repository
in these manifests. Downstream consumers manage their own Ratio pins.

### Release-train CI

A pull request into a `release/*` branch starts no hosted CI. Pull requests targeting `experimental`
use Linux quick checks only; full Rust/OS suites, conformance and MSRV run on pull requests targeting
`main` and on trusted main promotion dispatches. Platform-specific release work that does not need
OS tests remains in the regular release tooling. The `changes` job prints the chosen scope and uses
the PR base commit's copy of `scripts/ci/train-scope.py`, with full CI when that policy cannot be read.

Name the next train for its target version, such as `release/0.8.1`, and create it from a commit
that includes the CI policy. A train promotion PR into `main` runs the full workspace suite on Linux
and Windows plus conformance and MSRV. PR label changes and retargeting rerun the decision. The
release tag workflow requires the corresponding Linux and Windows proof to have passed.

**Platform test pause.** The owner has suspended macOS and phone tests until the owner explicitly
re-enables them. Ratio has no phone job. Keep the existing macOS stability tag at its last verified
commit. When testing resumes, restore the macOS Rust matrix entry and runner mapping, required jobs,
release evidence and marker matrix together. Update the workflow assertions in the same change.

### Snapshot failures

When the full Rust checks on hosted Linux fail because a frontend, lowering, diagnostics or
guard snapshot changed, the run publishes a `ratio-snapshot-patch-<attempt>` artifact. Review the
patch from the failed run against that revision before applying it. Snapshot mismatches still
fail CI, and the check writes candidate output to temporary storage for comparison.

### Experimental CI

**One OS leg suffices on an ordinary pull request into `experimental`.** The experimental line iterates
faster. An ordinary PR into `main` requires all OS legs when Rust checks are selected by the
affected-package and documentation rules. An `experimental` integration PR into `main` runs the
full suite. `needs:` would wait for a
stuck runner, so two gate jobs exist, exclusive by their `if:`: `CI gate` (`gate`; needs every
job; skipped on a pull request into `experimental`) and `CI gate (experimental)` (`gate-any-os`; the
reverse). The names differ on purpose: GitHub counts a skipped job as success, so a skipped twin
named `CI gate` could satisfy a requirement on `CI gate` before the full gate, which waits for
every leg, has a check run. Tooling that watches a pull request into `experimental` reads
`CI gate (experimental)`.

`gate-any-os` waits for the OS-independent jobs and then uses `scripts/ci/gate-any-os.sh` to poll
the run's job list every 30 seconds. For an ordinary PR, one green Rust leg passes the gate.
For train, release and security PRs, both named OS jobs must pass.
`scripts/ci/test-gate-any-os.sh` covers the polling decisions.

**Stability markers.** After a push to `experimental` (never from a fork),
`.github/workflows/stable-markers.yml` reads the release pull request's CI run and runs
`scripts/ci/stable-markers.sh`. For each OS
(`windows`, `linux`) whose legs all passed for that commit it moves the lightweight tag
`experimental-stable-<os>` to it (a forced `PATCH` of `git/refs/tags/...`; a `POST` when missing), only
forward (the commit the marker holds must be an ancestor of the new one, so rerunning an old run
cannot move it back); an
OS that failed or did not run keeps its tag on the last commit that passed, and nothing moves while
an OS-independent job failed. The run summary tabulates passed, failed, not run and each tag's
commit. Only that job holds `contents: write`, and it cannot redden the run (`continue-on-error`).
The repository's tag rulesets cover `v*` only, so they do not touch these tags. **An updater or
client that tracks `experimental` should follow the marker of its own OS**, not the branch tip.
`scripts/ci/test-stable-markers.sh` tests the table and the moves offline.

In the ordinary CI lane, a change that only edits documentation takes a fast path. The `changes` job runs
`scripts/ci/docs-only.sh` (on a pull request, the copy at the base revision, so a pull request
cannot change its own classification). `rust`, `conformance` and `msrv` are skipped only when
every changed file is an added or modified file on its allow-list (`README.md`,
`CONTRIBUTING.md`, `docs/**/*.md` and `crates/*/README.md`, which no build or test reads; never
`spec/`, which the tests parse) and CI passed on the base commit (the pull request's merge base,
or the commit before a push). A base run that finished with any other result, cancellation
aside, means the full CI. Only when no run on the base has finished, or every finished one was
cancelled, does the CI of the pull request merged as the base, judged on its final head, decide
instead. `docs`, `license` and `workflows` always run, and the `CI gate` job accepts a skip only
on the fast path; it is the one check to require. Any other change or any error in the decision
runs the full CI. `scripts/ci/docs-only-test.sh` tests the script and runs in the `changes` job.
Before adding a path to the allow-list, check with `git grep` that nothing embeds, reads or
packages it.

### Faster CI

The ordinary CI lane keeps its existing optimizations.

- **Affected packages only.** On a pull request, `scripts/ci/affected.py` (run by `changes`, from
  `cargo metadata --no-deps` and `git diff`) lists the Rust packages the change touches plus
  everything that depends on them (normal, dev or build edges, transitively). `rust` runs clippy and
  the tests for those packages only (`RATIO_RUST_PACKAGES` in `scripts/check-rust.sh`; `fmt` always
  covers the workspace), `msrv` checks them, and each `conformance` step and the two single-crate
  steps of `check-rust.sh` (the evaluator's fast-paths-off run, the `ratio check --std` run) run
  only when their crate is in the set. A skipped job reports as skipped, which `CI gate` accepts
  exactly when `changes` says nothing Rust is affected (the same rule as the documentation fast
  path). Everything runs when the change touches `Cargo.lock`, a root `Cargo.toml`, the toolchain or
  formatter files, `deny.toml`, `.gitattributes`, `.github/`, `.cargo/`, `.config/`, `scripts/`, `conformance/`, `spec/` or `std/` (most
  crates' tests read the corpus and the specification, and `ratio-lang` embeds `std/`), or any path
  outside a package that is not known to be Rust-free (`docs/**/*.md`, `CHANGELOG.md`, `changelog.d/`,
  `CONTRIBUTING.md`, `LICENSE`). `README.md` is read by the CLI's tests and affects `ratio-cli` and
  `ratio-lang` (the table `EXTRA_READERS` in the script). `ALWAYS_RUN` names the packages whose
  tests scan the whole workspace and so run whenever anything is affected; none of Ratio's do today.
  `scripts/ci/test-affected.sh` (run in `changes`) fails when a test or build script reads across a
  package boundary and no rule covers it (an `include_str!` or `include_bytes!` of a `..` path, a
  `.join("..")` from `CARGO_MANIFEST_DIR`, or a string that names a top-level path where a package
  reads the repository root); add the path to `EXTRA_READERS`, or the package to `ALWAYS_RUN`. On a
  pull request `changes` runs the script from the base commit, not the change's own copy, so a
  change cannot alter its own classification; a base without the script, any error, an empty diff,
  and every event that is not a pull request (the nightly run, a merge group, a manual run) run
  everything.
- **Compiler cache.** Hosted runners compile through sccache (`.github/actions/sccache`, the GitHub
  cache backend, with `SCCACHE_IGNORE_SERVER_IO_ERROR=1` so a cache outage falls back to plain
  compilation) on top of `Swatinem/rust-cache`, which keeps the dependency artifacts and drops the
  workspace crates' own; sccache keeps those, so unchanged crates are not recompiled across pull
  requests. A self-hosted runner skips sccache.
- **nextest.** `check-rust.sh` runs the tests under `cargo nextest` (pinned in `ci.yml`, settings
  in `.config/nextest.toml`) and the doctests under `cargo test --doc`, because nextest does not run
  doctests; without nextest installed it falls back to `cargo test`. No Ratio test target sets
  `harness = false`, and each test runs in its own process under nextest, so a test that relies on
  state shared with another test of its binary would fail there: write tests that do not.
- **Local runners (opt-in).** See the next section.

### Which runner runs what

For a pull request from this repository by its owner, `ci.yml` can route the Windows leg of `rust`
to a self-hosted runner labelled `imperium-local`; every other event (forks and bots, pushes to
`main`, merge groups) runs the whole workflow on GitHub-hosted runners. Each such `runs-on` is
`(owner's own pull request && switch) && local label || hosted label`, and **the switch is
opt-in**: the repository variable `IMPERIUM_LOCAL_RUNNERS` must be `on`. No runner is registered
for this repository (the Imperium runners are registered on `Imperium-App` only), and a job routed
to a label that nothing serves waits for a runner forever, so with the variable unset (the default,
and any value but `on`) every job runs hosted. To use local runners, register a Windows runner for
this repository with only the custom label `imperium-local` (no default labels) and Git Bash first
on `PATH` (the `rust` job sets `shell: bash` and needs `python3`, `cargo` and `git`), then run
`gh variable set IMPERIUM_LOCAL_RUNNERS --body on`. To send every job back to the hosted runners at
once, with no commit, run `gh variable delete IMPERIUM_LOCAL_RUNNERS`.

The `workflows` job runs `scripts/ci/check-runner-routing.py`, an allowlist over every
`.github/workflows/*.y*ml` (parsed as YAML, so quoting and comments cannot hide anything). Each
job's `runs-on` must be exactly one of: a hosted label (`ubuntu-*`, `windows-*`, `macos-*`);
`${{ matrix.X }}` where every value of X, `include` entries too, is a hosted label; or
`${{ (owner-pull-request condition && switch) && L || F }}`, where L is one `fromJSON` list or
quoted label made only of `imperium-local` / `imperium-local-linux` (or `matrix.X` whose values are
local or hosted labels, which is how the `rust` matrix gives its Windows leg `runner:
"imperium-local"`) and F is a quoted hosted label or a hosted `matrix.X`, with no other `||`, `&&`
or function. Anything else fails: lists, default labels such as `windows` or `Linux`, `format()`,
`toJSON`, `vars` or `needs` outputs, and the opt-out form `!= 'off'` of the switch. It also fails
when `self-hosted` or a local label appears anywhere else in a workflow (env, outputs, inputs, an
unused matrix axis), when a job-level `uses:` names a workflow outside this repository, and on a
duplicate mapping key. `scripts/ci/test-check-runner-routing.sh` runs each bypass found so far
(weakened guards, a label in the fallback or an inner `||`, a quoted `#`, default and computed
labels, matrices, env, a `.yaml` file) and requires the guard to catch it.

| Job | Runner for an owner pull request with the switch on | Stays hosted because |
| --- | --- | --- |
| `rust` | Windows uses `imperium-local` | Linux provides the cross-platform check |
| `changes`, `quick`, `quick (windows)` | hosted | Scope selection and node checks |
| `conformance`, `msrv`, `docs`, `license`, `workflows` | hosted | Linux jobs (`workflows` runs actionlint in a Docker container) |
| `CI gate` (`gate`, `gate-any-os`), `stable-markers`, `release` | hosted | the required gate and the release never depend on a local machine |

This repository has no merge queue or merge train. If one is added, its `merge_group` events and
train-branch pushes already run everything, hosted: the owner guard requires
`github.event_name == 'pull_request'`, and `affected.py` narrows pull requests only.

Run `bash scripts/check-rust.sh` before pushing; the Python checks need Python 3.11 or newer.

## Conformance files

`conformance/<chapter>/*.ratio` start with expectation lines (`// expect: …`, chapter 10, "The
conformance suite"). A new directory needs a line in `conformance/spec-map.txt` naming the
chapters and headings it tests; the `spec` test fails otherwise. Files are byte-exact inputs, so
`.gitattributes` marks `*.ratio` as not text: Git never rewrites their line endings.

## Releases

Releases are tags `vX.Y.Z` on `main`, made only from a commit whose CI is green, with the
workspace version bumped to match. `.github/workflows/release.yml` runs on every pushed `v*` tag
and creates the GitHub release only if the tagged commit is on `main`, the corresponding release or
promotion CI proof passed on Linux and Windows, and the workspace version equals the tag. Release
pull requests retain the strict `release/*` proof. Experimental promotion uses the exact tuple-bound
main workflow-dispatch proof and does not change the legacy release path.

The maintainer protects tags with a repository ruleset (Settings, Rules, Rulesets): target
`v*` tags, restrict creation to the maintainer, and block updates and deletions. It is a
repository setting, not code, so it is set up by hand once.

The first release, `v0.1.0`, is tagged after the workspace lands on `main`. Imperium depends on a
tag; chapter 10 ("How Imperium pins Ratio") describes how a release that changes the `Host` API,
the IR or the tape format reaches it, and how local development patches the dependency.

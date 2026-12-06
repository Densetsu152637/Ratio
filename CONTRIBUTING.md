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

CI (`.github/workflows/ci.yml`) runs on every pull request and on `main`:

| Job | What it runs |
| --- | --- |
| `rust` (Linux, Windows, macOS) | `scripts/check-rust.sh`: `cargo fmt --all --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`, `cargo test --workspace --locked` |
| `conformance` | The conformance runner (`cargo test -p ratio-syntax --test conformance`) and the check that the corpus and the specification agree (`cargo test -p ratio-lang --test spec`) |
| `msrv` | `cargo +1.89 check --workspace --all-targets --locked` |
| `docs` | markdownlint over every Markdown file (`.markdownlint-cli2.jsonc`), and `scripts/ci/check-links.py` for relative links and heading anchors |
| `license` | `scripts/ci/check-license.py`: `LICENSE` is MIT and every crate declares MIT |
| `workflows` | actionlint (the image pinned by digest) |
| `CI gate` | Passes when every job above passed, or was skipped by the documentation fast path |

A change that only edits documentation takes a fast path. The `changes` job runs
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

Run `bash scripts/check-rust.sh` before pushing; the Python checks need Python 3.11 or newer.

## Conformance files

`conformance/<chapter>/*.ratio` start with expectation lines (`// expect: …`, chapter 10, "The
conformance suite"). A new directory needs a line in `conformance/spec-map.txt` naming the
chapters and headings it tests; the `spec` test fails otherwise. Files are byte-exact inputs, so
`.gitattributes` marks `*.ratio` as not text: Git never rewrites their line endings.

## Releases

Releases are tags `vX.Y.Z` on `main`, made only from a commit whose CI is green, with the
workspace version bumped to match. `.github/workflows/release.yml` runs on every pushed `v*` tag
and creates the GitHub release only if the tagged commit is on `main`, its CI run on `main`
succeeded, and the workspace version equals the tag.

The maintainer protects tags with a repository ruleset (Settings, Rules, Rulesets): target
`v*` tags, restrict creation to the maintainer, and block updates and deletions. It is a
repository setting, not code, so it is set up by hand once.

The first release, `v0.1.0`, is tagged after the workspace lands on `main`. Imperium depends on a
tag; chapter 10 ("How Imperium pins Ratio") describes how a release that changes the `Host` API,
the IR or the tape format reaches it, and how local development patches the dependency.

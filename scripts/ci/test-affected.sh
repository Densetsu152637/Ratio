#!/usr/bin/env bash
# Tests affected.py on a small hand-made copy of Ratio's crate graph: leaf, dependents, global
# inputs (the conformance corpus, spec/, std/), cross-package readers, Rust-free paths and paths
# outside every package. Then checks that every source read across a package boundary in the real
# workspace is covered by a rule, and that the check itself catches an uncovered read.
# Run by ci.yml's `changes` job, and runnable locally (needs python3).
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
dir="$(mktemp -d)"
trap 'rm -rf "$dir"' EXIT
cat > "$dir/meta.json" <<'JSON'
{"packages": [
 {"name": "ratio-syntax", "manifest_path": "/w/crates/ratio-syntax/Cargo.toml", "dependencies": []},
 {"name": "ratio-names", "manifest_path": "/w/crates/ratio-names/Cargo.toml", "dependencies": [{"name": "ratio-syntax"}]},
 {"name": "ratio-check", "manifest_path": "/w/crates/ratio-check/Cargo.toml", "dependencies": [{"name": "ratio-syntax"}, {"name": "ratio-names"}]},
 {"name": "ratio-ir", "manifest_path": "/w/crates/ratio-ir/Cargo.toml", "dependencies": [{"name": "ratio-syntax"}, {"name": "ratio-names"}, {"name": "ratio-check"}]},
 {"name": "ratio-lint", "manifest_path": "/w/crates/ratio-lint/Cargo.toml", "dependencies": [{"name": "ratio-syntax"}, {"name": "ratio-names"}, {"name": "ratio-check"}]},
 {"name": "ratio-eval", "manifest_path": "/w/crates/ratio-eval/Cargo.toml", "dependencies": [{"name": "ratio-ir"}, {"name": "ratio-check"}]},
 {"name": "ratio-lang", "manifest_path": "/w/crates/ratio/Cargo.toml", "dependencies": [{"name": "ratio-syntax"}, {"name": "ratio-names"}, {"name": "ratio-check"}, {"name": "ratio-ir"}, {"name": "ratio-lint"}, {"name": "ratio-eval"}]},
 {"name": "ratio-cli", "manifest_path": "/w/crates/ratio-cli/Cargo.toml", "dependencies": [{"name": "ratio-lang"}, {"name": "serde"}]}
]}
JSON
check() { # what expected-output-line paths...
  local what="$1" want="$2" got
  shift 2
  printf '%s\n' "$@" > "$dir/changed"
  # GITHUB_OUTPUT and GITHUB_STEP_SUMMARY are set on a runner; unset, the outputs go to stdout.
  got="$(env -u GITHUB_OUTPUT -u GITHUB_STEP_SUMMARY python3 "$here/affected.py" --metadata "$dir/meta.json" --changed "$dir/changed" 2> /dev/null)"
  if ! grep -qx -- "$want" <<< "$got"; then
    echo "FAILED: $what: wanted '$want' in:" >&2
    echo "$got" >&2
    exit 1
  fi
  echo "ok: $what"
}
check "docs below the top level affect nothing" "rust_affected=false" docs/testing.md
check "the changelog affects nothing" "rust_affected=false" CHANGELOG.md
check "a changelog fragment affects nothing" "rust_affected=false" changelog.d/ratio-suite.md
check "a suite change runs its crate's tests" "rust_packages=ratio-cli ratio-lang" \
  crates/ratio/src/suite/builtin_canary.rs changelog.d/ratio-suite.md
check "the root README is read by the CLI's test" \
  "rust_packages=ratio-cli ratio-lang" README.md
check "a leaf crate reaches every dependent" \
  "rust_packages=ratio-check ratio-cli ratio-eval ratio-ir ratio-lang ratio-lint ratio-names ratio-syntax" \
  crates/ratio-syntax/src/lib.rs
check "the lint crate reaches only the facade and the CLI" \
  "rust_packages=ratio-cli ratio-lang ratio-lint" crates/ratio-lint/src/lib.rs
check "the CLI registry test reads the lint reference" \
  "rust_packages=ratio-cli ratio-lang ratio-lint" crates/ratio-lint/README.md
check "the CLI alone" "rust_packages=ratio-cli" crates/ratio-cli/src/main.rs
check "the lint conformance step follows its crate" "rust_lint_conformance=true" crates/ratio-lint/src/lib.rs
check "the syntax conformance step is untouched by the lint crate" "rust_syntax_conformance=false" crates/ratio-lint/src/lib.rs
check "the spec step follows the facade" "rust_spec=true" crates/ratio/src/lib.rs
check "the spec step is untouched by the CLI" "rust_spec=false" crates/ratio-cli/src/main.rs
check "the evaluator's fast-path run follows its crate" "rust_eval=true" crates/ratio-eval/src/lib.rs
check "a crate's own README affects the crate" "rust_packages=ratio-cli" crates/ratio-cli/README.md
check "the conformance corpus runs everything" "rust_scope=full" conformance/data/json.get.ratio
check "the specification runs everything" "rust_scope=full" spec/README.md
check "the built-in packages run everything" "rust_scope=full" std/text/main.ratio
check "Cargo.lock runs everything" "rust_scope=full" Cargo.lock
check "a root Cargo.toml runs everything" "rust_scope=full" Cargo.toml
check "the toolchain runs everything" "rust_scope=full" rust-toolchain.toml
check ".github runs everything" "rust_scope=full" .github/workflows/ci.yml
check "scripts/ runs everything" "rust_scope=full" scripts/check-rust.sh
check "an unknown path runs everything" "rust_scope=full" policy/rules.md
check "a full run turns every step on" "rust_cli=true" Cargo.toml
check "a docs change next to a code change does not hide the code" "rust_packages=ratio-cli" docs/testing.md crates/ratio-cli/src/main.rs

# No Cargo.toml (a change that removes the root manifest, an empty checkout) runs everything.
empty="$(mktemp -d)"
for event in pull_request push ""; do
  got="$(cd "$empty" && env -u GITHUB_OUTPUT -u GITHUB_STEP_SUMMARY EVENT_NAME="$event" DIFF_BASE=abc python3 "$here/affected.py" 2> /dev/null)"
  for want in rust_scope=full rust_affected=true rust_cli=true; do
    grep -qx "$want" <<< "$got" || { echo "FAILED: empty directory, event '$event': wanted $want in: $got" >&2; exit 1; }
  done
done
rmdir "$empty"
echo "ok: an empty directory runs everything"

# With GITHUB_OUTPUT exported (as on a runner) the outputs go to the file, not to stdout.
printf 'crates/ratio-cli/src/main.rs\n' > "$dir/changed"
: > "$dir/out"
stdout="$(GITHUB_OUTPUT="$dir/out" env -u GITHUB_STEP_SUMMARY python3 "$here/affected.py" --metadata "$dir/meta.json" --changed "$dir/changed" 2> /dev/null)"
if [ -n "$stdout" ] || ! grep -qx 'rust_packages=ratio-cli' "$dir/out"; then
  echo "FAILED: GITHUB_OUTPUT was not honoured" >&2
  exit 1
fi
echo "ok: GITHUB_OUTPUT receives the outputs"

# Every source read across a package boundary in the real workspace must be covered by
# EXTRA_READERS or ALWAYS_RUN.
(cd "$here/../.." && python3 scripts/ci/affected.py --check-readers)

# And the check must catch what it is for: a test reading a Rust-free file of another area (here a
# document and the root README) that no rule covers fails; the same reads under a global input or
# an own-package path pass.
mkdir -p "$dir/repo/crates/alpha/tests" "$dir/repo/crates/alpha/data" "$dir/repo/docs" "$dir/repo/spec"
: > "$dir/repo/docs/guide.md"
: > "$dir/repo/README.md"
reader() { printf 'fn main() { let _ = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("%s"); }\n' "$1" > "$dir/repo/crates/alpha/tests/read.rs"; }
printf '[package]\nname = "alpha"\nversion = "0.0.0"\n' > "$dir/repo/crates/alpha/Cargo.toml"
reads_ok() { reader "$2"; if ! (cd "$dir/repo" && python3 "$here/affected.py" --check-readers > /dev/null 2>&1); then echo "FAILED: $1 was rejected" >&2; exit 1; fi; echo "ok: $1 passes"; }
reads_bad() { reader "$2"; if (cd "$dir/repo" && python3 "$here/affected.py" --check-readers > /dev/null 2>&1); then echo "FAILED: $1 was not caught" >&2; exit 1; fi; echo "ok: $1 is caught"; }
reads_ok "a read of a global input" "../../spec"
reads_ok "a read of the package's own data" "data"
reads_bad "a read of an uncovered document" "../../docs/guide.md"
reads_bad "a read of an uncovered root README" "../../README.md"

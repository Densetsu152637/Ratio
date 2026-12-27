#!/usr/bin/env bash
# Rust checks, shared by local development and CI.
set -euo pipefail

if [ "${1:-}" = --quick ]; then
    cargo fmt --all --check
    cargo metadata --locked --format-version 1 > /dev/null
    cargo clippy --workspace --locked -- -D warnings
    exit 0
fi

# RATIO_RUST_PACKAGES (space-separated crate names, set by CI on a pull request from
# scripts/ci/affected.py) narrows clippy and the tests to the changed packages and their
# dependents; empty means the whole workspace. RATIO_RUST_EVAL and RATIO_RUST_CLI ("false" skips)
# gate the two steps that exercise one crate each; anything else runs them.
scope=(--workspace)
if [ -n "${RATIO_RUST_PACKAGES:-}" ]; then
    scope=()
    for crate in $RATIO_RUST_PACKAGES; do scope+=(-p "$crate"); done
fi

cargo fmt --all --check
cargo clippy "${scope[@]}" --all-targets --locked -- -D warnings

# nextest runs each test in its own process and the binaries in parallel (.config/nextest.toml);
# it does not run doctests, so those run on their own. Without nextest the plain `cargo test` runs
# both. A package without a library target has no doctests, and `cargo test --doc -p` on one is an
# error, so a narrowed run doctests only the packages that have a library.
if cargo nextest --version > /dev/null 2>&1; then
    cargo nextest run "${scope[@]}" --locked --no-fail-fast --no-tests=warn
    doc_scope=("${scope[@]}")
    if [ -n "${RATIO_RUST_PACKAGES:-}" ]; then
        doc_scope=()
        PY="$(command -v python3 || command -v python)"
        libs="$(cargo metadata --locked --no-deps --format-version 1 | "$PY" -c '
import json, sys
wanted = set(sys.argv[1:])
for p in json.load(sys.stdin)["packages"]:
    if p["name"] in wanted and any(k in ("lib", "rlib", "proc-macro") for t in p["targets"] for k in t["kind"]):
        print(p["name"])
' $RATIO_RUST_PACKAGES)"
        for crate in $libs; do doc_scope+=(-p "$crate"); done
    fi
    if [ "${#doc_scope[@]}" -gt 0 ]; then
        cargo test "${doc_scope[@]}" --doc --locked
    else
        echo "No affected package has a library target: skipping the doctests."
    fi
else
    cargo test "${scope[@]}" --locked
fi

# The interpreter's fast paths off (slice P2): the general walk, with its exact heap charges,
# against the same tests, the golden table's exact heap and least-heap columns included.
if [ "${RATIO_RUST_EVAL:-}" != false ]; then
    RATIO_FAST_PATHS=off cargo test -p ratio-eval --locked
fi

# The shared framing vectors are what their reference generator writes (stage 12).
PY="$(command -v python3 || command -v python)"
"$PY" conformance/framing/gen.py --check

# The shared quote vectors are what their reference generator writes (slice G1).
"$PY" conformance/quote/gen.py --check

# Every built-in package of std/ checks as the `std:` package of its folder's name (stage 23);
# the facade's `builtin` test checks the embedded copies the same way.
packages=()
for folder in std/*/; do
    [ -d "$folder" ] && packages+=("${folder%/}")
done
if [ "${#packages[@]}" -gt 0 ] && [ "${RATIO_RUST_CLI:-}" != false ]; then
    cargo run --quiet --locked -p ratio-cli -- check --std "${packages[@]}"
    # Stage L dogfood: the built-in packages follow their own lint rules. Informational until the
    # findings of the first runs are triaged (then this line drops the `|| ...` and runs at deny).
    cargo run --quiet --locked -p ratio-cli -- lint --std "${packages[@]}" ||
        echo "ratio lint: findings in std/ (informational; see above)"
fi

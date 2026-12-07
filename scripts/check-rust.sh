#!/usr/bin/env bash
# Rust checks, shared by local development and CI.
set -euo pipefail

cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked

# The interpreter's fast paths off (slice P2): the general walk, with its exact heap charges,
# against the same tests, the golden table's exact heap and least-heap columns included.
RATIO_FAST_PATHS=off cargo test -p ratio-eval --locked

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
if [ "${#packages[@]}" -gt 0 ]; then
    cargo run --quiet --locked -p ratio-cli -- check --std "${packages[@]}"
    # Stage L dogfood: the built-in packages follow their own lint rules. Informational until the
    # findings of the first runs are triaged (then this line drops the `|| ...` and runs at deny).
    cargo run --quiet --locked -p ratio-cli -- lint --std "${packages[@]}" ||
        echo "ratio lint: findings in std/ (informational; see above)"
fi

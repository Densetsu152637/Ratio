#!/usr/bin/env bash
# Rust checks, shared by local development and CI.
set -euo pipefail

cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked

# The shared framing vectors are what their reference generator writes (stage 12).
PY="$(command -v python3 || command -v python)"
"$PY" conformance/framing/gen.py --check

# Every built-in package of std/ checks as the `std:` package of its folder's name (stage 23);
# the facade's `builtin` test checks the embedded copies the same way.
packages=()
for folder in std/*/; do
    [ -d "$folder" ] && packages+=("${folder%/}")
done
if [ "${#packages[@]}" -gt 0 ]; then
    cargo run --quiet --locked -p ratio-cli -- check --std "${packages[@]}"
fi

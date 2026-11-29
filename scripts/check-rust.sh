#!/usr/bin/env bash
# Rust checks, shared by local development and CI.
set -euo pipefail

cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked

# The shared framing vectors are what their reference generator writes (stage 12).
PY="$(command -v python3 || command -v python)"
"$PY" conformance/framing/gen.py --check

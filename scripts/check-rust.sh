#!/usr/bin/env bash
# Rust checks, shared by local development and CI.
set -euo pipefail

cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked

# The shared framing vectors are what their reference generator writes (stage 12).
python3 conformance/framing/gen.py --check 2>/dev/null || python conformance/framing/gen.py --check

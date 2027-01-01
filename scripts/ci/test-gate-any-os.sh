#!/usr/bin/env bash
# Tests gate-any-os.sh, the "at least one OS leg" half of the CI gate on a pull request into
# experimental, on hand-made job lists. Needs no network and no jq.
set -euo pipefail

script="$(cd "$(dirname "$0")" && pwd)/gate-any-os.sh"
file="$(mktemp)"
trap 'rm -f "$file"' EXIT
t=$'\t'

# expect what want(0 pass, 1 fail, 2 pending) families < job lines on stdin
expect() {
  local what="$1" want="$2" families="$3" got=0
  cat > "$file"
  REQUIRED_JOBS="${REQUIRED_JOBS:-}" FAMILIES="$families" JOBS_FILE="$file" bash "$script" > /dev/null 2>&1 || got=$?
  if [ "$got" != "$want" ]; then
    echo "FAILED: $what: exit $got, expected $want" >&2
    exit 1
  fi
  echo "ok: $what: exit $got"
}

expect "one OS green, the others failed" 0 rust <<EOF2
rust (ubuntu-22.04)${t}completed${t}success
rust (windows-latest)${t}completed${t}failure
rust (macos-latest)${t}completed${t}failure
EOF2
expect "one OS green, the others still running or queued (not waited for)" 0 rust <<EOF2
rust (ubuntu-22.04)${t}completed${t}success
rust (windows-latest)${t}in_progress${t}
rust (macos-latest)${t}queued${t}
EOF2
expect "every OS failed or was cancelled" 1 rust <<EOF2
rust (ubuntu-22.04)${t}completed${t}failure
rust (windows-latest)${t}completed${t}cancelled
rust (macos-latest)${t}completed${t}failure
EOF2
expect "the only finished legs failed, one still runs" 2 rust <<EOF2
rust (ubuntu-22.04)${t}completed${t}failure
rust (windows-latest)${t}in_progress${t}
EOF2
expect "no leg listed yet" 2 rust < /dev/null
expect "a skipped family is not green" 1 rust <<EOF2
rust${t}completed${t}skipped
EOF2
expect "each family needs its own green leg" 1 "rust;limits" <<EOF2
rust (ubuntu-22.04)${t}completed${t}success
limits (ubuntu-22.04)${t}completed${t}failure
limits (macos-latest)${t}completed${t}failure
EOF2
expect "a similarly named job is not a leg" 1 limits <<EOF2
limits-dbus${t}completed${t}success
limits (macos-latest)${t}completed${t}failure
EOF2
H="presence-e2e / presence check on a headless runner"
L="presence-e2e / presence e2e (linux)"
expect "a reusable workflow's headless legs form a family" 0 "$H" <<EOF2
${H} (macos-latest)${t}completed${t}failure
${H} (windows-latest)${t}completed${t}success
EOF2
REQUIRED_JOBS="$L" expect "the Linux-only e2e failed, a headless leg is green: fails" 1 "$H" <<EOF2
${L}${t}completed${t}failure
${H} (windows-latest)${t}completed${t}success
EOF2
REQUIRED_JOBS="$L" expect "the Linux-only e2e still runs: waits" 2 "$H" <<EOF2
${L}${t}in_progress${t}
${H} (windows-latest)${t}completed${t}success
EOF2
REQUIRED_JOBS="$L" expect "the Linux-only e2e and a headless leg passed" 0 "$H" <<EOF2
${L}${t}completed${t}success
${H} (windows-latest)${t}completed${t}success
${H} (macos-latest)${t}completed${t}failure
EOF2
REQUIRED_JOBS="$L" expect "the required job is missing: waits" 2 "" < /dev/null
expect "no families wanted" 0 "" < /dev/null
REQUIRED_JOBS=quick expect "experimental quick job passed" 0 "" <<EOF2
quick${t}completed${t}success
EOF2
REQUIRED_JOBS=quick expect "experimental quick job failed" 1 "" <<EOF2
quick${t}completed${t}failure
EOF2

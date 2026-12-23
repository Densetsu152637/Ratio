#!/usr/bin/env bash
# Tests stable-markers.sh on hand-made job lists (no network, no gh): which platforms' markers
# move, and what the summary says. Run by ci.yml's detect job.
set -euo pipefail

script="$(cd "$(dirname "$0")" && pwd)/stable-markers.sh"
dir="$(mktemp -d)"
trap 'rm -rf "$dir"' EXIT
t=$'\t'
tags="windows ${OLD:-aaaaaaaaaaaa}
linux ${OLD:-aaaaaaaaaaaa}"
printf '%s\n' "$tags" > "$dir/tags"

# check what expected-moves(space separated os, may be empty) summary-grep  (jobs on stdin)
check() {
  local what="$1" want="$2" grep_for="$3" out moved
  cat > "$dir/jobs"
  out="$(SHA=bbbbbbbbbbbbbbbb COMPARE_FILE="${COMPARE_FILE:-/dev/null}" JOBS_FILE="$dir/jobs" TAGS_FILE="$dir/tags" DRY_RUN=1 SUMMARY="$dir/sum" bash "$script")"
  moved="$(sed -n 's/^would move experimental-stable-\([a-z]*\) to .*/\1/p' <<< "$out" | tr '\n' ' ' | sed 's/ $//')"
  if [ "$moved" != "$want" ] || { [ -n "$grep_for" ] && ! grep -qF -- "$grep_for" "$dir/sum"; }; then
    echo "FAILED: $what: moved '$moved', expected '$want'; summary:" >&2
    cat "$dir/sum" >&2
    exit 1
  fi
  rm -f "$dir/sum"
  echo "ok: $what: moves '$moved'"
}

all_ok() { printf '%s\n' "docs${t}completed${t}success" "web${t}completed${t}success"; }

check "every OS passed" "windows linux macos" "| macos | passed | 2 | 0 |" <<EOF2
$(all_ok)
rust (ubuntu-22.04)${t}completed${t}success
rust (windows-latest)${t}completed${t}success
rust (macos-latest)${t}completed${t}success
limits (ubuntu-22.04)${t}completed${t}success
limits (windows-latest)${t}completed${t}success
limits (macos-latest)${t}completed${t}success
EOF2
check "macos failed: only the others move" "windows linux" "| macos | failed | 1 | 1 |" <<EOF2
$(all_ok)
rust (ubuntu-22.04)${t}completed${t}success
rust (windows-latest)${t}completed${t}success
rust (macos-latest)${t}completed${t}failure
limits (macos-latest)${t}completed${t}success
EOF2
check "an OS with no legs is not run and keeps its marker" "linux" "| windows | not run |" <<EOF2
$(all_ok)
rust (ubuntu-22.04)${t}completed${t}success
EOF2
check "a failed OS keeps its old marker in the table" "linux" "aaaaaaaaaaaa" <<EOF2
$(all_ok)
rust (ubuntu-22.04)${t}completed${t}success
rust (windows-latest)${t}completed${t}cancelled
EOF2
check "a leg still running does not move its OS" "" "not finished" <<EOF2
$(all_ok)
rust (ubuntu-22.04)${t}in_progress${t}
EOF2
check "a reusable workflow's legs count by name" "windows linux" "" <<EOF2
$(all_ok)
presence-e2e / presence e2e (linux)${t}completed${t}success
presence-e2e / presence check on a headless runner (windows-latest)${t}completed${t}success
EOF2
check "an OS-independent job failed: nothing moves" "" "No marker moved" <<EOF2
docs${t}completed${t}success
web${t}completed${t}failure
rust (ubuntu-22.04)${t}completed${t}success
rust (windows-latest)${t}completed${t}success
EOF2
check "a skipped job and the documentation fast path: nothing runs, nothing moves" "" "| linux | not run |" <<EOF2
$(all_ok)
rust${t}completed${t}skipped
EOF2
check "the job itself is left out" "linux" "" <<EOF2
$(all_ok)
stable-markers${t}in_progress${t}
rust (ubuntu-22.04)${t}completed${t}success
EOF2

# A Linux-only repository names its one build job without a platform word (LINUX_JOB).
LINUX_JOB="Rust (fmt, clippy, test)" check "LINUX_JOB leg passed" "linux" "| linux | passed | 1 |" <<EOF2
Changes${t}completed${t}success
Rust (fmt, clippy, test)${t}completed${t}success
CI gate${t}completed${t}success
EOF2
LINUX_JOB="Rust (fmt, clippy, test)" check "LINUX_JOB skipped (documentation fast path): nothing moves" "" "| linux | not run |" <<EOF2
Changes${t}completed${t}success
Rust (fmt, clippy, test)${t}completed${t}skipped
EOF2
LINUX_JOB="Rust (fmt, clippy, test)" check "LINUX_JOB failed" "" "| linux | failed |" <<EOF2
Changes${t}completed${t}success
Rust (fmt, clippy, test)${t}completed${t}failure
EOF2

check "a red CI gate (another OS failed) does not hold back the passing OS" "linux" "" <<EOF2
$(all_ok)
CI gate${t}completed${t}failure
rust (ubuntu-22.04)${t}completed${t}success
rust (macos-latest)${t}completed${t}failure
EOF2

# A marker never moves backwards: an old run rerun finds the tag already ahead of its commit.
printf 'aaaaaaaaaaaa behind
' > "$dir/cmp"
COMPARE_FILE="$dir/cmp" check "the marker is ahead of this commit (an old run rerun): nothing moves" "" "kept: not older" <<EOF2
$(all_ok)
rust (ubuntu-22.04)${t}completed${t}success
rust (windows-latest)${t}completed${t}success
EOF2
printf 'aaaaaaaaaaaa diverged
' > "$dir/cmp"
COMPARE_FILE="$dir/cmp" check "the marker diverged from this commit: nothing moves" "" "kept: not older" <<EOF2
$(all_ok)
rust (ubuntu-22.04)${t}completed${t}success
EOF2
printf 'aaaaaaaaaaaa error
' > "$dir/cmp"
COMPARE_FILE="$dir/cmp" check "the compare API failed: nothing moves" "" "kept: not older" <<EOF2
$(all_ok)
rust (ubuntu-22.04)${t}completed${t}success
EOF2
printf 'aaaaaaaaaaaa identical
' > "$dir/cmp"
COMPARE_FILE="$dir/cmp" check "the marker already holds this commit" "windows linux" "" <<EOF2
$(all_ok)
rust (ubuntu-22.04)${t}completed${t}success
rust (windows-latest)${t}completed${t}success
EOF2

# With a verdict given, the jobs are not read: exactly the OSes it names move.
for case in 'linux windows:linux windows' ':'; do
  got="$(PASSED="${case%%:*}" SHA=abc TAGS_FILE=/dev/null DRY_RUN=1 SUMMARY=/dev/null bash "$script" |
    sed -n 's/^would move experimental-stable-\([a-z]*\) to .*/\1/p' | sort | tr '\n' ' ' | sed 's/ $//')"
  [ "$got" = "${case#*:}" ] || { echo "FAIL verdict '${case%%:*}': moved '$got'" >&2; exit 1; }
done

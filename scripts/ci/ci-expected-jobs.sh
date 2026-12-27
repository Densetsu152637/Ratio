#!/usr/bin/env bash
# Print the display name of every top-level job in a workflow file, one per line:
#   ci-expected-jobs.sh [workflow, default .github/workflows/ci.yml]
# The name is the job's `name:` (expressions such as ${{ matrix.os }} left as written), or its
# key when it has none. ci-os-verdict.sh uses the list to know when CI has created every job it
# will run (each of ci.yml's jobs needs only `detect`, or nothing), so an OS can be decided
# before the whole run finishes. Jobs ci-os-verdict.sh leaves out (CI gate*, stable-markers)
# are listed too; it drops them itself.
set -euo pipefail

awk '
  /^jobs:[[:space:]]*$/ { in_jobs = 1; next }
  in_jobs && /^[^[:space:]#]/ { in_jobs = 0 }
  !in_jobs { next }
  /^  [A-Za-z0-9_-]+:[[:space:]]*$/ {
    if (key != "") print (name != "" ? name : key)
    key = $1; sub(/:$/, "", key); name = ""; next
  }
  key != "" && name == "" && /^    name:[[:space:]]*/ {
    name = $0; sub(/^    name:[[:space:]]*/, "", name); sub(/[[:space:]]+#.*$/, "", name)
    gsub(/^["\047]|["\047]$/, "", name)
  }
  END { if (key != "") print (name != "" ? name : key) }
' "${1:-.github/workflows/ci.yml}"

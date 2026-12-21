#!/usr/bin/env bash
# The OS-matrix half of the `CI gate` on a pull request into `experimental`: each family of
# OS-specific jobs (rust, limits, ...) needs AT LEAST ONE green OS leg, and the gate does not wait for
# the other legs once one has passed. `needs:` cannot do that (it waits for every leg of a job), so
# the gate job leaves the families out of its `needs` and this script reads the run's own job list
# (actions: read, the workflow's GITHUB_TOKEN) until every family has a verdict:
#   - a leg concluded `success`            -> the family passes now; slower or stuck legs are ignored;
#   - every leg completed, none succeeded  -> the family fails (a skipped leg counts as not green);
#   - otherwise (a leg running or queued, or no leg listed yet) -> wait, until the deadline.
# Legs of a family are the jobs named `<family>` or `<family> (...)` (a matrix leg per OS of ONE test)
# or `<family> / ...` (a reusable workflow's jobs). Only like-for-like legs belong to a family: a test
# that runs on one OS only, or a different test per OS, is not a family but a REQUIRED_JOBS entry,
# an exact job name that must succeed. The caller names the families that should run in FAMILIES (those
# whose code exists and was not skipped by the documentation fast path). Pushes, merge groups, pull requests
# into main and tags never come here: their gate (gate.sh) needs every leg.
#
# Env: FAMILIES (`;` separated; empty passes at once), REQUIRED_JOBS (`;` separated exact job names that
#      must succeed, e.g. a Linux-only end-to-end test), REPO, RUN_ID, GH_TOKEN (gh reads the jobs),
#      POLL_SECONDS (default 30), DEADLINE_SECONDS (default 7200).
# Test hook: JOBS_FILE holds tab separated "name status conclusion" lines instead of the API, and the
#      script judges them once: exit 0 pass, 1 a family failed, 2 still pending.
set -euo pipefail

split() { tr ';' '
' <<< "$1" | sed 's/^[[:space:]]*//; s/[[:space:]]*$//' | grep . || true; }
families="$(split "${FAMILIES:-}")"
required="$(split "${REQUIRED_JOBS:-}")"
poll="${POLL_SECONDS:-30}"
deadline=$((SECONDS + ${DEADLINE_SECONDS:-7200}))

jobs_tsv() {
  if [ -n "${JOBS_FILE:-}" ]; then
    cat "$JOBS_FILE"
  else
    gh api --paginate "repos/${REPO:?}/actions/runs/${RUN_ID:?}/jobs?per_page=100&filter=latest" \
      --jq '.jobs[] | [.name, .status, (.conclusion // "")] | @tsv'
  fi
}

# judge: prints one line per family and sets verdict to pass, fail or pending.
judge() {
  local tsv fam job legs ok done total
  tsv="$(jobs_tsv)"
  verdict=pass
  while IFS= read -r fam; do
    [ -n "$fam" ] || continue
    legs="$(awk -F'\t' -v f="$fam" '$1 == f || index($1, f " (") == 1 || index($1, f " / ") == 1' <<< "$tsv")"
    total="$(grep -c . <<< "$legs" || true)"
    ok="$(awk -F'\t' '$3 == "success"' <<< "$legs" | grep -c . || true)"
    done="$(awk -F'\t' '$2 == "completed"' <<< "$legs" | grep -c . || true)"
    if [ "$ok" -gt 0 ]; then
      echo "$fam: passed ($ok of $total legs green; the rest are informational)"
    elif [ "$total" -gt 0 ] && [ "$done" -eq "$total" ]; then
      echo "::error::$fam: no OS leg passed ($total legs finished)"
      verdict=fail
    else
      echo "$fam: waiting ($done of $total legs finished, none green)"
      [ "$verdict" = fail ] || verdict=pending
    fi
  done <<< "$families"
  while IFS= read -r job; do
    [ -n "$job" ] || continue
    legs="$(awk -F'	' -v j="$job" '$1 == j' <<< "$tsv")"
    if awk -F'	' '$3 == "success"' <<< "$legs" | grep -q .; then
      echo "$job: passed (required)"
    elif awk -F'	' '$2 == "completed"' <<< "$legs" | grep -q .; then
      echo "::error::$job: required job did not succeed"
      verdict=fail
    else
      echo "$job: waiting (required)"
      [ "$verdict" = fail ] || verdict=pending
    fi
  done <<< "$required"
}

while :; do
  judge
  case "$verdict" in
    pass) echo "Every OS-specific family has a green leg."; exit 0 ;;
    fail) exit 1 ;;
  esac
  if [ -n "${JOBS_FILE:-}" ]; then exit 2; fi
  if [ "$SECONDS" -ge "$deadline" ]; then
    echo "::error::the OS-specific families still had no green leg at the deadline"
    exit 1
  fi
  sleep "$poll"
done

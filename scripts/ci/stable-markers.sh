#!/usr/bin/env bash
# Per-platform stability markers for `experimental`. Run by experimental.yml's `stable-markers` job
# after a push to experimental, with the verdicts of the release pull request's CI run in PASSED. For each OS (windows, linux,
# macos) whose legs ALL passed for this commit, it moves the lightweight tag `experimental-stable-<os>`
# to the commit (PATCH with force, POST when missing), but only forward: never to a commit that is
# not a descendant of the one the tag holds; an OS that failed or did not run keeps its tag
# on the last commit that passed. A table of passed, failed or not run, with each tag's commit, goes
# to the run summary. Nothing moves when an OS-independent job (docs, web, lint, ...) failed.
#
# An OS's legs are the jobs whose name carries a platform word: `windows`, `ubuntu` or `linux`,
# `macos` (`rust (macos-latest)`, `presence-e2e / ... (linux)`); the other jobs are OS-independent.
# An OS with a leg still running is `not finished` and does not move. Needs gh for the API only.
#
# The `CI gate` job is left out too: it fails when any OS fails, which must not hold back the other OSes.
#
# Env: REPO, RUN_ID, SHA, GH_TOKEN, SELF (this job's own name, left out), SUMMARY (a file; default
#      $GITHUB_STEP_SUMMARY), LINUX_JOB (optional: the exact name of a Linux-only job whose name has no
#      platform word, e.g. Imperium-Cloud's `Rust (fmt, clippy, test)`). Test hooks: COMPARE_FILE ("old-sha status" lines), JOBS_FILE (tab separated "name status conclusion" lines
#      instead of the API), TAGS_FILE ("os sha" lines for the current tags) and DRY_RUN=1 (print the
#      moves instead of calling the API). PASSED (optional, may be empty): the OSes that passed, space
#      separated; the run's jobs are then not read.
set -euo pipefail

summary="${SUMMARY:-${GITHUB_STEP_SUMMARY:-/dev/stdout}}"
sha="${SHA:?}"
self="${SELF:-stable-markers}"

jobs_tsv() {
  # The publication's own verdict (ci-os-status.sh), when given, decides alone.
  if [ -n "${PASSED+given}" ]; then
    local os
    for os in $PASSED; do printf '%s (verdict)\tcompleted\tsuccess\n' "$os"; done
  elif [ -n "${JOBS_FILE:-}" ]; then
    cat "$JOBS_FILE"
  else
    gh api --paginate "repos/${REPO:?}/actions/runs/${RUN_ID:?}/jobs?per_page=100&filter=latest" \
      --jq '.jobs[] | [.name, .status, (.conclusion // "")] | @tsv'
  fi
}

tag_sha() {
  if [ -n "${TAGS_FILE:-}" ]; then
    awk -v o="$1" '$1 == o { print $2 }' "$TAGS_FILE"
  else
    gh api "repos/$REPO/git/ref/tags/experimental-stable-$1" --jq '.object.sha' 2> /dev/null || true
  fi
}

# A marker only moves forward: the commit it holds must be an ancestor of this one (the compare API
# says `ahead`, or `identical`), so rerunning an old run cannot move it back. Test hook: COMPARE_FILE
# holds "old-sha status" lines (a sha it does not list is `ahead`).
compare_status() {
  if [ -n "${COMPARE_FILE:-}" ]; then
    awk -v o="$1" '$1 == o { print $2; f = 1 } END { if (!f) print "ahead" }' "$COMPARE_FILE"
  else
    gh api "repos/$REPO/compare/$1...$sha" --jq '.status' 2> /dev/null || echo error
  fi
}

# move_tag OS: returns 0 moved, 1 refused by the API, 2 kept (the marker is already ahead of, or
# diverged from, this commit).
move_tag() {
  local os="$1" ref="tags/experimental-stable-$1" cur status
  cur="$(tag_sha "$os")"
  if [ -n "$cur" ]; then
    status="$(compare_status "$cur")"
    case "$status" in ahead | identical) ;; *) return 2 ;; esac
  fi
  if [ -n "${DRY_RUN:-}" ]; then
    echo "would move experimental-stable-$os to $sha"
  elif [ -n "$(tag_sha "$os")" ]; then
    gh api -X PATCH "repos/$REPO/git/refs/$ref" -f "sha=$sha" -F force=true > /dev/null
  else
    gh api -X POST "repos/$REPO/git/refs" -f "ref=refs/$ref" -f "sha=$sha" > /dev/null
  fi
}

tsv="$(jobs_tsv | awk -F'\t' -v self="$self" '$1 != self && $1 != "CI gate"')"

# os-of NAME: windows, linux, macos, or empty for an OS-independent job.
os_of() {
  case "$(tr 'A-Z' 'a-z' <<< "$1")" in
    *windows*) echo windows ;;
    *macos*) echo macos ;;
    *ubuntu* | *linux*) echo linux ;;
    *) if [ -n "${LINUX_JOB:-}" ] && [ "$1" = "$LINUX_JOB" ]; then echo linux; fi ;;
  esac
}

declare -A pass fail run pend
for os in windows linux macos; do pass[$os]=0 fail[$os]=0 run[$os]=0 pend[$os]=0; done
blocked=''
while IFS=$'\t' read -r name status conclusion; do
  [ -n "$name" ] || continue
  os="$(os_of "$name")"
  if [ -n "$os" ]; then
    if [ "$status" != completed ]; then pend[$os]=$((pend[$os] + 1)); continue; fi
    case "$conclusion" in
      success) pass[$os]=$((pass[$os] + 1)) ;;
      skipped) ;;
      *) fail[$os]=$((fail[$os] + 1)) ;;
    esac
    # a skipped leg ran nothing; it is neither a pass nor a failure
    [ "$conclusion" = skipped ] || run[$os]=$((run[$os] + 1))
  elif [ "$status" = completed ]; then
    case "$conclusion" in success | skipped) ;; *) blocked+="$name ($conclusion); " ;; esac
  else
    blocked+="$name ($status); "
  fi
done <<< "$tsv"

{
  echo "### Experimental stability markers"
  echo
  echo "Commit \`${sha:0:12}\`."
  [ -z "$blocked" ] || echo "No marker moved: OS-independent job(s) did not pass: $blocked"
  echo
  echo "| Platform | This commit | Legs passed | Legs failed | Marker \`experimental-stable-<os>\` is at |"
  echo "| --- | --- | --- | --- | --- |"
} >> "$summary"

for os in windows linux macos; do
  if [ "${pend[$os]}" -gt 0 ]; then state="not finished"
  elif [ "${run[$os]}" -eq 0 ]; then state="not run"
  elif [ "${fail[$os]}" -gt 0 ]; then state="failed"
  else state="passed"; fi
  moved=''
  if [ "$state" = passed ] && [ -z "$blocked" ]; then
    rc=0
    move_tag "$os" || rc=$?
    case "$rc" in
      0) moved=yes ;;
      2) moved=kept ;;
      *) echo "::error::could not move experimental-stable-$os (a tag ruleset may block it)"; moved=blocked ;;
    esac
  fi
  at="$(tag_sha "$os")"
  [ "$moved" = yes ] && at="$sha"
  case "$moved" in
    yes) at="\`${at:0:12}\` (moved here)" ;;
    blocked) at="\`${at:0:12}\` (move refused: check the tag rules)" ;;
    kept) at="\`${at:0:12}\` (kept: not older than this commit)" ;;
    *) if [ -n "$at" ]; then at="\`${at:0:12}\`"; else at="no marker yet"; fi ;;
  esac
  echo "| $os | $state | ${pass[$os]} | ${fail[$os]} | $at |" >> "$summary"
done

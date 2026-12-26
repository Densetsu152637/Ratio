#!/usr/bin/env bash
# Wait until the CI that tested a published commit decides one OS, and report it:
# ci-os-status.sh <sha> <os>. <sha> is a commit on RELEASE_BASE (`experimental`, the default, or
# `main`); no CI runs on the push itself. The proof is the pull request that brought it in: exactly
# one merged pull request of this repository with that base, this merge commit and a head of
# `release/*` (into experimental) or `experimental` (into main); the commit's tree equal to that
# head's, so what was tested is what is published; and the latest pull_request run of ci.yml on the
# head. Anything else is no proof: the script fails. Reads through the GitHub API (actions, pull requests: read).
# Inputs, so that another repository can use it unchanged: GITHUB_REPOSITORY, RELEASE_BASE,
# RELEASE_HEAD (extended regex the head branch must match; default ^release/, or ^experimental$
# into main) and CI_WORKFLOW (default .github/workflows/ci.yml), checked out here.
# Uses ci-os-verdict.sh with this checkout's ci.yml job list (ci-expected-jobs.sh). The OS is
# decided as soon as its own jobs and the shared ones have finished, without waiting for the other
# OSes. Polls every CI_POLL_SECONDS (60) for at most CI_WAIT_MINUTES (150); an OS still undecided
# then counts as not passed. GitHub may list a just-merged pull request late: asks 3 times,
# PULL_RETRY_SECONDS (20) apart.
# Writes `passed=true` or `passed=false`, and `run_id=` of a found run, to $GITHUB_OUTPUT and a line
# to the step summary.
set -euo pipefail

sha="$1" os="$2"
repo="${GITHUB_REPOSITORY:?}"
base="${RELEASE_BASE:-experimental}"
here="$(cd "$(dirname "$0")" && pwd)"
wait_minutes="${CI_WAIT_MINUTES:-150}"
interval="${CI_POLL_SECONDS:-60}"
deadline=$(($(date +%s) + wait_minutes * 60))
out="${GITHUB_OUTPUT:-/dev/stdout}"
summary="${GITHUB_STEP_SUMMARY:-/dev/null}"

case "$os" in
  linux | windows | macos) ;;
  *) echo "::error::unknown OS '$os'" >&2; exit 1 ;;
esac
if ! [[ "$sha" =~ ^[0-9a-f]{40}$ ]]; then
  echo "::error::Invalid commit SHA" >&2
  exit 1
fi
workflow="${CI_WORKFLOW:-.github/workflows/ci.yml}"
default_head='^release/'
[ "$base" != main ] || default_head='^experimental$'
head_pattern="${RELEASE_HEAD:-$default_head}"
advice="Publish through a pull request into $base from a branch matching $head_pattern, up to date with it, with its CI run finished."
expected="$(bash "$here/ci-expected-jobs.sh" "$workflow" | jq -R . | jq -s .)"

no_proof() { # no_proof <reason>: nothing proves this commit, so the run fails
  echo "::error::Nothing is published: $1. $advice" >&2
  echo "- **Nothing is published**: $1. $advice" >> "$summary"
  exit 1
}

tree() { gh api "repos/$repo/git/commits/$1" | jq -r .tree.sha; }

for attempt in 1 2 3; do
  merged="$(gh api "repos/$repo/commits/$sha/pulls?per_page=100" |
    jq -c --arg sha "$sha" --arg base "$base" --arg repo "$repo" '
      [.[] | select(.merged_at != null and .merge_commit_sha == $sha and .base.ref == $base
        and .base.repo.full_name == $repo)]')"
  [ "$(jq length <<< "$merged")" = 0 ] && [ "$attempt" != 3 ] || break
  sleep "${PULL_RETRY_SECONDS:-20}"
done
[ "$(jq length <<< "$merged")" = 1 ] ||
  no_proof "no single merged pull request into $base made commit $sha (a direct push publishes nothing)"
head_repo="$(jq -r '.[0].head.repo.full_name // ""' <<< "$merged")"
branch="$(jq -r '.[0].head.ref' <<< "$merged")"
head="$(jq -r '.[0].head.sha' <<< "$merged")"
number="$(jq -r '.[0].number' <<< "$merged")"
[ "$head_repo" = "$repo" ] || no_proof "pull request #$number comes from a fork"
[[ "$branch" =~ $head_pattern ]] || no_proof "pull request #$number comes from '$branch'"
[ "$(tree "$sha")" = "$(tree "$head")" ] ||
  no_proof "commit $sha differs from the head of pull request #$number, so it was not tested"
# A run does not say which base it ran for. The same head in a pull request into another base
# could supply a lighter run, so it proves nothing.
others="$(gh api "repos/$repo/pulls?state=all&head=${repo%%/*}:$branch&per_page=100" |
  jq --arg head "$head" --arg base "$base" '[.[] | select(.head.sha == $head and .base.ref != $base)] | length')"
[ "$others" = 0 ] || no_proof "the head of pull request #$number is also in a pull request into another base"

find_run() {
  gh api "repos/$repo/actions/workflows/${workflow##*/}/runs?head_sha=$head&event=pull_request&per_page=100" |
    jq --arg sha "$head" --arg branch "$branch" --arg repo "$repo" --arg workflow "$workflow" '
    [.workflow_runs[] | select(.head_sha == $sha and .head_branch == $branch and .event == "pull_request"
      and .head_repository.full_name == $repo
      and ((.path // "") | split("@")[0]) == $workflow)]
    | max_by(.id) | if . == null then null else {id, status, html_url} end'
}

while :; do
  run="$(find_run)"
  [ "$run" != null ] || no_proof "pull request #$number has no CI run on its final head"
  id="$(jq -r .id <<< "$run")"
  jobs="$(gh api --paginate "repos/$repo/actions/runs/$id/jobs?filter=latest&per_page=100" \
    --jq '.jobs[] | {name, status, conclusion}' | jq -s .)"
  line="$(jq -n --argjson run "$run" --argjson jobs "$jobs" --argjson expected "$expected" \
    '{run: $run, jobs: $jobs, expected: $expected}' | bash "$here/ci-os-verdict.sh" | grep "^$os ")"
  read -r _ verdict reason <<< "$line"
  if [ "$verdict" != wait ]; then break; fi
  if [ "$(date +%s)" -ge "$deadline" ]; then
    verdict=fail reason="CI did not decide $os within $wait_minutes minutes"
    break
  fi
  echo "Waiting for CI's $os jobs on pull request #$number"
  sleep "$interval"
done

url="$(jq -r .html_url <<< "$run")"
echo "run_id=$id" >> "$out"
if [ "$verdict" = pass ]; then
  echo "passed=true" >> "$out"
  echo "- $os: CI passed ($url); published once its bundles are built" >> "$summary"
else
  echo "passed=false" >> "$out"
  echo "::warning::$os is not published for this build: CI did not pass ($reason). Its installs stay on their last good build."
  echo "- $os: **not published**, CI did not pass: $reason ($url). Its installs stay on their last good build." >> "$summary"
fi

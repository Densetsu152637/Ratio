#!/usr/bin/env bash
# Wait until the CI that tested a published commit decides one OS, and report it:
# ci-os-status.sh <sha> <os>. <sha> is a commit on RELEASE_BASE (`experimental`, the default, or
# `main`); no CI runs on the push itself. The proof is the pull request that brought it in: exactly
# one merged pull request of this repository with that base, this merge commit and a head of
# `release/*` (into experimental) or `experimental` (into main); the commit's tree equal to that
# head's, so what was tested is what is published; and the latest pull_request run of ci.yml on the
# head. Direct promotion into main instead requires one trusted main workflow_dispatch run for the
# exact tuple and both full OS jobs; reruns use that same run ID's latest attempt.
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
promotion_jobs_pass() { # promotion_jobs_pass <run id> <exact proof name>
  local id="$1" proof="$2" jobs
  jobs="$(gh api --paginate "repos/$repo/actions/runs/$id/jobs?filter=latest&per_page=100" \
    --jq '.jobs[] | {name, status, conclusion}' | jq -s .)"
  jq -e --arg proof "$proof" '
    def exactly_success($name): ([.[] | select(.name == $name)] | length) == 1
      and ([.[] | select(.name == $name)][0] | .status == "completed" and .conclusion == "success");
    def exactly_skipped($name): ([.[] | select(.name == $name)] | length) == 1
      and ([.[] | select(.name == $name)][0] | .status == "completed" and .conclusion == "skipped");
    (exactly_success("changes") and exactly_success("rust (ubuntu-latest)")
      and exactly_success("rust (windows-latest)") and exactly_success("conformance")
      and exactly_success("msrv") and exactly_success("docs") and exactly_success("license")
      and exactly_success("workflows") and exactly_success("CI gate") and exactly_success($proof)
      and exactly_skipped("quick") and exactly_skipped("quick (windows)"))' <<< "$jobs" >/dev/null
}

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
promotion_candidate=false
if [ "$base" = main ] && [ "$branch" = experimental ]; then
  promotion_candidate=true
else
  [[ "$branch" =~ $head_pattern ]] || no_proof "pull request #$number comes from '$branch'"
fi
[ "$(tree "$sha")" = "$(tree "$head")" ] ||
  no_proof "commit $sha differs from the head of pull request #$number, so it was not tested"
# A run does not say which base it ran for. The same head in a pull request into another base
# could supply a lighter run, so it proves nothing.
others="$(gh api "repos/$repo/pulls?state=all&head=${repo%%/*}:$branch&per_page=100" |
  jq --arg head "$head" --arg base "$base" '[.[] | select(.head.sha == $head and .base.ref != $base)] | length')"
[ "$others" = 0 ] || no_proof "the head of pull request #$number is also in a pull request into another base"

# This is a distinct proof contract from release/* -> experimental. The merged commit's parent
# and tree reconstruct the immutable tuple that the trusted main workflow_dispatch tested.
if [ "$promotion_candidate" = true ]; then
  commit="$(gh api "repos/$repo/git/commits/$sha")"
  promotion_base="$(jq -r '.parents[0].sha // empty' <<< "$commit")"
  promotion_tree="$(jq -r '.tree.sha // empty' <<< "$commit")"
  [ -n "$promotion_base" ] && [ -n "$promotion_tree" ] || no_proof "promotion merge commit has no parent or tree"
  [ "$(jq -r '.parents[1].sha // empty' <<< "$commit")" = "$head" ] ||
    no_proof "promotion merge commit does not contain PR #$number head as its second parent"
  [ "$promotion_tree" = "$(tree "$head")" ] || no_proof "promotion merge tree differs from PR #$number head"
  if ! run_pages="$(gh api --paginate --slurp \
    "repos/$repo/actions/workflows/${workflow##*/}/runs?head_sha=$promotion_base&event=workflow_dispatch&branch=main&per_page=100")"; then
    no_proof "could not read every trusted promotion dispatch page"
  fi
  jq -e '
    . as $pages | ($pages | length > 0)
    and all($pages[]; (.total_count | type) == "number" and (.workflow_runs | type) == "array")
    and ([$pages[].total_count] | unique | length == 1)
    and ([$pages[].workflow_runs | length] | add == $pages[0].total_count)' <<< "$run_pages" >/dev/null ||
    no_proof "trusted promotion dispatch pagination was incomplete or malformed"
  runs="$(jq --arg base "$promotion_base" --arg workflow "$workflow" '
    [.[].workflow_runs[] | select(.head_sha == $base and .head_branch == "main"
      and .event == "workflow_dispatch" and ((.path // "") | split("@")[0]) == $workflow)]' <<< "$run_pages")"
  [ "$(jq length <<< "$runs")" = 1 ] || no_proof "promotion #$number has no unique trusted main workflow_dispatch run for base $promotion_base"
  run="$(jq '.[0]' <<< "$runs")"
  [ "$(jq -r .status <<< "$run")" = completed ] || no_proof "promotion proof run is not complete"
  [ "$(jq -r '.run_attempt // 0' <<< "$run")" -gt 0 ] || no_proof "promotion proof run has no current attempt identity"
  id="$(jq -r .id <<< "$run")"
  title="$(jq -r '.display_title // empty' <<< "$run")"
  prefix="promotion proof pr=$number head=$head merge="
  suffix=" base=$promotion_base tree=$promotion_tree"
  case "$title" in
    "$prefix"*"$suffix") promotion_merge_sha="${title#"$prefix"}"; promotion_merge_sha="${promotion_merge_sha%"$suffix"}" ;;
    *) no_proof "promotion run title does not bind PR #$number, head, base and tree" ;;
  esac
  [[ "$promotion_merge_sha" =~ ^[0-9a-f]{40}$ ]] || no_proof "promotion run title has an invalid candidate merge SHA"
  candidate="$(gh api "repos/$repo/git/commits/$promotion_merge_sha")"
  [ "$(jq -r '.tree.sha // empty' <<< "$candidate")" = "$promotion_tree" ] ||
    no_proof "the tested synthetic merge SHA has a different tree"
  jq -e --arg base "$promotion_base" --arg head "$head" \
    '([.parents[].sha] | sort) == ([$base, $head] | sort)' <<< "$candidate" >/dev/null ||
    no_proof "the tested synthetic merge SHA has different parents"
  proof="$prefix$promotion_merge_sha$suffix"
  promotion_jobs_pass "$id" "$proof" || no_proof "promotion run $id lacks successful exact-tuple proof and Linux/Windows full jobs"
  echo "run_id=$id" >> "$out"
  echo "passed=true" >> "$out"
  echo "- $os: exact promotion proof passed (run $id); published once its bundles are built" >> "$summary"
  exit 0
fi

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

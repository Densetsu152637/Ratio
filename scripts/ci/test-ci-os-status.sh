#!/usr/bin/env bash
# Exercise ci-os-status.sh: the merged release pull request whose CI run proves a published commit.
set -euo pipefail
cd "$(dirname "$0")/../.."
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
export PATH="$work:$PATH" FIXTURES="$work"
export GITHUB_REPOSITORY=owner/repo CI_WAIT_MINUTES=1 CI_POLL_SECONDS=0 PULL_RETRY_SECONDS=0
export GITHUB_OUTPUT=/dev/stdout GITHUB_STEP_SUMMARY=/dev/null
sha=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa
head=bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb

cat > "$work/gh" <<'STUB'
#!/usr/bin/env bash
set -euo pipefail
[[ "$1" == api ]] || exit 2
shift
filter=''
if [[ "$1" == --paginate && "${2:-}" == --slurp ]]; then shift 2
elif [[ "$1" == --paginate ]]; then shift; filter="$3"
fi
case "$1" in
  repos/owner/repo/commits/*/pulls*) cat "$FIXTURES/merged.json" ;;
  repos/owner/repo/git/commits/*) jq --arg s "${1##*/}" 'if (.[$s] | type) == "object" then .[$s] else {tree: {sha: .[$s]}} end' "$FIXTURES/trees.json" ;;
  repos/owner/repo/pulls\?*) cat "$FIXTURES/heads.json" ;;
  repos/owner/repo/actions/workflows/ci.yml/runs\?head_sha=*\&event=pull_request*) cat "$FIXTURES/runs.json" ;;
  repos/owner/repo/actions/workflows/ci.yml/runs\?head_sha=*\&event=workflow_dispatch*) cat "$FIXTURES/promotion-runs.json" ;;
  repos/owner/repo/actions/runs/*/jobs*)
    id="${1%/jobs*}" id="${1#*/runs/}"
    file="$FIXTURES/jobs-${id%%/*}.json"
    jq -c "$filter" "$file"
    # A run still going finishes before the next poll.
    if [ -f "$file.next" ]; then
      mv "$file.next" "$file"
      jq '.workflow_runs[].status = "completed"' "$FIXTURES/runs.json" > "$FIXTURES/t" && mv "$FIXTURES/t" "$FIXTURES/runs.json"
    fi ;;
  *) exit 2 ;;
esac
STUB
chmod +x "$work/gh"

jobs() { # jobs <linux conclusion> <windows conclusion>; `running` is not finished
  jq -n --arg l "$1" --arg w "$2" --arg all "$(bash scripts/ci/ci-expected-jobs.sh)" '
    def job($n; $c): if $c == "running" then {name: $n, status: "in_progress", conclusion: null}
      else {name: $n, status: "completed", conclusion: $c} end;
    {jobs: ([$all | split("\n")[] | select(. != "" and . != "rust") | job(.; "success")]
      + [job("rust (ubuntu-22.04)"; $l), job("rust (windows-latest)"; $w)])}' 
}

reset() {
  jq -n --arg sha "$sha" --arg head "$head" '[{number: 7, merged_at: "2026-01-01T00:00:00Z",
    merge_commit_sha: $sha, base: {ref: "experimental", repo: {full_name: "owner/repo"}},
    head: {ref: "release/1.2.3", sha: $head, repo: {full_name: "owner/repo"}}}]' > "$work/merged.json"
  cp "$work/merged.json" "$work/heads.json"
  jq -n --arg sha "$sha" --arg head "$head" '{($sha): "t1", ($head): "t1"}' > "$work/trees.json"
  jq -n --arg head "$head" '{workflow_runs: [{id: 41, head_branch: "release/1.2.3",
    event: "pull_request", head_sha: $head, status: "completed", html_url: "u",
    path: ".github/workflows/ci.yml", head_repository: {full_name: "owner/repo"}}]}' > "$work/runs.json"
  jobs success success > "$work/jobs-41.json"
}

change() { jq "$2" "$work/$1" > "$work/t" && mv "$work/t" "$work/$1"; }

expect() { # expect <what> <linux> <windows>
  local what="$1" os want got
  for os in linux windows; do
    [ "$os" = linux ] && want="$2" || want="$3"
    cp "$work/jobs-41.json" "$work/keep"
    [ ! -f "$work/jobs-41.json.next" ] || cp "$work/jobs-41.json.next" "$work/keep.next"
    cp "$work/runs.json" "$work/keep.runs"
    got="$(bash scripts/ci/ci-os-status.sh "$sha" "$os" | sed -n 's/^passed=//p')"
    cp "$work/keep" "$work/jobs-41.json"
    cp "$work/keep.runs" "$work/runs.json"
    [ ! -f "$work/keep.next" ] || mv "$work/keep.next" "$work/jobs-41.json.next"
    if [[ "$got" != "$want" ]]; then
      printf 'FAIL %s (%s): expected %s, got %s\n' "$what" "$os" "$want" "$got" >&2
      exit 1
    fi
  done
  rm -f "$work/jobs-41.json.next"
}

expect_no_proof() { # the script itself fails, with one error sentence
  local out status=0
  out="$(bash scripts/ci/ci-os-status.sh "$sha" linux 2>&1)" || status=$?
  if [ "$status" = 0 ] || ! grep -q '^::error::' <<< "$out"; then
    printf 'FAIL %s: expected a red run, got status %s\n' "$1" "$status" >&2
    exit 1
  fi
}

reset; expect "green release pull request" true true
reset; change merged.json '[]'; expect_no_proof "direct push"
reset; change merged.json '.[0].head.repo.full_name = "other/repo"'; expect_no_proof "fork"
reset; change merged.json '.[0].head.ref = "fix/x"'; expect_no_proof "not a release branch"
reset; change merged.json '. + .'; expect_no_proof "two merged pull requests"
reset; change trees.json ".[\"$head\"] = \"t2\""; expect_no_proof "different tree"
reset; change heads.json '. + [.[0] | .base.ref = "release/9"]'; expect_no_proof "head shared with another base"
reset; change runs.json '.workflow_runs = []'; expect_no_proof "no run"
reset; change runs.json '.workflow_runs[0].event = "push"'; expect_no_proof "a push run proves nothing"
reset; jobs success failure > "$work/jobs-41.json"; expect "red on one OS" true false
# Each system on its own jobs: a red macOS holds up neither of the others (a waiting one is
# covered by the verdict tests of test-experimental-publish.sh).
reset; change jobs-41.json '.jobs += [{name: "rust (macos-latest)", status: "completed", conclusion: "failure"}]'
expect "macOS red" true true
# Merged early with a red job: once it is repeated and green, the same commit passes.
jobs success success > "$work/jobs-41.json"; expect "repeated job now green" true true
reset; change runs.json '.workflow_runs[0].status = "in_progress"'
jobs running running > "$work/jobs-41.json"; jobs success success > "$work/jobs-41.json.next"
expect "run still going, then green" true true
reset; change runs.json '.workflow_runs[0].run_attempt = 2'; expect "repeated attempt" true true
reset; change runs.json '.workflow_runs += [.workflow_runs[0] | .id = 42]'
jobs failure failure > "$work/jobs-42.json"; expect "the latest run decides" false false
reset
change merged.json '.[0].base.ref = "main" | .[0].head.ref = "experimental"'
cp "$work/merged.json" "$work/heads.json"
change runs.json '.workflow_runs[0].head_branch = "experimental"'
jq -n '[{total_count:0,workflow_runs:[]}]' > "$work/promotion-runs.json"
RELEASE_BASE=main expect_no_proof "a pull_request run is not promotion proof"

# Promotion-to-main is a separate proof contract: the merge commit binds the parent/base and
# candidate tree, while one trusted main workflow_dispatch run proves the exact tuple.
promotion_base=cccccccccccccccccccccccccccccccccccccccc
promotion_merge=eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee
promotion_tree=dddddddddddddddddddddddddddddddddddddddd
promotion_proof="promotion proof pr=7 head=$head merge=$promotion_merge base=$promotion_base tree=$promotion_tree"
promotion_jobs() {
  jq -n --arg proof "$promotion_proof" --arg linux "$1" --arg windows "$2" '
    def j($n;$c): {name:$n,status:"completed",conclusion:$c};
    {jobs:[j("changes";"success"),j("rust (ubuntu-latest)";$linux),j("rust (windows-latest)";$windows),
      j("conformance";"success"),j("msrv";"success"),j("docs";"success"),j("license";"success"),
      j("workflows";"success"),j("CI gate";"success"),j("quick";"skipped"),
      j("quick (windows)";"skipped"),j($proof;"success")]}'
}
promotion_setup() {
  reset
  change merged.json '.[0].base.ref = "main" | .[0].head.ref = "experimental"'
  cp "$work/merged.json" "$work/heads.json"
  jq --arg merge "$sha" --arg base "$promotion_base" --arg tree "$promotion_tree" --arg head "$head" \
    --arg candidate "$promotion_merge" \
    '.[$merge]={tree:{sha:$tree},parents:[{sha:$base},{sha:$head}]} | .[$candidate]={tree:{sha:$tree},parents:[{sha:$base},{sha:$head}]} | .[$head]=$tree | .[$base]="base-tree"' \
    "$work/trees.json" > "$work/t" && mv "$work/t" "$work/trees.json"
  jq -n --arg base "$promotion_base" --arg title "$promotion_proof" '{total_count:1,workflow_runs:[{id:91,run_attempt:1,head_sha:$base,head_branch:"main",
    event:"workflow_dispatch",status:"completed",display_title:$title,path:".github/workflows/ci.yml",html_url:"u",
    head_repository:{full_name:"owner/repo"}}]}' | jq -s . > "$work/promotion-runs.json"
  promotion_jobs success success > "$work/jobs-91.json"
}
promotion_setup; RELEASE_BASE=main expect "exact promotion tuple" true true
promotion_setup; change trees.json ".[\"$sha\"].parents[0].sha = \"eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee\""; RELEASE_BASE=main expect_no_proof "wrong promotion base"
promotion_setup; change trees.json ".[\"$head\"] = \"ffffffffffffffffffffffffffffffffffffffff\""; RELEASE_BASE=main expect_no_proof "wrong candidate tree"
promotion_setup; change merged.json ".[0].head.sha = \"ffffffffffffffffffffffffffffffffffffffff\""; cp "$work/merged.json" "$work/heads.json"; RELEASE_BASE=main expect_no_proof "wrong promotion head"
promotion_setup; change promotion-runs.json '.[0].workflow_runs[0].head_sha = "ffffffffffffffffffffffffffffffffffffffff"'; RELEASE_BASE=main expect_no_proof "wrong workflow run base"
promotion_setup; change promotion-runs.json '.[0].workflow_runs[0].path = ".github/workflows/other.yml"'; RELEASE_BASE=main expect_no_proof "wrong trusted workflow"
promotion_setup; change promotion-runs.json '.[0].workflow_runs[0].event = "pull_request"'; RELEASE_BASE=main expect_no_proof "wrong workflow event"
promotion_setup; change promotion-runs.json '.[0].workflow_runs[0].run_attempt = 2'; RELEASE_BASE=main expect "same run ID rerun attempt" true true
promotion_setup; change promotion-runs.json '.[0].workflow_runs[0].display_title |= sub("merge=[0-9a-f]+"; "merge=ffffffffffffffffffffffffffffffffffffffff")'; RELEASE_BASE=main expect_no_proof "candidate merge SHA must be exact"
promotion_setup; change promotion-runs.json '.[0] as $p | [($p | .workflow_runs[0].id = 90 | .workflow_runs[0].conclusion = "cancelled"), ($p | .workflow_runs[0].id = 92 | .workflow_runs[0].conclusion = "success")] | map(.total_count = 2)'; cp "$work/jobs-91.json" "$work/jobs-92.json"; RELEASE_BASE=main expect_no_proof "early-cancelled dispatch plus later duplicate is ambiguous"
promotion_setup; change promotion-runs.json '.[0].total_count = 2'; RELEASE_BASE=main expect_no_proof "incomplete dispatch pagination"
promotion_setup; change jobs-91.json '.jobs[-1].name = "promotion proof pr=8"'; RELEASE_BASE=main expect_no_proof "wrong proof tuple"
promotion_setup; change jobs-91.json '.jobs[-1].conclusion = "failure"'; RELEASE_BASE=main expect_no_proof "failed current promotion attempt"
promotion_setup; change jobs-91.json '.jobs |= map(select(.name != "rust (ubuntu-latest)"))'; RELEASE_BASE=main expect_no_proof "missing Linux job"
promotion_setup; promotion_jobs failure success > "$work/jobs-91.json"; RELEASE_BASE=main expect_no_proof "failed Linux job"
promotion_setup; change jobs-91.json '.jobs |= map(select(.name != "rust (windows-latest)"))'; RELEASE_BASE=main expect_no_proof "missing Windows job"
promotion_setup; promotion_jobs success failure > "$work/jobs-91.json"; RELEASE_BASE=main expect_no_proof "failed Windows job"

# The job list of a real release pull request's run (0.10.0, #153), with the node lane skipped.
verdict() { # verdict <jq change to the list>
  jq "$1" scripts/ci/fixtures/release-run-jobs.json |
    jq -c --arg all "$(bash scripts/ci/ci-expected-jobs.sh)" \
      '{run: {status: "completed"}, jobs: ., expected: ($all | split("\n"))}' |
    bash scripts/ci/ci-os-verdict.sh | awk '{print $1 "=" $2}' | tr '\n' ' '
}
check() { # check <what> <jq change> <verdicts>
  local got
  got="$(verdict "$2")"
  if [ "$got" != "$3 " ]; then
    echo "FAIL $1: expected $3, got $got" >&2
    exit 1
  fi
  echo "ok: $1: $got"
}
none='linux=fail windows=fail macos=fail'
check "release run 0.10.0" . 'linux=pass windows=pass macos=pass'
check "paused macOS has no passing evidence" 'map(select(.name != "rust (macos-latest)"))' 'linux=pass windows=pass macos=fail'
check "a failed Windows job" '(.[] | select(.name == "rust (windows-latest)")).conclusion = "failure"' 'linux=pass windows=fail macos=pass'
check "a failed shared job" '(.[] | select(.name == "conformance")).conclusion = "failure"' "$none"
check "another skipped job still fails" '(.[] | select(.name == "msrv")).conclusion = "skipped"' "$none"


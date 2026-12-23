#!/usr/bin/env bash
# The canonical per-OS CI rule: ci-os-verdict.sh < state.json
# state.json is {"run": {"status"} | null, "jobs": [{"name", "status", "conclusion"}, ...],
# "expected": [display names] (optional)}: the CI workflow run of the commit's push, its jobs
# (latest attempt) from the GitHub API, and ci.yml's job names (ci-expected-jobs.sh).
# Prints one line per OS family: `<family> pass`, `<family> wait` or `<family> fail <reason>`.
# The experimental workflow publishes an OS only on `pass`; the stable markers
# (`experimental-stable-<os>`) are meant to apply this same rule.
#
# Classification. A job belongs to the family its name names: `windows` -> windows, `macos` ->
# macos, `ubuntu` or `linux` -> linux (ci.yml's matrix legs carry the runner in their names, for
# example `rust (windows-latest)`). A job that names no OS (docs, web, deny, ...) is shared: it
# counts for every family, so a commit that fails a platform-neutral check publishes nowhere.
# Aggregates are left out: every `CI gate*` job (it fails whenever any job fails, which would
# make every family all-or-nothing) and `stable-markers` (it reports, it is not a check).
#
# Verdict. A job is fine only when it finished as success: a skipped suite proved nothing. A family
# fails as soon as one of its jobs or a shared job finished any other way (skipped, neutral,
# failure, cancelled, timed out, ...). It passes only with at least one successful job of its own,
# every one of its jobs and the shared ones successful, and no more that can appear: either the run
# has finished (then no job in `expected` may be missing), or every job in `expected` has been
# created (each of ci.yml's jobs needs only `detect`, so once they all exist none is still to
# come), so a slow macOS leg does not hold back Windows or Linux. That holds while no job,
# including those of a called workflow such as presence-e2e.yml, needs another job
# (test-experimental-publish.sh checks it); an `expected` list that is empty or lacks `detect`
# allows no early pass.
set -euo pipefail

jq -r '
  def family:
    (.name | ascii_downcase) as $n
    | if $n | test("windows") then "windows"
      elif $n | test("macos") then "macos"
      elif $n | test("ubuntu|linux") then "linux"
      else "shared" end;
  def aggregate: .name | test("^(ci gate|stable[- ]markers)"; "i");
  # Jobs of the release-branch lane: skipped by design on every release pull request.
  def node_lane: .name == "quick" or .name == "quick (windows)";
  def ok: .conclusion == "success";
  # Whether job name $n is an instance of ci.yml job display name $d.
  def instance($n; $d):
    $n == $d or ($n | startswith($d + " (")) or ($n | startswith($d + " / "))
    or (($d | contains("${{")) and ($n | startswith($d | split("${{")[0])));
  . as $state
  | [$state.jobs[] | select(aggregate or node_lane | not) | . + {family: family}] as $jobs
  | ([($state.expected // [])[] | select({name: .} | aggregate or node_lane | not)]) as $expected
  # Fails closed: a list without `detect` (ci.yml not parsed, or restructured) never allows an
  # early pass, so the family waits for the whole run.
  | ($state.expected != null and ($expected | index("detect")) != null
      and all($expected[]; . as $d | any($state.jobs[]; instance(.name; $d)))) as $created
  | ["linux", "windows", "macos"][]
  | . as $os
  | [$jobs[] | select(.family == $os or .family == "shared")] as $mine
  | [$mine[] | select(.status == "completed" and (ok | not))] as $bad
  | [$expected[] | . as $d | select(any($state.jobs[]; instance(.name; $d)) | not)] as $missing
  | any($mine[]; .family == $os) as $own
  | "\($os) fail no job of its own succeeded" as $none
  | if $state.run == null then "\($os) wait"
    elif ($bad | length) > 0 then
      "\($os) fail " + ([$bad[] | "\(.name)=\(.conclusion)"] | join(", "))
    elif any($mine[]; .status != "completed") then "\($os) wait"
    elif $state.run.status == "completed" then
      if ($missing | length) > 0 then "\($os) fail missing " + ($missing | join(", "))
      elif $own then "\($os) pass" else $none end
    elif $created then (if $own then "\($os) pass" else $none end)
    else "\($os) wait" end
'

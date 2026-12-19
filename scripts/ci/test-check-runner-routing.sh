#!/usr/bin/env bash
# Tests check-runner-routing.py: the real workflows pass, allowed forms pass, and every bypass
# tried against it (weakened guards, labels in the fallback, inner `||`, quoted `#`, default
# labels, computed labels, matrices, env, .yaml files) fails.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
root="$here/../.."
check="$here/check-runner-routing.py"
dir="$(mktemp -d)"
trap 'rm -rf "$dir"' EXIT

python3 "$check" "$root"/.github/workflows/*.y*ml > /dev/null
echo "ok: the real workflows pass"

owner="github.event_name == 'pull_request' && github.event.pull_request.head.repo.full_name == github.repository && github.event.pull_request.user.login == 'Densetsu152637'"
guard="($owner && vars.IMPERIUM_LOCAL_RUNNERS == 'on')"
local_json="fromJSON('[\"imperium-local\"]')"

# write FILE RUNS-ON [EXTRA JOB LINES...]: one job whose runs-on is the second argument, as YAML.
write() {
  local file="$1" runs_on="$2"
  shift 2
  { printf 'jobs:\n  a:\n    runs-on: %s\n' "$runs_on"; printf '%s\n' "$@"; printf '    steps: []\n'; } > "$file"
}
expect_ok() { # what runs-on [extra lines]
  local what="$1"
  shift
  write "$dir/w.yml" "$@"
  python3 "$check" "$dir/w.yml" > /dev/null || { echo "FAILED: $what was rejected" >&2; exit 1; }
  echo "ok: $what passes"
}
expect_fail() { # what runs-on [extra lines]
  local what="$1"
  shift
  write "$dir/w.yml" "$@"
  if python3 "$check" "$dir/w.yml" > /dev/null 2>&1; then
    echo "FAILED: $what was not caught" >&2
    exit 1
  fi
  echo "ok: $what is caught"
}

matrix_hosted=("    strategy:" "      matrix:" "        os: [ubuntu-latest, macos-latest]")
matrix_local=("    strategy:" "      matrix:" "        os: [ubuntu-latest, windows-latest]" "        include:"
  "          - { os: ubuntu-latest, runner: ubuntu-latest }" "          - { os: windows-latest, runner: \"imperium-local\" }")

expect_ok "a hosted label" "ubuntu-latest"
expect_ok "a hosted arm label" "ubuntu-24.04-arm"
expect_ok "a hosted matrix" '${{ matrix.os }}' "${matrix_hosted[@]}"
expect_ok "the guarded form" "\${{ $guard && $local_json || 'ubuntu-latest' }}"
expect_ok "the guarded form with a local matrix" "\${{ $guard && matrix.runner || matrix.os }}" "${matrix_local[@]}"

expect_fail "a missing owner check" "\${{ (github.event_name == 'pull_request' && vars.IMPERIUM_LOCAL_RUNNERS == 'on') && $local_json || 'ubuntu-latest' }}"
expect_fail "a missing user check" "\${{ (github.event_name == 'pull_request' && github.event.pull_request.head.repo.full_name == github.repository && vars.IMPERIUM_LOCAL_RUNNERS == 'on') && $local_json || 'ubuntu-latest' }}"
expect_fail "the opt-out form of the switch (it would route to a runner nothing serves by default)" "\${{ ($owner && vars.IMPERIUM_LOCAL_RUNNERS != 'off') && $local_json || 'ubuntu-latest' }}"
expect_fail "a switch compared to another value" "\${{ ($owner && vars.IMPERIUM_LOCAL_RUNNERS == 'yes') && $local_json || 'ubuntu-latest' }}"
expect_fail "a missing kill switch" "\${{ ($owner) && $local_json || 'ubuntu-latest' }}"
expect_fail "an extra alternative in the guard" "\${{ ($owner || github.event_name == 'push') && $local_json || 'ubuntu-latest' }}"
expect_fail "an unconditional local label" "imperium-local"
expect_fail "an unconditional self-hosted list" "[self-hosted, Linux]"
expect_fail "a label in the fallback branch" "\${{ $guard && 'ubuntu-latest' || $local_json }}"
expect_fail "an inner ||" "\${{ $guard && 'ubuntu-latest' || fromJSON('[\"self-hosted\"]') || 'ubuntu-latest' }}"
expect_fail "an unchecked fromJSON fallback" "\${{ $guard && $local_json || fromJSON(needs.pick.outputs.runner) }}"
expect_fail "a self-hosted label among the local ones" "\${{ $guard && fromJSON('[\"self-hosted\",\"imperium-local\"]') || 'ubuntu-latest' }}"
expect_fail "a default label (windows)" "[windows]"
expect_fail "a default label (Linux)" "[Linux, X64]"
expect_fail "a computed label" "\${{ format('{0}-hosted','self') }}"
expect_fail "a computed label in the local branch" "\${{ $guard && format('{0}-local','imperium') || 'ubuntu-latest' }}"
expect_fail "toJSON in runs-on" "\${{ toJSON(github.event_name) }}"
expect_fail "a variable in runs-on" "\${{ vars.RUNNER }}"
expect_fail "a job output in runs-on" "\${{ needs.pick.outputs.runner }}"
expect_fail "a list" "[ubuntu-latest]"
expect_fail "a self-hosted label in a matrix" '${{ matrix.os }}' "    strategy:" "      matrix:" "        os: [ubuntu-latest, self-hosted]"
expect_fail "a quoted # hiding a matrix label" '${{ matrix.os }}' "    strategy:" "      matrix:" "        os: [\"a #\", \"self-hosted\"]"
expect_fail "a local label in an unguarded matrix" '${{ matrix.os }}' "    strategy:" "      matrix:" "        os: [ubuntu-latest, \"imperium-local\"]"
expect_fail "a matrix include with a bad label" '${{ matrix.os }}' "${matrix_hosted[@]}" "        include:" "          - { os: self-hosted }"
expect_fail "a matrix value that is an expression" '${{ matrix.os }}' "    strategy:" "      matrix:" "        os: \${{ fromJSON(needs.pick.outputs.os) }}"
expect_fail "a self-hosted label in env" "ubuntu-latest" "    env:" "      R: self-hosted"
expect_fail "a local label in a reusable workflow input" "ubuntu-latest" "    with:" "      runner: imperium-local"

# A reusable workflow of another repository has a runs-on this guard cannot see.
printf 'jobs:
  a:
    uses: someone/else/.github/workflows/x.yml@main
' > "$dir/w.yml"
if python3 "$check" "$dir/w.yml" > /dev/null 2>&1; then
  echo "FAILED: a remote reusable workflow was not caught" >&2
  exit 1
fi
echo "ok: a remote reusable workflow is caught"
printf 'jobs:
  a:
    uses: ./.github/workflows/x.yml
' > "$dir/w.yml"
python3 "$check" "$dir/w.yml" > /dev/null || { echo "FAILED: a local reusable workflow was rejected" >&2; exit 1; }
echo "ok: a local reusable workflow passes"
# A duplicate key would make PyYAML keep the last one.
printf 'jobs:
  a:
    runs-on: %s
    runs-on: ubuntu-latest
    steps: []
' "\${{ $guard && $local_json || 'ubuntu-latest' }}" > "$dir/w.yml"
if python3 "$check" "$dir/w.yml" > /dev/null 2>&1; then
  echo "FAILED: a duplicate runs-on was not caught" >&2
  exit 1
fi
echo "ok: a duplicate runs-on is caught"
printf 'jobs:
  a:
    runs-on: ubuntu-latest
    env: {A: 1}
    env: {B: 2}
    steps: []
' > "$dir/w.yml"
if python3 "$check" "$dir/w.yml" > /dev/null 2>&1; then
  echo "FAILED: a duplicate key was not caught" >&2
  exit 1
fi
echo "ok: a duplicate key elsewhere is caught"

# The .yaml extension is scanned by the default glob.
mkdir -p "$dir/repo/.github/workflows"
printf 'jobs:\n  a:\n    runs-on: [self-hosted]\n    steps: []\n' > "$dir/repo/.github/workflows/bad.yaml"
if (cd "$dir/repo" && python3 "$check" > /dev/null 2>&1); then
  echo "FAILED: a .yaml workflow was not scanned" >&2
  exit 1
fi
echo "ok: a .yaml workflow is scanned"

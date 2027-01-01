#!/usr/bin/env python3
"""Validate and promote one tested experimental-to-main candidate."""

from __future__ import annotations

import json
import os
import re
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
from datetime import datetime, timezone

EXPERIMENTAL = "experimental"
MAIN = "main"
CI_FILE = "ci.yml"
CI_PATH = ".github/workflows/ci.yml"
PROOF_PREFIX = "promotion proof"
REQUIRED_JOBS = (
    "changes",
    "rust (ubuntu-latest)",
    "rust (windows-latest)",
    "conformance",
    "msrv",
    "docs",
    "license",
    "workflows",
    "CI gate",
)
SHA = re.compile(r"^[0-9a-f]{40}$")
MAX_WAIT_SECONDS = 7200


class PromotionError(RuntimeError):
    """A closed promotion guard; callers must leave the PR open."""


def require(condition: bool, message: str) -> None:
    if not condition:
        raise PromotionError(message)


def valid_sha(value: object) -> bool:
    return isinstance(value, str) and bool(SHA.fullmatch(value))


def dispatch_lower_bound(now: datetime) -> str:
    """Floor the run-list cutoff to GitHub's one-second timestamp precision."""
    return now.astimezone(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def same_repo(value: object, expected: str) -> bool:
    return isinstance(value, str) and value.casefold() == expected.casefold()


def proof_name(pr: int, head: str, merge: str, base: str, tree: str) -> str:
    return f"{PROOF_PREFIX} pr={pr} head={head} merge={merge} base={base} tree={tree}"


def run_title(inputs: dict[str, str]) -> str:
    """Bind a dispatch run's API-visible title to every candidate tuple field."""
    return proof_name(int(inputs["promotion_pr"]), inputs["promotion_head"],
                      inputs["promotion_merge_sha"], inputs["promotion_base"],
                      inputs["promotion_tree"])


def validate_candidate(pr: dict, repository: str, number: int, head: str, base: str) -> None:
    """Bind a live open promotion PR to the exact experimental and main tips."""
    require(pr.get("number") == number and pr.get("state") == "open" and not pr.get("draft") and not pr.get("merged"),
            "promotion pull request is missing, closed, merged or draft")
    require(same_repo(((pr.get("head") or {}).get("repo") or {}).get("full_name"), repository) and
            same_repo(((pr.get("base") or {}).get("repo") or {}).get("full_name"), repository),
            "promotion pull request must use branches in this repository")
    require((pr.get("head") or {}).get("ref") == EXPERIMENTAL and
            (pr.get("base") or {}).get("ref") == MAIN,
            "promotion pull request must be experimental to main")
    require((pr.get("head") or {}).get("sha") == head and (pr.get("base") or {}).get("sha") == base,
            "promotion pull request head or base drifted")
    require(pr.get("mergeable") is not False and valid_sha(pr.get("merge_commit_sha")),
            "GitHub has no current merge candidate")


def validate_live_source(live_pr: dict, repository: str, number: int, merge_sha: str, current_head: str) -> None:
    """Require live source identity and the exact current experimental merge tip."""
    require(live_pr.get("number") == number and live_pr.get("state") == "closed" and
            live_pr.get("merged") and live_pr.get("merged_at") and
            live_pr.get("merge_commit_sha") == merge_sha and
            same_repo(((live_pr.get("head") or {}).get("repo") or {}).get("full_name"), repository) and
            same_repo(((live_pr.get("base") or {}).get("repo") or {}).get("full_name"), repository) and
            (live_pr.get("base") or {}).get("ref") == EXPERIMENTAL,
            "live source pull request no longer matches the closed event")
    require(current_head == merge_sha, "experimental advanced past the merged source PR")


def one_candidate(candidates: list[dict]) -> dict | None:
    """Return the sole open promotion candidate or fail on ambiguity."""
    require(len(candidates) <= 1, "duplicate experimental-to-main pull requests")
    return candidates[0] if candidates else None


def one_dispatch_run(runs: list[dict]) -> dict | None:
    """Return the sole matching CI run or fail on duplicate dispatch evidence."""
    require(len(runs) <= 1, "multiple CI runs match this promotion dispatch")
    return runs[0] if runs else None


def validate_tree(expected: str, actual: str) -> None:
    """Require the synthetic merge candidate to have the exact submitted tree."""
    require(valid_sha(expected) and actual == expected, "promotion candidate tree mismatch")


def validate_latest_attempt(proved: dict, current: dict) -> None:
    """Require the proven attempt to remain the latest completed success."""
    require(current.get("run_attempt") == proved.get("run_attempt") and current.get("status") == "completed" and
            current.get("conclusion") == "success",
            "the successful CI attempt is no longer the latest completed attempt")


def prepared_candidate(api: "GitHub", number: int, head: str, base: str) -> dict:
    """Wait briefly for GitHub to materialize the exact merge candidate."""
    for _ in range(6):
        pr = api.pr(number)
        if (pr.get("state") == "open" and not pr.get("draft") and not pr.get("merged") and
                same_repo(((pr.get("head") or {}).get("repo") or {}).get("full_name"), api.repository) and
                same_repo(((pr.get("base") or {}).get("repo") or {}).get("full_name"), api.repository) and
                (pr.get("head") or {}).get("ref") == EXPERIMENTAL and
                (pr.get("base") or {}).get("ref") == MAIN and
                (pr.get("head") or {}).get("sha") == head and (pr.get("base") or {}).get("sha") == base and
                pr.get("mergeable") is True and valid_sha(pr.get("merge_commit_sha"))):
            return pr
        time.sleep(5)
    raise PromotionError("GitHub did not prepare the exact merge candidate")


def validate_jobs(jobs: list[dict], inputs: dict) -> None:
    """Require each enabled full-suite job and one exact declarative proof job."""
    expected = proof_name(int(inputs["promotion_pr"]), inputs["promotion_head"],
                          inputs["promotion_merge_sha"], inputs["promotion_base"], inputs["promotion_tree"])
    for name in (*REQUIRED_JOBS, expected):
        matches = [job for job in jobs if job.get("name") == name]
        require(len(matches) == 1, f"expected one proof job {name!r}, found {len(matches)}")
        require(matches[0].get("status") == "completed" and matches[0].get("conclusion") == "success",
                f"required job {name!r} did not succeed")


def validate_live_proof(api: "GitHub", jobs: list[dict], inputs: dict) -> None:
    """Read and validate the live check run for the tuple-named proof job."""
    proof = proof_name(int(inputs["promotion_pr"]), inputs["promotion_head"],
                       inputs["promotion_merge_sha"], inputs["promotion_base"], inputs["promotion_tree"])
    proof_job = next(job for job in jobs if job.get("name") == proof)
    check = api.check(proof_job)
    require(check.get("status") == "completed" and check.get("conclusion") == "success",
            "live promotion proof check is not successful")


class GitHub:
    """Small REST client whose reads always come from GitHub's current API state."""

    def __init__(self, repository: str, token: str, api_url: str, pr_create_token: str = "") -> None:
        self.repository = repository
        self.root = f"{api_url.rstrip('/')}/repos/{repository}"
        self.token = token
        self.pr_create_token = pr_create_token

    def request(self, path: str, method: str = "GET", body: dict | None = None,
                token: str | None = None) -> object:
        data = json.dumps(body).encode() if body is not None else None
        request_token = self.token if token is None else token
        req = urllib.request.Request(self.root + path, data=data, method=method, headers={
            "Accept": "application/vnd.github+json",
            "Authorization": f"Bearer {request_token}",
            "X-GitHub-Api-Version": "2022-11-28",
            **({"Content-Type": "application/json"} if data else {}),
        })
        try:
            with urllib.request.urlopen(req, timeout=30) as response:
                payload = response.read()
                return json.loads(payload) if payload else None
        except (urllib.error.URLError, urllib.error.HTTPError) as error:
            raise PromotionError(f"GitHub API request failed: {error}") from error

    def pr(self, number: int) -> dict:
        return self.request(f"/pulls/{number}")

    def branch(self, name: str) -> str:
        return self.request(f"/branches/{urllib.parse.quote(name, safe='')}")["commit"]["sha"]

    def commit(self, sha: str) -> dict:
        return self.request(f"/commits/{sha}")

    def promotions(self) -> list[dict]:
        owner = self.repository.split("/", 1)[0]
        query = urllib.parse.urlencode({"state": "open", "head": f"{owner}:{EXPERIMENTAL}",
                                        "base": MAIN, "per_page": 100})
        return self.request(f"/pulls?{query}")

    def create_promotion(self) -> dict:
        require(bool(self.pr_create_token), "promotion PR App token is unavailable")
        return self.request("/pulls", "POST", {
            "head": EXPERIMENTAL,
            "base": MAIN,
            "title": "[CI-RATIO-PROMOTE] Promote experimental to main",
            "body": "This same-repository pull request promotes the tested experimental branch. "
                    "The promotion workflow validates the exact synthetic merge candidate through full main CI.",
        }, token=self.pr_create_token)

    def dispatch(self, inputs: dict) -> None:
        self.request(f"/actions/workflows/{CI_FILE}/dispatches", "POST",
                     {"ref": f"refs/heads/{MAIN}", "inputs": inputs})

    def runs(self, created_after: str) -> list[dict]:
        found: list[dict] = []
        page = 1
        while True:
            query = urllib.parse.urlencode({"event": "workflow_dispatch", "branch": MAIN,
                                            "created": f">={created_after}", "per_page": 100,
                                            "page": page})
            data = self.request(f"/actions/workflows/{CI_FILE}/runs?{query}")
            page_runs = data.get("workflow_runs", [])
            found.extend(page_runs)
            if len(page_runs) < 100:
                return found
            page += 1

    def jobs(self, run_id: int) -> list[dict]:
        return self.request(f"/actions/runs/{run_id}/jobs?per_page=100&filter=latest").get("jobs", [])

    def check(self, job: dict) -> dict:
        check_url = job.get("check_run_url")
        require(isinstance(check_url, str) and check_url.startswith(self.root + "/"),
                "proof job is missing its live check-run URL")
        return self.request(check_url[len(self.root):])

    def merge(self, number: int, head: str) -> dict:
        return self.request(f"/pulls/{number}/merge", "PUT", {"sha": head, "merge_method": "merge"})


def validate_context(api: GitHub, inputs: dict) -> str:
    """Validate a dispatched tuple before exposing its immutable candidate SHA."""
    require(all(valid_sha(inputs.get(key)) for key in
                ("promotion_head", "promotion_merge_sha", "promotion_base", "promotion_tree")),
            "promotion tuple contains an invalid SHA")
    require(inputs.get("promotion_pr", "").isdigit() and int(inputs["promotion_pr"]) > 0,
            "promotion PR number is invalid")
    number = int(inputs["promotion_pr"])
    pr = api.pr(number)
    validate_candidate(pr, api.repository, number, inputs["promotion_head"], inputs["promotion_base"])
    candidate = inputs["promotion_merge_sha"]
    require(pr["merge_commit_sha"] == candidate, "promotion synthetic merge candidate SHA changed")
    tree = (api.commit(candidate).get("commit") or {}).get("tree", {}).get("sha")
    validate_tree(inputs["promotion_tree"], tree)
    require(api.branch(EXPERIMENTAL) == inputs["promotion_head"] and api.branch(MAIN) == inputs["promotion_base"],
            "promotion branch tips changed")
    output = os.environ.get("GITHUB_OUTPUT")
    require(output, "GITHUB_OUTPUT is unavailable")
    with open(output, "a", encoding="utf-8") as stream:
        stream.write(f"candidate_sha={candidate}\n")
    return candidate


def find_successful_run(api: GitHub, started_after: str, source_sha: str, inputs: dict) -> tuple[dict, list[dict]]:
    """Wait for one latest successful workflow run with the exact full-suite proof."""
    deadline = time.monotonic() + MAX_WAIT_SECONDS
    while time.monotonic() < deadline:
        matches = []
        for run in api.runs(started_after):
            if (run.get("event") == "workflow_dispatch" and run.get("head_branch") == MAIN and
                    run.get("head_sha") == source_sha and run.get("path", "").split("@", 1)[0] == CI_PATH and
                    run.get("display_title") == run_title(inputs)):
                matches.append(run)
        run = one_dispatch_run(matches)
        if run and run.get("status") == "completed":
            if run.get("conclusion") == "success":
                jobs = api.jobs(run["id"])
                validate_jobs(jobs, inputs)
                validate_live_proof(api, jobs, inputs)
                return run, jobs
            # A failed completed attempt may be rerun. The Actions run endpoint and jobs?filter=latest
            # expose only its newest attempt; no failed or stale earlier attempt can authorize merge.
        time.sleep(30)
    raise PromotionError("timed out waiting for the exact full CI proof")


def promote(api: GitHub, source_number: int, source_merge_sha: str) -> None:
    """Create, prove and normally merge one exact experimental-to-main candidate."""
    trusted_helper_sha = os.environ.get("PROMOTION_HELPER_SHA", "")
    require(valid_sha(trusted_helper_sha) and api.branch(MAIN) == trusted_helper_sha,
            "promotion helper is not from the current trusted main branch")
    require(source_number > 0 and valid_sha(source_merge_sha), "signal source identity is invalid")
    live_source = api.pr(source_number)
    head, base = api.branch(EXPERIMENTAL), api.branch(MAIN)
    validate_live_source(live_source, api.repository, source_number, source_merge_sha, head)
    if api.commit(head)["commit"]["tree"]["sha"] == api.commit(base)["commit"]["tree"]["sha"]:
        print("no_change")
        return
    pr = one_candidate(api.promotions())
    if pr is None:
        created = api.create_promotion()
        pr = {"number": created["number"]}
    pr = prepared_candidate(api, pr["number"], head, base)
    validate_candidate(pr, api.repository, pr["number"], head, base)
    candidate_sha = pr["merge_commit_sha"]
    tree = api.commit(candidate_sha)["commit"]["tree"]["sha"]
    inputs = {"promotion_pr": str(pr["number"]), "promotion_head": head,
              "promotion_merge_sha": candidate_sha,
              "promotion_base": base, "promotion_tree": tree}
    started_after = dispatch_lower_bound(datetime.now(timezone.utc))
    api.dispatch(inputs)
    run, _ = find_successful_run(api, started_after, trusted_helper_sha, inputs)
    latest = prepared_candidate(api, pr["number"], head, base)
    validate_candidate(latest, api.repository, pr["number"], head, base)
    require(latest["merge_commit_sha"] == candidate_sha and
            api.commit(latest["merge_commit_sha"])["commit"]["tree"]["sha"] == tree and
            api.branch(EXPERIMENTAL) == head and api.branch(MAIN) == base,
            "candidate or branch tips changed after CI")
    current = next(item for item in api.runs(started_after) if item.get("id") == run["id"])
    validate_latest_attempt(run, current)
    current_jobs = api.jobs(run["id"])
    validate_jobs(current_jobs, inputs)
    validate_live_proof(api, current_jobs, inputs)
    merge_result = api.merge(pr["number"], head)
    print(f"merged PR #{pr['number']} with CI run {run['id']} attempt {run['run_attempt']} "
          f"tested_candidate={candidate_sha} merge_sha={merge_result.get('sha', 'unreported')}")


def main() -> None:
    """Run one trusted helper command selected by the promotion workflow."""
    repository = os.environ["GITHUB_REPOSITORY"]
    api = GitHub(repository, os.environ.get("GH_TOKEN", ""),
                 os.environ.get("GITHUB_API_URL", "https://api.github.com"),
                 os.environ.get("PR_CREATE_TOKEN", ""))
    require(api.token, "GH_TOKEN is unavailable")
    if len(sys.argv) != 2:
        raise PromotionError("usage: promotion.py validate-context|promote")
    if sys.argv[1] == "validate-context":
        require(os.environ.get("GITHUB_REF") == "refs/heads/main",
                "promotion CI must run from trusted main")
        validate_context(api, {key: os.environ.get(key.upper(), "") for key in
                               ("promotion_pr", "promotion_head", "promotion_merge_sha", "promotion_base", "promotion_tree")})
    elif sys.argv[1] == "promote":
        source_number = int(os.environ.get("SOURCE_PR", "0"))
        promote(api, source_number, os.environ.get("SOURCE_MERGE_SHA", ""))
    else:
        raise PromotionError("unknown promotion mode")


if __name__ == "__main__":
    try:
        main()
    except (KeyError, PromotionError) as error:
        print(f"promotion blocked: {error}", file=sys.stderr)
        sys.exit(1)

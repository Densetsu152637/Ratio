#!/usr/bin/env python3
"""Hosted fixtures for promotion identity, candidate and proof guards."""

import tempfile
import unittest
from datetime import datetime, timezone
from pathlib import Path
from unittest.mock import patch

import promotion

REPO = "Densetsu152637/Ratio"
HEAD = "1" * 40
BASE = "2" * 40
TREE = "3" * 40
MERGE = "4" * 40
PR = 170
INPUTS = {"promotion_pr": str(PR), "promotion_head": HEAD, "promotion_merge_sha": MERGE,
          "promotion_base": BASE, "promotion_tree": TREE}


def pull_request(**changes: object) -> dict:
    value = {
        "number": PR, "state": "open", "draft": False, "merged": False,
        "head": {"ref": "experimental", "sha": HEAD, "repo": {"full_name": REPO}},
        "base": {"ref": "main", "sha": BASE, "repo": {"full_name": REPO}},
        "mergeable": True, "merge_commit_sha": MERGE,
    }
    for key, change in changes.items():
        if key in ("head", "base"):
            value[key].update(change)
        else:
            value[key] = change
    return value


def source_pull_request() -> dict:
    return {
        "number": 22, "state": "closed", "merged": True, "merged_at": "2027-01-01T00:00:00Z",
        "merge_commit_sha": HEAD,
        "head": {"sha": BASE, "repo": {"full_name": REPO}},
        "base": {"ref": "experimental", "repo": {"full_name": REPO}},
    }


def jobs_for(inputs: dict[str, str] = INPUTS) -> list[dict[str, str]]:
    names = [*promotion.REQUIRED_JOBS,
             promotion.proof_name(PR, inputs["promotion_head"], inputs["promotion_merge_sha"],
                                  inputs["promotion_base"], inputs["promotion_tree"])]
    return [{"name": name, "status": "completed", "conclusion": "success"} for name in names]


class FakeChecks:
    def check(self, job: dict) -> dict[str, str]:
        promotion.require(bool(job.get("check_run_url")), "proof job is missing its live check-run URL")
        return {"status": "completed", "conclusion": job.get("check_conclusion", "success")}


class FakePromotionAPI:
    """Mocked live API for end-to-end orchestration order and stop conditions."""

    repository = REPO
    root = "https://api.github.com/repos/" + REPO

    def __init__(self, existing: bool = False, drift: str = "", no_change: bool = False) -> None:
        self.events: list[str] = []
        self.existing = existing
        self.drift = drift
        self.no_change = no_change
        self.branch_calls: dict[str, int] = {}
        self.pr_calls = 0
        self.candidate_commit_calls = 0
        self.run_calls = 0
        self.dispatched: dict | None = None

    def branch(self, name: str) -> str:
        count = self.branch_calls.get(name, 0) + 1
        self.branch_calls[name] = count
        self.events.append(f"branch:{name}:{count}")
        if self.drift == "branch" and name == promotion.EXPERIMENTAL and count == 2:
            return "8" * 40
        return BASE if name == promotion.MAIN else HEAD

    def pr(self, number: int) -> dict:
        self.events.append(f"pr:{number}")
        if number == PR:
            self.pr_calls += 1
            return pull_request()
        return source_pull_request()

    def commit(self, sha: str) -> dict:
        self.events.append(f"commit:{sha}")
        if sha == MERGE:
            self.candidate_commit_calls += 1
            tree = "8" * 40 if self.drift == "tree" and self.candidate_commit_calls > 1 else TREE
        else:
            tree = "5" * 40 if sha == HEAD or self.no_change else "6" * 40
        return {"commit": {"tree": {"sha": tree}}}

    def promotions(self) -> list[dict]:
        self.events.append("promotions")
        return [pull_request()] if self.existing else []

    def create_promotion(self) -> dict:
        self.events.append("create")
        return {"number": PR}

    def dispatch(self, inputs: dict) -> None:
        self.events.append("dispatch")
        self.dispatched = inputs.copy()

    def runs(self, _created_after: str) -> list[dict]:
        self.run_calls += 1
        if self.run_calls == 1:
            self.events.append("runs:pending")
            return []
        self.events.append("runs:ready")
        return [{"id": 91, "run_attempt": 1, "event": "workflow_dispatch", "head_branch": "main",
                 "head_sha": BASE, "path": promotion.CI_PATH, "display_title": promotion.run_title(self.dispatched or INPUTS),
                 "status": "completed", "conclusion": "success"}]

    def jobs(self, run_id: int) -> list[dict]:
        self.events.append(f"jobs:{run_id}")
        jobs = jobs_for()
        jobs[-1]["check_run_url"] = self.root + "/check-runs/92"
        if self.drift == "proof":
            jobs[-1]["conclusion"] = "failure"
        return jobs

    def check(self, job: dict) -> dict:
        self.events.append("check")
        return {"status": "completed", "conclusion": job.get("conclusion", "success")}

    def merge(self, number: int, head: str) -> dict:
        self.events.append("merge")
        self.asserted_merge = (number, head)
        return {"sha": "9" * 40}


class FakeContextAPI:
    repository = REPO

    def pr(self, _number: int) -> dict:
        return pull_request()

    def branch(self, name: str) -> str:
        return BASE if name == promotion.MAIN else HEAD

    def commit(self, _sha: str) -> dict:
        # The wrong immutable commit intentionally has the same tree as the expected candidate.
        return {"commit": {"tree": {"sha": TREE}}}


class PromotionFixtures(unittest.TestCase):
    def test_app_token_is_used_only_for_promotion_pr_creation(self) -> None:
        api = promotion.GitHub(REPO, "github-token", "https://api.github.com", "pr-app-token")
        with patch.object(api, "request") as request:
            api.create_promotion()
            self.assertEqual(request.call_args.kwargs["token"], "pr-app-token")
            request.reset_mock()
            api.dispatch(INPUTS)
            self.assertNotIn("token", request.call_args.kwargs)
            request.reset_mock()
            api.merge(PR, HEAD)
            self.assertNotIn("token", request.call_args.kwargs)

    def test_missing_pr_app_token_fails_without_fallback(self) -> None:
        api = promotion.GitHub(REPO, "github-token", "https://api.github.com")
        with patch.object(api, "request") as request, self.assertRaisesRegex(
                promotion.PromotionError, "PR App token is unavailable"):
            api.create_promotion()
        request.assert_not_called()

    def test_promote_creates_proves_rechecks_then_merges_in_order(self) -> None:
        api = FakePromotionAPI()
        with patch.dict("os.environ", {"PROMOTION_HELPER_SHA": BASE}), patch("promotion.time.sleep"):
            promotion.promote(api, 22, HEAD)
        self.assertEqual(api.dispatched, INPUTS)
        self.assertIn("create", api.events)
        self.assertLess(api.events.index("create"), api.events.index("dispatch"))
        self.assertLess(api.events.index("dispatch"), api.events.index("runs:pending"))
        self.assertLess(api.events.index("runs:pending"), api.events.index("runs:ready"))
        self.assertLess(api.events.index("runs:ready"), api.events.index("jobs:91"))
        initial_check = api.events.index("check")
        final_pr = max(i for i, event in enumerate(api.events) if event == f"pr:{PR}")
        final_tree = max(i for i, event in enumerate(api.events) if event == f"commit:{MERGE}")
        final_tip = api.events.index(f"branch:{promotion.EXPERIMENTAL}:2")
        final_jobs = max(i for i, event in enumerate(api.events) if event == "jobs:91")
        final_check = max(i for i, event in enumerate(api.events) if event == "check")
        self.assertLess(initial_check, final_pr)
        self.assertLess(final_pr, final_tree)
        self.assertLess(final_tree, final_tip)
        self.assertLess(final_tip, final_jobs)
        self.assertLess(final_jobs, final_check)
        self.assertLess(final_check, api.events.index("merge"))
        self.assertEqual(api.events[-1], "merge")
        self.assertGreaterEqual(api.pr_calls, 2)
        self.assertEqual(api.branch_calls[promotion.EXPERIMENTAL], 2)

    def test_promote_reuses_candidate_without_creating_another(self) -> None:
        api = FakePromotionAPI(existing=True)
        with patch.dict("os.environ", {"PROMOTION_HELPER_SHA": BASE}), patch("promotion.time.sleep"):
            promotion.promote(api, 22, HEAD)
        self.assertNotIn("create", api.events)
        self.assertEqual(api.events[-1], "merge")

    def test_promote_no_change_returns_without_dispatch_or_merge(self) -> None:
        api = FakePromotionAPI(no_change=True)
        with patch.dict("os.environ", {"PROMOTION_HELPER_SHA": BASE}):
            promotion.promote(api, 22, HEAD)
        self.assertNotIn("promotions", api.events)
        self.assertNotIn("dispatch", api.events)
        self.assertNotIn("merge", api.events)

    def test_promote_fails_closed_on_proof_or_final_recheck_drift(self) -> None:
        for drift in ("proof", "branch", "tree"):
            api = FakePromotionAPI(drift=drift)
            with self.subTest(drift=drift), patch.dict("os.environ", {"PROMOTION_HELPER_SHA": BASE}), \
                    patch("promotion.time.sleep"), \
                    self.assertRaises(promotion.PromotionError):
                promotion.promote(api, 22, HEAD)
            self.assertNotIn("merge", api.events)

    def test_dispatch_cutoff_is_floored_to_api_second_precision(self) -> None:
        timestamp = datetime(2027, 1, 1, 7, 44, 59, 987654, tzinfo=timezone.utc)
        self.assertEqual(promotion.dispatch_lower_bound(timestamp), "2027-01-01T07:44:59Z")

    def test_full_proof_requires_both_enabled_os_legs(self) -> None:
        self.assertIn("rust (ubuntu-latest)", promotion.REQUIRED_JOBS)
        self.assertIn("rust (windows-latest)", promotion.REQUIRED_JOBS)
        self.assertFalse(any("macos" in name for name in promotion.REQUIRED_JOBS))

    def test_privileged_writer_uses_trusted_main_and_fails_if_helper_missing(self) -> None:
        root = Path(__file__).parents[2] / ".github" / "workflows"
        signal = (root / "promote.yml").read_text(encoding="utf-8")
        writer = (root / "promote-main.yml").read_text(encoding="utf-8")
        ci = (root / "ci.yml").read_text(encoding="utf-8")
        helper = (root.parent.parent / "scripts" / "ci" / "promotion.py").read_text(encoding="utf-8")
        self.assertIn("permissions:\n  actions: write", signal)
        self.assertNotIn("actions/checkout", signal)
        self.assertNotIn("contents: write", signal)
        self.assertNotIn("pull-requests: write", signal)
        self.assertIn("-f ref=refs/heads/main", signal)
        self.assertIn("ref: refs/heads/main", writer)
        self.assertIn("environment: promotion-pr", writer)
        main_guard = writer.index("Guard trusted main workflow and repository")
        token_mint = writer.index("uses: actions/create-github-app-token@acaece7d8da19e4b5d04e168913c70a76932682e")
        self.assertLess(main_guard, token_mint)
        self.assertIn('test "$GITHUB_REF" = "refs/heads/main"', writer)
        self.assertIn('test "$GITHUB_SHA" = "$HELPER_SHA"', writer)
        self.assertIn('test "$GITHUB_REPOSITORY" = "Densetsu152637/Ratio"', writer)
        self.assertIn("owner: Densetsu152637", writer)
        self.assertIn("repositories: Ratio", writer)
        self.assertIn("permission-pull-requests: write", writer)
        self.assertNotIn("owner: ${{ github.repository_owner }}", writer)
        app_config = writer[token_mint:writer.index("      - name: Validate source PR", token_mint)]
        self.assertNotIn("permission-contents:", app_config)
        self.assertNotIn("permission-actions:", app_config)
        self.assertIn("GH_TOKEN: ${{ github.token }}", writer)
        self.assertIn("PR_CREATE_TOKEN: ${{ steps.pr-token.outputs.token }}", writer)
        self.assertIn("PROMOTION_HELPER_SHA: ${{ steps.trusted-main.outputs.sha }}", writer)
        self.assertIn("if [ ! -f scripts/ci/promotion.py ]", writer)
        self.assertIn("refusing promotion", writer)
        self.assertIn('GITHUB_REF") == "refs/heads/main"', helper)
        self.assertIn('"ref": f"refs/heads/{MAIN}"', helper)
        self.assertIn("find_successful_run(api, started_after, trusted_helper_sha, inputs)", helper)
        self.assertIn("run.get(\"display_title\") == run_title(inputs)", helper)
        self.assertIn("promotion_merge_sha", ci)
        self.assertIn("ref: ${{ steps.promotion.outputs.candidate_sha }}", ci)
        self.assertIn("run-name: ${{ github.event_name == 'workflow_dispatch'", ci)
        self.assertIn("ref: ${{ needs.changes.outputs.candidate_sha || github.sha }}", ci)
        self.assertIn("workflow_dispatch", ci)

    def test_exact_candidate_is_accepted(self) -> None:
        promotion.validate_candidate(pull_request(), REPO, PR, HEAD, BASE)

    def test_stale_head_and_base_are_rejected(self) -> None:
        for head, base in (("5" * 40, BASE), (HEAD, "6" * 40)):
            with self.subTest(head=head, base=base), self.assertRaises(promotion.PromotionError):
                promotion.validate_candidate(pull_request(), REPO, PR, head, base)

    def test_missing_proof_job_is_rejected(self) -> None:
        with self.assertRaises(promotion.PromotionError):
            promotion.validate_jobs(jobs_for()[:-1], INPUTS)

    def test_missing_or_failed_live_proof_check_is_rejected(self) -> None:
        jobs = jobs_for()
        proof = jobs[-1]
        with self.assertRaises(promotion.PromotionError):
            promotion.validate_live_proof(FakeChecks(), jobs, INPUTS)
        proof["check_run_url"] = "https://api.github.com/check-runs/123"
        promotion.validate_live_proof(FakeChecks(), jobs, INPUTS)
        proof["check_conclusion"] = "failure"
        with self.assertRaises(promotion.PromotionError):
            promotion.validate_live_proof(FakeChecks(), jobs, INPUTS)

    def test_duplicate_proof_job_is_rejected(self) -> None:
        jobs = jobs_for()
        jobs.append(jobs[-1].copy())
        with self.assertRaises(promotion.PromotionError):
            promotion.validate_jobs(jobs, INPUTS)

    def test_failed_or_skipped_full_job_is_rejected(self) -> None:
        for conclusion in ("failure", "skipped", "cancelled"):
            jobs = jobs_for()
            jobs[2]["conclusion"] = conclusion
            with self.subTest(conclusion=conclusion), self.assertRaises(promotion.PromotionError):
                promotion.validate_jobs(jobs, INPUTS)

    def test_draft_is_rejected(self) -> None:
        with self.assertRaises(promotion.PromotionError):
            promotion.validate_candidate(pull_request(draft=True), REPO, PR, HEAD, BASE)

    def test_fork_head_is_rejected(self) -> None:
        pr = pull_request()
        pr["head"]["repo"]["full_name"] = "contributor/Ratio"
        with self.assertRaises(promotion.PromotionError):
            promotion.validate_candidate(pr, REPO, PR, HEAD, BASE)

    def test_wrong_candidate_tree_tuple_has_no_matching_proof(self) -> None:
        wrong = {**INPUTS, "promotion_tree": "7" * 40}
        with self.assertRaises(promotion.PromotionError):
            promotion.validate_jobs(jobs_for(), wrong)

    def test_candidate_tree_mismatch_is_rejected(self) -> None:
        with self.assertRaises(promotion.PromotionError):
            promotion.validate_tree(TREE, "7" * 40)

    def test_same_tree_with_different_merge_sha_is_rejected(self) -> None:
        wrong = {**INPUTS, "promotion_merge_sha": "5" * 40}
        api = FakeContextAPI()
        self.assertEqual(api.commit(wrong["promotion_merge_sha"])["commit"]["tree"]["sha"], TREE)
        with self.assertRaisesRegex(promotion.PromotionError, "synthetic merge candidate SHA changed"):
            promotion.validate_context(api, wrong)

    def test_context_accepts_and_outputs_the_exact_merge_sha(self) -> None:
        with tempfile.TemporaryDirectory() as work:
            output = Path(work) / "output"
            with patch.dict("os.environ", {"GITHUB_OUTPUT": str(output)}):
                candidate = promotion.validate_context(FakeContextAPI(), INPUTS)
            self.assertEqual(candidate, MERGE)
            self.assertEqual(output.read_text(encoding="utf-8"), f"candidate_sha={MERGE}\n")

    def test_source_event_replay_after_experimental_advanced_is_stale(self) -> None:
        with self.assertRaises(promotion.PromotionError):
            promotion.validate_live_source(source_pull_request(), REPO, 22, HEAD, "8" * 40)

    def test_source_fork_is_rejected(self) -> None:
        source = source_pull_request()
        source["head"]["repo"]["full_name"] = "x/Ratio"
        with self.assertRaises(promotion.PromotionError):
            promotion.validate_live_source(source, REPO, 22, HEAD, HEAD)

    def test_successful_retry_is_the_only_accepted_attempt(self) -> None:
        first_attempt = {"id": 91, "run_attempt": 1, "status": "completed", "conclusion": "failure"}
        latest_retry = {"id": 91, "run_attempt": 2, "status": "completed", "conclusion": "success"}
        with self.assertRaises(promotion.PromotionError):
            promotion.validate_latest_attempt(latest_retry, first_attempt)
        with self.assertRaises(promotion.PromotionError):
            promotion.validate_latest_attempt(first_attempt, first_attempt)
        promotion.validate_latest_attempt(latest_retry, latest_retry)

    def test_duplicate_dispatch_runs_are_ambiguous(self) -> None:
        runs = [{"id": 91}, {"id": 92}]
        with self.assertRaises(promotion.PromotionError):
            promotion.one_dispatch_run(runs)

    def test_no_open_candidate_is_represented_explicitly(self) -> None:
        self.assertIsNone(promotion.one_candidate([]))


if __name__ == "__main__":
    unittest.main()

#!/usr/bin/env python3
"""Hosted fixtures for promotion identity, candidate and proof guards."""

import unittest
from datetime import datetime, timezone
from pathlib import Path

import promotion

REPO = "Densetsu152637/Ratio"
HEAD = "1" * 40
BASE = "2" * 40
TREE = "3" * 40
MERGE = "4" * 40
PR = 170
INPUTS = {"promotion_pr": str(PR), "promotion_head": HEAD,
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
             promotion.proof_name(PR, inputs["promotion_head"], inputs["promotion_base"], inputs["promotion_tree"])]
    return [{"name": name, "status": "completed", "conclusion": "success"} for name in names]


class FakeChecks:
    def check(self, job: dict) -> dict[str, str]:
        promotion.require(bool(job.get("check_run_url")), "proof job is missing its live check-run URL")
        return {"status": "completed", "conclusion": job.get("check_conclusion", "success")}


class PromotionFixtures(unittest.TestCase):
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
        self.assertIn("PROMOTION_HELPER_SHA: ${{ steps.trusted-main.outputs.sha }}", writer)
        self.assertIn("if [ ! -f scripts/ci/promotion.py ]", writer)
        self.assertIn("refusing promotion", writer)
        self.assertIn('GITHUB_REF") == "refs/heads/main"', helper)
        self.assertIn('"ref": f"refs/heads/{MAIN}"', helper)
        self.assertIn("find_successful_run(api, started_after, trusted_helper_sha, inputs)", helper)
        self.assertIn("ref: ${{ needs.changes.outputs.candidate_sha || github.sha }}", ci)
        self.assertIn("ref: ${{ steps.promotion.outputs.candidate_sha }}", ci)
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

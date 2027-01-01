#!/usr/bin/env python3
"""Exercise release-train routing against representative Actions events."""

import json
import re
import runpy
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

SCOPE = runpy.run_path(str(Path(__file__).with_name("train-scope.py")))
BASE = "a" * 40
HEAD = "b" * 40


class TrainScopeTests(unittest.TestCase):
    def route(self, *, event="pull_request", base="release/0.7.1", head="feat/node",
              labels=(), paths=b"crates/ratio-ir/src/lib.rs\0", push_ref="refs/heads/main",
              merge_base="refs/heads/main", diff_error=None):
        payload = {"ref": push_ref, "pull_request": {
            "base": {"ref": base, "sha": BASE},
            "head": {"ref": head, "sha": HEAD},
            "labels": [{"name": label} for label in labels],
        }, "merge_group": {"base_ref": merge_base}}
        with tempfile.TemporaryDirectory() as work:
            event_path = Path(work) / "event.json"
            event_path.write_text(json.dumps(payload), encoding="utf-8")
            def git(args):
                if diff_error:
                    raise diff_error
                return paths

            with patch.dict("os.environ", {"GITHUB_REF": push_ref}), patch("subprocess.check_output", side_effect=git):
                scope = SCOPE["safe_classify"](event, event_path)
        return scope

    def test_ordinary_node(self):
        for head in ("codex/node", "node/task", "feat/node", "fix/node"):
            with self.subTest(head=head):
                self.assertEqual(self.route(head=head), "quick")
        self.assertEqual(self.route(base="release/0.8.1"), "quick")

    def test_workflow_triggers(self):
        workflow = Path(__file__).resolve().parents[2] / ".github/workflows/ci.yml"
        text = workflow.read_text(encoding="utf-8")
        block = re.search(r"^  pull_request:\n((?:    .*\n)+)", text, re.MULTILINE).group(1)
        self.assertIn("    branches-ignore: ['release/**']\n", block)
        types = re.search(r"types: \[(.*)\]", block).group(1).split(", ")
        self.assertLessEqual({"opened", "synchronize", "reopened", "edited"}, set(types))
        push = re.search(r"^  push:\n((?:    .*\n)+)", text, re.MULTILINE).group(1)
        self.assertIn("    branches: ['train/**']\n", push)
        self.assertIn('git show "$PR_BASE:$script"', text)
        self.assertIn('if [ "$GITHUB_EVENT_NAME" = workflow_dispatch ]; then\n            scope=full', text)
        gate = text[text.index("  gate-any-os:"):text.index("  # This named, declarative check")]
        self.assertIn('SCOPE: ${{ needs.changes.outputs.scope }}', gate)
        self.assertIn("needs: [changes, quick, conformance, msrv, docs, license, workflows]", gate)
        self.assertIn('QUICK_RESULT: ${{ needs.quick.result }}', gate)
        self.assertIn('REQUIRED_JOBS: quick', gate)
        self.assertIn("run: bash scripts/ci/gate-any-os.sh", gate)
        self.assertNotIn("Wait for the required Rust OS legs", gate)

        # Keep the owner pause aligned across scheduling, required checks and publication.
        self.assertIn("os: [ubuntu-latest, windows-latest]", text)
        self.assertIn("export REQUIRED_JOBS='rust (ubuntu-latest);rust (windows-latest)'", text)
        self.assertNotIn("macos-", text.lower())
        release = workflow.with_name("release.yml").read_text(encoding="utf-8")
        markers = workflow.with_name("stable-markers.yml").read_text(encoding="utf-8")
        self.assertIn("for os in linux windows; do", release)
        self.assertIn("os: [linux, windows]", markers)

    def test_non_main_prs_use_linux_quick_and_main_keeps_protective_scope(self):
        """Only main PRs can select Rust/OS suites; platform release tests stay off non-main."""
        table = (
            (("crates/ratio-ir/src/lib.rs",), "quick", "existing"),
            (("crates/ratio/src/suite/builtin_canary.rs", "changelog.d/suite.md"), "quick", "existing"),
            (("CHANGELOG.md",), "quick", "full"),
            (("Cargo.toml", "Cargo.lock"), "quick", "full"),
            ((".github/workflows/ci.yml", "scripts/ci/affected.py"), "quick", "existing"),
            (("crates/ratio-eval/src/host/bridge.rs",), "quick", "full"),
            (("crates/ratio-eval/src/frame/scope.rs",), "quick", "full"),
            (("crates/ratio-eval/src/labels.rs",), "quick", "full"),
            (("crates/ratio-eval/src/prompt/framing.rs",), "quick", "full"),
            (("crates/ratio-cli/src/fsreg.rs",), "quick", "existing"),
            (("README.md", "crates/ratio-eval/src/testing/files.rs"), "quick", "existing"),
        )
        for names, non_main, on_main in table:
            paths = b"".join(name.encode() + b"\0" for name in names)
            with self.subTest(paths=names):
                self.assertEqual(self.route(base="release/0.8.1", paths=paths), non_main)
                self.assertEqual(self.route(base="experimental", paths=paths), non_main)
                self.assertEqual(self.route(base="main", paths=paths), on_main)

    def test_every_release_branch_takes_the_quick_lane(self):
        for base in ("release/0.8.1", "release/candidate", "release/v0.8.1"):
            for head in ("node/task", "security/node", "main", "release/0.8.0"):
                with self.subTest(base=base, head=head):
                    self.assertEqual(self.route(base=base, head=head), "quick")
        self.assertEqual(self.route(base="train/next"), "quick")
        self.assertEqual(self.route(base="experimental", head="release/0.8.1"), "quick")
        self.assertEqual(self.route(base="experimental", head="release/0.8.1", labels=["full-ci"]), "quick")
        self.assertEqual(self.route(base="experimental", head="release/0.8.1", paths=b"crates/ratio-cli/src/fsreg.rs\0"), "quick")

    def test_all_heads_into_experimental_stay_linux_only(self):
        for head in ("feat/node", "release/0.8.1", "security/fix", "main", "experimental"):
            with self.subTest(head=head):
                self.assertEqual(self.route(base="experimental", head=head), "quick")
                self.assertEqual(self.route(base="experimental", head=head, labels=["full-ci"]), "quick")

    def test_integration_branch_and_push(self):
        self.assertEqual(self.route(base="main"), "existing")
        self.assertEqual(self.route(base="experimental"), "quick")
        self.assertEqual(self.route(event="push", push_ref="refs/heads/main"), "full")
        self.assertEqual(self.route(event="push", push_ref="refs/heads/train/170"), "quick")
        self.assertEqual(self.route(event="push", push_ref="refs/heads/release/0.7.1"), "quick")
        self.assertEqual(self.route(event="push", push_ref="refs/heads/experimental"), "quick")
        self.assertEqual(self.route(event="merge_group", merge_base="refs/heads/main"), "full")
        self.assertEqual(self.route(event="merge_group", merge_base="refs/heads/experimental"), "quick")
        self.assertEqual(self.route(event="schedule", push_ref="refs/heads/main"), "full")
        self.assertEqual(self.route(event="schedule", push_ref="refs/heads/experimental"), "quick")
        self.assertEqual(self.route(event="workflow_dispatch", push_ref="refs/heads/main"), "full")
        self.assertEqual(self.route(event="workflow_dispatch", push_ref="refs/heads/experimental"), "quick")
        self.assertEqual(self.route(base="main", head="release/0.7.0"), "full")
        self.assertEqual(self.route(base="main", head="experimental"), "full")
        self.assertEqual(self.route(base="experimental", head="release/0.7.0"), "quick")
        self.assertEqual(self.route(base="experimental", paths=b"Cargo.toml\0"), "quick")
        error = subprocess.CalledProcessError(1, "git diff")
        self.assertEqual(self.route(diff_error=error), "quick")
        self.assertEqual(self.route(base="experimental", diff_error=error), "quick")

    def test_security_and_full_ci_labels(self):
        for label in ("Security", "security: guard", "security-boundary", "full-ci"):
            with self.subTest(label=label):
                self.assertEqual(self.route(base="experimental", labels=[label]), "quick")
                self.assertEqual(self.route(base="main", labels=[label]), "full")
                self.assertEqual(
                    self.route(labels=[label]), "full" if label == "full-ci" else "quick"
                )

    def test_protected_and_ambiguous_diffs(self):
        for paths in (
            b"",
            b"crates/ratio-ir/Cargo.toml\0",
            b"crates/ratio-eval/src/host/bridge.rs\0docs/bridge.md\0",
        ):
            with self.subTest(paths=paths):
                self.assertEqual(self.route(base="experimental", paths=paths), "quick")
                self.assertEqual(self.route(base="main", paths=paths), "full")

    def test_main_promotion_and_dispatch_keep_full_suite(self):
        self.assertEqual(self.route(base="main", head="experimental"), "full")
        self.assertEqual(self.route(base="main", head="release/0.8.1"), "full")
        self.assertEqual(self.route(event="workflow_dispatch", base="main", head="experimental", push_ref="refs/heads/main"), "full")


if __name__ == "__main__":
    unittest.main()

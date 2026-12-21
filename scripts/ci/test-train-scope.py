#!/usr/bin/env python3
"""Exercise release-train routing against representative Actions events."""

import json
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
              diff_error=None):
        payload = {"ref": push_ref, "pull_request": {
            "base": {"ref": base, "sha": BASE},
            "head": {"ref": head, "sha": HEAD},
            "labels": [{"name": label} for label in labels],
        }}
        with tempfile.TemporaryDirectory() as work:
            event_path = Path(work) / "event.json"
            event_path.write_text(json.dumps(payload), encoding="utf-8")
            with patch("subprocess.check_output", return_value=paths, side_effect=diff_error) as diff:
                scope = SCOPE["safe_classify"](event, event_path)
        if scope == "quick":
            diff.assert_called_once_with(
                ["git", "diff", "--name-only", "--no-renames", "-z", f"{BASE}...{HEAD}", "--"]
            )
        return scope

    def test_ordinary_node(self):
        for head in ("codex/node", "node/task", "feat/node", "fix/node"):
            with self.subTest(head=head):
                self.assertEqual(self.route(head=head), "quick")
        self.assertEqual(self.route(base="release/0.8.1"), "quick")

    def test_noncanonical_train_targets(self):
        for base in (
            "release/candidate",
            "release/0.8.1-bump",
            "release/v0.8.1",
            "release/0.08.1",
            "train/next",
        ):
            with self.subTest(base=base):
                self.assertEqual(self.route(base=base), "full")

    def test_integration_branch_and_push(self):
        for base in ("main", "experimental"):
            with self.subTest(base=base):
                self.assertEqual(self.route(base=base), "existing")
        for event in ("push", "merge_group"):
            with self.subTest(event=event):
                self.assertEqual(self.route(event=event), "full")
        self.assertEqual(self.route(base="main", head="release/0.7.0"), "full")
        self.assertEqual(self.route(base="main", head="experimental"), "full")
        self.assertEqual(self.route(base="experimental", head="release/0.7.0"), "full")
        self.assertEqual(self.route(base="experimental", paths=b"Cargo.toml\0"), "full")
        self.assertEqual(self.route(base="release/0.7.1", head="main"), "full")
        self.assertEqual(self.route(event="push", push_ref="refs/heads/release/0.7.1"), "full")
        self.assertEqual(self.route(event="push", push_ref="refs/heads/experimental"), "existing")
        self.assertEqual(self.route(diff_error=subprocess.CalledProcessError(1, "git diff")), "full")

    def test_security_and_full_ci_labels(self):
        for label in ("Security", "security: guard", "security-boundary", "full-ci"):
            with self.subTest(label=label):
                self.assertEqual(self.route(labels=[label]), "full")

    def test_evaluator_boundary_paths(self):
        for paths in (
            b"crates/ratio-eval/src/frame/scope.rs\0",
            b"crates/ratio-eval/src/labels.rs\0",
        ):
            for base in ("release/0.8.1", "experimental"):
                with self.subTest(base=base, paths=paths):
                    self.assertEqual(self.route(base=base, paths=paths), "full")

    def test_protected_and_ambiguous_diffs(self):
        for paths in (
            b"",
            b"Cargo.toml\0",
            b"crates/ratio-ir/Cargo.toml\0",
            b"Cargo.lock\0",
            b"CHANGELOG.md\0",
            b".github/workflows/ci.yml\0",
            b"crates/ratio-eval/src/host/bridge.rs\0docs/bridge.md\0",
            b"crates/ratio-eval/src/prompt/framing.rs\0",
        ):
            with self.subTest(paths=paths):
                self.assertEqual(self.route(paths=paths), "full")


if __name__ == "__main__":
    unittest.main()

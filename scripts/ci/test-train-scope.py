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
              diff_error=None, blob=b""):
        payload = {"ref": push_ref, "pull_request": {
            "base": {"ref": base, "sha": BASE},
            "head": {"ref": head, "sha": HEAD},
            "labels": [{"name": label} for label in labels],
        }}
        with tempfile.TemporaryDirectory() as work:
            event_path = Path(work) / "event.json"
            event_path.write_text(json.dumps(payload), encoding="utf-8")
            def git(args):
                if diff_error:
                    raise diff_error
                return blob if args[1] == "show" else paths

            with patch("subprocess.check_output", side_effect=git) as diff:
                scope = SCOPE["safe_classify"](event, event_path)
        if scope == "quick":
            diff.assert_any_call(
                ["git", "diff", "--name-only", "--no-renames", "-z", f"{BASE}...{HEAD}", "--"]
            )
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

        # Keep the owner pause aligned across scheduling, required checks and publication.
        self.assertIn("os: [ubuntu-latest, windows-latest]", text)
        self.assertIn("export REQUIRED_JOBS='rust (ubuntu-latest);rust (windows-latest)'", text)
        self.assertNotIn("macos-", text.lower())
        release = workflow.with_name("release.yml").read_text(encoding="utf-8")
        markers = workflow.with_name("stable-markers.yml").read_text(encoding="utf-8")
        self.assertIn("for os in linux windows; do", release)
        self.assertIn("os: [linux, windows]", markers)

    def test_table(self):
        """Changed paths to jobs: quick is Linux, quick-windows adds Windows, full runs both suites."""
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
            (("crates/ratio-cli/src/fsreg.rs",), "quick-windows", "existing"),
            (("README.md", "crates/ratio-eval/src/testing/files.rs"), "quick-windows", "existing"),
        )
        for names, on_release, on_experimental in table:
            paths = b"".join(name.encode() + b"\0" for name in names)
            with self.subTest(paths=names):
                self.assertEqual(self.route(paths=paths), on_release)
                self.assertEqual(self.route(base="experimental", paths=paths), on_experimental)

    def test_platform_code_in_an_unlisted_file(self):
        for code in (b"#[cfg(windows)]\nfn f() {}", b"std::path::MAIN_SEPARATOR"):
            with self.subTest(code=code):
                self.assertEqual(self.route(blob=code), "quick-windows")
                self.assertEqual(self.route(paths=b"docs/note.md\0", blob=code), "quick")

    def test_every_release_branch_takes_the_quick_lane(self):
        for base in ("release/0.8.1", "release/candidate", "release/v0.8.1"):
            for head in ("node/task", "security/node", "main", "release/0.8.0"):
                with self.subTest(base=base, head=head):
                    self.assertEqual(self.route(base=base, head=head), "quick")
        self.assertEqual(self.route(base="train/next"), "full")

    def test_platform_files_are_listed(self):
        root = Path(__file__).resolve().parents[2]
        platform = SCOPE["PLATFORM_CODE"]
        found = {
            path.relative_to(root).as_posix()
            for pattern in ("*.rs", "Cargo.toml")
            for path in (root / "crates").rglob(pattern)
            if platform.search(path.read_text(encoding="utf-8", errors="replace"))
        }
        self.assertLessEqual(found, SCOPE["PLATFORM_FILES"])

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
        self.assertEqual(self.route(event="push", push_ref="refs/heads/release/0.7.1"), "full")
        self.assertEqual(self.route(event="push", push_ref="refs/heads/experimental"), "existing")
        error = subprocess.CalledProcessError(1, "git diff")
        self.assertEqual(self.route(diff_error=error), "quick-windows")
        self.assertEqual(self.route(base="experimental", diff_error=error), "full")

    def test_security_and_full_ci_labels(self):
        for label in ("Security", "security: guard", "security-boundary", "full-ci"):
            with self.subTest(label=label):
                self.assertEqual(self.route(base="experimental", labels=[label]), "full")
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
                self.assertEqual(self.route(base="experimental", paths=paths), "full")


if __name__ == "__main__":
    unittest.main()

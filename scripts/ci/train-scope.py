#!/usr/bin/env python3
"""Select the CI lane of an event: quick (Linux), quick-windows, existing or full.

A pull request into `release/*` takes the quick lane whatever it changes: the full suites run on the
release train's own pull request into `main` and on pushes. Only the `full-ci` label asks for them
on such a pull request. A change to platform code, listed or found in a changed file, adds a
Windows job (never macOS)."""

import json
import os
import re
import subprocess
from pathlib import Path

TRAIN_PREFIXES = ("release/", "train/")
SHA = re.compile(r"[0-9a-f]{40}")
FULL_LABELS = {"security", "security-boundary", "full-ci", "release", "version-bump"}
# The files that hold platform-specific code (test-train-scope.py fails when one is missing).
PLATFORM_FILES = {
    "crates/ratio/build/embed.rs",
    "crates/ratio-cli/src/check.rs",
    "crates/ratio-syntax/tests/parser.rs",
    "crates/ratio-cli/src/fsreg.rs",
    "crates/ratio-cli/src/lint.rs",
    "crates/ratio-cli/tests/cli.rs",
    "crates/ratio-eval/src/testing/files.rs",
    "crates/ratio-eval/tests/testing.rs",
}
# What marks a file that is not listed as platform code.
PLATFORM_CODE = re.compile(
    r"cfg(?:_attr)?!?\(.*\b(?:windows|unix|target_os|target_family)\b|std::os::|^\[target\.|"
    r"\bMAIN_SEPARATOR|\bis_separator\b",
    re.MULTILINE,
)
SENSITIVE_FILES = {
    "crates/ratio-eval/src/frame/scope.rs",
    "crates/ratio-eval/src/labels.rs",
}
SENSITIVE_PATH = re.compile(
    r"(^|[/_.-])(security|sandbox|auth|authorization|permission[s]?|approval[s]?|"
    r"guard[s]?|signing|secret[s]?|framing|validate|validation)(?=$|[/_.-])"
)


def requires_full(head: str, labels: set[str]) -> bool:
    """Whether PR metadata requires the full suite regardless of its diff."""
    return (
        head.startswith((*TRAIN_PREFIXES, "security/"))
        or bool(FULL_LABELS.intersection(labels))
        or any(label.startswith(("security:", "security-")) for label in labels)
    )


def release_metadata(path: str) -> bool:
    """Whether a file can change a package version or the release notes."""
    name = Path(path).name
    return name in {"Cargo.toml", "Cargo.lock"} or name.startswith("CHANGELOG")


def sensitive(path: str) -> bool:
    """Whether the file participates in a known security boundary."""
    return (
        path in SENSITIVE_FILES
        or path.startswith(("crates/ratio-check/src/obligation/", "crates/ratio-eval/src/host/"))
        or SENSITIVE_PATH.search(path.lower()) is not None
    )


def classify(event_name: str, event_path: Path) -> str:
    """Read the Actions event and classify its complete PR diff."""
    if event_name == "merge_group":
        return "full"
    event = json.loads(event_path.read_text(encoding="utf-8"))
    if event_name == "push":
        return "existing" if event["ref"] == "refs/heads/experimental" else "full"
    if event_name != "pull_request":
        return "full"
    pr = event["pull_request"]
    labels = {label["name"].strip().lower() for label in pr["labels"]}
    base_ref, head_ref = pr["base"]["ref"], pr["head"]["ref"]
    if base_ref.startswith("release/"):
        if "full-ci" in labels:
            return "full"
        try:
            paths = changed_paths(pr)
        except (KeyError, TypeError, ValueError, OSError, subprocess.CalledProcessError):
            # Unknown paths may hold platform code; the Linux tests then run everything.
            return "quick-windows"
        windows = any(path in PLATFORM_FILES or platform_code(pr, path) for path in paths)
        return "quick-windows" if windows else "quick"
    if not base_ref or not head_ref or requires_full(head_ref, labels):
        return "full"
    if base_ref.startswith("train/") or (head_ref == "experimental" and base_ref == "main"):
        return "full"
    paths = changed_paths(pr)
    if not paths or any(sensitive(path) or release_metadata(path) for path in paths):
        return "full"
    return "existing"


def changed_paths(pr: dict) -> list[str]:
    """The paths a pull request changes. Raises when they cannot be read."""
    base, head = pr["base"]["sha"], pr["head"]["sha"]
    if not SHA.fullmatch(base) or not SHA.fullmatch(head):
        raise ValueError("not a commit id")
    # Treat a rename as deletion plus addition so moving a sensitive path still requires full CI.
    diff = subprocess.check_output(
        ["git", "diff", "--name-only", "--no-renames", "-z", f"{base}...{head}", "--"]
    )
    return [os.fsdecode(path) for path in diff.split(b"\0") if path]


def platform_code(pr: dict, path: str) -> bool:
    """Whether a changed Rust file or manifest holds platform code, before or after the change."""
    if not path.endswith((".rs", "Cargo.toml")):
        return False
    missing = 0
    for side in ("head", "base"):
        try:
            text = subprocess.check_output(["git", "show", f"{pr[side]['sha']}:{path}"])
        except (OSError, subprocess.CalledProcessError):
            missing += 1
            continue
        if PLATFORM_CODE.search(text.decode("utf-8", errors="replace")):
            return True
    # Neither side could be read: an unknown file may hold platform code.
    return missing == 2


def safe_classify(event_name: str, event_path: Path) -> str:
    """Run full CI when the event or its diff cannot be read."""
    try:
        return classify(event_name, event_path)
    except (KeyError, TypeError, AttributeError, ValueError, OSError, subprocess.CalledProcessError):
        return "full"


if __name__ == "__main__":
    print(safe_classify(os.environ["GITHUB_EVENT_NAME"], Path(os.environ["GITHUB_EVENT_PATH"])))

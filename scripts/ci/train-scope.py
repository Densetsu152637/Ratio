#!/usr/bin/env python3
"""Select the CI lane of an event: quick (Linux), existing or full.

Only pull requests targeting `main` may select the full or existing Rust/OS suites. Pull requests
to release or experimental branches use Linux quick checks only. Platform-specific release work
that does not require an OS test remains available through the normal release tooling. Promotion
dispatches select full scope in the trusted main workflow."""

import json
import os
import re
import subprocess
from pathlib import Path

TRAIN_PREFIXES = ("release/", "train/")
SHA = re.compile(r"[0-9a-f]{40}")
FULL_LABELS = {"security", "security-boundary", "full-ci", "release", "version-bump"}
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
    event = json.loads(event_path.read_text(encoding="utf-8"))
    if event_name == "push":
        return "full" if event.get("ref") == "refs/heads/main" else "quick"
    if event_name in {"schedule", "workflow_dispatch"}:
        return "full" if os.environ.get("GITHUB_REF") == "refs/heads/main" else "quick"
    if event_name == "merge_group":
        base = (event.get("merge_group") or {}).get("base_ref", "")
        return "full" if base in {"main", "refs/heads/main"} else "quick"
    if event_name != "pull_request":
        return "full"
    pr = event["pull_request"]
    base_ref = pr["base"]["ref"]
    if not base_ref:
        return "full"
    if base_ref != "main":
        return "quick"
    head_ref = pr["head"]["ref"]
    if not head_ref:
        return "full"
    labels = {label["name"].strip().lower() for label in pr["labels"]}
    if requires_full(head_ref, labels):
        return "full"
    if head_ref == "experimental":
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


def safe_classify(event_name: str, event_path: Path) -> str:
    """Run full CI when the event or its diff cannot be read."""
    try:
        return classify(event_name, event_path)
    except (KeyError, TypeError, AttributeError, ValueError, OSError, subprocess.CalledProcessError):
        return "full"


if __name__ == "__main__":
    print(safe_classify(os.environ["GITHUB_EVENT_NAME"], Path(os.environ["GITHUB_EVENT_PATH"])))

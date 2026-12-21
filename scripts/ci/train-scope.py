#!/usr/bin/env python3
"""Select quick CI only for ordinary node PRs into a versioned release branch."""

import json
import os
import re
import subprocess
from pathlib import Path

RELEASE_BRANCH = re.compile(r"release/[0-9]+\.[0-9]+\.[0-9]+")
SHA = re.compile(r"[0-9a-f]{40}")
FULL_LABELS = {"security", "security-boundary", "full-ci", "release", "version-bump"}
FULL_PREFIXES = (
    ".cargo/", ".config/", ".github/", "scripts/",
)
FULL_FILES = {
    ".gitattributes", "clippy.toml", "deny.toml",
    "rust-toolchain.toml", "rustfmt.toml",
}
SENSITIVE_PATH = re.compile(
    r"(^|[/_.-])(security|sandbox|auth|authorization|permission[s]?|approval[s]?|"
    r"guard[s]?|signing|secret[s]?|framing|validate|validation)(?=$|[/_.-])"
)


def requires_full(head: str, labels: set[str]) -> bool:
    """Whether PR metadata requires the full suite regardless of its diff."""
    return (
        head.startswith(("release/", "train/", "security/"))
        or bool(FULL_LABELS.intersection(labels))
        or any(label.startswith(("security:", "security-")) for label in labels)
    )


def release_metadata(path: str) -> bool:
    """Whether a file can change a package version or the release notes."""
    name = Path(path).name
    return name in {"Cargo.toml", "Cargo.lock"} or name.startswith("CHANGELOG")


def eligible_paths(paths: list[str]) -> bool:
    """Whether node CI can use the existing build and workflow configuration."""
    return not any(path.startswith(FULL_PREFIXES) or path in FULL_FILES for path in paths)


def sensitive(path: str) -> bool:
    """Whether the file participates in a known security boundary."""
    return (
        path.startswith(("crates/ratio-check/src/obligation/", "crates/ratio-eval/src/host/"))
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
    if not base_ref or not head_ref or requires_full(head_ref, labels):
        return "full"
    if head_ref == "experimental" and base_ref == "main":
        return "full"
    base, head = pr["base"]["sha"], pr["head"]["sha"]
    if not SHA.fullmatch(base) or not SHA.fullmatch(head):
        return "full"
    # Treat a rename as deletion plus addition so moving a sensitive path still requires full CI.
    diff = subprocess.check_output(
        ["git", "diff", "--name-only", "--no-renames", "-z", f"{base}...{head}", "--"]
    )
    paths = [os.fsdecode(path) for path in diff.split(b"\0") if path]
    if not paths or any(sensitive(path) or release_metadata(path) for path in paths):
        return "full"
    if RELEASE_BRANCH.fullmatch(base_ref):
        if head_ref in {"main", "experimental"} or not eligible_paths(paths):
            return "full"
        return "quick"
    return "existing"


def safe_classify(event_name: str, event_path: Path) -> str:
    """Run full CI when the event or its diff cannot be read."""
    try:
        return classify(event_name, event_path)
    except (KeyError, TypeError, AttributeError, ValueError, OSError, subprocess.CalledProcessError):
        return "full"


if __name__ == "__main__":
    print(safe_classify(os.environ["GITHUB_EVENT_NAME"], Path(os.environ["GITHUB_EVENT_PATH"])))

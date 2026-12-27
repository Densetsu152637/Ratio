#!/usr/bin/env python3
"""Check the licence: LICENSE is the AGPL + No AI License, the workspace declares
LicenseRef-AGPL-3.0-No-AI, and every crate inherits the workspace's licence. Usage: check-license.py [root]"""

import sys
import tomllib
from pathlib import Path


def main() -> int:
    root = Path(sys.argv[1] if len(sys.argv) > 1 else ".").resolve()
    problems = []

    license_text = (root / "LICENSE").read_text(encoding="utf-8")
    if not license_text.startswith("AGPL + No AI License"):
        problems.append("LICENSE does not start with `AGPL + No AI License`")
    if "GNU AFFERO GENERAL PUBLIC LICENSE\n                       Version 3, 19 November 2007" not in license_text:
        problems.append("LICENSE is missing the AGPL-3.0 text")
    if "No AI Vendors." not in license_text:
        problems.append("LICENSE is missing the No AI Vendors condition")

    workspace = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8"))
    if workspace.get("workspace", {}).get("package", {}).get("license") != "LicenseRef-AGPL-3.0-No-AI":
        problems.append("Cargo.toml: [workspace.package] license is not \"LicenseRef-AGPL-3.0-No-AI\"")

    manifests = sorted((root / "crates").glob("*/Cargo.toml"))
    if not manifests:
        problems.append("no crates found under crates/")
    for manifest in manifests:
        package = tomllib.loads(manifest.read_text(encoding="utf-8")).get("package", {})
        license_field = package.get("license")
        if license_field != {"workspace": True}:
            problems.append(f"{manifest.relative_to(root)}: license is {license_field!r}, not inherited from the workspace")

    for problem in problems:
        print(problem)
    print(f"Checked LICENSE and {len(manifests)} crate manifests: {len(problems)} problems.")
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())

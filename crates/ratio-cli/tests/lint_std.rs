//! `ratio lint` over the embedded profiles: every entry on the main conversation appends its
//! turn, none starts an unfinished task's brief again, and no other warning is left unexplained.

use std::path::Path;
use std::process::Command;

const PROFILES: [&str; 5] = [
    "default",
    "consul_escalation",
    "plan_execute_verify",
    "self_consistency",
    "tdd_fix",
];

#[test]
fn the_five_profiles_lint_without_a_warning() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    let mut problems = String::new();
    for profile in PROFILES {
        let output = Command::new(env!("CARGO_BIN_EXE_ratio"))
            .args(["lint", "--max-warnings", "0"])
            .arg(root.join(profile))
            .output()
            .expect("the ratio binary runs");
        if !output.status.success() {
            problems.push_str(profile);
            problems.push_str(":\n");
            problems.push_str(&String::from_utf8_lossy(&output.stdout));
            problems.push_str(&String::from_utf8_lossy(&output.stderr));
        }
    }
    assert!(problems.is_empty(), "{problems}");
}

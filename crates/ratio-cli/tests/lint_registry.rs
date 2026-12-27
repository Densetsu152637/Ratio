use std::process::Command;

const README: &str = include_str!("../../ratio-lint/README.md");

fn normalize_rows(table: &str) -> Vec<String> {
    table
        .lines()
        .map(|row| row.split_ascii_whitespace().collect::<Vec<_>>().join(" "))
        .collect()
}

#[test]
fn readme_rule_table_matches_lint_list() {
    let readme = README.replace("\r\n", "\n");
    let (_, table) = readme
        .split_once("## Rule table\n\n```text\n")
        .expect("the lint README has a fenced Rule table");
    let (table, _) = table
        .split_once("\n```\n")
        .expect("the rule table fence is closed");

    let output = Command::new(env!("CARGO_BIN_EXE_ratio"))
        .args(["lint", "--list"])
        .output()
        .expect("the ratio binary runs");
    assert!(
        output.status.success(),
        "ratio lint --list failed ({}): {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let listed = std::str::from_utf8(&output.stdout).expect("lint list output is UTF-8");
    assert_eq!(
        normalize_rows(table),
        normalize_rows(listed),
        "refresh the lint README Rule table from `ratio lint --list`"
    );
}

//! The Lite dialect is a strict subset (chapter 02, "Dialects"; R-HL/S10A, RS10A-L3): each
//! `conformance/dialect/run-*.ratio` program, run as written (`dialect: lite`) and with the field
//! removed (the full language), checks cleanly both ways, lowers to the same IR (the same IR and closure hashes),
//! charges the same steps and returns the same value, which its `// value:` line states.

mod support;

use std::fs;
use std::path::Path;

use ratio_eval::{Outcome, to_json_text};
use support::normal;

/// The program's hash, its steps and its value as JSON, running `main`.
fn observed(source: &str) -> (String, u64, String) {
    let program = support::program(source);
    let hash = format!(
        "{} {}",
        program.packages[0].hash_hex(),
        program.packages[0].closure_hash_hex()
    );
    let p = ratio_eval::prepare(&program).unwrap();
    let finished = support::run(&p, "main", Vec::new());
    let Outcome::Returned(v) = &finished.outcome else {
        panic!("main did not return: {source}");
    };
    (hash, finished.steps, to_json_text(&p, v))
}

#[test]
fn a_lite_program_runs_as_the_full_one_does() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../conformance/dialect");
    let mut ran = 0;
    for entry in fs::read_dir(&dir).unwrap().flatten() {
        let path = entry.path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if !name.starts_with("run-") || path.extension().is_none_or(|e| e != "ratio") {
            continue;
        }
        let lite = fs::read_to_string(&path).unwrap();
        let full = lite.replace(", dialect: lite", "");
        assert_ne!(
            lite, full,
            "{name}: no `dialect: lite` header field to remove"
        );
        let want = lite
            .lines()
            .find_map(|l| l.strip_prefix("// value: "))
            .unwrap_or_else(|| panic!("{name}: no `// value:` line"));
        let (lite_hash, lite_steps, lite_value) = observed(&lite);
        let (full_hash, full_steps, full_value) = observed(&full);
        assert_eq!(
            lite_hash, full_hash,
            "{name}: the dialect changed the IR hash"
        );
        assert_eq!(
            lite_steps, full_steps,
            "{name}: the dialect changed the steps"
        );
        assert_eq!(
            normal(&lite_value),
            normal(&full_value),
            "{name}: values differ"
        );
        assert_eq!(
            normal(&lite_value),
            normal(want),
            "{name}: not the stated value"
        );
        ran += 1;
    }
    assert!(
        ran >= 2,
        "expected the Lite run corpus, found {ran} program(s)"
    );
}

use std::sync::atomic::{AtomicUsize, Ordering};

use ratio_names::{Loader, MemoryRegistry, PackageId, PackageName, QualifiedName, RelPath, Source};

use super::journal::Cut;
use super::{Case, TestOptions, run};
use crate::tape::json;

const MIXED_CASE: &str = "private cache wall-clock restart";
static VERIFIED: AtomicUsize = AtomicUsize::new(0);

pub(super) fn observe(case: &Case, cut: &Cut) {
    if case.name != MIXED_CASE {
        return;
    }
    let mut lines = cut.prefix().lines();
    let last = lines.next_back().and_then(|line| json::parse(line).ok());
    let boundary = match last.as_ref().and_then(|line| line.str("ev")) {
        Some("cache_miss") if !lines.any(is_cache_done) => 1,
        Some("cache_done") => 2,
        Some("clock") if lines.any(is_cache_done) => 4,
        _ => 0,
    };
    VERIFIED.fetch_or(boundary, Ordering::Relaxed);
}

fn is_cache_done(line: &str) -> bool {
    json::parse(line).is_ok_and(|line| line.str("ev") == Some("cache_done"))
}

#[test]
fn cached_work_preserves_clock_readings_across_restart_cuts() {
    let package = PackageId::new(Source::User, PackageName::parse("app").unwrap());
    let path = RelPath::parse("main.ratio").unwrap();
    let mut registry = MemoryRegistry::new();
    registry.set_entry(&package, path.clone());
    let source = format!(
        r#"
test "{MIXED_CASE}" {{
    let first = time.now()
    let miss = cached("ordinary", || 7)
    let middle = time.now()
    let persistent = once("persistent", || 11)
    let hit = cached("ordinary", || 0)
    let last = time.now()
    eval.expect(first.micros == 1767225600000000, "before cache work")
    eval.expect(middle.micros == 1767225600003000, "after the first cache completion")
    eval.expect(last.micros == 1767225600008000, "after persistent cache work and a hit")
    eval.expect(miss == 7 and hit == 7 and persistent == 11, "expected cache results")
}}
"#
    );
    registry.add_file(&package, path, source.into_bytes());
    let builtin = MemoryRegistry::new();
    let loaded = Loader::new(&registry, &builtin).load(&QualifiedName::parse("user:app").unwrap());
    let checked = ratio_check::check(&loaded);
    let program = ratio_ir::lower_tests(&loaded, &checked).expect("lowers");
    let report = run(&program, "user:app", &TestOptions::default()).expect("runs");
    assert_eq!(report.passed, 1, "{}", report.to_json());
    assert_eq!(VERIFIED.load(Ordering::Relaxed), 7);
}

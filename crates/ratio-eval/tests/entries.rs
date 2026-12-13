//! Selecting an entry of the package the program was loaded for: a package and one it
//! imports may both have `main.ratio::turn`, and the host must reach the selected package's own
//! (`Prepared::find_root`), whatever `Prepared::find` resolves the shared name to.

use std::sync::Arc;

use ratio_eval::{CancelToken, Limits, Outcome, Prepared, Value};
use ratio_names::{
    Loader, Lookup, MemoryRegistry, PackageId, PackageName, QualifiedName, RelPath, Source,
};

const EMPEROR: &str = r#"
import std:consul

fn turn() -> Str { "emperor" }

fn advice() -> Str { consul.turn() }
"#;

const CONSUL: &str = r#"meta { version: "1.0.0" }

pub fn turn() -> Str { "consul" }
"#;

/// `std:emperor` (selected), which imports `std:consul`; both have `main.ratio::turn`.
fn prepared() -> Arc<Prepared> {
    let registry = MemoryRegistry::new();
    let mut builtin = MemoryRegistry::new();
    let rel = RelPath::parse("main.ratio").unwrap();
    for (name, text) in [("emperor", EMPEROR), ("consul", CONSUL)] {
        let id = PackageId::new(Source::Std, PackageName::parse(name).unwrap());
        builtin.set_entry(&id, rel.clone());
        builtin.add_file(&id, rel.clone(), text.as_bytes().to_vec());
    }
    let q = QualifiedName {
        lookup: Lookup::In(Source::Std),
        name: PackageName::parse("emperor").unwrap(),
        range: None,
    };
    let loaded = Loader::new(&registry, &builtin).load(&q);
    assert!(loaded.is_clean(), "{:?}", loaded.diagnostics);
    let checked = ratio_check::check(&loaded);
    assert!(
        checked.is_clean(),
        "{:?}",
        checked
            .diagnostics
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
    );
    ratio_eval::prepare(&ratio_ir::lower(&loaded, &checked).unwrap()).unwrap()
}

fn returned(p: &Arc<Prepared>, entry: ratio_eval::Entry) -> String {
    let eval = ratio_eval::evaluate(
        Arc::clone(p),
        entry,
        Vec::<Value>::new(),
        Limits::default(),
        CancelToken::new(),
    )
    .expect("starts");
    match ratio_eval::block_on(eval).outcome {
        Outcome::Returned(v) => v.as_text().unwrap_or_default().to_owned(),
        Outcome::Raised(e) => panic!("raised {}", e.kind(p)),
    }
}

#[test]
fn the_root_package_s_entry_is_found_over_an_imported_namesake() {
    let p = prepared();
    assert_eq!(p.root_package(), Some("std:emperor"));
    let own = p.find_root("main.ratio", "turn").expect("the root's turn");
    assert_eq!(returned(&p, own), "emperor");
    // The imported package's entry is still reachable by its package.
    let theirs = p
        .find_in("std:consul", "main.ratio", "turn")
        .expect("consul's turn");
    assert_eq!(returned(&p, theirs), "consul");
    // An item only the import has is not the root's.
    assert!(p.find_root("main.ratio", "missing").is_none());
    assert!(p.find_root("main.ratio", "advice").is_some());
}

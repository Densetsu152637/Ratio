//! Stage 23 (Ratio's part): the built-in packages. The embedding mechanism is exercised on a
//! fixture tree (`tests/fixtures/std/`, which the build script turns into the same kind of table
//! as `std/`), and every package of the real `std/` is loaded and checked as `std:<name>`.

#[path = "../build/embed.rs"]
mod embed;

use std::fs;
use std::path::{Path, PathBuf};

use ratio::{
    Loader, MemoryRegistry, PackageName, QualifiedName, Registry, RegistryError, RelPath, Source,
    StdFile, StdPackage, StdRegistry,
};

// The table the build script generated from `tests/fixtures/std/`.
include!(concat!(env!("OUT_DIR"), "/fixture_table.rs"));

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Loads `std:<name>` from `registry` and checks it; returns what went wrong, one line each
/// (errors only: a warning is the package author's to weigh).
fn problems(registry: StdRegistry, name: &str) -> Vec<String> {
    let host = MemoryRegistry::new();
    let packages = Loader::new(&host, &registry);
    let qualified = QualifiedName::parse(&format!("std:{name}")).expect("a std name");
    let loaded = packages.load(&qualified);
    let mut found: Vec<String> = Vec::new();
    for module in &loaded.modules {
        for d in &module.syntax {
            found.push(format!("{}: {d:?}", module.path));
        }
    }
    for d in &loaded.diagnostics {
        if !d.code.is_warning() {
            found.push(d.to_string());
        }
    }
    if loaded.entry.is_none() {
        found.push(format!("std:{name} did not load"));
        return found;
    }
    let checked = ratio::check(&loaded);
    found.extend(checked.internal_errors().iter().cloned());
    for d in &checked.diagnostics {
        if !d.code.is_warning() {
            let file = loaded
                .module(d.module)
                .map_or_else(String::new, |m| m.path.to_string());
            found.push(format!(
                "{file}:{}:{}: {} {}",
                d.span.line, d.span.col, d.code, d.message
            ));
        }
    }
    found
}

fn scratch(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ratio-builtin-{label}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn the_fixture_table_holds_its_packages_and_ratio_files_in_order() {
    let names: Vec<&str> = FIXTURE_TABLE.iter().map(|p| p.name).collect();
    assert_eq!(names, ["alpha", "beta"]);
    let alpha = &FIXTURE_TABLE[0];
    let paths: Vec<&str> = alpha.files.iter().map(|f| f.path).collect();
    assert_eq!(
        paths,
        ["main.ratio", "sub/helper.ratio"],
        "notes.txt is not embedded"
    );
    let on_disk =
        fs::read_to_string(repo().join("crates/ratio/tests/fixtures/std/alpha/sub/helper.ratio"))
            .unwrap();
    assert_eq!(alpha.file("sub/helper.ratio").unwrap().source, on_disk);
    assert!(alpha.file("notes.txt").is_none());
    assert_eq!(alpha.qualified_name(), "std:alpha");
    assert_eq!(
        alpha.version().map(|v| v.to_string()).as_deref(),
        Some("1.2.3")
    );
}

#[test]
fn a_fixture_package_loads_and_checks_through_the_registry_with_a_std_import() {
    let registry = StdRegistry::over(FIXTURE_TABLE);
    for name in ["alpha", "beta"] {
        assert_eq!(problems(registry, name), Vec::<String>::new(), "std:{name}");
    }
    for package in FIXTURE_TABLE {
        let entry = package.entry().unwrap();
        assert_eq!(
            ratio::std_manifest_problems(package.name, entry.source),
            Vec::<String>::new()
        );
    }
}

#[test]
fn the_registry_answers_only_for_std_and_honours_the_size_limit() {
    let registry = StdRegistry::over(FIXTURE_TABLE);
    let alpha = PackageName::parse("alpha").unwrap();
    let main = RelPath::parse("main.ratio").unwrap();
    assert_eq!(registry.find(&Source::Std, &alpha), Ok(Some(main.clone())));
    for other in [Source::User, Source::Project] {
        assert_eq!(registry.find(&other, &alpha), Ok(None), "{other}");
    }
    let missing = PackageName::parse("missing").unwrap();
    assert_eq!(registry.find(&Source::Std, &missing), Ok(None));
    let id = ratio::PackageId::new(Source::Std, alpha.clone());
    let bytes = registry.read(&id, &main, usize::MAX).unwrap();
    assert_eq!(bytes, FIXTURE_TABLE[0].files[0].source.as_bytes());
    assert_eq!(registry.read(&id, &main, 3), Err(RegistryError::TooLarge));
    let not_std = ratio::PackageId::new(Source::User, alpha);
    assert_eq!(
        registry.read(&not_std, &main, usize::MAX),
        Err(RegistryError::NotFound)
    );
    let absent = RelPath::parse("absent.ratio").unwrap();
    assert_eq!(
        registry.read(&id, &absent, usize::MAX),
        Err(RegistryError::NotFound)
    );
}

#[test]
fn an_empty_table_works() {
    static EMPTY: &[StdPackage] = &[];
    let registry = StdRegistry::over(EMPTY);
    let name = PackageName::parse("default").unwrap();
    assert_eq!(registry.find(&Source::Std, &name), Ok(None));
    assert!(
        !problems(registry, "default").is_empty(),
        "std:default is not found"
    );
    // The generator over a folder with no package in it, and over no folder at all.
    let dir = scratch("empty");
    fs::write(dir.join("README.md"), "not a package").unwrap();
    let none = embed::scan(&dir).unwrap();
    assert_eq!(none.len(), 0);
    assert_eq!(
        embed::render("T", &none),
        "pub static T: &[StdPackage] = &[\n];\n"
    );
    assert_eq!(embed::scan(&dir.join("absent")).unwrap().len(), 0);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_generator_refuses_a_bad_name_a_missing_entry_and_names_files_by_path() {
    let dir = scratch("bad");
    fs::create_dir_all(dir.join("ok/deep")).unwrap();
    fs::write(dir.join("ok/main.ratio"), "").unwrap();
    fs::write(dir.join("ok/deep/more.ratio"), "").unwrap();
    fs::write(dir.join("ok/ignored.md"), "").unwrap();
    let found = embed::scan(&dir).unwrap();
    assert_eq!(found.len(), 1);
    let paths: Vec<&str> = found[0].files.iter().map(|(p, _)| p.as_str()).collect();
    assert_eq!(paths, ["deep/more.ratio", "main.ratio"]);
    let text = embed::render("T", &found);
    assert!(text.contains("name: \"ok\""), "{text}");
    assert!(text.contains("path: \"deep/more.ratio\""), "{text}");
    fs::create_dir_all(dir.join("no-entry")).unwrap();
    let err = embed::scan(&dir).unwrap_err();
    assert!(err.contains("not a package name"), "{err}");
    fs::remove_dir_all(dir.join("no-entry")).unwrap();
    // A keyword and a device name are refused as `PackageName::parse` refuses them.
    for bad in ["fn", "con"] {
        fs::create_dir_all(dir.join(bad)).unwrap();
        let err = embed::scan(&dir).unwrap_err();
        assert!(err.contains("not a package name"), "{bad}: {err}");
        fs::remove_dir_all(dir.join(bad)).unwrap();
    }
    fs::create_dir_all(dir.join("lonely")).unwrap();
    let err = embed::scan(&dir).unwrap_err();
    assert!(err.contains("no main.ratio"), "{err}");
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_manifest_rules_name_what_is_wrong() {
    let good = "meta { name: \"std:x\", version: \"1.0.0\", description: \"d\" }\n";
    assert_eq!(
        ratio::std_manifest_problems("x", good),
        Vec::<String>::new()
    );
    let found = ratio::std_manifest_problems("y", good);
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].contains("std:y"), "{found:?}");
    assert_eq!(
        ratio::std_manifest_problems("x", "pub fn f() -> Int { 1 }\n").len(),
        1
    );
    let bare = "meta { name: \"x\", version: \"1\" }\n";
    assert_eq!(ratio::std_manifest_problems("x", bare).len(), 3);
}

#[test]
fn the_embedded_table_is_what_std_holds_and_every_package_checks() {
    let root = repo().join("std");
    let on_disk = embed::scan(&root).expect("std/ scans");
    let embedded = ratio::std_packages();
    let names = |names: Vec<&str>| names.join(",");
    assert_eq!(
        names(on_disk.iter().map(|p| p.name.as_str()).collect()),
        names(embedded.iter().map(|p| p.name).collect()),
        "the library was built from a different std/"
    );
    let mut failures = Vec::new();
    for (disk, package) in on_disk.iter().zip(embedded) {
        assert_eq!(
            disk.files.len(),
            package.files.len(),
            "std:{}",
            package.name
        );
        for ((rel, path), file) in disk.files.iter().zip(package.files) {
            assert_eq!(rel, file.path);
            assert_eq!(fs::read_to_string(path).unwrap(), file.source, "{rel}");
            assert!(RelPath::parse(rel).is_ok(), "{rel} is not a package path");
        }
        assert!(
            PackageName::parse(package.name).is_ok(),
            "std/{} is no package name",
            package.name
        );
        let entry = package
            .entry()
            .unwrap_or_else(|| panic!("std:{} has no main.ratio", package.name));
        for m in ratio::std_manifest_problems(package.name, entry.source) {
            failures.push(format!("std:{}: {m}", package.name));
        }
        for p in problems(StdRegistry::embedded(), package.name) {
            failures.push(format!("std:{}: {p}", package.name));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn a_package_can_be_built_by_hand() {
    static FILES: &[StdFile] = &[StdFile {
        path: "main.ratio",
        source: "meta { version: \"2.0.0\" }\n",
    }];
    let package = StdPackage {
        name: "hand",
        files: FILES,
    };
    assert_eq!(
        package.version().map(|v| v.to_string()).as_deref(),
        Some("2.0.0")
    );
    assert_eq!(package.id().unwrap().to_string(), "std:hand");
}

/// Slice T: a package's `fixtures/*.json` and `golden/*.txt` are embedded by name, read-only,
/// beside its sources; other files there are not, and a name `ratio test` could not read is
/// refused at build time.
#[test]
fn the_generator_embeds_fixtures_and_goldens_by_name() {
    let dir = scratch("data");
    fs::create_dir_all(dir.join("ok/fixtures")).unwrap();
    fs::create_dir_all(dir.join("ok/golden")).unwrap();
    fs::write(dir.join("ok/main.ratio"), "").unwrap();
    fs::write(dir.join("ok/fixtures/input.json"), "{}").unwrap();
    fs::write(dir.join("ok/fixtures/notes.md"), "not a fixture").unwrap();
    fs::write(dir.join("ok/golden/out.txt"), "text\n").unwrap();
    let found = embed::scan(&dir).unwrap();
    let names = |l: &[(String, std::path::PathBuf)]| -> Vec<String> {
        l.iter().map(|(n, _)| n.clone()).collect()
    };
    assert_eq!(names(&found[0].fixtures), ["input"]);
    assert_eq!(names(&found[0].goldens), ["out"]);
    let text = embed::render_data("D", &found);
    assert!(text.contains("package: \"ok\""), "{text}");
    assert!(text.contains("path: \"input\""), "{text}");
    assert!(text.contains("path: \"out\""), "{text}");
    assert_eq!(
        embed::render_data("D", &[]),
        "pub static D: &[StdData] = &[\n];\n"
    );
    fs::write(dir.join("ok/fixtures/Bad.json"), "{}").unwrap();
    let err = embed::scan(&dir).unwrap_err();
    assert!(err.contains("cannot name a fixture"), "{err}");
    fs::remove_dir_all(&dir).unwrap();
    // The library's own table is std/'s.
    let on_disk = embed::scan(&repo().join("std")).expect("std/ scans");
    let data = ratio::test::std_data();
    assert_eq!(on_disk.len(), data.len());
    for (disk, d) in on_disk.iter().zip(data) {
        assert_eq!(disk.name, d.package);
        assert_eq!(
            names(&disk.fixtures),
            d.fixtures
                .iter()
                .map(|f| f.path.to_owned())
                .collect::<Vec<_>>()
        );
        assert_eq!(
            names(&disk.goldens),
            d.goldens
                .iter()
                .map(|f| f.path.to_owned())
                .collect::<Vec<_>>()
        );
    }
}

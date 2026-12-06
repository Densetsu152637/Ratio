//! The stated analysis's safe defaults (chapter 03, *Stated values*): a built-in the checker's
//! haystack table does not name makes stated quotes, and a built-in with a function parameter
//! the callback table does not name gives that function stated parameters. Each case registers a
//! test built-in beside the standard ones, then the same program over a built-in with a row.

use ratio_check::Code;
use ratio_names::{
    Loaded, Loader, MemoryRegistry, PackageId, PackageName, QualifiedName, RelPath, Source,
};

fn load(source: &str) -> Loaded {
    let package = PackageId::new(Source::User, PackageName::parse("app").unwrap());
    let main = RelPath::parse("main.ratio").unwrap();
    let mut registry = MemoryRegistry::new();
    registry.set_entry(&package, main.clone());
    registry.add_file(&package, main, source.as_bytes().to_vec());
    let builtin = MemoryRegistry::new();
    let loaded = Loader::new(&registry, &builtin).load(&QualifiedName::parse("user:app").unwrap());
    assert!(loaded.is_clean(), "{:?}", loaded.diagnostics);
    loaded
}

/// The test built-ins: a pure quote-maker with no haystack row, and a pure callback built-in
/// with no callback row.
const PROBES: &[(&str, &str)] = &[(
    "text",
    r"
@pure fn probe_quote<S>(source: S) -> Quote? {}
@pure fn probe_apply<T, U>(x: T, f: fn(T) -> U) -> U {}
",
)];

/// The `(line, code)` of each diagnostic of `source`, checked with the probes.
fn diagnostics(source: &str) -> Vec<(u32, Code)> {
    let checked = ratio_check::testing::check_with_builtins(&load(source), PROBES);
    assert!(
        checked.internal_errors().is_empty(),
        "{:?}",
        checked.internal_errors()
    );
    checked
        .diagnostics
        .iter()
        .map(|d| (d.span.line, d.code))
        .collect()
}

#[test]
fn a_quote_maker_without_a_haystack_row_makes_stated_quotes() {
    let probe = "fn f() -> Computed<Float> {\n  let q = ensure(text.probe_quote(\"1 2\"), \"none\")\n  formal.eval::<Float>(expr, \"q\", { q: q })\n}\n";
    assert_eq!(diagnostics(probe), vec![(3, Code::StatedInput)]);
    // The same over `text.locate`, whose row names its `source`: program text is not stated.
    let located = "fn f() -> Computed<Float> {\n  let q = ensure(text.locate(\"1 2\", \"1\"), \"none\")\n  formal.eval::<Float>(expr, \"q\", { q: q })\n}\n";
    assert_eq!(diagnostics(located), vec![]);
}

#[test]
fn a_callback_built_in_without_a_row_gives_stated_parameters() {
    // Over program data, the probe's closure parameter is stated, and so is its result.
    let probe = "fn f() -> Float {\n  text.probe_apply(2.0, |x| formal.eval::<Float>(expr, \"x\", { x: x }).value)\n}\n";
    assert_eq!(diagnostics(probe), vec![(2, Code::StatedInput)]);
    let result = "fn f() -> Computed<Float> {\n  let y = text.probe_apply(2.0, |x| 1.0)\n  formal.eval::<Float>(expr, \"y\", { y: y })\n}\n";
    assert_eq!(diagnostics(result), vec![(3, Code::StatedInput)]);
    // `list.sort_by` has a row: its key's parameter is an element of the program's list.
    let row = "fn f() -> Computed<Float> {\n  let ys = list.sort_by([2.0, 1.0], |x| formal.eval::<Float>(expr, \"x\", { x: x }).value)\n  formal.eval::<Float>(expr, \"sum(ys)\", { ys: ys })\n}\n";
    assert_eq!(diagnostics(row), vec![]);
}

#[test]
fn the_stated_bits_are_exposed_beside_the_tables() {
    let source = "type R = { n: Float }\nfn f(p: Prompt) -> Float {\n  let r = model.generate_as::<R>(p)\n  r.n + 1.0\n}\n";
    let loaded = load(source);
    let checked = ratio_check::check(&loaded);
    let start = source.find("r.n + 1.0").unwrap();
    let key = ratio_check::Key {
        start,
        end: start + "r.n + 1.0".len(),
    };
    let stated = checked.tables[0].stated.get(&key).copied().unwrap();
    assert!(stated.value);
    let p = source.find("(p)").unwrap() + 1;
    let at_param = checked.tables[0].stated.get(&ratio_check::Key {
        start: p,
        end: p + 1,
    });
    assert!(at_param.is_some_and(|s| s.from_params && !s.value));
}

#[test]
fn an_imported_pub_fn_is_checked_at_the_importers_call() {
    // Which parameters of a `pub fn` reach a formal evaluation is part of what its package
    // exports: the importer's call with a stated argument is refused, one with a program value
    // is not.
    let app = PackageId::new(Source::User, PackageName::parse("app").unwrap());
    let lib = PackageId::new(Source::User, PackageName::parse("formulas").unwrap());
    let main = RelPath::parse("main.ratio").unwrap();
    let mut registry = MemoryRegistry::new();
    registry.set_entry(&lib, main.clone());
    registry.add_file(
        &lib,
        main.clone(),
        b"meta { version: \"1.0.0\" }\n\npub fn twice(x: Float) -> Computed<Float> {\n  formal.eval::<Float>(expr, \"2 * x\", { x: x })\n}\n".to_vec(),
    );
    let source = "import user:formulas\n\ntype Reply = { total: Float }\n\nfn calls(p: Prompt) -> Float {\n  let r = model.generate_as::<Reply>(p)\n  let ok = formulas.twice(2.0)\n  let bad = formulas.twice(r.total)\n  ok.value + bad.value\n}\n";
    registry.set_entry(&app, main.clone());
    registry.add_file(&app, main, source.as_bytes().to_vec());
    let builtin = MemoryRegistry::new();
    let loaded = Loader::new(&registry, &builtin).load(&QualifiedName::parse("user:app").unwrap());
    assert!(loaded.is_clean(), "{:?}", loaded.diagnostics);
    let checked = ratio_check::check(&loaded);
    let found: Vec<(String, u32, u32, Code)> = checked
        .diagnostics
        .iter()
        .map(|d| {
            let file = loaded.module(d.module).unwrap();
            (
                format!("{:?}", file.package),
                d.span.line,
                d.span.col,
                d.code,
            )
        })
        .collect();
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(
        (found[0].1, found[0].2, found[0].3),
        (8, 28, Code::StatedInput)
    );
    assert!(found[0].0.contains("app"), "{found:?}");
}

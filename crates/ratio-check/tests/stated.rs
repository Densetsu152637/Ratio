//! The stated analysis's safe defaults (chapter 03, *Stated values*): a built-in the checker's
//! haystack table does not name makes stated quotes, and a built-in with a function parameter
//! the callback table does not name gives that function stated parameters. Each case registers a
//! test built-in beside the standard ones, then the same program over a built-in with a row.

use std::fmt::Write as _;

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

/// `(line, code)` of each diagnostic, from a checked program.
fn found(checked: &ratio_check::Checked) -> Vec<(u32, Code)> {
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

/// A function whose stated bits take more walks to settle than an item gets: twelve `var`s
/// copied backwards, so each walk carries the parameter's bit one step further.
fn churn() -> String {
    let mut s = String::from("fn churn(x: Float) -> Float {\n");
    for i in 0..12 {
        let _ = writeln!(s, "  var a{i} = 0.0");
    }
    for i in 0..11 {
        let _ = writeln!(s, "  a{i} = a{}", i + 1);
    }
    s.push_str("  a11 = x\n  1.0\n}\n");
    s
}

#[test]
fn an_item_that_does_not_settle_exports_a_closed_summary() {
    // Its result is stated, and every parameter reaches an input of a formal evaluation.
    let mut source = String::from("type Reply = { total: Float }\n");
    source.push_str(&churn());
    let caller_line = u32::try_from(source.lines().count()).unwrap() + 1;
    source.push_str(
        "fn caller(p: Prompt) -> Computed<Float> {\n  let r = model.generate_as::<Reply>(p)\n  let y = churn(2.0)\n  let z = churn(r.total)\n  formal.eval::<Float>(expr, \"y\", { y: y })\n}\n",
    );
    assert_eq!(
        found(&ratio_check::check(&load(&source))),
        vec![
            (caller_line + 3, Code::StatedInput),
            (caller_line + 4, Code::StatedInput)
        ]
    );
    // A program that makes no formal evaluation has nothing to reach: no `C0058` floods it.
    let mut quiet = String::from("type Reply = { total: Float }\n");
    quiet.push_str(&churn());
    quiet.push_str("fn caller(p: Prompt) -> Float {\n  let r = model.generate_as::<Reply>(p)\n  churn(r.total)\n}\n");
    assert_eq!(found(&ratio_check::check(&load(&quiet))), vec![]);
}

#[test]
fn a_call_graph_past_its_budget_fails_closed_only_where_formal_evaluation_is_made() {
    let source = "type Reply = { total: Float }\nfn twice(x: Float) -> Float {\n  x * 2.0\n}\nfn caller(p: Prompt) -> Computed<Float> {\n  let r = model.generate_as::<Reply>(p)\n  let y = twice(r.total)\n  formal.eval::<Float>(expr, \"1\", {})\n}\n";
    let loaded = load(source);
    // Within its budget, `twice`'s parameter reaches nothing.
    assert_eq!(found(&ratio_check::check(&loaded)), vec![]);
    // Past it, every parameter reaches an input.
    assert_eq!(
        found(&ratio_check::testing::check_with_stated_budget(&loaded, 1)),
        vec![(7, Code::StatedInput)]
    );
    // Without a formal evaluation anywhere, giving up refuses nothing.
    let quiet = load(
        "type Reply = { total: Float }\nfn twice(x: Float) -> Float {\n  x * 2.0\n}\nfn caller(p: Prompt) -> Float {\n  let r = model.generate_as::<Reply>(p)\n  twice(r.total)\n}\n",
    );
    assert_eq!(
        found(&ratio_check::testing::check_with_stated_budget(&quiet, 1)),
        vec![]
    );
}

#[test]
fn a_named_prompt_past_the_budget_has_stated_sections() {
    // A named prompt's section over a model's reply grounds a stated quote, within the budget
    // and past it: giving up must not drop the prompt's sections (past it, the argument also
    // reaches an input, as every parameter does).
    let source = "type Note = { text: Str }\ntype Figures = { a: Quote, b: Quote }\nprompt copy_from(doc: Untrusted<Str>) {\n  instruct \"Copy the two figures.\"\n  data doc as \"doc\"\n}\nfn over_reply(p: Prompt) -> Computed<Float> {\n  let r = model.generate_as::<Note>(p)\n  let f = model.generate_as::<Figures>(copy_from(r.text), { quote: { ground: [\"doc\"] } })\n  formal.eval::<Float>(expr, \"a\", { a: f.a })\n}\n";
    let loaded = load(source);
    assert_eq!(
        found(&ratio_check::check(&loaded)),
        vec![(10, Code::StatedInput)]
    );
    assert_eq!(
        found(&ratio_check::testing::check_with_stated_budget(&loaded, 1)),
        vec![(9, Code::StatedInput), (10, Code::StatedInput)]
    );
}

#[test]
fn a_harness_of_another_package_returns_a_stated_computed() {
    // A harness's `Computed` composes inside its package (`ok-stated-evidence`); from another
    // package its body is not the caller's to see, so its result stays stated.
    let app = PackageId::new(Source::User, PackageName::parse("app").unwrap());
    let lib = PackageId::new(Source::User, PackageName::parse("verdicts").unwrap());
    let main = RelPath::parse("main.ratio").unwrap();
    let mut registry = MemoryRegistry::new();
    registry.set_entry(&lib, main.clone());
    registry.add_file(
        &lib,
        main.clone(),
        b"meta { version: \"1.0.0\" }\n\npub harness always() -> Computed<Bool> {\n  formal.eval::<Bool>(expr, \"1 > 0\", {})\n}\n".to_vec(),
    );
    let source = "import user:verdicts\n\nfn uses() -> Computed<Bool> {\n  let v = verdicts.always()\n  formal.eval::<Bool>(expr, \"v\", { v: v })\n}\n";
    registry.set_entry(&app, main.clone());
    registry.add_file(&app, main, source.as_bytes().to_vec());
    let builtin = MemoryRegistry::new();
    let loaded = Loader::new(&registry, &builtin).load(&QualifiedName::parse("user:app").unwrap());
    assert!(loaded.is_clean(), "{:?}", loaded.diagnostics);
    assert_eq!(
        found(&ratio_check::check(&loaded)),
        vec![(5, Code::StatedInput)]
    );
}

#[test]
fn a_ten_thousand_statement_program_checks_within_the_limit() {
    // F2's acceptance check: the stated analysis stays linear. A hundred functions of a hundred
    // statements each, every one calling the one before with a value its parameter computed
    // (so the reach crosses the whole call graph), and two stated inputs to find.
    let mut source = String::from("type Reply = { total: Float, flag: Bool }\n");
    for k in 0..100 {
        let _ = writeln!(source, "fn f{k}(x: Float, p: Prompt) -> Float {{");
        source.push_str("  var a = x\n  var c = 1.0\n");
        for i in 0..31 {
            let _ = writeln!(
                source,
                "  let b{i} = a + {i}.0\n  a = b{i} * 2.0\n  c = c + 1.0"
            );
        }
        source.push_str("  let r = model.generate_as::<Reply>(p)\n");
        source.push_str("  let g = if r.flag { c } else { a }\n");
        source.push_str("  let e = formal.eval::<Float>(expr, \"v + w\", { v: a, w: c })\n");
        if k == 0 {
            source.push_str(
                "  let t = formal.eval::<Float>(expr, \"t\", { t: r.total })\n  e.value\n}\n",
            );
        } else {
            let _ = writeln!(source, "  f{}(a, p) + e.value\n}}", k - 1);
        }
    }
    source.push_str("fn top(p: Prompt) -> Float {\n  let r = model.generate_as::<Reply>(p)\n  f99(r.total, p)\n}\n");
    let statements = source.lines().filter(|l| l.starts_with("  ")).count();
    assert!(statements >= 9_800, "{statements}");
    let loaded = load(&source);
    let start = std::time::Instant::now();
    let checked = ratio_check::check(&loaded);
    let took = start.elapsed();
    // The checker's performance tests allow 20 seconds; a slow runner keeps a wide margin.
    assert!(
        took < std::time::Duration::from_secs(20),
        "checking took {took:?}"
    );
    let stated: Vec<(u32, Code)> = found(&checked)
        .into_iter()
        .filter(|(_, c)| *c == Code::StatedInput)
        .collect();
    assert_eq!(stated.len(), 2, "{stated:?}");
}

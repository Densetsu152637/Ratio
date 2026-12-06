//! The functional syntax of slice F lowers to the Core IR a program writing out its desugared
//! form lowers to: no IR node of its own, so the package hash of a program written with the
//! sugar equals the hash of the same program written out.

use ratio_ir::{Program, canon};
use ratio_names::{Loader, MemoryRegistry, PackageId, PackageName, QualifiedName, RelPath, Source};

fn lower(source: &str) -> Program {
    let package = PackageId::new(Source::User, PackageName::parse("app").unwrap());
    let main = RelPath::parse("main.ratio").unwrap();
    let mut registry = MemoryRegistry::new();
    registry.set_entry(&package, main.clone());
    registry.add_file(&package, main, source.as_bytes().to_vec());
    let builtin = MemoryRegistry::new();
    let loaded = Loader::new(&registry, &builtin).load(&QualifiedName::parse("user:app").unwrap());
    assert!(loaded.is_clean(), "{source}\n{:?}", loaded.diagnostics);
    let checked = ratio_check::check(&loaded);
    assert!(
        checked.is_clean(),
        "{source}\n{:?}",
        checked
            .diagnostics
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
    );
    ratio_ir::lower(&loaded, &checked).unwrap()
}

/// The canonical text of the program's package.
fn text(source: &str) -> String {
    canon::canonical_text(&lower(source), 0).expect("a canonical text")
}

fn same(sugar: &str, written: &str) {
    let (a, b) = (text(sugar), text(written));
    assert_eq!(a, b, "\n  sugar:   {sugar}\n  written: {written}");
    assert_eq!(
        lower(sugar).packages[0].hash,
        lower(written).packages[0].hash
    );
}

const HELPERS: &str = r#"
fn f(x: Int) -> Result<Int> { Ok { value: x + 1 } }
fn g(a: Int) -> Result<Int> { if a > 2 { Err { error: fail("b", "b") } } else { Ok { value: a * 2 } } }
fn h(b: Int) -> Int { b - 1 }
fn add(a: Int, b: Int) -> Int { a + b }
"#;

fn with_helpers(body: &str) -> String {
    format!("{HELPERS}\n{body}\n")
}

#[test]
fn comprehensions_are_their_calls() {
    same(
        "fn m(xs: [Int]) -> [Int] { [x * 2 for x in xs] }",
        "fn m(xs: [Int]) -> [Int] { list.map(xs, |x| x * 2) }",
    );
    // `list.comprehend` is internal (programs cannot name it): the condition and the element
    // are its two closures, and two `if`s join with `and`.
    let t = text("fn m(xs: [Int]) -> [Int] { [x * 2 for x in xs if x > 1 if x < 9] }");
    assert!(t.contains("list.comprehend"), "{t}");
    assert!(t.contains("(and "), "{t}");
    same(
        "fn m(xs: [Int], ys: [Int]) -> [(Int, Int)] { [(a, b) for a in xs for b in ys] }",
        "fn m(xs: [Int], ys: [Int]) -> [(Int, Int)] { list.flat_map(xs, |a| list.map(ys, |b| (a, b))) }",
    );
    same(
        "fn m(n: Int) -> [Int] { [i for i in 0..n] }",
        "fn m(n: Int) -> [Int] { list.map(list.range(0, n), |i| i) }",
    );
    same(
        "fn m(d: Map<Str, Int>) -> [Int] { [v for (_, v) in d] }",
        "fn m(d: Map<Str, Int>) -> [Int] { list.map(map.entries(d), |(_, v)| v) }",
    );
}

#[test]
fn placeholders_are_closures() {
    same(
        "fn m(xs: [Int]) -> [Int] { xs.map(_ + 1) }",
        "fn m(xs: [Int]) -> [Int] { xs.map(|a| a + 1) }",
    );
    same(
        &with_helpers("fn m(xs: [Int]) -> [Int] { xs.map(add(_, 2)) }"),
        &with_helpers("fn m(xs: [Int]) -> [Int] { xs.map(|a| add(a, 2)) }"),
    );
    same(
        "fn m(xs: [Int]) -> [Int] { xs |> list.take(_, 3) }",
        "fn m(xs: [Int]) -> [Int] { xs |> (|a| list.take(a, 3)) }",
    );
}

#[test]
fn method_stages_are_method_calls() {
    same(
        "fn m(xs: [Int]) -> Int { xs |> .filter(|x| x > 1) |> .len() }",
        "fn m(xs: [Int]) -> Int { xs.filter(|x| x > 1).len() }",
    );
}

#[test]
fn where_bindings_open_the_body() {
    same(
        "fn m(r: Int) -> Int { a * b } where { let a = r + 1\n let b = a * 2 }",
        "fn m(r: Int) -> Int { let a = r + 1\n let b = a * 2\n a * b }",
    );
}

#[test]
fn propagate_and_chains_are_combinators() {
    same(
        &with_helpers("fn m(x: Int) -> Int { f(x)? }"),
        &with_helpers("fn m(x: Int) -> Int { either.or_raise(f(x)) }"),
    );
    // E-7: A (the chain block) is B (its combinators) exactly.
    same(
        &with_helpers("fn m(x: Int) -> Result<Int> { do { a <- f(x); b <- g(a); h(b) } }"),
        &with_helpers(
            "fn m(x: Int) -> Result<Int> { either.and_then(f(x), |a| either.and_then(g(a), |b| Ok { value: h(b) })) }",
        ),
    );
    same(
        &with_helpers(
            "fn m(x: Int) -> Result<Int> { do { let y = x + 1\n a <- f(y)\n let c = a * 2\n b <- g(c)\n h(b) } }",
        ),
        &with_helpers(
            "fn m(x: Int) -> Result<Int> { { let y = x + 1\n either.and_then(f(y), |a| { let c = a * 2\n either.and_then(g(c), |b| Ok { value: h(b) }) }) } }",
        ),
    );
    same(
        "fn m(x: Int?) -> Int? { do { a <- x; a + 1 } }",
        "fn m(x: Int?) -> Int? { maybe.and_then(x, |a| a + 1) }",
    );
}

#[test]
fn unwrap_or_is_coalescing() {
    same(
        "fn m(x: Int?) -> Int { x.unwrap_or(3) }",
        "fn m(x: Int?) -> Int { x ?? 3 }",
    );
    same(
        "fn m(x: Int?) -> Int { maybe.unwrap_or(x, 3) }",
        "fn m(x: Int?) -> Int { x ?? 3 }",
    );
}

#[test]
fn composition_evaluates_both_once() {
    same(
        "fn m(f: fn(Int) -> Int, g: fn(Int) -> Str) -> fn(Int) -> Str { f.then(g) }",
        "fn m(f: fn(Int) -> Int, g: fn(Int) -> Str) -> fn(Int) -> Str { { let a = f\n let b = g\n |x| b(a(x)) } }",
    );
    same(
        "fn m(f: fn(Int) -> Int, g: fn(Int) -> Str) -> fn(Int) -> Str { g.compose(f) }",
        "fn m(f: fn(Int) -> Int, g: fn(Int) -> Str) -> fn(Int) -> Str { { let b = g\n let a = f\n |x| b(a(x)) } }",
    );
}

/// Loads and checks `source`: whether it checks clean, and every diagnostic code.
fn check_codes(source: &str) -> (bool, Vec<String>, Option<ratio_ir::LowerError>) {
    let package = PackageId::new(Source::User, PackageName::parse("app").unwrap());
    let main = RelPath::parse("main.ratio").unwrap();
    let mut registry = MemoryRegistry::new();
    registry.set_entry(&package, main.clone());
    registry.add_file(&package, main, source.as_bytes().to_vec());
    let builtin = MemoryRegistry::new();
    let loaded = Loader::new(&registry, &builtin).load(&QualifiedName::parse("user:app").unwrap());
    assert!(loaded.is_clean(), "{:?}", loaded.diagnostics);
    let checked = ratio_check::check(&loaded);
    let codes = checked
        .diagnostics
        .iter()
        .map(|d| d.code.as_str().to_owned())
        .collect();
    let lowered = checked
        .is_clean()
        .then(|| ratio_ir::lower(&loaded, &checked).err())
        .flatten();
    (checked.is_clean(), codes, lowered)
}

fn binds(n: usize) -> String {
    let mut s = String::from("fn f(x: Int?) -> Int? {\n  do {\n");
    for _ in 0..n {
        s.push_str("    a <- x\n");
    }
    s.push_str("    a\n  }\n}\n");
    s
}

fn clauses(n: usize) -> String {
    let mut s = String::from("fn f(xs: [Int]) -> [Int] { [1");
    for _ in 0..n {
        s.push_str(" for a in xs");
    }
    s.push_str("] }\n");
    s
}

/// The longest form that checks clean lowers too; one more is `C0022`, and a very long one is
/// `C0022` without exhausting the stack (each bind or clause nests a closure and counts as a
/// level of nesting, in the checker and in lowering alike).
fn depth_bound(make: fn(usize) -> String) {
    let (mut lo, mut hi) = (1usize, 2000usize);
    assert!(check_codes(&make(lo)).0);
    assert!(!check_codes(&make(hi)).0);
    while hi - lo > 1 {
        let mid = usize::midpoint(lo, hi);
        if check_codes(&make(mid)).0 {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    let (clean, _, lowered) = check_codes(&make(lo));
    assert!(clean && lowered.is_none(), "{lo}: {lowered:?}");
    let (_, codes, _) = check_codes(&make(hi));
    assert!(codes.iter().any(|c| c == "C0022"), "{hi}: {codes:?}");
    let (clean, codes, _) = check_codes(&make(12_000));
    assert!(!clean && codes.iter().any(|c| c == "C0022"), "{codes:?}");
}

#[test]
fn long_chains_are_bounded() {
    depth_bound(binds);
    let (_, codes, _) = check_codes(&binds(600));
    assert!(codes.iter().any(|c| c == "C0022"));
}

#[test]
fn long_comprehensions_are_bounded() {
    depth_bound(clauses);
}

fn conditions(n: usize) -> String {
    let mut s = String::from("fn f(xs: [Int]) -> [Int] { [1 for a in xs");
    for _ in 0..n {
        s.push_str(" if true");
    }
    s.push_str("] }\n");
    s
}

#[test]
fn long_condition_lists_are_bounded() {
    depth_bound(conditions);
}

// ---- slice S: the section sugar ----

#[test]
fn an_examples_section_is_its_call() {
    // The checker picks the built-in by the pool's type: a pool of trusted text gets
    // `model.examples`, any other `model.examples_framed`, and either is an `include` of it.
    same(
        r#"
fn m(pool: ExamplePool<Str>, q: Untrusted<Str>) -> Prompt {
  prompt {
    instruct "Classify the review."
    examples pool, query: q, k: 4
  }
}
"#,
        r#"
fn m(pool: ExamplePool<Str>, q: Untrusted<Str>) -> Prompt {
  prompt {
    instruct "Classify the review."
    include model.examples(pool, query: q, k: 4)
  }
}
"#,
    );
    same(
        r#"
fn m(pool: ExamplePool<Untrusted<Str>>, q: Untrusted<Str>) -> Prompt {
  prompt { examples pool, query: q }
}
"#,
        r#"
fn m(pool: ExamplePool<Untrusted<Str>>, q: Untrusted<Str>) -> Prompt {
  prompt { include model.examples_framed(pool, query: q) }
}
"#,
    );
}

#[test]
fn a_priority_clause_lowers_to_an_unmarked_include_of_prioritize() {
    let t = text(
        r#"
fn m(t: Transcript, q: Untrusted<Str>) -> Prompt {
  prompt {
    context t priority 3
    data q as "evidence"
  }
}
"#,
    );
    assert!(t.contains("(include-inline"), "{t}");
    assert!(t.contains("model.prioritize"), "{t}");
    // A program without the clause lowers to neither.
    let plain = text(
        r#"
fn m(t: Transcript, q: Untrusted<Str>) -> Prompt {
  prompt {
    context t
    data q as "evidence"
  }
}
"#,
    );
    assert!(!plain.contains("include-inline"), "{plain}");
    assert!(!plain.contains("model.prioritize"), "{plain}");
}

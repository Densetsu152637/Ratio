//! The functional syntax of slice F (design `loops-and-vector-ops.md`): comprehensions (FS-1),
//! `_` closures (FS-2), method stages in pipes (FS-3), `where` after a body (FS-6), postfix `?`
//! (R-4) and binds in `do` blocks (R-5). Each form is pinned by its tree and its canonical
//! print, and round-trips.

use ratio_syntax::{Code, dump, parse, print};

/// The dump of `source`'s one function's body statements, after checking it parses cleanly
/// and round-trips.
fn tree(source: &str) -> String {
    let parsed = parse(source);
    assert!(parsed.is_clean(), "{source:?}: {:?}", parsed.diagnostics);
    let printed = print(&parsed.module);
    let again = parse(&printed);
    assert!(again.is_clean(), "{printed:?}: {:?}", again.diagnostics);
    assert_eq!(dump(&parsed.module), dump(&again.module), "{printed}");
    assert_eq!(print(&again.module), printed);
    dump(&parsed.module)
}

fn body(statement: &str) -> String {
    let full = tree(&format!("fn f() {{\n  {statement}\n}}\n"));
    let start = full.find("(block [").expect("a block") + "(block [".len();
    full[start..full.len() - "])))])".len()].to_owned()
}

fn printed(source: &str) -> String {
    print(&parse(source).module)
}

fn codes(source: &str) -> Vec<&'static str> {
    parse(source)
        .diagnostics
        .iter()
        .map(|d| d.code.as_str())
        .collect()
}

#[test]
fn comprehensions() {
    assert_eq!(
        body("[f.path for f in files if f.size > 0]"),
        "(expr (comp (member (name f) path) [(comp-for (pat-name f) (name files)) (comp-if (bin > \
         (member (name f) size) (int 0)))]))"
    );
    assert_eq!(
        body("[(a, b) for a in xs for b in ys if a < b]"),
        "(expr (comp (tuple [(name a) (name b)]) [(comp-for (pat-name a) (name xs)) (comp-for \
         (pat-name b) (name ys)) (comp-if (bin < (name a) (name b)))]))"
    );
    // The source of a clause is a pipe expression; `if` or `for` ends it.
    assert_eq!(
        body("[x for x in xs |> list.take(3) if x > 1]"),
        "(expr (comp (name x) [(comp-for (pat-name x) (bin |> (name xs) (call (member (name \
         list) take) [] [(arg - (int 3))]))) (comp-if (bin > (name x) (int 1)))]))"
    );
    // A plain list is unchanged.
    assert_eq!(body("[a, b]"), "(expr (list [(name a) (name b)]))");
    assert_eq!(body("[a]"), "(expr (list [(name a)]))");
    assert_eq!(
        body("[..a, b]"),
        "(expr (list [(spread (name a)) (name b)]))"
    );
    assert_eq!(
        printed("fn f() { [x * 2 for (x, _) in m if x > 0 if x < 9] }"),
        "fn f() {\n    [x * 2 for (x, _) in m if x > 0 if x < 9]\n}\n"
    );
}

#[test]
fn placeholder_closures() {
    assert_eq!(
        body("xs.map(_ + 1)"),
        "(expr (call (member (name xs) map) [] [(arg - (implicit (bin + (hole) (int 1))))]))"
    );
    // A bare `_` argument makes the call the body.
    assert_eq!(
        body("let add2 = add(_, 2)"),
        "(let (pat-name add2) - (implicit (call (name add) [] [(arg - (hole)) (arg - (int 2))])))"
    );
    assert_eq!(
        body("f(g(_))"),
        "(expr (call (name f) [] [(arg - (implicit (call (name g) [] [(arg - (hole))])))]))"
    );
    // The receiver is not an argument: the smallest argument is taken.
    assert_eq!(
        body("xs.map(_.path.len())"),
        "(expr (call (member (name xs) map) [] [(arg - (implicit (call (member (member (hole) \
         path) len) [] [])))]))"
    );
    // A pipe stage holding `_` is the closure.
    assert_eq!(
        body("xs |> list.take(_, 3)"),
        "(expr (bin |> (name xs) (implicit (call (member (name list) take) [] [(arg - (hole)) \
         (arg - (int 3))]))))"
    );
    assert_eq!(
        body("n |> math.max(0, _)"),
        "(expr (bin |> (name n) (implicit (call (member (name math) max) [] [(arg - (int 0)) \
         (arg - (hole))]))))"
    );
    // A statement is a boundary too (`let f = _ + 1` is a closure that needs a type).
    assert_eq!(
        body("let f = _ + 1"),
        "(let (pat-name f) - (implicit (bin + (hole) (int 1))))"
    );
    // `_` never crosses a closure.
    assert_eq!(
        body("xs.map(|x| _ + x)"),
        "(expr (call (member (name xs) map) [] [(arg - (closure [(cparam (pat-name x) -)] \
         (implicit (bin + (hole) (name x)))))]))"
    );
    // In patterns `_` is the wildcard.
    assert_eq!(
        body("let (_, b) = p"),
        "(let (pat-tuple [(wild) (pat-name b)]) - (name p))"
    );
    assert_eq!(
        body("xs.map(|_| 1)"),
        "(expr (call (member (name xs) map) [] [(arg - (closure [(cparam (wild) -)] (int 1)))]))"
    );
    assert_eq!(
        printed("fn f() { xs.map(_.score > 0.5) }"),
        "fn f() {\n    xs.map(_.score > 0.5)\n}\n"
    );
}

#[test]
fn placeholder_errors() {
    assert_eq!(codes("fn f() { xs.map(_ + _) }"), ["P0011"]);
    assert_eq!(codes("fn f() { add(_, _) }"), ["P0011"]);
    assert_eq!(codes("fn f() { let g = _ }"), ["P0012"]);
    assert_eq!(codes("fn f() { xs |> _ }"), ["P0012"]);
    assert_eq!(Code::from_code("P0012"), Some(Code::BarePlaceholder));
}

#[test]
fn method_stages() {
    assert_eq!(
        body("xs |> .filter(p) |> .map(f)"),
        "(expr (bin |> (bin |> (name xs) (call (member (stage) filter) [] [(arg - (name p))])) \
         (call (member (stage) map) [] [(arg - (name f))])))"
    );
    assert_eq!(
        tree("fn f() {\n  xs\n    |> .filter(p)\n    |> .map(_ * 2)\n}\n"),
        tree("fn f() { xs |> .filter(p) |> .map(_ * 2) }")
    );
    assert_eq!(
        printed("fn f() { xs |> .filter(p).len() }"),
        "fn f() {\n    xs |> .filter(p).len()\n}\n"
    );
}

#[test]
fn where_after_a_body() {
    let source = "fn score(r: Review) -> Float {\n  weight * coverage\n} where {\n  let weight = \
                  if r.critical { 2.0 } else { 1.0 }\n  let coverage = r.covered / \
                  math.to_float(r.total)\n}\n";
    let t = tree(source);
    assert!(t.contains("(where (block ["), "{t}");
    assert_eq!(
        printed(source),
        "fn score(r: Review) -> Float {\n    weight * coverage\n} where {\n    let weight = if \
         r.critical {\n        2.0\n    } else {\n        1.0\n    }\n    let coverage = \
         r.covered / math.to_float(r.total)\n}\n"
    );
    // On its own line after the body, too.
    let split = "fn f() -> Int {\n  a\n}\nwhere {\n  let a = 1\n}\n";
    assert!(tree(split).contains("(where"));
    // An identifier everywhere else.
    assert_eq!(body("let where = 1"), "(let (pat-name where) - (int 1))");
    assert_eq!(
        body("where(x)"),
        "(expr (call (name where) [] [(arg - (name x))]))"
    );
    let harness = "harness h() -> Int { a } where { let a = 1 }\n";
    assert!(tree(harness).contains("(where"));
    assert_eq!(codes("fn f() -> Int { a } where { a }"), ["P0013"]);
}

#[test]
fn propagate() {
    assert_eq!(
        body("let v = r?"),
        "(let (pat-name v) - (propagate (name r)))"
    );
    // `r?.f` stays optional chaining; `(r?).f` is spelled `r? .f` by the printer.
    assert_eq!(body("r?.f"), "(expr (opt-member (name r) f))");
    assert_eq!(body("r? .f"), "(expr (member (propagate (name r)) f))");
    assert_eq!(printed("fn f() { (r?).f }"), "fn f() {\n    (r?).f\n}\n");
    assert_eq!(body("r ?? d"), "(expr (bin ?? (name r) (name d)))");
    assert_eq!(
        body("r? ?? d"),
        "(expr (bin ?? (propagate (name r)) (name d)))"
    );
    assert_eq!(
        body("r?[i]"),
        "(expr (index (propagate (name r)) (name i)))"
    );
    assert_eq!(
        body("r?(x)"),
        "(expr (call (propagate (name r)) [] [(arg - (name x))]))"
    );
    assert_eq!(body("r? ?"), "(expr (propagate (propagate (name r))))");
    // A line starting with `.` continues `r?`.
    assert_eq!(
        tree("fn f() {\n  r?\n    .len()\n}\n"),
        tree("fn f() { r? .len() }")
    );
    // `{ r? }` is a block.
    assert_eq!(
        body("{ r? }"),
        "(expr (block [(expr (propagate (name r)))]))"
    );
    assert_eq!(
        tree("type T = { a?: Int? }\n"),
        "(module - [(item [] [] - (type T [] (record-type [(field-type [] [] a ? (option (named \
         [Int] [])) -)])))])"
    );
}

#[test]
fn binds_in_do_blocks() {
    assert_eq!(
        body("do { a <- f(x); b <- g(a); h(b) }"),
        "(expr (do (block [(bind-stmt (pat-name a) (call (name f) [] [(arg - (name x))])) \
         (bind-stmt (pat-name b) (call (name g) [] [(arg - (name a))])) (expr (call (name h) [] \
         [(arg - (name b))]))])))"
    );
    // With a space it is a comparison.
    assert_eq!(
        body("do { x < -y }"),
        "(expr (do (block [(expr (bin < (name x) (neg (name y))))])))"
    );
    assert_eq!(
        body("do { x <- y }"),
        "(expr (do (block [(bind-stmt (pat-name x) (name y))])))"
    );
    assert_eq!(
        body("do { Ok { value: v } <- r; v }"),
        "(expr (do (block [(bind-stmt (pat-variant [Ok] (record-pat [(field-pat value (pat-name \
         v))] -)) (name r)) (expr (name v))])))"
    );
    assert_eq!(
        body("do { (a, b) <- r; a }"),
        "(expr (do (block [(bind-stmt (pat-tuple [(pat-name a) (pat-name b)]) (name r)) (expr \
         (name a))])))"
    );
    // Only directly in the `do` block; a call before `<-` is a comparison.
    assert_eq!(
        body("do { if c { x<-y } }"),
        "(expr (do (block [(expr (if (name c) (block [(expr (bin < (name x) (neg (name y))))]) \
         -))])))"
    );
    assert_eq!(
        body("do { f(x)<-y }"),
        "(expr (do (block [(expr (bin < (call (name f) [] [(arg - (name x))]) (neg (name y))))])))"
    );
    assert_eq!(body("x<-y"), "(expr (bin < (name x) (neg (name y))))");
    assert_eq!(
        printed("fn f() { do { a <- f(x)\n h(a) } }"),
        "fn f() {\n    do {\n        a <- f(x)\n        h(a)\n    }\n}\n"
    );
}

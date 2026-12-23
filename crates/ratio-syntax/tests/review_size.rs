//! The review form writes each part of a source once, so deep nesting costs linear time.

use ratio_syntax::{parse, review};

/// The entries and bytes written for `value` nested `depth` times around a literal.
fn written(open: &str, close: &str, depth: usize) -> (usize, usize) {
    let value = format!("{}\"a\"{}", open.repeat(depth), close.repeat(depth));
    let source = format!("harness run() -> Int {{\n  let x = {value}\n  1\n}}\n");
    let parsed = parse(&source);
    assert!(
        parsed.diagnostics.is_empty(),
        "{source}{:?}",
        parsed.diagnostics
    );
    let form = review(&parsed.module).expect("within the nesting bound");
    let item = &form.items[0];
    let notes: Vec<&String> = item.config.values().flatten().collect();
    assert!(notes.iter().any(|note| note.contains("\"a\"")), "{notes:?}");
    let bytes: usize = notes.iter().map(|note| note.len()).sum();
    (notes.len(), bytes + item.definition.len())
}

#[test]
fn nested_noted_values_are_written_once() {
    for (open, close) in [
        ("tools.web_search(", ")"),
        ("model.generate_watched(", ")"),
        ("f(budget: ", ")"),
        ("{ effort: ", " }"),
        ("f(timeout: tools.web_search(", "))"),
        ("tools.web_search(with { x: ", " } { 1 })"),
    ] {
        let (few, short) = written(open, close, 6);
        let (many, long) = written(open, close, 12);
        assert!(many <= 2 * few, "{open}: {few} notes, then {many}");
        assert!(long <= 3 * short, "{open}: {short} bytes, then {long}");
    }
}

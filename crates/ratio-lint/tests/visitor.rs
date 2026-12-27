use std::collections::HashSet;
use std::mem::discriminant;

use ratio_lint::visit::{Visit, walk_module};
use ratio_syntax::ast::{Expr, ExprKind, ItemKind, Pattern, Type};
use ratio_syntax::{Contextual, Span, parse};

#[derive(Default)]
struct Markers<'a> {
    source: &'a str,
    names: Vec<&'a str>,
    patterns: Vec<&'a str>,
    types: Vec<&'a str>,
}

impl<'a> Markers<'a> {
    fn text(&self, span: Span) -> &'a str {
        &self.source[span.start..span.end]
    }
}

impl Visit for Markers<'_> {
    fn expr(&mut self, expr: &Expr) -> bool {
        if matches!(&expr.kind, ExprKind::Name(_)) {
            self.names.push(self.text(expr.span));
        }
        true
    }

    fn pattern(&mut self, pattern: &Pattern) {
        self.patterns.push(self.text(pattern.span));
    }

    fn ty(&mut self, ty: &Type) {
        self.types.push(self.text(ty.span));
    }
}

#[test]
fn visitor_reaches_every_prompt_section_kind() {
    // One section of every kind. The pool, each argument and each priority subtree have
    // distinct markers so losing any one of those paths changes the visited names.
    let source = r"prompt coverage() {
    system system_text
    instruct instruction_text
    task task_text
    data data_value as data_label priority data_priority
    image image_value as image_label
    example example_input -> example_output
    format CoverageFormat
    steps steps_value
    context context_value
    note note_value
    include include_value
    examples examples_pool, query: examples_query, k: examples_count priority examples_level + level_offset
    if branch_condition {
        data then_value priority then_priority
    } else {
        data else_value
    }
    for for_binding in for_iterable {
        data loop_value
    }
}";
    let parsed = parse(source);
    assert!(parsed.is_clean(), "{:?}", parsed.diagnostics);
    let [item] = parsed.module.items.as_slice() else {
        panic!("expected one prompt declaration");
    };
    let ItemKind::Prompt(prompt) = &item.kind else {
        panic!("expected a prompt declaration");
    };
    let kinds: HashSet<_> = prompt
        .body
        .sections
        .iter()
        .map(|section| discriminant(&section.kind))
        .collect();
    let contextual_sections = Contextual::ALL
        .iter()
        .filter(|word| Contextual::prompt_section(word.as_str()).is_some())
        .count();
    assert_eq!(kinds.len(), contextual_sections + 2, "including if and for");

    let mut markers = Markers {
        source,
        ..Markers::default()
    };
    walk_module(&mut markers, &parsed.module);
    let mut expected_names = [
        "system_text",
        "instruction_text",
        "task_text",
        "data_value",
        "data_label",
        "data_priority",
        "image_value",
        "image_label",
        "example_input",
        "example_output",
        "steps_value",
        "context_value",
        "note_value",
        "include_value",
        "examples_pool",
        "examples_query",
        "examples_count",
        "examples_level",
        "level_offset",
        "branch_condition",
        "then_value",
        "then_priority",
        "else_value",
        "for_iterable",
        "loop_value",
    ];
    markers.names.sort_unstable();
    expected_names.sort_unstable();
    assert_eq!(markers.names, expected_names);
    assert_eq!(markers.patterns, ["for_binding"]);
    assert_eq!(markers.types, ["CoverageFormat"]);
}

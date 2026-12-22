use std::collections::BTreeSet;

use ratio_lint::visit::{Visit, walk_module};
use ratio_syntax::ast::{
    Expr, ExprKind, FieldInit, Item, ItemKind, Module, Param, Pattern, PatternKind, Stmt, StmtKind,
    Type, TypeKind,
};
use ratio_syntax::{Span, TokenKind, lex, parse};

// Each list serves two purposes: its exhaustive match detects new AST variants at compile
// time, and its labels tell the test which kinds must reach a production visitor hook.
macro_rules! kinds {
    ($kind:ident, $label:ident, $expected:ident;
        $($variant:ident $(($tuple:pat))? $({$($record:tt)*})?),+ $(,)?
    ) => {
        fn $label(kind: &$kind) -> &'static str {
            match kind {
                $($kind::$variant $(($tuple))? $({$($record)*})? => stringify!($variant),)+
            }
        }

        const $expected: &[&str] = &[$(stringify!($variant)),+];
    };
}

kinds!(ItemKind, item_label, ITEMS;
    Import(_), Type(_), Enum(_), Const(_), Fn(_), Protocol(_), Slot(_), Harness(_), Prompt(_),
    State(_), Test(_), Obligation(_),
);
kinds!(TypeKind, type_label, TYPES;
    Error, Named { .. }, List(_), Record(_), Tuple(_), Fn { .. }, Harness { .. }, Option(_),
);
kinds!(StmtKind, stmt_label, STATEMENTS;
    Let { .. }, Var { .. }, Assign { .. }, Defer(_), Expr(_), Bind { .. },
);
kinds!(ExprKind, expr_label, EXPRESSIONS;
    Error, Lit(_), Name(_), Paren(_), Tuple(_), List(_), Record(_), Variant { .. }, Block(_),
    Unary { .. }, Binary { .. }, Call { .. }, Member { .. }, Index { .. }, WithOverride { .. },
    If { .. }, Match { .. }, For { .. }, While { .. }, Loop(_), Repeat { .. }, Try { .. }, Par(_),
    Race(_), WithTimeout { .. }, With { .. }, Do(_), Closure { .. }, FnExpr { .. }, Prompt(_),
    Return(_), Break(_), Continue, Raise(_), Comprehension { .. }, Placeholder, Implicit { .. },
    Receiver, Propagate(_),
);
kinds!(PatternKind, pattern_label, PATTERNS;
    Error, Wildcard, Lit(_), Name(_), Bind { .. }, Variant { .. }, Tuple(_), List(_), Record(_),
    Or(_),
);
kinds!(FieldInit, field_label, FIELDS; Field { .. }, Shorthand(_), Spread(_));

const SOURCE: &str = r#"
meta { name: mark_meta_value, ..mark_meta_spread }
import "other.ratio"
obligation before(write_file) requires verify(pinned_argument)
type mark_protocol_input = Str
type mark_protocol_return = Str
protocol Verifier {
    harness verify(mark_protocol_param: mark_protocol_input) -> mark_protocol_return
}
harness protocol_default(mark_protocol_param: mark_protocol_input) -> mark_protocol_return {
    mark_protocol_param
}
slot verify: protocol Verifier = protocol_default
type Alias = Wrap<mark_generic_arg>
type List = [mark_list_type]
type Record = { field: mark_record_type }
type Tuple = (mark_tuple_type_a, mark_tuple_type_b)
type Callable = fn(mark_fn_type_param) -> mark_fn_type_return
type Runner = harness(mark_harness_type_param) -> mark_harness_type_return
type Optional = mark_option_type?
enum Status { Ready, Failed { reason: mark_enum_field } }
const SETTING: mark_const_type = mark_const_value

fn items(mark_fn_param: mark_fn_param_type = mark_fn_default) -> mark_fn_return_type {
    mark_fn_body
} where { let local = mark_fn_where }

harness runner(mark_harness_param: mark_harness_param_type = mark_harness_default)
    -> mark_harness_return_type
    with { config: mark_harness_config }
{
    mark_harness_body
} where { let local = mark_harness_where }

prompt template(mark_prompt_param: mark_prompt_param_type = mark_prompt_default) {
    data mark_prompt_body
}
state: mark_state_type = mark_state_value
test "coverage" { mark_test_body }

fn statements() {
    let mark_let_pattern: mark_let_type = mark_let_value
    var local: mark_var_type = mark_var_value
    mark_assign_target = mark_assign_value
    defer { mark_defer_body }
    mark_expression_statement
    do { mark_bind_pattern <- mark_bind_value }
}

fn patterns() {
    let _ = ignored
    let 1 = ignored
    let alias @ mark_bound_pattern = ignored
    let Denied { reason: mark_variant_pattern } = ignored
    let Verdict.Fail = ignored
    let (mark_tuple_pattern_a, mark_tuple_pattern_b) = ignored
    let [mark_list_pattern, ..rest] = ignored
    let { field: mark_record_pattern } = ignored
    let mark_or_pattern_a | mark_or_pattern_b = ignored
}

fn values() {
    let value = (mark_paren)
    let value = (mark_tuple_a, mark_tuple_b)
    let value = [mark_list_item, ..mark_list_spread]
    let value = { field: mark_record_field, mark_shorthand, ..mark_record_spread }
    let value = Denied { reason: mark_variant_field }
    let value = { let local = mark_block_init; mark_block_tail }
    let value = -mark_unary
    let value = mark_binary_lhs + mark_binary_rhs
    let value = mark_callee::<mark_call_type>(mark_call_arg, named: mark_named_arg)
    let value = mark_member.field
    let value = mark_index_object[mark_index_offset]
    let value = call(mark_override_arg) with { key: mark_override_config }
    let value = "{mark_interpolation}"
    let value = |mark_closure_pattern: mark_closure_type| mark_closure_body
    let value = fn(mark_anonymous_param: mark_anonymous_type = mark_anonymous_default)
        -> mark_anonymous_return
    {
        mark_anonymous_body
    }
    let value = prompt { context mark_prompt_expr }
    let value = [mark_element for mark_comprehension_pattern in mark_comprehension_iter if mark_filter]
    let value = map(_ + mark_implicit_body)
    let value = mark_pipe_input |> .step(mark_pipe_arg)
    let value = mark_propagate?
}

fn control() {
    if mark_condition { mark_then } else if mark_else_if { mark_else_then } else { mark_else }
    if let mark_condition_pattern = mark_condition_value { mark_if_let_body }
    match mark_scrutinee { mark_arm_pattern if mark_guard => mark_arm_body }
    for mark_for_pattern in mark_for_iter { mark_for_body }
    while mark_while_condition { mark_while_body }
    loop { break mark_break_value }
    repeat mark_repeat_count { mark_repeat_body }
    try { mark_try_body } catch error { mark_catch_body }
    try { mark_try_arms_body } catch { mark_catch_pattern if mark_catch_guard => mark_catch_arm }
    par { mark_parallel_a; mark_parallel_b }
    race { mark_race_a; mark_race_b }
    with timeout mark_duration { mark_timeout_body } else { mark_timeout_else }
    with { key: mark_with_config } { mark_with_body }
    return mark_return_value
    continue
    raise mark_raise_value
}
"#;

#[derive(Default)]
struct Coverage<'a> {
    source: &'a str,
    markers: Vec<Span>,
    items: BTreeSet<&'static str>,
    types: BTreeSet<&'static str>,
    statements: BTreeSet<&'static str>,
    expressions: BTreeSet<&'static str>,
    patterns: BTreeSet<&'static str>,
    fields: BTreeSet<&'static str>,
}

impl Coverage<'_> {
    fn marker(&mut self, span: Span) {
        let text = &self.source[span.start..span.end];
        if text.starts_with("mark_") && text.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            self.markers.push(span);
        }
    }
}

impl Visit for Coverage<'_> {
    fn item(&mut self, item: &Item) {
        self.items.insert(item_label(&item.kind));
        if let ItemKind::Type(decl) = &item.kind {
            self.marker(decl.name.span);
        }
    }

    fn ty(&mut self, ty: &Type) {
        self.types.insert(type_label(&ty.kind));
        if matches!(&ty.kind, TypeKind::Named { .. }) {
            self.marker(ty.span);
        }
    }

    fn stmt(&mut self, stmt: &Stmt) {
        self.statements.insert(stmt_label(&stmt.kind));
    }

    fn expr(&mut self, expr: &Expr) -> bool {
        self.expressions.insert(expr_label(&expr.kind));
        if matches!(&expr.kind, ExprKind::Name(_)) {
            self.marker(expr.span);
        }
        true
    }

    fn pattern(&mut self, pattern: &Pattern) {
        self.patterns.insert(pattern_label(&pattern.kind));
        if matches!(&pattern.kind, PatternKind::Name(_)) {
            self.marker(pattern.span);
        }
    }

    fn param(&mut self, param: &Param) {
        self.marker(param.name.span);
    }

    fn field_init(&mut self, field: &FieldInit) {
        self.fields.insert(field_label(field));
        if let FieldInit::Shorthand(name) = field {
            self.marker(name.span);
        }
    }
}

fn add_recovery_nodes(module: &mut Module) {
    // A well-formed fixture has no error leaves. Insert the recovery forms directly so this
    // check needs no particular parse error or recovery strategy to reach those leaves.
    let span = module.span;
    let ItemKind::Fn(function) = &mut module.items.last_mut().expect("control item").kind else {
        panic!("expected the control function");
    };
    function.body.stmts.push(Stmt {
        kind: StmtKind::Let {
            pattern: Pattern {
                kind: PatternKind::Error,
                span,
            },
            ty: Some(Type {
                kind: TypeKind::Error,
                span,
            }),
            value: Expr {
                kind: ExprKind::Error,
                span,
            },
        },
        span,
    });
}

#[test]
fn visitor_mentions_every_node_kind() {
    let mut parsed = parse(SOURCE);
    assert!(parsed.is_clean(), "{:?}", parsed.diagnostics);
    add_recovery_nodes(&mut parsed.module);

    let mut covered = Coverage {
        source: SOURCE,
        ..Coverage::default()
    };
    walk_module(&mut covered, &parsed.module);
    for (seen, expected) in [
        (&covered.items, ITEMS),
        (&covered.types, TYPES),
        (&covered.statements, STATEMENTS),
        (&covered.expressions, EXPRESSIONS),
        (&covered.patterns, PATTERNS),
        (&covered.fields, FIELDS),
    ] {
        let expected = expected.iter().copied().collect::<BTreeSet<_>>();
        assert_eq!(*seen, expected);
    }

    // Count locations, not just marker names. All marked tokens in the fixture designate a
    // child the visitor must reach once. A kind's other uses cannot mask a dropped child.
    let expected: Vec<_> = lex(SOURCE)
        .tokens
        .into_iter()
        .filter(|token| matches!(&token.kind, TokenKind::Ident(name) if name.starts_with("mark_")))
        .map(|token| token.span)
        .collect();
    covered.markers.sort_unstable_by_key(|span| span.start);
    let describe = |span: Span| (span.line, span.col, &SOURCE[span.start..span.end]);
    let visited: Vec<_> = covered.markers.into_iter().map(describe).collect();
    let expected: Vec<_> = expected.into_iter().map(describe).collect();
    assert_eq!(visited, expected);
}

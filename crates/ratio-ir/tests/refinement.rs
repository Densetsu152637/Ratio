//! The checked refinement call retains its type arguments and argument bindings in Core IR.

use ratio_ir::{ArgFrom, Expr, ExprKind, ItemKind, Lit, Program, RecordPart, Stmt, Type, canon};
use ratio_names::{Loader, MemoryRegistry, PackageId, PackageName, QualifiedName, RelPath, Source};

fn lower(source: &str) -> Program {
    let package = PackageId::new(Source::User, PackageName::parse("app").unwrap());
    let main = RelPath::parse("main.ratio").unwrap();
    let mut registry = MemoryRegistry::new();
    registry.set_entry(&package, main.clone());
    registry.add_file(&package, main, source.as_bytes().to_vec());
    let builtin = MemoryRegistry::new();
    let loaded = Loader::new(&registry, &builtin).load(&QualifiedName::parse("user:app").unwrap());
    assert!(loaded.is_clean(), "{:?}", loaded.diagnostics);
    let checked = ratio_check::check(&loaded);
    assert!(
        checked.is_clean(),
        "{:?}\n{:?}",
        checked.diagnostics,
        checked.internal_errors()
    );
    ratio_ir::lower(&loaded, &checked).unwrap()
}

fn generated_call(program: &Program) -> &ExprKind {
    let item = program
        .modules
        .iter()
        .flat_map(|m| m.items.iter().flatten())
        .find(|item| item.name == "run")
        .unwrap();
    let ItemKind::Fn(func) = &item.kind else {
        panic!("expected fn run");
    };
    let ExprKind::Block(stmts) = &func.body.kind else {
        panic!("expected a function body");
    };
    let [Stmt::Let { value, .. }] = stmts.as_slice() else {
        panic!("expected a single generation binding");
    };
    &value.kind
}

fn assert_selector(program: &Program, expr: &Expr) {
    let ExprKind::Map(fields) = &expr.kind else {
        panic!("expected a selector map");
    };
    let [(name, target)] = fields.as_slice() else {
        panic!("expected a single selected field");
    };
    assert_eq!(name, "mode");

    let ExprKind::Variant {
        enum_,
        index,
        payload: Some(payload),
    } = &target.kind
    else {
        panic!("expected RefineTarget.Decision");
    };
    let target_enum = &program.enums[*enum_ as usize];
    assert_eq!(target_enum.origin, "prelude");
    assert_eq!(target_enum.name, "RefineTarget");
    assert_eq!(target_enum.variants[*index as usize].name, "Decision");
    let ExprKind::Record { parts, .. } = &payload.kind else {
        panic!("expected a refinement target payload");
    };
    let [RecordPart::Field(name, key)] = parts.as_slice() else {
        panic!("expected the target field");
    };
    assert_eq!(name, "target");
    let ExprKind::Variant {
        enum_,
        index,
        payload: Some(payload),
    } = &key.kind
    else {
        panic!("expected KeyTarget.Key");
    };
    let key_enum = &program.enums[*enum_ as usize];
    assert_eq!(key_enum.origin, "prelude");
    assert_eq!(key_enum.name, "KeyTarget");
    assert_eq!(key_enum.variants[*index as usize].name, "Key");
    let ExprKind::Record { parts, .. } = &payload.kind else {
        panic!("expected a key payload");
    };
    let [RecordPart::Field(name, value)] = parts.as_slice() else {
        panic!("expected the key name field");
    };
    assert_eq!(name, "name");
    assert!(matches!(&value.kind, ExprKind::Lit(Lit::Str(text)) if text == "plan.mode"));
}

fn assert_refined_types(program: &Program, type_args: &[u32]) {
    let [base, destination] = type_args else {
        panic!("expected the base and projected types");
    };
    let Type::Record(base_fields) = &program.types[*base as usize] else {
        panic!("expected the base record");
    };
    let [mode, note] = base_fields.as_slice() else {
        panic!("expected both base fields");
    };
    assert_eq!(mode.name, "mode");
    assert_eq!(program.types[mode.ty as usize], Type::Int);
    assert_eq!(note.name, "note");
    assert_eq!(program.types[note.ty as usize], Type::Str);
    assert_eq!(note.meta, r#"desc="Free text""#);

    let Type::Record(projected_fields) = &program.types[*destination as usize] else {
        panic!("expected the projected record");
    };
    let [mode, note] = projected_fields.as_slice() else {
        panic!("expected both projected fields");
    };
    assert_eq!(mode.name, "mode");
    let Type::Enum(locked, params) = &program.types[mode.ty as usize] else {
        panic!("expected a locked decision");
    };
    let [value] = params.as_slice() else {
        panic!("expected one parameter on Locked");
    };
    assert_eq!(program.enums[*locked as usize].origin, "prelude");
    assert_eq!(program.enums[*locked as usize].name, "Locked");
    assert_eq!(program.types[*value as usize], Type::Int);
    assert_eq!(note.name, "note");
    assert_eq!(program.types[note.ty as usize], Type::UntrustedStr);
}

const PLAN: &str = r#"type Plan = { mode: Int, note: Str "Free text" }"#;
const TARGET: &str =
    r#"{mode: RefineTarget.Decision { target: KeyTarget.Key {name: "plan.mode"}}}"#;

#[test]
fn refined_generation_retains_types_and_argument_bindings() {
    use ArgFrom::{Default, Written};

    let direct = format!("model.generate_as::<Plan>(p, refine: {TARGET})");
    let pipe = format!("p |> model.generate_as::<Plan>(refine: {TARGET}, opts: {{}})");
    for (call, arity, expected_order) in [
        (direct, 2, [Written(0), Default, Written(1)]),
        (pipe, 3, [Written(0), Written(2), Written(1)]),
    ] {
        let program = lower(&format!("{PLAN}\nfn run(p: Prompt) {{ let _ = {call} }}\n"));
        let ExprKind::Effect {
            builtin,
            args,
            order,
            type_args,
            trusted_prompt_result,
        } = generated_call(&program)
        else {
            panic!("expected a refinement effect for {call}");
        };
        assert_eq!(builtin, "model.generate_refined");
        assert!(!trusted_prompt_result);
        assert_eq!(args.len(), arity);
        assert_eq!(order.as_slice(), expected_order);
        assert!(matches!(args[0].kind, ExprKind::Local(_)));
        assert_selector(&program, &args[1]);
        assert_refined_types(&program, type_args);
        let text = canon::canonical_text(&program, 0).unwrap();
        assert!(
            text.contains(r#"prompts "model.generate_refined" "#),
            "{text}"
        );
    }
}

#[test]
fn ordinary_generation_keeps_its_effect_and_prompt_group() {
    let program = lower(&format!(
        "{PLAN}\nfn run(p: Prompt) {{ let _ = model.generate_as::<Plan>(p) }}\n"
    ));
    let ExprKind::Effect {
        builtin,
        args,
        order,
        type_args,
        trusted_prompt_result,
    } = generated_call(&program)
    else {
        panic!("expected ordinary structured generation");
    };
    assert_eq!(builtin, "model.generate_as");
    assert!(!trusted_prompt_result);
    assert_eq!(args.len(), 1);
    assert_eq!(order.as_slice(), [ArgFrom::Written(0), ArgFrom::Default]);
    assert_eq!(type_args.len(), 2);

    let text = canon::canonical_text(&program, 0).unwrap();
    assert!(text.contains(r#"prompts "model.generate_as" "#), "{text}");
    assert!(!text.contains("model.generate_refined"), "{text}");
}

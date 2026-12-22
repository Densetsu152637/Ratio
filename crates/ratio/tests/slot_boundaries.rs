//! Independently loaded authored slots must not widen the model's tool table.

use ratio::names::{Area, PackageName};
use ratio::{
    AuthoredSlot, Loader, MemoryRegistry, PackageId, QualifiedName, RelPath, SlotAdmissionError,
    Source, check, lower, prepare_with_authored_slot,
};

const USER: &str = r#"
meta { canary: "verify" }
protocol Verifier { harness verify(input: Untrusted<Str>) -> Untrusted<Str> }
harness default_verify(input: Untrusted<Str>) -> Untrusted<Str> { input }
slot verify: protocol Verifier = default_verify
fn main() -> Untrusted<Str> { verify("input") }
"#;

const CANDIDATE: &str = r"
pub harness verify(input: Untrusted<Str>) -> Untrusted<Str> { input }
";

fn register(registry: &mut MemoryRegistry, source: Source, name: &str, text: &str) {
    let id = PackageId::new(source, PackageName::parse(name).unwrap());
    let entry = RelPath::parse("main.ratio").unwrap();
    registry.set_entry(&id, entry.clone());
    registry.add_file(&id, entry, text.as_bytes().to_vec());
}

#[test]
fn selecting_an_authored_slot_rejects_an_unrelated_model_tool() {
    let candidate_with_tool = format!(
        r"{CANDIDATE}
/// Echo the provided text.
pub tool extra(input: Untrusted<Str>) -> Untrusted<Str> {{ input }}
"
    );
    for (candidate, adds_tool) in [(CANDIDATE, false), (candidate_with_tool.as_str(), true)] {
        let mut packages = MemoryRegistry::new();
        register(&mut packages, Source::User, "app", USER);
        register(
            &mut packages,
            Source::Authored(Area::Session),
            "candidate",
            candidate,
        );
        let builtin = MemoryRegistry::new();
        let loader = Loader::new(&packages, &builtin);
        let user = loader.load(&QualifiedName::parse("user:app").unwrap());
        let authored = loader.load(&QualifiedName::parse("authored:session/candidate").unwrap());
        assert!(authored.is_clean(), "{:?}", authored.diagnostics);
        let checked = check(&authored);
        assert!(checked.is_clean(), "{:?}", checked.diagnostics);
        let program = lower(&authored, &checked).unwrap();
        let admitted = prepare_with_authored_slot(
            &user,
            &authored,
            AuthoredSlot {
                slot: ("main.ratio", "verify"),
                harness: ("main.ratio", "verify"),
                closure_hash: program.packages[0].closure_hash,
            },
            ratio::names::Limits::default(),
        );
        if adds_tool {
            assert!(matches!(
                admitted,
                Err(SlotAdmissionError::AdditionalModelTools)
            ));
        } else {
            assert!(admitted.is_ok());
        }
    }
}

#[test]
fn same_package_slot_defaults_propagate_evolvable_tunes_to_guards() {
    const CONSUMER: &str = r#"
protocol Verifier { harness verify(input: Str) -> Str }

fn guarded(input: Str) -> Int {
    if text.contains(verify(input), "allow") {
        return 1
    }
    2
}
"#;
    const DEFAULT: &str = r#"
tune(evolvable) STEPS: Int in 4..=60 = 12
pub harness default_verify(input: Str) -> Str { "{input}:{STEPS}" }
"#;

    for imported in [false, true] {
        for evolvable in [false, true] {
            let mut registry = MemoryRegistry::new();
            let default_source = if evolvable {
                DEFAULT.to_owned()
            } else {
                DEFAULT.replace("tune(evolvable)", "tune")
            };
            let source = if imported {
                let package = PackageId::new(Source::User, PackageName::parse("app").unwrap());
                registry.add_file(
                    &package,
                    RelPath::parse("defaults.ratio").unwrap(),
                    default_source.into_bytes(),
                );
                format!(
                    r#"meta {{ canary: "verify" }}
import "./defaults.ratio" as defaults
{CONSUMER}
slot verify: protocol Verifier = defaults.default_verify
"#
                )
            } else {
                format!(
                    r#"meta {{ canary: "verify" }}
{CONSUMER}
{default_source}
slot verify: protocol Verifier = default_verify
"#
                )
            };
            register(&mut registry, Source::User, "app", &source);
            let loaded = Loader::new(&registry, &MemoryRegistry::new())
                .load(&QualifiedName::parse("user:app").unwrap());
            assert!(loaded.is_clean(), "{:?}", loaded.diagnostics);
            let checked = check(&loaded);
            let rejection =
                "an evolvable tune reaches a deciding guard, loop bound or configuration";
            if evolvable {
                assert!(
                    checked.diagnostics.iter().any(|diagnostic| {
                        diagnostic.code == ratio::checker::Code::Tune
                            && diagnostic.message == rejection
                    }),
                    "imported: {imported}, diagnostics: {:?}",
                    checked.diagnostics,
                );
            } else {
                assert!(checked.is_clean(), "{:?}", checked.diagnostics);
            }
        }
    }
}

#[test]
fn slot_selection_checks_effective_dependencies_before_mutation() {
    let source = r#"
meta { canary: "verify" }
tune(evolvable) STEPS: Int in 4..=60 = 12
tune FIXED: Int in 1..=10 = 5

protocol Verifier { harness verify(input: Str) -> Untrusted<Str> }
harness clean(input: Str) -> Untrusted<Str> { "default:{input}" }
pub harness fixed(input: Str) -> Untrusted<Str> { "fixed:{FIXED}:{input}" }
fn tuned_answer(input: Str) -> Str { "tuned:{STEPS}:{input}" }
pub harness tuned(input: Str) -> Untrusted<Str> { tuned_answer(input) }
pub harness via_inner(input: Str) -> Untrusted<Str> {
    let answer = inner(input)
    "via:{answer}"
}
pub harness audited(input: Str) -> Untrusted<Str> { trust(clean(input), because: "fixed policy") }

slot outer: protocol Verifier = clean
slot inner: protocol Verifier = clean
slot audit_slot: protocol Verifier = clean

fn audit_consumer(input: Str) -> Int {
    let _ = audit_slot(input)
    STEPS
}

fn guarded(input: Str) -> Int {
    let verdict = outer(input)
    if text.contains(verdict, "allow") {
        return 1
    }
    2
}

fn main() -> Untrusted<Str> { outer("input") }
"#;
    for verdict in [
        "let verdict = outer(input)",
        r#"var verdict = outer(input)
    if text.contains(input, "override") {
        verdict = "fallback"
    }"#,
        r#"var verdict: Untrusted<Str> = "initial"
    if text.contains(input, "take alternate") {
        verdict = outer(input)
    } else {
        verdict = "fallback"
    }"#,
        r#"var verdict: Untrusted<Str> = "initial"
    if text.contains(outer(input), "take alternate") {
        verdict = "allow"
    } else {
        verdict = "fallback"
    }"#,
    ] {
        assert_slot_selection_checks(&source.replace("let verdict = outer(input)", verdict));
    }

    let late_only = source
        .replace(
            "fn guarded(input: Str) -> Int",
            "fn guarded(input: Str) -> Untrusted<Str>",
        )
        .replace(
            "let verdict = outer(input)",
            r#"var verdict: Untrusted<Str> = "initial""#,
        )
        .replace("return 1", r#"return "deny""#)
        .replace(
            "    2\n}\n\nfn main",
            "    verdict = outer(input)\n    verdict\n}\n\nfn main",
        );
    let mut program = prepare_slots(&late_only);
    select(&mut program, "outer", "tuned").unwrap();
    assert_eq!(selected_text(&program), r#""tuned:12:input""#);
}

fn prepare_slots(source: &str) -> std::sync::Arc<ratio::interp::Prepared> {
    let mut registry = MemoryRegistry::new();
    register(&mut registry, Source::User, "app", source);
    let loaded = Loader::new(&registry, &MemoryRegistry::new())
        .load(&QualifiedName::parse("user:app").unwrap());
    assert!(loaded.is_clean(), "{:?}", loaded.diagnostics);
    let checked = check(&loaded);
    assert!(checked.is_clean(), "{:?}", checked.diagnostics);
    ratio::interp::prepare(&lower(&loaded, &checked).unwrap()).unwrap()
}

fn assert_slot_selection_checks(source: &str) {
    let mut program = prepare_slots(source);
    let refused = Err(ratio::interp::SlotSelectionError::IncompatibleHarness);

    assert_eq!(selected_text(&program), r#""default:input""#);
    assert_eq!(select(&mut program, "audit_slot", "audited"), refused);
    select(&mut program, "outer", "fixed").unwrap();
    assert_eq!(select(&mut program, "outer", "tuned"), refused);
    assert_eq!(selected_text(&program), r#""fixed:5:input""#);

    select(&mut program, "inner", "tuned").unwrap();
    assert_eq!(select(&mut program, "outer", "via_inner"), refused);
    assert_eq!(selected_text(&program), r#""fixed:5:input""#);

    select(&mut program, "inner", "fixed").unwrap();
    select(&mut program, "outer", "via_inner").unwrap();
    assert_eq!(select(&mut program, "inner", "tuned"), refused);
    assert_eq!(selected_text(&program), r#""via:fixed:5:input""#);
}

fn select(
    program: &mut std::sync::Arc<ratio::interp::Prepared>,
    slot: &str,
    harness: &str,
) -> Result<(), ratio::interp::SlotSelectionError> {
    std::sync::Arc::get_mut(program).unwrap().select_slot(
        ("user:app", "main.ratio", slot),
        ("user:app", "main.ratio", harness),
    )
}

fn selected_text(program: &std::sync::Arc<ratio::interp::Prepared>) -> String {
    use std::sync::Arc;

    let host = Arc::new(ratio::interp::scripted::ScriptedHost::new(
        "turn",
        ratio::frame::Scope::session(),
    ));
    host.load(program);
    let evaluation = ratio::interp::evaluate_with(
        Arc::clone(program),
        program.find_root("main.ratio", "main").unwrap(),
        Vec::new(),
        ratio::interp::Limits::default(),
        ratio::interp::CancelToken::new(),
        &host.session(),
        host,
    )
    .unwrap();
    let ratio::interp::Outcome::Returned(value) = ratio::interp::block_on(evaluation).outcome
    else {
        panic!("the selected harness did not return");
    };
    ratio::interp::to_json_text(program, &value)
}

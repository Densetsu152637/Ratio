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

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

const CANDIDATE: &str = r#"
pub harness verify(input: Untrusted<Str>) -> Untrusted<Str> { input }
"#;

fn register(registry: &mut MemoryRegistry, source: Source, name: &str, text: &str) {
    let id = PackageId::new(source, PackageName::parse(name).unwrap());
    let entry = RelPath::parse("main.ratio").unwrap();
    registry.set_entry(&id, entry.clone());
    registry.add_file(&id, entry, text.as_bytes().to_vec());
}

#[test]
fn selecting_an_authored_slot_rejects_an_unrelated_model_tool() {
    let candidate_with_tool = format!(
        r#"{CANDIDATE}
/// Echo the provided text.
pub tool extra(input: Untrusted<Str>) -> Untrusted<Str> {{ input }}
"#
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

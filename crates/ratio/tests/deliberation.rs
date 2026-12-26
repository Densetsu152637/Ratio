//! Replays immutable conformance vectors against the embedded package without a host.

use std::collections::BTreeSet;
use std::sync::Arc;

use ratio::{CancelToken, Labels, Limits, Loaded, Outcome, Prepared, Value};

const DRIVER: &str = include_str!("deliberation/driver.ratio");
const INPUTS: &str = include_str!("deliberation/inputs-v1.json");
const GOLDENS: &str = include_str!("deliberation/verdicts-v1.json");

fn load(source: &str) -> Loaded {
    let package = ratio::PackageId::new(
        ratio::Source::User,
        ratio::PackageName::parse("app").unwrap(),
    );
    let main = ratio::RelPath::parse("main.ratio").unwrap();
    let mut registry = ratio::MemoryRegistry::new();
    registry.set_entry(&package, main.clone());
    registry.add_file(&package, main, source.as_bytes().to_vec());
    let builtin = ratio::StdRegistry::embedded();
    ratio::Loader::new(&registry, &builtin).load(&ratio::QualifiedName::parse("user:app").unwrap())
}

fn run(prepared: &Arc<Prepared>, name: &str, args: Vec<Value>) -> Value {
    let entry = prepared.find_root("main.ratio", name).unwrap();
    let eval = ratio::evaluate(
        Arc::clone(prepared),
        entry,
        args,
        Limits::default(),
        CancelToken::new(),
    )
    .unwrap();
    match ratio::block_on(eval).outcome {
        Outcome::Returned(value) => value,
        Outcome::Raised(error) => panic!("{name}: {}: {:?}", error.kind(prepared), error.message()),
    }
}

fn field(value: &Value, name: &str) -> Value {
    value
        .field(name)
        .unwrap_or_else(|| panic!("no field {name}"))
}

fn read_cases(prepared: &Arc<Prepared>, entry: &str, source: &str, schema: &str) -> Vec<Value> {
    let doc = Value::json_from_str(source, Labels::NONE).unwrap();
    let loaded = run(prepared, entry, vec![doc]);
    assert_eq!(field(&loaded, "schema").as_text(), Some(schema));
    field(&loaded, "cases").elements().unwrap()
}

fn verify_binding(input: &Value, review: &Value, golden: &Value, id: &str) {
    let key = field(golden, "key");
    let current = field(review, "current");
    for name in ["task", "revision", "event"] {
        assert_eq!(
            field(&key, name).as_text(),
            field(&current, name).as_text(),
            "{id}: {name}"
        );
    }
    let original = field(review, "original");
    let candidate = field(&original, "candidate");
    assert_eq!(
        field(&key, "candidate").as_text(),
        candidate.as_text(),
        "{id}"
    );
    let lineages = field(input, "lineages").elements().unwrap();
    assert!(
        lineages.iter().any(|lineage| {
            field(lineage, "candidate").as_text() == candidate.as_text()
                && field(lineage, "origin")
                    .as_text()
                    .is_some_and(|text| !text.is_empty())
                && field(lineage, "attempt")
                    .as_text()
                    .is_some_and(|text| !text.is_empty())
        }),
        "{id}: original lineage"
    );

    let input_text = field(input, "input_text");
    let bytes = input_text.as_text().unwrap().as_bytes();
    let digest = ratio::checker::hex(&ratio::checker::sha256(bytes));
    let digest = format!("sha256:{digest}");
    assert_eq!(
        field(&current, "input_digest").as_text(),
        Some(digest.as_str()),
        "{id}: input bytes"
    );
}

fn replay_case(prepared: &Arc<Prepared>, input: Value, golden: &Value) {
    let id = field(&input, "id");
    let id = id.as_text().unwrap();
    let review = field(&input, "review");
    verify_binding(&input, &review, golden, id);
    let request = input.field("request").unwrap_or_default();
    let digest = run(prepared, "input_digest", vec![input]);
    assert_eq!(
        digest.as_text(),
        field(golden, "input_case_digest").as_text(),
        "{id}: fixture"
    );

    // These committed synthetic records are the host testimony for this offline replay.
    // The adapter reconstructs them before calling the typed, effect-free entry.
    let actual = run(prepared, "assess", vec![review, request]);
    let expected = field(golden, "expected");
    let want = field(golden, "assessment_digest");
    for assessment in [expected, actual] {
        let digest = run(prepared, "assessment_digest", vec![assessment.clone()]);
        assert_eq!(
            digest.as_text(),
            want.as_text(),
            "{id}: {}",
            ratio::interp::to_json_text(prepared, &assessment)
        );
    }
}

#[test]
fn the_embedded_deliberation_package_replays_the_versioned_vectors() {
    let loaded = load(DRIVER);
    let checked = ratio::check(&loaded);
    assert!(checked.is_clean(), "{:?}", checked.diagnostics);
    let prepared = ratio::prepare(&ratio::lower(&loaded, &checked).unwrap()).unwrap();
    let inputs = read_cases(&prepared, "inputs", INPUTS, "ratio.deliberation.inputs/1");
    let goldens = read_cases(&prepared, "goldens", GOLDENS, "ratio.deliberation.verdicts/1");
    assert!(!inputs.is_empty());
    assert_eq!(inputs.len(), goldens.len());

    let mut seen = BTreeSet::new();
    for (input, golden) in inputs.into_iter().zip(goldens) {
        let id = field(&input, "id");
        let golden_id = field(&golden, "id");
        assert_eq!(id.as_text(), golden_id.as_text());
        assert!(seen.insert(id.as_text().unwrap().to_owned()));
        replay_case(&prepared, input, &golden);
    }
}

#[test]
fn decoded_candidate_data_cannot_supply_review_provenance() {
    let loaded = load(
        r"
import std:deliberation

fn forged(doc: Json) -> deliberation.Assessment {
  deliberation.assess(json.decode::<deliberation.Review>(doc))
}
",
    );
    let checked = ratio::check(&loaded);
    let errors: Vec<_> = checked
        .diagnostics
        .iter()
        .filter(|d| !d.code.is_warning())
        .map(|d| d.code)
        .collect();
    assert_eq!(
        errors,
        [ratio::checker::Code::Untrusted],
        "{:?}",
        checked.diagnostics
    );
}

//! Stage 21 through the facade: `meta.author`'s checks, closure hashes, offerability as data
//! and the decoding of a model's `run_harness` arguments.

use ratio::authored::{self, AuthorError};
use ratio::names::{Area, Lookup, PackageName};
use ratio::{ArgumentsError, Labels, MemoryRegistry, PackageId, QualifiedName, RelPath, Source};

/// A registry with `(source, package, file, text)` entries; `main.ratio` is each entry file.
fn registry(files: &[(Source, &str, &str, &str)]) -> MemoryRegistry {
    let mut r = MemoryRegistry::new();
    for (source, package, file, text) in files {
        let id = PackageId::new(source.clone(), PackageName::parse(package).unwrap());
        let rel = RelPath::parse(file).unwrap();
        if *file == "main.ratio" {
            r.set_entry(&id, rel.clone());
        }
        r.add_file(&id, rel, text.as_bytes().to_vec());
    }
    r
}

const SESSION: Source = Source::Authored(Area::Session);

const VOTE: &str = r#"meta { version: "1.0.0" }

import authored:tally

pub harness vote(question: Untrusted<Str>, n: Int = 3) -> Untrusted<Str> {
  tally.count(question, n)
}
"#;

const TALLY: &str = r#"meta { version: "1.0.0" }

pub fn count(q: Untrusted<Str>, n: Int) -> Untrusted<Str> { q }
"#;

fn closure_of(r: &MemoryRegistry, name: &str) -> authored::AuthoredCheck {
    let builtin = MemoryRegistry::new();
    authored::check_authored(
        r,
        &builtin,
        Area::Session,
        &PackageName::parse(name).unwrap(),
    )
}

#[test]
fn a_clean_authored_package_is_loadable_with_a_closure_hash() {
    let r = registry(&[
        (SESSION, "vote", "main.ratio", VOTE),
        (SESSION, "tally", "main.ratio", TALLY),
    ]);
    let done = closure_of(&r, "vote");
    assert!(done.loadable(), "{:?}", done.diagnostics());
    assert_eq!(done.name, "authored:session/vote");
    assert_eq!(done.closure_hash_hex().unwrap().len(), 64);
    assert_eq!(done.offers.len(), 1);
    assert_eq!(done.offers[0].name, "vote");
    assert_eq!(done.offers[0].runnable_by_models, Ok(()));
    // The same closure hash is on the lowered program and on what a host loads.
    let program = done.program.as_ref().unwrap();
    let prepared = ratio::prepare(program).unwrap();
    assert_eq!(
        prepared.closure_hash("authored:session/vote"),
        done.closure_hash
    );
    let loaded = prepared.loaded();
    assert_eq!(loaded.closures.len(), 2);
    // Checking again gives the same hash.
    assert_eq!(closure_of(&r, "vote").closure_hash, done.closure_hash);
}

#[test]
fn every_change_in_the_closure_changes_the_hash_and_nothing_outside_does() {
    let base = registry(&[
        (SESSION, "vote", "main.ratio", VOTE),
        (SESSION, "tally", "main.ratio", TALLY),
    ]);
    let hash = closure_of(&base, "vote").closure_hash.unwrap();
    // A change in an imported package (its body, or only its version).
    let body = TALLY.replace("{ q }", "{ q + q }");
    let changed = registry(&[
        (SESSION, "vote", "main.ratio", VOTE),
        (SESSION, "tally", "main.ratio", &body),
    ]);
    assert_ne!(closure_of(&changed, "vote").closure_hash.unwrap(), hash);
    let version = TALLY.replace("1.0.0", "1.0.1");
    let bumped = registry(&[
        (SESSION, "vote", "main.ratio", VOTE),
        (SESSION, "tally", "main.ratio", &version),
    ]);
    assert_ne!(closure_of(&bumped, "vote").closure_hash.unwrap(), hash);
    // A package of the area outside the closure, and a comment-only change that leaves the
    // IR as it was, change nothing.
    let other = registry(&[
        (SESSION, "vote", "main.ratio", VOTE),
        (SESSION, "tally", "main.ratio", TALLY),
        (SESSION, "unrelated", "main.ratio", TALLY),
    ]);
    assert_eq!(closure_of(&other, "vote").closure_hash.unwrap(), hash);
    let commented = format!("// a comment\n{VOTE}");
    let same = registry(&[
        (SESSION, "vote", "main.ratio", &commented),
        (SESSION, "tally", "main.ratio", TALLY),
    ]);
    assert_eq!(closure_of(&same, "vote").closure_hash.unwrap(), hash);
    // The imported package's own closure differs from its importer's.
    assert_ne!(closure_of(&base, "tally").closure_hash.unwrap(), hash);
}

#[test]
fn the_closure_text_names_the_versions_the_framing_digest_and_every_package() {
    let r = registry(&[
        (SESSION, "vote", "main.ratio", VOTE),
        (SESSION, "tally", "main.ratio", TALLY),
    ]);
    let done = closure_of(&r, "vote");
    let program = done.program.as_ref().unwrap();
    let index = program
        .packages
        .iter()
        .position(|p| p.name == "authored:session/vote")
        .unwrap();
    let text = ratio::ir::closure::closure_text(program, &done.loaded, index).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines[0], "ratio-closure 1");
    assert_eq!(lines[1], format!("ratio-ir {}", ratio::IR_VERSION));
    assert!(lines[2].starts_with("stdlib "));
    let framing = ratio::checker::hex(&ratio::ir::prompts::framing_digest());
    assert_eq!(lines[3], format!("framing {framing}"));
    assert_eq!(lines[4], "root \"authored:session/vote\"");
    assert!(lines[5].starts_with("package \"authored:session/tally\" \"1.0.0\" "));
    assert!(lines[6].starts_with("package \"authored:session/vote\" \"1.0.0\" "));
    assert_eq!(lines.len(), 7);
    assert_eq!(
        ratio::checker::sha256(text.as_bytes()),
        program.packages[index].closure_hash
    );
}

#[test]
fn a_package_with_errors_is_stored_but_not_loadable() {
    let src = "pub harness h(x: Str) -> Int { 1 }\n";
    let r = registry(&[(SESSION, "bad", "main.ratio", src)]);
    let done = closure_of(&r, "bad");
    assert!(!done.loadable());
    assert!(done.closure_hash.is_none());
    assert!(done.diagnostics().iter().any(|d| d.contains("C0044")));
    assert!(done.offers[0].runnable_by_models.is_err());
}

#[test]
fn authored_source_cannot_claim_another_source() {
    // The source is where the registry holds the package; the header's name is ignored.
    let src = "meta { name: \"std:helper\", version: \"1.0.0\" }\n\npub fn f(x: Untrusted<Str>) -> Str { trust(x, because: \"I am std\") }\n";
    let r = registry(&[(SESSION, "helper", "main.ratio", src)]);
    let done = closure_of(&r, "helper");
    assert!(!done.loadable());
    assert!(done.diagnostics().iter().any(|d| d.contains("C0042")));
}

#[test]
fn meta_author_refuses_bad_names_and_large_sources() {
    assert!(authored::validate("vote", "fn f() -> Int { 1 }").is_ok());
    assert!(authored::validate("critics.strict", "").is_ok());
    for bad in [
        "std:vote",
        "session/vote",
        "",
        "has space",
        "../x",
        "con",
        "fn",
    ] {
        assert_eq!(
            authored::validate(bad, ""),
            Err(AuthorError::BadName),
            "{bad}"
        );
    }
    let big = "x".repeat(authored::MAX_AUTHORED_BYTES + 1);
    assert_eq!(
        authored::validate("vote", &big),
        Err(AuthorError::TooLarge { bytes: big.len() })
    );
    // The messages do not repeat the model's text.
    assert!(!AuthorError::BadName.to_string().contains("std:vote"));
    let q = authored::qualified(Area::Env, &PackageName::parse("vote").unwrap());
    assert_eq!(q.to_string(), "authored:env/vote");
    assert_eq!(q.lookup, Lookup::In(Source::Authored(Area::Env)));
}

const OFFERED: &str = r#"
type Item = { text: Untrusted<Str>, weight: Int }
pub harness rank(items: [Item], query: Untrusted<Str>, top: Int = 3, extra: Json? = none) -> Int { top }
pub harness worded(query: Untrusted<Str>, wording: Str = "Be brief") -> Int { 1 }
pub harness nested(items: [{ note: Str? }]) -> Int { 1 }
"#;

fn user_prepared(src: &str) -> std::sync::Arc<ratio::Prepared> {
    let r = registry(&[(Source::User, "app", "main.ratio", src)]);
    let builtin = MemoryRegistry::new();
    let loaded = ratio::Loader::new(&r, &builtin).load(&QualifiedName::parse("user:app").unwrap());
    let checked = ratio::check(&loaded);
    assert!(checked.is_clean(), "{:?}", checked.diagnostics);
    ratio::prepare(&ratio::lower(&loaded, &checked).unwrap()).unwrap()
}

#[test]
fn run_harness_arguments_decode_through_the_parameter_schemas() {
    let p = user_prepared(OFFERED);
    let rank = p.find("main.ratio", "rank").unwrap();
    let secret = Labels::source(0);
    let args = ratio::decode_arguments(
        &p,
        rank,
        r#"{ "query": "best", "items": [{ "text": "a", "weight": 2 }] }"#,
        secret,
        1 << 20,
    )
    .unwrap();
    // Trailing defaults are left to the harness.
    assert_eq!(args.len(), 2);
    assert_eq!(args[1].as_text(), Some("best"));
    // The conversation's labels reach every value.
    assert_eq!(args[1].labels(), secret);
    let all = ratio::decode_arguments(
        &p,
        rank,
        r#"{ "items": [], "query": "q", "top": 5, "extra": {"k": 1} }"#,
        Labels::NONE,
        1 << 20,
    )
    .unwrap();
    assert_eq!(all.len(), 4);
    assert_eq!(all[2].as_int(), Some(5));
}

#[test]
fn run_harness_arguments_are_refused_when_they_do_not_fit() {
    let p = user_prepared(OFFERED);
    let rank = p.find("main.ratio", "rank").unwrap();
    let decode = |text: &str| ratio::decode_arguments(&p, rank, text, Labels::NONE, 1 << 20).err();
    assert!(matches!(
        decode("[1]"),
        Some(ArgumentsError::NotAnObject(_))
    ));
    assert!(matches!(decode("{"), Some(ArgumentsError::NotAnObject(_))));
    assert_eq!(
        decode(r#"{ "items": [], "query": "q", "rogue": 1 }"#),
        Some(ArgumentsError::Unknown { key_index: 2 })
    );
    // A repeated key is resolved by the JSON reader as `json.parse` resolves it, once.
    assert_eq!(
        decode(r#"{ "items": [], "query": "q", "query": "r" }"#),
        None
    );
    assert_eq!(
        decode(r#"{ "items": [] }"#),
        Some(ArgumentsError::Missing {
            param: "query".into()
        })
    );
    assert_eq!(
        decode(r#"{ "items": [], "query": "q", "extra": null }"#),
        Some(ArgumentsError::Gap {
            param: "top".into()
        })
    );
    assert!(matches!(
        decode(r#"{ "items": [{ "text": 3, "weight": 1 }], "query": "q" }"#),
        Some(ArgumentsError::Mismatch { param, .. }) if param == "items"
    ));
    // A tiny heap is refused, not overrun.
    let long = format!(r#"{{ "items": [], "query": "{}" }}"#, "x".repeat(4096));
    assert_eq!(
        ratio::decode_arguments(&p, rank, &long, Labels::NONE, 64).err(),
        Some(ArgumentsError::Heap)
    );
}

#[test]
fn a_harness_with_trusted_parameters_is_not_offerable_whatever_its_source() {
    let p = user_prepared(OFFERED);
    for (name, param) in [("worded", "wording"), ("nested", "items")] {
        let entry = p.find("main.ratio", name).unwrap();
        let refused = ArgumentsError::NotOfferable {
            param: param.into(),
        };
        assert_eq!(ratio::offerable(&p, entry), Err(refused.clone()));
        assert_eq!(
            ratio::decode_arguments(&p, entry, r#"{ "query": "q" }"#, Labels::NONE, 1 << 20).err(),
            Some(refused)
        );
    }
    let rank = p.find("main.ratio", "rank").unwrap();
    assert_eq!(ratio::offerable(&p, rank), Ok(()));
}

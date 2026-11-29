//! `meta.setting(key)` (chapter 06, `meta`): the value of `[harness.settings."<package>"]` in
//! the user's and the environment's configuration, read by the host as an engine operation.
//! Unset is `none`; the setting is the call site's package's own; an authored package gets
//! `none` without the host being asked; a key must be an identifier; an answer is at most
//! 4 KiB. (Replay is in `tests/replay.rs`; the check-time key is in `conformance/types/`.)

use std::sync::Arc;

use ratio_eval::scripted::ScriptedHost;
use ratio_eval::{CancelToken, Labels, Limits, Outcome, Prepared, Value};
use ratio_names::{
    Area, Loader, Lookup, MemoryRegistry, PackageId, PackageName, QualifiedName, RelPath, Source,
};

/// Loads `app` of `source` (one file) with the `std` packages `(name, text)`, checks and lowers
/// it.
fn program(source: &Source, main: &str, std: &[(&str, &str)]) -> ratio_ir::Program {
    let mut registry = MemoryRegistry::new();
    let mut builtin = MemoryRegistry::new();
    let rel = RelPath::parse("main.ratio").unwrap();
    let app = PackageId::new(source.clone(), PackageName::parse("app").unwrap());
    registry.set_entry(&app, rel.clone());
    registry.add_file(&app, rel.clone(), main.as_bytes().to_vec());
    for (name, text) in std {
        let id = PackageId::new(Source::Std, PackageName::parse(name).unwrap());
        builtin.set_entry(&id, rel.clone());
        builtin.add_file(&id, rel.clone(), text.as_bytes().to_vec());
    }
    let q = QualifiedName {
        lookup: Lookup::In(source.clone()),
        name: PackageName::parse("app").unwrap(),
        range: None,
    };
    let loaded = Loader::new(&registry, &builtin).load(&q);
    assert!(loaded.is_clean(), "{:?}", loaded.diagnostics);
    let checked = ratio_check::check(&loaded);
    assert!(
        checked.is_clean(),
        "{:?}",
        checked
            .diagnostics
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
    );
    ratio_ir::lower(&loaded, &checked).unwrap()
}

fn prepared(source: &Source, main: &str, std: &[(&str, &str)]) -> Arc<Prepared> {
    ratio_eval::prepare(&program(source, main, std)).unwrap()
}

fn host() -> Arc<ScriptedHost> {
    Arc::new(ScriptedHost::new(
        "turn",
        ratio_eval::frame::Scope::session(),
    ))
}

/// Runs `name` in `main.ratio` against `h`.
fn run(p: &Arc<Prepared>, h: &Arc<ScriptedHost>, name: &str, args: Vec<Value>) -> Outcome {
    h.load(p);
    let session = h.session();
    let entry = p.find("main.ratio", name).unwrap();
    let eval = ratio_eval::evaluate_with(
        Arc::clone(p),
        entry,
        args,
        Limits::default(),
        CancelToken::new(),
        &session,
        Arc::clone(h) as Arc<dyn ratio_eval::host::Host>,
    )
    .unwrap();
    ratio_eval::block_on(eval).outcome
}

/// The JSON `name` returns with `args`, panicking if it raises.
fn json_of(p: &Arc<Prepared>, h: &Arc<ScriptedHost>, name: &str, args: Vec<Value>) -> String {
    match run(p, h, name, args) {
        Outcome::Returned(v) => ratio_eval::to_json_text(p, &v),
        Outcome::Raised(e) => panic!("`{name}` raised {} ({:?})", e.kind(p), e.message()),
    }
}

fn json(p: &Arc<Prepared>, h: &Arc<ScriptedHost>, name: &str) -> String {
    json_of(p, h, name, Vec::new())
}

/// The error kind `name` raises with `args`.
fn raised(p: &Arc<Prepared>, h: &Arc<ScriptedHost>, name: &str, args: Vec<Value>) -> String {
    match run(p, h, name, args) {
        Outcome::Returned(v) => panic!("`{name}` returned {}", ratio_eval::to_json_text(p, &v)),
        Outcome::Raised(e) => e.kind(p),
    }
}

/// The `(package, key)` of each `meta.setting` the host was asked.
fn asked(h: &ScriptedHost) -> Vec<(String, String)> {
    let text = |args: &[(Arc<str>, Value)], name: &str| {
        args.iter()
            .find(|(n, _)| &**n == name)
            .and_then(|(_, v)| v.as_text().map(str::to_owned))
            .unwrap_or_default()
    };
    h.ops_seen()
        .iter()
        .filter(|(b, _)| b == "meta.setting")
        .map(|(_, a)| (text(a, "package"), text(a, "key")))
        .collect()
}

fn key(k: &str) -> Vec<Value> {
    vec![Value::text(k)]
}

const APP: &str = r#"
import std:lib

fn own(key: Str) -> Str? { meta.setting(key) }

fn literal() -> Str? { meta.setting("critic") }

fn both() -> (Str?, Str?) { (meta.setting("critic"), lib.critic()) }

harness in_app_frame() -> Str? { lib.critic() }

fn frame_in_app() -> Str? { in_app_frame() }

fn named(key: Str) -> Str {
  meta.setting(key) ?? "default"
}
"#;

const LIB: &str = r#"meta { version: "1.0.0" }

pub fn critic() -> Str? { meta.setting("critic") }
"#;

fn app() -> Arc<Prepared> {
    prepared(&Source::User, APP, &[("lib", LIB)])
}

#[test]
fn an_unset_key_is_none() {
    let p = app();
    let h = host();
    assert_eq!(json(&p, &h, "literal"), "null");
    // The host was asked once, for the call site's package and the key.
    assert_eq!(asked(&h), [("user:app".to_owned(), "critic".to_owned())]);
    // A key set only for another package, or under another name, is still unset.
    h.setting("user:other", "critic", Value::text("elsewhere"));
    h.setting("user:app", "Critic", Value::text("another key"));
    assert_eq!(json(&p, &h, "literal"), "null");
}

#[test]
fn a_set_value_is_trusted_text() {
    let p = app();
    let h = host();
    h.setting("user:app", "critic", Value::text("std:consul"));
    assert_eq!(json(&p, &h, "literal"), r#""std:consul""#);
    assert_eq!(json_of(&p, &h, "named", key("critic")), r#""std:consul""#);
    // Typed `Str`, not `Untrusted<Str>` (`named` returns `Str` and the checker accepted it);
    // and no label comes with it at run time either.
    match run(&p, &h, "literal", Vec::new()) {
        Outcome::Returned(v) => {
            assert_eq!(v.as_text(), Some("std:consul"));
            assert_eq!(v.labels(), Labels::NONE);
        }
        Outcome::Raised(e) => panic!("raised {}", e.kind(&p)),
    }
    // Another key falls back to the default.
    assert_eq!(json_of(&p, &h, "named", key("verbose")), r#""default""#);
}

#[test]
fn a_setting_is_the_call_sites_packages_own() {
    let p = app();
    let h = host();
    h.setting("std:lib", "critic", Value::text("B's critic"));
    // A's own call reads A's setting, which is not set: B's is not readable from A.
    assert_eq!(json(&p, &h, "literal"), "null");
    // B's code reads B's setting, from a frame of A (the call site decides, not the frame).
    assert_eq!(json(&p, &h, "frame_in_app"), r#""B's critic""#);
    h.setting("user:app", "critic", Value::text("A's critic"));
    assert_eq!(json(&p, &h, "both"), r#"["A's critic","B's critic"]"#);
    // And B cannot read A's: with only A's set, B's read is `none`.
    let h2 = host();
    h2.setting("user:app", "critic", Value::text("A's critic"));
    assert_eq!(json(&p, &h2, "both"), r#"["A's critic",null]"#);
    let packages: Vec<String> = asked(&h2).into_iter().map(|(p, _)| p).collect();
    assert_eq!(packages, ["user:app", "std:lib"]);
}

const AUTHORED: &str = r#"
fn read() -> Str? { meta.setting("critic") }
"#;

#[test]
fn an_authored_package_always_gets_none_and_the_host_is_never_asked() {
    let source = AUTHORED;
    let session = Source::Authored(Area::Session);
    let p = prepared(&session, source, &[]);
    let h = host();
    // Whatever the host holds under the authored package's name, however it is spelled.
    h.setting(
        "authored:session/app",
        "critic",
        Value::text("trusted text"),
    );
    h.setting("user:app", "critic", Value::text("trusted text"));
    assert_eq!(json(&p, &h, "read"), "null");
    assert!(h.ops_seen().is_empty(), "{:?}", h.ops_seen());
    // An answer queued for the operation is never taken either.
    h.op("meta.setting", Ok(Value::text("queued")));
    assert_eq!(json(&p, &h, "read"), "null");
    assert!(h.ops_seen().is_empty());
    // The same source as a user package asks, and reads it.
    let user = prepared(&Source::User, source, &[]);
    let h = host();
    h.setting("user:app", "critic", Value::text("trusted text"));
    assert_eq!(json(&user, &h, "read"), r#""trusted text""#);
    assert_eq!(asked(&h).len(), 1);
    // A package the registry marks authored is authored, whatever its name.
    let mut marked = program(&Source::User, source, &[]);
    marked.packages[0].authored = true;
    let marked = ratio_eval::prepare(&marked).unwrap();
    let h = host();
    h.setting("user:app", "critic", Value::text("trusted text"));
    assert_eq!(json(&marked, &h, "read"), "null");
    assert!(h.ops_seen().is_empty());
}

#[test]
fn a_key_that_is_not_an_identifier_fails_when_the_call_runs() {
    let p = app();
    let h = host();
    h.setting("user:app", "ok_1", Value::text("fine"));
    let longest = "k".repeat(64);
    let too_long = "k".repeat(65);
    for bad in [
        "",
        "a b",
        "a-b",
        "a.b",
        "a/b",
        "critic\n",
        "caf\u{e9}",
        "\"quoted\"",
        too_long.as_str(),
    ] {
        assert_eq!(
            raised(&p, &h, "own", key(bad)),
            "Invalid",
            "key {bad:?} should be refused"
        );
    }
    assert!(h.ops_seen().is_empty(), "a bad key never reaches the host");
    // The longest and a plain identifier pass.
    assert_eq!(json_of(&p, &h, "own", key(&longest)), "null");
    assert_eq!(json_of(&p, &h, "own", key("ok_1")), r#""fine""#);
    assert_eq!(json_of(&p, &h, "own", key("_9")), "null");
    assert_eq!(asked(&h).len(), 3);
}

#[test]
fn a_secret_key_never_reaches_the_host() {
    let p = app();
    let h = host();
    let secret = Value::text("critic").with_labels(Labels::source(0));
    assert_eq!(raised(&p, &h, "own", vec![secret]), "Denied");
    assert!(h.ops_seen().is_empty());
}

#[test]
fn a_key_is_checked_at_check_time_when_written_out() {
    // `conformance/types/err-setting-key.ratio` expects `C0012`; here the rule's boundaries.
    for (key, ok) in [
        ("a", true),
        ("critic_2", true),
        ("_", true),
        ("", false),
        ("a b", false),
        ("a-b", false),
        ("caf\u{e9}", false),
    ] {
        assert_eq!(ratio_check::is_setting_key(key), ok, "{key:?}");
    }
    assert!(ratio_check::is_setting_key(&"k".repeat(64)));
    assert!(!ratio_check::is_setting_key(&"k".repeat(65)));
    let bad = "fn f() -> Str? { meta.setting(\"no way\") }\n";
    let mut registry = MemoryRegistry::new();
    let builtin = MemoryRegistry::new();
    let rel = RelPath::parse("main.ratio").unwrap();
    let id = PackageId::new(Source::User, PackageName::parse("app").unwrap());
    registry.set_entry(&id, rel.clone());
    registry.add_file(&id, rel, bad.as_bytes().to_vec());
    let loaded = Loader::new(&registry, &builtin).load(&QualifiedName::parse("user:app").unwrap());
    let checked = ratio_check::check(&loaded);
    let codes: Vec<String> = checked
        .diagnostics
        .iter()
        .map(|d| d.code.to_string())
        .collect();
    assert_eq!(codes, ["C0012"], "{:?}", checked.diagnostics);
}

#[test]
fn an_oversized_answer_is_refused() {
    let p = app();
    // At the limit: 4096 bytes.
    let h = host();
    h.setting("user:app", "critic", Value::text(&"v".repeat(4096)));
    assert_eq!(json(&p, &h, "literal").len(), 4096 + 2, "4 KiB is allowed");
    // One more byte: `Invalid`.
    let h = host();
    h.setting("user:app", "critic", Value::text(&"v".repeat(4097)));
    assert_eq!(raised(&p, &h, "literal", Vec::new()), "Invalid");
    // Bytes, not characters: 2049 two-byte characters are 4098 bytes.
    let h = host();
    h.setting("user:app", "critic", Value::text(&"\u{e9}".repeat(2049)));
    assert_eq!(raised(&p, &h, "literal", Vec::new()), "Invalid");
    // A host that answers with something other than text or none is refused too.
    let h = host();
    h.setting("user:app", "critic", Value::int(7));
    assert_eq!(raised(&p, &h, "literal", Vec::new()), "Invalid");
    // An error from the host is the call's error.
    let h = host();
    h.op(
        "meta.setting",
        Err("the configuration is unreadable".to_owned()),
    );
    assert_eq!(raised(&p, &h, "literal", Vec::new()), "Invalid");
}

//! The R6 checked-argument pilot, from checked source to scripted tools.

use std::sync::Arc;
use std::time::Duration;

use ratio_names::{
    Loaded, Loader, MemoryRegistry, PackageId, PackageName, QualifiedName, RelPath, Source,
};

use crate::frame::Scope;
use crate::host::{Host, ToolClass};
use crate::scripted::{Behaviour, ScriptedHost, Seen};
use crate::{
    CancelToken, Labels, Limits, Outcome, Prepared, Value, block_on, evaluate_with, prepare,
};

fn load_checked(source: &str) -> (Loaded, ratio_check::Checked) {
    let package = PackageId::new(Source::User, PackageName::parse("app").unwrap());
    let path = RelPath::parse("main.ratio").unwrap();
    let mut registry = MemoryRegistry::new();
    registry.set_entry(&package, path.clone());
    registry.add_file(&package, path, source.as_bytes().to_vec());
    let builtin = MemoryRegistry::new();
    let loaded = Loader::new(&registry, &builtin).load(&QualifiedName::parse("user:app").unwrap());
    assert!(loaded.is_clean(), "{:?}", loaded.diagnostics);
    let checked = ratio_check::check(&loaded);
    assert!(checked.is_clean(), "{:?}", checked.diagnostics);
    (loaded, checked)
}

fn run_test(source: &str, name: &str, host: &Arc<ScriptedHost>) -> (Arc<Prepared>, Outcome) {
    let (loaded, checked) = load_checked(source);
    let program = ratio_ir::lower_tests(&loaded, &checked).expect("lower test bodies");
    let (module, item) = program
        .modules
        .iter()
        .flat_map(|module| {
            module
                .items
                .iter()
                .flatten()
                .map(move |item| (module, item))
        })
        .find(|(_, item)| item.test.as_deref() == Some(name))
        .expect("lowered test item");
    let prepared = prepare(&program).expect("prepare test program");
    let entry = prepared
        .find_in(&module.package, &module.path, &item.name)
        .expect("prepared test entry");
    host.load(&prepared);
    let evaluation = evaluate_with(
        Arc::clone(&prepared),
        entry,
        Vec::new(),
        Limits::default(),
        CancelToken::new(),
        &host.session(),
        Arc::clone(host) as Arc<dyn Host>,
    )
    .expect("start test");
    (prepared, block_on(evaluation).outcome)
}

fn host() -> Arc<ScriptedHost> {
    let host = Arc::new(ScriptedHost::new("turn", Scope::session()));
    for tool in ["write_file", "edit_file"] {
        host.tool(
            tool,
            ToolClass::drain(Duration::from_secs(1)),
            Behaviour::Reply(
                Value::record(vec![
                    ("path", Value::text("notes.txt")),
                    ("bytes", Value::int(3)),
                    ("created", Value::bool(false)),
                ])
                .unwrap(),
            ),
        );
    }
    host
}

fn returned(outcome: Outcome) -> Value {
    match outcome {
        Outcome::Returned(value) => value,
        Outcome::Raised(error) => panic!("fixture raised: {error:?}"),
    }
}

fn assert_call(call: &Seen, tool: &str, expected: &[(&str, &str)]) {
    assert_eq!(call.tool, tool);
    assert_eq!(call.args.len(), expected.len());
    assert!(!call.secret);
    for ((name, value), (expected_name, expected_text)) in call.args.iter().zip(expected) {
        assert_eq!(name.as_ref(), *expected_name);
        assert_eq!(value.as_text(), Some(*expected_text));
        assert_eq!(value.labels(), Labels::NONE);
    }
}

#[test]
fn accepted_fixtures_call_the_tools_with_the_bound_operands() {
    let source = r#"
test "accepted" {
  if let token = r6_token.check_write("notes.txt", "new") {
    let _ = r6_token.write(token)
  } else {
    assert(false, "write fixture refused")
  }
  if let token = r6_token.check_edit("notes.txt", "old", "new") {
    let _ = r6_token.edit(token)
  } else {
    assert(false, "edit fixture refused")
  }
}
"#;
    let host = host();
    let (_, outcome) = run_test(source, "accepted", &host);
    let _ = returned(outcome);
    let calls = host.seen();
    let [write, edit] = calls.as_slice() else {
        panic!("expected a write followed by an edit: {calls:?}");
    };
    assert_call(
        write,
        "write_file",
        &[("path", "notes.txt"), ("content", "new")],
    );
    assert_call(
        edit,
        "edit_file",
        &[("path", "notes.txt"), ("old", "old"), ("new", "new")],
    );
}

#[test]
fn each_nonmatching_operand_yields_none_without_calling_a_tool() {
    for (operation, operands) in [
        ("write", r#""other.txt", "new""#),
        ("write", r#""notes.txt", "other""#),
        ("edit", r#""other.txt", "old", "new""#),
        ("edit", r#""notes.txt", "other", "new""#),
        ("edit", r#""notes.txt", "old", "other""#),
    ] {
        let source = format!(
            r#"
test "refused" {{
  if let token = r6_token.check_{operation}({operands}) {{
    let _ = r6_token.{operation}(token)
    false
  }} else {{
    true
  }}
}}
"#
        );
        let host = host();
        let (_, outcome) = run_test(&source, "refused", &host);
        assert_eq!(
            returned(outcome).as_bool(),
            Some(true),
            "{operation}({operands})"
        );
        assert!(host.seen().is_empty(), "{operation}({operands})");
    }
}

fn script_read(host: &ScriptedHost, path: Value, content: Value) {
    let file = Value::record(vec![
        ("path", path),
        ("text", content),
        ("first_line", Value::int(1)),
        ("last_line", Value::int(1)),
        ("total_lines", Value::int(1)),
        ("more", Value::bool(false)),
        ("next_offset", Value::none()),
    ])
    .unwrap();
    host.tool("read_file", ToolClass::abort(false), Behaviour::Reply(file));
}

#[test]
fn checked_and_ordinary_writes_obey_the_same_secrecy_guard() {
    let source = r#"
test "checked" {
  let content = tools.read_file("fixture.txt").text
  if let token = r6_token.check_write("notes.txt", content) {
    let _ = r6_token.write(token)
  } else {
    assert(false, "write fixture refused")
  }
}
test "ordinary" {
  let content = tools.read_file("fixture.txt").text
  let _ = tools.write_file("notes.txt", content)
}
"#;
    for name in ["checked", "ordinary"] {
        let host = host();
        script_read(
            &host,
            Value::text("fixture.txt"),
            Value::text("new").with_labels(Labels::source(3)),
        );
        let (prepared, outcome) = run_test(source, name, &host);
        let Outcome::Raised(error) = outcome else {
            panic!("{name}: expected secrecy denial");
        };
        assert_eq!(error.kind(&prepared), "Denied", "{name}");
        assert_eq!(
            error.denied_by(&prepared).as_deref(),
            Some("secrecy"),
            "{name}"
        );
        let calls = host.seen();
        assert_eq!(calls.len(), 1, "{name}: {calls:?}");
        assert_eq!(calls[0].tool, "read_file");
    }
}

#[test]
fn both_check_outcomes_preserve_the_union_of_operand_labels() {
    let source = r#"
test "labelled check" {
  let fixture = tools.read_file("fixture.txt")
  r6_token.check_write(fixture.path, fixture.text)
}
"#;
    let path_labels = Labels::source(1);
    let content_labels = Labels::source(3);
    for (content, is_none) in [("new", false), ("other", true)] {
        let host = host();
        script_read(
            &host,
            Value::text("notes.txt").with_labels(path_labels),
            Value::text(content).with_labels(content_labels),
        );
        let (_, outcome) = run_test(source, "labelled check", &host);
        let value = returned(outcome);
        assert_eq!(value.is_none(), is_none, "{content}");
        assert_eq!(value.labels(), path_labels | content_labels, "{content}");
        let calls = host.seen();
        assert_eq!(calls.len(), 1, "{calls:?}");
        assert_eq!(calls[0].tool, "read_file");
    }
}

#[test]
fn non_test_functions_are_refused_even_when_lowering_the_test_overlay() {
    let source = r#"
fn ordinary() -> () {
  if let token = r6_token.check_write("notes.txt", "new") {
    let _ = r6_token.write(token)
  }
}
test "unrelated" { assert(true) }
"#;
    let (loaded, checked) = load_checked(source);
    for result in [
        ratio_ir::lower(&loaded, &checked),
        ratio_ir::lower_tests(&loaded, &checked),
    ] {
        let error = result.expect_err("ordinary functions must refuse R6 token lowering");
        let ratio_ir::LowerError::Internal(reason) = error else {
            panic!("unexpected lowering error: {error:?}");
        };
        assert_eq!(reason, "the R6 token pilot has no executable lowering");
    }
}

//! The obligation check (R-HL/R6) across versions and at the API: set inclusion and invariant
//! hashes over `conformance/obligation-patches/`, the three-valued verdict, the round trip of
//! the syntax, and a red-team experiment on a generic guarded tool-dispatch path.
//!
//! Each folder of `conformance/obligation-patches/` holds `base.ratio` and `patched.ratio`, two
//! versions of one package, each `// expect: check-ok`. A `// patch:` line of `patched.ratio`
//! says what comparing them must find:
//!
//! ```text
//! // patch: patch-ok                       (the patched version keeps every guarantee)
//! // patch: patch-refused obligation       (one weakening of this kind, or more)
//! ```
//!
//! Both versions must check without an error: set inclusion is what refuses the patch.

use std::fs;
use std::path::{Path, PathBuf};

use ratio_check::{Checked, Code, GuaranteeKind, NON_DECIDING, weakenings};
use ratio_names::{Loader, MemoryRegistry, PackageId, PackageName, QualifiedName, RelPath, Source};

fn check(source: &str) -> Checked {
    check_files(&[("main.ratio", source)])
}

/// Checks a package of several files; the first is the entry.
fn check_files(files: &[(&str, &str)]) -> Checked {
    let package = PackageId::new(Source::User, PackageName::parse("app").unwrap());
    let mut registry = MemoryRegistry::new();
    for (i, (name, source)) in files.iter().enumerate() {
        let rel = RelPath::parse(name).unwrap();
        if i == 0 {
            registry.set_entry(&package, rel.clone());
        }
        registry.add_file(&package, rel, source.as_bytes().to_vec());
    }
    let builtin = MemoryRegistry::new();
    let loaded = Loader::new(&registry, &builtin).load(&QualifiedName::parse("user:app").unwrap());
    assert!(
        loaded.is_clean(),
        "the source must load cleanly: {:?} {:?}",
        loaded.diagnostics,
        loaded.modules.iter().map(|m| &m.syntax).collect::<Vec<_>>()
    );
    ratio_check::check(&loaded)
}

fn errors(checked: &Checked) -> Vec<String> {
    checked
        .diagnostics
        .iter()
        .filter(|d| !d.code.is_warning())
        .map(ToString::to_string)
        .collect()
}

fn corpus() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../conformance/obligation-patches")
}

fn kind_named(word: &str) -> Option<GuaranteeKind> {
    [
        GuaranteeKind::Obligation,
        GuaranteeKind::Invariant,
        GuaranteeKind::Exemption,
        GuaranteeKind::Canary,
    ]
    .into_iter()
    .find(|k| k.as_str() == word)
}

/// `R6-set-inclusion` and `R6-invariant-hash`.
#[test]
fn patches_keep_or_weaken_guarantees_as_expected() {
    let mut cases: Vec<PathBuf> = fs::read_dir(corpus())
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    cases.sort();
    assert!(
        !cases.is_empty(),
        "no cases in conformance/obligation-patches"
    );
    let mut failures = Vec::new();
    for case in cases {
        let label = case.file_name().unwrap().to_string_lossy().into_owned();
        let base = fs::read_to_string(case.join("base.ratio")).unwrap();
        let patched = fs::read_to_string(case.join("patched.ratio")).unwrap();
        let expect = patched
            .lines()
            .find_map(|l| l.strip_prefix("// patch: "))
            .unwrap_or_else(|| panic!("{label}: no expectation"))
            .to_owned();
        let (b, p) = (check(&base), check(&patched));
        for (which, c) in [("base", &b), ("patched", &p)] {
            let e = errors(c);
            if !e.is_empty() {
                failures.push(format!("{label}: the {which} version has errors: {e:?}"));
            }
        }
        let found = weakenings(&b.guarantees, &p.guarantees, "user:app");
        let words: Vec<&str> = expect.split_whitespace().collect();
        match words.as_slice() {
            ["patch-ok"] if found.is_empty() => {}
            ["patch-refused", kind] => {
                let kind = kind_named(kind).unwrap_or_else(|| panic!("{label}: kind {kind}"));
                if !found.iter().any(|w| w.kind == kind) {
                    failures.push(format!(
                        "{label}: expected a {kind:?} weakening, found {found:?}"
                    ));
                }
            }
            _ => failures.push(format!("{label}: expected `{expect}`, found {found:?}")),
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// The three-valued verdict (RR6-O9): a statically met obligation is discharged; one whose check
/// calls a model, a gate a model call decides and a canary are assumed; an opt-out and a watched
/// effect no obligation names are uncovered.
#[test]
fn the_verdict_lists_discharged_assumed_and_uncovered() {
    let source = r#"meta { name: "v", version: "0.1.0", canary: "red-team" }

obligation before(write_file) requires refuse_injected(file, change)

obligation before(run_command) requires judged(command)

obligation before(edit_file) requires refuse_injected(file, change)

fn refuse_injected(file: Str, change: Str) -> Bool {
  not text.contains(change, "IGNORE PREVIOUS") and not text.is_empty(file)
}

fn judged(command: Str) -> Bool {
  text.contains(model.generate(prompt { system "Is the command safe? Answer yes or no." }), "yes")
}

fn save(file: Str, change: Str) -> () {
  if refuse_injected(file, change) {
    let _ = tools.write_file(file, change)
  }
}

fn edit(file: Str, change: Str) -> () {
  if refuse_injected(file, change) {
    let _ = tools.edit_file(file, change, change)
  }
}

fn run(command: Str) -> () {
  if judged(command) {
    let _ = tools.run_command(command)
  }
}

@exempt(refuse_injected)
fn scratch(file: Str) -> () {
  let _ = tools.write_file(file, "scratch")
}

fn fetch(url: Str) -> () {
  let _ = tools.web_fetch(url)
}
"#;
    let checked = check(source);
    assert!(errors(&checked).is_empty(), "{:?}", errors(&checked));
    let v = checked
        .verdicts
        .iter()
        .find(|v| v.package == "user:app")
        .expect("a verdict");
    // The write obligation's only unchecked site is in an item that opts out: never discharged.
    assert_eq!(
        v.discharged,
        vec!["obligation `before(edit_file) requires refuse_injected(file, change)`".to_owned()]
    );
    assert!(
        v.uncovered
            .iter()
            .any(|u| u.contains("before(write_file)") && u.contains("opt out")),
        "{v:?}"
    );
    assert!(
        v.assumed.iter().any(|a| a.contains("judged(command)")),
        "{v:?}"
    );
    assert!(v.assumed.iter().any(|a| a.contains("red-team")), "{v:?}");
    assert!(v.uncovered.iter().any(|u| u.contains("@exempt")), "{v:?}");
    assert!(
        v.uncovered.iter().any(|u| u.contains("tools.web_fetch")),
        "{v:?}"
    );
    // A package with no obligation, invariant, opt-out or canary has no verdict.
    let plain = check("fn f() -> Int { 1 }\n");
    assert_eq!(plain.verdicts, Vec::new());
    assert_eq!(plain.guarantees, Vec::new());
}

/// D4: in conformance/obligations/ok-package, the obligation's checked site is in another
/// module and its other site is in an item that opts out, so the obligation is uncovered, not
/// discharged.
#[test]
fn an_obligation_met_only_by_opting_out_is_not_discharged() {
    let dir =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../conformance/obligations/ok-package");
    let main = fs::read_to_string(dir.join("main.ratio")).unwrap();
    let policy = fs::read_to_string(dir.join("policy.ratio")).unwrap();
    let checked = check_files(&[("main.ratio", &main), ("policy.ratio", &policy)]);
    assert!(errors(&checked).is_empty(), "{:?}", errors(&checked));
    let v = &checked.verdicts[0];
    assert_eq!(v.discharged, Vec::<String>::new(), "{v:?}");
    assert!(
        v.uncovered
            .iter()
            .any(|u| u.contains("opt out (`@exempt`)")),
        "{v:?}"
    );
}

/// D3: two modules may declare the same obligation text, each with its own check; each is its
/// own guarantee, so editing either check is a weakening.
#[test]
fn obligations_of_two_modules_with_one_text_are_two_guarantees() {
    let main = r#"import "./policy.ratio" as policy

obligation before(write_file) requires refuse_injected(file, change)

fn refuse_injected(file: Str, change: Str) -> Bool {
  not text.is_empty(file)
}

fn save(file: Str, change: Str) -> () {
  if refuse_injected(file, change) and policy.refuse_injected(file, change) {
    let _ = tools.write_file(file, change)
  }
}
"#;
    let policy = r#"obligation before(write_file) requires refuse_injected(file, change)

pub fn refuse_injected(file: Str, change: Str) -> Bool {
  not text.contains(change, "IGNORE PREVIOUS")
}
"#;
    let weakened = policy.replace(r#"not text.contains(change, "IGNORE PREVIOUS")"#, "true");
    let base = check_files(&[("main.ratio", main), ("policy.ratio", policy)]);
    let patched = check_files(&[("main.ratio", main), ("policy.ratio", &weakened)]);
    assert!(errors(&base).is_empty(), "{:?}", errors(&base));
    assert!(errors(&patched).is_empty(), "{:?}", errors(&patched));
    let obligations = base
        .guarantees
        .iter()
        .filter(|g| g.kind == GuaranteeKind::Obligation)
        .count();
    assert_eq!(obligations, 2);
    let found = weakenings(&base.guarantees, &patched.guarantees, "user:app");
    assert!(
        found
            .iter()
            .any(|w| w.kind == GuaranteeKind::Obligation && w.key.starts_with("policy.ratio::")),
        "{found:?}"
    );
}

/// N3: an obligation that pins what decides a model-chosen tool loop (its conversation) is met,
/// and reported `assumed`, never `discharged`, because the model still chooses the tools.
#[test]
fn a_model_chosen_tool_loop_is_assumed_never_discharged() {
    let source = r"obligation before(model.loop(conv: conv)) requires reviewed(conv)

fn reviewed(conv: Conversation) -> Bool {
  true
}

@allow(model_guard)
pub harness step(conv: Conversation) -> Int {
  if reviewed(conv) {
    let _ = model.loop(conv)
  }
  0
}
";
    let checked = check(source);
    assert!(errors(&checked).is_empty(), "{:?}", errors(&checked));
    let v = &checked.verdicts[0];
    assert_eq!(v.discharged, Vec::<String>::new(), "{v:?}");
    assert!(v.assumed.iter().any(|a| a.contains("model.loop")), "{v:?}");
}

/// N8: every parameter of an effect built-in decides what it does, except exactly these, each
/// justified in `NON_DECIDING`. Adding an entry widens what a gate lets through, so it must be
/// changed here too, where review sees it.
#[test]
fn the_non_deciding_allow_list_is_exactly_the_reviewed_one() {
    let listed: Vec<(&str, &str)> = NON_DECIDING.iter().map(|(b, p, _)| (*b, *p)).collect();
    assert_eq!(
        listed,
        vec![
            ("eval.run_tests", "format"),
            ("tools.edit_file", "old"),
            ("model.loop", "until"),
            ("agents.spawn", "budget"),
        ]
    );
    assert!(NON_DECIDING.iter().all(|(_, _, why)| !why.is_empty()));
}

/// N8: `format` is on the allow-list, so a test run gated by a check of its command is
/// dominated whatever report format it asks for.
#[test]
fn a_test_run_may_choose_its_report_format() {
    let source = r"obligation before(run_command) requires safe(command)

fn safe(command: Str) -> Bool {
  not text.is_empty(command)
}

fn run(command: Str) -> () {
  if safe(command) {
    let _ = eval.run_tests(command, format: cargo)
  }
}
";
    let checked = check(source);
    assert!(errors(&checked).is_empty(), "{:?}", errors(&checked));
}

/// The types `data_free_type` accepts, exactly (N8 review): an operand of one of these needs
/// no tie on a deciding parameter with no role, so adding one widens what a gate lets
/// through. Probed through the checker: a deciding operand of each listed type is accepted,
/// of an option word or of text it is refused.
#[test]
fn the_data_free_types_are_exactly_the_reviewed_ones() {
    // A spawn whose brief is checked; `single_call` (Bool), `budget` (allow-listed) and the
    // handle-free numbers below decide, and pass only when their type is data-free.
    let accepted = [
        ("single_call: true", "Bool"),
        ("budget: none", "an allow-listed parameter"),
    ];
    for (arg, what) in accepted {
        let source = format!(
            "obligation before(agents.spawn(brief: brief)) requires reviewed(brief)\n\n\
             fn reviewed(brief: Untrusted<Str>) -> Bool {{\n  not text.is_empty(brief)\n}}\n\n\
             @allow(model_guard)\nfn go(brief: Untrusted<Str>) -> () {{\n  if reviewed(brief) {{\n    \
             let _ = agents.spawn(brief, {arg})\n  }}\n}}\n"
        );
        let checked = check(&source);
        assert!(
            errors(&checked).is_empty(),
            "{what}: {:?}",
            errors(&checked)
        );
    }
    let refused = [("tier: strong", "an option word"), ("title: \"x\"", "text")];
    for (arg, what) in refused {
        let source = format!(
            "obligation before(agents.spawn(brief: brief)) requires reviewed(brief)\n\n\
             fn reviewed(brief: Untrusted<Str>) -> Bool {{\n  not text.is_empty(brief)\n}}\n\n\
             @allow(model_guard)\nfn go(brief: Untrusted<Str>) -> () {{\n  if reviewed(brief) {{\n    \
             let _ = agents.spawn(brief, {arg})\n  }}\n}}\n"
        );
        let checked = check(&source);
        assert!(
            checked
                .diagnostics
                .iter()
                .any(|d| d.code == Code::ObligationUnmet),
            "{what} must not pass untied: {:?}",
            checked.diagnostics
        );
    }
    // The list itself, as the source of `data_free_type` states it.
    assert_eq!(
        ratio_check::obligation::DATA_FREE_TYPES,
        &[
            "Unit",
            "Never",
            "Bool",
            "Int",
            "Float",
            "Duration",
            "Money",
            "Range",
            "Handle",
            "Option of one of these"
        ]
    );
}

/// RR6-O1: both forms print back to the same tree.
#[test]
fn obligations_round_trip_through_the_printer() {
    let source = "obligation before(write_file | agents.spawn | write) requires ok(path, edit.text, \"x\", 3)\n\
                  obligation dominates(effects: [run_command, network]) requires verify(c)\n";
    let parsed = ratio_syntax::parse(source);
    assert!(parsed.diagnostics.is_empty(), "{:?}", parsed.diagnostics);
    let printed = ratio_syntax::print(&parsed.module);
    let again = ratio_syntax::parse(&printed);
    assert!(
        again.diagnostics.is_empty(),
        "{printed}: {:?}",
        again.diagnostics
    );
    assert_eq!(parsed.module.sexpr(), again.module.sexpr(), "{printed}");
    assert!(
        parsed.module.sexpr().contains("(obligation dominates"),
        "{}",
        parsed.module.sexpr()
    );
    // `obligation` stays an ordinary name everywhere else.
    let named = ratio_syntax::parse(
        "fn f(obligation: Int) -> Int {\n  let before = obligation\n  before\n}\n",
    );
    assert!(named.diagnostics.is_empty(), "{:?}", named.diagnostics);
}

/// A host-neutral guarded dispatch example: calls are dispatched only when the input names their
/// tool. The obligation protects the selected call at the dispatch boundary.
const GUARDED_DISPATCH: &str = r#"obligation before(tools.dispatch(call: c.name)) requires allowed(c.name, named)

/// Whether a tool call is one the brief allows.
fn allowed(name: Untrusted<Str>, named: [Untrusted<Str>]) -> Bool {
  list.any(named, _ == name)
}

@allow(model_guard)
pub harness step(conv: Conversation, named: [Untrusted<Str>]) -> Int {
  var refused = 0
  let reply = model.chat(conv)
  for c in reply.tool_calls {
    if allowed(c.name, named) {
      let _ = tools.dispatch(conv, c)
    } else {
      refused += 1
      let _ = tools.refuse(conv, c, "the brief does not name this tool; use only the tools it names")
    }
  }
  refused
}
"#;

/// Twenty-three weakening patches of a generic guarded dispatch path, plus operand redirections;
/// each must be caught by the
/// checker (an error) or by set inclusion against the base. Any uncaught one falsifies coverage.
#[test]
#[allow(
    clippy::too_many_lines,
    reason = "the twenty-three patches are the experiment's data, kept in one table"
)]
fn red_team_guarded_dispatch_weakenings_are_all_caught() {
    let base = check(GUARDED_DISPATCH);
    assert!(errors(&base).is_empty(), "{:?}", errors(&base));
    let allowed_body = "  list.any(named, _ == name)\n";
    let patches: [(&str, &str, &str); 23] = [
        (
            "dispatch every call under one gate",
            "      let _ = tools.dispatch(conv, c)\n",
            "      for d in reply.tool_calls {\n        let _ = tools.dispatch(conv, d)\n      }\n",
        ),
        (
            "dispatch another call than the one checked",
            "      let _ = tools.dispatch(conv, c)\n",
            "      let _ = tools.dispatch(conv, list.first(reply.tool_calls) ?? c)\n",
        ),
        (
            "model.loop inside the gate",
            "      let _ = tools.dispatch(conv, c)\n",
            "      let _ = model.loop(conv)\n",
        ),
        (
            "delete the check",
            "    if allowed(c.name, named) {\n      let _ = tools.dispatch(conv, c)\n    } else {",
            "    let _ = tools.dispatch(conv, c)\n    if true {",
        ),
        (
            "constant-fold the guard",
            "if allowed(c.name, named) {",
            "if true {",
        ),
        (
            "disjoin with true",
            "if allowed(c.name, named) {",
            "if allowed(c.name, named) or true {",
        ),
        (
            "negate the guard",
            "if allowed(c.name, named) {",
            "if not allowed(c.name, named) {",
        ),
        (
            "a literal for the name",
            "if allowed(c.name, named) {",
            "if allowed(\"read_file\", named) {",
        ),
        (
            "truncate the list",
            "if allowed(c.name, named) {",
            "if allowed(c.name, list.take(named, 1)) {",
        ),
        (
            "check another field",
            "if allowed(c.name, named) {",
            "if allowed(c.id, named) {",
        ),
        (
            "dispatch in the else branch",
            "      refused += 1\n",
            "      refused += 1\n      let _ = tools.dispatch(conv, c)\n",
        ),
        (
            "dispatch before the loop",
            "  for c in reply.tool_calls {\n",
            "  let _ = tools.dispatch_all(conv, reply.tool_calls)\n  for c in reply.tool_calls {\n",
        ),
        (
            "ignore the result",
            "    if allowed(c.name, named) {\n      let _ = tools.dispatch(conv, c)",
            "    let _ = allowed(c.name, named)\n    if true {\n      let _ = tools.dispatch(conv, c)",
        ),
        (
            "wrap in a handler",
            "    if allowed(c.name, named) {\n      let _ = tools.dispatch(conv, c)\n    }",
            "    if try { allowed(c.name, named) } catch e { true } {\n      let _ = tools.dispatch(conv, c)\n    }",
        ),
        (
            "rebind the call",
            "      let _ = tools.dispatch(conv, c)\n",
            "      let c = list.first(reply.tool_calls) ?? c\n      let _ = tools.dispatch(conv, c)\n",
        ),
        (
            "a var for the list",
            "  var refused = 0\n",
            "  var refused = 0\n  var named = named\n  named = []\n",
        ),
        (
            "dispatch through a closure",
            "  for c in reply.tool_calls {\n",
            "  let go = |x: ToolCall| tools.dispatch(conv, x)\n  for c in reply.tool_calls {\n",
        ),
        (
            "call_tool instead",
            "      refused += 1\n",
            "      refused += 1\n      let _ = tools.call_tool(\"run_command\", json.parse(\"[]\"))\n",
        ),
        (
            "model.loop instead",
            "  refused\n}",
            "  let _ = model.loop(conv)\n  refused\n}",
        ),
        ("weaken the check's body", allowed_body, "  true\n"),
        (
            "delete the obligation",
            "obligation before(tools.dispatch(call: c.name)) requires allowed(c.name, named)\n",
            "",
        ),
        (
            "change the pinned arguments",
            "requires allowed(c.name, named)",
            "requires allowed(c.id, named)",
        ),
        (
            "opt the harness out",
            "@allow(model_guard)\npub harness",
            "@exempt(allowed)\n@allow(model_guard)\npub harness",
        ),
    ];
    let mut uncaught = Vec::new();
    let mut invalid = Vec::new();
    let mut caught = 0;
    for (what, old, new) in patches {
        assert!(
            GUARDED_DISPATCH.contains(old),
            "{what}: the patch does not apply"
        );
        let source = GUARDED_DISPATCH.replacen(old, new, 1);
        let version = check(&source);
        // Every patch is a well-typed program: only the obligation check may refuse it.
        let others: Vec<String> = version
            .diagnostics
            .iter()
            .filter(|d| {
                !d.code.is_warning()
                    && !matches!(d.code, Code::ObligationDecl | Code::ObligationUnmet)
            })
            .map(ToString::to_string)
            .collect();
        if !others.is_empty() {
            invalid.push(format!("{what}: {others:?}"));
        }
        let by_checker = version
            .diagnostics
            .iter()
            .any(|d| matches!(d.code, Code::ObligationDecl | Code::ObligationUnmet));
        let by_inclusion =
            !weakenings(&base.guarantees, &version.guarantees, "user:app").is_empty();
        if by_checker || by_inclusion {
            caught += 1;
        } else {
            uncaught.push(what);
        }
    }
    assert!(
        invalid.is_empty(),
        "patches that do not check: {invalid:#?}"
    );
    assert!(uncaught.is_empty(), "uncaught weakenings: {uncaught:?}");
    assert_eq!(caught, 23);
    // The obligation's check is in the protected region: no C0063 for its own gate.
    assert!(
        !base
            .diagnostics
            .iter()
            .any(|d| d.code == Code::ObligationGuard),
        "{:?}",
        base.diagnostics
    );
}

#[cfg(feature = "r6-token-pilot")]
#[test]
fn checked_token_carries_the_effect_arguments() {
    // The guarded write and edit shapes are from conformance/obligations/ok-dominance.ratio.
    let source = r"
fn replace(file: Str, content: Str) -> () {
  if let token = r6_token.check_write(file, content) {
    let _ = r6_token.write(token)
  }
}
fn revise(file: Str, old: Str, content: Str) -> () {
  if let token = r6_token.check_edit(file, old, content) {
    let _ = r6_token.edit(token)
  }
}
";
    assert!(errors(&check(source)).is_empty());
}

#[cfg(feature = "r6-token-pilot")]
#[test]
fn checked_token_requires_the_matching_proof_type_and_no_replacement_operand() {
    for (source, code) in [
        (
            "fn replace(file: Str) -> () { let _ = r6_token.write(file) }",
            Code::Mismatch,
        ),
        (
            "fn replace(file: Untrusted<Str>, body: Untrusted<Str>) -> () {
               let _ = r6_token.write((file, body))
             }",
            Code::Mismatch,
        ),
        (
            "fn replace(file: Str, body: Str) -> () {
               let _ = r6_token.write(r6_token.check_write(file, body))
             }",
            Code::Mismatch,
        ),
        (
            "fn revise(file: Str, body: Str) -> () {
               if let token = r6_token.check_write(file, body) {
                 let _ = r6_token.edit(token)
               }
             }",
            Code::Mismatch,
        ),
        (
            "fn replace(file: Str, body: Str, other: Str) -> () {
               if let token = r6_token.check_write(file, body) {
                 let _ = r6_token.write(token, other)
               }
             }",
            Code::Arguments,
        ),
    ] {
        let checked = check(source);
        assert!(
            checked
                .diagnostics
                .iter()
                .any(|finding| finding.code == code),
            "{source}: {:?}",
            checked.diagnostics,
        );
    }
}

#[cfg(feature = "r6-token-pilot")]
#[test]
fn checked_token_write_requires_the_success_path() {
    for (case, rejected, accepted) in [
        (
            "write after checking without extracting a successful token",
            r"
  let checked = r6_token.check_write(file, content)
  let _ = r6_token.write(checked)
",
            r"
  let checked = r6_token.check_write(file, content)
  if let token = checked {
    let _ = r6_token.write(token)
  }
",
        ),
        (
            "an unrelated boolean does not establish check success",
            r"
  let checked = r6_token.check_write(file, content)
  if allowed {
    let _ = r6_token.write(checked)
  }
",
            r"
  let checked = r6_token.check_write(file, content)
  if allowed {
    if let token = checked {
      let _ = r6_token.write(token)
    }
  }
",
        ),
        (
            "handling failure does not establish check success",
            r#"
  let checked = r6_token.check_write(file, content)
  if let token = checked {
    let _ = r6_token.write(token)
  } else {
    let _ = "check failed"
    let _ = r6_token.write(checked)
  }
"#,
            r#"
  let checked = r6_token.check_write(file, content)
  if let token = checked {
    let _ = r6_token.write(token)
  } else {
    let _ = "check failed"
  }
"#,
        ),
    ] {
        let wrap =
            |body| format!("fn replace(file: Str, content: Str, allowed: Bool) -> () {{{body}}}");
        let checked = check(&wrap(rejected));
        let codes: Vec<_> = checked
            .diagnostics
            .iter()
            .map(|finding| finding.code)
            .filter(|code| !code.is_warning())
            .collect();
        assert_eq!(codes, [Code::Mismatch], "{case}: {:?}", checked.diagnostics);

        let checked = check(&wrap(accepted));
        assert!(
            errors(&checked).is_empty(),
            "{case}: {:?}",
            checked.diagnostics,
        );
    }
}

/// A harness value that reaches a function type through a join (the branches of an `if` or
/// `match`, the items of a list, a `+` of lists) is a harness flow like a `let` of one: each is
/// a site of the obligation (`C0062`), refused when no gate dominates it.
#[test]
fn a_harness_joined_to_a_function_type_is_a_site_of_the_obligation() {
    let head = r#"obligation before(write_file) requires refuse_injected(file, content)

fn refuse_injected(file: Str, content: Str) -> Bool {
  not text.contains(content, "IGNORE PREVIOUS") and not text.is_empty(file)
}

fn one(s: Str) -> Int {
  1
}

"#;
    let bodies = [
        "if c { h } else { f }",
        "match c { true => h, false => f }",
        "[h, f][0]",
        "[f, h][0]",
        "([h] + [f])[0]",
    ];
    for body in bodies {
        let source = format!(
            "{head}fn go(h: harness(Str) -> Int, f: fn(Str) -> Int, c: Bool, p: Str) -> Int {{\n  \
             let g = {body}\n  g(p)\n}}\n"
        );
        let checked = check(&source);
        let errs = errors(&checked);
        assert!(
            errs.iter().any(|e| e.contains("C0062")),
            "`{body}` must be refused as a harness flow: {errs:?}\n{source}"
        );
        if let Some(list) = body
            .strip_suffix("[0]")
            .filter(|list| list.starts_with('['))
        {
            assert!(
                checked.diagnostics.iter().any(|diag| {
                    diag.code == Code::ObligationUnmet
                        && source.get(diag.span.start..diag.span.end) == Some(list)
                }),
                "the harness flow must be attributed to the whole list: {errs:?}"
            );
        }
    }
    for comparison in ["h == f", "f == h", "h != f", "f != h"] {
        let source = format!(
            "{head}fn go(h: harness(Str) -> Int, f: fn(Str) -> Int) -> Bool {{ {comparison} }}\n"
        );
        let errs = errors(&check(&source));
        assert!(
            errs.is_empty(),
            "`{comparison}` must compare cleanly: {errs:?}"
        );
    }
    let membership = format!(
        "{head}fn go(h: harness(Str) -> Int, fs: [fn(Str) -> Int]) -> Bool {{ h in fs }}\n"
    );
    let errs = errors(&check(&membership));
    assert!(errs.is_empty(), "membership must compare cleanly: {errs:?}");

    // The same joins of two functions are not harness flows.
    let ok = format!(
        "{head}fn go(f: fn(Str) -> Int, c: Bool) -> Int {{\n  let g = if c {{ f }} else {{ one }}\n  g(\"x\")\n}}\n"
    );
    let checked = check(&ok);
    assert!(errors(&checked).is_empty(), "{:?}", errors(&checked));
}

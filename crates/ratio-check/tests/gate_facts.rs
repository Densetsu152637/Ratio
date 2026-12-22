//! Source spans and result provenance exported for acceptance-gate linting.

use std::collections::HashSet;

use ratio_check::{Checked, Code, Key, Stated};
use ratio_names::{Loader, MemoryRegistry, PackageId, PackageName, QualifiedName, RelPath, Source};

fn check(source: &str) -> Checked {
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
        "diagnostics: {:?}, internal errors: {:?}",
        checked.diagnostics,
        checked.internal_errors()
    );
    checked
}

fn key(source: &str, expression: &str) -> Key {
    let start = source.find(expression).expect("expression in test fixture");
    Key {
        start,
        end: start + expression.len(),
    }
}

#[test]
fn model_guard_spans_name_only_the_conditions_of_warned_sites() {
    let source = r#"
type Reply = { write: Bool, choose: Bool, approve: Bool, note: Str }
enum Attempt { Accept, Retry }

fn guarded_write(p: Prompt, file: Str) -> Attempt {
  let r = model.generate_as::<Reply>(p)
  if r.write {
    let _ = tools.write_file(file, "accepted")
    Attempt.Accept
  } else {
    Attempt.Retry
  }
}

fn choose(p: Prompt) -> Attempt {
  let r = model.generate_as::<Reply>(p)
  if r.choose { Attempt.Accept } else { Attempt.Retry }
}

fn guarded_trust(p: Prompt) -> Attempt {
  let r = model.generate_as::<Reply>(p)
  if r.approve {
    let note = trust(r.note, because: "the review passed")
    log.info("accepted", note)
    Attempt.Accept
  } else {
    Attempt.Retry
  }
}
"#;

    let checked = check(source);
    let codes: Vec<_> = checked
        .diagnostics
        .iter()
        .filter_map(|d| matches!(d.code, Code::ModelGuard | Code::ModelTrust).then_some(d.code))
        .collect();
    assert_eq!(codes, [Code::ModelGuard, Code::ModelTrust]);
    assert_eq!(
        checked.tables[0].model_guard_spans,
        HashSet::from([key(source, "r.write"), key(source, "r.approve")])
    );
}

#[test]
fn stated_callbacks_describe_results_at_the_argument_span() {
    let source = r#"
type Reply = { confidence: Float }

fn accept_on_confidence(p: Prompt) -> Cascaded<Reply> {
  model.cascade::<Reply>(p, tiers: ["local:small", "local:large"],
    accept: |r| { return r.value.confidence >= 0.8 })
}

fn accept_unconditionally(p: Prompt) -> Cascaded<Reply> {
  model.cascade::<Reply>(p, tiers: ["local:small", "local:large"],
    accept: |r| {
      let _ = r.value.confidence
      true
    })
}
"#;

    let checked = check(source);
    let callbacks = &checked.tables[0].stated_callbacks;
    let authored = key(source, "|r| { return r.value.confidence >= 0.8 }");
    let clean = key(
        source,
        "|r| {\n      let _ = r.value.confidence\n      true\n    }",
    );

    assert!(
        callbacks.get(&authored).is_some_and(|result| result.value),
        "missing stated result at the callback argument: {callbacks:?}"
    );
    assert_eq!(
        callbacks.get(&clean).copied().unwrap_or_default(),
        Stated::default()
    );
}

#[test]
fn repeated_local_checks_use_the_provenance_of_each_call() {
    let source = r#"
type Reply = { score: Int }

fn evaluate(p: Prompt) -> CheckReport {
  let reply = model.generate_as::<Reply>(p)
  let is_positive = |score: Int| score > 0
  let positive: Check<Int> = { name: "positive local", run: is_positive }
  let checks = [positive, positive, positive, positive, positive, positive, positive, positive]
  let _ = think.check(1, checks)
  let _ = think.check(reply.score, checks)
  let _ = think.check(2, checks)
  let _ = think.check(reply.score + 1, checks)
  think.check(3, [{ name: "positive inline", run: |score| score > 0 }])
}
"#;

    let checked = check(source);
    let callbacks = &checked.tables[0].stated_callbacks;
    let local_results: Vec<_> = source
        .match_indices(", checks)")
        .map(|(offset, _)| {
            let start = offset + ", ".len();
            let span = Key {
                start,
                end: start + "checks".len(),
            };
            callbacks
                .get(&span)
                .unwrap_or_else(|| panic!("missing local checks argument at {span:?}"))
                .value
        })
        .collect();
    assert_eq!(local_results, [false, true, false, true]);

    let inline = key(
        source,
        r#"[{ name: "positive inline", run: |score| score > 0 }]"#,
    );
    assert_eq!(callbacks.get(&inline), Some(&Stated::default()));
}

#[test]
fn distinct_gate_specializations_stop_at_the_item_walk_budget() {
    use std::fmt::Write as _;

    const MAX_WALKS: usize = 64;
    const GATES: usize = 80;
    let mut source = String::from("fn many_gates() -> () {\n");
    // Each score callback needs a fresh specialization to see the clean sample.
    for gate in 0..GATES {
        writeln!(
            source,
            "  let _ = think.best_of(3, || 1.0, |x| x + {gate}.0, \
             early_stop: true, good_enough: 0.9)"
        )
        .unwrap();
    }
    source.push_str(
        "}\n\nfn one_gate() -> Scored<Float> {\n  \
         think.best_of(3, || 1.0, |x| x * 2.0, early_stop: true, good_enough: 0.9)\n}\n",
    );

    let checked = check(&source);
    let table = &checked.tables[0];
    let facts = &table.stated_callbacks;
    let first = key(&source, "|x| x + 0.0");
    let last = key(&source, &format!("|x| x + {}.0", GATES - 1));
    let separate = key(&source, "|x| x * 2.0");
    assert!(table.gate_budget_exhausted);
    assert_eq!(facts.get(&first), Some(&Stated::default()));
    assert!(!facts.contains_key(&last));
    assert_eq!(facts.get(&separate), Some(&Stated::default()));
    assert!(
        facts.len() <= MAX_WALKS + 1,
        "got {} facts across the budgeted item and the separate gate",
        facts.len()
    );
}

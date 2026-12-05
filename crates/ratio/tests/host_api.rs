//! The host-facing requests of the facade: rendering a prompt without a model call, the constant
//! texts of a package, and the session store's seal epoch.

use std::sync::Arc;

const SOURCE: &str = r#"
const GREETING = "Hello, " + "world."
const LIMIT = 3
const DYNAMIC = "n=" + text.show(LIMIT)

prompt review(issue: Str, files: [Untrusted<Str>]) {
  system  "You review code."
  instruct "Find the cause of the failure."
  task    issue
  for f in files { data f as "file" }
  if issue == "" { note "No issue was given." } else { note "Be brief." }
  instruct "Reply in " + "English."
}

fn build(issue: Str) -> Prompt { review(issue, ["a.rs"]) }

fn hash(issue: Str) -> Str { model.prompt_hash(review(issue, ["a.rs"])) }
"#;

fn load(source: &str) -> (ratio::ir::Program, Arc<ratio::Prepared>) {
    let package = ratio::PackageId::new(
        ratio::Source::User,
        ratio::names::PackageName::parse("app").unwrap(),
    );
    let main = ratio::RelPath::parse("main.ratio").unwrap();
    let mut registry = ratio::MemoryRegistry::new();
    registry.set_entry(&package, main.clone());
    registry.add_file(&package, main, source.as_bytes().to_vec());
    let builtin = ratio::MemoryRegistry::new();
    let loaded = ratio::Loader::new(&registry, &builtin)
        .load(&ratio::QualifiedName::parse("user:app").unwrap());
    let checked = ratio::check(&loaded);
    let program = ratio::lower(&loaded, &checked).expect("a clean check lowers");
    let prepared = ratio::prepare(&program).unwrap();
    (program, prepared)
}

fn run(prepared: &Arc<ratio::Prepared>, name: &str, arg: &str) -> ratio::Value {
    let entry = prepared.find("main.ratio", name).unwrap();
    let eval = ratio::evaluate(
        Arc::clone(prepared),
        entry,
        vec![ratio::Value::text(arg)],
        ratio::Limits::default(),
        ratio::CancelToken::new(),
    )
    .unwrap();
    match ratio::block_on(eval).outcome {
        ratio::Outcome::Returned(v) => v,
        ratio::Outcome::Raised(e) => panic!("raised: {e:?}"),
    }
}

#[test]
fn render_prompt_gives_the_messages_the_interpreter_would_send() {
    let (_, prepared) = load(SOURCE);
    let prompt = run(&prepared, "build", "it crashes");
    let rendered = ratio::render_prompt(&prepared, &prompt).expect("renders");
    assert_eq!(rendered.system_text(), "You review code.");
    assert_eq!(rendered.messages.len(), 1);
    let user = rendered.messages[0].text();
    assert!(
        user.starts_with("Find the cause of the failure.\n\nit crashes"),
        "{user}"
    );
    assert!(
        user.contains("<data label=\"file\">\na.rs\n</data>"),
        "{user}"
    );
    assert!(user.contains("Be brief."), "{user}");
    assert!(user.ends_with("Reply in English."), "{user}");
    // The hash is the one `model.prompt_hash` returns for the same prompt inside a program.
    let in_program = run(&prepared, "hash", "it crashes");
    assert_eq!(in_program.as_text(), Some(rendered.hash().as_str()));
    // Rendering is deterministic.
    assert_eq!(ratio::render_prompt(&prepared, &prompt), Ok(rendered));
}

#[test]
fn render_prompt_refuses_what_is_not_a_prompt() {
    let (_, prepared) = load(SOURCE);
    let err = ratio::render_prompt(&prepared, &ratio::Value::int(7)).unwrap_err();
    assert!(
        matches!(err, ratio::prompt::RenderError::Invalid(_)),
        "{err:?}"
    );
}

#[test]
fn constant_texts_list_what_the_source_fixes() {
    let (program, _) = load(SOURCE);
    let texts = ratio::constant_texts(&program, 0);
    let named: Vec<(String, &str)> = texts.iter().map(|t| (t.name(), t.text.as_str())).collect();
    assert_eq!(
        named,
        vec![
            ("main.ratio::GREETING".to_owned(), "Hello, world."),
            (
                "main.ratio::review.system[0]".to_owned(),
                "You review code."
            ),
            (
                "main.ratio::review.instruct[1]".to_owned(),
                "Find the cause of the failure."
            ),
            (
                "main.ratio::review.note[2]".to_owned(),
                "No issue was given."
            ),
            ("main.ratio::review.note[3]".to_owned(), "Be brief."),
            (
                "main.ratio::review.instruct[4]".to_owned(),
                "Reply in English."
            ),
        ],
        "a number, an interpolated constant and the `task issue` section are not fixed texts"
    );
    assert!(texts.iter().all(|t| t.module == "main.ratio"));
    assert_eq!(texts[0].kind, ratio::TextKind::Const);
    // The hash is of the text's bytes.
    assert_eq!(
        texts[0].hash(),
        format!(
            "sha256:{}",
            ratio::checker::hex(&ratio::checker::sha256(b"Hello, world."))
        )
    );
    // A package that is not there lists nothing.
    assert_eq!(ratio::constant_texts(&program, 7).len(), 0);
}

#[test]
fn constant_texts_change_with_the_text() {
    let (a, _) = load(SOURCE);
    let (b, _) = load(&SOURCE.replace("You review code.", "You audit code."));
    let ta = ratio::constant_texts(&a, 0);
    let tb = ratio::constant_texts(&b, 0);
    assert_ne!(ta[1].hash(), tb[1].hash());
    assert_eq!(ta[0].hash(), tb[0].hash());
}

#[test]
fn the_store_epoch_is_part_of_the_seal() {
    let key = [4; 32];
    assert_eq!(ratio::SessionStore::new(key).unwrap().epoch(), 0);
    let one = ratio::SessionStore::with_epoch(key, 1).unwrap();
    assert_eq!(one.epoch(), 1);
    assert!(ratio::SessionStore::with_epoch([0; 32], 1).is_err());
    // An empty store's snapshot has nothing to refuse; the record-level tests are in the
    // store's own unit tests (`seals_of_different_epochs_never_verify_against_each_other`).
    assert_eq!(one.snapshot().len(), 0);
}

#[test]
fn render_prompt_keeps_the_labels_of_a_secret_value() {
    let (_, prepared) = load(SOURCE);
    let entry = prepared.find("main.ratio", "build").unwrap();
    let secret = ratio::Value::text("token").with_labels(ratio::Labels::source(0));
    let eval = ratio::evaluate(
        Arc::clone(&prepared),
        entry,
        vec![secret],
        ratio::Limits::default(),
        ratio::CancelToken::new(),
    )
    .unwrap();
    let ratio::Outcome::Returned(prompt) = ratio::block_on(eval).outcome else {
        panic!("raised")
    };
    let rendered = ratio::render_prompt(&prepared, &prompt).expect("renders");
    assert_ne!(rendered.labels(), ratio::Labels::NONE);
    let plain = ratio::render_prompt(&prepared, &run(&prepared, "build", "ok")).unwrap();
    assert_eq!(plain.labels(), ratio::Labels::NONE);
}

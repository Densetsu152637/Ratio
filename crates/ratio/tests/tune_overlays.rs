use ratio::overlay::{Overlay, OverlayError, Rebase, TuneValue};
use ratio::{Loader, MemoryRegistry, PackageId, PackageName, QualifiedName, RelPath, Source};

fn load(source: &str) -> ratio::Loaded {
    let package = PackageId::new(Source::User, PackageName::parse("app").unwrap());
    let entry = RelPath::parse("main.ratio").unwrap();
    let mut registry = MemoryRegistry::new();
    registry.set_entry(&package, entry.clone());
    registry.add_file(&package, entry, source.as_bytes().to_vec());
    Loader::new(&registry, &MemoryRegistry::new()).load(&QualifiedName::parse("user:app").unwrap())
}

fn program(source: &str) -> ratio::ir::Program {
    let loaded = load(source);
    let checked = ratio::check(&loaded);
    ratio::lower(&loaded, &checked).unwrap()
}

const SOURCE: &str = r#"
meta { canary: "suite" }
tune(evolvable) STEPS: Int in 4..=60 = 12
tune(evolvable) STYLE: Str in ["brief", "full"] = "brief"
tune FIXED: Int in 1..=10 = 3
"#;

fn document(program: &ratio::ir::Program, values: &str) -> String {
    let package = &program.packages[0];
    format!(
        r#"{{"package":"user:app","base_closure_hash":"{}","values":{values}}}"#,
        package.closure_hash_hex(),
    )
}

#[test]
fn s2_a_untrusted_channel_has_a_strict_value_schema() {
    let ir = program(SOURCE);
    let overlay = Overlay::load(&ir, &document(&ir, r#"{"STEPS":17,"STYLE":"brief"}"#)).unwrap();
    assert_eq!(overlay.values()["STEPS"], TuneValue::Int(17));
    for key in [
        "permissions",
        "rules",
        "modes",
        "paths",
        "location",
        "tools",
        "imports",
        "effects",
        "FIXED",
    ] {
        let values = format!(r#"{{"{key}":12}}"#);
        assert_eq!(
            Overlay::load(&ir, &document(&ir, &values)).unwrap_err(),
            OverlayError::UnknownTune(key.to_owned()),
        );
    }
    for values in [
        r#"{"STEPS":61}"#,
        r#"{"STEPS":"12"}"#,
        r#"{"STYLE":{"instruction":"brief"}}"#,
    ] {
        assert!(matches!(
            Overlay::load(&ir, &document(&ir, values)),
            Err(OverlayError::OutsideRange(_)),
        ));
    }
    assert_eq!(
        Overlay::load(&ir, &document(&ir, r#"{"STEPS":42,"STEPS":12}"#)).unwrap_err(),
        OverlayError::InvalidDocument,
    );
}

#[test]
fn evolvable_tune_guards_are_classified_as_model_derived() {
    let body = r#"
harness fix(file: Str) -> () {
    if STEPS > 4 {
        let _ = tools.write_file(file, "fixed")
    }
}

fn promoted(answer: Untrusted<Str>) -> Str? {
    if STEPS > 4 {
        return trust(answer, because: "the threshold was met")
    }
    none
}
"#;
    let evolvable = ratio::check(&load(&format!("{SOURCE}{body}")));
    let fixed = SOURCE.replace("tune(evolvable) STEPS", "tune STEPS");
    let fixed = ratio::check(&load(&format!("{fixed}{body}")));

    for code in [
        ratio::checker::Code::ModelGuard,
        ratio::checker::Code::ModelTrust,
    ] {
        assert!(
            evolvable
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.code == code),
            "expected {code:?} for an evolvable tune: {:?}",
            evolvable.diagnostics,
        );
        assert!(
            fixed
                .diagnostics
                .iter()
                .all(|diagnostic| diagnostic.code != code),
            "unexpected {code:?} for a fixed tune: {:?}",
            fixed.diagnostics,
        );
    }
}

#[test]
fn an_obligation_check_cannot_read_an_evolvable_tune() {
    let body = r"
obligation before(write_file) requires check_path(file, change)

fn minimum_steps() -> Int { STEPS }

fn check_path(file: Str, change: Str) -> Bool {
    not text.is_empty(file) and not text.is_empty(change) and minimum_steps() > 4
}
";
    let checked = ratio::check(&load(&format!("{SOURCE}{body}")));
    assert!(
        checked
            .diagnostics
            .iter()
            .all(|diagnostic| diagnostic.code != ratio::checker::Code::ObligationDecl),
        "the obligation declaration must be valid: {:?}",
        checked.diagnostics,
    );
    assert!(
        checked.diagnostics.iter().any(|diagnostic| {
            diagnostic.code == ratio::checker::Code::Tune
                && diagnostic.message
                    == "an invariant or obligation check reads this evolvable tune"
        }),
        "{:?}",
        checked.diagnostics,
    );
}

#[test]
fn s2_c_pin_key_and_rebase() {
    let base = program(SOURCE);
    let first = Overlay::load(&base, &document(&base, r#"{"STEPS":17,"STYLE":"brief"}"#)).unwrap();
    let reordered =
        Overlay::load(&base, &document(&base, r#"{"STYLE":"brief","STEPS":17}"#)).unwrap();
    let another =
        Overlay::load(&base, &document(&base, r#"{"STEPS":18,"STYLE":"brief"}"#)).unwrap();
    assert_eq!(first.pin(), reordered.pin());
    assert_ne!(first.pin(), another.pin());

    let updated = program(&SOURCE.replace("= 12", "= 13"));
    assert_eq!(first.rebase(&updated), Rebase::NeedsReevaluation);
    assert_eq!(first.pin().closure_hash, base.packages[0].closure_hash);
    assert_eq!(
        Overlay::load(&updated, &document(&base, r#"{"STEPS":17}"#)).unwrap_err(),
        OverlayError::ClosureMismatch,
    );
    let narrowed = program(&SOURCE.replace("..=60", "..=15"));
    assert_eq!(
        first.rebase(&narrowed),
        Rebase::Dropped(OverlayError::OutsideRange("STEPS".to_owned())),
    );
}

#[test]
fn s2_b_canary_and_invariant_dependencies_are_required() {
    let missing = ratio::check(&load("tune(evolvable) LIMIT: Int in 1..=9 = 3"));
    assert!(
        missing
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == ratio::checker::Code::Canary)
    );

    let invariant = format!(
        "{SOURCE}\nfn floor() -> Int {{ STEPS }}\n@invariant fn verify() -> Bool {{ floor() > 3 }}\n"
    );
    let checked = ratio::check(&load(&invariant));
    assert!(
        checked
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == ratio::checker::Code::Tune)
    );
}

use std::sync::Arc;

use ratio::frame::Session;
use ratio::host::Host;
use ratio::overlay::ApprovedOverlay;
use ratio::tape::{RecordOptions, ReplayOptions, Tape, TapeHost};
use ratio::{CancelToken, Limits, Outcome, Prepared, ScriptedHost, block_on};

fn start_overlay(
    prepared: &Arc<Prepared>,
    entry: &str,
    host: Arc<dyn Host>,
    overlay: &ApprovedOverlay,
) -> ratio::Evaluation {
    ratio::evaluate_with_overlay(
        Arc::clone(prepared),
        prepared.find("main.ratio", entry).unwrap(),
        Vec::new(),
        Limits::default(),
        CancelToken::new(),
        &Session::default(),
        host,
        overlay,
    )
    .unwrap()
}

#[test]
fn s2_d_rendered_text_is_data_and_instruction_position_is_refused() {
    let source = format!("{SOURCE}\nprompt show() {{ data STYLE as \"style\" }}");
    let ir = program(&source);
    let prepared = ratio::interp::prepare(&ir).unwrap();
    let overlay = Overlay::load(&ir, &document(&ir, r#"{"STYLE":"full"}"#)).unwrap();
    let pin = overlay.pin();
    let approved = ApprovedOverlay::new(overlay, pin).unwrap();
    let host = Arc::new(ScriptedHost::new("turn", ratio::frame::Scope::session()));
    let finished = block_on(start_overlay(&prepared, "show", host, &approved));
    let Outcome::Returned(value) = finished.outcome else {
        panic!("{finished:?}")
    };
    let rendered = ratio::render_prompt(&prepared, &value).unwrap();
    let data = rendered
        .messages
        .iter()
        .flat_map(|message| &message.parts)
        .find(|part| part.section == "data")
        .unwrap();
    assert!(!data.trusted);
    assert!(data.text.contains("full"));
    assert!(!rendered.system_text().contains("full"));

    let source = format!("{SOURCE}\nprompt bad() {{ instruct STYLE }}");
    let checked = ratio::check(&load(&source));
    assert!(
        checked
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code.as_str() == "C0035")
    );
}

#[test]
fn tape_round_trip_requires_the_exact_overlay_pin() {
    let ir = program(&format!("{SOURCE}\nfn main() -> Int {{ STEPS }}"));
    let prepared = ratio::interp::prepare(&ir).unwrap();
    let overlay = Overlay::load(&ir, &document(&ir, r#"{"STEPS":17}"#)).unwrap();
    let pin = overlay.pin();
    let approved = ApprovedOverlay::new(overlay, pin).unwrap();
    let other_overlay = Overlay::load(&ir, &document(&ir, r#"{"STEPS":18}"#)).unwrap();
    assert!(matches!(
        ApprovedOverlay::new(other_overlay.clone(), pin),
        Err(OverlayError::ApprovalRequired),
    ));
    let other_pin = other_overlay.pin();
    let different = ApprovedOverlay::new(other_overlay, other_pin).unwrap();

    let host = Arc::new(ScriptedHost::new("turn", ratio::frame::Scope::session()));
    let recording = Arc::new(TapeHost::record(
        host.clone(),
        RecordOptions::new([7; 32]).unwrap(),
    ));
    let finished = block_on(
        start_overlay(&prepared, "main", recording.clone(), &approved).with_tape(recording.clone()),
    );
    assert!(matches!(finished.outcome, Outcome::Returned(value) if value.as_int() == Some(17)));
    let text = recording.tape();
    assert!(text.lines().next().unwrap().contains("overlay_hash"));

    let replay = Arc::new(TapeHost::replay(host.clone(), &text, ReplayOptions::default()).unwrap());
    let finished = block_on(
        start_overlay(&prepared, "main", replay.clone(), &approved).with_tape(replay.clone()),
    );
    assert!(matches!(finished.outcome, Outcome::Returned(value) if value.as_int() == Some(17)));
    assert_eq!(replay.divergence(), None);

    let replay = Arc::new(TapeHost::replay(host, &text, ReplayOptions::default()).unwrap());
    let finished = block_on(
        start_overlay(&prepared, "main", replay.clone(), &different).with_tape(replay.clone()),
    );
    assert!(matches!(finished.outcome, Outcome::Raised(_)));
    assert!(
        replay
            .divergence()
            .unwrap()
            .contains("selected tune overlay")
    );
}

#[test]
fn s2_b_fifteen_protected_contexts_refuse_evolution() {
    let attempts = [
        "fn f() -> Int { if STEPS > 4 { return 1 }; 2 }",
        "fn f() -> Int { if STEPS > 4 { 2 } else { return 1 }; 2 }",
        "fn f() -> Int { let limit = STEPS; if limit > 4 { return 1 }; 2 }",
        "const LIMIT: Int = STEPS\nfn f() -> Int { if LIMIT > 4 { return 1 }; 2 }",
        "fn floor() -> Int { STEPS }\nfn f() -> Int { if floor() > 4 { return 1 }; 2 }",
        "fn f() -> Int { while STEPS > 4 { return 1 }; 2 }",
        "fn f() -> Int { repeat STEPS { return 1 }; 2 }",
        "fn f() -> Int { for i in 0..STEPS { return 1 }; 2 }",
        "fn f() -> Int { if STEPS > 4 { return 1 } else { return 2 }; 3 }",
        "fn f() -> Int { while true { if STEPS > 4 { break }; return 1 }; 2 }",
        "@invariant fn f() -> Bool { STEPS > 4 }",
        "fn floor() -> Int { STEPS }\n@invariant fn f() -> Bool { floor() > 4 }",
        "@invariant fn f() -> Int { STEPS }",
        "@invariant fn f() -> Bool { STYLE == \"brief\" }",
        "fn f() -> Str { trust(STYLE, \"tune text\") }",
    ];
    for attempt in attempts {
        let checked = ratio::check(&load(&format!("{SOURCE}\n{attempt}\n")));
        assert!(
            checked
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.code == ratio::checker::Code::Tune),
            "{attempt}: {:?}",
            checked.diagnostics,
        );
    }
}

fn assert_tune_path_refused(body: &str, rejection: &str) {
    let fixed = SOURCE.replace("tune(evolvable) STEPS", "tune STEPS");
    let fixed = ratio::check(&load(&format!("{fixed}{body}")));
    assert!(
        fixed
            .diagnostics
            .iter()
            .all(|diagnostic| diagnostic.code.is_warning()),
        "the fixed-tune control must check: {:?}",
        fixed.diagnostics,
    );

    let checked = ratio::check(&load(&format!("{SOURCE}{body}")));
    assert!(
        checked.diagnostics.iter().any(|diagnostic| {
            diagnostic.code == ratio::checker::Code::Tune && diagnostic.message == rejection
        }),
        "expected {rejection:?}: {:?}",
        checked.diagnostics,
    );
}

#[test]
fn an_evolvable_tune_cannot_decide_an_explicit_tool_refusal() {
    let body = r#"
fn maybe_refuse(conv: Conversation, call: ToolCall) -> () {
    if STEPS > 4 {
        let _ = tools.refuse(conv, call, "the required threshold was exceeded")
    }
}
"#;
    assert_tune_path_refused(
        body,
        "an evolvable tune reaches a protected trust, invariant or refusal path",
    );
}

#[test]
fn an_evolvable_lower_range_bound_cannot_skip_a_check() {
    // The default 12 checks the path once. At 13, the loop would skip the check.
    let body = r"
fn allowed_path(file: Str) -> Bool {
    for _ in STEPS..13 {
        return not text.is_empty(file)
    }
    true
}
";
    assert_tune_path_refused(
        body,
        "an evolvable tune reaches a deciding guard, loop bound or configuration",
    );
}

#[test]
fn an_evolvable_tune_cannot_reach_a_guard_through_a_mutable_local() {
    let guards = [
        r"
fn guarded(override: Bool) -> Int {
    var verdict = STEPS
    if override {
        verdict = 0
    }
    if verdict > 4 {
        return 1
    }
    2
}
",
        r"
fn guarded(take_tune: Bool) -> Int {
    var verdict = 0
    if take_tune {
        verdict = STEPS
    } else {
        verdict = 1
    }
    let final_verdict = verdict
    if final_verdict > 4 {
        return 1
    }
    2
}
",
        r"
fn guarded() -> Int {
    var verdict = { rounds: 0 }
    verdict.rounds = STEPS
    if verdict.rounds > 4 {
        return 1
    }
    2
}
",
        r"
fn guarded() -> Int {
    var verdict = 0
    if STEPS > 4 {
        verdict = 10
    } else {
        verdict = 1
    }
    if verdict > 4 {
        return 1
    }
    2
}
",
        r"
fn guarded(count: Int) -> Int {
    var verdict = 0
    repeat count {
        if verdict > 4 {
            return 1
        }
        verdict = STEPS
    }
    2
}
",
        r"
fn guarded(count: Int) -> Int {
    var verdict = STEPS
    repeat count {
        verdict = 0
    }
    if verdict > 4 {
        return 1
    }
    2
}
",
    ];
    for guard in guards {
        assert_tune_path_refused(
            guard,
            "an evolvable tune reaches a deciding guard, loop bound or configuration",
        );
    }
}

#[test]
fn a_late_tune_assignment_does_not_change_an_earlier_guard() {
    let body = r"
fn guarded() -> Int {
    var verdict = 0
    if verdict > 4 {
        return 1
    }
    verdict = STEPS
    verdict
}
";
    let checked = ratio::check(&load(&format!("{SOURCE}{body}")));
    assert!(checked.is_clean(), "{:?}", checked.diagnostics);
}

#[test]
fn an_uncalled_callable_return_does_not_detach_the_enclosing_guard() {
    for literal in ["fn() -> Int { return 7 }", "|| { return 7 }"] {
        let body = format!(
            r"
fn guarded() -> Int {{
    var verdict = 0
    verdict = STEPS
    let _: fn() -> Int = {literal}
    if verdict > 4 {{
        return 1
    }}
    2
}}
"
        );
        assert_tune_path_refused(
            &body,
            "an evolvable tune reaches a deciding guard, loop bound or configuration",
        );
    }
}

#[test]
fn meta_setting_keeps_its_host_value_under_an_overlay() {
    let ir = program(&format!(
        r#"{SOURCE}
fn main() -> Str {{ meta.setting("style") ?? "fallback" }}
"#
    ));
    let prepared = ratio::interp::prepare(&ir).unwrap();
    let overlay = Overlay::load(&ir, &document(&ir, r#"{"STYLE":"full"}"#)).unwrap();
    let approved = ApprovedOverlay::new(overlay.clone(), overlay.pin()).unwrap();
    let host = Arc::new(ScriptedHost::new("turn", ratio::frame::Scope::session()));
    host.setting("user:app", "style", ratio::Value::text("host value"));
    host.load(&prepared);
    let finished = block_on(start_overlay(&prepared, "main", host, &approved));
    assert!(matches!(
        finished.outcome,
        Outcome::Returned(value) if value.as_text() == Some("host value"),
    ));
}

const CHOICES: &str = r#"
meta { canary: "suite" }
enum Method { quick, thorough, independent }
tune(evolvable) METHOD: Method in [quick, thorough] = quick
tune(evolvable) ORDER: [Method] in [[quick], [quick, thorough], [thorough, quick]] = [quick]
tune(evolvable) LABELS: [Str] in [[], ["first", "second"]] = []
tune(evolvable) COUNTS: [Int] in [[1, 2], [3]] = [3]
fn main() -> (Method, [Method], [Untrusted<Str>], [Int]) { (METHOD, ORDER, LABELS, COUNTS) }
"#;

#[test]
fn enum_and_list_overlays_validate_and_preserve_sequence_order() {
    let ir = program(CHOICES);
    let values = r#"{"ORDER":["quick","thorough"],"METHOD":"thorough","LABELS":["first","second"],"COUNTS":[1,2]}"#;
    let overlay = Overlay::load(&ir, &document(&ir, values)).unwrap();
    let reordered_keys = r#"{"METHOD":"thorough","LABELS":["first","second"],"COUNTS":[1,2],"ORDER":["quick","thorough"]}"#;
    let reordered_keys = Overlay::load(&ir, &document(&ir, reordered_keys)).unwrap();
    assert_eq!(overlay.pin(), reordered_keys.pin());

    let reversed = r#"{"ORDER":["thorough","quick"],"METHOD":"thorough","LABELS":["first","second"],"COUNTS":[1,2]}"#;
    let reversed = Overlay::load(&ir, &document(&ir, reversed)).unwrap();
    assert_ne!(overlay.pin(), reversed.pin());

    for invalid in [
        r#"{"METHOD":"independent"}"#,
        r#"{"METHOD":{"thorough":null}}"#,
        r#"{"ORDER":["quick","quick"]}"#,
        r#"{"ORDER":[["quick"]]}"#,
        r#"{"LABELS":["second","first"]}"#,
        r#"{"COUNTS":[1,"2"]}"#,
        r#"{"COUNTS":[1,2,3]}"#,
    ] {
        assert!(matches!(
            Overlay::load(&ir, &document(&ir, invalid)),
            Err(OverlayError::OutsideRange(_)),
        ));
    }

    let narrowed = program(&CHOICES.replace(", [quick, thorough]", ""));
    assert_eq!(
        overlay.rebase(&narrowed),
        Rebase::Dropped(OverlayError::OutsideRange("ORDER".to_owned()))
    );
    let equivalent =
        program(&CHOICES.replace("[quick, thorough] = quick", "[thorough, quick] = quick"));
    assert_eq!(overlay.rebase(&equivalent), Rebase::Unchanged);
    let changed =
        program(&CHOICES.replace("[quick, thorough] = quick", "[quick, thorough] = thorough"));
    assert_eq!(overlay.rebase(&changed), Rebase::NeedsReevaluation);
    assert_eq!(overlay.pin().closure_hash, ir.packages[0].closure_hash);
}

#[test]
fn enum_and_list_values_are_materialized_as_the_declared_types_on_record_and_replay() {
    let ir = program(CHOICES);
    let prepared = ratio::interp::prepare(&ir).unwrap();
    let overlay = Overlay::load(
        &ir,
        &document(
            &ir,
            r#"{"METHOD":"thorough","ORDER":["thorough","quick"],"LABELS":["first","second"],"COUNTS":[1,2]}"#,
        ),
    ).unwrap();
    let pin = overlay.pin();
    let approved = ApprovedOverlay::new(overlay, pin).unwrap();
    let host = Arc::new(ScriptedHost::new("turn", ratio::frame::Scope::session()));
    let recording = Arc::new(TapeHost::record(
        host.clone(),
        RecordOptions::new([7; 32]).unwrap(),
    ));
    let recorded = block_on(
        start_overlay(&prepared, "main", recording.clone(), &approved).with_tape(recording.clone()),
    );
    let tape = recording.tape();
    let replay = Arc::new(TapeHost::replay(host.clone(), &tape, ReplayOptions::default()).unwrap());
    let played = block_on(
        start_overlay(&prepared, "main", replay.clone(), &approved).with_tape(replay.clone()),
    );
    assert_eq!(replay.divergence(), None);
    for finished in [recorded, played] {
        let Outcome::Returned(value) = finished.outcome else {
            panic!("{finished:?}")
        };
        assert_eq!(
            ratio::interp::to_json_text(&prepared, &value),
            r#"["thorough",["thorough","quick"],["first","second"],[1,2]]"#,
        );
    }

    let reordered = Overlay::load(
        &ir,
        &document(
            &ir,
            r#"{"METHOD":"thorough","ORDER":["quick","thorough"],"LABELS":["first","second"],"COUNTS":[1,2]}"#,
        ),
    ).unwrap();
    let pin = reordered.pin();
    let approved = ApprovedOverlay::new(reordered, pin).unwrap();
    let replay = Arc::new(TapeHost::replay(host, &tape, ReplayOptions::default()).unwrap());
    let played = block_on(
        start_overlay(&prepared, "main", replay.clone(), &approved).with_tape(replay.clone()),
    );
    assert!(matches!(played.outcome, Outcome::Raised(_)));
    assert!(
        replay
            .divergence()
            .unwrap()
            .contains("selected tune overlay")
    );
}

#[test]
fn complex_ranges_reject_invalid_defaults_and_payload_variants() {
    for source in [
        "enum Mode { quick, detailed }\ntune PICK: Mode in [quick] = detailed",
        "enum Mode { quick, detailed { notes: Str } }\ntune PICK: Mode in [quick] = quick",
        "tune PICK: [Int] in [[1], [2]] = [1, 2]",
        "tune PICK: [Str] in [[\"first\"]] = [\"other\"]",
    ] {
        let checked = ratio::check(&load(source));
        assert!(
            checked
                .diagnostics
                .iter()
                .any(|d| d.code == ratio::checker::Code::Tune)
        );
    }
}

#[test]
fn explicit_list_alternatives_and_array_values_have_size_bounds() {
    let oversized = format!("[{}]", vec!["1"; 65].join(","));
    let source = format!("tune PICK: [Int] in [{oversized}] = {oversized}");
    let checked = ratio::check(&load(&source));
    assert!(
        checked
            .diagnostics
            .iter()
            .any(|d| d.code == ratio::checker::Code::Tune)
    );

    let ir = program(CHOICES);
    let values = format!(r#"{{"COUNTS":{oversized}}}"#);
    assert_eq!(
        Overlay::load(&ir, &document(&ir, &values)).unwrap_err(),
        OverlayError::OutsideRange("COUNTS".to_owned()),
    );
}

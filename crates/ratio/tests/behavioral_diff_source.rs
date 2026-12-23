//! Changes to source that the groups of a behavioral diff do not show have to be listed.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use ratio::behavioral_diff::{BehavioralDiff, Version, behavioral_diff};
use ratio::checker::HarnessCheck;
use ratio::ir::Program;

fn compile(source: &str) -> (Program, HarnessCheck) {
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
    let mut checked = ratio::check(&loaded);
    let summary = checked.harness_check(&loaded);
    assert!(summary.clean, "{source}: {:?}", checked.diagnostics);
    let program = ratio::lower(&loaded, &checked).expect("a clean check lowers");
    (program, summary)
}

fn version(input: &(Program, HarnessCheck)) -> Version<'_> {
    Version {
        package: input
            .0
            .packages
            .iter()
            .position(|package| package.name == "user:app")
            .unwrap(),
        program: &input.0,
        summary: &input.1,
    }
}

fn diff(before: &str, after: &str) -> BehavioralDiff {
    let (before, after) = (compile(before), compile(after));
    behavioral_diff(version(&before), version(&after)).unwrap()
}

/// Every pair of the list is a change that must be listed.
fn assert_listed(changes: &[(&str, &str)]) {
    for (before, after) in changes {
        let diff = diff(before, after);
        assert!(
            !diff.uncovered.is_empty(),
            "not listed: {before}\n=> {after}\n{diff:?}"
        );
    }
}

#[test]
fn dropping_the_lite_dialect_is_reported() {
    let lite = "meta { name: \"app\", version: \"1.0.0\", description: \"d\", dialect: lite }\n\
                fn main() -> Int { 1 }";
    let full = "meta { name: \"app\", version: \"1.0.0\", description: \"d\" }\n\
                fn main() -> Int { 1 }";
    assert_listed(&[(lite, full)]);
    let dropped = diff(lite, full);
    assert_eq!(dropped.lite_removed.len(), 1, "{dropped:?}");
    assert_eq!(diff(full, lite).lite_removed.len(), 0);
}

#[test]
fn a_harness_signature_change_is_listed() {
    let tool = |docs: &str, name: &str, ty: &str, field: &str, returns: &str| {
        format!(
            "type Input = {{ n: Int \"{field}\" }}\n/// {docs}\n\
             pub tool label({name}: {ty}) -> {returns} {{ 1 }}"
        )
    };
    let base = tool("Label.", "count", "Int", "how many", "Int");
    assert_listed(&[
        (&base, &tool("Label.", "total", "Int", "how many", "Int")),
        (&base, &tool("Count.", "count", "Int", "how many", "Int")),
        (&base, &tool("Label.", "count", "Bool", "how many", "Int")),
        (&base, &tool("Label.", "count", "Int", "how few", "Int")),
        (&base, &tool("Label.", "count", "Int", "how many", "Int?")),
    ]);
}

#[test]
fn a_dropped_canary_and_a_changed_exemption_are_listed() {
    let package = |meta: &str, exempt: &str| {
        format!(
            "meta {{ name: \"app\", version: \"1.0.0\"{meta} }}\n\
             obligation before(write_file) requires writable(file, change)\n\
             obligation before(read_file) requires readable(file)\n\
             fn writable(file: Str, change: Str) -> Bool {{ not text.is_empty(file) }}\n\
             fn readable(file: Str) -> Bool {{ not text.is_empty(file) }}\n\
             {exempt}\n\
             fn scratch(file: Str) -> () {{ let _ = tools.write_file(file, \"scratch\") }}\n"
        )
    };
    let base = package(", canary: \"red-team\"", "@exempt(writable)");
    assert_listed(&[
        (&base, &package("", "@exempt(writable)")),
        (&base, &package(", canary: \"other\"", "@exempt(writable)")),
        (
            &base,
            &package(
                ", canary: \"red-team\"",
                "@exempt(writable)\n@exempt(readable)",
            ),
        ),
    ]);
}

#[test]
fn a_type_used_only_in_prompts_or_covered_fields_is_listed() {
    let prompt = |field: &str| {
        format!(
            "type Verdict = {{ {field}: Bool }}\n\
             prompt rules() {{\n  system \"Judge.\"\n  format Verdict\n}}\n"
        )
    };
    let covered = |field: &str| {
        format!(
            "type Verdict = {{ {field}: Bool }}\n\
             fn shape(v: Verdict) -> Str {{ \"x\" }}\n\
             prompt rules() {{ system \"Judge.\" }}\n\
             harness run() -> Int with {{ context: main, system: rules() }} {{ 1 }}\n"
        )
    };
    assert_listed(&[
        (&prompt("ok"), &prompt("done")),
        (&covered("ok"), &covered("done")),
    ]);
}

const PROMPTS: &str = "prompt a() { system \"a\" }\nprompt b() { system \"b\" }\n\
                       prompt c() { system \"c\" }\n";

/// A field moved from one configuration to another changes what each of them says.
#[test]
fn a_moved_system_is_not_hidden() {
    let nested = |outer: &str, inner: &str| {
        format!(
            "{PROMPTS}harness run() -> Int with {{ context: main }} {{\n  \
             with {{ context: main{outer} }} {{\n    \
             with {{ context: main{inner} }} {{ 1 }}\n  }}\n}}\n"
        )
    };
    let system = ", system: a()";
    for (before, after) in [
        (nested(system, ""), nested("", system)),
        (nested("", system), nested(system, "")),
    ] {
        let moved = diff(&before, &after);
        assert!(!moved.is_empty(), "{moved:?}");
    }
}

/// A field written after a value that holds its own configuration keeps the number of the
/// configuration it belongs to.
#[test]
fn a_configuration_keeps_its_number_after_a_nested_one() {
    let version = |tokens: u32| {
        format!(
            "{PROMPTS}harness run() -> Int with {{ context: main }} {{\n  \
             with {{ context: main, system: with {{ context: main }} {{ b() }}, \
             budget: {{ tokens: {tokens} }} }} {{ 1 }}\n}}\n"
        )
    };
    let changed = diff(&version(10), &version(20));
    let added = &changed.groups[4].added[0].text;
    // The `with` is the first configuration the groups number, so its fields carry no number.
    assert!(added.contains("(field \"budget\" "), "{added}");
    assert!(!added.contains("configuration "), "{added}");
}

/// The parts the change lists, as the review and the refusal name them.
fn listed(before: &str, after: &str) -> Vec<String> {
    let diff = diff(before, after);
    diff.uncovered.iter().map(ToString::to_string).collect()
}

fn assert_names(before: &str, after: &str, expected: &str) {
    let names = listed(before, after);
    assert!(
        names.iter().any(|name| name == expected),
        "{expected} is not in {names:?}"
    );
}

fn run(config: &str) -> String {
    format!("harness run() -> Int with {{ context: main, {config} }} {{ 1 }}\n")
}

#[test]
fn a_raised_budget_is_named_as_widening() {
    assert_names(
        &run("budget: { tokens: 100 }"),
        &run("budget: { tokens: 200 }"),
        "widening: configuration `budget` of main.ratio::run",
    );
}

#[test]
fn raised_thinking_is_named_as_widening() {
    assert_names(
        &run("thinking: { budget_tokens: 64 }"),
        &run("thinking: { budget_tokens: 512 }"),
        "widening: configuration `thinking` of main.ratio::run",
    );
}

#[test]
fn a_raised_section_cap_is_named_as_widening() {
    let entry = |cap: u32| {
        format!(
            "@task\npub harness task(task: TaskInput) -> Report\n  with {{ context: main }}\n  \
             context {{ manifest; memories <= {cap}; turn }}\n{{\n  \
             context.append_task(context.main(), task)\n  {{ text: \"a\", ok: true }}\n}}\n"
        )
    };
    assert_names(
        &entry(100),
        &entry(200),
        "widening: configuration `sections` of main.ratio::task",
    );
}

#[test]
fn a_harness_that_gains_a_tool_the_package_uses_is_named_as_widening() {
    let package = |second: &str| {
        format!(
            "harness a() -> Int with {{ tools: [read_file] }} {{ 1 }}\n\
             harness b() -> Int with {{ {second} }} {{ 1 }}\n"
        )
    };
    assert_names(
        &package("tools: []"),
        &package("tools: [read_file]"),
        "widening: configuration `tools` of main.ratio::b",
    );
}

#[test]
fn a_new_use_of_a_used_effect_in_a_prompt_section_is_listed() {
    let package = |section: &str| {
        format!(
            "fn read() -> Untrusted<Str> {{ tools.read_file(\"a\").text }}\n\
             prompt rules() {{\n  instruct \"Read.\"\n  data {section} as \"file\"\n}}\n"
        )
    };
    assert_names(
        &package("\"b\""),
        &package("tools.read_file(\"b\").text"),
        "may widen: main.ratio::rules",
    );
}

#[test]
fn a_type_argument_is_not_hidden_beside_another_change() {
    let package = |of: &str, text: &str| {
        format!(
            "type A = {{ a: Str }}\ntype B = {{ b: Str }}\n\
             prompt ask() {{ instruct \"Ask.\" }}\n\
             prompt rules() {{\n  instruct \"{text}\"\n  \
             data model.generate_as::<{of}>(ask()) as \"answer\"\n}}\n"
        )
    };
    assert_names(
        &package("A", "Read."),
        &package("B", "Read it."),
        "may widen: main.ratio::rules",
    );
}

#[test]
fn bounds_outside_a_configuration_are_named() {
    let package = |body: &str| format!("harness run() -> Int {{\n  {body}\n}}\n");
    assert_names(
        &package("with timeout 1s { 1 }"),
        &package("with timeout 2s { 1 }"),
        "widening: `timeout` of main.ratio::run",
    );
    assert_names(
        &package("let _ = tools.web_search(\"a\")\n  1"),
        &package("let _ = tools.web_search(\"b\")\n  1"),
        "widening: network calls of main.ratio::run",
    );
}

/// A version whose one module belongs to a package the groups do not cover.
fn with_dependency(source: &str) -> Program {
    let (mut program, _) = parsed("").unwrap();
    let mut module = parsed(source).unwrap().0.sources.remove(0);
    "user:dep".clone_into(&mut module.package);
    program.sources.push(module);
    program
}

#[test]
fn a_changed_dependency_names_the_package_and_the_parts() {
    let summary = HarnessCheck {
        clean: true,
        ..HarnessCheck::default()
    };
    let before = with_dependency(&run("budget: { tokens: 100 }"));
    let after = with_dependency(&run("budget: { tokens: 200 }"));
    let version = |program| Version {
        program,
        package: 0,
        summary: &summary,
    };
    let diff = behavioral_diff(version(&before), version(&after)).unwrap();
    let names: Vec<_> = diff.uncovered.iter().map(ToString::to_string).collect();
    assert_eq!(
        names,
        ["widening: configuration `budget` of user:dep main.ratio::run"]
    );
}

/// A version that holds only parsed source, so that no group shows anything.
fn parsed(source: &str) -> Option<(Program, String)> {
    let parsed = ratio_syntax::parse(source);
    if !parsed.diagnostics.is_empty() {
        return None;
    }
    let program = Program {
        packages: vec![ratio::ir::Package {
            name: "user:app".to_owned(),
            modules: Vec::new(),
            hash: [0; 32],
            closure_hash: [0; 32],
            overlay_hash: [0; 32],
            authored: false,
            guarantees: Vec::new(),
        }],
        sources: vec![ratio::ir::SourceModule {
            package: "user:app".to_owned(),
            path: "main.ratio".to_owned(),
            lite: false,
            form: ratio_syntax::review(&parsed.module),
        }],
        ..Program::default()
    };
    Some((program, parsed.module.sexpr()))
}

/// The node tags of a dump.
fn tags(dump: &str) -> BTreeSet<&str> {
    let mut tags = BTreeSet::new();
    let mut quoted = false;
    let mut escaped = false;
    for (at, c) in dump.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' => escaped = quoted,
            '"' => quoted = !quoted,
            '(' if !quoted => {
                let rest = &dump[at + 1..];
                tags.insert(&rest[..rest.find([' ', ')']).unwrap_or(rest.len())]);
            }
            _ => {}
        }
    }
    tags
}

fn sources(directory: &Path, found: &mut Vec<String>) {
    let mut entries: Vec<_> = fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            sources(&path, found);
        } else if path
            .extension()
            .is_some_and(|extension| extension == "ratio")
        {
            found.push(fs::read_to_string(path).unwrap());
        }
    }
}

/// The token at `start..end` of `source`, changed in each way the test tries.
fn mutations(source: &str, start: usize, end: usize) -> Vec<String> {
    let (head, token, tail) = (&source[..start], &source[start..end], &source[end..]);
    let mut changed = vec![String::new()];
    match token.chars().next() {
        Some(c) if c.is_alphabetic() || c == '_' => changed.push(format!("{token}x")),
        Some(c) if c.is_ascii_digit() => changed.push(format!("1{token}")),
        Some('"') => changed.push(format!("\"x{}", &token[1..])),
        _ => {}
    }
    changed.extend(
        [
            ("true", "false"),
            ("==", "!="),
            ("+", "-"),
            ("and", "or"),
            ("par", "race"),
            ("break", "continue"),
            ("let", "var"),
        ]
        .iter()
        .filter(|(from, _)| *from == token)
        .map(|(_, to)| (*to).to_owned()),
    );
    changed
        .into_iter()
        .map(|new| format!("{head}{new}{tail}"))
        .collect()
}

/// Over programs that between them have every node the dump can write, every change that
/// parses to another tree is listed.
#[test]
fn a_change_to_any_syntax_node_is_listed() {
    let dump = include_str!("../../ratio-syntax/src/dump.rs");
    let mut wanted: BTreeSet<&str> = dump
        .split("node(")
        .skip(1)
        .filter_map(|rest| rest.trim_start().strip_prefix('"'))
        .filter_map(|rest| rest.split('"').next())
        .collect();
    // These come from tags chosen by a condition, and those of unreadable source.
    wanted.extend([
        "tune",
        "evolvable",
        "tool",
        "harness",
        "member",
        "opt-member",
    ]);
    for unreadable in ["error", "type-error", "pattern-error", "too-deep"] {
        wanted.remove(unreadable);
    }

    let mut corpus = Vec::new();
    sources(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../conformance"),
        &mut corpus,
    );
    let mut chosen = Vec::new();
    loop {
        let best = corpus
            .iter()
            .filter_map(|source| {
                let (_, sexpr) = parsed(source)?;
                let news = tags(&sexpr).intersection(&wanted).count();
                (news > 0).then_some((news, source))
            })
            .max_by_key(|(news, source)| (*news, usize::MAX - source.len()));
        let Some((_, source)) = best else { break };
        let (_, sexpr) = parsed(source).unwrap();
        for tag in tags(&sexpr) {
            wanted.remove(tag);
        }
        chosen.push(source.clone());
    }
    assert_eq!(wanted, BTreeSet::new(), "no sample program has these nodes");

    let summary = HarnessCheck {
        clean: true,
        ..HarnessCheck::default()
    };
    let mut tried = 0_usize;
    for source in &chosen {
        let (before, sexpr) = parsed(source).unwrap();
        for token in ratio_syntax::lex(source).tokens {
            if token.span.start >= token.span.end {
                continue;
            }
            for changed in mutations(source, token.span.start, token.span.end) {
                let Some((after, new_sexpr)) = parsed(&changed) else {
                    continue;
                };
                if new_sexpr == sexpr {
                    continue;
                }
                let version = |program| Version {
                    program,
                    package: 0,
                    summary: &summary,
                };
                let diff = behavioral_diff(version(&before), version(&after)).unwrap();
                assert!(
                    !diff.uncovered.is_empty(),
                    "not listed: line {} `{}`\n{}",
                    token.span.line,
                    &source[token.span.start..token.span.end],
                    changed
                        .lines()
                        .nth(token.span.line as usize - 1)
                        .unwrap_or("")
                );
                tried += 1;
            }
        }
    }
    assert!(tried > 1000, "{tried} changes");
}

#[test]
fn a_change_to_the_loop_watch_is_named_as_widening() {
    let package =
        |call: &str| format!("harness run(p: Prompt) -> Int {{\n  let _ = model.{call}\n  1\n}}\n");
    let watched = package("generate_watched::<Str>(p, force_answer)");
    for other in [
        // Off: the same request without the watch.
        package("generate_as::<Str>(p)"),
        package("generate_watched::<Str>(p, resample)"),
        package("generate_watched::<Str>(p, resample, temperature_delta: 1.5)"),
        package("generate_watched::<Str>(p, nudge, \"Answer now.\")"),
    ] {
        assert_names(&watched, &other, "widening: loop watch of main.ratio::run");
        assert_names(&other, &watched, "widening: loop watch of main.ratio::run");
    }
    assert_names(
        &package("generate_watched::<Str>(p, nudge, \"Answer now.\")"),
        &package("generate_watched::<Str>(p, nudge, \"Go on.\")"),
        "widening: loop watch of main.ratio::run",
    );
}

#[test]
fn widenings_are_listed_first() {
    let package = |text: &str, seconds: u32| {
        format!(
            "fn a() -> Str {{ \"{text}\" }}\n\nharness run() -> Int {{\n  with timeout {seconds}s {{ 1 }}\n}}\n\nfn z() -> Str {{ \"{text}\" }}\n"
        )
    };
    let listed: Vec<String> = diff(&package("x", 1), &package("y", 2))
        .uncovered
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(
        listed,
        [
            "widening: `timeout` of main.ratio::run",
            "may widen: main.ratio::a",
            "may widen: main.ratio::run",
            "may widen: main.ratio::z",
        ]
    );
}

#[test]
fn a_changed_field_named_by_a_reserved_word_is_listed() {
    let tool = |fields: &str| {
        format!(
            "type Input = {{ {fields} }}\n/// Label.\npub tool label(input: Untrusted<Input>) -> Int {{ 1 }}"
        )
    };
    let base = tool("test: Str, type: Int");
    assert_listed(&[
        (&base, &tool("test: Bool, type: Int")),
        (&base, &tool("test: Str, type: Int?")),
        (&base, &tool("match: Str, type: Int")),
    ]);
}

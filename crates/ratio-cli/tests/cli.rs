//! The `ratio` binary, run as a person or a tool would run it: exit statuses, the two output
//! forms, package discovery, the registry's refusals, the conformance corpora (whose headers
//! say what must be reported) and the example harnesses of chapter 09.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn ratio(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_ratio"))
        .args(args)
        .current_dir(repo())
        .output()
        .expect("the ratio binary runs")
}

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

/// A fresh scratch folder for one test, under Cargo's temporary directory for this target.
fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("ratio-cli")
        .join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn diff_compares_checked_packages_and_labels_untrusted_text() {
    let dir = scratch("diff-versions");
    let before = dir.join("app.ratio");
    let after_dir = dir.join("after");
    fs::create_dir(&after_dir).unwrap();
    let after = after_dir.join("app.ratio");
    let source = r#"
prompt rules() {
    instruct "Before."
}
"#;
    fs::write(&before, source).unwrap();
    fs::write(&after, source.replace("Before.", "After.")).unwrap();
    let args = ["diff", before.to_str().unwrap(), after.to_str().unwrap()];
    let output = ratio(&args);
    assert!(output.status.success(), "{}", stderr(&output));
    let report = stdout(&output);
    assert!(report.starts_with(
        r#"{"groups":[{"kind":"instruction_text","flagged":true,"removed":[{"untrusted":true,"text":"#
    ));
    assert!(report.contains("Before."));
    assert!(report.contains("After."));
    assert!(report.contains(r#""empty":false,"protected_regions_touched":false"#));
    fs::write(&after, format!("\n{source}\n")).unwrap();
    let output = ratio(&args);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(stdout(&output).contains(r#""empty":true"#));
}

#[test]
fn diff_reports_effective_values_of_a_pinned_overlay() {
    let source = r#"
meta { canary: "suite" }
tune(evolvable) STYLE: Str in ["brief", "full"] = "brief"
prompt request() {
    instruct "Summarize the input."
    data STYLE as "style"
}
"#;
    let dir = scratch("diff-pinned-overlay");
    let base = dir.join("app.ratio");
    let overlay = dir.join("overlay.json");
    fs::write(&base, source).unwrap();

    let entry = ratio::RelPath::parse("app.ratio").unwrap();
    let package = ratio::PackageId::new(
        ratio::Source::User,
        ratio::names::PackageName::parse("app").unwrap(),
    );
    let mut registry = ratio::MemoryRegistry::new();
    registry.set_entry(&package, entry.clone());
    registry.add_file(&package, entry, source.as_bytes().to_vec());
    let std = ratio::StdRegistry::embedded();
    let name = ratio::QualifiedName::parse("user:app").unwrap();
    let loaded = ratio::Loader::new(&registry, &std).load(&name);
    let program = ratio::lower(&loaded, &ratio::check(&loaded)).unwrap();
    let closure = program
        .packages
        .iter()
        .find(|package| package.name == "user:app")
        .unwrap()
        .closure_hash_hex();
    fs::write(
        &overlay,
        format!(
            r#"{{"package":"user:app","base_closure_hash":"{closure}","values":{{"STYLE":"full"}}}}"#,
        ),
    )
    .unwrap();

    let output = ratio(&[
        "diff",
        base.to_str().unwrap(),
        "--overlay",
        overlay.to_str().unwrap(),
    ]);
    assert!(output.status.success(), "{}", stderr(&output));
    let report = stdout(&output);
    assert_eq!(report.lines().count(), 1);
    assert!(report.contains(concat!(
        r#""kind":"prompts","flagged":false,"removed":[{"untrusted":true,"text":"STYLE = \"brief\""}],"#,
        r#""added":[{"untrusted":true,"text":"STYLE = \"full\""}]"#,
    )));
    assert!(report.contains(concat!(
        r#""tuning":[{"name":{"untrusted":true,"text":"STYLE"},"#,
        r#""before":{"untrusted":true,"text":"\"brief\""},"#,
        r#""after":{"untrusted":true,"text":"\"full\""}}],"uncovered":[],"lite_removed":[],"empty":false,"protected_regions_touched":false"#,
    )));
}

#[test]
fn diff_refuses_invalid_overlay_without_a_report() {
    let dir = scratch("diff-overlay");
    let base = dir.join("app.ratio");
    let overlay = dir.join("overlay.json");
    fs::write(&base, "fn f() -> Int { 1 }").unwrap();
    fs::write(
        &overlay,
        r#"{"package":"user:app","base_closure_hash":"stale","values":{}}"#,
    )
    .unwrap();
    let output = ratio(&[
        "diff",
        base.to_str().unwrap(),
        "--overlay",
        overlay.to_str().unwrap(),
    ]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(stdout(&output), "");
    assert!(
        stderr(&output).contains("ClosureMismatch"),
        "{}",
        stderr(&output)
    );
}

/// One diagnostic of `--json` output.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Diag {
    file: String,
    line: u32,
    column: u32,
    severity: String,
    code: String,
    message: String,
}

/// The value of `"key":` in one JSON object line written by `ratio check --json`.
fn field(line: &str, key: &str) -> Option<String> {
    let start = line.find(&format!("\"{key}\":"))? + key.len() + 3;
    let rest = &line[start..];
    if let Some(body) = rest.strip_prefix('"') {
        let mut out = String::new();
        let mut chars = body.chars();
        while let Some(c) = chars.next() {
            match c {
                '"' => return Some(out),
                '\\' => match chars.next()? {
                    'n' => out.push('\n'),
                    't' => out.push('\t'),
                    'r' => out.push('\r'),
                    'u' => {
                        let hex: String = chars.by_ref().take(4).collect();
                        out.push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?);
                    }
                    other => out.push(other),
                },
                c => out.push(c),
            }
        }
        None
    } else {
        Some(rest.chars().take_while(char::is_ascii_digit).collect())
    }
}

fn diags(o: &Output) -> Vec<Diag> {
    stdout(o)
        .lines()
        .map(|l| {
            assert!(
                l.starts_with('{') && l.ends_with('}'),
                "not a JSON object: {l}"
            );
            Diag {
                file: field(l, "file").unwrap(),
                line: field(l, "line").map_or(0, |n| n.parse().unwrap()),
                column: field(l, "column").map_or(0, |n| n.parse().unwrap()),
                severity: field(l, "severity").unwrap(),
                code: field(l, "code").unwrap(),
                message: field(l, "message").unwrap(),
            }
        })
        .collect()
}

#[test]
fn version_and_help_describe_the_tool() {
    let o = ratio(&["--version"]);
    assert_eq!(o.status.code(), Some(0));
    assert_eq!(
        stdout(&o),
        format!(
            "ratio {} (spec draft {}, stage {})\n",
            ratio::VERSION,
            ratio::SPEC_DRAFT,
            ratio::STAGE
        )
    );
    let o = ratio(&["help"]);
    assert_eq!(o.status.code(), Some(0));
    assert!(stdout(&o).contains("ratio check [--json] [--std] <path>..."));
    assert!(stdout(&o).contains("ratio lint"));
    let o = ratio(&["help", "check"]);
    assert_eq!(o.status.code(), Some(0));
    assert!(stdout(&o).contains("--json"));
}

#[test]
fn usage_errors_exit_with_two() {
    for args in [
        &[][..],
        &["frobnicate"],
        &["check"],
        &["check", "--colour"],
        &["lint", "x.ratio"],
        &["run", "x.ratio"],
        &["help", "frobnicate"],
    ] {
        let o = ratio(args);
        assert_eq!(o.status.code(), Some(2), "{args:?}: {}", stderr(&o));
        assert!(stdout(&o).is_empty(), "{args:?}");
    }
    let o = ratio(&["check", "conformance/no-such-file.ratio"]);
    assert_eq!(o.status.code(), Some(2));
    assert!(stderr(&o).contains("no-such-file.ratio: no such file or folder"));
    let o = ratio(&["check", "README.md"]);
    assert_eq!(o.status.code(), Some(2));
    assert!(stderr(&o).contains("is not a `.ratio` file"));
}

#[test]
fn a_clean_file_exits_with_zero_and_prints_nothing() {
    let o = ratio(&["check", "conformance/taint/ok-module-tools.ratio"]);
    assert_eq!(o.status.code(), Some(0), "{}", stdout(&o));
    assert_eq!(stdout(&o), "");
    assert!(stderr(&o).contains("1 package: 0 errors, 0 warnings"));
    // Warnings alone are clean.
    let o = ratio(&["check", "conformance/taint/warn-model-guard-stdlib.ratio"]);
    assert_eq!(o.status.code(), Some(0));
    assert!(stdout(&o).contains(": warning C0039: "));
}

#[test]
fn errors_print_position_code_message_and_a_caret() {
    let o = ratio(&["check", "conformance/types/err-state-undeclared.ratio"]);
    assert_eq!(o.status.code(), Some(1));
    assert_eq!(
        stdout(&o),
        "conformance/types/err-state-undeclared.ratio:7:11: error C0001: `state.get` needs a \
         `state` declaration in the package, and it has none\n\
         7 |   let s = state.get()\n  |           ^^^^^^^^^^^\n"
    );
    let o = ratio(&[
        "check",
        "--json",
        "conformance/types/err-state-undeclared.ratio",
    ]);
    assert_eq!(o.status.code(), Some(1));
    assert_eq!(
        stdout(&o),
        "{\"file\":\"conformance/types/err-state-undeclared.ratio\",\"line\":7,\"column\":11,\
         \"end_line\":7,\"end_column\":22,\"severity\":\"error\",\"code\":\"C0001\",\
         \"message\":\"`state.get` needs a `state` declaration in the package, and it has none\"}\n"
    );
}

/// The `// expect:` header of a conformance entry, as `(file, code, line, col)`.
fn expected(dir: &str, entry: &Path) -> Vec<(String, String, u32, u32)> {
    let main = if entry.is_dir() {
        entry.join("main.ratio")
    } else {
        entry.to_path_buf()
    };
    let shown = |file: &str| {
        let name = entry.file_name().unwrap().to_string_lossy();
        if entry.is_dir() {
            format!("conformance/{dir}/{name}/{file}")
        } else {
            format!("conformance/{dir}/{name}")
        }
    };
    let text = fs::read_to_string(&main).unwrap();
    let mut out = Vec::new();
    for line in text.lines() {
        let Some(rest) = line.strip_prefix("// expect: ") else {
            if line.starts_with("// ") {
                continue;
            }
            break;
        };
        let words: Vec<&str> = rest.split_whitespace().collect();
        let (code, at, file) = match words.as_slice() {
            [_, code, "at", at] => (*code, *at, "main.ratio"),
            [_, code, "at", at, "in", file] => (*code, *at, *file),
            _ => continue,
        };
        let (l, c) = at.split_once(':').unwrap();
        out.push((
            shown(file),
            code.to_owned(),
            l.parse().unwrap(),
            c.parse().unwrap(),
        ));
    }
    out
}

#[test]
fn the_cli_reports_what_the_checker_corpora_expect() {
    for dir in ["types", "taint"] {
        let root = repo().join("conformance").join(dir);
        let mut entries: Vec<PathBuf> = fs::read_dir(&root)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir() || p.extension().is_some_and(|e| e == "ratio"))
            .collect();
        entries.sort();
        let mut want = Vec::new();
        let mut args = vec!["check".to_owned(), "--json".to_owned()];
        for e in &entries {
            want.extend(expected(dir, e));
            args.push(format!(
                "conformance/{dir}/{}",
                e.file_name().unwrap().to_string_lossy()
            ));
        }
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let o = ratio(&args);
        // The headers list the checker's diagnostics; the loader's warnings (`N`) are extra.
        let mut got: Vec<(String, String, u32, u32)> = diags(&o)
            .into_iter()
            .filter(|d| !(d.code.starts_with('N') && d.severity == "warning"))
            .map(|d| (d.file, d.code, d.line, d.column))
            .collect();
        got.sort();
        want.sort();
        assert_eq!(got, want, "conformance/{dir}: {}", stderr(&o));
        let errors = want.iter().any(|(_, code, _, _)| {
            ratio::checker::Code::from_code(code).is_none_or(|c| !c.is_warning())
        });
        assert_eq!(o.status.code(), Some(i32::from(errors)));
    }
}

#[test]
fn a_folder_is_a_package_by_its_main_or_its_one_meta_file() {
    let dir = scratch("folders");
    let pkg = dir.join("helper");
    fs::create_dir_all(pkg.join("lib")).unwrap();
    fs::write(
        pkg.join("entry.ratio"),
        "meta { name: \"helper\", version: \"1.0.0\", description: \"d\" }\n\
         import \"./lib/util.ratio\" as util\n\
         pub fn twice(x: Int) -> Int { util.add(x, x) }\n",
    )
    .unwrap();
    fs::write(
        pkg.join("lib/util.ratio"),
        "pub fn add(a: Int, b: Int) -> Int { a + b }\n",
    )
    .unwrap();
    fs::write(pkg.join("notes.ratio"), "fn unused() -> Int { 1 }\n").unwrap();
    let path = pkg.to_string_lossy().into_owned();
    let o = ratio(&["check", &path]);
    assert_eq!(o.status.code(), Some(0), "{}{}", stdout(&o), stderr(&o));

    // Two candidates and no main.ratio: the person must name one.
    fs::write(
        pkg.join("other.ratio"),
        "meta { name: \"other\", version: \"1.0.0\", description: \"d\" }\n",
    )
    .unwrap();
    let o = ratio(&["check", &path]);
    assert_eq!(o.status.code(), Some(2));
    assert!(stderr(&o).contains("several .ratio files with a `meta` block"));
    let entry = pkg.join("entry.ratio").to_string_lossy().into_owned();
    let o = ratio(&["check", &entry]);
    assert_eq!(o.status.code(), Some(0), "{}", stdout(&o));

    // A path import may not leave the source root.
    fs::write(pkg.join("main.ratio"), "import \"../outside.ratio\" as o\n").unwrap();
    fs::write(dir.join("outside.ratio"), "pub fn f() -> Int { 1 }\n").unwrap();
    let o = ratio(&["check", "--json", &path]);
    assert_eq!(o.status.code(), Some(1), "{}", stdout(&o));
    assert!(
        diags(&o).iter().all(|d| d.code.starts_with('N')),
        "{}",
        stdout(&o)
    );
}

#[test]
fn packages_named_together_import_each_other_and_std_is_not_found() {
    let dir = scratch("together");
    fs::create_dir_all(dir.join("critics")).unwrap();
    fs::create_dir_all(dir.join("app")).unwrap();
    fs::write(
        dir.join("critics/main.ratio"),
        "pub fn strict(x: Untrusted<Str>) -> Untrusted<Str> { x }\n",
    )
    .unwrap();
    fs::write(
        dir.join("app/main.ratio"),
        "import user:critics\npub fn run(x: Untrusted<Str>) -> Untrusted<Str> { critics.strict(x) }\n",
    )
    .unwrap();
    let app = dir.join("app").to_string_lossy().into_owned();
    let critics = dir.join("critics").to_string_lossy().into_owned();
    let o = ratio(&["check", &app, &critics]);
    assert_eq!(o.status.code(), Some(0), "{}", stdout(&o));
    // Alone, the import is not found: a diagnostic, not an I/O error.
    let o = ratio(&["check", "--json", &app]);
    assert_eq!(o.status.code(), Some(1));
    assert!(diags(&o).iter().any(|d| d.code.starts_with('N')));

    fs::write(
        dir.join("app/main.ratio"),
        "import std:debate\nfn f() -> Int { 1 }\n",
    )
    .unwrap();
    let o = ratio(&["check", "--json", &app]);
    assert_eq!(o.status.code(), Some(1));
    let found = diags(&o);
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(
        found[0].code.starts_with('N') && found[0].line == 1,
        "{found:?}"
    );
}

#[cfg(unix)]
#[test]
fn links_are_refused() {
    use std::os::unix::fs::symlink;
    let dir = scratch("links");
    let pkg = dir.join("pkg");
    fs::create_dir_all(&pkg).unwrap();
    fs::write(dir.join("secret.ratio"), "pub fn f() -> Int { 1 }\n").unwrap();
    symlink(dir.join("secret.ratio"), pkg.join("lib.ratio")).unwrap();
    fs::write(
        pkg.join("main.ratio"),
        "import \"./lib.ratio\" as lib\nfn g() -> Int { lib.f() }\n",
    )
    .unwrap();
    let path = pkg.to_string_lossy().into_owned();
    let o = ratio(&["check", "--json", &path]);
    assert_eq!(o.status.code(), Some(1), "{}", stdout(&o));
    assert!(
        diags(&o)
            .iter()
            .any(|d| d.code.starts_with('N') && d.message.contains("link")),
        "{}",
        stdout(&o)
    );
    // A hard link is a link too.
    fs::remove_file(pkg.join("lib.ratio")).unwrap();
    fs::hard_link(dir.join("secret.ratio"), pkg.join("lib.ratio")).unwrap();
    let o = ratio(&["check", "--json", &path]);
    assert_eq!(o.status.code(), Some(1), "{}", stdout(&o));
    // A package root that is a link is refused before anything is read.
    symlink(&pkg, dir.join("alias")).unwrap();
    let alias = dir.join("alias").to_string_lossy().into_owned();
    let o = ratio(&["check", &alias]);
    assert_eq!(o.status.code(), Some(2));
}

#[test]
fn a_file_over_the_size_limit_is_refused_without_reading_it() {
    let dir = scratch("large");
    let max = ratio::names::Limits::default().max_file_bytes;
    let mut text = String::from("fn f() -> Int { 1 }\n");
    text.push_str(&"// padding\n".repeat(max / 10));
    fs::write(dir.join("big.ratio"), &text).unwrap();
    let path = dir.join("big.ratio").to_string_lossy().into_owned();
    let o = ratio(&["check", "--json", &path]);
    assert_eq!(o.status.code(), Some(1), "{}", stdout(&o));
    assert!(
        diags(&o).iter().all(|d| d.code.starts_with('N')),
        "{}",
        stdout(&o)
    );
}

/// The diagnostics chapter 09's examples are known to give: `(example, line in the example,
/// code, why)`, numbered by their order in `spec/09-examples.md`. Draft 0.18 fixed the errata
/// this list held (a shadowed parameter, two untrusted texts in `eval` records) and marked the
/// two loops whose effects are meant to be the model's decision `@allow(model_guard)`, so the
/// examples now check clean but for stage 9's built-ins.
const EXAMPLE_FINDINGS: &[(usize, u32, &str, &str)] = &[];

/// Whether a diagnostic of an example comes from a built-in a later stage adds (stage 9's
/// `math` to `codec`): a missing signature, a missing list method, or a closure whose parameter
/// type would have come from one.
fn pending(d: &Diag, list_methods: &BTreeSet<String>) -> bool {
    const LATER: &[&str] = &[
        "math", "hash", "diff", "template", "vec", "path", "url", "codec",
    ];
    match d.code.as_str() {
        "C0034" => LATER.iter().any(|m| d.message.contains(&format!("`{m}."))),
        "C0005" => list_methods
            .iter()
            .any(|m| d.message.ends_with(&format!("has no method `{m}`"))),
        _ => false,
    }
}

#[test]
fn the_examples_of_chapter_09_check_but_for_later_stages_and_listed_errata() {
    let chapter = fs::read_to_string(repo().join("spec/09-examples.md")).unwrap();
    let dir = scratch("examples");
    let mut blocks = Vec::new();
    let mut current: Option<String> = None;
    for line in chapter.lines() {
        match &mut current {
            None if line.starts_with("```ratio") => current = Some(String::new()),
            Some(text) if line.starts_with("```") => {
                blocks.push(std::mem::take(text));
                current = None;
            }
            Some(text) => {
                text.push_str(line);
                text.push('\n');
            }
            None => {}
        }
    }
    assert_eq!(blocks.len(), 8, "chapter 09 has eight example packages");
    let mut args = vec!["check".to_owned(), "--json".to_owned()];
    for (i, b) in blocks.iter().enumerate() {
        let path = dir.join(format!("example-{}.ratio", i + 1));
        fs::write(&path, b).unwrap();
        args.push(path.to_string_lossy().into_owned());
    }
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let run = ratio(&args);
    // The `list` built-ins whose signatures stage 8 adds (methods on lists resolve to them).
    let signed: BTreeSet<String> = ratio::checker::builtin_rules()
        .into_iter()
        .map(|b| b.name)
        .collect();
    let list_methods: BTreeSet<String> =
        fs::read_to_string(repo().join("conformance/builtins.txt"))
            .unwrap()
            .lines()
            .filter_map(|l| l.split('\t').next())
            .filter(|n| n.starts_with("list.") && !signed.contains(*n))
            .map(|n| n.trim_start_matches("list.").to_owned())
            .collect();
    let all = diags(&run);
    let number = |d: &Diag| -> usize {
        let name = Path::new(&d.file)
            .file_stem()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        name.trim_start_matches("example-").parse().unwrap()
    };
    let waiting: BTreeSet<usize> = all
        .iter()
        .filter(|d| pending(d, &list_methods))
        .map(number)
        .collect();
    let mut unexplained = Vec::new();
    let mut listed: BTreeSet<(usize, u32, &str)> = BTreeSet::new();
    for d in &all {
        let example = number(d);
        if pending(d, &list_methods) {
            continue;
        }
        // A closure whose parameter type a pending built-in would have given.
        if d.code == "C0014" && waiting.contains(&example) {
            continue;
        }
        match EXAMPLE_FINDINGS
            .iter()
            .find(|(e, line, code, _)| *e == example && *line == d.line && *code == d.code)
        {
            Some((e, line, code, _)) => {
                listed.insert((*e, *line, *code));
            }
            None => unexplained.push(format!(
                "example {example} line {}: {} {}",
                d.line, d.code, d.message
            )),
        }
    }
    assert!(unexplained.is_empty(), "{}", unexplained.join("\n"));
    for (e, l, c, why) in EXAMPLE_FINDINGS {
        assert!(
            listed.contains(&(*e, *l, *c)),
            "example {e} line {l} no longer reports {c} ({why}): update the list"
        );
    }
}

/// Whether `s` holds a character that would control a terminal or reorder text: a C0 control
/// other than tab and newline, DEL, a C1 control, or a bidirectional override or isolate.
fn hostile(s: &str) -> bool {
    s.chars().any(|c| {
        (c < ' ' && c != '\t' && c != '\n')
            || ('\u{7f}'..='\u{9f}').contains(&c)
            || ('\u{202a}'..='\u{202e}').contains(&c)
            || ('\u{2066}'..='\u{2069}').contains(&c)
    })
}

#[test]
fn control_characters_in_a_package_never_reach_the_terminal() {
    let dir = scratch("controls");
    // In a source line shown under a diagnostic: OSC 52 (write the clipboard) and a bidi override.
    fs::write(
        dir.join("line.ratio"),
        "fn f() -> Str { 1 } // \u{1b}]52;c;aGk=\u{7} \u{202e}\u{9b}2J\n",
    )
    .unwrap();
    // In an import path, which the loader quotes.
    fs::write(
        dir.join("import.ratio"),
        "import \"./\u{1b}[2J\u{1b}]0;owned\u{7}.ratio\" as x\nfn g() -> Int { 1 }\n",
    )
    .unwrap();
    for name in ["line.ratio", "import.ratio"] {
        let path = dir.join(name).to_string_lossy().into_owned();
        let o = ratio(&["check", &path]);
        assert_eq!(o.status.code(), Some(1), "{name}: {}", stdout(&o));
        assert!(!hostile(&stdout(&o)), "{name}: {:?}", stdout(&o));
        assert!(!hostile(&stderr(&o)), "{name}: {:?}", stderr(&o));
        assert!(stdout(&o).contains(r"\u{1b}"), "{name}: {:?}", stdout(&o));
        // JSON escapes its own.
        let o = ratio(&["check", "--json", &path]);
        assert!(!stdout(&o).chars().any(|c| c < ' ' && c != '\n'), "{name}");
    }
    // In a path on the command line, echoed on standard error.
    let o = ratio(&["check", "missing\u{1b}]8;;http://x\u{7}.ratio"]);
    assert_eq!(o.status.code(), Some(2));
    assert!(!hostile(&stderr(&o)), "{:?}", stderr(&o));
    let o = ratio(&["frobnicate\u{1b}[2J"]);
    assert!(!hostile(&stderr(&o)), "{:?}", stderr(&o));
}

/// A file name holding an escape sequence (Unix allows it; Windows does not).
#[cfg(unix)]
#[test]
fn control_characters_in_a_file_name_never_reach_the_terminal() {
    let dir = scratch("control-name");
    let file = dir.join("a\u{1b}[2J\u{1b}]52;c;aGk=\u{7}.ratio");
    fs::write(&file, "fn f() -> Str { 1 }\n").unwrap();
    let path = file.to_string_lossy().into_owned();
    let o = ratio(&["check", &path]);
    assert!(!hostile(&stdout(&o)), "{:?}", stdout(&o));
    assert!(!hostile(&stderr(&o)), "{:?}", stderr(&o));
}

/// Junctions (and, where the account may make them, symbolic links) are refused on Windows: a
/// junction inside the package, and a package root that is one. `mklink /J` needs no privilege;
/// if `cmd` cannot make one the case is skipped with a note (check by hand: make a junction
/// `pkg\lib` to a folder outside and import `./lib/x.ratio`; `ratio check pkg` must report a link).
#[cfg(windows)]
#[test]
fn junctions_and_reparse_points_are_refused() {
    let dir = scratch("junctions");
    let outside = dir.join("outside");
    let pkg = dir.join("pkg");
    fs::create_dir_all(&outside).unwrap();
    fs::create_dir_all(&pkg).unwrap();
    fs::write(outside.join("x.ratio"), "pub fn f() -> Int { 1 }\n").unwrap();
    fs::write(
        pkg.join("main.ratio"),
        "import \"./lib/x.ratio\" as x\nfn g() -> Int { x.f() }\n",
    )
    .unwrap();
    let junction = |link: &Path, target: &Path| {
        Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .is_ok_and(|o| o.status.success())
    };
    if !junction(&pkg.join("lib"), &outside) {
        eprintln!("skipped: `mklink /J` is not available here");
        return;
    }
    let path = pkg.to_string_lossy().into_owned();
    let o = ratio(&["check", "--json", &path]);
    assert_eq!(o.status.code(), Some(1), "{}", stdout(&o));
    assert!(
        diags(&o)
            .iter()
            .any(|d| d.code.starts_with('N') && d.message.contains("link")),
        "{}",
        stdout(&o)
    );
    // A package root that is a junction is refused before anything is read.
    assert!(junction(&dir.join("alias"), &pkg));
    let alias = dir.join("alias").to_string_lossy().into_owned();
    let o = ratio(&["check", &alias]);
    assert_eq!(o.status.code(), Some(2), "{}", stderr(&o));
    // A file symbolic link, where this account may make one.
    if std::os::windows::fs::symlink_file(outside.join("x.ratio"), pkg.join("y.ratio")).is_ok() {
        fs::write(
            pkg.join("main.ratio"),
            "import \"./y.ratio\" as y\nfn g() -> Int { y.f() }\n",
        )
        .unwrap();
        let o = ratio(&["check", "--json", &path]);
        assert_eq!(o.status.code(), Some(1), "{}", stdout(&o));
    }
}

/// An argument that is not valid UTF-8 is a usage error, shown lossily, never a panic.
#[test]
fn an_argument_that_is_not_utf8_is_a_usage_error() {
    #[cfg(unix)]
    let arg = {
        use std::os::unix::ffi::OsStringExt;
        std::ffi::OsString::from_vec(b"bad\xff\x1b[2J.ratio".to_vec())
    };
    #[cfg(windows)]
    let arg = {
        use std::os::windows::ffi::OsStringExt;
        let mut wide: Vec<u16> = "bad\u{1b}[2J".encode_utf16().collect();
        wide.push(0xd800);
        std::ffi::OsString::from_wide(&wide)
    };
    #[cfg(any(unix, windows))]
    {
        let o = Command::new(env!("CARGO_BIN_EXE_ratio"))
            .arg("check")
            .arg(&arg)
            .output()
            .unwrap();
        assert_eq!(o.status.code(), Some(2), "{}", stderr(&o));
        assert!(stderr(&o).contains("not valid UTF-8"), "{}", stderr(&o));
        assert!(!hostile(&stderr(&o)), "{:?}", stderr(&o));
    }
}

/// Writes `<dir>/<name>/main.ratio` with `text`; returns the folder.
fn std_folder(dir: &Path, name: &str, text: &str) -> String {
    let folder = dir.join(name);
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("main.ratio"), text).unwrap();
    folder.to_string_lossy().into_owned()
}

const STD_ALPHA: &str = "meta { name: \"std:alpha\", version: \"1.0.0\", description: \"d\" }\n\
                         pub fn one() -> Int { 1 }\n";

#[test]
fn std_checks_folders_as_built_in_packages_that_import_each_other() {
    let dir = scratch("std-ok");
    let alpha = std_folder(&dir, "alpha", STD_ALPHA);
    let beta = std_folder(
        &dir,
        "beta",
        "meta { name: \"std:beta\", version: \"0.1.0\", description: \"d\" }\n\
         import std:alpha\npub fn two() -> Int { alpha.one() + alpha.one() }\n",
    );
    let o = ratio(&["check", "--std", &alpha, &beta]);
    assert_eq!(o.status.code(), Some(0), "{}{}", stdout(&o), stderr(&o));
    assert!(
        stderr(&o).contains("2 packages: 0 errors"),
        "{}",
        stderr(&o)
    );
}

#[test]
fn std_refuses_a_wrong_manifest_a_user_import_and_a_file() {
    let dir = scratch("std-bad");
    let wrong = std_folder(
        &dir,
        "wrong",
        "meta { name: \"std:other\", description: \"d\" }\n",
    );
    let o = ratio(&["check", "--std", "--json", &wrong]);
    assert_eq!(o.status.code(), Some(1), "{}", stdout(&o));
    let found = diags(&o);
    assert_eq!(found.len(), 2, "{}", stdout(&o));
    assert!(found.iter().all(|d| d.code == "std-manifest"), "{found:?}");
    let user = std_folder(
        &dir,
        "imports",
        "meta { name: \"std:imports\", version: \"1.0.0\", description: \"d\" }\n\
         import user:thing\n",
    );
    let o = ratio(&["check", "--std", "--json", &user]);
    assert_eq!(o.status.code(), Some(1), "{}", stdout(&o));
    assert!(
        diags(&o).iter().any(|d| d.code.starts_with('N')),
        "{}",
        stdout(&o)
    );
    let file = dir.join("alpha").join("main.ratio");
    let o = ratio(&["check", "--std", "--json", &file.to_string_lossy()]);
    assert_eq!(o.status.code(), Some(2), "{}", stdout(&o));
}

// ---- `ratio test` (slice T) ----

/// The tests of a `ratio test --json` report: `(name, outcome, kind)`.
fn tests_of(report: &str) -> Vec<(String, String, Option<String>)> {
    report
        .split("{\"name\":")
        .skip(1)
        .map(|chunk| {
            let line = format!("{{\"name\":{chunk}");
            (
                field(&line, "name").unwrap(),
                field(&line, "outcome").unwrap(),
                field(&line, "kind"),
            )
        })
        .collect()
}

/// The expectations of a `conformance/tests/` package: how many tests pass, and each failing
/// test with its kind.
fn test_expectations(text: &str) -> (Option<usize>, Vec<(String, String)>) {
    let mut pass = None;
    let mut fails = Vec::new();
    for line in text.lines() {
        let Some(rest) = line.strip_prefix("// expect: ") else {
            if line.starts_with("// ") {
                continue;
            }
            break;
        };
        if let Some(n) = rest.strip_prefix("test-pass ") {
            pass = Some(n.trim().parse().unwrap());
        } else if let Some(f) = rest.strip_prefix("test-fail \"") {
            let (name, kind) = f.split_once("\" ").unwrap();
            fails.push((name.to_owned(), kind.trim().to_owned()));
        }
    }
    (pass, fails)
}

#[test]
fn the_cli_runs_the_tests_corpus_as_its_headers_expect() {
    // `conformance/tests/`, and the test files of the quote corpus (`conformance/quote/`).
    let mut entries: Vec<PathBuf> = Vec::new();
    for dir in ["conformance/tests", "conformance/quote"] {
        let mut found: Vec<PathBuf> = fs::read_dir(repo().join(dir))
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.extension().is_some_and(|e| e == "ratio")
                    || (p.is_dir() && p.join("main.ratio").is_file())
            })
            .collect();
        found.sort();
        entries.extend(found);
    }
    assert!(entries.len() >= 10, "{entries:?}");
    for e in entries {
        let name = e.file_name().unwrap().to_string_lossy().into_owned();
        let main = if e.is_dir() {
            e.join("main.ratio")
        } else {
            e.clone()
        };
        let text = fs::read_to_string(&main).unwrap();
        let dir = if e.starts_with(repo().join("conformance/quote")) {
            "quote"
        } else {
            "tests"
        };
        let shown = format!("conformance/{dir}/{name}");
        let (pass, fails) = test_expectations(&text);
        let o = ratio(&["test", "--json", &shown]);
        let Some(pass) = pass else {
            // A package with check errors runs no test.
            assert_eq!(o.status.code(), Some(1), "{name}: {}", stderr(&o));
            assert!(stderr(&o).contains("no test ran"), "{name}: {}", stderr(&o));
            continue;
        };
        let report = stdout(&o);
        let tests = tests_of(&report);
        let passed = tests.iter().filter(|(_, o, _)| o == "passed").count();
        assert_eq!(passed, pass, "{name}: {report}");
        assert_eq!(tests.len(), pass + fails.len(), "{name}: {report}");
        for (test, kind) in &fails {
            let found = tests.iter().find(|(n, _, _)| n == test);
            assert!(
                found.is_some_and(|(_, o, k)| o != "passed" && k.as_deref() == Some(kind.as_str())),
                "{name}: `{test}` should fail with `{kind}`: {report}"
            );
        }
        assert_eq!(
            o.status.code(),
            Some(i32::from(!fails.is_empty())),
            "{name}: {}",
            stderr(&o)
        );
        // The same report with four jobs.
        let four = ratio(&["test", "--json", "--jobs", "4", &shown]);
        assert_eq!(stdout(&four), report, "{name}: --jobs 4");
    }
}

#[test]
fn update_golden_writes_the_file_and_the_test_then_passes() {
    let dir = scratch("update-golden");
    let src = repo().join("conformance/tests");
    fs::copy(src.join("golden.ratio"), dir.join("golden.ratio")).unwrap();
    fs::create_dir_all(dir.join("golden.fixtures")).unwrap();
    fs::copy(
        src.join("golden.fixtures/input.json"),
        dir.join("golden.fixtures/input.json"),
    )
    .unwrap();
    let path = dir.join("golden.ratio").to_string_lossy().into_owned();
    let o = ratio(&["test", &path]);
    assert_eq!(o.status.code(), Some(1), "{}", stdout(&o));
    assert!(stdout(&o).contains("no golden file"), "{}", stdout(&o));
    let o = ratio(&["test", "--update-golden", &path]);
    assert_eq!(o.status.code(), Some(0), "{}{}", stdout(&o), stderr(&o));
    assert_eq!(
        fs::read_to_string(dir.join("golden.golden/report.txt")).unwrap(),
        "items: 3\ntotal: 6\n"
    );
    let o = ratio(&["test", &path]);
    assert_eq!(o.status.code(), Some(0), "{}{}", stdout(&o), stderr(&o));
    // --keep-tapes writes each test's tape and the build's hash.
    let tapes = dir.join("tapes");
    let o = ratio(&[
        "test",
        "--keep-tapes",
        &tapes.to_string_lossy(),
        "--filter",
        "fixture",
        &path,
    ]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert!(tapes.join("test@0.jsonl").is_file());
    assert_eq!(
        fs::read_to_string(tapes.join("build_hash"))
            .unwrap()
            .trim()
            .len(),
        64
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_usage_errors_and_the_embedded_std_packages() {
    for args in [
        &["test"][..],
        &["test", "--frobnicate", "x.ratio"],
        &["test", "--jobs", "0", "x.ratio"],
        &["test", "a.ratio", "b.ratio"],
        &["test", "--std", "no-such-package"],
    ] {
        let o = ratio(args);
        assert_eq!(o.status.code(), Some(2), "{args:?}: {}", stderr(&o));
    }
    let o = ratio(&["help", "test"]);
    assert_eq!(o.status.code(), Some(0));
    assert!(stdout(&o).contains("--update-golden"));
    // Every built-in package's tests pass, from the folder and from the embedded copies; an
    // embedded package's goldens cannot be updated.
    for p in ratio::std_packages() {
        let o = ratio(&["test", "--std", &format!("std/{}", p.name)]);
        assert_eq!(o.status.code(), Some(0), "std/{}: {}", p.name, stderr(&o));
        let o = ratio(&["test", "--std", p.name]);
        assert_eq!(o.status.code(), Some(0), "std:{}: {}", p.name, stderr(&o));
        let o = ratio(&["test", "--std", p.name, "--update-golden"]);
        assert_eq!(o.status.code(), Some(1), "std:{}", p.name);
        assert!(stderr(&o).contains("update goldens from the source folder"));
    }
}

#[test]
fn test_with_registers_the_packages_an_import_names() {
    let dir = scratch("test-with");
    fs::create_dir_all(dir.join("lib")).unwrap();
    fs::create_dir_all(dir.join("app")).unwrap();
    fs::write(
        dir.join("lib/main.ratio"),
        "pub fn two() -> Int { 2 }
",
    )
    .unwrap();
    fs::write(
        dir.join("app/main.ratio"),
        "import user:lib

test \"uses the library\" { assert_eq(lib.two(), 2) }
",
    )
    .unwrap();
    let app = dir.join("app").to_string_lossy().into_owned();
    let lib = dir.join("lib").to_string_lossy().into_owned();
    let o = ratio(&["test", &app]);
    assert_eq!(o.status.code(), Some(1), "{}{}", stdout(&o), stderr(&o));
    let o = ratio(&["test", "--with", &lib, &app]);
    assert_eq!(o.status.code(), Some(0), "{}{}", stdout(&o), stderr(&o));
    let o = ratio(&["test", "--with", "no-such-folder", &app]);
    assert_eq!(o.status.code(), Some(2), "{}", stderr(&o));
    // The same `--with` twice, and the build hash follows an edit of a `--with` package.
    let o = ratio(&["test", "--with", &lib, "--with", &lib, &app]);
    assert_eq!(o.status.code(), Some(0), "{}{}", stdout(&o), stderr(&o));
    let hash = |o: &Output| {
        let out = stdout(o);
        let at = out.find("\"build_hash\":\"").expect("a build hash") + 14;
        out[at..at + 64].to_owned()
    };
    let before = hash(&ratio(&["test", "--json", "--with", &lib, &app]));
    fs::write(
        dir.join("lib/main.ratio"),
        "pub fn two() -> Int { 1 + 1 }
",
    )
    .unwrap();
    let after = hash(&ratio(&["test", "--json", "--with", &lib, &app]));
    assert_ne!(
        before, after,
        "editing a --with package changes the build hash"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_with_checks_its_packages_without_running_their_tests() {
    let dir = scratch("test-with-checks");
    for d in ["lib", "bad", "other/app", "app"] {
        fs::create_dir_all(dir.join(d)).unwrap();
    }
    // A library with a failing test: it is checked, but its test does not run.
    fs::write(
        dir.join("lib/main.ratio"),
        "pub fn two() -> Int { 2 }

test \"lib's own\" { assert(false, \"never run\") }
",
    )
    .unwrap();
    fs::write(
        dir.join("app/main.ratio"),
        "import user:lib

test \"uses the library\" { assert_eq(lib.two(), 2) }
",
    )
    .unwrap();
    fs::write(
        dir.join("bad/main.ratio"),
        "pub fn broken( -> Int { }
",
    )
    .unwrap();
    fs::write(
        dir.join("other/app/main.ratio"),
        "pub fn x() -> Int { 1 }
",
    )
    .unwrap();
    let p = |d: &str| dir.join(d).to_string_lossy().into_owned();
    let (app, lib, bad, other) = (p("app"), p("lib"), p("bad"), p("other/app"));
    let o = ratio(&["test", "--json", "--with", &lib, &app]);
    assert_eq!(o.status.code(), Some(0), "{}{}", stdout(&o), stderr(&o));
    assert!(!stdout(&o).contains("lib's own"), "{}", stdout(&o));
    // A `--with` package that fails its check blocks the run.
    let o = ratio(&["test", "--with", &lib, "--with", &bad, &app]);
    assert_eq!(o.status.code(), Some(1), "{}{}", stdout(&o), stderr(&o));
    assert!(stderr(&o).contains("no test ran"), "{}", stderr(&o));
    // A `--with` package named like the target does not shadow it.
    let o = ratio(&["test", "--with", &lib, "--with", &other, &app]);
    assert_eq!(o.status.code(), Some(0), "{}{}", stdout(&o), stderr(&o));
    // An embedded `--std` name takes no `--with`.
    let o = ratio(&["test", "--std", "default", "--with", &lib]);
    assert_eq!(o.status.code(), Some(2), "{}", stderr(&o));
    let _ = fs::remove_dir_all(&dir);
}

// ---- `ratio eval` (slice T) ----

#[test]
fn a_scripted_suite_gives_its_expected_report_and_comparison() {
    let evals = "conformance/suites/harness/evals";
    let expected = fs::read_to_string(repo().join(evals).join("expected.json")).unwrap();
    let o = ratio(&[
        "eval",
        "--json",
        "--no-wall",
        &format!("{evals}/smoke.json"),
    ]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert_eq!(stdout(&o).replace('\r', ""), expected.replace('\r', ""));
    // With a baseline: one task regressed.
    let want = fs::read_to_string(repo().join(evals).join("expected-comparison.json")).unwrap();
    let o = ratio(&[
        "eval",
        "--json",
        "--no-wall",
        "--baseline",
        &format!("{evals}/baseline.json"),
        &format!("{evals}/smoke.json"),
    ]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let lines: Vec<String> = stdout(&o).lines().map(str::to_owned).collect();
    assert_eq!(lines.len(), 2);
    assert_eq!(format!("{}\n", lines[1]), want.replace('\r', ""));
    // Kept tapes replay to the same report.
    let dir = scratch("suite-tapes");
    let tapes = dir.to_string_lossy().into_owned();
    let o = ratio(&[
        "eval",
        "--json",
        "--no-wall",
        "--keep-tapes",
        &tapes,
        &format!("{evals}/smoke.json"),
    ]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert!(dir.join("colour.1.jsonl").is_file());
    let o = ratio(&[
        "eval",
        "--json",
        "--no-wall",
        "--replay",
        &tapes,
        &format!("{evals}/smoke.json"),
    ]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert_eq!(stdout(&o).replace('\r', ""), expected.replace('\r', ""));
    // A baseline that does not compare is refused, naming the field.
    let other = dir.join("other.json");
    fs::write(&other, expected.replace("\"runs\":2,", "\"runs\":3,")).unwrap();
    let o = ratio(&[
        "eval",
        "--baseline",
        &other.to_string_lossy(),
        &format!("{evals}/smoke.json"),
    ]);
    assert_eq!(o.status.code(), Some(1));
    assert!(stderr(&o).contains("runs differ"), "{}", stderr(&o));
    let _ = fs::remove_dir_all(&dir);
    for args in [
        &["eval"][..],
        &["eval", "--host", "live", "x.json"],
        &["eval", "no-such-suite.json"],
    ] {
        assert_eq!(ratio(args).status.code(), Some(2), "{args:?}");
    }
}

const SUITES: &str = "conformance/suites";

/// The report `ratio eval --json --no-wall` prints for `args`, with the exit status checked.
fn eval_json(args: &[&str]) -> String {
    let mut all = vec!["eval", "--json", "--no-wall"];
    all.extend_from_slice(args);
    let o = ratio(&all);
    assert_eq!(o.status.code(), Some(0), "{args:?}: {}", stderr(&o));
    stdout(&o).replace('\r', "")
}

fn read_expected(path: &str) -> String {
    fs::read_to_string(repo().join(path))
        .unwrap()
        .replace('\r', "")
}

#[test]
fn a_self_scored_suite_gives_its_expected_report() {
    // `--host scripted` is the default, spelled out.
    let own = format!("{SUITES}/own-scores/evals");
    let report = eval_json(&["--host", "scripted", &format!("{own}/suite.json")]);
    assert_eq!(report, read_expected(&format!("{own}/expected.json")));
    // `"self"`: the report says so; an error run has no score; a labelled reply is redacted.
    assert!(report.contains("\"scorer\":\"self\"") && !report.contains("scorer_hash"));
    assert!(report.contains("\"score\":null") && report.contains("\"error\":\"RateLimited\""));
    assert!(report.contains("\"reply\":\"[secret: ") && !report.contains("hush"));
    let human = ratio(&["eval", "--no-wall", &format!("{own}/suite.json")]);
    assert!(stdout(&human).contains("the run's own `eval.score`s, not an independent scorer"));
}

#[test]
fn a_judged_suite_reports_scoring_spend_separately() {
    // A scorer that calls `model.judge`: its spend is reported apart from the runs'.
    let judged = format!("{SUITES}/judged/evals");
    let harness = format!("{SUITES}/harness");
    let report = eval_json(&["--harness", &harness, &format!("{judged}/suite.json")]);
    assert_eq!(report, read_expected(&format!("{judged}/expected.json")));
    assert!(
        report.contains("\"cost\":0,\"model_calls\":1")
            && report.contains("\"scoring\":{\"model_calls\":1,\"tokens\":40,\"cost\":400}")
    );
}

#[test]
fn a_labelled_reply_never_reaches_the_scorer() {
    // A labelled reply never reaches the scorer, and the report never holds the secret.
    let secret = format!("{SUITES}/secret");
    let harness = format!("{SUITES}/harness");
    let report = eval_json(&["--harness", &harness, &format!("{secret}/suite.json")]);
    assert_eq!(report, read_expected(&format!("{secret}/expected.json")));
    assert!(report.contains("Denied { by: sees }") && !report.contains("hunter2"));
}

#[test]
fn a_scorer_receives_the_error_kind_and_payload() {
    // A scorer is given the kind a raised run failed with, payload included: the judge's usage
    // differs by what the scorer saw (`Denied { by: rule }`, another kind, no error).
    let kinds = format!("{SUITES}/error-kinds/evals");
    let harness = format!("{SUITES}/harness");
    let report = eval_json(&["--harness", &harness, &format!("{kinds}/suite.json")]);
    assert_eq!(report, read_expected(&format!("{kinds}/expected.json")));
    for tokens in ["112", "223", "334"] {
        assert!(
            report.contains(&format!(
                "\"scoring\":{{\"model_calls\":1,\"tokens\":{tokens},"
            )),
            "{tokens}: {report}"
        );
    }
}

fn assert_bad_scorer_report(name: &str, what: &str) {
    // A score outside 0..1, or NaN, makes the run an error.
    let harness = format!("{SUITES}/harness");
    let report = eval_json(&[
        "--harness",
        &harness,
        &format!("{SUITES}/bad-scorer/{name}.json"),
    ]);
    assert_eq!(
        report,
        read_expected(&format!("{SUITES}/bad-scorer/{name}.expected.json"))
    );
    assert!(
        report.contains(what) && report.contains("\"score\":null"),
        "{name}"
    );
}

#[test]
fn a_scorer_cannot_return_a_score_above_one() {
    assert_bad_scorer_report("high", "the scorer gave 1.5, outside 0..1");
}

#[test]
fn a_scorer_cannot_return_a_score_below_zero() {
    assert_bad_scorer_report("low", "the scorer gave -0.25, outside 0..1");
}

#[test]
fn a_scorer_cannot_return_nan() {
    assert_bad_scorer_report("nan", "the scorer gave NaN, outside 0..1");
}

#[test]
fn a_report_prints_its_figures_and_the_same_report_twice() {
    let smoke = format!("{SUITES}/harness/evals/smoke.json");
    let o = ratio(&["eval", "--no-wall", &smoke]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let text = stdout(&o).replace('\r', "");
    for want in [
        "suite smoke: package user:main, scorer ../../scorer/main.ratio#score (hash ",
        "task arithmetic: 2/2 runs passed",
        "  run 0: score 1.000000, pass, tokens 5, cost 0, model calls 1, tool calls 0, steps 48\n",
        "task colour: 0/2 runs passed",
        "pass rate 0.666667 (Wilson 95 % interval 0.299993 to 0.903229, 4 of 6 runs passed)",
        "tasks passing in every run 0.666667; tokens per task: mean 9.000000, median 8.000000",
        "cost per task (micro-units): mean 10.000000, median 0.000000; cost per passing run 15.000000",
        "scoring, apart from the runs: 0 model call(s), 0 token(s), cost 0",
    ] {
        assert!(text.contains(want), "{want}\n{text}");
    }
    // Without `--no-wall` the wall times are shown, and only then.
    assert!(!text.contains("wall"));
    let timed = stdout(&ratio(&["eval", &smoke]));
    assert!(timed.contains("wall time: p50 ") && timed.contains(", wall "));
    // The same suite twice is the same report, and the comparison of a report with itself too.
    let one = eval_json(&[&smoke]);
    assert_eq!(one, eval_json(&[&smoke]));
    let dir = scratch("suite-self");
    let base = dir.join("base.json");
    fs::write(&base, &one).unwrap();
    let args = ["--baseline", &base.to_string_lossy(), &smoke];
    let first = eval_json(&args);
    assert_eq!(first, eval_json(&args));
    // Against itself nothing moved, and no verdict word is printed in either form.
    let human = ratio(&[
        "eval",
        "--no-wall",
        "--baseline",
        &base.to_string_lossy(),
        &smoke,
    ]);
    let human = stdout(&human).to_lowercase();
    assert!(
        human.contains("0 improved, 0 regressed, 3 unchanged"),
        "{human}"
    );
    assert!(human.contains("sign test (exact, two-sided) on 0 discordant task(s): p = 1.000000"));
    assert!(
        human.contains("mean cost, new over baseline: 1.000000 (paired bootstrap 95 % interval")
    );
    for word in [
        "better",
        "worse",
        "significant",
        "faster",
        "slower",
        "verdict",
    ] {
        assert!(!human.contains(word) && !first.contains(word), "{word}");
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_baseline_that_does_not_compare_is_refused_naming_the_field() {
    let smoke = format!("{SUITES}/harness/evals/smoke.json");
    let report = eval_json(&[&smoke]);
    let value = |key: &str| {
        let at = report.find(&format!("\"{key}\":\"")).unwrap() + key.len() + 4;
        report[at..at + report[at..].find('"').unwrap()].to_owned()
    };
    let (task_set, hash) = (value("task_set"), value("scorer_hash"));
    let dir = scratch("suite-refusals");
    let cases = [
        (
            "their task set differs",
            report.replace(&task_set, &"0".repeat(64)),
        ),
        (
            "their scorer function differs",
            report.replace("main.ratio#score", "main.ratio#other"),
        ),
        (
            "their scorer differs",
            report.replace(
                "\"scorer\":\"../../scorer/main.ratio#score\",\"scorer_hash\":\"",
                "\"scorer\":\"self\",\"x\":\"",
            ),
        ),
        (
            "their scorer hash differs",
            report.replace(&hash, &"0".repeat(64)),
        ),
        (
            "their runs differ",
            report.replace("\"runs\":2,", "\"runs\":3,"),
        ),
        (
            "their pass_at differs",
            report.replace("\"pass_at\":1.000000", "\"pass_at\":0.500000"),
        ),
        (
            "their limits differs",
            report.replace("\"steps\":5000000", "\"steps\":4000000"),
        ),
        (
            "their budget differs",
            report.replace("\"cost\":2000000", "\"cost\":1000000"),
        ),
    ];
    for (i, (what, text)) in cases.iter().enumerate() {
        assert_ne!(text, &report, "{what}: the edit changed nothing");
        let path = dir.join(format!("{i}.json"));
        fs::write(&path, text).unwrap();
        let o = ratio(&["eval", "--baseline", &path.to_string_lossy(), &smoke]);
        assert_eq!(o.status.code(), Some(1), "{what}");
        let err = stderr(&o);
        assert!(err.contains(what), "{what}: {err}");
        // The suite's own report still printed before the refusal; no comparison did.
        assert!(!stdout(&o).contains("compared with the baseline"), "{what}");
    }
    // The scorer is pinned by its hash and function: how its path is spelled does not matter.
    let spelled = dir.join("spelled.json");
    fs::write(
        &spelled,
        report.replace("../../scorer/main.ratio#", "../../scorer/./main.ratio#"),
    )
    .unwrap();
    let o = ratio(&["eval", "--baseline", &spelled.to_string_lossy(), &smoke]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    // Not a report at all is a usage error, not a refusal.
    let path = dir.join("junk.json");
    fs::write(&path, "[1, 2]").unwrap();
    let o = ratio(&["eval", "--baseline", &path.to_string_lossy(), &smoke]);
    assert_eq!(o.status.code(), Some(2), "{}", stderr(&o));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn replay_is_strict_and_the_scorer_is_a_separate_package() {
    let harness = format!("{SUITES}/harness");
    let smoke = format!("{harness}/evals/smoke.json");
    let dir = scratch("suite-replay");
    let tapes = dir.join("tapes");
    let tapes_arg = tapes.to_string_lossy().into_owned();
    let o = ratio(&["eval", "--no-wall", "--keep-tapes", &tapes_arg, &smoke]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    // A suite whose task text changed: replay diverges at the first request of that task, which
    // is the point (the change reaches the model); the other tasks replay as recorded.
    let tasks = fs::read_to_string(repo().join(&harness).join("evals/tasks.jsonl"))
        .unwrap()
        .replace("What is 2 + 2?", "What is 2 + 3?");
    fs::write(dir.join("tasks.jsonl"), tasks).unwrap();
    let scorer = repo().join(SUITES).join("scorer/main.ratio");
    let suite = format!(
        "{{ \"suite\": \"smoke\", \"entry\": \"turn\", \"tasks\": \"tasks.jsonl\", \"runs\": 2,\n  \"scorer\": \"{}#score\", \"pass_at\": 1.0,
  \"limits\": {{ \"steps\": 5000000 }}, \"budget\": {{ \"cost\": \"$2.00\", \"tokens\": 400000 }} }}",
        scorer.to_string_lossy().replace('\\', "/")
    );
    let changed = dir.join("changed.json");
    fs::write(&changed, suite).unwrap();
    let report = eval_json(&[
        "--harness",
        &harness,
        "--replay",
        &tapes_arg,
        &changed.to_string_lossy(),
    ]);
    assert!(
        report.contains("\"id\":\"arithmetic\",\"passing\":0")
            && report.contains("\"error\":\"Replay\"")
            && report.contains("\"id\":\"capital\",\"passing\":2"),
        "{report}"
    );
    // Limits or a budget other than those the tape was recorded under: every run is a `Replay`
    // error (the caps are on the tape's header and its frames).
    for (what, from, to) in [
        ("budget", "\"cost\": \"$2.00\"", "\"cost\": \"$1.00\""),
        ("limits", "\"steps\": 5000000", "\"steps\": 4000000"),
    ] {
        let text = fs::read_to_string(&changed).unwrap();
        assert!(text.contains(from), "{what}");
        let other = dir.join(format!("other-{what}.json"));
        fs::write(&other, text.replace(from, to)).unwrap();
        // The original task text, so only the caps differ from the recording.
        fs::write(
            dir.join("tasks.jsonl"),
            fs::read_to_string(repo().join(&harness).join("evals/tasks.jsonl")).unwrap(),
        )
        .unwrap();
        let report = eval_json(&[
            "--harness",
            &harness,
            "--replay",
            &tapes_arg,
            &other.to_string_lossy(),
        ]);
        assert_eq!(
            report.matches("\"error\":\"Replay\"").count(),
            6,
            "{what}: {report}"
        );
        assert!(report.contains("\"pass_rate\":0.000000"), "{what}");
    }
    // A run with no tape is not a pass: the suite does not run.
    let o = ratio(&[
        "eval",
        "--harness",
        &harness,
        "--replay",
        &dir.join("none").to_string_lossy(),
        &smoke,
    ]);
    assert_eq!(o.status.code(), Some(1));
    assert!(stderr(&o).contains("no tape for task"), "{}", stderr(&o));
    // The scorer must not be the package under test.
    let own = format!(
        "{{ \"suite\": \"s\", \"entry\": \"turn\", \"tasks\": \"tasks.jsonl\", \"runs\": 1,\n  \"scorer\": \"{}#turn\", \"pass_at\": 1.0 }}",
        repo()
            .join(&harness)
            .join("main.ratio")
            .to_string_lossy()
            .replace('\\', "/")
    );
    let selfie = dir.join("self.json");
    fs::write(&selfie, own).unwrap();
    let o = ratio(&["eval", "--harness", &harness, &selfie.to_string_lossy()]);
    assert_eq!(o.status.code(), Some(2), "{}", stderr(&o));
    assert!(
        stderr(&o).contains("same source folder as the package under test"),
        "{}",
        stderr(&o)
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_task_file_with_no_task_is_refused_naming_the_file() {
    let harness = format!("{SUITES}/harness");
    let dir = scratch("suite-empty");
    fs::write(
        dir.join("empty.jsonl"),
        "
",
    )
    .unwrap();
    let empty = dir.join("empty.json");
    fs::write(
        &empty,
        "{ \"suite\": \"s\", \"entry\": \"turn\", \"tasks\": \"empty.jsonl\", \"runs\": 1, \"scorer\": \"self\", \"pass_at\": 1.0 }",
    )
    .unwrap();
    let o = ratio(&["eval", "--harness", &harness, &empty.to_string_lossy()]);
    assert_eq!(o.status.code(), Some(1), "{}", stderr(&o));
    assert!(
        stderr(&o).contains("empty.jsonl") && stderr(&o).contains("no tasks"),
        "{}",
        stderr(&o)
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn lint_lists_and_explains_its_rules() {
    let o = ratio(&["lint", "--list"]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    for code in ["W0001", "W0004", "W0010", "W0901", "C0031", "C0039"] {
        assert!(stdout(&o).contains(code), "{code}");
    }
    let o = ratio(&["lint", "--list", "--json"]);
    assert_eq!(o.status.code(), Some(0));
    for line in stdout(&o).lines() {
        assert!(
            line.starts_with("{\"code\":\"") && line.ends_with('}'),
            "{line}"
        );
        assert!(
            field(line, "lint").is_some() && field(line, "kind").is_some(),
            "{line}"
        );
    }
    let o = ratio(&["lint", "--explain", "bool_literal_compare"]);
    assert_eq!(o.status.code(), Some(0));
    assert!(stdout(&o).contains("W0004"));
    let o = ratio(&["lint", "--explain", "W0004"]);
    assert_eq!(o.status.code(), Some(0));
    let o = ratio(&["lint", "--explain", "no_such_lint"]);
    assert_eq!(o.status.code(), Some(2));
    let o = ratio(&["help", "lint"]);
    assert_eq!(o.status.code(), Some(0));
    assert!(stdout(&o).contains("--max-warnings"));
}

#[test]
fn lint_reports_findings_with_levels_and_exit_statuses() {
    let file = "conformance/lint/style/w0006-redundant-else.ratio";
    // `info` by default: printed, exit 0.
    let o = ratio(&["lint", file]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert!(
        stdout(&o).contains("info W0006 [redundant_else]"),
        "{}",
        stdout(&o)
    );
    // A `deny` makes the exit status 1, by name or by code.
    for flag in ["redundant_else", "W0006"] {
        let o = ratio(&["lint", "--deny", flag, file]);
        assert_eq!(o.status.code(), Some(1), "{flag}");
        assert!(stdout(&o).contains("error W0006"), "{}", stdout(&o));
    }
    // `allow` hides it.
    let o = ratio(&["lint", "--allow", "redundant_else", file]);
    assert_eq!(o.status.code(), Some(0));
    assert!(!stdout(&o).contains("W0006"));
    // Warnings within and over `--max-warnings`.
    let file = "conformance/lint/usage/w0013-unused-item.ratio";
    let o = ratio(&["lint", "--max-warnings", "1", file]);
    assert_eq!(o.status.code(), Some(0), "{}", stdout(&o));
    let o = ratio(&["lint", "--max-warnings", "0", file]);
    assert_eq!(o.status.code(), Some(1));
    // JSON: one object per finding and a final summary.
    let o = ratio(&["lint", "--json", file]);
    let text = stdout(&o);
    let last = text.lines().last().unwrap();
    assert!(last.starts_with("{\"summary\":"), "{last}");
    assert!(
        text.lines()
            .next()
            .unwrap()
            .contains("\"lint\":\"unused_item\"")
    );
    // Usage errors.
    for args in [
        &["lint", "--fix", "--std", "x"][..],
        &["lint", "--dry-run", file],
        &["lint", "--deny", "no_such_lint", file],
        &["lint", "--max-warnings", "many", file],
        &["lint"],
    ] {
        let o = ratio(args);
        assert_eq!(o.status.code(), Some(2), "{args:?}: {}", stderr(&o));
    }
}

#[test]
fn lint_says_nothing_more_on_a_package_with_errors() {
    let o = ratio(&["lint", "conformance/lint/config/blocked-by-error.ratio"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(stdout(&o).contains("C0004"), "{}", stdout(&o));
    assert!(!stdout(&o).contains("W0"), "{}", stdout(&o));
}

#[test]
fn lint_configuration_is_read_from_the_package_and_refused_when_bad() {
    let dir = scratch("lint-config");
    fs::write(dir.join("main.ratio"), "fn helper() -> Int {\n  1\n}\n").unwrap();
    fs::write(
        dir.join("ratio-lint.json"),
        "{\"levels\": {\"unused_item\": \"deny\"}}",
    )
    .unwrap();
    let path = dir.to_string_lossy().into_owned();
    let o = ratio(&["lint", &path]);
    assert_eq!(o.status.code(), Some(1), "{}", stdout(&o));
    assert!(stdout(&o).contains("error W0013"));
    // `--no-config` shows the defaults.
    let o = ratio(&["lint", "--no-config", &path]);
    assert_eq!(o.status.code(), Some(0));
    // A bad configuration is a usage error.
    fs::write(
        dir.join("ratio-lint.json"),
        "{\"levels\": {\"nope\": \"deny\"}}",
    )
    .unwrap();
    let o = ratio(&["lint", &path]);
    assert_eq!(o.status.code(), Some(2));
    assert!(stderr(&o).contains("not a lint name"), "{}", stderr(&o));
}

#[test]
fn lint_fix_writes_the_golden_text_and_a_second_run_changes_nothing() {
    let fix_dir = repo().join("conformance/lint/fix");
    for (name, golden) in [
        ("w0003-needless-return", "w0003-needless-return.fixed.ratio"),
        ("w0004-bool-compare", "w0004-bool-compare.fixed.ratio"),
        (
            "w0901-unused-suppression",
            "w0901-unused-suppression.fixed.ratio",
        ),
    ] {
        let dir = scratch(&format!("lint-fix-{name}"));
        let file = dir.join("main.ratio");
        fs::copy(fix_dir.join(format!("{name}.ratio")), &file).unwrap();
        let want = fs::read_to_string(fix_dir.join(golden)).unwrap();
        let path = file.to_string_lossy().into_owned();
        // A dry run prints a diff and writes nothing.
        let before = fs::read_to_string(&file).unwrap();
        let o = ratio(&["lint", "--fix", "--dry-run", &path]);
        assert_eq!(o.status.code(), Some(0), "{name}: {}", stderr(&o));
        assert!(stdout(&o).contains("@@"), "{name}: {}", stdout(&o));
        assert_eq!(fs::read_to_string(&file).unwrap(), before);
        let o = ratio(&["lint", "--fix", &path]);
        assert_eq!(o.status.code(), Some(0), "{name}: {}", stderr(&o));
        assert_eq!(fs::read_to_string(&file).unwrap(), want, "{name}");
        let o = ratio(&["lint", "--fix", &path]);
        assert_eq!(o.status.code(), Some(0));
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            want,
            "{name}: a second run"
        );
        // The package still checks clean.
        let o = ratio(&["check", &path]);
        assert_eq!(o.status.code(), Some(0), "{name}: {}", stdout(&o));
    }
}

#[test]
fn lint_fix_removes_an_unused_import_and_reports_the_summary() {
    let src = repo().join("conformance/lint/fix/w0010-unused-import");
    let dir = scratch("lint-fix-import");
    for f in ["main.ratio", "helper.ratio"] {
        fs::copy(src.join(f), dir.join(f)).unwrap();
    }
    let path = dir.to_string_lossy().into_owned();
    let o = ratio(&["lint", "--fix", "--json", &path]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let text = stdout(&o);
    let last = text.lines().last().unwrap();
    assert!(last.contains("\"fixed\":1"), "{last}");

    let want =
        fs::read_to_string(repo().join("conformance/lint/fix/w0010-unused-import.fixed.ratio"))
            .unwrap();
    assert_eq!(fs::read_to_string(dir.join("main.ratio")).unwrap(), want);
}

#[test]
fn lint_fix_runs_until_no_fix_applies() {
    // Each pair overlaps, so one run must apply the second fix in a later round.
    for (name, text, want) in [
        (
            "return-compare",
            "pub fn f(x: Bool) -> Bool {\n  return x == true\n}\n",
            "pub fn f(x: Bool) -> Bool {\n  x\n}\n",
        ),
        (
            "allow-two",
            "@allow(unused_item, needless_return)\npub fn f() -> Int {\n  1\n}\n",
            "pub fn f() -> Int {\n  1\n}\n",
        ),
    ] {
        let dir = scratch(&format!("lint-fix-rounds-{name}"));
        let file = dir.join("main.ratio");
        fs::write(&file, text).unwrap();
        let path = file.to_string_lossy().into_owned();
        // `--json --dry-run` keeps standard output to JSON lines; the diff goes to stderr.
        let o = ratio(&["lint", "--fix", "--dry-run", "--json", &path]);
        assert_eq!(o.status.code(), Some(0), "{name}: {}", stderr(&o));
        assert!(stderr(&o).contains("@@"), "{name}: {}", stderr(&o));
        for line in stdout(&o).lines() {
            assert!(
                line.starts_with('{') && line.ends_with('}'),
                "{name}: {line}"
            );
        }
        assert_eq!(fs::read_to_string(&file).unwrap(), text);
        let o = ratio(&["lint", "--fix", &path]);
        assert_eq!(o.status.code(), Some(0), "{name}: {}", stderr(&o));
        assert_eq!(fs::read_to_string(&file).unwrap(), want, "{name}");
        assert!(
            !dir.join(".main.ratio.lintfix").exists(),
            "{name}: a temp file was left"
        );
    }
}

#[test]
fn lint_fix_lists_the_files_whose_hash_changed() {
    // Removing an `@allow` argument changes the package's IR hash.
    let dir = scratch("lint-fix-hash");
    let file = dir.join("main.ratio");
    fs::copy(
        repo().join("conformance/lint/fix/w0901-unused-suppression.ratio"),
        &file,
    )
    .unwrap();
    let path = file.to_string_lossy().into_owned();
    let o = ratio(&["lint", "--fix", "--json", &path]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let text = stdout(&o);
    let last = text.lines().last().unwrap();
    assert!(last.contains("\"fixed\":1"), "{last}");
    assert!(
        !last.contains("\"hash_changed\":[]") && last.contains("main.ratio"),
        "{last}"
    );
}

#[test]
fn lint_fix_says_when_the_rounds_run_out() {
    // Ten nested `== true`: each round removes one, so one run of 8 rounds leaves two.
    let mut expr = "x == true".to_owned();
    for _ in 1..10 {
        expr = format!("({expr}) == true");
    }
    let dir = scratch("lint-fix-rounds-limit");
    let file = dir.join("main.ratio");
    let text = format!("pub fn f(x: Bool) -> Bool {{\n  {expr}\n}}\n");
    fs::write(&file, text).unwrap();
    let path = file.to_string_lossy().into_owned();
    let o = ratio(&["lint", "--fix", &path]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert!(stderr(&o).contains("not a fixed point"), "{}", stderr(&o));
    assert!(fs::read_to_string(&file).unwrap().contains("== true"));
    // A second run finishes the work and says nothing about the limit.
    let o = ratio(&["lint", "--fix", &path]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert!(!stderr(&o).contains("not a fixed point"), "{}", stderr(&o));
    assert!(!fs::read_to_string(&file).unwrap().contains("== true"));
}

#[test]
fn doc_prints_the_lite_reference_within_two_thousand_tokens() {
    let o = ratio(&["doc", "--dialect", "lite"]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let reference = stdout(&o);
    assert!(
        reference.contains("fn loop(conv: Conversation"),
        "{reference}"
    );
    assert!(reference.contains("fn read_file("));
    assert!(!reference.contains("write_file") && !reference.contains("spawn"));
    assert!(
        reference.len().div_ceil(4) <= 2000,
        "{} tokens",
        reference.len().div_ceil(4)
    );
    // The same text the library generates, so the command adds nothing by hand.
    assert_eq!(reference, ratio::checker::dialect::lite_reference());
}

#[test]
fn doc_refuses_anything_but_the_lite_dialect() {
    for args in [
        &["doc"][..],
        &["doc", "--dialect", "full"],
        &["doc", "--dialect"],
    ] {
        let o = ratio(args);
        assert_eq!(o.status.code(), Some(2), "{args:?}");
        assert_eq!(stdout(&o), "");
    }
    let o = ratio(&["check", "conformance/dialect/err-lite-trust.ratio"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(stdout(&o).contains("error C0065: `trust` is not in the Lite dialect"));
}

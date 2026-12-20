//! A Lite file's frames hold at most the four read tools (chapter 02, "Dialects"; R-HL/S10A).
//! The engine intersects the tool set of every frame of a file written in the Lite dialect (a
//! harness, an entry or a `with` block) with the read tools, so a set the frame inherits, is
//! passed or imports cannot offer more. Each case runs the same files with the `dialect: lite`
//! field removed to show the clamp is what narrows the set.

mod support;

use std::collections::BTreeSet;

use ratio_eval::to_json_text;

const READ: [&str; 4] = ["glob", "grep", "list_dir", "read_file"];

const MAIN: &str = r#"// expect: check-ok
import "lite.ratio" as lite
import "lib.ratio" as lib

fn inherited() -> [Str] { lite.probe() }
fn passed() -> [Str] { lite.open(["*"]) }
fn from_const() -> [Str] { lite.open(lib.ALL) }
fn from_call() -> [Str] { lite.open(lib.tools()) }
fn in_block() -> [Str] { lite.within(["*"]) }
"#;

const LITE: &str = r#"meta { name: "lite", version: "1.0.0", description: "Lite frames", dialect: lite }
import "seen.ratio" as seen

pub harness probe() -> [Str] { seen.held() }

pub fn open(ts: ToolSet) -> [Str] { probe() with { tools: ts } }

pub fn within(ts: ToolSet) -> [Str] { with { tools: ts } { seen.held() } }
"#;

const SEEN: &str = "pub fn held() -> [Str] { meta.permissions().tools }\n";

const LIB: &str = r#"pub const ALL: ToolSet = [read_file, run_command, "mcp__*"]

pub fn tools() -> ToolSet { [grep, write_file] }
"#;

/// The program with the Lite field kept or removed.
fn program(lite: bool) -> std::sync::Arc<ratio_eval::Prepared> {
    let lite_source = if lite {
        LITE.to_owned()
    } else {
        LITE.replace(", dialect: lite", "")
    };
    let program = support::program_of(&[
        ("main.ratio", MAIN),
        ("lite.ratio", &lite_source),
        ("seen.ratio", SEEN),
        ("lib.ratio", LIB),
    ]);
    ratio_eval::prepare(&program).unwrap()
}

fn names(text: &str) -> BTreeSet<String> {
    text.trim_matches(|c| c == '[' || c == ']')
        .split(',')
        .map(|s| s.trim().trim_matches('"').to_owned())
        .filter(|s| !s.is_empty())
        .collect()
}

/// The tool names the frame of `entry` (a function of `main.ratio`) holds.
fn held(entry: &str, lite: bool) -> BTreeSet<String> {
    let p = program(lite);
    let v = support::value(&p, entry, Vec::new());
    names(&to_json_text(&p, &v))
}

fn read_tools() -> BTreeSet<String> {
    READ.iter().map(|s| (*s).to_owned()).collect()
}

#[test]
fn the_engines_read_tools_are_the_checkers() {
    assert_eq!(
        ratio_eval::frame::LITE_TOOLS.to_vec(),
        ratio_check::dialect::LITE_TOOLS.to_vec()
    );
}

#[test]
fn a_lite_frame_with_no_tools_written_holds_only_the_read_tools() {
    assert_eq!(held("inherited", true), read_tools());
    // Without the field the harness inherits the caller's whole set.
    assert!(!held("inherited", false).is_subset(&read_tools()));
}

#[test]
fn a_tool_set_passed_to_a_lite_frame_is_cut_to_the_read_tools() {
    assert_eq!(held("passed", true), read_tools());
    assert!(!held("passed", false).is_subset(&read_tools()));
}

#[test]
fn a_tool_set_from_a_full_module_is_cut_to_the_read_tools() {
    let from_const = held("from_const", true);
    assert_eq!(from_const, BTreeSet::from(["read_file".to_owned()]));
    let from_call = held("from_call", true);
    assert_eq!(from_call, BTreeSet::from(["grep".to_owned()]));
    // Without the field the same sets reach the frame.
    assert!(held("from_const", false).contains("run_command"));
    assert!(held("from_call", false).contains("write_file"));
}

#[test]
fn a_lite_block_frame_is_cut_to_the_read_tools() {
    assert_eq!(held("in_block", true), read_tools());
    assert!(!held("in_block", false).is_subset(&read_tools()));
}

#[test]
fn a_lite_entry_frame_is_cut_to_the_read_tools() {
    // The harness is the evaluation's entry (an `Entry` frame opened from the session's scope,
    // which holds every tool), not a call from another harness.
    for (lite, narrow) in [(true, true), (false, false)] {
        let p = program(lite);
        let entry = p.find("lite.ratio", "probe").unwrap();
        let eval = ratio_eval::evaluate(
            std::sync::Arc::clone(&p),
            entry,
            Vec::new(),
            ratio_eval::Limits::default(),
            ratio_eval::CancelToken::new(),
        )
        .unwrap();
        let finished = ratio_eval::block_on(eval);
        let ratio_eval::Outcome::Returned(v) = &finished.outcome else {
            panic!("the entry did not return");
        };
        let held = names(&to_json_text(&p, v));
        assert_eq!(held.is_subset(&read_tools()), narrow, "{held:?}");
        if narrow {
            assert_eq!(held, read_tools());
        }
    }
}

//! A Lite file's frames hold at most the four read tools (chapter 02, "Dialects"; R-HL/S10A).
//! The engine intersects the tool set of every frame of a file written in the Lite dialect (a
//! harness, an entry or a `with` block) with the read tools, so a set the frame inherits, is
//! passed or imports cannot offer more. Each case runs the same files with the `dialect: lite`
//! field removed to show the clamp is what narrows the set.

mod support;

use std::collections::BTreeSet;

use ratio_eval::to_json_text;
use support::normal;

const READ: [&str; 4] = ["glob", "grep", "list_dir", "read_file"];

const MAIN: &str = r#"// expect: check-ok
import "lite.ratio" as lite
import "lib.ratio" as lib

fn inherited() -> [Str] { lite.probe() }
fn passed() -> [Str] { lite.open(["*"]) }
fn from_const() -> [Str] { lite.open(lib.ALL) }
fn from_call() -> [Str] { lite.open(lib.tools()) }
"#;

const LITE: &str = r#"meta { name: "lite", version: "1.0.0", description: "Lite frames", dialect: lite }
import "seen.ratio" as seen

pub harness probe() -> [Str] { seen.held() }

pub fn open(ts: ToolSet) -> [Str] { probe() with { tools: ts } }
"#;

const SEEN: &str = "pub fn held() -> [Str] { meta.permissions().tools }\n";

const LIB: &str = r#"pub const ALL: ToolSet = [read_file, run_command, "mcp__*"]

pub fn tools() -> ToolSet { [grep, write_file] }
"#;

/// The tool names the frame of `entry` holds, with the Lite field kept or removed.
fn held(entry: &str, lite: bool) -> BTreeSet<String> {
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
    let p = ratio_eval::prepare(&program).unwrap();
    let v = support::value(&p, entry, Vec::new());
    let text = normal(&to_json_text(&p, &v));
    let names = text
        .trim_matches(|c| c == '[' || c == ']')
        .split(',')
        .map(|s| s.trim().trim_matches('"').to_owned())
        .filter(|s| !s.is_empty())
        .collect();
    names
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

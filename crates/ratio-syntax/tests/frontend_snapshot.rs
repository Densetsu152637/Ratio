//! The reader, parser, printer and dump over every conformance source (and over truncated
//! prefixes of each, which exercise error recovery), against a snapshot: tokens, diagnostics
//! (code, position, message, order), the span-carrying tree, the dump and the printed form.
//!
//! The conformance corpora pin each diagnostic's code and position and the span-free dump;
//! this also pins the spans, the message text, the order, and the formatter's output, which a
//! restructuring of the reader or parser must not change. Long outputs are kept as 64-bit
//! FNV-1a hashes. `RATIO_BLESS=1` rewrites the snapshot (only for a deliberate change,
//! reviewed with its diff).

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use ratio_syntax::{LexOptions, dump, lex_with, parse_with, print};

fn files(dir: &Path, out: &mut Vec<PathBuf>) {
    let mut found: Vec<PathBuf> = fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .flatten()
        .map(|e| e.path())
        .collect();
    found.sort();
    for path in found {
        if path.is_dir() {
            files(&path, out);
        } else if path.extension().is_some_and(|e| e == "ratio") {
            out.push(path);
        }
    }
}

fn fnv(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// One source's record: diagnostics in full, everything else as hashes.
fn record(text: &mut String, label: &str, source: &str) {
    let options = LexOptions::default();
    let lexed = lex_with(source, &options);
    let parsed = parse_with(source, &options);
    let _ = writeln!(
        text,
        "{label} tokens={:016x} tree={:016x} dump={:016x} print={:016x}",
        fnv(&format!("{:?}", lexed.tokens)),
        fnv(&format!("{:?}", parsed.module)),
        fnv(&dump(&parsed.module)),
        fnv(&print(&parsed.module)),
    );
    for d in &lexed.diagnostics {
        let _ = writeln!(
            text,
            "  lex {} {:?} {}",
            d.code,
            d.span,
            d.message.replace('\n', "\\n")
        );
    }
    for d in &parsed.diagnostics {
        let _ = writeln!(
            text,
            "  parse {} {:?} {}",
            d.code,
            d.span,
            d.message.replace('\n', "\\n")
        );
    }
}

#[test]
fn the_front_end_is_unchanged_on_every_conformance_source() {
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../conformance");
    let mut all = Vec::new();
    files(&base, &mut all);
    assert!(all.len() > 100, "only {} sources", all.len());
    let mut text = String::new();
    for path in &all {
        let Ok(source) = fs::read_to_string(path) else {
            continue;
        };
        let rel = path
            .strip_prefix(&base)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        record(&mut text, &rel, &source);
        // Prefixes cut at a third and two thirds, at a character boundary.
        for (n, d) in [(1usize, 3usize), (2, 3)] {
            let mut cut = source.len() * n / d;
            while !source.is_char_boundary(cut) {
                cut -= 1;
            }
            record(&mut text, &format!("{rel}@{n}/{d}"), &source[..cut]);
        }
    }
    let snapshot = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/frontend_snapshot.txt");
    if std::env::var_os("RATIO_BLESS").is_some() {
        fs::write(&snapshot, &text).unwrap();
        return;
    }
    let want = fs::read_to_string(&snapshot)
        .unwrap_or_default()
        .replace("\r\n", "\n");
    if want != text
        && let Some(dir) = std::env::var_os("RATIO_SNAPSHOT_DIR").filter(|dir| !dir.is_empty())
    {
        let candidate = Path::new(&dir).join("frontend_snapshot.txt");
        if let Err(err) = fs::write(candidate, &text) {
            eprintln!("could not save frontend snapshot candidate: {err}");
        }
        panic!("the frontend snapshot differs from the checked-in baseline");
    }
    assert!(
        want == text,
        "the front end's output changed (see the diff of the snapshot)"
    );
}

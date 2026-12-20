//! Closure hashes (chapter 07, "Authored harnesses", writing step 3; stage 21).
//!
//! A package's **closure** is the package and every package its modules import, transitively
//! (the import closure: other authored packages of its area and the `std` packages it
//! imports). Its **closure hash** is `sha256` over a canonical text that names, one line each,
//! sorted by package name:
//!
//! ```text
//! ratio-closure 1
//! ratio-ir 2
//! stdlib 1
//! builtins <sha256 of the checker's built-in tables and prelude>
//! authored-rules 1
//! framing <sha256 of the framing rules>
//! root "<the package>"
//! package "<name>" "<meta version>" <IR hash>      (one per package of the closure)
//! ```
//!
//! Each package's IR hash already covers its whole canonical IR: every item, expression and
//! type it declares or uses, and the digests of the built-in prompt texts it uses
//! ([`crate::canon`]); the closure adds the versions, the built-in tables' digest (every
//! built-in's name, signature and attributes, and the prelude's types, which decide how the
//! package checks), the authored rules' version, the framing digest (whether or not a
//! package of the closure frames anything) and the format's own versions. So any change in
//! the closure (a file of an imported package, a prompt text, the framing rules, the IR
//! version) changes the hash, and nothing outside it does: packages the load holds for other
//! importers, load order, paths on disk and the platform do not enter it. Imperium keys
//! caller-tier approvals on it (chapter 07, "Caller-tier approval").

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use ratio_names::{Loaded, version_of};

use crate::canon::quote;
use crate::ir::Program;
use crate::{IR_VERSION, STDLIB_VERSION};

/// The version of the closure text's format (its first line).
pub const CLOSURE_VERSION: u32 = 1;

/// The canonical closure text of package `package` (an index into [`Program::packages`]),
/// whose hash is [`crate::Package::closure_hash`]; `None` when `package` is out of range or
/// `loaded` is not the load `program` was lowered from.
#[must_use]
pub fn closure_text(program: &Program, loaded: &Loaded, package: usize) -> Option<String> {
    if loaded.modules.len() != program.modules.len() {
        return None;
    }
    let index: BTreeMap<&str, usize> = program
        .packages
        .iter()
        .enumerate()
        .map(|(i, p)| (p.name.as_str(), i))
        .collect();
    let root = program.packages.get(package)?;
    let seen = reachable_modules(root, loaded)?;
    let members = seen
        .iter()
        .map(|m| Some(*index.get(program.modules.get(*m)?.package.as_str())?))
        .collect::<Option<BTreeSet<usize>>>()?;
    let mut out = closure_header(&root.name);
    let mut lines: Vec<(String, String)> = members
        .into_iter()
        .map(|p| package_line(&program.packages[p], loaded))
        .collect();
    lines.sort();
    out.extend(lines.into_iter().map(|(_, line)| line + "\n"));
    Some(out)
}

/// Every module the package's modules reach through imports; `None` when an import names a
/// module `loaded` does not hold.
fn reachable_modules(root: &crate::ir::Package, loaded: &Loaded) -> Option<BTreeSet<usize>> {
    let mut seen: BTreeSet<usize> = BTreeSet::new();
    let mut work: Vec<usize> = root.modules.iter().map(|&m| m as usize).collect();
    while let Some(m) = work.pop() {
        if !seen.insert(m) {
            continue;
        }
        work.extend(loaded.modules.get(m)?.imports.values().map(|t| t.0));
    }
    Some(seen)
}

/// The closure text's first lines: its version, the versions and digests it depends on, and
/// the root package.
fn closure_header(root: &str) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "ratio-closure {CLOSURE_VERSION}");
    let _ = writeln!(out, "ratio-ir {IR_VERSION}");
    let _ = writeln!(out, "stdlib {STDLIB_VERSION}");
    let builtins = ratio_check::hex(&ratio_check::builtins_digest());
    let _ = writeln!(out, "builtins {builtins}");
    let rules = ratio_check::AUTHORED_RULES_VERSION;
    let _ = writeln!(out, "authored-rules {rules}");
    let framing = ratio_check::hex(&crate::prompts::framing_digest());
    let _ = writeln!(out, "framing {framing}");
    let _ = writeln!(out, "root {}", quote(root));
    out
}

/// A member package's line, with its name to sort by.
fn package_line(package: &crate::ir::Package, loaded: &Loaded) -> (String, String) {
    // The package's entry module is its first in load order: the one its `meta` is in.
    let version = package
        .modules
        .first()
        .and_then(|&m| loaded.modules.get(m as usize))
        .and_then(|m| version_of(&m.ast))
        .map(|v| v.to_string())
        .unwrap_or_default();
    (
        package.name.clone(),
        format!(
            "package {} {} {}",
            quote(&package.name),
            quote(&version),
            ratio_check::hex(&package.hash)
        ),
    )
}

/// Sets every package's closure hash (after the IR hashes are computed); `None` when a
/// closure cannot be written (never for the load the program was lowered from), so no
/// package is ever left with a placeholder hash.
pub(crate) fn finish(program: &mut Program, loaded: &Loaded) -> Option<()> {
    let hashes = (0..program.packages.len())
        .map(|p| closure_text(program, loaded, p).map(|text| ratio_check::sha256(text.as_bytes())))
        .collect::<Option<Vec<_>>>()?;
    for (package, hash) in program.packages.iter_mut().zip(hashes) {
        package.closure_hash = hash;
    }
    Some(())
}

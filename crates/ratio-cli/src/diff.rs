//! Static review output for checked package versions and validated tuning overlays.

use std::fs::{File, metadata};
use std::io::{self, Read as _, Write as _};

use ratio::behavioral_diff::{
    BehavioralDiff, GroupKind, UncoveredPart, UntrustedText, Version, behavioral_diff, overlay_diff,
};
use ratio::checker::HarnessCheck;
use ratio::ir::Program;
use ratio::overlay::{MAX_OVERLAY_BYTES, Overlay};

use crate::{CLEAN, ERRORS, USAGE, check, render, say};

pub const DIFF_TEXT: &str = "\
Usage: ratio diff <base> <candidate>
       ratio diff <base> --overlay <overlay.json>

Compare checked Ratio packages with the same name, or compare a package with an
overlay pinned to its compiled closure. Each package path names a .ratio file
or package directory as in ratio check. Paths beginning with '-' can be given
with a relative or absolute directory prefix.

Writes one JSON report with all six review groups in order, any tuning changes and
the changed parts that no group shows.
An empty report and a report containing changes both exit 0. A comparison that
cannot be made exits 1. Invalid usage or an unreadable input path exits 2.
";

pub fn command(args: &[String]) -> u8 {
    let report = match args {
        [help] if help == "-h" || help == "--help" => {
            say(DIFF_TEXT);
            return CLEAN;
        }
        [base, candidate] if is_path(base) && is_path(candidate) => compare(base, candidate),
        [base, flag, path] if is_path(base) && flag == "--overlay" && is_path(path) => {
            compare_overlay(base, path)
        }
        _ => {
            eprint!("{DIFF_TEXT}");
            return USAGE;
        }
    };
    let report = match report {
        Ok(report) => report,
        Err(status) => return status,
    };
    let mut out = io::stdout().lock();
    if writeln!(out, "{}", json(&report))
        .and_then(|()| out.flush())
        .is_err()
    {
        return problem(USAGE, "stdout", "could not write the report");
    }
    CLEAN
}

fn is_path(arg: &str) -> bool {
    !arg.is_empty() && !arg.starts_with('-')
}

fn compare(base: &str, candidate: &str) -> Result<BehavioralDiff, u8> {
    let before = CheckedVersion::load(base)?;
    let after = CheckedVersion::load(candidate)?;
    if before.program.packages[before.package].name != after.program.packages[after.package].name {
        return Err(problem(
            ERRORS,
            candidate,
            "package name differs from the base",
        ));
    }
    behavioral_diff(before.version(), after.version())
        .ok_or_else(|| problem(ERRORS, candidate, "could not inspect the checked packages"))
}

fn compare_overlay(base: &str, path: &str) -> Result<BehavioralDiff, u8> {
    let base = CheckedVersion::load(base)?;
    let document = read_overlay(path).map_err(|error| problem(USAGE, path, &error.to_string()))?;
    if document.len() > MAX_OVERLAY_BYTES {
        return Err(problem(ERRORS, path, "overlay exceeds its size limit"));
    }
    let document = std::str::from_utf8(&document)
        .map_err(|error| problem(ERRORS, path, &error.to_string()))?;
    let overlay = Overlay::load(&base.program, document)
        .map_err(|error| problem(ERRORS, path, &format!("invalid overlay ({error:?})")))?;
    overlay_diff(base.version(), &overlay).ok_or_else(|| {
        problem(
            ERRORS,
            path,
            "could not compare the overlay with the base package",
        )
    })
}

fn read_overlay(path: &str) -> io::Result<Vec<u8>> {
    if !metadata(path)?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected a regular file",
        ));
    }
    let file = File::open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected a regular file",
        ));
    }
    let mut document = Vec::new();
    file.take((MAX_OVERLAY_BYTES + 1) as u64)
        .read_to_end(&mut document)?;
    Ok(document)
}

struct CheckedVersion {
    program: Program,
    package: usize,
    summary: HarnessCheck,
}

impl CheckedVersion {
    fn load(path: &str) -> Result<Self, u8> {
        let target =
            check::target(path).map_err(|error| problem(USAGE, &error.path, &error.reason))?;
        let loaded = check::load(&target, false)
            .ok_or_else(|| problem(USAGE, path, "could not register the package"))?;
        let mut checked = ratio::check(&loaded);
        let summary = checked.harness_check(&loaded);
        if !summary.clean {
            return Err(problem(
                ERRORS,
                path,
                "package failed checking; see ratio check",
            ));
        }
        let name = loaded
            .entry
            .and_then(|entry| loaded.module(entry))
            .ok_or_else(|| problem(ERRORS, path, "missing entry module"))?
            .package
            .to_string();
        let program = ratio::lower(&loaded, &checked)
            .map_err(|error| problem(ERRORS, path, &error.to_string()))?;
        let package = program
            .packages
            .iter()
            .position(|package| package.name == name)
            .ok_or_else(|| problem(ERRORS, path, "missing lowered entry package"))?;
        Ok(Self {
            program,
            package,
            summary,
        })
    }

    fn version(&self) -> Version<'_> {
        Version {
            program: &self.program,
            package: self.package,
            summary: &self.summary,
        }
    }
}

fn problem(status: u8, path: &str, reason: &str) -> u8 {
    eprintln!(
        "ratio diff: {}: {}",
        render::clean(path),
        render::clean(reason)
    );
    status
}

fn json(report: &BehavioralDiff) -> String {
    let groups = report.groups.iter().map(|group| {
        let kind = match group.kind {
            GroupKind::InstructionText => "instruction_text",
            GroupKind::Effects => "effects",
            GroupKind::Tools => "tools",
            GroupKind::Prompts => "prompts",
            GroupKind::Budgets => "budgets",
            GroupKind::ProtectedRegions => "protected_regions",
        };
        let removed = group.removed.iter().map(text_json).collect::<Vec<_>>().join(",");
        let added = group.added.iter().map(text_json).collect::<Vec<_>>().join(",");
        format!(
            "{{\"kind\":\"{kind}\",\"flagged\":{},\"removed\":[{removed}],\"added\":[{added}]}}",
            group.kind.flagged(),
        )
    }).collect::<Vec<_>>().join(",");
    let tuning = report
        .tuning
        .iter()
        .map(|change| {
            format!(
                "{{\"name\":{},\"before\":{},\"after\":{}}}",
                text_json(&change.name),
                text_json(&change.before),
                text_json(&change.after),
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    let lite_removed = report
        .lite_removed
        .iter()
        .map(text_json)
        .collect::<Vec<_>>()
        .join(",");
    let uncovered = report
        .uncovered
        .iter()
        .map(|part| {
            let kind = match &part.part {
                UncoveredPart::Configuration(field) => {
                    format!("\"configuration\",\"field\":{}", render::string(field))
                }
                UncoveredPart::Definition => "\"definition\"".to_owned(),
                UncoveredPart::Dependency => "\"dependency\"".to_owned(),
                _ => "\"other\"".to_owned(),
            };
            format!("{{\"item\":{},\"part\":{kind}}}", text_json(&part.item))
        })
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "{{\"groups\":[{groups}],\"tuning\":[{tuning}],\"uncovered\":[{uncovered}],\"lite_removed\":[{lite_removed}],\"empty\":{},\"protected_regions_touched\":{}}}",
        report.is_empty(),
        report.protected_regions_touched(),
    )
}

fn text_json(value: &UntrustedText) -> String {
    format!(
        "{{\"untrusted\":{},\"text\":{}}}",
        value.untrusted,
        render::string(&value.text),
    )
}

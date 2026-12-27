//! Fixtures and goldens for `ratio test` (slice T): where they are, and the confinement every
//! read and write goes through.
//!
//! A package whose entry is `<dir>/main.ratio` keeps them in `<dir>/fixtures/<name>.json` and
//! `<dir>/golden/<name>.txt`; a one-file package `<stem>.ratio` beside it, in
//! `<stem>.fixtures/` and `<stem>.golden/`. An embedded `std` package has the read-only copies
//! the library was built with, and its goldens cannot be updated.
//!
//! **Confinement.** A name matches `[a-z0-9][a-z0-9_.-]{0,63}`, holds no `..` and does not end
//! in `.`; a name whose stem is a Windows device name (`con`, `prn`, `aux`, `nul`, `com1` to
//! `com9`, `lpt1` to `lpt9`) is refused on every platform. Every component from the package
//! folder down (the folder, `fixtures/` or `golden/`, the file) is checked with metadata that
//! does not follow links: a symbolic link, a junction or any other reparse point is refused. A
//! golden is written to a new file created exclusively in the golden folder (`create_new`, which
//! never follows a link, and on Windows opening a reparse point itself), then renamed over the
//! target, so a link at the target is replaced, never written through.

use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::host::HostError;

/// The largest fixture read, in bytes.
pub const MAX_FIXTURE_BYTES: u64 = 16 * 1024 * 1024;

/// The largest golden file read, in bytes (a golden is compared with a value of at most
/// [`crate::MAX_STR_BYTES`]).
const MAX_GOLDEN_BYTES: u64 = crate::value::MAX_STR_BYTES as u64 + 1;

/// Where a package's fixtures and goldens are.
#[derive(Clone, Debug, Default)]
pub enum TestFiles {
    /// None: every fixture is `NotFound`, every golden is missing, and `--update-golden` is
    /// refused.
    #[default]
    None,
    /// On disk, under a package folder.
    Disk {
        /// The folder the package is in: `<dir>` of `<dir>/main.ratio`, or the folder holding a
        /// one-file package.
        base: PathBuf,
        /// `fixtures`, or `<stem>.fixtures`.
        fixtures: String,
        /// `golden`, or `<stem>.golden`.
        golden: String,
    },
    /// An embedded `std` package's read-only copies: `(name, text)` of each
    /// `fixtures/<name>.json` and `golden/<name>.txt`.
    Embedded {
        fixtures: Vec<(String, String)>,
        goldens: Vec<(String, String)>,
    },
}

impl TestFiles {
    /// A folder package, `<dir>/main.ratio`.
    #[must_use]
    pub fn folder(dir: &Path) -> TestFiles {
        TestFiles::Disk {
            base: dir.to_path_buf(),
            fixtures: "fixtures".to_owned(),
            golden: "golden".to_owned(),
        }
    }

    /// A one-file package `<dir>/<stem>.ratio`.
    #[must_use]
    pub fn one_file(dir: &Path, stem: &str) -> TestFiles {
        TestFiles::Disk {
            base: dir.to_path_buf(),
            fixtures: format!("{stem}.fixtures"),
            golden: format!("{stem}.golden"),
        }
    }
}

fn invalid(message: impl Into<String>) -> HostError {
    HostError::Invalid {
        message: message.into(),
    }
}

/// Whether `name` may name a fixture or a golden (see the module documentation).
#[must_use]
pub fn valid_name(name: &str) -> bool {
    let b = name.as_bytes();
    let first_ok = b
        .first()
        .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
    let rest_ok = b
        .iter()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'.' | b'-'));
    let stem = name.split('.').next().unwrap_or("");
    let reserved = matches!(stem, "con" | "prn" | "aux" | "nul")
        || ((stem.starts_with("com") || stem.starts_with("lpt"))
            && stem.len() == 4
            && matches!(stem.as_bytes()[3], b'1'..=b'9'));
    first_ok
        && rest_ok
        && b.len() <= 64
        && !name.contains("..")
        && !name.ends_with('.')
        && !reserved
}

fn check_name(name: &str) -> Result<(), HostError> {
    if valid_name(name) {
        Ok(())
    } else {
        Err(invalid(format!(
            "`{name}` cannot name a fixture or a golden: use 1 to 64 of `a-z`, `0-9`, `_`, `.` and `-`, starting with a letter or digit, without `..`, a final `.` or a device name"
        )))
    }
}

#[cfg(windows)]
fn is_link(meta: &Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    /// `FILE_ATTRIBUTE_REPARSE_POINT`: symbolic links, junctions, mount points and every other
    /// reparse point.
    const REPARSE_POINT: u32 = 0x400;
    meta.file_type().is_symlink() || meta.file_attributes() & REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn is_link(meta: &Metadata) -> bool {
    meta.file_type().is_symlink()
}

/// The metadata of `path`, not following it; `Ok(None)` when it does not exist.
fn component(path: &Path) -> Result<Option<Metadata>, HostError> {
    match fs::symlink_metadata(path) {
        Ok(m) if is_link(&m) => Err(invalid(format!(
            "`{}` is a link, which tests may not follow",
            path.display()
        ))),
        Ok(m) => Ok(Some(m)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(invalid(format!("`{}` cannot be read: {e}", path.display()))),
    }
}

/// A folder component: it must be a folder, not a link; `Ok(false)` when it does not exist.
fn folder(path: &Path) -> Result<bool, HostError> {
    match component(path)? {
        None => Ok(false),
        Some(m) if m.is_dir() => Ok(true),
        Some(_) => Err(invalid(format!("`{}` is not a folder", path.display()))),
    }
}

#[cfg(windows)]
fn open_read(path: &Path) -> std::io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    /// `FILE_FLAG_OPEN_REPARSE_POINT`: open a reparse point itself, never its target.
    const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    OpenOptions::new()
        .read(true)
        .custom_flags(OPEN_REPARSE_POINT)
        .open(path)
}

/// `O_NOFOLLOW`, whose value differs by platform (the standard library does not name it):
/// an open of a symbolic link fails instead of following it.
#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "netbsd",
    target_os = "openbsd",
    target_os = "dragonfly"
))]
const O_NOFOLLOW: i32 = 0x100;
#[cfg(all(
    any(target_os = "linux", target_os = "android"),
    any(
        target_arch = "aarch64",
        target_arch = "arm",
        target_arch = "powerpc",
        target_arch = "powerpc64"
    )
))]
const O_NOFOLLOW: i32 = 0o100_000;
#[cfg(all(
    any(target_os = "linux", target_os = "android"),
    not(any(
        target_arch = "aarch64",
        target_arch = "arm",
        target_arch = "powerpc",
        target_arch = "powerpc64"
    ))
))]
const O_NOFOLLOW: i32 = 0o400_000;
#[cfg(any(target_os = "illumos", target_os = "solaris"))]
const O_NOFOLLOW: i32 = 0x20000;
/// Another Unix: no flag; the walk's checks and the handle's recheck still refuse a link.
#[cfg(all(
    unix,
    not(any(
        target_os = "illumos",
        target_os = "solaris",
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "netbsd",
        target_os = "openbsd",
        target_os = "dragonfly",
        target_os = "linux",
        target_os = "android"
    ))
))]
const O_NOFOLLOW: i32 = 0;

#[cfg(unix)]
fn open_read(path: &Path) -> std::io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    OpenOptions::new()
        .read(true)
        .custom_flags(O_NOFOLLOW)
        .open(path)
}

#[cfg(not(any(unix, windows)))]
fn open_read(path: &Path) -> std::io::Result<File> {
    OpenOptions::new().read(true).open(path)
}

/// Whether the opened file has another name (a hard link), which would let a fixture be a
/// file outside the package. Unix only: the standard library cannot count links on Windows,
/// where the walk refuses every reparse point instead.
#[cfg(unix)]
fn hard_linked(meta: &Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    meta.nlink() > 1
}

#[cfg(not(unix))]
fn hard_linked(_: &Metadata) -> bool {
    false
}

#[cfg(windows)]
fn create_exclusive(path: &Path) -> std::io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .custom_flags(OPEN_REPARSE_POINT)
        .open(path)
}

/// `O_CREAT | O_EXCL | O_NOFOLLOW`: fails on any existing entry, a link included, and never
/// follows one.
#[cfg(unix)]
fn create_exclusive(path: &Path) -> std::io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .custom_flags(O_NOFOLLOW)
        .open(path)
}

#[cfg(not(any(unix, windows)))]
fn create_exclusive(path: &Path) -> std::io::Result<File> {
    OpenOptions::new().write(true).create_new(true).open(path)
}

/// Reads the file at `path` (whose components were checked), at most `max` bytes: `Ok(None)`
/// when it does not exist.
fn read_file(path: &Path, max: u64) -> Result<Option<Vec<u8>>, HostError> {
    let Some(meta) = component(path)? else {
        return Ok(None);
    };
    if !meta.is_file() {
        return Err(invalid(format!("`{}` is not a file", path.display())));
    }
    if meta.len() > max {
        return Err(invalid(format!(
            "`{}` is larger than the {max} bytes a test may read",
            path.display()
        )));
    }
    let mut file = open_read(path).map_err(|e| invalid(format!("`{}`: {e}", path.display())))?;
    // The handle is what the walk saw: a file, not a reparse point swapped in since.
    let opened = file
        .metadata()
        .map_err(|e| invalid(format!("`{}`: {e}", path.display())))?;
    if !opened.is_file() || is_link(&opened) {
        return Err(invalid(format!(
            "`{}` changed into a link while it was read",
            path.display()
        )));
    }
    if hard_linked(&opened) {
        return Err(invalid(format!(
            "`{}` has another name (a hard link), which tests may not read",
            path.display()
        )));
    }
    let mut bytes = Vec::new();
    (&mut file)
        .take(max.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|e| invalid(format!("`{}`: {e}", path.display())))?;
    if bytes.len() as u64 > max {
        return Err(invalid(format!(
            "`{}` is larger than the {max} bytes a test may read",
            path.display()
        )));
    }
    Ok(Some(bytes))
}

/// Reads fixture `name`'s text.
///
/// # Errors
///
/// `NotFound` for a missing fixture; `Invalid` for a bad name, a link, a size over 16 MiB or
/// text that is not UTF-8.
pub fn fixture(files: &TestFiles, name: &str) -> Result<String, HostError> {
    check_name(name)?;
    let not_found = || HostError::NotFound {
        message: format!("no fixture `{name}`"),
    };
    match files {
        TestFiles::None => Err(not_found()),
        TestFiles::Embedded { fixtures, .. } => fixtures
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, t)| t.clone())
            .ok_or_else(not_found),
        TestFiles::Disk { base, fixtures, .. } => {
            if !folder(base)? {
                return Err(not_found());
            }
            let dir = base.join(fixtures);
            if !folder(&dir)? {
                return Err(not_found());
            }
            let bytes = read_file(&dir.join(format!("{name}.json")), MAX_FIXTURE_BYTES)?
                .ok_or_else(not_found)?;
            String::from_utf8(bytes).map_err(|_| invalid(format!("fixture `{name}` is not UTF-8")))
        }
    }
}

/// Reads golden `name`'s text, line endings normalised to `\n`; `Ok(None)` when it does not
/// exist.
///
/// # Errors
///
/// `Invalid` for a bad name, a link, or text that is not UTF-8.
pub fn golden(files: &TestFiles, name: &str) -> Result<Option<String>, HostError> {
    check_name(name)?;
    let text = match files {
        TestFiles::None => return Ok(None),
        TestFiles::Embedded { goldens, .. } => goldens
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, t)| t.clone()),
        TestFiles::Disk { base, golden, .. } => {
            if !folder(base)? {
                return Ok(None);
            }
            let dir = base.join(golden);
            if !folder(&dir)? {
                return Ok(None);
            }
            match read_file(&dir.join(format!("{name}.txt")), MAX_GOLDEN_BYTES)? {
                None => None,
                Some(bytes) => Some(
                    String::from_utf8(bytes)
                        .map_err(|_| invalid(format!("golden `{name}` is not UTF-8")))?,
                ),
            }
        }
    };
    Ok(text.map(|t| normalise(&t)))
}

/// Line endings normalised to `\n`.
#[must_use]
pub fn normalise(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// Writes golden `name` (`--update-golden`): a new file created exclusively in the golden
/// folder, renamed over the target. A missing golden folder is created, its parent checked
/// first.
///
/// # Errors
///
/// `Invalid` for a bad name, a link on the way, an embedded package ("update goldens from the
/// source folder"), or a write that fails.
pub fn write_golden(files: &TestFiles, name: &str, text: &str) -> Result<(), HostError> {
    /// A counter that makes each temporary file's name unique within the process.
    static NEXT: AtomicU64 = AtomicU64::new(0);
    check_name(name)?;
    let (base, golden) = match files {
        TestFiles::Disk { base, golden, .. } => (base, golden),
        TestFiles::Embedded { .. } => {
            return Err(invalid(
                "the goldens of an embedded package cannot be updated: update goldens from the source folder",
            ));
        }
        TestFiles::None => {
            return Err(invalid("this package has no folder to write goldens to"));
        }
    };
    if !folder(base)? {
        return Err(invalid(format!("`{}` is not a folder", base.display())));
    }
    #[cfg(test)]
    observe_write_attempt(base, name);
    let dir = base.join(golden);
    if !folder(&dir)? {
        fs::create_dir(&dir).map_err(|e| invalid(format!("`{}`: {e}", dir.display())))?;
        if !folder(&dir)? {
            return Err(invalid(format!("`{}` could not be created", dir.display())));
        }
    }
    let target = dir.join(format!("{name}.txt"));
    if fs::symlink_metadata(&target).is_ok_and(|m| m.is_dir()) {
        return Err(invalid(format!("`{}` is a folder", target.display())));
    }
    let nonce = NEXT.fetch_add(1, Ordering::Relaxed);
    let temp = dir.join(format!(".{name}.{}.{nonce}.tmp", std::process::id()));
    let mut file =
        create_exclusive(&temp).map_err(|e| invalid(format!("`{}`: {e}", temp.display())))?;
    let written = file
        .write_all(text.as_bytes())
        .and_then(|()| file.sync_all());
    drop(file);
    // The folder is checked again just before the rename: it must still be a folder and not a
    // reparse point swapped in since it was first checked.
    if written.is_ok() && !matches!(folder(&dir), Ok(true)) {
        let _ = fs::remove_file(&temp);
        return Err(invalid(format!(
            "`{}` changed while the golden was written",
            dir.display()
        )));
    }
    let done = written.and_then(|()| fs::rename(&temp, &target));
    if let Err(e) = done {
        let _ = fs::remove_file(&temp);
        return Err(invalid(format!("`{}`: {e}", target.display())));
    }
    Ok(())
}

#[cfg(test)]
pub(super) const GOLDEN_WRITE_ATTEMPTS: &str = ".ratio-test-golden-write-attempts";

#[cfg(test)]
fn observe_write_attempt(base: &Path, name: &str) {
    // The fixture opts in by creating its own log. Runner workers can append to it
    // without shared test state, including before attempts that fail at the destination.
    match OpenOptions::new()
        .append(true)
        .open(base.join(GOLDEN_WRITE_ATTEMPTS))
    {
        Ok(mut log) => writeln!(log, "{name}").expect("record golden write attempt"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => panic!("open golden write attempt log: {error}"),
    }
}

/// A line diff of `old` against `new` (`-` removed, `+` added, ` ` kept), cut at `max` lines.
#[must_use]
pub fn line_diff(old: &str, new: &str, max: usize) -> String {
    let a: Vec<&str> = old.lines().collect();
    let b: Vec<&str> = new.lines().collect();
    // The common prefix and suffix, then the longest common subsequence of the middle (or,
    // past a size bound, the middle as removed then added).
    let prefix = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let suffix = a[prefix..]
        .iter()
        .rev()
        .zip(b[prefix..].iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let am = &a[prefix..a.len() - suffix];
    let bm = &b[prefix..b.len() - suffix];
    let mut out: Vec<String> = a[..prefix].iter().map(|l| format!(" {l}")).collect();
    if am.len().saturating_mul(bm.len()) <= 4_000_000 {
        let (n, m) = (am.len(), bm.len());
        let mut t = vec![0u32; (n + 1) * (m + 1)];
        for i in (0..n).rev() {
            for j in (0..m).rev() {
                t[i * (m + 1) + j] = if am[i] == bm[j] {
                    t[(i + 1) * (m + 1) + j + 1] + 1
                } else {
                    t[(i + 1) * (m + 1) + j].max(t[i * (m + 1) + j + 1])
                };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < n || j < m {
            if i < n && j < m && am[i] == bm[j] {
                out.push(format!(" {}", am[i]));
                i += 1;
                j += 1;
            } else if i < n && (j == m || t[(i + 1) * (m + 1) + j] >= t[i * (m + 1) + j + 1]) {
                out.push(format!("-{}", am[i]));
                i += 1;
            } else {
                out.push(format!("+{}", bm[j]));
                j += 1;
            }
        }
    } else {
        out.extend(am.iter().map(|l| format!("-{l}")));
        out.extend(bm.iter().map(|l| format!("+{l}")));
    }
    out.extend(a[a.len() - suffix..].iter().map(|l| format!(" {l}")));
    let cut = out.len() > max;
    out.truncate(max);
    let mut text = out.join("\n");
    if cut {
        text.push_str("\n… (diff cut at ");
        text.push_str(&max.to_string());
        text.push_str(" lines)");
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        for ok in ["a", "x1", "case.one", "a-b_c", "0"] {
            assert!(valid_name(ok), "{ok}");
        }
        for bad in [
            "",
            "A",
            "_a",
            "a..b",
            "a.",
            "a/b",
            "a\\b",
            "con",
            "nul.txt",
            "com1",
            "lpt9.x",
            "aux",
            &"a".repeat(65),
        ] {
            assert!(!valid_name(bad), "{bad}");
        }
        assert!(valid_name("com0") && valid_name("console") && valid_name("lpt10"));
    }

    #[test]
    fn diffs() {
        assert_eq!(line_diff("a\nb\nc", "a\nx\nc", 200), " a\n-b\n+x\n c");
        let long = line_diff(&"a\n".repeat(300), "", 200);
        assert!(long.ends_with("(diff cut at 200 lines)"));
    }
}

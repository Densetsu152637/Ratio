//! `ratio-lint.json`: levels per lint, per path, and rule options.

use std::collections::BTreeMap;
use std::fmt;

use crate::json::{self, Json};
use crate::registry::{Level, is_lint_name};

/// The configuration file's size limit.
pub const MAX_CONFIG_BYTES: usize = 64 * 1024;
/// The deepest nesting a configuration may have.
pub const MAX_CONFIG_DEPTH: usize = 8;
const MAX_GLOB_BYTES: usize = 256;

/// Why a configuration was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigError(pub String);

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ConfigError {}

fn refuse<T>(what: impl Into<String>) -> Result<T, ConfigError> {
    Err(ConfigError(what.into()))
}

/// Levels for the modules a glob matches.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathLevels {
    pub glob: String,
    pub levels: BTreeMap<String, Level>,
}

/// A parsed `ratio-lint.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Config {
    /// Lint name to level.
    pub levels: BTreeMap<String, Level>,
    /// Per-path overrides, in file order: a later match wins.
    pub paths: Vec<PathLevels>,
    /// Rule options: lint name, then option name, to an integer.
    pub options: BTreeMap<String, BTreeMap<String, i64>>,
}

/// The options a rule reads, and their allowed range.
const KNOWN_OPTIONS: &[(&str, &str, i64, i64)] = &[("deep_nesting", "max_depth", 1, 64)];

impl Config {
    /// Reads a configuration.
    ///
    /// # Errors
    ///
    /// When the text is over [`MAX_CONFIG_BYTES`], nested deeper than [`MAX_CONFIG_DEPTH`], not
    /// valid JSON, has a duplicate or unknown key, an unknown lint name or level, or a bad
    /// option.
    pub fn parse(text: &str) -> Result<Config, ConfigError> {
        if text.len() > MAX_CONFIG_BYTES {
            return refuse(format!(
                "the configuration is over {MAX_CONFIG_BYTES} bytes"
            ));
        }
        let value = json::parse(text, MAX_CONFIG_DEPTH).map_err(ConfigError)?;
        let Json::Obj(fields) = value else {
            return refuse("the configuration is not an object");
        };
        let mut config = Config::default();
        for (key, value) in fields {
            match key.as_str() {
                "version" => match value {
                    Json::Num(n) if n == "1" => {}
                    _ => return refuse("`version` must be 1"),
                },
                "levels" => config.levels = levels(&value)?,
                "paths" => config.paths = paths(&value)?,
                "options" => config.options = options(&value)?,
                other => return refuse(format!("unknown key `{other}`")),
            }
        }
        Ok(config)
    }

    /// The level the configuration gives lint `name` for the module at `path` (relative to the
    /// package root), if it gives one: the last matching path entry, else the package level.
    #[must_use]
    pub fn level(&self, name: &str, path: &str) -> Option<Level> {
        let mut found = None;
        for entry in &self.paths {
            if let Some(level) = entry.levels.get(name)
                && glob_match(&entry.glob, path)
            {
                found = Some(*level);
            }
        }
        found.or_else(|| self.levels.get(name).copied())
    }

    /// A rule option, if configured.
    #[must_use]
    pub fn option(&self, lint: &str, key: &str) -> Option<i64> {
        self.options.get(lint)?.get(key).copied()
    }
}

fn lint_name(name: &str) -> Result<(), ConfigError> {
    if is_lint_name(name) {
        Ok(())
    } else {
        refuse(format!("`{name}` is not a lint name"))
    }
}

fn levels(value: &Json) -> Result<BTreeMap<String, Level>, ConfigError> {
    let Json::Obj(fields) = value else {
        return refuse("`levels` is not an object");
    };
    let mut out = BTreeMap::new();
    for (name, level) in fields {
        lint_name(name)?;
        let Json::Str(text) = level else {
            return refuse(format!("the level of `{name}` is not a string"));
        };
        let Some(level) = Level::parse(text) else {
            return refuse(format!(
                "`{text}` is not a level (allow, info, warn or deny)"
            ));
        };
        out.insert(name.clone(), level);
    }
    Ok(out)
}

fn paths(value: &Json) -> Result<Vec<PathLevels>, ConfigError> {
    let Json::Arr(items) = value else {
        return refuse("`paths` is not a list");
    };
    let mut out = Vec::new();
    for item in items {
        let Json::Obj(fields) = item else {
            return refuse("an entry of `paths` is not an object");
        };
        let mut glob = None;
        let mut entry_levels = None;
        for (key, value) in fields {
            match key.as_str() {
                "glob" => match value {
                    Json::Str(g) if !g.is_empty() && g.len() <= MAX_GLOB_BYTES => {
                        glob = Some(g.clone());
                    }
                    _ => return refuse("`glob` must be a short, non-empty string"),
                },
                "levels" => entry_levels = Some(levels(value)?),
                other => return refuse(format!("unknown key `{other}` in a `paths` entry")),
            }
        }
        let (Some(glob), Some(levels)) = (glob, entry_levels) else {
            return refuse("an entry of `paths` needs `glob` and `levels`");
        };
        out.push(PathLevels { glob, levels });
    }
    Ok(out)
}

fn options(value: &Json) -> Result<BTreeMap<String, BTreeMap<String, i64>>, ConfigError> {
    let Json::Obj(fields) = value else {
        return refuse("`options` is not an object");
    };
    let mut out = BTreeMap::new();
    for (name, body) in fields {
        lint_name(name)?;
        let Json::Obj(opts) = body else {
            return refuse(format!("the options of `{name}` are not an object"));
        };
        let mut map = BTreeMap::new();
        for (key, value) in opts {
            let Some(&(_, _, low, high)) = KNOWN_OPTIONS
                .iter()
                .find(|(lint, option, _, _)| lint == name && option == key)
            else {
                return refuse(format!("`{name}` has no option `{key}`"));
            };
            let Json::Num(text) = value else {
                return refuse(format!("the option `{key}` is not a number"));
            };
            let Ok(n) = text.parse::<i64>() else {
                return refuse(format!("the option `{key}` is not an integer"));
            };
            if !(low..=high).contains(&n) {
                return refuse(format!("the option `{key}` must be from {low} to {high}"));
            }
            map.insert(key.clone(), n);
        }
        out.insert(name.clone(), map);
    }
    Ok(out)
}

#[derive(Clone, Copy)]
enum Tok {
    Lit(u8),
    One,
    Star,
    Stars,
}

/// Whether `path` (`/`-separated, relative to the package root) matches `glob`: `*` matches
/// any run of characters within one folder, `**` any run including `/`, `?` one character
/// other than `/`.
#[must_use]
pub fn glob_match(glob: &str, path: &str) -> bool {
    let p = path.as_bytes();
    // `next[j]`: the tokens after the current one match `p[j..]`; none are left at the start.
    let mut next: Vec<bool> = (0..=p.len()).map(|j| j == p.len()).collect();
    for tok in glob_tokens(glob).into_iter().rev() {
        next = glob_row(tok, p, &next);
    }
    next.first().copied().unwrap_or(false)
}

fn glob_tokens(glob: &str) -> Vec<Tok> {
    let mut toks = Vec::new();
    let mut bytes = glob.bytes().peekable();
    while let Some(c) = bytes.next() {
        toks.push(match c {
            b'*' if bytes.next_if_eq(&b'*').is_some() => Tok::Stars,
            b'*' => Tok::Star,
            b'?' => Tok::One,
            c => Tok::Lit(c),
        });
    }
    toks
}

/// The row for `tok`: entry `j` is whether `tok` and the tokens after it match `p[j..]`, given
/// the row `next` of the tokens after it.
fn glob_row(tok: Tok, p: &[u8], next: &[bool]) -> Vec<bool> {
    let after = |j: usize| next.get(j).copied().unwrap_or(false);
    // Built from the end of the path, so the last entry is the one just to the right.
    let mut row_rev: Vec<bool> = Vec::with_capacity(p.len() + 1);
    for j in (0..=p.len()).rev() {
        let byte = p.get(j).copied();
        let right = row_rev.last().copied().unwrap_or(false);
        let within_folder = byte.is_some_and(|b| b != b'/');
        row_rev.push(match tok {
            Tok::Lit(c) => byte == Some(c) && after(j + 1),
            Tok::One => within_folder && after(j + 1),
            Tok::Star => after(j) || (within_folder && right),
            Tok::Stars => after(j) || (byte.is_some() && right),
        });
    }
    row_rev.reverse();
    row_rev
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globs() {
        assert!(glob_match("tests/**", "tests/a/b.ratio"));
        assert!(glob_match("*.ratio", "main.ratio"));
        assert!(!glob_match("*.ratio", "lib/main.ratio"));
        assert!(glob_match("**/main.ratio", "lib/main.ratio"));
        assert!(glob_match("m?in.ratio", "main.ratio"));
        assert!(!glob_match("tests/**", "src/a.ratio"));
    }

    #[test]
    fn a_configuration_is_read_and_bad_ones_are_refused() {
        let c = Config::parse(
            r#"{"version": 1, "levels": {"unused_item": "deny"},
                "paths": [{"glob": "tests/**", "levels": {"unused_binding": "allow"}}],
                "options": {"deep_nesting": {"max_depth": 8}}}"#,
        )
        .unwrap();
        assert_eq!(c.level("unused_item", "main.ratio"), Some(Level::Deny));
        assert_eq!(
            c.level("unused_binding", "tests/x.ratio"),
            Some(Level::Allow)
        );
        assert_eq!(c.level("unused_binding", "main.ratio"), None);
        assert_eq!(c.option("deep_nesting", "max_depth"), Some(8));
        for bad in [
            r#"{"levels": {"nope": "deny"}}"#,
            r#"{"levels": {"unused_item": "loud"}}"#,
            r#"{"extra": 1}"#,
            r#"{"levels": {"unused_item": "deny", "unused_item": "warn"}}"#,
            r#"{"options": {"deep_nesting": {"max_depth": 0}}}"#,
            r#"{"options": {"deep_nesting": {"other": 1}}}"#,
            r"[1]",
        ] {
            assert!(Config::parse(bad).is_err(), "{bad}");
        }
        assert!(
            Config::parse(&format!(
                "{{\"levels\": {{}}, \"x\": \"{}\"}}",
                "a".repeat(70_000)
            ))
            .is_err()
        );
    }
}

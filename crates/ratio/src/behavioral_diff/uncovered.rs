//! The changes that no group of a behavioral diff shows.
//!
//! The comparison starts from everything in an item and takes away what the groups show, so a
//! part of the language or of the configuration that the groups do not know is listed here.

use std::fmt;

use super::{BTreeMap, BTreeSet, Residual, UntrustedText, Version};

/// What kind of part changed.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum UncoveredPart {
    /// A configuration field, by name, or `spread` for a spread into the configuration.
    Configuration(String),
    /// Anything else in a function, harness, prompt, tool or constant, including the types it
    /// uses, or the item being added or removed.
    Definition,
    /// Another package of the checked program.
    Dependency,
}

/// One changed part that the diff does not show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Uncovered {
    /// The item as `module::name`, or the name of a dependency.
    pub item: UntrustedText,
    pub part: UncoveredPart,
}

impl fmt::Display for Uncovered {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.part {
            UncoveredPart::Configuration(field) => {
                write!(formatter, "configuration `{field}` of ")?;
            }
            UncoveredPart::Definition => formatter.write_str("definition of ")?,
            UncoveredPart::Dependency => formatter.write_str("dependency ")?,
        }
        write!(formatter, "{}", self.item.text.escape_debug())
    }
}

type Residuals = BTreeMap<(String, String), Residual>;

pub(super) fn compare(
    before: Version<'_>,
    after: Version<'_>,
    old: &Residuals,
    new: &Residuals,
) -> Vec<Uncovered> {
    let mut parts = Vec::new();
    let absent = Residual::default();
    for key in old.keys().chain(new.keys()).collect::<BTreeSet<_>>() {
        let (old, new) = (old.get(key), new.get(key));
        let one_side = old.is_none() || new.is_none();
        let (old, new) = (old.unwrap_or(&absent), new.unwrap_or(&absent));
        let item = UntrustedText::new(format!("{}::{}", key.0, key.1));
        if one_side || old.definition != new.definition {
            parts.push(Uncovered {
                item: item.clone(),
                part: UncoveredPart::Definition,
            });
        }
        for field in old
            .config
            .keys()
            .chain(new.config.keys())
            .collect::<BTreeSet<_>>()
        {
            if old.config.get(field) != new.config.get(field) {
                parts.push(Uncovered {
                    item: item.clone(),
                    part: UncoveredPart::Configuration(field.clone()),
                });
            }
        }
    }
    let (old, new) = (dependencies(before), dependencies(after));
    for name in old.keys().chain(new.keys()).collect::<BTreeSet<_>>() {
        if old.get(name) != new.get(name) {
            parts.push(Uncovered {
                item: UntrustedText::new((*name).to_owned()),
                part: UncoveredPart::Dependency,
            });
        }
    }
    parts
}

/// The hash of every package of the program but the compared one.
fn dependencies(version: Version<'_>) -> BTreeMap<&str, [u8; 32]> {
    version
        .program
        .packages
        .iter()
        .enumerate()
        .filter(|(index, _)| *index != version.package)
        .map(|(_, package)| (package.name.as_str(), package.hash))
        .collect()
}

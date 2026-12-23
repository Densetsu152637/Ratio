//! The changes that no group of a behavioral diff shows.
//!
//! The comparison starts from the parsed source of every module, dependencies included, and
//! takes away only what a group shows, so a part of the language or of the configuration that
//! the groups do not know is listed here. Only whitespace and ordinary comments, which the
//! tree does not hold, are left out.

use std::fmt;

use ratio_ir::SourceModule;
use ratio_ir::canon::{BehaviorSnapshot, ItemFragments};
use ratio_syntax::review::{ReviewItem, Shown};

use super::{BTreeMap, BTreeSet, UntrustedText, Version};

/// What kind of part changed.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum UncoveredPart {
    /// A configuration field, by name, or `spread` for a spread into the configuration.
    Configuration(String),
    /// Anything else in an item or a module's `meta` header, the order of the items, or an
    /// item being added or removed.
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

/// The fields and bounds that say what a program may do or spend. A change of one is named as
/// widening: which way it goes is not worked out.
const RIGHTS: [&str; 17] = [
    "budget",
    "thinking",
    "sections",
    "permissions",
    "limits",
    "sees",
    "tools",
    "model",
    "effort",
    "context",
    "attended",
    "max_agents",
    "commitments",
    "max_steps",
    "timeout",
    "network calls",
    "loop watch",
];

impl Uncovered {
    /// Whether the part says what a program may do or spend.
    fn is_widening(&self) -> bool {
        matches!(&self.part, UncoveredPart::Configuration(field) if RIGHTS.contains(&field.as_str()))
    }
}

impl fmt::Display for Uncovered {
    /// The part, with its name escaped, so that candidate text stays on one literal line.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.part {
            UncoveredPart::Configuration(field) => {
                formatter.write_str(if RIGHTS.contains(&field.as_str()) {
                    "widening: "
                } else {
                    "may widen: "
                })?;
                match field.as_str() {
                    "network calls" | "loop watch" => write!(formatter, "{field} of ")?,
                    "max_steps" | "timeout" => write!(formatter, "`{field}` of ")?,
                    _ => write!(formatter, "configuration `{}` of ", field.escape_debug())?,
                }
            }
            UncoveredPart::Definition => formatter.write_str("may widen: ")?,
            UncoveredPart::Dependency => formatter.write_str("may widen: dependency ")?,
        }
        write!(formatter, "{}", self.item.text.escape_debug())
    }
}

/// The groups' fragments of one version.
type Key = (String, String);

/// The modules of every package of a version, by package name and path.
fn modules(version: Version<'_>) -> BTreeMap<Key, &SourceModule> {
    version
        .program
        .sources
        .iter()
        .map(|module| ((module.package.clone(), module.path.clone()), module))
        .collect()
}

/// The package whose items the groups cover.
fn compared(version: Version<'_>) -> Option<&str> {
    let package = version.program.packages.get(version.package)?;
    Some(&package.name)
}

/// The changes not shown, or `None` when a module's source cannot be compared.
pub(super) fn compare(
    before: Version<'_>,
    after: Version<'_>,
    old: &BehaviorSnapshot,
    new: &BehaviorSnapshot,
) -> Option<Vec<Uncovered>> {
    let entry = compared(after)?;
    let (old_modules, new_modules) = (modules(before), modules(after));
    let mut parts = Vec::new();
    let mut listed = BTreeSet::new();
    for key in old_modules
        .keys()
        .chain(new_modules.keys())
        .collect::<BTreeSet<_>>()
    {
        let form = |module: Option<&&SourceModule>| match module {
            Some(module) => module.form.clone().map(Some),
            None => Some(None),
        };
        let (was, now) = (form(old_modules.get(key))?, form(new_modules.get(key))?);
        // The groups cover the compared package alone: nothing of a dependency is shown.
        let dependency = key.0 != entry;
        let none = BehaviorSnapshot::default();
        let (old, new) = if dependency {
            (&none, &none)
        } else {
            (old, new)
        };
        let (was, now) = (was.unwrap_or_default(), now.unwrap_or_default());
        let path = &if dependency {
            format!("{} {}", key.0, key.1)
        } else {
            key.1.clone()
        };
        let found = parts.len();
        let definition = |parts: &mut Vec<Uncovered>, name: &str| {
            parts.push(Uncovered {
                item: UntrustedText::new(format!("{path}::{name}")),
                part: UncoveredPart::Definition,
            });
        };
        // A module that is absent on one side has no header either (`-`, as dumped).
        let header = |meta: &str| if meta.is_empty() { "-" } else { meta }.to_owned();
        if header(&was.meta) != header(&now.meta) {
            definition(&mut parts, "meta");
        }
        let by_name = |items: &[ReviewItem]| -> BTreeMap<String, ReviewItem> {
            items
                .iter()
                .map(|item| (item.name.clone(), item.clone()))
                .collect()
        };
        let (old_items, new_items) = (by_name(&was.items), by_name(&now.items));
        let order = |items: &[ReviewItem], other: &BTreeMap<String, ReviewItem>| {
            items
                .iter()
                .filter(|item| other.contains_key(&item.name))
                .map(|item| item.name.clone())
                .collect::<Vec<_>>()
        };
        if order(&was.items, &new_items) != order(&now.items, &old_items) {
            definition(&mut parts, "item order");
        }
        let absent = ReviewItem::default();
        for name in old_items
            .keys()
            .chain(new_items.keys())
            .collect::<BTreeSet<_>>()
        {
            let (was, now) = (old_items.get(name), new_items.get(name));
            let one_side = was.is_none() || now.is_none();
            let (was, now) = (was.unwrap_or(&absent), now.unwrap_or(&absent));
            let key = (path.clone(), name.clone());
            item(&mut parts, &key, one_side, was, now, old, new);
        }
        if dependency && parts.len() > found {
            listed.insert(key.0.clone());
        }
    }
    // A package's lowered form can change although no source in it did.
    let (old_hashes, new_hashes) = (hashes(before), hashes(after));
    let mut unlisted = BTreeSet::new();
    for name in old_hashes.keys().chain(new_hashes.keys()) {
        if old_hashes.get(name) != new_hashes.get(name) {
            unlisted.insert((*name).to_owned());
        }
    }
    parts.extend(unlisted.difference(&listed).cloned().map(|name| Uncovered {
        item: UntrustedText::new(name),
        part: UncoveredPart::Dependency,
    }));
    // Widenings first, so that a long list cannot bury them; the order within each kind stays.
    parts.sort_by_key(|part| !part.is_widening());
    Some(parts)
}

/// What the diff does not show of one item of the compared package.
fn item(
    parts: &mut Vec<Uncovered>,
    key: &Key,
    one_side: bool,
    was: &ReviewItem,
    now: &ReviewItem,
    old: &BehaviorSnapshot,
    new: &BehaviorSnapshot,
) {
    let text = UntrustedText::new(format!("{}::{}", key.0, key.1));
    // A value left out of the source form counts as shown only if its group reports the item.
    let reported = |group: Shown| {
        let fragments = |snapshot: &BehaviorSnapshot| -> Option<Vec<String>> {
            let group: &ItemFragments = match group {
                Shown::Instructions => &snapshot.instructions,
                Shown::Prompts => &snapshot.prompts,
            };
            group.get(key).cloned()
        };
        fragments(old) != fragments(new)
    };
    let hidden: BTreeSet<&str> = was
        .shown
        .keys()
        .chain(now.shown.keys())
        .filter(|field| was.shown.get(*field) != now.shown.get(*field) && !reported(field.0))
        .map(|(_, field)| field.as_str())
        .collect();
    if one_side || was.definition != now.definition || hidden.contains("") {
        parts.push(Uncovered {
            item: text.clone(),
            part: UncoveredPart::Definition,
        });
    }
    for field in was
        .config
        .keys()
        .chain(now.config.keys())
        .map(String::as_str)
        .chain(hidden.iter().copied().filter(|field| !field.is_empty()))
        .collect::<BTreeSet<_>>()
    {
        if was.config.get(field) != now.config.get(field) || hidden.contains(field) {
            parts.push(Uncovered {
                item: text.clone(),
                part: UncoveredPart::Configuration(field.to_owned()),
            });
        }
    }
}

/// The lowered hash of every package of the program but the compared one.
fn hashes(version: Version<'_>) -> BTreeMap<&str, [u8; 32]> {
    version
        .program
        .packages
        .iter()
        .enumerate()
        .filter(|(index, _)| *index != version.package)
        .map(|(_, package)| (package.name.as_str(), package.hash))
        .collect()
}

/// The modules where the change drops `dialect: lite`, which limits what the code may do: a
/// Lite module that is gone or no longer Lite, and a module that is new beside a Lite one of
/// its package without being Lite itself.
pub(super) fn lite_removed(before: Version<'_>, after: Version<'_>) -> Vec<UntrustedText> {
    let (old, new) = (modules(before), modules(after));
    let mut removed: BTreeSet<&Key> = old
        .iter()
        .filter(|(key, module)| module.lite && !new.get(*key).is_some_and(|new| new.lite))
        .map(|(key, _)| key)
        .collect();
    removed.extend(
        new.iter()
            .filter(|(key, module)| {
                !module.lite
                    && !old.contains_key(*key)
                    && old.iter().any(|(old, m)| old.0 == key.0 && m.lite)
            })
            .map(|(key, _)| key),
    );
    removed
        .into_iter()
        .map(|(package, path)| UntrustedText::new(format!("{package} {path}")))
        .collect()
}

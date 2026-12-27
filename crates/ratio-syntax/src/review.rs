//! The complete source form of a module, for reviewing a change to it.
//!
//! It is the [`crate::dump`] of the parsed tree, so it holds everything but spans: whitespace
//! and ordinary comments are not in the tree. Per item it also holds the form with the values
//! that a behavioral diff shows taken out, so that a reviewer can be told what else changed.

use std::collections::BTreeMap;

/// Which group of a behavioral diff shows a value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Shown {
    Instructions,
    Prompts,
}

impl Shown {
    /// The group that shows the configuration field, if one shows it in full. A field that is
    /// not here, a new one included, is listed whether or not a group also reports it: so is
    /// every field that says what a program may do or spend.
    #[must_use]
    pub fn of_field(field: &str) -> Option<Self> {
        match field {
            "system" | "system_append" => Some(Self::Instructions),
            _ => None,
        }
    }
}

/// One item of a module.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReviewItem {
    /// The declared name, or a description for an item without one; `#n` tells repeats apart.
    pub name: String,
    /// The item, without its configuration fields and with `*` for a shown prompt section.
    pub definition: String,
    /// Every other configuration field (`spread` for a spread), in order of appearance.
    pub config: BTreeMap<String, Vec<String>>,
    /// The values a group shows, by group and field: they are in neither of the above (a
    /// prompt section is `*` in the definition and has an empty field here).
    pub shown: BTreeMap<(Shown, String), Vec<String>>,
}

/// One module.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReviewModule {
    /// The `meta` header.
    pub meta: String,
    /// The items, in source order.
    pub items: Vec<ReviewItem>,
    /// The whole tree.
    pub full: String,
}

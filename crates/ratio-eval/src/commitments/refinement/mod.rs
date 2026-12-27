//! Trusted-host types for refining accepted commitments.
//!
//! The host attests each binding's typed value and supplies the eligible visible evidence.
//! The store checks the binding against the journal before issuing a snapshot.

mod decode;
mod digest;
mod schema;
mod wire;

pub use wire::{BEGIN, COMMIT, FieldSpec, begin_fields, commit_answer};
pub(crate) use wire::{
    VerifiedBegin, begin_args, check_caps, commit_args, receipt_token, verified,
};

#[cfg(test)]
mod types_tests;

use std::collections::{BTreeMap, BTreeSet};

use super::{MAX_KEY_BYTES, TargetKind, derive_key};

const MAX_FIELDS: usize = 32;
const MAX_VISIBLE_IDS: usize = 256;
const MAX_ID_BYTES: usize = 128;
const MAX_CHOICES: usize = 64;
const MAX_CHOICE_BYTES: usize = 128;
const MAX_PATH_BYTES: usize = 4096;
pub(crate) const MAX_JSON_BYTES: usize = 1 << 20;

/// A typed scalar in a refinement request or reply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Atom {
    /// A signed 64-bit integer.
    Integer(i64),
    /// Text subject to the field's shape.
    Text(String),
}

/// The allowed values for a refinement field.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Shape {
    /// A signed 64-bit integer.
    Integer,
    /// One member of an explicit domain with at least one alternative.
    Choice(Vec<String>),
    /// An ASCII identifier.
    Identifier,
    /// A normalized relative path.
    Path,
}

/// The host's attestation about the eligibility of an evidence item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Trust {
    /// Trusted evidence.
    Trusted,
    /// Evidence explicitly accepted by the root.
    RootAccepted,
    /// Evidence without a trusted source or root acceptance.
    Untrusted,
}

/// The source and freshness of an evidence item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Origin {
    /// An entry resolved against the current commitment journal.
    Commitment {
        /// The journal's decision key.
        key: String,
        /// The observed current epoch of that key.
        epoch: i64,
    },
    /// External evidence tracked by the trusted host.
    Tool {
        /// The host's opaque revision of the evidence.
        revision: u64,
    },
}

/// A host-attested evidence item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Evidence {
    /// Identity and freshness information from the evidence source.
    pub origin: Origin,
    /// Evidence eligibility attested by the host.
    pub trust: Trust,
}

/// The host's view of public, visible and eligible evidence, indexed by evidence ID.
pub type Visible = BTreeMap<String, Evidence>;

/// The host's attestation associating a typed value with an accepted decision entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Binding {
    /// Output field name.
    pub field: String,
    /// Journal entry ID for the targeted decision.
    pub target: String,
    /// Allowed scalar shape.
    pub shape: Shape,
    /// Locked value attested by the host.
    pub value: Atom,
    /// Whether the output field is a tool argument.
    pub tool_argument: bool,
    /// Whether the output field is public.
    pub public: bool,
}

/// A locked field checked against the commitment journal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Field {
    pub(crate) target: String,
    pub(crate) key: String,
    pub(crate) epoch: i64,
    pub(crate) shape: Shape,
    pub(crate) value: Atom,
}

impl Field {
    /// The targeted commitment entry ID.
    #[must_use]
    pub fn target(&self) -> &str {
        &self.target
    }

    /// The authoritative decision key.
    #[must_use]
    pub fn key(&self) -> &str {
        &self.key
    }

    /// The decision key's epoch when the snapshot was taken.
    #[must_use]
    pub fn epoch(&self) -> i64 {
        self.epoch
    }

    /// The field's allowed scalar shape.
    #[must_use]
    pub fn shape(&self) -> &Shape {
        &self.shape
    }

    /// The locked, host-attested value.
    #[must_use]
    pub fn value(&self) -> &Atom {
        &self.value
    }
}

/// The locked fields and host evidence view for a single refinement request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub(crate) fields: BTreeMap<String, Field>,
    pub(crate) visible: Visible,
}

impl Snapshot {
    /// The checked lock for each requested field.
    #[must_use]
    pub fn fields(&self) -> &BTreeMap<String, Field> {
        &self.fields
    }

    /// The validated evidence view supplied by the host.
    #[must_use]
    pub fn visible(&self) -> &Visible {
        &self.visible
    }

    /// Eligible citation IDs, sorted by ID, excluding commitments on any locked key.
    #[must_use]
    pub fn citation_ids(&self) -> Vec<&str> {
        let locked_keys: BTreeSet<_> = self.fields.values().map(Field::key).collect();
        self.visible
            .iter()
            .filter(|(_, evidence)| match &evidence.origin {
                Origin::Commitment { key, .. } => !locked_keys.contains(key.as_str()),
                Origin::Tool { .. } => true,
            })
            .map(|(id, _)| id.as_str())
            .collect()
    }
}

/// An output from the refinement model without trusted authority.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Untrusted<T>(pub T);

/// A reply for one locked field.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Locked {
    /// The snapshot's original atom.
    Kept(Atom),
    /// An untrusted proposal and its untrusted evidence selections.
    Superseded {
        /// Proposed replacement scalar.
        value: Untrusted<Atom>,
        /// IDs selected by the reply from the eligible citation set.
        basis: Untrusted<Vec<String>>,
    },
}

/// A reply indexed by locked field name.
pub type Answer = BTreeMap<String, Locked>;

/// Validate host attestations that can be checked without the journal.
pub(crate) fn validate_inputs(bindings: &[Binding], visible: &Visible) -> Result<(), String> {
    if !(1..=MAX_FIELDS).contains(&bindings.len()) {
        return Err("invalid refinement field count".to_owned());
    }
    if !(1..=MAX_VISIBLE_IDS).contains(&visible.len()) {
        return Err("invalid visible evidence count".to_owned());
    }
    let mut fields = BTreeSet::new();
    let mut targets = BTreeSet::new();
    for binding in bindings {
        if binding.tool_argument || !binding.public {
            return Err("refinement requires a public non-tool field".to_owned());
        }
        if !identifier(&binding.field) || !valid_id(&binding.target) {
            return Err("invalid refinement field or target".to_owned());
        }
        if !fields.insert(binding.field.as_str()) || !targets.insert(binding.target.as_str()) {
            return Err("duplicate refinement field or target".to_owned());
        }
        if !valid_shape(&binding.shape) || !accepts(&binding.shape, &binding.value) {
            return Err("invalid refinement shape or value".to_owned());
        }
    }
    for (id, evidence) in visible {
        if !valid_id(id) || evidence.trust == Trust::Untrusted {
            return Err("ineligible refinement evidence".to_owned());
        }
        if let Origin::Commitment { key, epoch } = &evidence.origin
            && (!valid_commitment_key(key) || *epoch < 0)
        {
            return Err("invalid refinement evidence origin".to_owned());
        }
    }
    Ok(())
}

/// Check that a scalar conforms to a previously validated shape.
pub(crate) fn accepts(shape: &Shape, value: &Atom) -> bool {
    match (shape, value) {
        (Shape::Integer, Atom::Integer(_)) => true,
        (Shape::Choice(choices), Atom::Text(text)) => choices.contains(text),
        (Shape::Identifier, Atom::Text(text)) => identifier(text),
        (Shape::Path, Atom::Text(text)) => relative_path(text),
        _ => false,
    }
}

fn valid_id(text: &str) -> bool {
    !text.is_empty() && text.len() <= MAX_ID_BYTES && !text.chars().any(char::is_control)
}

fn valid_commitment_key(key: &str) -> bool {
    if key.len() <= MAX_ID_BYTES {
        return valid_id(key);
    }
    if key.len() > MAX_KEY_BYTES {
        return false;
    }
    let Some(path) = key.strip_prefix(TargetKind::Path.prefix()) else {
        return false;
    };
    derive_key(TargetKind::Path, path).is_ok_and(|derived| derived == key)
}

fn identifier(text: &str) -> bool {
    if text.len() > MAX_ID_BYTES {
        return false;
    }
    let mut bytes = text.bytes();
    bytes
        .next()
        .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

fn relative_path(text: &str) -> bool {
    text.len() <= MAX_PATH_BYTES
        && !text
            .chars()
            .any(|character| character.is_control() || matches!(character, ':' | '\\'))
        && text
            .split('/')
            .all(|component| !matches!(component, "" | "." | ".."))
}

fn valid_shape(shape: &Shape) -> bool {
    let Shape::Choice(choices) = shape else {
        return true;
    };
    if !(2..=MAX_CHOICES).contains(&choices.len()) {
        return false;
    }
    let mut distinct = BTreeSet::new();
    choices
        .iter()
        .all(|choice| choice.len() <= MAX_CHOICE_BYTES && distinct.insert(choice.as_str()))
}

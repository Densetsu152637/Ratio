//! An entry's section policy (chapter 04, "Section policies"; `HOST_API_VERSION` 10): which
//! blocks the message of `context.append_turn` or `context.append_task` is assembled from, in
//! which order, and the token cap of the recalled memories.
//!
//! The interpreter reads the policy from the entry's configuration (`sections`), checks it when
//! the frame opens, and adds it to the append's request as the argument `policy`
//! ([`ContextPolicy::from_operation`] reads it back). It is part of the request, so the tape's
//! digest covers it, and an append without a policy is the request it always was. The host has
//! the blocks and assembles them: [`ContextPolicy::assemble`] is the reference, which a host may
//! call. A host that assembles no policy leaves
//! [`Host::offers_context_policy`](crate::host::Host::offers_context_policy) false, and the
//! append is refused (`Unsupported`) rather than the policy ignored.

use std::sync::Arc;

use crate::commitments::{CommitmentCaps, KeySet, Refused, target_keys, variant_parts};
use crate::host::{HostError, Operation};
use crate::prepare::Prepared;
use crate::value::Value;

/// The name of the argument the interpreter adds.
const ARGUMENT: &str = "policy";

/// One block of an entry's message.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Section {
    /// The workflow manifest.
    Manifest,
    /// The recalled memories.
    Memories,
    /// The commitments on the policy's keys.
    Commitments,
    /// What the conversation pins.
    Pins,
    /// The turn or the task itself: the engine's other blocks, attachments, payloads and the
    /// user's text, or the brief.
    Turn,
}

impl Section {
    /// Every section, in the order the native loop's message has them.
    pub const ALL: [Section; 5] = [
        Section::Manifest,
        Section::Memories,
        Section::Commitments,
        Section::Pins,
        Section::Turn,
    ];

    /// The section's name, as a policy writes it.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Section::Manifest => "manifest",
            Section::Memories => "memories",
            Section::Commitments => "commitments",
            Section::Pins => "pins",
            Section::Turn => "turn",
        }
    }

    /// The section named `name`.
    #[must_use]
    pub fn named(name: &str) -> Option<Section> {
        Section::ALL.into_iter().find(|s| s.name() == name)
    }
}

/// A checked policy: its sections in the order to render them, each once, `Manifest` and `Turn`
/// among them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContextPolicy {
    pub sections: Vec<Section>,
    /// The most tokens the memories may take; `None` leaves the host's own limit.
    pub memory_tokens: Option<u64>,
    /// The keys whose commitments are shown (none without the section).
    pub commitments: KeySet,
}

/// The blocks a host has for one message. An empty one is left out of it, except the manifest,
/// without which nothing is assembled.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Blocks {
    pub manifest: String,
    /// The recalled memories, best first: a cap keeps the first ones that fit, whole.
    pub memories: Vec<String>,
    pub commitments: Vec<String>,
    pub pins: Vec<String>,
    pub turn: String,
}

fn invalid(message: impl Into<String>) -> HostError {
    HostError::Invalid {
        message: message.into(),
    }
}

fn given(v: &Value, name: &str) -> Option<Value> {
    v.field(name).filter(|x| !x.is_none())
}

/// Checks that `sections` is a policy's: no section twice, the manifest and the turn present.
fn checked(sections: Vec<Section>) -> Result<Vec<Section>, String> {
    for (i, s) in sections.iter().enumerate() {
        if sections[..i].contains(s) {
            return Err(format!("the section policy names `{}` twice", s.name()));
        }
    }
    for required in [Section::Manifest, Section::Turn] {
        if !sections.contains(&required) {
            return Err(format!("a section policy keeps `{}`", required.name()));
        }
    }
    Ok(sections)
}

/// The sections a list of `ContextPart` values names.
fn parts(p: &Prepared, list: &Value) -> Result<Vec<Section>, String> {
    let items = list
        .elements()
        .ok_or("a section policy's sections are a list")?;
    if items.len() > Section::ALL.len() {
        return Err("the section policy names a section twice".to_owned());
    }
    let named = items
        .iter()
        .map(|item| match variant_parts(p, item) {
            Some(("ContextPart", name, None)) => Section::named(name),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()
        .ok_or("a section of a policy is a `ContextPart`")?;
    checked(named)
}

fn cap(v: &Value) -> Result<u64, String> {
    v.as_int()
        .and_then(|n| u64::try_from(n).ok())
        .ok_or_else(|| "a section policy's memory cap is a count of tokens from 0".to_owned())
}

/// Reads a `sections` configuration value.
///
/// # Errors
///
/// A message for `Invalid` when it is not a policy: a section missing or named twice, an order
/// that is not one of its sections, a cap below 0, or a key that does not normalise.
pub(crate) fn read(p: &Prepared, v: &Value) -> Result<ContextPolicy, String> {
    let written = parts(
        p,
        &given(v, "parts").ok_or("a section policy names its sections")?,
    )?;
    let sections = match given(v, "order") {
        None => written.clone(),
        Some(order) => {
            let order = parts(p, &order)?;
            // Neither names a section twice, so equal lengths and inclusion make a permutation.
            if order.len() != written.len() || !order.iter().all(|s| written.contains(s)) {
                return Err("a section policy's order is each of its sections once".to_owned());
            }
            order
        }
    };
    let commitments = match given(v, "commitments") {
        Some(keys) => target_keys(p, &keys)?,
        None => KeySet::none(),
    };
    Ok(ContextPolicy {
        sections,
        memory_tokens: given(v, "memories").map(|n| cap(&n)).transpose()?,
        commitments,
    })
}

/// Whether `builtin` appends the message a policy describes.
pub(crate) fn applies(builtin: &str) -> bool {
    matches!(builtin, "context.append_turn" | "context.append_task")
}

/// The name of the argument the interpreter adds after the two an append takes.
pub(crate) fn injected(builtin: &str, index: usize) -> Option<&'static str> {
    (applies(builtin) && index == 2).then_some(ARGUMENT)
}

/// Adds the frame's policy to an append's arguments.
///
/// # Errors
///
/// [`Refused`] when the policy cannot be read, or shows a commitment key outside the frame's
/// `sees`.
pub(crate) fn prepare(
    p: &Prepared,
    caps: &CommitmentCaps,
    sections: &Value,
    args: &mut Vec<Option<Value>>,
) -> Result<(), Refused> {
    let policy = read(p, sections).map_err(Refused::Invalid)?;
    if let Some(key) = policy.commitments.first_outside(&caps.reads) {
        return Err(Refused::Sees(format!(
            "this frame's `sees` lacks the commitment key `{key}`"
        )));
    }
    let value = policy
        .value()
        .ok_or_else(|| Refused::Invalid("the section policy is too large".to_owned()))?
        .with_labels(sections.scan());
    args.resize(2, None);
    args.push(Some(value));
    Ok(())
}

impl ContextPolicy {
    /// The policy as the request's argument: names and counts only.
    fn value(&self) -> Option<Value> {
        let names = self
            .sections
            .iter()
            .map(|s| Value::text(s.name()))
            .collect();
        let cap = match self.memory_tokens {
            Some(n) => Value::int(i64::try_from(n).ok()?),
            None => Value::none(),
        };
        Value::record(vec![
            ("commitments", self.commitments.value()),
            ("memories", cap),
            ("sections", Value::list(names).ok()?),
        ])
        .ok()
    }

    /// The policy an append carries: `None` for an operation without one, for which the host
    /// builds the native message.
    ///
    /// # Errors
    ///
    /// `Invalid` when the argument is not a policy.
    #[must_use]
    pub fn from_operation(op: &Operation) -> Option<Result<ContextPolicy, HostError>> {
        if !applies(&op.builtin) {
            return None;
        }
        let (_, value) = op.args.iter().find(|(name, _)| &**name == ARGUMENT)?;
        Some(ContextPolicy::parse(value).map_err(invalid))
    }

    fn parse(v: &Value) -> Result<ContextPolicy, String> {
        let list = |name: &str| given(v, name).and_then(|x| x.elements());
        let sections = list("sections")
            .ok_or("a section policy has no sections")?
            .iter()
            .map(|s| s.as_text().and_then(Section::named))
            .collect::<Option<Vec<_>>>()
            .ok_or("a section policy names an unknown section")?;
        let keys = list("commitments")
            .ok_or("a section policy lists its commitment keys")?
            .iter()
            .map(|k| k.as_text().map(Arc::from))
            .collect::<Option<Vec<Arc<str>>>>()
            .ok_or("a section policy's commitment key is not text")?;
        Ok(ContextPolicy {
            sections: checked(sections)?,
            memory_tokens: given(v, "memories").map(|n| cap(&n)).transpose()?,
            commitments: KeySet::of(keys),
        })
    }

    /// The message's blocks in the policy's order: only the sections it names, the memories cut
    /// to its cap by `count`, and empty blocks left out.
    ///
    /// # Errors
    ///
    /// `Invalid` when there is no manifest: a turn is never assembled without one.
    pub fn assemble(
        &self,
        blocks: &Blocks,
        count: impl Fn(&str) -> u64,
    ) -> Result<Vec<(Section, String)>, HostError> {
        if blocks.manifest.trim().is_empty() {
            return Err(invalid("no manifest to assemble the message with"));
        }
        let text = |section: Section| match section {
            Section::Manifest => blocks.manifest.clone(),
            Section::Memories => self.within_cap(&blocks.memories, &count),
            Section::Commitments => blocks.commitments.join("\n"),
            Section::Pins => blocks.pins.join("\n"),
            Section::Turn => blocks.turn.clone(),
        };
        Ok(self
            .sections
            .iter()
            .map(|&section| (section, text(section)))
            .filter(|(_, text)| !text.is_empty())
            .collect())
    }

    fn within_cap(&self, memories: &[String], count: &impl Fn(&str) -> u64) -> String {
        let Some(cap) = self.memory_tokens else {
            return memories.join("\n");
        };
        let mut used = 0u64;
        let kept: Vec<&str> = memories
            .iter()
            .map(String::as_str)
            .take_while(|memory| {
                used = used.saturating_add(count(memory));
                used <= cap
            })
            .collect();
        kept.join("\n")
    }
}

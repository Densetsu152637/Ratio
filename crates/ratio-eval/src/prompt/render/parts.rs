//! Rendered message parts and their payload-free canonical form.

use std::fmt::Write as _;

use crate::labels::Labels;
use crate::value::Image;

/// A message's role.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
}

impl Role {
    /// The role as the wire form writes it.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Role::System => "system",
            Role::User => "user",
            Role::Assistant => "assistant",
            Role::Tool => "tool",
        }
    }

    pub(crate) fn named(s: &str) -> Option<Role> {
        Some(match s {
            "system" => Role::System,
            "user" => Role::User,
            "assistant" => Role::Assistant,
            "tool" => Role::Tool,
            _ => return None,
        })
    }
}

/// One rendered section.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Part {
    /// The section it came from (`data`, `instruct`, …; `repair` for a repair's data).
    pub section: &'static str,
    /// The text of a text part. Attachment parts hold an empty string.
    pub text: String,
    /// The binary payload of an image section.
    pub image: Option<Image>,
    /// The program's own trusted text (`false`: framed data, another agent's task, a prior
    /// turn).
    pub trusted: bool,
    /// The labels of every value it was rendered from.
    pub labels: Labels,
}

impl Part {
    pub(super) fn payload_len(&self) -> usize {
        self.text.len() + self.image.as_ref().map_or(0, |image| image.bytes().len())
    }
}

/// A rendered message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    pub role: Role,
    pub parts: Vec<Part>,
}

impl Message {
    /// The message's text: its parts joined with blank lines.
    #[must_use]
    pub fn text(&self) -> String {
        join(&self.parts)
    }

    /// The union of the labels of every part.
    #[must_use]
    pub fn labels(&self) -> Labels {
        self.parts.iter().fold(Labels::NONE, |l, p| l | p.labels)
    }
}

pub(super) fn join(parts: &[Part]) -> String {
    let mut out = String::new();
    for (i, p) in parts.iter().filter(|p| p.image.is_none()).enumerate() {
        if i > 0 {
            out.push_str("\n\n");
        }
        out.push_str(&p.text);
    }
    out
}

/// What a request sends: the system message, then the prior messages and the final user
/// message, in order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Rendered {
    pub system: Vec<Part>,
    pub messages: Vec<Message>,
}

impl Rendered {
    /// The system message's text: its parts joined with blank lines.
    #[must_use]
    pub fn system_text(&self) -> String {
        join(&self.system)
    }

    /// Every part's text, the system parts first, joined with blank lines.
    #[must_use]
    pub fn all_text(&self) -> String {
        let mut out = String::new();
        for p in self.parts().filter(|p| p.image.is_none()) {
            if !out.is_empty() {
                out.push_str("\n\n");
            }
            out.push_str(&p.text);
        }
        out
    }

    /// The labels of every part.
    #[must_use]
    pub fn labels(&self) -> Labels {
        self.messages
            .iter()
            .fold(join_labels(&self.system), |l, m| l | m.labels())
    }

    /// The bytes of text it holds.
    #[must_use]
    pub fn len(&self) -> usize {
        self.parts().map(|p| p.text.len()).sum()
    }

    fn parts(&self) -> impl Iterator<Item = &Part> {
        self.system
            .iter()
            .chain(self.messages.iter().flat_map(|m| m.parts.iter()))
    }

    /// Whether a request contains image attachments.
    #[must_use]
    pub fn has_images(&self) -> bool {
        self.parts().any(|p| p.image.is_some())
    }

    /// Bytes of text and encoded images in the request.
    pub(super) fn payload_len(&self) -> usize {
        self.parts().map(Part::payload_len).sum()
    }

    /// Whether there is no text or attachment content.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0 && !self.has_images()
    }

    /// The final user message (the last message, when it is the user's).
    pub(crate) fn user_mut(&mut self) -> &mut Message {
        if self.messages.last().is_none_or(|m| m.role != Role::User) {
            self.messages.push(Message {
                role: Role::User,
                parts: Vec::new(),
            });
        }
        let last = self.messages.len() - 1;
        &mut self.messages[last]
    }

    /// The canonical form: compact JSON, `{"system":[parts],"messages":[{"role":…,"parts":[…]}]}`
    /// with each text part as `{"section":…,"trusted":…,"text":…}`. An image part has an
    /// `image` object with its MIME type, dimensions, and SHA-256 digest. Labels and image bytes
    /// are excluded.
    #[must_use]
    pub fn canonical(&self) -> String {
        let mut out = String::from("{\"system\":");
        parts_json(&self.system, &mut out);
        out.push_str(",\"messages\":[");
        for (i, m) in self.messages.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str("{\"role\":");
            crate::json::quote(m.role.name(), &mut out);
            out.push_str(",\"parts\":");
            parts_json(&m.parts, &mut out);
            out.push('}');
        }
        out.push_str("]}");
        out
    }

    /// `sha256:` and the hex digest of [`Rendered::canonical`] (`model.prompt_hash`).
    #[must_use]
    pub fn hash(&self) -> String {
        format!(
            "sha256:{}",
            ratio_check::hex(&ratio_check::sha256(self.canonical().as_bytes()))
        )
    }
}

fn join_labels(parts: &[Part]) -> Labels {
    parts.iter().fold(Labels::NONE, |l, p| l | p.labels)
}

fn parts_json(parts: &[Part], out: &mut String) {
    out.push('[');
    for (i, p) in parts.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str("{\"section\":");
        crate::json::quote(p.section, out);
        let _ = write!(out, ",\"trusted\":{}", p.trusted);
        if let Some(image) = &p.image {
            out.push_str(",\"image\":{\"mime\":");
            crate::json::quote(image.mime(), out);
            let _ = write!(
                out,
                ",\"width\":{},\"height\":{},\"sha256\":\"{}\"}}",
                image.width(),
                image.height(),
                image.sha256()
            );
        } else {
            out.push_str(",\"text\":");
            crate::json::quote(&p.text, out);
        }
        out.push('}');
    }
    out.push(']');
}

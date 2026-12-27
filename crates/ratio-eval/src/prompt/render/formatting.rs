use std::fmt::Write as _;

use ratio_ir::prompts::{EXAMPLE_INPUT, EXAMPLE_OUTPUT, FORMAT_HEAD, NOTE_PREFIX, STEPS_HEAD};

use super::{
    MAX_RENDERED_BYTES, Message, Part, RenderError, Rendered, Role, included_turn_label, prior_turn,
};
use crate::labels::Labels;
use crate::prompt::framing;

/// An `example` section's text.
#[must_use]
pub fn example_text(input: &str, output: &str) -> String {
    format!("{EXAMPLE_INPUT}\n{input}\n{EXAMPLE_OUTPUT}\n{output}")
}

/// A `steps` section's text: the heading and the numbered steps.
#[must_use]
pub fn steps_text(steps: &[String]) -> String {
    let mut t = String::from(STEPS_HEAD);
    for (i, step) in steps.iter().enumerate() {
        let _ = write!(t, "\n{}. {step}", i + 1);
    }
    t
}

/// A `note` section's text.
#[must_use]
pub fn note_text(note: &str) -> String {
    format!("{NOTE_PREFIX}{note}")
}

/// A `format` section's text: the heading and the schema.
#[must_use]
pub fn format_text(schema: &str) -> String {
    format!("{FORMAT_HEAD}\n{schema}")
}

/// A section of text, for rendering without a program (the framing vectors, and an engine
/// checking its own helpers against them).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Plain {
    System(String),
    Instruct(String),
    /// A `task` of `Str` or `UserText`: unframed.
    Task(String),
    /// A `task` that is a `Brief` from elsewhere: framed.
    Brief(String),
    Data {
        label: String,
        text: String,
    },
    Example(String, String),
    Steps(Vec<String>),
    Note(String),
    /// A `format` section, by its schema text.
    Format(String),
    /// A prior message of a `context` section.
    Context(Role, String),
    /// A message of an included prompt's `context` section: framed as data, in place.
    IncludedContext(Role, String),
}

/// Renders text sections by the rules [`super::Renderer`] follows (the same helpers, so the same
/// text).
///
/// # Errors
///
/// `Invalid` with no user content, or over the size limit.
pub fn render_plain(sections: &[Plain]) -> Result<Rendered, RenderError> {
    let mut out = Rendered::default();
    let mut size = 0usize;
    let mut tail: Vec<Part> = Vec::new();
    let mut prior: Vec<Message> = Vec::new();
    let mut part = |section: &'static str, text: String, trusted: bool| {
        size = size.saturating_add(text.len());
        Part {
            section,
            text,
            image: None,
            trusted,
            labels: Labels::NONE,
        }
    };
    for s in sections {
        match s {
            Plain::System(t) => out.system.push(part("system", t.clone(), true)),
            Plain::Instruct(t) => tail.push(part("instruct", t.clone(), true)),
            Plain::Task(t) => tail.push(part("task", t.clone(), true)),
            Plain::Brief(t) => tail.push(part("task", framing::frame_task(t), false)),
            Plain::Data { label, text } => {
                tail.push(part("data", framing::frame_data(label, text), false));
            }
            Plain::Example(a, b) => tail.push(part("example", example_text(a, b), true)),
            Plain::Steps(xs) => tail.push(part("steps", steps_text(xs), true)),
            Plain::Note(t) => tail.push(part("note", note_text(t), true)),
            Plain::Format(schema) => tail.push(part("format", format_text(schema), true)),
            Plain::Context(role, t) => {
                prior.push(prior_turn(*role, t.clone(), Labels::NONE));
            }
            Plain::IncludedContext(role, t) => tail.push(part(
                "context",
                framing::frame_data(included_turn_label(*role), t),
                false,
            )),
        }
    }
    let prior_size: usize = prior.iter().map(|m| m.parts[0].text.len()).sum();
    if size.saturating_add(prior_size) > MAX_RENDERED_BYTES {
        return Err(RenderError::Invalid(format!(
            "the rendered prompt is longer than {MAX_RENDERED_BYTES} bytes"
        )));
    }
    if tail.is_empty() {
        return Err(RenderError::Invalid(
            "a prompt with no user-message content".to_owned(),
        ));
    }
    out.messages = prior;
    out.messages.push(Message {
        role: Role::User,
        parts: tail,
    });
    Ok(out)
}

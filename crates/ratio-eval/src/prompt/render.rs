//! Rendering a `Prompt` into the messages a request sends (chapter 05, "Prompts are values").
//!
//! Sections render in written order into the final user message, except that `system`
//! sections go to the system message (joined with blank lines) and `context` sections become
//! prior messages before it. Every rendered part keeps whether it is the program's own trusted
//! text or framed data, and the labels of the values it came from, so a host can send trusted
//! and untrusted text in the channels each belongs to and the guard sees every secret.
//!
//! | Section | Renders as |
//! | --- | --- |
//! | `system` | its text (or a trusted prompt's text) in the system message |
//! | `instruct`, a `Str`/`UserText` `task` | the text, unframed |
//! | a `Brief` `task` | [`super::framing::frame_task`] |
//! | `data x as l` | [`super::framing::frame_data`]; non-text values as compact JSON |
//! | `example a -> b` | `Example input:`, `a`, `Example output:`, `b`, one per line |
//! | `steps [..]` | `Work through these steps in order:` and the numbered steps |
//! | `format T` | the format heading and `T`'s JSON Schema |
//! | `note x` | `Note: x` |
//! | `context t` | `t`'s messages, as prior turns |
//! | an included `context t` | each message framed as data, labelled with its role, in place |
//! | `image` | refused (`Unsupported`): no model card here takes images |
//!
//! An included prompt (an `include` section, or a built-in's `context: Prompt` argument) is
//! rendered by framing rule 6: its `context` sections are not prior turns but framed data in
//! the user message, so no text from a transcript can stand as a turn of its own.
//!
//! The parts of the final user message are joined with blank lines. A prompt with no user
//! content is `Invalid`. Rendering is deterministic, and [`Rendered::canonical`] is the text
//! [`Rendered::hash`] (`model.prompt_hash`) is taken over.

use std::fmt::Write as _;

use ratio_ir::SectionKind;
use ratio_ir::prompts::{EXAMPLE_INPUT, EXAMPLE_OUTPUT, FORMAT_HEAD, NOTE_PREFIX, STEPS_HEAD};

use super::framing;
use crate::labels::Labels;
use crate::prepare::Prepared;
use crate::value::{Repr, Section, Value};

/// The most a rendered request may hold, in bytes.
pub const MAX_RENDERED_BYTES: usize = crate::value::MAX_STR_BYTES;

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
    pub text: String,
    /// The program's own trusted text (`false`: framed data, another agent's task, a prior
    /// turn).
    pub trusted: bool,
    /// The labels of every value it was rendered from.
    pub labels: Labels,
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

fn join(parts: &[Part]) -> String {
    let mut out = String::new();
    for (i, p) in parts.iter().enumerate() {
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
        for p in self
            .system
            .iter()
            .chain(self.messages.iter().flat_map(|m| m.parts.iter()))
        {
            if !out.is_empty() {
                out.push_str(
                    "

",
                );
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
        self.system
            .iter()
            .chain(self.messages.iter().flat_map(|m| m.parts.iter()))
            .map(|p| p.text.len())
            .sum()
    }

    /// Whether there is no message.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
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
    /// with each part as `{"section":…,"trusted":…,"text":…}` (labels are not part of it:
    /// equal prompts hash equal whatever their secrecy).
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
        let _ = write!(out, ",\"trusted\":{},\"text\":", p.trusted);
        crate::json::quote(&p.text, out);
        out.push('}');
    }
    out.push(']');
}

/// Why a prompt does not render.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RenderError {
    /// `Invalid`: no user content, a malformed section, or over the size limit.
    Invalid(String),
    /// `Unsupported`: an image, or a conversation handle (stage 13's).
    Unsupported(String),
}

/// The renderer's state: what it has written, and the work it did (charged by the caller).
pub(crate) struct Renderer<'a> {
    p: &'a Prepared,
    pub out: Rendered,
    pub work: u64,
    size: usize,
    /// Rendering an included prompt: every `context` section is framed as data (rule 6), not
    /// only those an `include` section marked.
    included: bool,
}

impl<'a> Renderer<'a> {
    pub(crate) fn new(p: &'a Prepared) -> Renderer<'a> {
        Renderer {
            p,
            out: Rendered::default(),
            work: 0,
            size: 0,
            included: false,
        }
    }

    /// Continues an existing rendering (a repair appends to the request it repairs).
    pub(crate) fn from_rendered(p: &'a Prepared, out: Rendered) -> Renderer<'a> {
        let size = out.len();
        Renderer {
            p,
            out,
            work: 0,
            size,
            included: false,
        }
    }

    fn grow(&mut self, n: usize) -> Result<(), RenderError> {
        self.size = self.size.saturating_add(n);
        self.work = self.work.saturating_add(n as u64);
        if self.size > MAX_RENDERED_BYTES {
            return Err(RenderError::Invalid(format!(
                "the rendered prompt is longer than {MAX_RENDERED_BYTES} bytes"
            )));
        }
        Ok(())
    }

    fn room(&self) -> usize {
        MAX_RENDERED_BYTES.saturating_sub(self.size)
    }

    /// Adds a trusted part to the system message.
    pub(crate) fn system(&mut self, text: &str, labels: Labels) -> Result<(), RenderError> {
        self.grow(text.len())?;
        self.out.system.push(Part {
            section: "system",
            text: text.to_owned(),
            trusted: true,
            labels,
        });
        Ok(())
    }

    /// Adds a part to the final user message.
    pub(crate) fn user(
        &mut self,
        section: &'static str,
        text: String,
        trusted: bool,
        labels: Labels,
    ) -> Result<(), RenderError> {
        self.grow(text.len())?;
        self.out.user_mut().parts.push(Part {
            section,
            text,
            trusted,
            labels,
        });
        Ok(())
    }

    /// Adds a framed `data` block.
    pub(crate) fn data(
        &mut self,
        label: &str,
        text: &str,
        labels: Labels,
    ) -> Result<(), RenderError> {
        self.data_as("data", label, text, labels)
    }

    pub(crate) fn data_as(
        &mut self,
        section: &'static str,
        label: &str,
        text: &str,
        labels: Labels,
    ) -> Result<(), RenderError> {
        self.work = self.work.saturating_add(framing::defuse_work(text));
        let mut s = String::new();
        if !framing::frame_data_into(label, text, &mut s, self.room()) {
            return self.grow(usize::MAX);
        }
        self.user(section, s, false, labels)
    }

    /// Adds a value as framed data: text as is, anything else as compact JSON.
    pub(crate) fn data_value(&mut self, label: &str, v: &Value) -> Result<(), RenderError> {
        let labels = v.quick();
        if let Some(t) = v.as_text() {
            return self.data(label, t, labels);
        }
        let mut j = String::new();
        crate::json::write(self.p, v, &mut j);
        if crate::json::full(&j) {
            return self.grow(usize::MAX);
        }
        self.work = self.work.saturating_add(j.len() as u64);
        self.data(label, &j, labels)
    }

    /// Renders a prompt's sections into this request's user message, each part keeping its
    /// trust and labels (and the prompt value's own labels): its system text as trusted user
    /// text, and its `context` sections framed as data in place (rule 6, as for an `include`
    /// section: [`Renderer::context`]).
    pub(crate) fn include_prompt(&mut self, v: &Value) -> Result<(), RenderError> {
        let own = v.quick();
        let mut inner = Renderer::new(self.p);
        inner.included = true;
        inner.prompt(v)?;
        self.work = self.work.saturating_add(inner.work);
        for mut p in inner.out.system {
            p.labels |= own;
            p.section = "instruct";
            self.grow(p.text.len())?;
            self.out.user_mut().parts.push(p);
        }
        for m in inner.out.messages {
            for mut p in m.parts {
                p.labels |= own;
                if m.role == Role::User {
                    // Trusted text stays trusted, framed data (an included context's turns
                    // among it) stays as it was framed.
                    self.grow(p.text.len())?;
                    self.out.user_mut().parts.push(p);
                } else {
                    // No prior turn is left when every context is framed; fail closed if one
                    // ever is.
                    self.data_as("context", m.role.name(), &p.text, p.labels)?;
                }
            }
        }
        Ok(())
    }

    /// Adds a `format` part for the schema text.
    pub(crate) fn format(&mut self, schema: &str) -> Result<(), RenderError> {
        self.user("format", format_text(schema), true, Labels::NONE)
    }

    /// Renders the sections of a prompt value.
    pub(crate) fn prompt(&mut self, v: &Value) -> Result<(), RenderError> {
        let Repr::Prompt(pd) = &v.repr else {
            return match v.as_text() {
                // A text where a prompt is expected (`model.complete`'s text): trusted.
                Some(t) => self.user("instruct", t.to_owned(), true, v.labels()),
                None => Err(RenderError::Invalid("not a prompt".to_owned())),
            };
        };
        let own = v.labels();
        for s in &pd.sections {
            self.section(s, own)?;
        }
        Ok(())
    }

    /// Renders one section of a prompt whose own labels are `own`.
    pub(crate) fn section(&mut self, s: &Section, own: Labels) -> Result<(), RenderError> {
        {
            let labels = s.values.iter().fold(own, |l, x| l | x.quick());
            let text = |i: usize| s.values.get(i).and_then(Value::as_text);
            if let Some((_, ty)) = &s.format {
                return self.format_section(*ty);
            }
            match s.kind {
                SectionKind::System => self.system_section(s.values.first(), labels)?,
                SectionKind::Instruct | SectionKind::Task => {
                    let name = if s.kind == SectionKind::Task {
                        "task"
                    } else {
                        "instruct"
                    };
                    self.user(name, text(0).unwrap_or_default().to_owned(), true, labels)?;
                }
                SectionKind::TaskBrief => {
                    let t = text(0).unwrap_or_default();
                    self.work = self.work.saturating_add(framing::defuse_work(t));
                    let mut out = String::new();
                    if !framing::frame_task_into(t, &mut out, self.room()) {
                        return self.grow(usize::MAX);
                    }
                    self.user("task", out, false, labels)?;
                }
                SectionKind::Data => {
                    let label = text(1).unwrap_or("data").to_owned();
                    let x = s.values.first().cloned().unwrap_or_default();
                    let lab = s.values.get(1).map_or(Labels::NONE, Value::quick);
                    self.data_value(&label, &x.with_labels(own | lab))?;
                }
                SectionKind::Image => {
                    return Err(RenderError::Unsupported(
                        "an `image` section needs a model whose card says it takes images"
                            .to_owned(),
                    ));
                }
                SectionKind::Example => {
                    let t = example_text(text(0).unwrap_or_default(), text(1).unwrap_or_default());
                    self.user("example", t, true, labels)?;
                }
                SectionKind::Steps => {
                    let steps: Vec<String> = s
                        .values
                        .first()
                        .and_then(Value::elements)
                        .unwrap_or_default()
                        .iter()
                        .map(|x| x.as_text().unwrap_or_default().to_owned())
                        .collect();
                    self.user("steps", steps_text(&steps), true, labels)?;
                }
                SectionKind::Note => {
                    self.user("note", note_text(text(0).unwrap_or_default()), true, labels)?;
                }
                SectionKind::Context => {
                    let x = s.values.first().cloned().unwrap_or_default();
                    self.context(&x, labels, s.included || self.included)?;
                }
                // `include` was spliced when the prompt was built.
                SectionKind::Include | SectionKind::IncludeInline => {}
            }
        }
        Ok(())
    }

    /// A `format` section: the schema of its type, which must be resolved.
    fn format_section(&mut self, ty: Option<u32>) -> Result<(), RenderError> {
        let Some(ty) = ty else {
            return Err(RenderError::Invalid(
                "a `format` section whose type was not resolved".to_owned(),
            ));
        };
        let (schema, used) = crate::schema::schema_text(self.p, ty);
        self.work = self.work.saturating_add(used);
        let schema = schema.map_err(|f| RenderError::Invalid(format!("{f:?}")))?;
        self.format(&schema)
    }

    /// A `system` section: a text, or a trusted prompt as the system prompt (its whole text).
    fn system_section(&mut self, value: Option<&Value>, labels: Labels) -> Result<(), RenderError> {
        match value {
            Some(x) if matches!(x.repr, Repr::Prompt(_)) => {
                let mut inner = Renderer::new(self.p);
                inner.prompt_parts(x)?;
                self.work = self.work.saturating_add(inner.work);
                let mut all = inner.out.system;
                for m in inner.out.messages {
                    all.extend(m.parts);
                }
                // Only a trusted prompt may be a system prompt (the checker's rule, held here
                // too): nothing framed or prior reaches the system message.
                if all.iter().any(|p| !p.trusted) {
                    return Err(RenderError::Invalid(
                        "an untrusted prompt as a system prompt".to_owned(),
                    ));
                }
                let t = join(&all);
                self.system(&t, labels)
            }
            Some(x) => self.system(x.as_text().unwrap_or_default(), labels),
            None => Ok(()),
        }
    }

    /// The sections of a prompt (a nested one, without the no-content check).
    fn prompt_parts(&mut self, v: &Value) -> Result<(), RenderError> {
        self.prompt(v)
    }

    /// A transcript's messages, as prior turns (each keeps its text as recorded: untrusted
    /// texts in it are framed as they are there); or, for an included prompt's (`framed`),
    /// each message framed as data where the section was written, labelled with its role
    /// ([`included_turn_label`]; framing rule 6). Every message of a transcript is untrusted, so
    /// nothing of it stays unframed; a system message is framed once, as `system`.
    fn context(&mut self, t: &Value, labels: Labels, framed: bool) -> Result<(), RenderError> {
        let Some(items) = t.elements() else {
            return Err(RenderError::Unsupported(
                "a `context` section of a conversation handle needs the engine's conversations"
                    .to_owned(),
            ));
        };
        self.context_items(&items, labels, framed)
    }

    /// The messages `items` of a transcript, as [`Renderer::context`] renders them.
    pub(crate) fn context_items(
        &mut self,
        items: &[Value],
        labels: Labels,
        framed: bool,
    ) -> Result<(), RenderError> {
        // Prior turns go before the final user message.
        let pending = !framed
            && self
                .out
                .messages
                .last()
                .is_some_and(|m| m.role == Role::User);
        let tail = if pending {
            self.out.messages.pop()
        } else {
            None
        };
        for m in items {
            let role = m
                .field("role")
                .and_then(|r| variant_name(self.p, &r))
                .and_then(|n| Role::named(&n))
                .unwrap_or(Role::User);
            let text = m
                .field("text")
                .and_then(|x| x.as_text().map(str::to_owned))
                .unwrap_or_default();
            let l = labels | m.quick();
            if framed {
                self.data_as("context", included_turn_label(role), &text, l)?;
                continue;
            }
            if role == Role::System {
                self.work = self.work.saturating_add(framing::defuse_work(&text));
            }
            let turn = prior_turn(role, text, l);
            // The size counted is what the message holds, framed.
            self.grow(turn.parts.iter().map(|p| p.text.len()).sum())?;
            self.out.messages.push(turn);
        }
        if let Some(t) = tail {
            self.out.messages.push(t);
        }
        Ok(())
    }

    /// The rendering, refused when it has no user content.
    pub(crate) fn finish(self) -> Result<(Rendered, u64), RenderError> {
        let has_user = self
            .out
            .messages
            .last()
            .is_some_and(|m| m.role == Role::User && !m.parts.is_empty());
        if !has_user {
            return Err(RenderError::Invalid(
                "a prompt with no user-message content".to_owned(),
            ));
        }
        Ok((self.out, self.work))
    }
}

/// The label an included prompt's `context` message is framed under: its role's name.
#[must_use]
pub fn included_turn_label(role: Role) -> &'static str {
    role.name()
}

/// A prior turn of a `context` section: the message as recorded, untrusted. A transcript's
/// system message never reaches the system message: it becomes a prior user turn holding it
/// framed as data.
fn prior_turn(role: Role, text: String, labels: Labels) -> Message {
    let (role, text) = if role == Role::System {
        (Role::User, framing::frame_data("system", &text))
    } else {
        (role, text)
    };
    Message {
        role,
        parts: vec![Part {
            section: "context",
            text,
            trusted: false,
            labels,
        }],
    }
}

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

/// Renders text sections by the rules [`Renderer`] follows (the same helpers, so the same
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

/// A unit variant's name.
pub(crate) fn variant_name(p: &Prepared, v: &Value) -> Option<String> {
    let (e, i) = match &v.repr {
        Repr::Variant(e, i, _) => (*e, *i),
        Repr::VariantP(vd) => (vd.enum_, vd.index),
        _ => return None,
    };
    Some(
        p.enums
            .get(e as usize)?
            .variants
            .get(i as usize)?
            .name
            .to_string(),
    )
}

/// Renders a prompt value (the work it did is returned for the caller to charge).
///
/// # Errors
///
/// As [`RenderError`].
pub(crate) fn render(p: &Prepared, v: &Value) -> Result<(Rendered, u64), RenderError> {
    let mut r = Renderer::new(p);
    r.prompt(v)?;
    r.finish()
}

/// Renders a `Prompt` value to the messages and text a plain text request sends, without
/// sending anything: what `model.generate`, `generate_n`, `logprobs`, `model.stream` and
/// `model.render` render for it, by the same framing rules, so a host can show or snapshot a
/// harness's prompt. `p` is the prepared program the value came from. The result's
/// [`Rendered::hash`] is what `model.prompt_hash` returns for the same value.
///
/// It is not every request: a typed call (`generate_as`, `chat_as`) adds a `format` part for its
/// schema, a built-in that has prompt texts of its own (`model.judge`, `think.*`, ...) builds its
/// own request, and a repair changes the attempts after the first.
///
/// **Secrecy.** There is no frame here, so the interpreter's secrecy refusal at a model sink is
/// not applied. The result carries each part's labels ([`Rendered::labels`]); a host that
/// displays or stores it applies its own secrecy rule.
///
/// Rendering is pure and deterministic. It does not charge an evaluation's steps or heap: a
/// host bounds the value it passes (a `Prompt` is at most [`MAX_RENDERED_BYTES`] once rendered).
///
/// # Errors
///
/// [`RenderError::Invalid`] when `v` is not a prompt, holds no user content, is malformed or
/// renders over [`MAX_RENDERED_BYTES`]; [`RenderError::Unsupported`] for an image or a
/// conversation handle.
pub fn render_prompt(p: &Prepared, v: &Value) -> Result<Rendered, RenderError> {
    render(p, v).map(|(rendered, _work)| rendered)
}

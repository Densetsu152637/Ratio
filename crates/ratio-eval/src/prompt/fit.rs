//! The rule `model.fit` follows (chapter 05, "Fitting a prompt"): which parts of a prompt are
//! **units** (trimmable), in what order they go, and what the prompt is once some are gone.
//!
//! This module holds no effect: it is the fixed part of the rule, so the same counts always
//! give the same prompt. [`crate::model`]'s `fit` task asks the host for the counts and drives
//! a [`Plan`] with them.
//!
//! - **Units.** A `data`, `image` or `example` section is one unit; a `context` section is split
//!   into **turns**, a user message and the messages after it up to the next user message (a
//!   tool call is never parted from its result), and each turn is a unit. Messages before the
//!   first user message belong to the first turn. Every other section (`system`, `instruct`,
//!   every `task`, `format`, `steps`, `note`) is **required**: it is never trimmed, and with the
//!   framing it makes the **remainder**. Units are numbered in rendered order.
//! - **Priorities.** A section's priority is the one `model.prioritize` set, else 5 for `context`,
//!   `data` and `image` and 4 for `example`. A unit with a lower priority goes first.
//! - **Removal order.** Ascending priority; within one priority the `context` turns go first,
//!   oldest first, then the other units, last written first. With `summarize`, the last
//!   `keep_turns` turns of each `context` section are never removed.
//! - **Truncation.** A `data` section whose value is text may be cut instead of dropped, at the
//!   last line boundary the unit's own tokens-per-byte ratio says fits, with a marker line.

use ratio_ir::SectionKind;

use super::render::{RenderError, Rendered, Renderer, Role, variant_name};
use crate::heap::Heap;
use crate::labels::Labels;
use crate::plist::List;
use crate::prepare::Prepared;
use crate::value::{Fault, Repr, Section, Value};

/// The most units a prompt may have for `model.fit`.
pub const MAX_UNITS: usize = 512;

/// The highest priority.
pub const MAX_PRIORITY: i64 = 9;

/// The priority a section of `kind` has when `model.prioritize` set none.
#[must_use]
pub const fn default_priority(kind: SectionKind) -> u8 {
    match kind {
        SectionKind::Example => 4,
        _ => 5,
    }
}

/// How a unit was trimmed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum How {
    Dropped,
    Truncated,
    Summarised,
}

impl How {
    /// The name `TrimHow` and the tape's `fit` event give it.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            How::Dropped => "dropped",
            How::Truncated => "truncated",
            How::Summarised => "summarised",
        }
    }

    /// The reverse of [`How::name`].
    #[must_use]
    pub fn named(s: &str) -> Option<How> {
        Some(match s {
            "dropped" => How::Dropped,
            "truncated" => How::Truncated,
            "summarised" => How::Summarised,
            _ => return None,
        })
    }
}

/// What a unit is.
#[derive(Debug)]
pub(crate) enum Body {
    /// Messages `first..end` of a `context` section's transcript.
    Turn {
        first: usize,
        end: usize,
    },
    /// A `data` section: its label, its text when the value is text (the only kind that may be
    /// truncated), and the labels its text is rendered with.
    Data {
        label: String,
        raw: Option<String>,
        labels: Labels,
    },
    Example,
    Image,
}

/// What became of a unit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum State {
    Kept,
    Dropped,
    /// Cut to this text, `omitted` characters shorter.
    Truncated {
        raw: String,
        omitted: usize,
    },
}

/// One trimmable part of a prompt.
#[derive(Debug)]
pub(crate) struct Unit {
    /// Its number, in rendered order.
    pub index: usize,
    /// The section it belongs to.
    pub section: usize,
    pub body: Body,
    pub priority: u8,
    /// What it renders as now (the text a count is taken of).
    pub text: String,
    /// The labels of what it renders.
    pub labels: Labels,
    /// Never removed (the last `keep_turns` turns of a `context` section).
    pub protected: bool,
    pub state: State,
    /// Its count now, and before any trim.
    pub tokens: u64,
    pub tokens0: u64,
    /// The bytes of the text it renders from now (a truncated `data` text's own).
    pub raw_len: usize,
    /// The bytes of a `data` unit's framing: what it renders beyond its text.
    pub overhead: usize,
}

impl Unit {
    /// `Trim.kind`.
    #[must_use]
    pub(crate) fn kind(&self) -> &'static str {
        match self.body {
            Body::Turn { .. } => "context",
            Body::Data { .. } => "data",
            Body::Example => "example",
            Body::Image => "image",
        }
    }

    /// Whether a cut can replace dropping it.
    fn truncatable(&self) -> bool {
        matches!(self.body, Body::Data { raw: Some(_), .. })
    }

    fn is_turn(&self) -> bool {
        matches!(self.body, Body::Turn { .. })
    }
}

/// The units of a prompt, the remainder, the removal order, and what has been removed.
#[derive(Debug)]
pub(crate) struct Plan {
    pub units: Vec<Unit>,
    /// The required sections as they render (and their count).
    pub remainder: Rendered,
    pub remainder_tokens: u64,
    order: Vec<usize>,
    cursor: usize,
    /// The work rendering did (charged by the caller).
    pub work: u64,
}

/// The role of a transcript message.
fn role_of(p: &Prepared, m: &Value) -> Role {
    m.field("role")
        .and_then(|r| variant_name(p, &r))
        .and_then(|n| Role::named(&n))
        .unwrap_or(Role::User)
}

/// The turns of a transcript, as `first..end` ranges of its messages.
fn split_turns(p: &Prepared, items: &[Value]) -> Vec<(usize, usize)> {
    let mut starts: Vec<usize> = Vec::new();
    for (i, m) in items.iter().enumerate() {
        if i == 0 || role_of(p, m) == Role::User {
            starts.push(i);
        }
    }
    starts
        .iter()
        .enumerate()
        .map(|(n, &first)| (first, starts.get(n + 1).copied().unwrap_or(items.len())))
        .collect()
}

/// The marker line a cut leaves, for `n` omitted characters.
fn marker(n: usize) -> String {
    let t = ratio_ir::prompts::of("model.fit").map_or("", |b| b.text("omitted"));
    ratio_ir::prompts::fill(t, &[("n", &n.to_string())])
}

/// The text of a rendered unit.
fn text_of(r: &Renderer<'_>) -> String {
    r.out.all_text()
}

impl Plan {
    /// Splits `v` into units. With `keep` (`summarize`'s `keep_turns`), the last `keep` turns
    /// of each `context` section are protected; `estimate` says no image may be counted.
    ///
    /// # Errors
    ///
    /// A section that does not render, an `image` section (`Unsupported`; `Invalid` under an
    /// estimate), a `context` section that is a conversation handle, or more than
    /// [`MAX_UNITS`] units.
    #[allow(
        clippy::too_many_lines,
        reason = "validates and sizes every kind of section in one pass"
    )]
    pub(crate) fn new(
        p: &Prepared,
        v: &Value,
        keep: Option<usize>,
        estimate: bool,
    ) -> Result<Plan, RenderError> {
        let Repr::Prompt(pd) = &v.repr else {
            return Err(RenderError::Invalid("not a prompt".to_owned()));
        };
        let own = v.labels();
        let mut rem = Renderer::new(p);
        let mut units: Vec<Unit> = Vec::new();
        let mut work = 0u64;
        let too_many = || {
            RenderError::Invalid(format!(
                "`model.fit` takes a prompt of at most {MAX_UNITS} units (each `data`, `image` \
                 and `example` section, and each turn of a `context` section)"
            ))
        };
        for (si, s) in pd.sections.iter().enumerate() {
            let trimmable = s.format.is_none()
                && matches!(
                    s.kind,
                    SectionKind::Context
                        | SectionKind::Data
                        | SectionKind::Image
                        | SectionKind::Example
                );
            if !trimmable {
                rem.section(s, own)?;
                continue;
            }
            let priority = s
                .priority
                .unwrap_or_else(|| default_priority(s.kind))
                .clamp(1, 9);
            let labels = s.values.iter().fold(own, |l, x| l | x.quick());
            let unit = |body: Body, text: String, labels: Labels, units: &mut Vec<Unit>| {
                let (len, overhead) = match &body {
                    Body::Data { raw: Some(r), .. } => {
                        (r.len(), text.len().saturating_sub(r.len()))
                    }
                    _ => (text.len(), 0),
                };
                units.push(Unit {
                    index: units.len(),
                    section: si,
                    body,
                    priority,
                    text,
                    labels,
                    protected: false,
                    state: State::Kept,
                    tokens: 0,
                    tokens0: 0,
                    raw_len: len,
                    overhead,
                });
            };
            match s.kind {
                SectionKind::Context => {
                    let x = s.values.first().cloned().unwrap_or_default();
                    let Some(items) = x.elements() else {
                        return Err(RenderError::Unsupported(
                            "a `context` section of a conversation handle needs the engine's \
                             conversations"
                                .to_owned(),
                        ));
                    };
                    let turns = split_turns(p, &items);
                    let first_of_section = units.len();
                    for (first, end) in &turns {
                        if units.len() >= MAX_UNITS {
                            return Err(too_many());
                        }
                        let mut r = Renderer::new(p);
                        r.context_items(&items[*first..*end], labels, s.included)?;
                        work = work.saturating_add(r.work);
                        let l = r.out.labels();
                        unit(
                            Body::Turn {
                                first: *first,
                                end: *end,
                            },
                            text_of(&r),
                            l,
                            &mut units,
                        );
                    }
                    if let Some(k) = keep {
                        let n = units.len() - first_of_section;
                        for u in units
                            .iter_mut()
                            .skip(first_of_section + n.saturating_sub(k))
                        {
                            u.protected = true;
                        }
                    }
                }
                SectionKind::Data => {
                    if units.len() >= MAX_UNITS {
                        return Err(too_many());
                    }
                    let mut r = Renderer::new(p);
                    r.section(s, own)?;
                    work = work.saturating_add(r.work);
                    let x = s.values.first().cloned().unwrap_or_default();
                    let lab = s.values.get(1).map_or(Labels::NONE, Value::quick);
                    let label = s
                        .values
                        .get(1)
                        .and_then(Value::as_text)
                        .unwrap_or("data")
                        .to_owned();
                    let raw = x.as_text().map(str::to_owned);
                    let data_labels = x.clone().with_labels(own | lab).quick();
                    let l = r.out.labels();
                    unit(
                        Body::Data {
                            label,
                            raw,
                            labels: data_labels,
                        },
                        text_of(&r),
                        l,
                        &mut units,
                    );
                }
                SectionKind::Example | SectionKind::Image => {
                    if units.len() >= MAX_UNITS {
                        return Err(too_many());
                    }
                    if s.kind == SectionKind::Image && estimate {
                        return Err(RenderError::Invalid(
                            "an `image` section cannot be counted by `estimate`".to_owned(),
                        ));
                    }
                    let mut r = Renderer::new(p);
                    r.section(s, own)?;
                    work = work.saturating_add(r.work);
                    let body = if s.kind == SectionKind::Image {
                        Body::Image
                    } else {
                        Body::Example
                    };
                    let l = r.out.labels();
                    unit(body, text_of(&r), l, &mut units);
                }
                _ => {}
            }
        }
        work = work.saturating_add(rem.work);
        let mut order: Vec<usize> = (0..units.len()).filter(|i| !units[*i].protected).collect();
        order.sort_by_key(|&i| {
            let u = &units[i];
            let turn = u.is_turn();
            (
                u.priority,
                u8::from(!turn),
                // Context turns oldest first, the other units last written first.
                if turn { i } else { usize::MAX - i },
            )
        });
        Ok(Plan {
            units,
            remainder: rem.out,
            remainder_tokens: 0,
            order,
            cursor: 0,
            work,
        })
    }

    /// The count of everything still in the prompt (`extra` is the summary's).
    #[must_use]
    pub(crate) fn total(&self, extra: u64) -> u64 {
        self.units
            .iter()
            .filter(|u| u.state != State::Dropped)
            .fold(self.remainder_tokens.saturating_add(extra), |t, u| {
                t.saturating_add(u.tokens)
            })
    }

    /// The next unit in removal order, not yet used up.
    #[must_use]
    pub(crate) fn peek(&self) -> Option<usize> {
        self.order.get(self.cursor).copied()
    }

    /// The unit at the cursor is used up (dropped, or cut and kept).
    pub(crate) fn advance(&mut self) {
        self.cursor += 1;
    }

    pub(crate) fn drop_unit(&mut self, u: usize) {
        self.units[u].state = State::Dropped;
    }

    /// The dropped `context` turns, in rendered order.
    #[must_use]
    pub(crate) fn dropped_turns(&self) -> Vec<usize> {
        self.units
            .iter()
            .filter(|u| u.is_turn() && u.state == State::Dropped)
            .map(|u| u.index)
            .collect()
    }

    /// Whether the unit may be cut instead of dropped, `over` tokens being the excess.
    #[must_use]
    pub(crate) fn may_cut(&self, u: usize, over: u64) -> bool {
        let unit = &self.units[u];
        unit.truncatable() && over < unit.tokens
    }

    /// Cuts the text of `u` so that about `over` fewer tokens remain, at the last line boundary
    /// its own tokens-per-byte ratio says fits: the ratio is the unit's (its rendered bytes per
    /// counted token), its framing and the marker line are taken off what that allows. Returns
    /// the new text (the kept lines, the marker line) and the characters omitted; `None` when no
    /// line boundary is left to cut at.
    #[must_use]
    pub(crate) fn cut(&self, u: usize, over: u64) -> Option<(String, usize)> {
        let unit = &self.units[u];
        let Body::Data { raw: Some(raw), .. } = &unit.body else {
            return None;
        };
        let target = unit.tokens.saturating_sub(over);
        let allowed = unit.text.len() as u128 * u128::from(target) / u128::from(unit.tokens.max(1));
        let spend = unit.overhead as u128 + marker(raw.chars().count()).len() as u128 + 1;
        let limit = usize::try_from(allowed.saturating_sub(spend)).unwrap_or(usize::MAX);
        let mut end = limit.min(raw.len());
        while !raw.is_char_boundary(end) {
            end -= 1;
        }
        let at = raw[..end].rfind('\n').filter(|&at| at > 0)?;
        let omitted = raw[at..].chars().count();
        let mut out = raw[..at].to_owned();
        out.push('\n');
        out.push_str(&marker(omitted));
        Some((out, omitted))
    }

    /// What `u` renders as with its text replaced by `raw` (and the text a count is taken of).
    ///
    /// # Errors
    ///
    /// The unit's frame is too long.
    pub(crate) fn render_cut(
        &self,
        p: &Prepared,
        u: usize,
        raw: &str,
    ) -> Result<(String, u64), RenderError> {
        let Body::Data { label, labels, .. } = &self.units[u].body else {
            return Err(RenderError::Invalid("not a `data` unit".to_owned()));
        };
        let mut r = Renderer::new(p);
        r.data(label, raw, *labels)?;
        Ok((text_of(&r), r.work))
    }

    /// Records the cut of `u`, whose rendering now counts `tokens`.
    pub(crate) fn set_cut(
        &mut self,
        u: usize,
        raw: String,
        omitted: usize,
        text: String,
        tokens: u64,
    ) {
        let unit = &mut self.units[u];
        unit.raw_len = raw.len();
        unit.state = State::Truncated { raw, omitted };
        unit.text = text;
        unit.tokens = tokens;
    }

    /// The sections of the prompt `v` this plan was made of, as they are now: dropped units
    /// gone, a truncated `data` text cut, and `summary` (a transcript message) first among the
    /// kept turns of the first `context` section that lost a turn.
    ///
    /// # Errors
    ///
    /// A heap fault.
    pub(crate) fn build(
        &self,
        heap: &Heap,
        v: &Value,
        summary: Option<&Value>,
    ) -> Result<Vec<Section>, Fault> {
        let Repr::Prompt(pd) = &v.repr else {
            return Ok(Vec::new());
        };
        let mut by_section: Vec<Vec<&Unit>> = vec![Vec::new(); pd.sections.len()];
        for u in &self.units {
            by_section[u.section].push(u);
        }
        let summary_at = summary.and_then(|_| {
            self.units
                .iter()
                .find(|u| u.is_turn() && u.state == State::Dropped)
                .map(|u| u.section)
        });
        let mut out = Vec::with_capacity(pd.sections.len());
        let copy = |s: &Section, values: Box<[Value]>| -> Result<Section, Fault> {
            let mut c =
                Section::new(heap, s.kind, s.format.clone(), values)?.with_priority(s.priority);
            c.included = s.included;
            c.kept = s.kept;
            Ok(c)
        };
        for (si, s) in pd.sections.iter().enumerate() {
            let mine = &by_section[si];
            if mine.is_empty() {
                out.push(copy(s, s.values.clone())?);
                continue;
            }
            match s.kind {
                SectionKind::Context => {
                    let x = s.values.first().cloned().unwrap_or_default();
                    let items = x.elements().unwrap_or_default();
                    let mut kept: Vec<Value> = Vec::new();
                    if summary_at == Some(si)
                        && let Some(m) = summary
                    {
                        kept.push(m.clone());
                    }
                    for u in mine {
                        if let (Body::Turn { first, end }, true) =
                            (&u.body, u.state != State::Dropped)
                        {
                            kept.extend(items[*first..*end].iter().cloned());
                        }
                    }
                    if kept.is_empty() {
                        continue;
                    }
                    let list = Value::new_list(List::from_vec(heap, kept)?).with_labels(x.labels());
                    let mut values: Vec<Value> = s.values.to_vec();
                    values[0] = list;
                    out.push(copy(s, values.into_boxed_slice())?);
                }
                SectionKind::Data => match &mine[0].state {
                    State::Dropped => {}
                    State::Kept => out.push(copy(s, s.values.clone())?),
                    State::Truncated { raw, omitted } => {
                        let x = s.values.first().cloned().unwrap_or_default();
                        let mut values: Vec<Value> = s.values.to_vec();
                        values[0] = Value::new_text(heap, raw.clone())?.with_labels(x.labels());
                        let mut cut = copy(s, values.into_boxed_slice())?;
                        // What the cut left of the source's own text: the marker line and the
                        // newline before it are not (an earlier cut's length still holds).
                        let own = raw.len().saturating_sub(1 + marker(*omitted).len());
                        cut.kept = Some(s.kept.map_or(own, |k| k.min(own)));
                        out.push(cut);
                    }
                },
                _ => {
                    if mine[0].state != State::Dropped {
                        out.push(copy(s, s.values.clone())?);
                    }
                }
            }
        }
        Ok(out)
    }
}

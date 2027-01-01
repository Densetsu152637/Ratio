//! `model.example_pool`, `model.examples` and `model.examples_framed` (chapter 06, `model`;
//! chapter 05, "Dynamic examples"): dynamic few-shot examples, as tasks.
//!
//! **Pools are verified.** An example enters a pool only with the `Verified` that
//! `model.verify_example` binds to it: that built-in runs the example's checks (at least one,
//! all of which must pass) and returns the example with a digest of its `input`, `output` and
//! `tags`. `Verified` is an opaque type no program can write, spread, convert or decode, so a
//! pool of examples nobody checked cannot be built; as a second line, `model.example_pool` and
//! every selection check each example's digest against its own text (`Invalid`, naming the
//! example), before anything is embedded or scored, so an example edited after its checks
//! (or a record decoded from data) is refused too. A *clean* example, one whose output says
//! nothing is wrong (an empty or a "no problems" output), is an example like any other and
//! needs the same proof.
//!
//! **`model.example_pool`.** Embeds every example's `input` as one `model.embed` (the host's
//! batches of 16, admitted and taped as that call is) and keeps the vectors and the model.
//!
//! **`model.examples`.** Charges `1 + ⌈n·dim/64⌉` steps for scoring and `1 + ⌈n·log₂n/64⌉` for
//! selection before anything runs. With `similar` it embeds the query (one `model.embed`) and
//! scores each example that passes the `tags` filter by `vec.cosine` (the same bits); the `k`
//! best go in, best first, ties by pool index and a `NaN` last; with `diversity` above 0 they
//! are chosen greedily by maximal marginal relevance instead, `(1 − d)·sim(query) − d·max sim(
//! chosen)`, ties by pool index. With `tagged` the first `k` matches in pool order go in and
//! nothing is embedded. The choice is rendered, `ranked` with the most similar last (nearest
//! the task) or in pool order (always, for `tagged`), and recorded as one `select` event
//! ([`TaskStep::Select`]) that a replay compares with the choice it recomputed.
//!
//! **Labels.** The result carries the labels of the arguments, of the pool and of every example
//! examined, chosen or not: with `tags` each example's tags (each was tested, up to the `k`-th
//! match for `tagged`), with `similar` every scored example's input and vector, and the whole of
//! each example it renders.

use std::cmp::Ordering;
use std::sync::Arc;

use ratio_ir::SectionKind;

use super::ask::Ctx;
use super::util::{self, arg, invalid, rec};
use super::{CallKind, Effect, ModelSpec};
use crate::builtins::vec::cosine_plain;
use crate::builtins::{Resume, SelectStep, Task, TaskStep};
use crate::error::RtError;
use crate::heap::{Charge, Heap};
use crate::labels::Labels;
use crate::machine::Cx;
use crate::ops::{log_work, steps_for};
use crate::tape::{MAX_POOL, MAX_SELECT, SelectRec};
use crate::value::{Fault, Section, Value};

/// One example of a pool, read.
struct Ex {
    /// The example record, as the program built it.
    rec: Value,
    input: String,
    output: String,
    tags: Vec<String>,
}

/// The engine's own key for the digests of `Verified`s: made once per process from one draw of
/// the operating system's randomness (the seed of `RandomState`, 64 bits) and the clock's
/// nanoseconds, and never written to a tape, a store or a log. That is not a cryptographic key
/// (the 64-bit draw is the strength, and the clock adds little), and does not need to be: the
/// threat is a digest that comes from a crafted tape or store, or is worked out by hand from an
/// example's text, not a reader of this process's memory. A `Verified` is minted, and checked,
/// under the process that runs the program, so such a digest does not authenticate. The price
/// is that a `Verified` does not outlive its process: a replay in another process re-runs
/// `model.verify_example`, and so its checks, which replay answers from the tape as it answers
/// any call, and gets a proof of its own; nothing a tape holds names a `Verified`.
fn engine_key() -> &'static [u8; 32] {
    use std::hash::{BuildHasher, Hasher};
    static KEY: std::sync::OnceLock<[u8; 32]> = std::sync::OnceLock::new();
    KEY.get_or_init(|| {
        let mut seed: Vec<u8> = Vec::with_capacity(24);
        seed.extend_from_slice(
            &std::collections::hash_map::RandomState::new()
                .build_hasher()
                .finish()
                .to_le_bytes(),
        );
        if let Ok(t) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
            seed.extend_from_slice(&t.as_nanos().to_le_bytes());
        }
        crate::builtins::blake3::hash(&seed)
    })
}

/// The digest (hex) a `Verified` binds an example to: its `input`, `output` and `tags`, each
/// length-prefixed, under the engine's key. Nothing else about the example counts, so a copy
/// with the same three fields verifies and any other does not.
fn example_digest(input: &str, output: &str, tags: &[String]) -> String {
    let mut b: Vec<u8> = engine_key().to_vec();
    let put = |b: &mut Vec<u8>, s: &str| {
        b.extend_from_slice(&(s.len() as u64).to_le_bytes());
        b.extend_from_slice(s.as_bytes());
    };
    put(&mut b, "ratio verified example 1");
    put(&mut b, input);
    put(&mut b, output);
    b.extend_from_slice(&(tags.len() as u64).to_le_bytes());
    for t in tags {
        put(&mut b, t);
    }
    ratio_check::hex(&crate::builtins::blake3::hash(&b))
}

/// Why an example is not verified, or `Ok` when its `Verified` binds its own fields.
fn verified(e: &Value, input: &str, output: &str, tags: &[String]) -> Result<(), String> {
    let Some(v) = e.field("verified").filter(|v| !v.is_none()) else {
        return Err("it carries no `Verified` (make one with `model.verify_example`)".to_owned());
    };
    if v.proof_digest() == Some(example_digest(input, output, tags).as_str()) {
        Ok(())
    } else {
        Err(
            "its `Verified` was made for other text (the example changed after it was checked)"
                .to_owned(),
        )
    }
}

/// The examples of `list`, each read and verified.
fn read_examples(c: &Ctx, list: &Value, labels: Labels) -> Result<Vec<Ex>, RtError> {
    let Some(items) = list.elements() else {
        return Err(invalid(c, "`examples` is a list of examples", labels));
    };
    if items.is_empty() {
        return Err(invalid(c, "a pool needs at least one example", labels));
    }
    if items.len() > MAX_POOL as usize {
        return Err(invalid(
            c,
            &format!("a pool holds at most {MAX_POOL} examples"),
            labels,
        ));
    }
    let mut out = Vec::with_capacity(items.len());
    for (i, e) in items.into_iter().enumerate() {
        if !matches!(&e.repr, crate::value::Repr::Record(_)) {
            return Err(invalid(
                c,
                &format!("example {i} is not a record"),
                labels | e.quick(),
            ));
        }
        let text = |name: &str| e.field(name).and_then(|v| v.as_text().map(str::to_owned));
        let (Some(input), Some(output)) = (text("input"), text("output")) else {
            return Err(invalid(
                c,
                &format!("example {i} is not an `Example` (`input` and `output` are text)"),
                labels | e.quick(),
            ));
        };
        let tags = match e.field("tags").filter(|t| !t.is_none()) {
            None => Vec::new(),
            Some(t) => {
                let items = t.elements();
                let tags: Option<Vec<String>> = items.and_then(|v| {
                    v.iter()
                        .map(|t| t.as_text().map(str::to_owned))
                        .collect::<Option<Vec<_>>>()
                });
                let Some(tags) = tags else {
                    return Err(invalid(
                        c,
                        &format!("example {i}'s `tags` are not a list of text"),
                        labels | e.quick(),
                    ));
                };
                tags
            }
        };
        verified(&e, &input, &output, &tags).map_err(|why| {
            invalid(
                c,
                &format!("example {i} is not verified: {why}; a pool takes only examples that passed their checks"),
                labels | e.quick(),
            )
        })?;
        out.push(Ex {
            rec: e,
            input,
            output,
            tags,
        });
    }
    Ok(out)
}

/// Validate the non-example fields of the structural `ExamplePool<S>` record.
fn validate_pool_fields(c: &Ctx, pool: &Value, labels: Labels) -> Result<(), RtError> {
    if !matches!(&pool.repr, crate::value::Repr::Record(_)) {
        return Err(invalid(
            c,
            "an example pool is a record",
            labels | pool.quick(),
        ));
    }
    if let Some(model) = pool.field("model").filter(|value| !value.is_none())
        && model.as_text().is_none()
    {
        return Err(invalid(
            c,
            "an example pool's `model` is text",
            labels | model.quick(),
        ));
    }
    if let Some(vectors) = pool.field("vectors").filter(|value| !value.is_none())
        && read_vectors(&vectors).is_none()
    {
        return Err(invalid(
            c,
            "an example pool's `vectors` is a list of float vectors",
            labels | vectors.quick(),
        ));
    }
    Ok(())
}

fn carries_trusted_prompt(framed: bool, checked_result: bool, pool_validated: bool) -> bool {
    !framed && checked_result && pool_validated
}

/// A list of vectors, read as floats: `Some(rows)` when it is a list of lists of floats.
fn read_vectors(v: &Value) -> Option<Vec<Vec<f64>>> {
    v.elements()?
        .iter()
        .map(|row| {
            row.elements()?
                .iter()
                .map(Value::as_float)
                .collect::<Option<Vec<f64>>>()
        })
        .collect()
}

/// The digest (hex) of a pool: its examples, the model and the vectors, bit for bit.
fn pool_digest(exs: &[Ex], model: Option<&str>, vectors: Option<&[Vec<f64>]>) -> String {
    let mut b: Vec<u8> = Vec::new();
    let put = |b: &mut Vec<u8>, s: &str| {
        b.extend_from_slice(&(s.len() as u64).to_le_bytes());
        b.extend_from_slice(s.as_bytes());
    };
    put(&mut b, "ratio example pool 1");
    b.extend_from_slice(&(exs.len() as u64).to_le_bytes());
    put(&mut b, model.unwrap_or(""));
    for e in exs {
        put(&mut b, &e.input);
        put(&mut b, &e.output);
        b.extend_from_slice(&(e.tags.len() as u64).to_le_bytes());
        for t in &e.tags {
            put(&mut b, t);
        }
    }
    match vectors {
        None => b.push(0),
        Some(vs) => {
            b.push(1);
            for v in vs {
                b.extend_from_slice(&(v.len() as u64).to_le_bytes());
                for x in v {
                    b.extend_from_slice(&x.to_bits().to_le_bytes());
                }
            }
        }
    }
    ratio_check::hex(&crate::builtins::blake3::hash(&b))
}

/// The embedding request a task makes: `texts` as one `model.embed`, for `model`.
fn embed_effect(c: &Ctx, texts: Value, model: Option<Value>) -> TaskStep {
    TaskStep::Model(Box::new(Effect {
        builtin: Arc::from("model.embed"),
        args: vec![Some(texts), model],
        site: c.site,
        spec: Arc::new(ModelSpec::control(CallKind::Generate)),
    }))
}

// ---- model.verify_example ----

/// `model.verify_example(example, checks)`: runs `checks` (at least one) on `example`, all of
/// them, and returns the example with the `Verified` of its text when every one passed.
pub(crate) fn verify_example(
    cx: &mut Cx<'_>,
    args: &[Option<Value>],
) -> Result<Box<dyn Task>, RtError> {
    let bad = |cx: &Cx<'_>, msg: &str, l: Labels| {
        crate::error::raise(cx.p, crate::error::Kind::Invalid, msg, l, cx.loc)
    };
    let example = args.first().cloned().flatten().unwrap_or_default();
    let labels = example.quick();
    let (Some(input), Some(output)) = (
        example
            .field("input")
            .and_then(|v| v.as_text().map(str::to_owned)),
        example
            .field("output")
            .and_then(|v| v.as_text().map(str::to_owned)),
    ) else {
        return Err(bad(cx, "`model.verify_example` takes an `Example`", labels));
    };
    let tags: Option<Vec<String>> = match example.field("tags").filter(|t| !t.is_none()) {
        None => Some(Vec::new()),
        Some(t) => t.elements().and_then(|v| {
            v.iter()
                .map(|t| t.as_text().map(str::to_owned))
                .collect::<Option<Vec<_>>>()
        }),
    };
    let Some(tags) = tags else {
        return Err(bad(cx, "an example's `tags` are a list of text", labels));
    };
    let todo: Vec<Value> = args
        .get(1)
        .cloned()
        .flatten()
        .and_then(|c| c.elements())
        .unwrap_or_default();
    if todo.is_empty() {
        return Err(bad(
            cx,
            "`model.verify_example` needs at least one check: an example no check ran on proves nothing",
            labels,
        ));
    }
    Ok(Box::new(Verify {
        example,
        digest: example_digest(&input, &output, &tags),
        todo: todo.into(),
        current: None,
        failed: Vec::new(),
        labels,
    }))
}

#[derive(Debug)]
struct Verify {
    example: Value,
    digest: String,
    todo: std::collections::VecDeque<Value>,
    current: Option<Value>,
    failed: Vec<String>,
    labels: Labels,
}

/// Whether a check's answer is a pass: exactly `true`. A raise, `false` or any other value
/// (none, a number, text) is a failure.
fn passes(v: &Value) -> bool {
    v.as_bool() == Some(true)
}

impl Verify {
    fn name(&mut self) -> String {
        self.current
            .take()
            .and_then(|c| c.field("name"))
            .and_then(|n| n.as_text().map(str::to_owned))
            .unwrap_or_default()
    }
}

impl Task for Verify {
    fn resume(&mut self, cx: &mut Cx<'_>, input: Resume) -> Result<TaskStep, RtError> {
        match input {
            Resume::Value(v) => {
                self.labels |= v.quick();
                let name = self.name();
                if !passes(&v) {
                    self.failed.push(name);
                }
            }
            Resume::Raised(e) => {
                self.labels |= e.value.quick();
                let name = self.name();
                self.failed.push(name);
            }
            Resume::RefinementBegan(_) => {
                return Err(crate::error::raise(
                    cx.p,
                    crate::error::Kind::Invalid,
                    "a refinement begin resumed an unrelated task",
                    Labels::NONE,
                    cx.loc,
                ));
            }
            Resume::Start | Resume::Charged => {}
        }
        if let Some(c) = self.todo.pop_front() {
            let run = c.field("run").unwrap_or_default();
            self.current = Some(c);
            return Ok(TaskStep::Call(run, vec![self.example.clone()]));
        }
        let heap = cx.heap;
        let fault =
            |cx: &Cx<'_>, f: Fault, l: Labels| crate::machine::fault_pub(cx.p, f, l, cx.loc);
        if !self.failed.is_empty() {
            return Err(crate::error::raise(
                cx.p,
                crate::error::Kind::Invalid,
                &format!(
                    "the example did not pass its checks: {}",
                    self.failed
                        .iter()
                        .map(|n| format!("`{n}`"))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                self.labels,
                cx.loc,
            ));
        }
        let get = |n: &str| self.example.field(n).unwrap_or_default();
        let proof =
            Value::verified(heap, self.digest.clone()).map_err(|f| fault(cx, f, self.labels))?;
        let out = rec(
            heap,
            vec![
                ("input", get("input")),
                ("output", get("output")),
                ("tags", get("tags")),
                ("verified", proof),
            ],
        )
        .map_err(|f| fault(cx, f, self.labels))?;
        Ok(TaskStep::Done(out.with_labels(self.labels)))
    }

    fn catches(&self) -> bool {
        true
    }
}

// ---- model.example_pool ----

#[derive(Debug)]
enum PoolSt {
    Begin,
    Paying,
    Awaiting,
    Over,
}

/// `model.example_pool`.
#[derive(Debug)]
pub(crate) struct Pool {
    c: Ctx,
    heap: Heap,
    list: Value,
    inputs: Vec<Value>,
    model: Option<Value>,
    model_name: Option<String>,
    labels: Labels,
    st: PoolSt,
}

/// Starts `model.example_pool`: every example read and verified, before anything is embedded.
///
/// # Errors
///
/// `Invalid`: no example, more than 10,000, an example without a passed check report, `model`
/// naming no model.
pub(crate) fn start_pool(c: Ctx, heap: &Heap) -> Result<Box<dyn Task>, RtError> {
    let labels = util::args_labels(&c.args);
    let list = arg(&c, "examples")
        .ok_or_else(|| invalid(&c, "`model.example_pool` without its examples", labels))?;
    let exs = read_examples(&c, &list, labels)?;
    let model = arg(&c, "model").filter(|m| !m.is_none());
    let model_name = match &model {
        None => None,
        Some(m) => Some(crate::host::bridge::model_name(m).ok_or_else(|| {
            invalid(
                &c,
                "`model.example_pool`'s `model` must name a model (a name or `ModelRef.Named`)",
                m.quick(),
            )
        })?),
    };
    let inputs = exs
        .iter()
        .filter_map(|e| e.rec.field("input"))
        .collect::<Vec<_>>();
    Ok(Box::new(Pool {
        c,
        heap: heap.clone(),
        list,
        inputs,
        model,
        model_name,
        labels,
        st: PoolSt::Begin,
    }))
}

impl Pool {
    fn fault(&self, f: Fault) -> RtError {
        util::fault(&self.c, f, self.labels)
    }

    fn invalid(&self, msg: &str) -> RtError {
        invalid(&self.c, msg, self.labels)
    }

    fn finish(&mut self, answer: &Value) -> Result<TaskStep, RtError> {
        self.labels |= answer.quick();
        let n = self.inputs.len();
        let rows = answer.elements().unwrap_or_default();
        if rows.len() != n {
            return Err(self.invalid(&format!("the host embedded {} of {n} examples", rows.len())));
        }
        let vectors = read_vectors(answer)
            .ok_or_else(|| self.invalid("the host's embeddings are not lists of floats"))?;
        let dim = vectors.first().map_or(0, Vec::len);
        if vectors.iter().any(|v| v.len() != dim) {
            return Err(self.invalid("the host's embeddings have different sizes"));
        }
        let model = match &self.model_name {
            Some(m) => Value::new_text(&self.heap, m.clone()).map_err(|f| self.fault(f))?,
            None => Value::none(),
        };
        let v = rec(
            &self.heap,
            vec![
                ("examples", self.list.clone()),
                ("vectors", answer.clone()),
                ("model", model),
            ],
        )
        .map_err(|f| self.fault(f))?;
        self.st = PoolSt::Over;
        Ok(TaskStep::Done(v.with_labels(self.labels)))
    }
}

impl Task for Pool {
    fn resume(&mut self, cx: &mut Cx<'_>, input: Resume) -> Result<TaskStep, RtError> {
        let st = std::mem::replace(&mut self.st, PoolSt::Over);
        match (st, input) {
            (PoolSt::Begin, Resume::Start) => {
                self.st = PoolSt::Paying;
                let work = self.list.weight();
                Ok(TaskStep::Charge(steps_for(work)))
            }
            (PoolSt::Paying, Resume::Charged) => {
                let items = crate::plist::List::from_vec(cx.heap, self.inputs.clone())
                    .map_err(|f| self.fault(f))?;
                self.st = PoolSt::Awaiting;
                Ok(embed_effect(
                    &self.c,
                    Value::new_list(items),
                    self.model.clone(),
                ))
            }
            (PoolSt::Awaiting, Resume::Value(v)) => self.finish(&v),
            (_, Resume::Raised(mut e)) => {
                e.value = e.value.with_labels(self.labels);
                Err(e)
            }
            _ => Err(self.invalid("`model.example_pool` resumed out of order")),
        }
    }

    fn catches(&self) -> bool {
        true
    }
}

// ---- model.examples, model.examples_framed ----

/// How a selection chooses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum By {
    Similar,
    Tagged,
}

/// The order a selection renders in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Order {
    Ranked,
    Pool,
}

#[derive(Debug)]
enum SelSt {
    Begin,
    Paying,
    AwaitQuery,
    AwaitRecord,
    Over,
}

/// `model.examples` and `model.examples_framed`.
pub(crate) struct Select {
    c: Ctx,
    heap: Heap,
    framed: bool,
    trusted_result: bool,
    exs: Vec<Ex>,
    /// The pool's vectors, one row per example (`similar` only).
    vectors: Option<Vec<Vec<f64>>>,
    /// Their values, for labels.
    vector_values: Vec<Value>,
    pool_model: Option<Value>,
    pool_labelled: bool,
    digest: String,
    query: Value,
    k: usize,
    by: By,
    order: Order,
    diversity: f64,
    tags: Vec<String>,
    /// The labels of what has been examined so far.
    labels: Labels,
    work: u64,
    /// The indexes chosen, in rendering order, once decided.
    chosen: Vec<u32>,
    /// Held for the vectors read into memory.
    _charge: Option<Charge>,
    st: SelSt,
}

impl std::fmt::Debug for Select {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Select")
            .field("framed", &self.framed)
            .field("n", &self.exs.len())
            .field("k", &self.k)
            .field("st", &self.st)
            .finish_non_exhaustive()
    }
}

/// A name of an enum value the call was given, or `default` when it was left out.
fn variant(c: &Ctx, name: &str, allowed: &[&str], default: &str) -> Result<String, RtError> {
    let Some(v) = arg(c, name).filter(|v| !v.is_none()) else {
        return Ok(default.to_owned());
    };
    match util::variant_of(&c.p, &v) {
        Some((_, n, _)) if allowed.contains(&n.as_str()) => Ok(n),
        _ => Err(invalid(
            c,
            &format!("`{name}` is one of {}", allowed.join(", ")),
            v.quick(),
        )),
    }
}

/// The pool and the query of `model.examples`, each checked.
fn pool_and_query(c: &Ctx, framed: bool, labels: Labels) -> Result<(Value, Value), RtError> {
    let name = if framed {
        "model.examples_framed"
    } else {
        "model.examples"
    };
    let pool = arg(c, "pool")
        .filter(|p| p.field("examples").is_some())
        .ok_or_else(|| invalid(c, &format!("`{name}` takes an example pool"), labels))?;
    let query = arg(c, "query")
        .filter(|q| q.as_text().is_some())
        .ok_or_else(|| invalid(c, &format!("`{name}` takes a query text"), labels))?;
    Ok((pool, query))
}

/// The options of `model.examples`, validated in the spec's order.
struct SelectOptions {
    k: usize,
    by: By,
    order: Order,
    diversity: f64,
    tags: Vec<String>,
}

fn select_options(c: &Ctx, labels: Labels) -> Result<SelectOptions, RtError> {
    let k = match arg(c, "k").filter(|k| !k.is_none()) {
        None => 3,
        Some(k) => match k.as_int() {
            Some(n) if (0..=i64::from(MAX_SELECT)).contains(&n) => usize::try_from(n).unwrap_or(0),
            _ => {
                return Err(invalid(
                    c,
                    &format!("`k` must be from 0 to {MAX_SELECT}"),
                    labels,
                ));
            }
        },
    };
    let by = match variant(c, "by", &["similar", "tagged"], "similar")?.as_str() {
        "tagged" => By::Tagged,
        _ => By::Similar,
    };
    let order = match variant(c, "order", &["ranked", "pool"], "ranked")?.as_str() {
        "pool" => Order::Pool,
        _ => Order::Ranked,
    };
    let diversity = match arg(c, "diversity").filter(|d| !d.is_none()) {
        None => 0.0,
        Some(d) => match d.as_float() {
            Some(x) if x.is_finite() && (0.0..=1.0).contains(&x) => x,
            _ => return Err(invalid(c, "`diversity` must be from 0 to 1", labels)),
        },
    };
    let tags = match arg(c, "tags").filter(|t| !t.is_none()) {
        None => Vec::new(),
        Some(t) => t
            .elements()
            .and_then(|v| {
                v.iter()
                    .map(|t| t.as_text().map(str::to_owned))
                    .collect::<Option<Vec<_>>>()
            })
            .ok_or_else(|| invalid(c, "`tags` is a list of text", labels))?,
    };
    Ok(SelectOptions {
        k,
        by,
        order,
        diversity,
        tags,
    })
}

/// A pool's vectors as rows, their values, the heap charge for them and their labels.
type LoadedVectors = (Vec<Vec<f64>>, Vec<Value>, crate::heap::Charge, Labels);

/// The vectors `by: similar` selects with: verified one per example and of one size, and
/// charged. `None` when the selection is not by similarity.
fn load_vectors(
    c: &Ctx,
    heap: &Heap,
    vectors: Option<&Value>,
    by: By,
    n: usize,
    labels: Labels,
) -> Result<Option<LoadedVectors>, RtError> {
    match (vectors, by) {
        (Some(vs), By::Similar) => {
            let rows = read_vectors(vs)
                .ok_or_else(|| invalid(c, "the pool's `vectors` are lists of floats", labels))?;
            if rows.len() != n {
                return Err(invalid(
                    c,
                    &format!("the pool has {} vectors for {n} examples", rows.len()),
                    labels,
                ));
            }
            let dim = rows.first().map_or(0, Vec::len);
            if rows.iter().any(|r| r.len() != dim) {
                return Err(invalid(
                    c,
                    "the pool's vectors have different sizes",
                    labels,
                ));
            }
            let charge = heap
                .alloc((n as u64).saturating_mul(dim as u64).saturating_mul(8))
                .map_err(|_| util::fault(c, Fault::Heap, labels))?;
            Ok(Some((
                rows,
                vs.elements().unwrap_or_default(),
                charge,
                vs.labels(),
            )))
        }
        (None, By::Similar) => Err(invalid(
            c,
            "`by: similar` needs a pool with vectors (build it with `model.example_pool`)",
            labels,
        )),
        _ => Ok(None),
    }
}

/// Starts `model.examples` (`framed`: `model.examples_framed`): its arguments, the pool and its
/// verification checked before anything is scored.
///
/// # Errors
///
/// `Invalid`: `k` outside 0..=16; `diversity` outside 0..=1; a pool of no example or more than
/// 10,000; an example without a passed check report; `similar` on a pool without vectors, or
/// whose vectors are not one per example or not of one size; `by`, `order` not the enums.
pub(crate) fn start_select(
    c: Ctx,
    heap: &Heap,
    framed: bool,
    trusted_prompt_result: bool,
) -> Result<Box<dyn Task>, RtError> {
    let labels = util::args_labels(&c.args);
    let (pool, query) = pool_and_query(&c, framed, labels)?;
    let SelectOptions {
        k,
        by,
        order,
        diversity,
        tags,
    } = select_options(&c, labels)?;
    // The pool's own labels, not those of everything in it: what is examined adds its own.
    let mut examined = labels_of_args_but_pool(&c) | pool.labels();
    let list = pool
        .field("examples")
        .ok_or_else(|| invalid(&c, "a pool without its `examples`", labels))?;
    examined |= list.labels();
    let exs = read_examples(&c, &list, labels)?;
    validate_pool_fields(&c, &pool, labels)?;
    let trusted_result = carries_trusted_prompt(framed, trusted_prompt_result, true);
    let n = exs.len();
    let vectors_value = pool.field("vectors").filter(|v| !v.is_none());
    let (vectors, vector_values, charge) =
        match load_vectors(&c, heap, vectors_value.as_ref(), by, n, labels)? {
            Some((rows, values, charge, seen)) => {
                examined |= seen;
                (Some(rows), values, Some(charge))
            }
            None => (None, Vec::new(), None),
        };
    // The digest covers the vectors when there are any, whatever `by` is.
    let all_rows = vectors_value.as_ref().and_then(read_vectors);
    let pool_model = pool.field("model").filter(|m| !m.is_none());
    let digest = pool_digest(
        &exs,
        pool_model.as_ref().and_then(|m| m.as_text()),
        all_rows.as_deref(),
    );
    let dim = vectors.as_ref().and_then(|v| v.first()).map_or(0, Vec::len) as u64;
    let nn = n as u64;
    let work = list
        .weight()
        .saturating_add(nn.saturating_mul(dim))
        .saturating_add(nn.saturating_mul(log_work(nn).max(1)));
    Ok(Box::new(Select {
        heap: heap.clone(),
        framed,
        trusted_result,
        exs,
        vectors,
        vector_values,
        pool_model,
        pool_labelled: !pool.quick().is_empty(),
        digest,
        query,
        k,
        by,
        order,
        diversity,
        tags,
        labels: examined,
        work,
        chosen: Vec::new(),
        _charge: charge,
        st: SelSt::Begin,
        c,
    }))
}

/// The labels of every argument but the pool.
fn labels_of_args_but_pool(c: &Ctx) -> Labels {
    let at = crate::host::bridge::traits(&c.builtin)
        .and_then(|t| t.params.iter().position(|p| &**p == "pool"));
    let mut l = Labels::NONE;
    for (i, v) in c.args.iter().enumerate() {
        if Some(i) != at
            && let Some(v) = v
        {
            l |= v.quick();
        }
    }
    l
}

/// Best score first, a `NaN` last, ties by pool index (as `vec.top_k`).
fn rank(a: &(usize, f64), b: &(usize, f64)) -> Ordering {
    match (a.1.is_nan(), b.1.is_nan()) {
        (true, true) => Ordering::Equal,
        (true, false) => Ordering::Greater,
        (false, true) => Ordering::Less,
        (false, false) => b.1.partial_cmp(&a.1).unwrap_or(Ordering::Equal),
    }
    .then(a.0.cmp(&b.0))
}

/// The pool indexes of the `k` best of `scored` (pool index, similarity to the query), best
/// first. With `diversity` above 0, greedily by maximal marginal relevance: each step takes the
/// example maximising `(1 − d)·sim − d·max cosine to those taken` (0 for the first; a `NaN`
/// similarity counts as the lowest), ties by pool index.
fn pick(scored: &[(usize, f64)], rows: &[Vec<f64>], k: usize, d: f64) -> Vec<usize> {
    if d <= 0.0 {
        let mut s = scored.to_vec();
        s.sort_by(rank);
        return s.into_iter().take(k).map(|x| x.0).collect();
    }
    let mut left: Vec<(usize, f64)> = scored.to_vec();
    left.sort_by_key(|x| x.0);
    let mut taken: Vec<usize> = Vec::new();
    while taken.len() < k && !left.is_empty() {
        let mut best: Option<(usize, f64)> = None;
        for (pos, (i, sim)) in left.iter().enumerate() {
            let mut near = 0.0f64;
            let mut first = true;
            for j in &taken {
                let c = cosine_plain(&rows[*i], &rows[*j]);
                if first || c > near {
                    near = c;
                    first = false;
                }
            }
            let mut score = (1.0 - d) * sim - d * near;
            if score.is_nan() {
                score = f64::NEG_INFINITY;
            }
            if best.is_none_or(|(_, b)| score > b) {
                best = Some((pos, score));
            }
        }
        let Some((pos, _)) = best else { break };
        taken.push(left.remove(pos).0);
    }
    taken
}

impl Select {
    fn fault(&self, f: Fault) -> RtError {
        util::fault(&self.c, f, self.labels)
    }

    fn invalid(&self, msg: &str) -> RtError {
        invalid(&self.c, msg, self.labels)
    }

    /// The examples that pass the `tags` filter (all when it is empty), and, for `tagged`, how
    /// many were tested before `k` were found.
    fn candidates(&self) -> (Vec<usize>, usize) {
        let n = self.exs.len();
        let mut out = Vec::new();
        for (i, e) in self.exs.iter().enumerate() {
            if self.tags.is_empty() || e.tags.iter().any(|t| self.tags.contains(t)) {
                out.push(i);
                if self.by == By::Tagged && out.len() == self.k {
                    return (out, i + 1);
                }
            }
        }
        (out, n)
    }

    /// Chooses from the query's embedding (`similar`) or the tags (`tagged`), and notes what was
    /// examined for the labels.
    fn decide(&mut self, query: Option<Vec<f64>>) {
        let (cands, tested) = self.candidates();
        if !self.tags.is_empty() {
            for e in &self.exs[..tested] {
                if let Some(t) = e.rec.field("tags") {
                    self.labels |= t.quick();
                }
            }
        }
        let picked: Vec<usize> = match (self.by, query) {
            (By::Tagged, _) => cands.iter().copied().take(self.k).collect(),
            (By::Similar, q) => {
                if let (Some(rows), Some(q)) = (&self.vectors, q) {
                    let mut scored = Vec::with_capacity(cands.len());
                    for i in &cands {
                        self.labels |= self
                            .vector_values
                            .get(*i)
                            .map_or(Labels::NONE, Value::quick);
                        if let Some(x) = self.exs[*i].rec.field("input") {
                            self.labels |= x.quick();
                        }
                        scored.push((*i, cosine_plain(&q, &rows[*i])));
                    }
                    pick(&scored, rows, self.k, self.diversity)
                } else {
                    Vec::new()
                }
            }
        };
        let mut order = picked;
        if self.by == By::Tagged || self.order == Order::Pool {
            order.sort_unstable();
        } else {
            // Best first from `pick`; the most similar goes last, nearest the task.
            order.reverse();
        }
        for i in &order {
            self.labels |= self.exs[*i].rec.quick();
        }
        self.chosen = order
            .into_iter()
            .map(|i| u32::try_from(i).unwrap_or(u32::MAX))
            .collect();
    }

    /// The prompt of the chosen examples.
    fn render(&self) -> Result<Value, RtError> {
        let heap = &self.heap;
        let mut sections: Vec<Section> = Vec::new();
        let section = |kind: SectionKind, values: Vec<Value>| {
            Section::new(heap, kind, None, values.into_boxed_slice()).map_err(|f| self.fault(f))
        };
        if self.framed && !self.chosen.is_empty() {
            let line = ratio_ir::prompts::of("model.examples_framed")
                .map_or("", |b| b.text("instruct"))
                .to_owned();
            let line = Value::new_text(heap, line).map_err(|f| self.fault(f))?;
            sections.push(section(SectionKind::Instruct, vec![line])?);
        }
        for (pos, i) in self.chosen.iter().enumerate() {
            let e = &self.exs[*i as usize].rec;
            let input = e.field("input").unwrap_or_default();
            let output = e.field("output").unwrap_or_default();
            if self.framed {
                for (what, v) in [("input", input), ("output", output)] {
                    let label = Value::new_text(heap, format!("example {} {what}", pos + 1))
                        .map_err(|f| self.fault(f))?;
                    sections.push(section(SectionKind::Data, vec![v, label])?);
                }
            } else {
                sections.push(section(SectionKind::Example, vec![input, output])?);
            }
        }
        Value::new_prompt(heap, sections, self.trusted_result).map_err(|f| self.fault(f))
    }

    /// The choice, as the tape records it.
    fn record(&mut self) -> TaskStep {
        self.st = SelSt::AwaitRecord;
        TaskStep::Select(Box::new(SelectStep {
            site: self.c.site,
            labelled: self.pool_labelled,
            rec: SelectRec {
                pool: self.digest.clone(),
                n: u32::try_from(self.exs.len()).unwrap_or(u32::MAX),
                chosen: self.chosen.clone(),
            },
        }))
    }

    /// Embeds the query, or decides at once (`tagged`, no candidates, `k` of 0).
    fn begin(&mut self) -> Result<TaskStep, RtError> {
        let (cands, _) = self.candidates();
        if self.by == By::Similar && self.k > 0 && !cands.is_empty() {
            let list = crate::plist::List::from_vec(&self.heap, vec![self.query.clone()])
                .map_err(|f| self.fault(f))?;
            self.st = SelSt::AwaitQuery;
            return Ok(embed_effect(
                &self.c,
                Value::new_list(list),
                self.pool_model.clone(),
            ));
        }
        self.labels |= self.query.quick();
        // Nothing to embed: `tagged`, or nothing to score or take.
        self.decide(None);
        Ok(self.record())
    }

    fn queried(&mut self, answer: &Value) -> Result<TaskStep, RtError> {
        self.labels |= answer.quick() | self.query.quick();
        let rows = read_vectors(answer)
            .filter(|r| r.len() == 1)
            .ok_or_else(|| self.invalid("the host's embedding of the query is not one vector"))?;
        let q = rows.into_iter().next().unwrap_or_default();
        let dim = self
            .vectors
            .as_ref()
            .and_then(|v| v.first())
            .map_or(0, Vec::len);
        if q.len() != dim {
            return Err(self.invalid(&format!(
                "the query's embedding has {} dimensions, the pool's {dim}: the pool was \
                 embedded with another model",
                q.len()
            )));
        }
        self.decide(Some(q));
        Ok(self.record())
    }
}

impl Task for Select {
    fn resume(&mut self, _cx: &mut Cx<'_>, input: Resume) -> Result<TaskStep, RtError> {
        let st = std::mem::replace(&mut self.st, SelSt::Over);
        match (st, input) {
            (SelSt::Begin, Resume::Start) => {
                self.st = SelSt::Paying;
                Ok(TaskStep::Charge(steps_for(self.work)))
            }
            (SelSt::Paying, Resume::Charged) => self.begin(),
            (SelSt::AwaitQuery, Resume::Value(v)) => self.queried(&v),
            (SelSt::AwaitRecord, Resume::Charged) => {
                let p = self.render()?;
                self.st = SelSt::Over;
                Ok(TaskStep::Done(p.with_labels(self.labels)))
            }
            (_, Resume::Raised(mut e)) => {
                e.value = e.value.with_labels(self.labels);
                Err(e)
            }
            _ => Err(self.invalid("`model.examples` resumed out of order")),
        }
    }

    fn catches(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn example(digest: Option<String>) -> Value {
        let mut fields = vec![
            ("input", Value::text("a")),
            ("output", Value::text("b")),
            ("tags", Value::list(Vec::new()).unwrap()),
        ];
        if let Some(d) = digest {
            fields.push((
                "verified",
                Value::verified(&crate::heap::Heap::unmetered(), d).unwrap(),
            ));
        }
        Value::record(fields).unwrap()
    }

    #[test]
    fn only_exactly_true_passes_a_check() {
        assert!(passes(&Value::bool(true)));
        for v in [
            Value::bool(false),
            Value::none(),
            Value::unit(),
            Value::int(1),
            Value::text("true"),
        ] {
            assert!(!passes(&v), "{v:?}");
        }
    }

    #[test]
    fn a_verified_has_no_digest_in_its_debug_form() {
        let v = Value::verified(
            &crate::heap::Heap::unmetered(),
            example_digest("a", "b", &[]),
        )
        .unwrap();
        let shown = format!("{v:?}");
        assert!(shown.contains("<verified>"), "{shown}");
        assert!(
            !shown
                .as_bytes()
                .windows(64)
                .any(|w| w.iter().all(u8::is_ascii_hexdigit)),
            "{shown}"
        );
    }

    #[test]
    fn only_the_engines_keyed_digest_authenticates() {
        let good = example_digest("a", "b", &[]);
        assert!(verified(&example(Some(good.clone())), "a", "b", &[]).is_ok());
        // Another text under the same proof.
        assert!(verified(&example(Some(good)), "a", "c", &[]).is_err());
        // The unkeyed digest of the same fields, as a crafted store or tape could hold it.
        let mut b: Vec<u8> = Vec::new();
        for s in ["ratio verified example 1", "a", "b"] {
            b.extend_from_slice(&(s.len() as u64).to_le_bytes());
            b.extend_from_slice(s.as_bytes());
        }
        b.extend_from_slice(&0u64.to_le_bytes());
        let forged = ratio_check::hex(&crate::builtins::blake3::hash(&b));
        assert!(verified(&example(Some(forged)), "a", "b", &[]).is_err());
        assert!(verified(&example(None), "a", "b", &[]).is_err());
    }
}

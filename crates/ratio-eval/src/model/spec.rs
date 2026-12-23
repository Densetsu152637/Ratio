//! What a model call carries from the machine to the scheduler and the host.

use std::sync::Arc;

use crate::heap::Charge;
use crate::prompt::Rendered;

/// Which host call a model effect is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallKind {
    /// One request, one reply ([`crate::host::Host::generate`]).
    Generate,
    /// A streamed request ([`crate::host::Host::stream`]): its answer is the first item.
    Stream,
    /// The next item of the stream this branch has open (not a host call of its own).
    StreamNext,
    /// Cancels the stream this branch has open (`model.stream`'s `until` held).
    StreamCancel,
}

/// A model call's rendered request.
#[derive(Debug)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "independent switches of one request"
)]
pub struct ModelSpec {
    pub rendered: Arc<Rendered>,
    pub schema: Option<Arc<str>>,
    /// `GenOpts.decoding: constrained` (slice D): the host must enforce `schema`.
    pub require_schema: bool,
    /// The trusted snapshot digest bound to a locked request's replay identity.
    pub(crate) refinement_digest: Option<[u8; 32]>,
    pub attempt: u32,
    pub temperature: Option<f64>,
    /// The draft bound of a `two_call` lowering, in place of the options' `max_tokens`.
    pub max_tokens: Option<u64>,
    pub logprobs: bool,
    pub raw: bool,
    pub kind: CallKind,
    /// The loop watch of `model.generate_watched`, `None` for every other call.
    pub loop_watch: Option<crate::host::LoopWatch>,
    /// A cascade's `budget` node (slice R): the call is admitted against it and its
    /// ancestors, and the node's opening is the tape's `cap` event.
    pub(crate) cap: Option<Arc<super::CapNode>>,
    /// The answer carries the call's usage and its resolved model (`model.generate_rated` and
    /// the cascade's attempts): `{ text, tokens?, usage, model }`, taped as such.
    pub(crate) rated: bool,
    /// A warning the task makes at most once per site in an evaluation (the missing
    /// tokens): the scheduler answers a repeat `()` without emitting it.
    pub(crate) once: bool,
    /// The rendered text's heap charge, held while the request lives.
    #[allow(dead_code, reason = "held for its drop, which credits the heap")]
    pub(crate) charge: Option<Charge>,
}

impl ModelSpec {
    /// A control step of the open stream (no request of its own).
    pub(crate) fn control(kind: CallKind) -> ModelSpec {
        ModelSpec {
            rendered: Arc::new(Rendered::default()),
            schema: None,
            require_schema: false,
            refinement_digest: None,
            attempt: 0,
            temperature: None,
            max_tokens: None,
            logprobs: false,
            raw: false,
            kind,
            loop_watch: None,
            cap: None,
            rated: false,
            once: false,
            charge: None,
        }
    }
}

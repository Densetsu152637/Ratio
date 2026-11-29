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
pub struct ModelSpec {
    pub rendered: Arc<Rendered>,
    pub schema: Option<Arc<str>>,
    pub attempt: u32,
    pub temperature: Option<f64>,
    pub logprobs: bool,
    pub raw: bool,
    pub kind: CallKind,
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
            attempt: 0,
            temperature: None,
            logprobs: false,
            raw: false,
            kind,
            charge: None,
        }
    }
}

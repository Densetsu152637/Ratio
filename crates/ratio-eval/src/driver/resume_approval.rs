//! Scheduler bridge for approvals vouched for by the resume tape and host journal.

use super::{Answer, Scheduler};
use crate::frame::Amounts;
use crate::host::HostFuture;
use crate::machine::EffectRequest;
use crate::value::Value;

impl Scheduler {
    /// Use the original request so the tape can bind declassification to its value.
    pub(super) fn resume_approval(&self, req: &EffectRequest) -> Option<HostFuture<Answer>> {
        let approved = self.tape.as_ref()?.honour(&req.frame, req)?;
        Some(Box::pin(std::future::ready(Answer {
            result: Ok(Value::bool(approved)),
            actual: Amounts::default(),
        })))
    }
}

//! Host-side routing of candidate operations to a session-owned store.

use std::sync::{Mutex, MutexGuard};

use crate::Value;
use crate::frame::FrameCtx;
use crate::host::{HostError, Operation};

use super::ops::{OperationContext, arity, dispatch, lock};
use super::{Candidate, CandidateId, CandidateStore, HeldOutAggregates, SessionKey};

/// Resolves candidate permissions and checked inputs using the host's frame records.
///
/// The authority rejects frames outside this session and selects only bases the
/// frame may review. Use the frame path to look up the host's own frame record.
pub trait CandidateAuthority: Send + Sync {
    fn context(&self, frame: &FrameCtx) -> Option<OperationContext<'_>>;
}

/// Keep one dispatcher per host session and route its candidate operations here.
pub struct CandidateSession<A> {
    authority: A,
    store: Mutex<CandidateStore>,
}

impl<A: CandidateAuthority> CandidateSession<A> {
    /// Start an empty session. See [`SessionKey`] for how to choose the key, also when
    /// resuming.
    pub fn new(authority: A, key: SessionKey) -> Self {
        Self::with_store(authority, CandidateStore::new(key))
    }

    /// Start a session with `store`, for a host that sets how many held-out verdicts the
    /// session may read ([`CandidateStore::with_verdict_reads`]).
    pub fn with_store(authority: A, store: CandidateStore) -> Self {
        Self {
            authority,
            store: Mutex::new(store),
        }
    }

    /// Handle a candidate operation during evaluation. Other operations return
    /// `None` so the host can pass them to its ordinary dispatcher.
    ///
    /// The store is not locked while a proposal is checked, so other operations go on during a
    /// long check or canary. Execute patch canaries in an isolated evaluator. They must not
    /// re-enter this session's candidate dispatcher.
    pub fn operate(
        &self,
        frame: &FrameCtx,
        operation: &Operation,
    ) -> Option<Result<Value, HostError>> {
        arity(&operation.builtin)?;
        let Some(context) = self.authority.context(frame) else {
            return Some(Err(HostError::NotFound {
                message: "candidate session or authorized frame unavailable".into(),
            }));
        };
        Some(dispatch(&self.store, operation, &context))
    }

    /// Return an immutable snapshot for the trusted review surface.
    /// Returns `Ok(None)` if the candidate ID is unknown.
    ///
    /// # Errors
    ///
    /// Returns `HostError::Invalid` if the session store lock is poisoned.
    pub fn review(&self, id: CandidateId) -> Result<Option<Candidate>, HostError> {
        Ok(self.store()?.review(id).cloned())
    }

    /// How many distinct candidates the session holds.
    ///
    /// # Errors
    ///
    /// Returns `HostError::Invalid` if the session store lock is poisoned.
    pub fn stored(&self) -> Result<usize, HostError> {
        Ok(self.store()?.stored())
    }

    /// How many candidates' held-out verdicts the program has read. A host that resumes the
    /// session needs it to carry the limit over.
    ///
    /// # Errors
    ///
    /// Returns `HostError::Invalid` if the session store lock is poisoned.
    pub fn verdicts_read(&self) -> Result<usize, HostError> {
        Ok(self.store()?.verdicts_read())
    }

    /// Attach aggregate counts from the trusted held-out evaluator.
    ///
    /// # Errors
    ///
    /// Returns `HostError::Invalid` if the session store lock is poisoned, the counts
    /// are invalid, the candidate ID is unknown, or evidence was already recorded.
    pub fn record_held_out(
        &self,
        id: CandidateId,
        totals: HeldOutAggregates,
    ) -> Result<(), HostError> {
        self.store()?
            .record_held_out(id, totals)
            .map_err(|_| HostError::Invalid {
                message: "candidate evidence was refused".into(),
            })
    }

    fn store(&self) -> Result<MutexGuard<'_, CandidateStore>, HostError> {
        lock(&self.store)
    }
}

//! The big stack the recursive tree walk runs on (the same arrangement as the parser's: the
//! nesting limit bounds the depth, this bounds the stack for that depth).

use std::sync::Mutex;

/// The stack of the thread the walk runs on.
const BIG_STACK_BYTES: usize = 64 * 1024 * 1024;

/// Runs `work` on a thread with [`BIG_STACK_BYTES`] of stack. If no such thread can be started,
/// runs it on this thread. A panic in `work` (a bug) is passed on to the caller. Returns `None`
/// only if `work` was lost, which no code path here causes.
pub(crate) fn run<T: Send>(work: impl FnOnce() -> T + Send) -> Option<T> {
    let slot = Mutex::new(Some(work));
    let take = |slot: &Mutex<Option<_>>| slot.lock().ok().and_then(|mut guard| guard.take());
    let spawned = std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(BIG_STACK_BYTES)
            .name("ratio-lint".to_owned())
            .spawn_scoped(scope, || take(&slot).map(|work| work()))
            .map(|handle| {
                handle
                    .join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
            })
    });
    match spawned {
        Ok(done) => done,
        // No thread could be started: the work is still in the slot.
        Err(_) => take(&slot).map(|work| work()),
    }
}

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};

use super::ScriptedHost;
use crate::frame::Scope;

struct DropProbe {
    host: Weak<ScriptedHost>,
    acquired_lock: Arc<AtomicBool>,
}

impl Drop for DropProbe {
    fn drop(&mut self) {
        if let Some(host) = self.host.upgrade() {
            self.acquired_lock
                .store(host.st.try_lock().is_ok(), Ordering::Relaxed);
        }
    }
}

#[test]
fn replacing_operation_handler_drops_it_outside_state_lock() {
    let host = Arc::new(ScriptedHost::new("turn", Scope::session()));
    let acquired_lock = Arc::new(AtomicBool::new(false));
    let probe = DropProbe {
        host: Arc::downgrade(&host),
        acquired_lock: Arc::clone(&acquired_lock),
    };
    host.operation_handler(move |_, _| {
        let _ = &probe;
        None
    });

    host.operation_handler(|_, _| None);

    assert!(
        acquired_lock.load(Ordering::Relaxed),
        "the replaced handler's destructor could not acquire the host state lock"
    );
}

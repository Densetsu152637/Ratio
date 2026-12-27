use std::sync::Arc;

use ratio_names::{Loader, MemoryRegistry, PackageId, PackageName, QualifiedName, RelPath, Source};

use super::super::{TestFiles, TestingHost, journal::Journal};
use super::Checkpoint;
use crate::frame::Scope;
use crate::frame::stack::FrameStack;
use crate::host::{ApprovalKind, ApprovalRequest, EffectCtx, EffectKey, Host, HostError, Labelled};
use crate::tape::TapeSink;
use crate::{CancelToken, block_on};

fn fixture(decisions: &[bool]) -> Arc<TestingHost> {
    let package = PackageId::new(Source::User, PackageName::parse("app").unwrap());
    let entry = RelPath::parse("main.ratio").unwrap();
    let mut registry = MemoryRegistry::new();
    registry.set_entry(&package, entry.clone());
    registry.add_file(&package, entry, b"fn main() -> Int { 42 }".to_vec());
    let builtin = MemoryRegistry::new();
    let loaded = Loader::new(&registry, &builtin).load(&QualifiedName::parse("user:app").unwrap());
    let checked = ratio_check::check(&loaded);
    let prepared = crate::prepare(&ratio_ir::lower(&loaded, &checked).unwrap()).unwrap();
    let host = TestingHost::new(
        &prepared,
        "turn",
        Scope::session(),
        [0; 32],
        TestFiles::None,
        false,
    )
    .tracked();
    for &decision in decisions {
        host.inner.approval(decision);
    }
    Arc::new(host)
}

fn restore(recording: &TestingHost, checkpoint: &Checkpoint) -> Arc<TestingHost> {
    let session = recording.inner.session();
    let mut host = TestingHost::new(
        &recording.p,
        &session.root,
        session.scope,
        [0; 32],
        TestFiles::None,
        false,
    );
    host.restore_checkpoint(checkpoint);
    Arc::new(host)
}

fn key(occurrence: u32) -> EffectKey {
    EffectKey {
        frame: Arc::from("turn"),
        branch: Arc::from(""),
        site: ([0; 32], 1),
        occurrence,
    }
}

fn approve(host: &Arc<TestingHost>, key: EffectKey) -> Result<bool, HostError> {
    let frame = FrameStack::new(&host.inner.session(), 10).top().ctx.clone();
    block_on(Arc::clone(host).approve(
        frame,
        EffectCtx {
            key,
            cancel: CancelToken::new(),
            deadline: None,
            compactor: crate::host::CompactorMeter::default(),
        },
        ApprovalRequest {
            kind: ApprovalKind::Request,
            summary: Labelled::plain("synthetic approval".to_owned()),
            detail: None,
        },
    ))
}

#[test]
fn completed_approval_replays_and_the_next_decision_stays_queued_until_live() {
    let recording = fixture(&[true, false]);
    assert!(approve(&recording, key(0)).unwrap());
    let checkpoint = recording.checkpoint();
    let resumed = restore(&recording, &checkpoint);
    let journal = Journal::new(&resumed, "{\"tape\":10}\n");

    assert!(approve(&resumed, key(0)).unwrap());
    assert!(resumed.inner.asked().is_empty());

    let marker = r#"{"seq":1,"ev":"resume","us":10}"#;
    journal.append(marker).unwrap();
    assert!(!approve(&resumed, key(1)).unwrap());
    assert_eq!(resumed.inner.asked().len(), 1);
    assert!(!resumed.missing_prompt());
    checkpoint
        .attempts
        .verify(&resumed.checkpoint().attempts)
        .unwrap();
}

#[test]
fn a_duplicate_approval_in_the_recording_is_rejected_in_the_prefix() {
    let recording = fixture(&[true, true]);
    assert!(approve(&recording, key(0)).unwrap());
    assert!(approve(&recording, key(0)).unwrap());
    let resumed = restore(&recording, &recording.checkpoint());

    assert!(matches!(
        approve(&resumed, key(0)),
        Err(HostError::Invalid { .. })
    ));
    assert!(resumed.missing_prompt());
    assert!(resumed.inner.asked().is_empty());
}

#[test]
fn a_different_ir_site_with_the_same_display_key_is_rejected_in_the_prefix() {
    let recording = fixture(&[true, false]);
    assert!(approve(&recording, key(0)).unwrap());
    let resumed = restore(&recording, &recording.checkpoint());

    let mut mismatched = key(0);
    mismatched.site.0 = [1; 32];
    assert_eq!(mismatched.to_string(), key(0).to_string());
    assert!(matches!(
        approve(&resumed, mismatched),
        Err(HostError::Invalid { .. })
    ));
    assert!(resumed.missing_prompt());
    assert!(resumed.inner.asked().is_empty());
}

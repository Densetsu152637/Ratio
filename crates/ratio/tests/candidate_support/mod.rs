//! A published harness, the session authority that serves it, and a host to run both.

#![allow(dead_code, reason = "each test file uses some of the helpers")]

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use ratio::behavioral_diff::Version;
use ratio::candidate::SessionKey;
use ratio::candidate::ops::{CheckedBase, OperationContext, PatchContext};
use ratio::candidate::session::{CandidateAuthority, CandidateSession};
use ratio::checker::HarnessCheck;
use ratio::frame::FrameOrigin;
use ratio::ir::Program;
use ratio::{
    CancelToken, Limits, Loaded, Loader, MemoryRegistry, Outcome, PackageId, PackageName,
    QualifiedName, RelPath, ScriptedHost, Source, block_on,
};

pub const BASE: &str = include_str!("../fixtures/candidate_base.ratio");
pub const HYPOTHESIS: &str = "**kept as plain text**";
pub const PREDICTED: &str = "At least 8 of 10 held-out cases pass.";

pub const KEY: SessionKey = SessionKey::new([7; 32]);

pub fn registry(source: &str) -> MemoryRegistry {
    registry_of("app", source)
}

/// A registry that holds `source` as the user package `name`.
pub fn registry_of(name: &str, source: &str) -> MemoryRegistry {
    let package = PackageId::new(Source::User, PackageName::parse(name).unwrap());
    let path = RelPath::parse("main.ratio").unwrap();
    let mut registry = MemoryRegistry::new();
    registry.set_entry(&package, path.clone());
    registry.add_file(&package, path, source.as_bytes().to_vec());
    registry
}

pub fn compile(registry: &MemoryRegistry) -> (Program, HarnessCheck) {
    compile_of(registry, "user:app")
}

pub fn compile_of(registry: &MemoryRegistry, name: &str) -> (Program, HarnessCheck) {
    let loaded =
        Loader::new(registry, &MemoryRegistry::new()).load(&QualifiedName::parse(name).unwrap());
    assert!(
        loaded.is_clean(),
        "load: {:?}, syntax: {:?}",
        loaded.diagnostics,
        loaded
            .modules
            .iter()
            .map(|module| &module.syntax)
            .collect::<Vec<_>>()
    );
    let mut checked = ratio::check(&loaded);
    let summary = checked.harness_check(&loaded);
    assert!(summary.clean, "{:?}", checked.diagnostics);
    (ratio::lower(&loaded, &checked).unwrap(), summary)
}

pub struct PublishedHarness {
    pub registry: MemoryRegistry,
    pub program: Program,
    pub summary: HarnessCheck,
    pub prepared: Arc<ratio::Prepared>,
}

impl PublishedHarness {
    pub fn new(source: &str) -> Self {
        let registry = registry(source);
        let (program, summary) = compile(&registry);
        let prepared = ratio::prepare(&program).unwrap();
        Self {
            registry,
            program,
            summary,
            prepared,
        }
    }

    pub fn pin(&self) -> [u8; 32] {
        self.prepared.closure_hash("user:app").unwrap()
    }
}

// The embedder selects a published closure independently of the candidate store.
pub struct HarnessSelection {
    pub active_pin: Mutex<[u8; 32]>,
    pub published: [PublishedHarness; 2],
}

impl HarnessSelection {
    /// The base fixture is active. The alternate differs only in its tunable default.
    pub fn new() -> Arc<Self> {
        let base = PublishedHarness::new(BASE);
        let alternate = PublishedHarness::new(&BASE.replace("= 12", "= 23"));
        Arc::new(Self {
            active_pin: Mutex::new(base.pin()),
            published: [base, alternate],
        })
    }

    pub fn pin(&self) -> [u8; 32] {
        *self.active_pin.lock().unwrap()
    }

    pub fn selected(&self) -> Option<&PublishedHarness> {
        let pin = self.pin();
        self.published.iter().find(|harness| harness.pin() == pin)
    }
}

pub struct TestAuthority {
    pub live: Arc<HarnessSelection>,
    pub builtin: MemoryRegistry,
    pub prepared: Arc<ratio::Prepared>,
    pub allowed_models: BTreeSet<String>,
    pub base_version: &'static str,
    pub canary_passes: bool,
}

impl TestAuthority {
    /// An authority that offers the active harness for every kind of proposal.
    pub fn new(live: &Arc<HarnessSelection>, driver: &Arc<ratio::Prepared>) -> Self {
        Self {
            live: Arc::clone(live),
            builtin: MemoryRegistry::new(),
            prepared: Arc::clone(driver),
            allowed_models: BTreeSet::new(),
            base_version: "1.0.0",
            canary_passes: true,
        }
    }
}

impl CandidateAuthority for TestAuthority {
    fn context(&self, frame: &ratio::frame::FrameCtx) -> Option<OperationContext<'_>> {
        // This host starts only the fixture entry at this recorded session path.
        if &*frame.path != "turn" {
            return None;
        }
        let selected = self.live.selected()?;
        let name = "user:app";
        let canary: &dyn Fn(&Loaded) -> bool = if self.canary_passes {
            &|_| true
        } else {
            &|_| false
        };
        Some(OperationContext {
            prepared: &self.prepared,
            base: Some(CheckedBase {
                name,
                version: Version {
                    program: &selected.program,
                    package: 0,
                    summary: &selected.summary,
                },
            }),
            patch: Some(PatchContext {
                name,
                base_version: self.base_version,
                registry: &selected.registry,
                builtin: &self.builtin,
                allowed_models: &self.allowed_models,
                canary,
            }),
        })
    }
}

pub fn driver() -> Arc<ratio::Prepared> {
    let (driver, _) = compile(&registry(include_str!(
        "../fixtures/candidate_driver.ratio"
    )));
    ratio::prepare(&driver).unwrap()
}

/// A host that answers candidate operations from `session`.
pub fn host_for(session: &Arc<CandidateSession<TestAuthority>>) -> Arc<ScriptedHost> {
    let host = Arc::new(ScriptedHost::new("turn", ratio::frame::Scope::session()));
    let dispatcher = Arc::clone(session);
    host.operation_handler(move |frame, op| dispatcher.operate(frame, op));
    host
}

pub fn review_text(candidate: &ratio::candidate::Candidate) -> String {
    let mut review = String::new();
    ratio::candidate::render::write_candidate(&mut review, candidate).unwrap();
    review
}

pub fn run_fixture(
    prepared: &Arc<ratio::Prepared>,
    host: &Arc<ScriptedHost>,
    entry: &str,
    args: Vec<ratio::Value>,
) -> ratio::Value {
    host.load(prepared);
    let entry_key = format!("main.ratio::{entry}");
    for origin in prepared.loaded().harnesses {
        if let FrameOrigin::Harness {
            package,
            entry_hash,
            key,
        } = origin
            && key.as_ref() == entry_key.as_str()
        {
            host.start_entry(FrameOrigin::Entry {
                package,
                entry_hash,
                key,
            });
            break;
        }
    }
    let run = ratio::evaluate_with(
        Arc::clone(prepared),
        prepared.find("main.ratio", entry).unwrap(),
        args,
        Limits::default(),
        CancelToken::new(),
        &host.session(),
        Arc::clone(host) as Arc<dyn ratio::host::Host>,
    )
    .unwrap();
    let outcome = block_on(run).outcome;
    let Outcome::Returned(value) = outcome else {
        panic!("{outcome:?}")
    };
    value
}

pub fn assert_plain_review(candidate: &ratio::candidate::Candidate) {
    let review = review_text(candidate);
    let diff = review.find("Behavioral diff").unwrap();
    let rationale = format!("Hypothesis (untrusted)\n    | {HYPOTHESIS}\n");
    let hypothesis = review.find(&rationale).unwrap();
    let prediction = format!("Predicted effect (untrusted)\n    | {PREDICTED}\n");
    let predicted = review.find(&prediction).unwrap();
    assert!(diff < hypothesis && hypothesis < predicted, "{review}");
}

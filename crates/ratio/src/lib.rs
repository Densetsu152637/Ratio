//! Ratio, the programming language for agent harnesses.
//!
//! This is the public facade: hosts such as Imperium depend on this crate (package `ratio-lang`,
//! library `ratio`) and reach the language through it, not through the crates behind it. It is
//! built in stages (chapter 10 of the specification). Stage 1, the token reader, and stage 2, the
//! parser (the [`ast`] module, [`Parsed`], [`parse`] and [`parse_with`]), both of
//! [`ratio_syntax`], are re-exported here, and so is stage 3, modules and names ([`names`]): a
//! host implements [`Registry`] over its package sources and loads a package with a [`Loader`].
//! Stage 4, the type checker ([`checker`]), checks what was loaded: [`check`] gives the
//! [`Checked`] result, its diagnostics and the side tables later stages read. Stage 5, schemas
//! and taint, is part of the same check: the sinks, trust sites ([`Checked::trust_sites`] and
//! the transitive [`Checked::summary`]), static secrets, the guarded-effect lint, schemas and
//! type digests ([`Checked::schema`], [`Checked::digest`]), and `harnesses.check` as a library
//! call ([`harnesses_check`]). Stage 6, the IR and the core interpreter: [`lower`] turns a clean
//! check into the Core IR ([`ir`]), whose canonical form gives each package its IR hash
//! ([`ir::Package::hash`]) and each expression its site id under [`IR_VERSION`]; [`prepare`]
//! builds the executable prepared form (never hashed) and [`evaluate`] runs a pure entry as a
//! future ([`interp`]), with secrecy labels on every value ([`Value`], [`Labels`]), steps, heap
//! and call-depth limits ([`Limits`]), and effects suspended for the host (stage 11). Stage 10,
//! frames ([`frame`]): harness calls, entries and `with` blocks open frames attenuated from
//! their caller's in every dimension, with budget ledgers that admit effects by reservation.
//! Stage 11a, the host, the tape and the scheduler: the [`Host`] trait every effect crosses
//! ([`host`], [`HOST_API_VERSION`]) with the sink [`Guard`](host::Guard) the interpreter wraps
//! around every host; [`evaluate_with`], whose concurrent branches run with real concurrency
//! within the width; [`ScriptedHost`] for tests; the [`tape`] ([`TapeHost`], [`TAPE_VERSION`])
//! that records a turn and replays it verified against the tape alone; per-branch random
//! generators ([`rng`]); and, behind the `host-tests` feature, the host contract suite
//! (`host_tests`) a host in another crate runs against itself. Stage 21 (Ratio's part),
//! authored and offered harnesses: the authored rules in the checker (`C0042` to `C0045`),
//! closure hashes ([`ir::Package::closure_hash`], [`interp::LoadedProgram::closures`]),
//! `meta.author`'s checks ([`authored`]) and the decoding of a model's `run_harness`
//! arguments ([`decode_arguments`]). Stage 23 (Ratio's part), the built-in
//! packages: the sources in `std/` embedded at build time ([`std_packages`], [`StdRegistry`]).
//! Slice T, tests: [`test::run`] runs a package's `test` blocks against the testing host, each
//! recorded and then replayed (what `ratio test`, `imperium harness test` and
//! `harnesses.check` with `test: true` all call).

pub use ratio_syntax::{
    BraceKind, Code, Contextual, Diagnostic, Keyword, LexOptions, Lexed, MAX_DIAGNOSTICS,
    MAX_INTERPOLATION_DEPTH, MAX_NESTING, MAX_SOURCE_BYTES, Parsed, Span, Token, TokenKind, ast,
    lex, lex_with, parse, parse_with,
};

/// Stage 3: sources, imports, source-qualified names, the registry trait and name resolution.
/// Its diagnostic codes are [`names::Code`] (`N`), apart from the syntax crate's [`Code`].
pub use ratio_names as names;
pub use ratio_names::{
    Loaded, Loader, MemoryRegistry, PackageId, PackageName, PluginName, QualifiedName, Registry,
    RegistryError, RelPath, Source,
};

/// Stages 4 and 5: the type checker, with schemas and taint. Its diagnostic codes are
/// [`checker::Code`] (`C`).
pub use ratio_check as checker;
pub use ratio_check::{Checked, PackageCheck, check, harnesses_check};

/// Stage L: the linter (`ratio lint`): the `W` diagnostic series, configuration, `@allow`
/// suppression and the fix engine. It is advisory: it never changes what [`check`] accepts.
pub use ratio_lint as lint;

/// Stage 6: the Ratio Core IR, its lowering, canonical serialisation and IR hash.
pub use ratio_ir as ir;
pub use ratio_ir::{IR_VERSION, LowerError, lower, lower_tests};

/// Stage 6: the core interpreter (the prepared form, values with secrecy labels, the
/// evaluator of the pure language).
mod slot_admission;
pub use slot_admission::{AuthoredSlot, SlotAdmissionError, prepare_with_authored_slot};

pub use ratio_eval as interp;
pub use ratio_eval::{
    CancelToken, Evaluation, Finished, Image, Labels, Limits, Outcome, Prepared, RtError, Value,
    block_on, evaluate, prepare,
};

/// This library's version (the `ratio-lang` package's), as `ratio --version` prints it.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Stage 10: frames. A frame's scope and the pure attenuation functions a host mirrors
/// ([`frame::attenuate`], [`frame::check_within`]), the budget ledgers with admission by
/// reservation ([`frame::Ledgers`]), the frame context every effect carries
/// ([`frame::FrameCtx`]), and evaluation in a host's session ([`evaluate_in`],
/// [`frame::Session`]).
pub use ratio_eval::{evaluate_in, evaluate_with_overlay, frame};

/// Stage 11a: the host boundary. [`Host`] is the trait a host implements;
/// [`host::Guard`] is the sink guard every evaluation wraps it in; [`host::HOST_API_VERSION`]
/// changes whenever the trait or a type crossing it changes (assert it at compile time:
/// `const _: () = assert!(ratio::HOST_API_VERSION == 9);`; version 5 carries a model's tool
/// calls and typed tool results, version 7 Ratio tools, version 8 the `commitments` operations,
/// and version 9 opt-in typed agent reports, ordered image attachments, and dedicated host operations and evidence checks
/// for commitment refinement).
pub use ratio_eval::host;
pub use ratio_eval::host::{HOST_API_VERSION, Host};
/// Stage 11a: the host contract suite, for a host in another crate (feature `host-tests`).
#[cfg(feature = "host-tests")]
pub use ratio_eval::host_tests;
/// Stage 11a: the scripted test host, per-branch random generators, and evaluation with a
/// host (concurrent branches, the width, cancellation, the drain fence, deadlines).
pub use ratio_eval::scripted::ScriptedHost;
/// Stage 11a: the effect tape: record a turn, replay it verified against the tape alone.
pub use ratio_eval::tape;
pub use ratio_eval::tape::{
    ApprovalResolution, InterruptedAnswer, RESUMES_TAPE_VERSIONS, Resolution, Resolver,
    ResumeError, ResumeOptions, TAPE_VERSION, TapeHost, TapeSink,
};
pub use ratio_eval::{evaluate_with, fork, rng, scripted};

/// Stage 11b: `control`'s run time (`par_fold`, single-flight `cached`, `memo` and `once`),
/// `rand`, `time` and package `state`, and the session's sealed store a host keeps for
/// `session`-scoped entries and state ([`control::SessionStore`],
/// [`Evaluation::with_store`]).
pub use ratio_eval::control;
pub use ratio_eval::control::SessionStore;

pub use ratio_eval::prompt::{Rendered, render_prompt};
/// Rendering a `Prompt` value without a model call ([`prompt::render_prompt`]): the messages and
/// text a host would send, by the interpreter's own framing rules, and the constant texts of a
/// package ([`texts::constant_texts`]) a host prints and hashes as a harness's frozen prompts.
pub use ratio_eval::{overlay, prompt};
pub use ratio_ir::texts;
pub use ratio_ir::texts::{ConstText, TextKind, constant_texts};

pub mod vision;

/// Stage 23 (Ratio's part): the built-in packages `std:<name>` embedded from `std/`, and the
/// registry a loader takes for them.
pub mod builtin;
pub use builtin::{StdFile, StdPackage, StdRegistry, std_manifest_problems, std_packages};

/// Slice T: running a package's `test` blocks.
///
/// A package is loaded as for a check, checked, and lowered with its tests
/// ([`ir::lower_tests`]): each block becomes a nullary function of its module (the overlay),
/// so the package's IR hash and closure hash are those of the build without tests. Each test
/// then runs against the testing host ([`TestingHost`]), recorded and replayed
/// ([`interp::testing`] has the rules).
pub mod test {
    use crate::builtin::StdFile;

    pub use ratio_eval::testing::files::{MAX_FIXTURE_BYTES, valid_name};
    pub use ratio_eval::testing::{
        DIFF_LINES, TEST_LABEL, TestError, TestFiles, TestOptions, TestOutcome, TestReport,
        TestResult, TestingHost,
    };

    /// A built-in package's test data, embedded read-only from `std/<name>/fixtures/*.json`
    /// and `std/<name>/golden/*.txt` (by name, without the extension).
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct StdData {
        pub package: &'static str,
        pub fixtures: &'static [StdFile],
        pub goldens: &'static [StdFile],
    }

    include!(concat!(env!("OUT_DIR"), "/std_data.rs"));

    /// The embedded test data of every built-in package, in name order.
    #[must_use]
    pub fn std_data() -> &'static [StdData] {
        STD_DATA
    }

    /// The read-only fixtures and goldens of the embedded built-in package `name`.
    #[must_use]
    pub fn std_files(name: &str) -> TestFiles {
        let copy = |files: &[StdFile]| {
            files
                .iter()
                .map(|f| (f.path.to_owned(), f.source.to_owned()))
                .collect()
        };
        STD_DATA.iter().find(|d| d.package == name).map_or(
            TestFiles::Embedded {
                fixtures: Vec::new(),
                goldens: Vec::new(),
            },
            |d| TestFiles::Embedded {
                fixtures: copy(d.fixtures),
                goldens: copy(d.goldens),
            },
        )
    }

    /// Why a package's tests did not run.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub enum RunError {
        /// The package did not load or check cleanly: the diagnostics, as text.
        Diagnostics(Vec<String>),
        /// Lowering failed (an internal error).
        Lower(String),
        /// The runner could not start.
        Test(TestError),
    }

    impl std::fmt::Display for RunError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            match self {
                RunError::Diagnostics(d) => write!(f, "the package has errors: {}", d.join("; ")),
                RunError::Lower(m) => write!(f, "{m}"),
                RunError::Test(e) => write!(f, "{e}"),
            }
        }
    }

    impl std::error::Error for RunError {}

    /// Runs the tests of the package `loaded` loaded (its entry module's package).
    ///
    /// # Errors
    ///
    /// When the package does not load or check cleanly, or the runner cannot start.
    pub fn run(loaded: &crate::Loaded, opts: &TestOptions) -> Result<TestReport, RunError> {
        let mut problems: Vec<String> = loaded
            .diagnostics
            .iter()
            .filter(|d| !d.code.is_warning())
            .map(ToString::to_string)
            .collect();
        for m in &loaded.modules {
            problems.extend(
                m.syntax
                    .iter()
                    .map(|d| format!("{}: {}", m.path, d.message)),
            );
        }
        let Some(entry) = loaded.entry.and_then(|e| loaded.module(e)) else {
            problems.push("the package's entry was not found".to_owned());
            return Err(RunError::Diagnostics(problems));
        };
        if !problems.is_empty() {
            return Err(RunError::Diagnostics(problems));
        }
        let checked = crate::check(loaded);
        if !checked.is_clean() {
            return Err(RunError::Diagnostics(
                checked
                    .diagnostics
                    .iter()
                    .filter(|d| !d.code.is_warning())
                    .map(ToString::to_string)
                    .chain(checked.internal_errors().iter().cloned())
                    .collect(),
            ));
        }
        let program =
            ratio_ir::lower_tests(loaded, &checked).map_err(|e| RunError::Lower(e.to_string()))?;
        ratio_eval::testing::run(&program, &entry.package.to_string(), opts).map_err(RunError::Test)
    }

    /// Runs the tests of the embedded built-in package `std:<name>`, with its read-only
    /// fixtures and goldens (`imperium harness test std:<name>`).
    ///
    /// # Errors
    ///
    /// As [`run`]; `--update-golden` is refused ("update goldens from the source folder").
    pub fn run_std(name: &str, opts: &TestOptions) -> Result<TestReport, RunError> {
        if opts.update_golden {
            return Err(RunError::Diagnostics(vec![
                "the goldens of an embedded package cannot be updated: update goldens from the source folder"
                    .to_owned(),
            ]));
        }
        let qualified = crate::QualifiedName::parse(&format!("std:{name}"))
            .map_err(|e| RunError::Diagnostics(vec![e]))?;
        let memory = crate::MemoryRegistry::new();
        let registry = crate::StdRegistry::embedded();
        let loaded = crate::Loader::new(&memory, &registry).load(&qualified);
        let opts = TestOptions {
            files: std_files(name),
            ..opts.clone()
        };
        run(&loaded, &opts)
    }
}

/// Slice T: scored suites and baseline comparisons ([`interp::suite`] has the
/// rules). A host loads the package under test and the scorer's package as it loads any
/// package; [`suite::prepare_loaded`] and [`suite::scorer`] make them runnable, and
/// [`suite::run`] runs the suite with a host per run: scripted, replayed from tapes, or a live
/// host of the caller's own ([`suite::RunHost::Live`]). [`suite::run_seed`] and
/// [`suite::scorer_seed`] give the seeds a run and its scorer are seeded with.
pub mod suite {
    use std::sync::Arc;

    pub use ratio_eval::suite::{
        Comparison, EntryKind, LiveHost, LiveHosts, LiveRun, MAX_RUNS, RESAMPLES, RunHost,
        RunResult, Scorer, ScorerSpec, Stats, Suite, SuiteReport, Summary, Task, TaskResult,
        compare, parse_tasks, run, run_seed, scorer_seed, sign_test, wilson,
    };

    use crate::test::RunError;

    /// Checks, lowers and prepares the package `loaded` loaded: its program, its qualified
    /// name and its IR hash.
    ///
    /// # Errors
    ///
    /// When it does not load or check cleanly.
    pub fn prepare_loaded(
        loaded: &crate::Loaded,
    ) -> Result<(Arc<crate::Prepared>, String, [u8; 32]), RunError> {
        let (program, name) = lowered(loaded)?;
        let hash = program
            .packages
            .iter()
            .find(|p| p.name == name)
            .map_or([0; 32], |p| p.hash);
        let prepared = crate::prepare(&program).map_err(|e| RunError::Lower(e.to_string()))?;
        Ok((prepared, name, hash))
    }

    fn lowered(loaded: &crate::Loaded) -> Result<(crate::ir::Program, String), RunError> {
        let Some(entry) = loaded.entry.and_then(|e| loaded.module(e)) else {
            return Err(RunError::Diagnostics(vec![
                "the package's entry was not found".to_owned(),
            ]));
        };
        if !loaded.is_clean() {
            return Err(RunError::Diagnostics(
                loaded
                    .diagnostics
                    .iter()
                    .filter(|d| !d.code.is_warning())
                    .map(ToString::to_string)
                    .collect(),
            ));
        }
        let checked = crate::check(loaded);
        if !checked.is_clean() {
            return Err(RunError::Diagnostics(
                checked
                    .diagnostics
                    .iter()
                    .filter(|d| !d.code.is_warning())
                    .map(ToString::to_string)
                    .collect(),
            ));
        }
        let program = crate::lower(loaded, &checked).map_err(|e| RunError::Lower(e.to_string()))?;
        Ok((program, entry.package.to_string()))
    }

    /// The scorer `function` of the package `loaded` loaded (`path` as the suite names it): a
    /// public function of its entry module, pinned by the package's closure hash.
    ///
    /// # Errors
    ///
    /// When the package does not check, or has no such public function.
    pub fn scorer(loaded: &crate::Loaded, path: &str, function: &str) -> Result<Scorer, RunError> {
        let (program, name) = lowered(loaded)?;
        let entry_module = loaded
            .entry
            .and_then(|e| loaded.module(e))
            .map(|m| m.path.to_string())
            .unwrap_or_default();
        let public = program
            .modules
            .iter()
            .filter(|m| m.package == name && m.path == entry_module)
            .flat_map(|m| m.items.iter().flatten())
            .any(|i| {
                i.name == function && i.public && matches!(i.kind, crate::ir::ItemKind::Fn(_))
            });
        if !public {
            return Err(RunError::Diagnostics(vec![format!(
                "the scorer package has no public function `{function}`"
            )]));
        }
        let hash = program
            .packages
            .iter()
            .find(|p| p.name == name)
            .map_or([0; 32], |p| p.closure_hash);
        let prepared = crate::prepare(&program).map_err(|e| RunError::Lower(e.to_string()))?;
        let entry = prepared.find(&entry_module, function).ok_or_else(|| {
            RunError::Diagnostics(vec![format!("no scorer function `{function}`")])
        })?;
        Ok(Scorer {
            program: prepared,
            entry,
            path: path.to_owned(),
            function: function.to_owned(),
            hash,
        })
    }
}

/// Stage 21: authored harnesses (`meta.author`, `write_harness`, closure hashes) and a
/// model's `run_harness` arguments decoded through the parameter schemas.
pub mod authored;
pub mod behavioral_diff;
pub use ratio_eval::args::{ArgumentsError, decode_arguments, offerable};

/// The draft of the specification (`spec/` in this repository) this release implements.
///
/// The specification and the implementation live in the same repository, so they move together:
/// a language change edits `spec/` and the code in one pull request. A test checks that this
/// constant matches the version line of `spec/README.md`.
pub const SPEC_DRAFT: &str = "0.54";

/// The implementation stage reached (chapter 10's table): Ratio's part of stage 23 (built-in
/// packages), on stages 1 to 12, C and Ratio's part of 21 (stages 13 to 20 and 22 are
/// Imperium's).
pub const STAGE: u32 = 23;

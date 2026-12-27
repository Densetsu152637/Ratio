//! Simulated restarts of a passing test against isolated fixture hosts.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use crate::tape::json;
use crate::tape::{RecordMode, ReplayOptions, ResumeOptions, Tape, TapeHost, TapeSink};
use crate::{Finished, Outcome, Prepared};

use super::budget_refusal::{self, BudgetRefusal};
use super::checkpoint::Checkpoint;
use super::golden_updates::GoldenOutcomes;
use super::journal::{Cut, Journal};
use super::ledger::{History, Reissues};
use super::{Case, Host, Ran, TAPE_KEY, TestOptions, TestingHost, evaluate, ran, test_scope};

pub(super) struct Probes<'a> {
    pub(super) program: &'a Arc<Prepared>,
    pub(super) case: &'a Case,
    pub(super) options: &'a TestOptions,
    pub(super) root: &'a str,
    pub(super) seed: [u8; 32],
    pub(super) updates: GoldenOutcomes,
}

struct Restart {
    journal: Arc<Journal>,
    budget: Option<BudgetRefusal>,
}

#[derive(Clone, Copy)]
enum Terminal<'a> {
    Original(&'a str),
    Budget(&'a BudgetRefusal),
}

impl Probes<'_> {
    pub(super) fn check(
        &self,
        text: &str,
        recording: &Journal,
        final_state: &Checkpoint,
        recorded: &Ran,
    ) -> Result<(), String> {
        self.check_legacy_replay(text, final_state, recorded)?;
        recording
            .check()
            .map_err(|_| "its recording journal is incomplete")?;
        let digest = end_digest(text).ok_or("its recording has no terminal reply digest")?;
        History::default()
            .verify(&final_state.attempts)
            .map_err(|e| format!("its recording started an effect more than once: {e}"))?;

        let cuts = recording.cuts();
        if cuts.is_empty() {
            return Err("its recording has no restart cuts".to_owned());
        }
        for (index, cut) in cuts.into_iter().enumerate() {
            let ordinal = cut.prefix().lines().count();
            let joined = self
                .resume(&cut, Terminal::Original(&digest), self.permute())
                .map_err(|e| format!("restart at cut {ordinal}: {e}"))?;
            #[cfg(test)]
            {
                tests::observe(self.case, &cut, 1);
                super::clock_tests::observe(self.case, &cut);
            }

            if index == 0 || joined.budget.is_some() {
                self.resume_again(&joined, &cut, &digest)
                    .map_err(|e| format!("second restart after cut {ordinal}: {e}"))?;
                #[cfg(test)]
                tests::observe(self.case, &cut, 2);
            }
        }
        Ok(())
    }

    fn resume_again(&self, joined: &Restart, cut: &Cut, digest: &str) -> Result<(), String> {
        let terminal = joined
            .budget
            .as_ref()
            .map_or(Terminal::Original(digest), Terminal::Budget);
        let next = joined
            .journal
            .cuts()
            .into_iter()
            .find(|next| match terminal {
                Terminal::Original(_) => next.prefix().len() > cut.prefix().len(),
                Terminal::Budget(proof) => next.prefix().len() == proof.cut_end,
            })
            .ok_or("its continuation has no new restart cut")?;
        let ordinal = next.prefix().lines().count();
        self.resume(&next, terminal, self.permute() ^ 2)
            .map_err(|e| format!("cut {ordinal}: {e}"))?;
        Ok(())
    }

    fn check_legacy_replay(
        &self,
        text: &str,
        final_state: &Checkpoint,
        recorded: &Ran,
    ) -> Result<(), String> {
        let finished = self
            .replay(text, &final_state.attempts)
            .map_err(|e| format!("its replay did not run: {e}"))?;
        let replayed = ran(self.program, &finished);
        if replayed
            .raised
            .as_ref()
            .is_some_and(|(kind, _, _)| kind == "Replay")
        {
            return Err("its replay diverged".to_owned());
        }
        if replayed.shown != recorded.shown {
            return Err("its replay ended differently from the recording".to_owned());
        }
        if replayed.steps != recorded.steps {
            return Err(format!(
                "its replay took {} steps, the recording {}",
                replayed.steps, recorded.steps
            ));
        }
        Ok(())
    }

    fn resume(&self, cut: &Cut, terminal: Terminal<'_>, permute: u64) -> Result<Restart, String> {
        let mut host = self.fresh_host();
        host.restore_checkpoint(&cut.checkpoint);
        host.restore_golden_updates(&self.updates)?;
        let fresh = Arc::new(host);
        let journal = Arc::new(Journal::new(&fresh, cut.prefix()));
        let tape = Arc::new(
            TapeHost::resume(
                Arc::clone(&fresh) as Arc<dyn Host>,
                cut.prefix(),
                ResumeOptions {
                    redaction_key: TAPE_KEY,
                    mode: RecordMode::Default,
                    since_start: Duration::ZERO,
                    limit: None,
                    permute: Some(permute),
                },
                Arc::clone(&journal) as Arc<dyn TapeSink>,
                Arc::new(cut.checkpoint.attempts.clone()),
            )
            .map_err(|_| "could not load its unfinished prefix")?,
        );
        if tape.live() || tape.divergence().is_some() {
            return Err("its prefix did not stage a restart".to_owned());
        }
        let reissues = Arc::new(Reissues::default());
        let observe = Arc::clone(&reissues);
        let finished = evaluate(
            self.program,
            self.case.entry,
            self.options.limits,
            &fresh,
            &tape,
            Some(Box::new(move |key, call| observe.record(key, call))),
        )
        .map_err(|_| "could not evaluate its restart")?;
        if fresh.missing_prompt() {
            return Err("its prefix lacked a verified synthetic prompt answer".to_owned());
        }
        if tape.divergence().is_some() || !tape.live() {
            return Err("its restart did not complete without divergence".to_owned());
        }
        if !fresh.golden_updates_verified() {
            return Err("its golden updates differed from the recording".to_owned());
        }
        let budget = self.check_suffix(&fresh, &journal, cut, terminal, &reissues, &finished)?;
        Ok(Restart { journal, budget })
    }

    fn check_suffix(
        &self,
        fresh: &TestingHost,
        journal: &Journal,
        cut: &Cut,
        terminal: Terminal<'_>,
        reissues: &Reissues,
        finished: &Finished,
    ) -> Result<Option<BudgetRefusal>, String> {
        journal
            .check()
            .map_err(|_| "its continuation journal is incomplete")?;
        let joined = journal.text();
        let markers = reissue_markers(&joined, cut.prefix())?;
        let report = fresh.report();
        if !report.failures.is_empty()
            || !report.mismatches.is_empty()
            || report.expectations.iter().any(|(_, ok)| !ok)
            || (self.options.strict_script && fresh.unconsumed() > 0)
        {
            return Err(
                "its resumed fixtures, script, golden or expectation checks failed".to_owned(),
            );
        }
        let finished_state = fresh.checkpoint();
        let before = &cut.checkpoint.attempts;
        let after = &finished_state.attempts;
        before.verify_resume(after, reissues, &markers)?;
        let digest = end_digest(&joined).ok_or("its continuation has no terminal reply digest")?;
        let budget = match terminal {
            Terminal::Original(original) if matches!(finished.outcome, Outcome::Returned(_)) => {
                if digest != original {
                    return Err("its terminal reply digest differs from the recording".to_owned());
                }
                None
            }
            Terminal::Original(_) => Some(
                self.prove_budget_refusal(&joined, cut, after, reissues, finished, digest)
                    .ok_or("its resumed error has no exact interrupted-reservation proof")?,
            ),
            Terminal::Budget(proof) => {
                if digest != proof.digest
                    || !proof.matches(self.program, finished)
                    || !before.unchanged(after)
                {
                    return Err(
                        "its second restart did not reproduce the proved budget refusal".to_owned(),
                    );
                }
                None
            }
        };
        let replayed = self.replay(&joined, after)?;
        if let Some(proof) = budget.as_ref().or(match terminal {
            Terminal::Budget(proof) => Some(proof),
            Terminal::Original(_) => None,
        }) {
            if !proof.matches(self.program, &replayed) {
                return Err(
                    "its joined replay did not reproduce the proved budget refusal".to_owned(),
                );
            }
        } else if !matches!(replayed.outcome, Outcome::Returned(_)) {
            return Err("its joined replay did not return successfully".to_owned());
        }
        Ok(budget)
    }

    fn prove_budget_refusal(
        &self,
        joined: &str,
        cut: &Cut,
        after: &History,
        reissues: &Reissues,
        finished: &Finished,
        digest: String,
    ) -> Option<BudgetRefusal> {
        let before = &cut.checkpoint.attempts;
        if !before.unchanged(after) {
            return None;
        }
        let which = budget_refusal::budget_dimension(self.program, finished)?;
        let key = before.unstarted_model_reissue(reissues)?;
        let prefix = cut.prefix();
        let cut_end = budget_refusal::prove(prefix, joined.strip_prefix(prefix)?, &key, &which)?;
        Some(BudgetRefusal {
            which,
            digest,
            cut_end,
        })
    }

    fn replay(&self, text: &str, prompts: &History) -> Result<Finished, &'static str> {
        let mut host = self.fresh_host();
        host.restore_prompts(prompts);
        let fresh = Arc::new(host);
        let tape = Arc::new(
            TapeHost::replay(
                Arc::clone(&fresh) as Arc<dyn Host>,
                text,
                ReplayOptions {
                    redaction_key: Some(TAPE_KEY),
                    permute: Some(self.permute()),
                    ..ReplayOptions::default()
                },
            )
            .map_err(|_| "could not load the complete tape")?,
        );
        if tape.divergence().is_some() {
            return Err("the tape failed complete verification");
        }
        let finished = evaluate(
            self.program,
            self.case.entry,
            self.options.limits,
            &fresh,
            &tape,
            None,
        )
        .map_err(|_| "could not evaluate the replay")?;
        if tape.divergence().is_some() {
            return Err("the replay diverged during evaluation");
        }
        if fresh.missing_prompt() {
            return Err("the replay lacked a verified synthetic prompt answer");
        }
        Ok(finished)
    }

    fn fresh_host(&self) -> TestingHost {
        TestingHost::new(
            self.program,
            self.root,
            test_scope(),
            self.seed,
            self.options.files.clone(),
            false,
        )
    }

    fn permute(&self) -> u64 {
        u64::from_le_bytes(self.seed[8..16].try_into().unwrap_or([3; 8])) | 1
    }
}

fn end_digest(text: &str) -> Option<String> {
    let end = json::parse(text.lines().next_back()?).ok()?;
    end.str("end").map(str::to_owned)
}

fn reissue_markers(joined: &str, prefix: &str) -> Result<HashSet<String>, &'static str> {
    let mut suffix = joined
        .strip_prefix(prefix)
        .ok_or("its continuation did not preserve the prefix")?
        .lines();
    let marker = suffix
        .next()
        .and_then(|line| json::parse(line).ok())
        .ok_or("its continuation is missing a resume marker")?;
    if marker.str("ev") != Some("resume") {
        return Err("its continuation does not begin with a resume marker");
    }
    let mut reissued = HashSet::new();
    for line in suffix.filter(|line| line.starts_with("{\"seq\":")) {
        let event = json::parse(line).map_err(|_| "its continuation contains a malformed event")?;
        match event.str("ev") {
            Some("resume") => return Err("its continuation has more than one resume marker"),
            Some("interrupted") if event.str("how") == Some("reissued") => {
                let key = event.str("key").ok_or("its reissue marker has no key")?;
                if !reissued.insert(key.to_owned()) {
                    return Err("its continuation has more than one reissue marker for a call");
                }
            }
            _ => {}
        }
    }
    Ok(reissued)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use ratio_names::{
        Loader, MemoryRegistry, PackageId, PackageName, QualifiedName, RelPath, Source,
    };

    use super::super::{Case, TestOptions, run};
    use super::{Cut, json};

    const CLOCK_CASE: &str = "private restart wall-clock coverage";
    const STALE_CASE: &str = "private restart expired cache coverage";
    static VERIFIED: AtomicUsize = AtomicUsize::new(0);

    pub(super) fn observe(case: &Case, cut: &Cut, depth: usize) {
        if case.name == CLOCK_CASE {
            VERIFIED.fetch_or(depth, Ordering::Relaxed);
        }
        if case.name == STALE_CASE
            && depth == 1
            && cut
                .prefix()
                .lines()
                .next_back()
                .and_then(|line| json::parse(line).ok())
                .is_some_and(|line| line.str("ev") == Some("cache_done"))
        {
            VERIFIED.fetch_or(4, Ordering::Relaxed);
        }
    }

    #[test]
    fn passing_runner_case_verifies_a_restart_and_a_second_restart() {
        let package = PackageId::new(Source::User, PackageName::parse("app").unwrap());
        let path = RelPath::parse("main.ratio").unwrap();
        let mut registry = MemoryRegistry::new();
        registry.set_entry(&package, path.clone());
        let source = format!(
            r#"
test "{CLOCK_CASE}" {{
    let first = time.now()
    let second = time.now()
    eval.expect(first.micros == 1767225600000000, "first wall tick")
    eval.expect(second.micros == 1767225600001000, "second wall tick")
}}

test "{STALE_CASE}" {{
    let first = cached("expired", || 1, ttl: 0ms)
    let second = cached("expired", || 2, ttl: 0ms)
    eval.expect(first == 1 and second == 2, "expired value is recomputed")
}}
"#
        );
        registry.add_file(&package, path, source.into_bytes());
        let builtin = MemoryRegistry::new();
        let loaded =
            Loader::new(&registry, &builtin).load(&QualifiedName::parse("user:app").unwrap());
        let checked = ratio_check::check(&loaded);
        let program = ratio_ir::lower_tests(&loaded, &checked).expect("lowers");
        let report = run(&program, "user:app", &TestOptions::default()).expect("runs");
        assert_eq!(report.passed, 2, "{}", report.to_json());
        assert_eq!(VERIFIED.load(Ordering::Relaxed), 7);
    }
}

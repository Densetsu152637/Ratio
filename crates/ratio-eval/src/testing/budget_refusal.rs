//! Verifies the terminal refusal caused by charging a lost synthetic model reservation.

use crate::tape::json::{self, J};
use crate::{Finished, Outcome, Prepared};

pub(super) struct BudgetRefusal {
    pub(super) which: String,
    pub(super) digest: String,
    pub(super) cut_end: usize,
}

impl BudgetRefusal {
    pub(super) fn matches(&self, program: &Prepared, finished: &Finished) -> bool {
        budget_dimension(program, finished).as_deref() == Some(&self.which)
    }
}

pub(super) fn budget_dimension(program: &Prepared, finished: &Finished) -> Option<String> {
    let Outcome::Raised(error) = &finished.outcome else {
        return None;
    };
    (error.kind(program) == "Budget")
        .then(|| error.budget(program))
        .flatten()
}

/// The interrupted reservation must be the one just admitted at the cut. The
/// joined tape must settle that entire hold before refusing exactly its retry.
pub(super) fn prove(prefix: &str, suffix: &str, key: &str, which: &str) -> Option<usize> {
    let admission = json::parse(prefix.lines().next_back()?).ok()?;
    let held = admission.get("held")?;
    let frame = admission.str("frame")?;
    let model = admission.get("model")?;
    if !is_event(&admission, "admit", key) || held.uint(which)? == 0 {
        return None;
    }

    let mut lines = suffix.split_inclusive('\n');
    let resume = lines.next()?;
    let interrupted = lines.next()?;
    let settlement = lines.next()?;
    let refusal = lines.next()?;
    let marked = json::parse(interrupted).ok()?;
    let complete = json::parse(settlement).ok()?;
    let refused = json::parse(refusal).ok()?;
    if json::parse(resume).ok()?.str("ev") != Some("resume")
        || !is_event(&marked, "interrupted", key)
        || marked.str("how") != Some("reissued")
        || !is_event(&complete, "complete", key)
        || complete.get("actual") != Some(held)
        || !is_event(&refused, "refuse", key)
        || refused.str("frame") != Some(frame)
        || refused.str("which") != Some(which)
        || refused.get("model") != Some(model)
    {
        return None;
    }
    // The refusal must explain the terminal error, not just precede an unrelated failure.
    for line in lines {
        let item = json::parse(line).ok()?;
        if item.str("end").is_none() && item.str("ev") != Some("steps") {
            return None;
        }
    }
    Some(prefix.len() + resume.len() + interrupted.len() + settlement.len() + refusal.len())
}

fn is_event(line: &J, event: &str, key: &str) -> bool {
    line.str("ev") == Some(event) && line.str("key") == Some(key)
}

#[cfg(test)]
mod tests {
    use super::prove;

    #[test]
    fn budget_refusal_requires_the_exact_hold_settlement_and_key() {
        let prefix = concat!(
            r#"{"ev":"admit","key":"call","frame":"cap","held":{"tokens":9},"model":{}}"#,
            "\n"
        );
        let suffix = concat!(
            "{\"ev\":\"resume\"}\n",
            "{\"ev\":\"interrupted\",\"key\":\"call\",\"how\":\"reissued\"}\n",
            "{\"ev\":\"complete\",\"key\":\"call\",\"actual\":{\"tokens\":9}}\n",
            "{\"ev\":\"refuse\",\"key\":\"call\",\"frame\":\"cap\",\"which\":\"tokens\",\"model\":{}}\n",
            "{\"end\":\"budget\"}\n"
        );
        assert!(prove(prefix, suffix, "call", "tokens").is_some());
        assert_eq!(prove(prefix, suffix, "call", "model_calls"), None);
        assert_eq!(prove(prefix, suffix, "other", "tokens"), None);
        assert_eq!(
            prove(
                prefix,
                &suffix.replace(r#""actual":{"tokens":9}"#, r#""actual":{}"#),
                "call",
                "tokens"
            ),
            None
        );
    }
}

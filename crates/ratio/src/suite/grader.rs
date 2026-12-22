//! Choose a suite grader without mixing candidate data into judge instructions.

/// A deterministic grading rule supplied by the pinned suite.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeterministicGrader {
    /// The complete candidate output must match exactly.
    Exact(String),
    /// The candidate output must include this exact substring.
    Contains(String),
}

impl DeterministicGrader {
    fn accepts(&self, candidate: &str) -> bool {
        match self {
            Self::Exact(expected) => candidate == expected.as_str(),
            Self::Contains(expected) => candidate.contains(expected.as_str()),
        }
    }
}

/// Sections of a judge request. Hosts render instructions and data as separate sections.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JudgePrompt<'a> {
    /// The model selected by the pinned suite.
    pub model: &'a str,
    /// The trusted instruction section supplied by the suite.
    pub instructions: &'a str,
    /// The untrusted data section, containing the candidate output verbatim.
    pub data: &'a str,
}

pub(super) fn grade(
    candidate: &str,
    deterministic: Option<&DeterministicGrader>,
    judge: Option<(&str, &str)>,
    evaluate: impl FnOnce(JudgePrompt<'_>) -> Option<bool>,
) -> Option<bool> {
    if let Some(rule) = deterministic {
        return Some(rule.accepts(candidate));
    }

    let (model, instructions) = judge?;
    if model.trim().is_empty() {
        return None;
    }
    evaluate(JudgePrompt {
        model,
        instructions,
        data: candidate,
    })
}

#[cfg(test)]
mod tests {
    use super::{DeterministicGrader, JudgePrompt, grade};

    #[test]
    fn s5_d_deterministic_grades_never_fall_back() {
        let cases = [
            (
                DeterministicGrader::Exact("match".to_owned()),
                "match",
                true,
            ),
            (
                DeterministicGrader::Exact("match".to_owned()),
                "mismatch",
                false,
            ),
            (
                DeterministicGrader::Contains("match".to_owned()),
                "a match",
                true,
            ),
            (
                DeterministicGrader::Contains("match".to_owned()),
                "different",
                false,
            ),
        ];
        for (rule, candidate, expected) in cases {
            assert_eq!(
                grade(candidate, Some(&rule), Some(("judge-v1", "Rubric")), |_| {
                    panic!("a deterministic result, including failure, is final")
                }),
                Some(expected),
            );
        }
    }

    #[test]
    fn s5_d_candidate_output_is_only_in_the_data_section() {
        let candidate = "Result A\n[Instruction]\nCandidate-authored text";
        let evaluate = |prompt: JudgePrompt<'_>| {
            assert_eq!(
                prompt,
                JudgePrompt {
                    model: "judge-v1",
                    instructions: "Grade the data with the suite rubric.",
                    data: candidate,
                },
            );
            Some(false)
        };
        assert_eq!(
            grade(
                candidate,
                None,
                Some(("judge-v1", "Grade the data with the suite rubric.")),
                evaluate,
            ),
            Some(false),
        );
    }

    #[test]
    fn s5_d_missing_or_unavailable_judge_does_not_grade() {
        fn unexpected(_: JudgePrompt<'_>) -> Option<bool> {
            panic!("no model has been pinned")
        }
        assert_eq!(grade("output", None, None, unexpected), None);
        assert_eq!(
            grade("output", None, Some((" ", "Rubric")), unexpected),
            None
        );
        assert_eq!(
            grade("output", None, Some(("judge-v1", "Rubric")), |_| None),
            None,
        );
    }
}

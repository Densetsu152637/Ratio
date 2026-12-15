//! Why a program could not be prepared.

/// Why a program could not be prepared.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PrepareError {
    /// A prelude enum the interpreter needs is missing from the program (a lowering bug).
    MissingRuntime(&'static str),
    /// The program is nested too deeply to prepare on this stack.
    TooDeep,
}

impl std::fmt::Display for PrepareError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PrepareError::MissingRuntime(n) => {
                write!(f, "the program lacks the prelude enum `{n}`")
            }
            PrepareError::TooDeep => f.write_str("the program is nested too deeply to prepare"),
        }
    }
}

impl std::error::Error for PrepareError {}

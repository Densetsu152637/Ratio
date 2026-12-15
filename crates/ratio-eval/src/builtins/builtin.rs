//! A built-in's table entry: its class, sizing, flags and implementation.

use std::fmt::Debug;

use crate::error::RtError;
use crate::machine::Cx;
use crate::value::Value;

use super::call::Task;
use super::class::{Class, Sizes};
use super::regex::Compiled;

pub(super) type Args = [Option<Value>];
/// A pure built-in's implementation.
pub(crate) type PureFn = fn(&mut Cx<'_>, &Args) -> Result<Value, RtError>;
type TaskFn = fn(&mut Cx<'_>, &Args) -> Result<Box<dyn Task>, RtError>;

/// How a built-in's inputs are sized: from the arguments, or (`re`) from the arguments and
/// the compiled pattern.
#[derive(Clone, Copy)]
pub(crate) enum Sizer {
    /// Sized from the arguments.
    Args(fn(&Args) -> Sizes),
    /// Sized from the arguments and the compiled pattern.
    Re(fn(&Args, &crate::re::Regex) -> Sizes),
}

/// How a built-in is implemented.
#[derive(Clone, Copy)]
pub(crate) enum Imp {
    /// A pure function of its arguments.
    Pure(PureFn),
    /// A task that calls back into the program.
    Task(TaskFn),
}

/// One built-in: its name as a program writes it, its class, how to size its inputs, what
/// else the machine must know ([`OFFLOAD`], [`REGEX`]), and its implementation.
#[derive(Clone, Copy)]
pub(crate) struct Builtin {
    /// The name a program writes.
    pub name: &'static str,
    /// The cost class.
    pub class: Class,
    /// How the inputs are sized.
    pub size: Sizer,
    /// What else the machine must know of it (the flag constants).
    pub flags: u8,
    /// The implementation.
    pub imp: Imp,
}

/// May run on the pool when its input is large (pure, no callbacks).
pub(super) const OFFLOAD: u8 = 1;
/// A `re` built-in: its first argument is a pattern, compiled before it is charged.
pub(super) const REGEX: u8 = 2 | OFFLOAD;
/// A `re` built-in that iterates over matches, debiting its later work as it goes: with a
/// pool, it is offloaded whenever the steps left could pay for a long run.
pub(super) const REGEX_ITER: u8 = 4 | REGEX;
/// Sizing the arguments reads them (a diff counts lines): the characters read are debited
/// first, as `linear`, so a refusal never leaves unpaid work.
const SCANS: u8 = 8;
pub(super) const SCANS_OFFLOAD: u8 = SCANS | OFFLOAD;
pub(super) const NONE: u8 = 0;

impl Builtin {
    /// Whether it may run on the pool when its input is large.
    pub(crate) fn offloadable(&self) -> bool {
        self.flags & OFFLOAD != 0 && matches!(self.imp, Imp::Pure(_))
    }

    /// The characters sizing reads, to be debited before it does (see [`SCANS`]).
    pub(crate) fn scan_chars(&self, args: &Args) -> u64 {
        if self.flags & SCANS == 0 {
            return 0;
        }
        args.iter()
            .flatten()
            .filter_map(Value::as_text)
            .fold(0u64, |n, t| n.saturating_add(t.len() as u64))
    }

    /// Whether its first argument is a pattern, compiled before it is charged.
    pub(crate) fn regex(&self) -> bool {
        self.flags & REGEX == REGEX
    }

    /// Whether it debits work as it goes (beyond what was charged before running).
    pub(crate) fn debits_as_it_goes(&self) -> bool {
        self.flags & REGEX_ITER == REGEX_ITER
    }

    /// The sizes of a call with these arguments (and pattern, for `re`). A pattern that did
    /// not compile is charged the work its refusal took: the built-in raises `Invalid`.
    pub(crate) fn sizes(&self, args: &Args, re: Option<&Compiled>) -> Sizes {
        match (self.size, re) {
            (Sizer::Args(f), _) => f(args),
            (Sizer::Re(f), Some(Ok(re))) => f(args, re),
            // A refused pattern is charged the work it took to refuse.
            (Sizer::Re(_), Some(Err(refusal))) => Sizes {
                c: refusal.work,
                ..Sizes::default()
            },
            (Sizer::Re(_), None) => Sizes::default(),
        }
    }
}

impl Debug for Builtin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name)
    }
}

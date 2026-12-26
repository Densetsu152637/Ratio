//! The built-in functions stage 6 implements, and the cost-class charging framework of
//! chapter 06 (`data`, "Cost classes and representations").
//!
//! Each pure built-in has a [`Class`] and is charged `1 + ⌈w / 64⌉` steps, where `w` is the
//! class's work over the sizes of its inputs (characters of text, elements of lists, entries
//! of maps, nodes of JSON) and of its output. The part that follows from the arguments is
//! debited **before** the built-in runs, so one the steps left cannot pay for raises
//! `Budget { which: steps }` without running; a `linear` built-in's output part is debited
//! when it returns (the machine does both, [`crate::machine`]). Callbacks charge their own
//! steps as any code does.
//!
//! Stage 6 carried the framework and one or more built-ins of each class; stage 7 adds every
//! `text` built-in (`text`) and the `re` built-ins (`regex`) over a linear-time engine
//! (`crate::re`). Stages 8 and 9 add the rest of chapter 06 to this table.
//!
//! A built-in's working memory (a regex VM's thread lists, `text.similarity`'s rows) is part
//! of its sizes and charged to the heap before it runs, with its steps; a pure built-in
//! without callbacks whose input is large may run on the pool ([`crate::Pool`]) instead of
//! inline, with the same result, labels and charges.

mod builtin;
mod call;
#[cfg(all(test, feature = "r6-token-pilot"))]
mod checked_token;
mod class;
mod control;
mod data_ops;
mod helpers;
mod list_ops;
mod sizing;
mod table;
mod text_ops;

pub(crate) use builtin::{Builtin, Imp, PureFn};
pub(crate) use call::{CallArgs, FitStep, HostStep, Resume, SelectStep, Task, TaskStep};
pub use class::Class;
pub(crate) use class::{Sizes, pre_work};
pub(crate) use helpers::result_variant;
pub(crate) use sizing::output_size;
pub use table::implemented;
pub(crate) use table::lookup;

use builtin::Args;
use helpers::{arg, int, list, map, new_list, new_text, opt, result_value, text};
use list_ops::Walk;
use sizing::{s_weight_first, sz, weight};

pub(crate) use table::BUILTINS;

/// The BLAKE3 hash (tape blob names, digests); the same file as stage 9's `hash` module uses.
pub(crate) mod blake3;
mod ecma;
mod either;
mod json;
mod list;
mod map;
mod maybe;
mod prompt;
mod regex;
mod text;
mod util;
mod validate;

pub(crate) use regex::{Compiled, ReCache};

// ---- stage 9: math, hash, diff, template, vec, path, url and codec (data III) ----
pub(crate) mod codec;
pub(crate) use codec::write_base64;
mod data3;
mod diff;
/// Floating-point functions the pure built-ins share.
pub(crate) mod fmath;
mod hash;
mod math;
mod path;
mod template;
/// The `time` built-ins.
pub(crate) mod time;
mod url;
/// The `vec` built-ins.
pub(crate) mod vec;

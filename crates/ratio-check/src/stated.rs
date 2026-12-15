//! The "stated" analysis's vocabulary (chapter 03, *Stated values*): which values a model or
//! another agent stated, so that none becomes an input of a formal evaluation (`C0058`).
//!
//! The analysis itself runs in the guarded-effect lint's walk ([`crate::lint`]), beside its
//! "derived" bit. This module holds what that walk carries per expression ([`Flow`]), the bits'
//! dependence on an item's parameters ([`Dep`]), what each declaration exports to its callers
//! ([`StatedSummary`]), and two tables that are part of the checker's built-in table: which
//! built-ins make a `Quote` and where its haystack is ([`haystack`]), and what each built-in
//! that takes a function gives that function's parameters ([`callbacks`]). A built-in missing
//! from either table gets the safe default: its quotes are stated, and so are its callbacks'
//! parameters and result.

use std::ops::{BitOr, BitOrAssign};

use crate::analysis::Effects;

/// The effect kinds whose results a model or another agent wrote: a model call, delegation,
/// and a tool a model chooses. Other effects (a file read, a test run, an MCP tool the program
/// names) return data, which is derived but not stated.
pub(crate) const STATED_EFFECTS: Effects = Effects::MODEL
    .union(Effects::DELEGATE)
    .union(Effects::ANY_TOOL);

/// How many parameters of an item the bits can name; later ones count as stated.
pub(crate) const PARAMS: usize = 63;

/// Why a bit may be set: for certain ([`Dep::STATED`]), or when the value bit or the quote bit
/// of one of the enclosing item's parameters is set at its call.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) struct Dep(u128);

impl Dep {
    pub(crate) const NONE: Dep = Dep(0);
    pub(crate) const STATED: Dep = Dep(1 << 127);
    const PARAM_MASK: u128 = !(1 << 127);

    /// The value bit of parameter `i`.
    pub(crate) const fn value_of(i: usize) -> Dep {
        if i < PARAMS { Dep(1 << i) } else { Dep::STATED }
    }

    /// The quote bit of parameter `i`.
    pub(crate) const fn quote_of(i: usize) -> Dep {
        if i < PARAMS {
            Dep(1 << (64 + i))
        } else {
            Dep::STATED
        }
    }

    pub(crate) const fn is_stated(self) -> bool {
        self.0 & Dep::STATED.0 != 0
    }

    pub(crate) const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// The parameter bits only.
    pub(crate) const fn params(self) -> Dep {
        Dep(self.0 & Dep::PARAM_MASK)
    }

    /// Whether any parameter bit is set.
    pub(crate) const fn has_params(self) -> bool {
        self.0 & Dep::PARAM_MASK != 0
    }

    /// The parameter bits, as `(index, quote bit)`.
    pub(crate) fn each_param(self) -> impl Iterator<Item = (usize, bool)> {
        (0..PARAMS).flat_map(move |i| {
            let value = self.0 & (1 << i) != 0;
            let quote = self.0 & (1 << (64 + i)) != 0;
            [(i, false, value), (i, true, quote)]
                .into_iter()
                .filter(|(_, _, on)| *on)
                .map(|(i, q, _)| (i, q))
        })
    }

    /// The bits at a call: each parameter bit replaced by the matching bit of its argument.
    pub(crate) fn subst(self, args: &[(Dep, Dep)]) -> Dep {
        let mut out = Dep(self.0 & Dep::STATED.0);
        for (i, quote) in self.each_param() {
            match args.get(i) {
                Some((v, q)) => out |= if quote { *q } else { *v },
                None => out |= Dep::STATED,
            }
        }
        out
    }
}

impl BitOr for Dep {
    type Output = Dep;
    fn bitor(self, other: Dep) -> Dep {
        Dep(self.0 | other.0)
    }
}

impl BitOrAssign for Dep {
    fn bitor_assign(&mut self, other: Dep) {
        self.0 |= other.0;
    }
}

/// What the lint knows of an expression: whether it is derived (the guarded-effect lint's bit,
/// unchanged), whether its plain content is stated (`s`), and whether a `Quote` or a `Computed`
/// it holds is (`q`: a quote's haystack was stated, or a stated condition chose the value).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Flow {
    pub(crate) d: bool,
    pub(crate) s: Dep,
    pub(crate) q: Dep,
}

impl Flow {
    pub(crate) const CLEAN: Flow = Flow {
        d: false,
        s: Dep::NONE,
        q: Dep::NONE,
    };
    /// Derived, and stated in both bits: what nothing is known about.
    pub(crate) const ALL: Flow = Flow {
        d: true,
        s: Dep::STATED,
        q: Dep::STATED,
    };

    /// Derived only (the lint's bit), stated in neither.
    pub(crate) const fn derived(d: bool) -> Flow {
        Flow {
            d,
            s: Dep::NONE,
            q: Dep::NONE,
        }
    }

    /// Stated in both bits, derived as given.
    pub(crate) const fn stated(d: bool) -> Flow {
        Flow {
            d,
            s: Dep::STATED,
            q: Dep::STATED,
        }
    }

    /// The bits a condition gives the value it chooses: either of its bits.
    pub(crate) fn choice(self) -> Dep {
        self.s | self.q
    }

    /// This value chosen by a condition with bits `by`: both bits gain them.
    pub(crate) fn chosen(self, by: Dep) -> Flow {
        Flow {
            d: self.d,
            s: self.s | by,
            q: self.q | by,
        }
    }

    /// The stated bits only, as a pair.
    pub(crate) fn bits(self) -> (Dep, Dep) {
        (self.s, self.q)
    }
}

impl BitOr for Flow {
    type Output = Flow;
    fn bitor(self, other: Flow) -> Flow {
        Flow {
            d: self.d || other.d,
            s: self.s | other.s,
            q: self.q | other.q,
        }
    }
}

impl BitOrAssign for Flow {
    fn bitor_assign(&mut self, other: Flow) {
        *self = *self | other;
    }
}

/// What a declaration exports to its callers, in terms of its own parameters.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct StatedSummary {
    /// The result's value and quote bits.
    pub(crate) result: (Dep, Dep),
    /// The parameter bits that reach an input of a formal evaluation, directly or as a quote's
    /// haystack: a call must not pass a stated argument there.
    pub(crate) reach: Dep,
    /// A prompt item's text `data` and `include` sections: the label as written (`None` when it
    /// is not a plain string literal, which any `ground` entry may name) and the section's bits.
    pub(crate) sections: Vec<(Option<String>, Dep)>,
}

/// Where the haystack of a quote-making built-in's quotes is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Haystack {
    /// The named argument (its text, or every passage's text).
    Arg(&'static str),
    /// The text `data` sections of the prompt argument `p` that `opts.quote.ground` names (the
    /// one text section when `ground` is absent).
    Sections,
}

/// The haystack table: each built-in that makes a `Quote`, and where its haystack is. A quote
/// is stated exactly when its haystack is. A built-in that makes quotes and has no row makes
/// stated quotes.
pub(crate) fn haystack(module: &str, name: &str) -> Option<Haystack> {
    Some(match (module, name) {
        ("text", "locate") => Haystack::Arg("source"),
        ("model", "generate_as" | "generate_rated" | "cascade") => Haystack::Sections,
        ("model", "extract") => Haystack::Arg("input"),
        ("think", "answer_from") => Haystack::Arg("passages"),
        _ => return None,
    })
}

/// Where a callback parameter's bits come from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Src {
    /// The named argument's bits (a list's elements, an option's value, a map's values).
    Arg(&'static str),
    /// Not stated (an index the built-in counts).
    Clean,
    /// Stated.
    Stated,
    /// The result bits of the named callback argument (an accumulator, a fold's `Result`).
    Result(&'static str),
    /// The package's `state`, as every read of it.
    State,
    /// A `Computed` the evaluator made from a model's object: as the value a `Done` binds.
    Minted,
    /// The union of these.
    Join(&'static [Src]),
}

/// One callback of a built-in: the parameter that holds it (and the field of that argument's
/// record, for `Stop.until`), and the source of each of the callback's own parameters.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Callback {
    pub(crate) param: &'static str,
    pub(crate) field: Option<&'static str>,
    pub(crate) params: &'static [Src],
}

/// A row of the callback table.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Row {
    /// Its callbacks, and whether its result is stated whatever its arguments (`cached`, `once`).
    Callbacks(&'static [Callback], bool),
    /// Every callback parameter and the result are stated (model text, or states built from
    /// model output).
    Stated,
}

/// A callback held by the parameter itself (not a field of it).
macro_rules! cb {
    ($param:expr, $params:expr $(,)?) => {
        Callback {
            param: $param,
            field: None,
            params: $params,
        }
    };
}

const XS: &[Src] = &[Src::Arg("xs")];
const FOLD: &[Src] = &[
    Src::Join(&[Src::Arg("init"), Src::Result("f")]),
    Src::Arg("xs"),
];
const REDUCE: &[Src] = &[
    Src::Join(&[Src::Arg("xs"), Src::Result("f")]),
    Src::Join(&[Src::Arg("xs"), Src::Result("f")]),
];
const UNTIL_STATE: Src = Src::Join(&[Src::Arg("init"), Src::Result("step")]);

/// The callback table: what each built-in that takes a function gives that function's
/// parameters, and when its result is stated beyond the default rule. The default rule, which
/// a row only adds to: a built-in's result has the bits of every data argument and of every
/// callback's result. A built-in with a function parameter and no row gets stated callback
/// parameters and a stated result.
#[allow(
    clippy::too_many_lines,
    reason = "one table, one arm per group of built-ins"
)]
pub(crate) fn callbacks(module: &str, name: &str) -> Option<Row> {
    use Src::{Arg, Clean, Join, Minted, Result, State, Stated};
    Some(match (module, name) {
        (
            "list",
            "map" | "flat_map" | "filter" | "filter_map" | "find" | "find_index" | "any" | "all"
            | "count" | "partition" | "take_while",
        )
        | ("either", "traverse")
        | ("control", "par_map" | "par_map_settled") => Row::Callbacks(&[cb!("f", XS)], false),
        ("list", "sort_by" | "min_by" | "max_by" | "unique_by" | "group_by")
        | ("map", "count_by") => Row::Callbacks(&[cb!("key", XS)], false),
        ("list", "comprehend") => Row::Callbacks(&[cb!("keep", XS), cb!("f", XS)], false),
        ("list", "map_indexed") => Row::Callbacks(&[cb!("f", &[Clean, Arg("xs")])], false),
        ("list", "zip_with") => Row::Callbacks(&[cb!("f", &[Arg("xs"), Arg("ys")])], false),
        ("list", "fold" | "scan") => Row::Callbacks(&[cb!("f", FOLD)], false),
        ("list", "reduce") => Row::Callbacks(&[cb!("f", REDUCE)], false),
        ("map", "map_values") => Row::Callbacks(&[cb!("f", &[Arg("m")])], false),
        ("map", "update") => {
            Row::Callbacks(&[cb!("f", &[Join(&[Arg("m"), Arg("default")])])], false)
        }
        ("map", "filter") => Row::Callbacks(&[cb!("f", &[Arg("m"), Arg("m")])], false),
        ("either", "map" | "and_then" | "unwrap_or_else" | "map_err" | "or_else") => {
            Row::Callbacks(&[cb!("f", &[Arg("r")])], false)
        }
        ("maybe", "map" | "and_then") => Row::Callbacks(&[cb!("f", &[Arg("x")])], false),
        ("maybe", "filter") => Row::Callbacks(&[cb!("p", &[Arg("x")])], false),
        ("maybe", "or_else" | "unwrap_or_else")
        | ("control", "result" | "retry" | "timeout")
        | ("trace", "span")
        | ("eval", "timer") => Row::Callbacks(&[cb!("f", &[])], false),
        ("control", "fallback" | "par" | "race") => Row::Callbacks(&[cb!("fs", &[])], false),
        ("control", "cached" | "once") => Row::Callbacks(&[cb!("f", &[])], true),
        ("control", "memo") => Row::Callbacks(&[cb!("f", &[Stated])], false),
        ("control", "par_fold") => Row::Callbacks(
            &[
                cb!("f", XS),
                cb!(
                    "step",
                    &[Join(&[Arg("init"), Result("step")]), Clean, Result("f")],
                ),
            ],
            false,
        ),
        ("state", "update") => Row::Callbacks(&[cb!("f", &[State])], false),
        ("think", "until") => Row::Callbacks(
            &[
                cb!("step", &[UNTIL_STATE]),
                Callback {
                    param: "stop",
                    field: Some("until"),
                    params: &[UNTIL_STATE],
                },
                cb!("score", &[UNTIL_STATE]),
            ],
            false,
        ),
        ("think", "formalise") => Row::Callbacks(&[cb!("validate", &[Minted])], false),
        ("think", "check") => Row::Callbacks(
            &[Callback {
                param: "checks",
                field: Some("run"),
                params: &[Arg("value")],
            }],
            false,
        ),
        ("model", "verify_example") => Row::Callbacks(
            &[Callback {
                param: "checks",
                field: Some("run"),
                params: &[Arg("example")],
            }],
            false,
        ),
        // `context.safe_point` brings another agent's steering text into the result and
        // `context.compact` is the engine's model summarising: neither declares the `model`
        // effect (the bridge sends those to the model path), so their results are stated here.
        ("context", "safe_point" | "compact")
        | ("model", "stream" | "loop" | "rank")
        | (
            "think",
            "consensus" | "refine" | "vote" | "self_consistency" | "best_of" | "debate"
            | "tree_search" | "beam_search" | "mcts",
        ) => Row::Stated,
        _ => return None,
    })
}

/// The built-ins with a function parameter that take the default (stated callback parameters
/// and result) on purpose; every other one has a row ([`callbacks`]).
#[cfg(test)]
pub(crate) const DEFAULT_CALLBACKS: &[(&str, &str)] = &[
    // `accept` judges a model's reply: what it is given is the model's.
    ("model", "cascade"),
];

#[cfg(test)]
mod tests {
    use ratio_syntax::ast::ItemKind;

    use super::{DEFAULT_CALLBACKS, callbacks};

    /// Whether `text` names `word` as a whole word.
    fn names(text: &str, word: &str) -> bool {
        text.match_indices(word).any(|(i, _)| {
            let before = text[..i].chars().next_back();
            let after = text[i + word.len()..].chars().next();
            let edge = |c: Option<char>| c.is_none_or(|c| !(c.is_alphanumeric() || c == '_'));
            edge(before) && edge(after)
        })
    }

    /// Every built-in with a parameter that may hold a function (a function type, or a shared
    /// type that holds one, such as `Stop`) has a callback row, or is listed as taking the
    /// default.
    #[test]
    fn every_callback_built_in_has_a_row_or_takes_the_default_on_purpose() {
        let mut internal = Vec::new();
        let modules = crate::check::std_modules(&mut internal);
        assert!(internal.is_empty(), "{internal:?}");
        // The shared types that hold a function, to a fixpoint.
        let mut holders: Vec<String> = Vec::new();
        loop {
            let before = holders.len();
            for m in modules.iter().filter(|m| m.name == "prelude") {
                for item in &m.module.items {
                    let name = match &item.kind {
                        ItemKind::Type(d) => &d.name.name,
                        ItemKind::Enum(d) => &d.name.name,
                        _ => continue,
                    };
                    let text = &m.source[item.span.start..item.span.end];
                    let holds =
                        text.contains("fn(") || holders.iter().any(|h| h != name && names(text, h));
                    if holds && !holders.contains(name) {
                        holders.push(name.clone());
                    }
                }
            }
            if holders.len() == before {
                break;
            }
        }
        let mut missing = Vec::new();
        let mut rows = 0;
        for m in modules.iter().filter(|m| m.name != "prelude") {
            for item in &m.module.items {
                let ItemKind::Fn(decl) = &item.kind else {
                    continue;
                };
                let takes_fn = decl.params.iter().any(|p| {
                    let text = &m.source[p.ty.span.start..p.ty.span.end];
                    text.contains("fn(") || holders.iter().any(|h| names(text, h))
                });
                if !takes_fn {
                    continue;
                }
                let name = crate::builtins::builtin_name(&decl.name.name);
                if callbacks(m.name, name).is_some() {
                    rows += 1;
                } else if !DEFAULT_CALLBACKS.contains(&(m.name, name)) {
                    missing.push(format!("{}.{name}", m.name));
                }
            }
        }
        assert!(rows > 40, "only {rows} rows matched");
        assert!(missing.is_empty(), "no callback row: {missing:?}");
    }
}

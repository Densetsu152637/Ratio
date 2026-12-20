//! What each declaration may do and which trust sites it reaches, after the types are checked
//! (stage 5): the summary `harnesses.check` gives (chapter 08) and the trust-site lists of
//! chapter 03 ("Conversion": listed **transitively**).
//!
//! The call graph has an edge from an item to every declaration its source names (a call, a
//! function value, a constant): effects are counted where a function value is made or named,
//! as for purity (`effects`), so calling a function value adds nothing, except that calling a
//! *harness* value (a parameter, a `meta.harness` result) may do anything a harness can, and
//! counts as every kind of effect. Over the graph, each item's effect kinds, tools and trust
//! sites are the union of its own and its callees' (a worklist over the reverse graph, so the
//! work is linear in the graph times the few effect kinds and tools). Trust-site sets are
//! bounded: past [`MAX_SITE_WORK`] set insertions every item is said to reach every site of the
//! package, a superset, which is the safe direction for a list a reviewer approves.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use ratio_names::ModuleId;
use ratio_syntax::Span;
use ratio_syntax::ast::ItemKind;

use crate::builtins::TrustKind;
use crate::check::{Checker, ItemSig};
use crate::tables::{ItemRef, Key, Origin, Res};
use crate::types::TypeId;

/// The kinds of effect chapter 07's summary distinguishes, as a set.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Effects(u8);

impl Effects {
    /// No effect.
    pub const NONE: Effects = Effects(0);
    /// Writes files or other persistent state the user owns.
    pub const WRITE: Effects = Effects(1);
    /// Runs a command.
    pub const COMMAND: Effects = Effects(2);
    /// Reaches the network.
    pub const NETWORK: Effects = Effects(4);
    /// Delegates to another agent.
    pub const DELEGATE: Effects = Effects(8);
    /// Runs tools a model chooses (`tools.call_tool`, `tools.dispatch`, `model.loop`): "any
    /// tool of the frame".
    pub const ANY_TOOL: Effects = Effects(16);
    /// Calls a model.
    pub const MODEL: Effects = Effects(32);
    /// An effect of another kind (reads, engine state, the session).
    pub const OTHER: Effects = Effects(64);
    /// May reach a secrecy sink (chapter 03): a built-in marked `@secrecy_sink`, and, failing
    /// closed, every effectful built-in not marked `@local` (a model call may go to a hosted
    /// model; an effect of unknown kind may send its arguments anywhere).
    pub const SINK: Effects = Effects(128);
    /// What a harness value may do when called: anything.
    pub const ALL: Effects = Effects(255);
    /// The kinds the guarded-effect lint watches (chapter 03: writes, commands, delegation,
    /// the network, and any tool).
    pub const GUARDED: Effects = Effects(1 | 2 | 4 | 8 | 16);

    const NAMES: [(Effects, &'static str); 8] = [
        (Effects::WRITE, "write"),
        (Effects::COMMAND, "command"),
        (Effects::NETWORK, "network"),
        (Effects::DELEGATE, "delegate"),
        (Effects::ANY_TOOL, "any_tool"),
        (Effects::MODEL, "model"),
        (Effects::OTHER, "other"),
        (Effects::SINK, "secrecy_sink"),
    ];

    /// The kind called `name` in the built-in table's `@effect(name)`.
    #[must_use]
    pub fn named(name: &str) -> Option<Effects> {
        Effects::NAMES
            .iter()
            .find(|(_, n)| *n == name)
            .map(|(e, _)| *e)
    }

    /// The effects of both sets together.
    #[must_use]
    pub const fn union(self, other: Effects) -> Effects {
        Effects(self.0 | other.0)
    }

    /// Whether the sets have an effect in common.
    #[must_use]
    pub const fn intersects(self, other: Effects) -> bool {
        self.0 & other.0 != 0
    }

    /// Whether every effect of `other` is in `self`.
    #[must_use]
    pub const fn contains(self, other: Effects) -> bool {
        self.0 & other.0 == other.0
    }

    /// Whether the set has no effect.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// The names of the kinds in the set, in a fixed order.
    #[must_use]
    pub fn names(self) -> Vec<&'static str> {
        Effects::NAMES
            .iter()
            .filter(|(e, _)| self.contains(*e))
            .map(|(_, n)| *n)
            .collect()
    }
}

/// A call of `trust`, `as_task` or `declassify` in a checked module.
#[derive(Clone, Debug)]
pub struct TrustSite {
    pub kind: TrustKind,
    pub module: ModuleId,
    /// The call.
    pub span: Span,
    /// The item it is written in, by index in its module.
    pub item: usize,
    /// The type it converts to (`T` of `trust` and `declassify`; `Brief` for `as_task`).
    pub ty: TypeId,
    /// The `because` text, when it is a string literal without interpolations.
    pub reason: Option<String>,
}

/// A call of `meta.harness`: the name it loads, when written as a literal.
#[derive(Clone, Debug)]
pub struct Load {
    pub module: ModuleId,
    pub span: Span,
    pub item: usize,
    /// `None` when the name is computed, so what it loads cannot be known before it runs.
    pub name: Option<String>,
}

/// [`Summary::quote_generic`]: a restorer that has no checker (`C0054`).
pub const QUOTE_UNCHECKED: u8 = 1;
/// [`Summary::quote_generic`]: a restorer that has no evidence (`C0055`).
pub const QUOTE_NO_EVIDENCE: u8 = 2;
/// [`Summary::quote_generic`]: a keeper that cannot check a `Verified` (`C0056`: `cached`,
/// `memo` and `once`).
pub const VERIFIED_UNCHECKED: u8 = 4;
/// [`Summary::quote_generic`]: a restorer or keeper that cannot check a `Computed` (`C0057`:
/// `json.decode`, a model reply's type, `cached`, `memo` and `once`).
pub const COMPUTED_UNCHECKED: u8 = 8;

/// What one item of a checked module may do, its own and through everything it names.
#[derive(Clone, Debug, Default)]
pub struct Summary {
    pub effects: Effects,
    /// The tools it may run by name, sorted (`mcp__*` for any MCP tool).
    pub tools: Vec<String>,
    /// The trust sites it reaches, by index into [`crate::Checked::trust_sites`], sorted.
    pub trust_sites: Arc<[usize]>,
    /// The `meta.harness` loads it reaches, by index into [`crate::Checked::loads`], sorted.
    pub loads: Arc<[usize]>,
    /// Whether a generic declaration may reach a built-in that cannot check a `Quote` at a type
    /// that mentions a type parameter, so that instantiated at a type holding a `Quote` it would
    /// hold one there: [`QUOTE_UNCHECKED`] for `json.decode`, `cached`, `memo` and `once`
    /// (`C0054`), [`QUOTE_NO_EVIDENCE`] for `model.chat_as` and `think.steps` (`C0055`),
    /// [`VERIFIED_UNCHECKED`] and [`COMPUTED_UNCHECKED`] for the keepers and restorers of a
    /// `Verified` and a `Computed` (`C0056`, `C0057`). It
    /// spreads from a callee only into generic callers.
    pub quote_generic: u8,
}

/// The entries of trust-site and load sets the analysis builds before it gives up and lists
/// every site for every item.
pub const MAX_SITE_WORK: usize = 4_000_000;

/// What the checker recorded while checking bodies, for the analysis.
#[derive(Clone, Debug, Default)]
pub(crate) struct Records {
    pub(crate) trust_sites: Vec<(ModuleId, Span, TrustKind, TypeId, Option<String>)>,
    pub(crate) loads: Vec<(ModuleId, Span, Option<String>)>,
    /// Calls of harness values.
    pub(crate) harness_calls: Vec<(ModuleId, Span)>,
    /// Calls of `context.main` (stage 21: an authored package calls it only in a `@task`).
    pub(crate) main_calls: Vec<(ModuleId, Span)>,
    /// Generic declarations named as values: where, which, and their type arguments.
    pub(crate) value_uses: Vec<(ModuleId, Span, ItemRef, Vec<TypeId>)>,
    /// Calls of a built-in that cannot check a `Quote`, at a type that mentions a type
    /// parameter of the enclosing declaration.
    pub(crate) quote_params: Vec<(ModuleId, Span, u8)>,
}

/// The analysis's results.
#[derive(Clone, Debug, Default)]
pub(crate) struct Results {
    pub(crate) trust_sites: Vec<TrustSite>,
    pub(crate) loads: Vec<Load>,
    pub(crate) summaries: HashMap<(ModuleId, usize), Summary>,
    pub(crate) approximate: bool,
    pub(crate) value_uses: Vec<(ModuleId, Span, ItemRef, Vec<TypeId>)>,
}

/// The index of the item of `starts` (sorted item start offsets) whose span holds `at`.
fn enclosing(starts: &[(usize, usize)], at: usize) -> Option<usize> {
    let i = starts.partition_point(|(start, _)| *start <= at);
    starts.get(i.checked_sub(1)?).map(|(_, index)| *index)
}

impl Checker<'_> {
    /// Builds the call graph and each item's summary.
    pub(crate) fn analyse(&mut self) -> Results {
        let mut out = Results::default();
        let mut g = self.graph_nodes();
        self.graph_edges(&mut g);
        self.place_records(&mut g, &mut out);
        g.close();
        self.summarise(g, out)
    }

    /// The nodes of the call graph: every item of every checked module.
    fn graph_nodes(&self) -> Graph {
        let mut node_of: HashMap<(ModuleId, usize), usize> = HashMap::new();
        let mut nodes: Vec<(ModuleId, usize)> = Vec::new();
        let mut starts: Vec<Vec<(usize, usize)>> = vec![Vec::new(); self.loaded.modules.len()];
        for (m, starts) in starts.iter_mut().enumerate() {
            if !self.checked[m] {
                continue;
            }
            for (index, item) in self.loaded.modules[m].ast.items.iter().enumerate() {
                node_of.insert((ModuleId(m), index), nodes.len());
                nodes.push((ModuleId(m), index));
                starts.push((item.span.start, index));
            }
            starts.sort_unstable();
        }
        let n = nodes.len();
        Graph {
            nodes,
            node_of,
            starts,
            effects: vec![Effects::NONE; n],
            tools: vec![BTreeSet::new(); n],
            sites: vec![BTreeSet::new(); n],
            loads: vec![BTreeSet::new(); n],
            edges: vec![Vec::new(); n],
            quote_generic: vec![0u8; n],
        }
    }

    /// The edges of the call graph (an item names another) and each item's own effects and
    /// tools, from the standard built-ins it names.
    fn graph_edges(&self, g: &mut Graph) {
        for (m, table) in self.tables.iter().enumerate() {
            if !self.checked[m] {
                continue;
            }
            let mut named: Vec<(Key, ItemRef)> = table
                .res
                .iter()
                .filter_map(|(k, r)| match r {
                    Res::Item(r) => Some((*k, *r)),
                    _ => None,
                })
                .collect();
            named.sort_unstable();
            for (key, r) in named {
                let Some(index) = g.starts.get(m).and_then(|s| enclosing(s, key.start)) else {
                    continue;
                };
                let Some(&from) = g.node_of.get(&(ModuleId(m), index)) else {
                    continue;
                };
                match r.origin {
                    Origin::Module(other) => {
                        if let Some(&to) = g.node_of.get(&(other, r.index)) {
                            g.edges[from].push(to);
                        }
                    }
                    Origin::Std(_) => {
                        if let ItemSig::Fn(sig) = self.sig(r) {
                            g.effects[from] = g.effects[from].union(sig.traits.effects);
                            g.tools[from].extend(sig.traits.tools.iter().cloned());
                        }
                    }
                }
            }
        }
    }

    /// Places what the checker recorded while it ran (value uses, harness calls, quote
    /// parameters, trust sites and loads) on the items that hold it.
    fn place_records(&mut self, g: &mut Graph, out: &mut Results) {
        let mut records = std::mem::take(&mut self.records);
        // The authored rules read these after the analysis.
        self.records.main_calls = std::mem::take(&mut records.main_calls);
        // The obligation check reads the harness calls after the analysis (R-HL/R6).
        self.records
            .harness_calls
            .clone_from(&records.harness_calls);
        out.value_uses = std::mem::take(&mut records.value_uses)
            .into_iter()
            .map(|(m, span, r, targs)| {
                let targs = targs.into_iter().map(|t| self.types.resolve(t)).collect();
                (m, span, r, targs)
            })
            .collect();
        // In module and source order, each call once.
        records
            .trust_sites
            .sort_by_key(|(m, span, ..)| (*m, span.start, span.end));
        records
            .trust_sites
            .dedup_by_key(|(m, span, ..)| (*m, span.start, span.end));
        records
            .loads
            .sort_by_key(|(m, span, _)| (*m, span.start, span.end));
        records
            .loads
            .dedup_by_key(|(m, span, _)| (*m, span.start, span.end));
        for (module, span) in &records.harness_calls {
            if let Some((from, _)) = g.node(*module, span.start) {
                g.effects[from] = Effects::ALL;
            }
        }
        for (module, span, bit) in &records.quote_params {
            if let Some((from, _)) = g.node(*module, span.start) {
                g.quote_generic[from] |= bit;
            }
        }
        for (module, span, kind, ty, reason) in records.trust_sites {
            let Some((from, item)) = g.node(module, span.start) else {
                continue;
            };
            g.sites[from].insert(out.trust_sites.len());
            out.trust_sites.push(TrustSite {
                kind,
                module,
                span,
                item,
                ty,
                reason,
            });
        }
        for (module, span, name) in records.loads {
            let Some((from, item)) = g.node(module, span.start) else {
                continue;
            };
            g.loads[from].insert(out.loads.len());
            out.loads.push(Load {
                module,
                span,
                item,
                name,
            });
        }
    }

    /// Each item's summary: its closed effects, tools and quote reach, and the trust sites and
    /// loads it reaches (all of them past the work bound).
    fn summarise(&self, mut g: Graph, mut out: Results) -> Results {
        self.close_quote_reach(&mut g);
        let n = g.nodes.len();
        let final_sites: Vec<Arc<[usize]>>;
        let final_loads: Vec<Arc<[usize]>>;
        // Trust sites and loads: over the strongly connected components of the call graph,
        // callees first, each component's set is its members' own and its callees' sets,
        // within a work bound.
        let (comp_sites, comp_loads, comp_of) = components(&g.edges, &g.sites, &g.loads, &mut out);
        if out.approximate {
            let all_sites: Arc<[usize]> = (0..out.trust_sites.len()).collect();
            let all_loads: Arc<[usize]> = (0..out.loads.len()).collect();
            final_sites = vec![all_sites; n];
            final_loads = vec![all_loads; n];
        } else {
            final_sites = comp_of.iter().map(|c| comp_sites[*c].clone()).collect();
            final_loads = comp_of.iter().map(|c| comp_loads[*c].clone()).collect();
        }
        for (i, (module, index)) in g.nodes.iter().enumerate() {
            let item = &self.loaded.modules[module.0].ast.items[*index];
            if matches!(
                item.kind,
                ItemKind::Import(_) | ItemKind::Type(_) | ItemKind::Enum(_)
            ) {
                continue;
            }
            out.summaries.insert(
                (*module, *index),
                Summary {
                    effects: g.effects[i],
                    tools: g.tools[i].iter().cloned().collect(),
                    trust_sites: final_sites[i].clone(),
                    loads: final_loads[i].clone(),
                    quote_generic: g.quote_generic[i],
                },
            );
        }
        out
    }

    /// Quote-restoring reach: a generic caller of a declaration that reaches one does too (a
    /// declaration without type parameters cannot carry one forward).
    fn close_quote_reach(&self, g: &mut Graph) {
        let generic: Vec<bool> = g
            .nodes
            .iter()
            .map(|(m, index)| {
                matches!(
                    self.sig(ItemRef { origin: Origin::Module(*m), index: *index }),
                    ItemSig::Fn(sig) if !sig.type_params.is_empty()
                )
            })
            .collect();
        let callers = g.callers();
        let mut work: Vec<usize> = (0..g.nodes.len())
            .filter(|i| g.quote_generic[*i] != 0)
            .collect();
        while let Some(i) = work.pop() {
            for &c in &callers[i] {
                if generic[c] && g.quote_generic[c] | g.quote_generic[i] != g.quote_generic[c] {
                    g.quote_generic[c] |= g.quote_generic[i];
                    work.push(c);
                }
            }
        }
    }
}

/// The call graph under construction: an item is a node, an item naming another is an edge,
/// and each node carries what it does itself.
struct Graph {
    nodes: Vec<(ModuleId, usize)>,
    node_of: HashMap<(ModuleId, usize), usize>,
    /// Each module's item start offsets with the item's index, sorted.
    starts: Vec<Vec<(usize, usize)>>,
    effects: Vec<Effects>,
    tools: Vec<BTreeSet<String>>,
    sites: Vec<BTreeSet<usize>>,
    loads: Vec<BTreeSet<usize>>,
    edges: Vec<Vec<usize>>,
    quote_generic: Vec<u8>,
}

impl Graph {
    /// The node and item index of the item of `module` whose span holds offset `at`.
    fn node(&self, module: ModuleId, at: usize) -> Option<(usize, usize)> {
        enclosing(self.starts.get(module.0)?, at)
            .and_then(|index| self.node_of.get(&(module, index)).map(|n| (*n, index)))
    }

    /// For each node, the nodes that name it.
    fn callers(&self) -> Vec<Vec<usize>> {
        let mut callers: Vec<Vec<usize>> = vec![Vec::new(); self.nodes.len()];
        for (from, to) in self.edges.iter().enumerate() {
            for t in to {
                callers[*t].push(from);
            }
        }
        callers
    }

    /// Sorts the edges and closes the effects and tools over them: few kinds, so each item's
    /// set grows a bounded number of times.
    fn close(&mut self) {
        for e in &mut self.edges {
            e.sort_unstable();
            e.dedup();
        }
        let callers = self.callers();
        let mut work: Vec<usize> = (0..self.nodes.len()).collect();
        while let Some(i) = work.pop() {
            for &c in &callers[i] {
                let before = (self.effects[c], self.tools[c].len());
                self.effects[c] = self.effects[c].union(self.effects[i]);
                let add: Vec<String> = self.tools[i].difference(&self.tools[c]).cloned().collect();
                self.tools[c].extend(add);
                if (self.effects[c], self.tools[c].len()) != before {
                    work.push(c);
                }
            }
        }
    }
}

/// Per strongly connected component of the call graph (Tarjan's algorithm, iterative, which
/// emits each component after every component it reaches): the sites and loads it reaches,
/// and each node's component. Past [`MAX_SITE_WORK`] entries, `out.approximate` is set.
#[allow(clippy::type_complexity, reason = "three parallel results")]
fn components(
    edges: &[Vec<usize>],
    sites: &[BTreeSet<usize>],
    loads: &[BTreeSet<usize>],
    out: &mut Results,
) -> (Vec<Arc<[usize]>>, Vec<Arc<[usize]>>, Vec<usize>) {
    let n = edges.len();
    let (mut index, mut low) = (vec![usize::MAX; n], vec![0usize; n]);
    let (mut on_stack, mut stack) = (vec![false; n], Vec::new());
    let mut comp_of = vec![usize::MAX; n];
    let mut comp_sites: Vec<Arc<[usize]>> = Vec::new();
    let mut comp_loads: Vec<Arc<[usize]>> = Vec::new();
    let mut next = 0usize;
    let mut spent = 0usize;
    for root in 0..n {
        if index[root] != usize::MAX {
            continue;
        }
        let mut frames: Vec<(usize, usize)> = vec![(root, 0)];
        index[root] = next;
        low[root] = next;
        next += 1;
        stack.push(root);
        on_stack[root] = true;
        while let Some(&mut (v, ref mut edge)) = frames.last_mut() {
            if let Some(&w) = edges[v].get(*edge) {
                *edge += 1;
                if index[w] == usize::MAX {
                    index[w] = next;
                    low[w] = next;
                    next += 1;
                    stack.push(w);
                    on_stack[w] = true;
                    frames.push((w, 0));
                } else if on_stack[w] {
                    low[v] = low[v].min(index[w]);
                }
                continue;
            }
            frames.pop();
            if let Some(&(parent, _)) = frames.last() {
                low[parent] = low[parent].min(low[v]);
            }
            if low[v] != index[v] {
                continue;
            }
            let id = comp_sites.len();
            let mut members = Vec::new();
            while let Some(w) = stack.pop() {
                on_stack[w] = false;
                comp_of[w] = id;
                members.push(w);
                if w == v {
                    break;
                }
            }
            let (mut s, mut l): (BTreeSet<usize>, BTreeSet<usize>) =
                (BTreeSet::new(), BTreeSet::new());
            for &m in &members {
                s.extend(sites[m].iter().copied());
                l.extend(loads[m].iter().copied());
                for &w in &edges[m] {
                    let c = comp_of[w];
                    if c != id && c != usize::MAX && !out.approximate {
                        spent += comp_sites[c].len() + comp_loads[c].len() + 1;
                        if spent > MAX_SITE_WORK {
                            out.approximate = true;
                        }
                        s.extend(comp_sites[c].iter().copied());
                        l.extend(comp_loads[c].iter().copied());
                    }
                }
            }
            if out.approximate {
                s.clear();
                l.clear();
            }
            comp_sites.push(s.into_iter().collect());
            comp_loads.push(l.into_iter().collect());
        }
    }
    (comp_sites, comp_loads, comp_of)
}

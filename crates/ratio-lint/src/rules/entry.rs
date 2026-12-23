//! `W0110`: an entry on the main conversation that never appends its turn. The model would run
//! without the manifest and without the user's message or the brief, and the host refuses its
//! first model call there.
//!
//! The rule follows the entry's body into the functions and harnesses of its own file, by name.
//! An entry that hands a conversation to another module is not reported: the append may be there.

use std::collections::{BTreeMap, BTreeSet};

use ratio_check::{Key, Origin, Res};
use ratio_syntax::Span;
use ratio_syntax::ast::{Block, Expr, ExprKind, FieldInit, HarnessDecl, Item, ItemKind, Module};

use super::Input;
use crate::visit::{self, Visit};

/// Whether an entry's configuration takes the main conversation.
fn takes_main(h: &HarnessDecl) -> bool {
    h.config.iter().flat_map(|c| &c.fields).any(|f| {
        let FieldInit::Field { name, value } = f else {
            return false;
        };
        name.name == "context"
            && matches!(&value.kind, ExprKind::Name(id) | ExprKind::Member { name: id, .. }
                if id.name == "main")
    })
}

/// What a body mentions: an append of the turn, a conversation handed to another module, and
/// every name, which may be a function of this file.
struct Mentions<'r, 'a> {
    input: &'r Input<'a>,
    appends: bool,
    names: BTreeSet<String>,
}

impl Mentions<'_, '_> {
    /// Whether a call reaches another module with a conversation among its arguments.
    fn hands_over(&self, e: &Expr) -> bool {
        let ExprKind::Call { callee, args, .. } = &e.kind else {
            return false;
        };
        let Some(table) = self.input.table else {
            return false;
        };
        let elsewhere = matches!(
            table.res.get(&Key::from(callee.span)),
            Some(Res::Item(r)) if matches!(r.origin, Origin::Module(m)
                if self.input.checked.table(m).is_some_and(|t| !std::ptr::eq(t, table)))
        );
        elsewhere
            && args.iter().any(|a| {
                table
                    .type_at(a.value.span)
                    .is_some_and(|t| self.input.checked.types.display(t) == "Conversation")
            })
    }
}

impl Visit for Mentions<'_, '_> {
    fn expr(&mut self, e: &Expr) -> bool {
        match &e.kind {
            ExprKind::Name(id) => {
                self.names.insert(id.name.clone());
            }
            ExprKind::Member { name, .. } => {
                self.appends |= matches!(name.name.as_str(), "append_turn" | "append_task");
                self.names.insert(name.name.clone());
            }
            ExprKind::Call { .. } => self.appends |= self.hands_over(e),
            _ => {}
        }
        true
    }
}

fn bodies(module: &Module) -> BTreeMap<&str, &Block> {
    module
        .items
        .iter()
        .filter_map(|item| match &item.kind {
            ItemKind::Fn(d) => Some((d.name.name.as_str(), &d.body)),
            ItemKind::Harness(d) => Some((d.name.name.as_str(), &d.body)),
            _ => None,
        })
        .collect()
}

/// The name of the entry `item` when it takes the main conversation and never appends its turn.
pub(super) fn turn_not_appended(input: &Input<'_>, item: &Item, work: &mut u64) -> Option<Span> {
    let ItemKind::Harness(entry) = &item.kind else {
        return None;
    };
    let is_entry = item
        .attrs
        .iter()
        .any(|a| matches!(a.name.name.as_str(), "turn" | "task"));
    if !is_entry || !takes_main(entry) {
        return None;
    }
    let bodies = bodies(input.module);
    let mut seen: BTreeSet<&str> = BTreeSet::from([entry.name.name.as_str()]);
    let mut pending = vec![&entry.body];
    while let Some(body) = pending.pop() {
        let mut found = Mentions {
            input,
            appends: false,
            names: BTreeSet::new(),
        };
        visit::walk_block(&mut found, body, 0);
        *work += found.names.len() as u64 + 1;
        if found.appends {
            return None;
        }
        for (&name, &body) in &bodies {
            if found.names.contains(name) && seen.insert(name) {
                pending.push(body);
            }
        }
    }
    Some(entry.name.span)
}

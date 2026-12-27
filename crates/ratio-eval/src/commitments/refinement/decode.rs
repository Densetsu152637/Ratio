//! Strict decoding of refinement replies against the trusted host's snapshot.

use std::collections::BTreeSet;

use crate::json::parse_refinement;
use crate::value::{Json, Repr, Value};

use super::{Answer, Atom, Field, Locked, MAX_JSON_BYTES, Snapshot, Untrusted, accepts};

#[cfg(test)]
mod tests;

impl Snapshot {
    /// Decode one complete JSON reply. A kept scalar is returned from this snapshot.
    /// Superseding values and their citations remain untrusted.
    ///
    /// # Errors
    ///
    /// Rejects invalid or oversized JSON, a mismatched field set, or a branch
    /// that violates the snapshot's value or citation rules.
    pub fn decode(&self, text: &str) -> Result<Answer, String> {
        if text.len() > MAX_JSON_BYTES {
            return Err("refinement reply exceeds byte limit".into());
        }
        let reply = parse_refinement(text).map_err(|_| "invalid refinement reply JSON")?;
        let Json::Object(entries) = json_node(&reply)? else {
            return Err("refinement reply must be an object".into());
        };
        if entries.len() != self.fields().len() {
            return Err("refinement reply field set does not match snapshot".into());
        }

        let answer = entries
            .iter()
            .map(|(key, value)| {
                let name = key.as_text().ok_or("invalid refinement field name")?;
                let field = self
                    .fields()
                    .get(name)
                    .ok_or("refinement reply has an unknown field")?;
                let locked = read_locked(json_node(value)?, field, self.visible().len())?;
                Ok((name.to_owned(), locked))
            })
            .collect::<Result<Answer, String>>()?;
        self.validate_answer(&answer)?;
        Ok(answer)
    }

    /// Check a typed answer against the same snapshot policy used by decoding.
    ///
    /// # Errors
    ///
    /// Rejects fields that are missing or unknown, altered kept values, and
    /// supersessions with an invalid value or a missing or invalid citation.
    pub fn validate_answer(&self, answer: &Answer) -> Result<(), String> {
        if answer.len() != self.fields().len() {
            return Err("refinement answer field set does not match snapshot".into());
        }

        let citation_ids = self.citation_ids();
        for (name, locked) in answer {
            let field = self
                .fields()
                .get(name)
                .ok_or("refinement answer has an unknown field")?;
            match locked {
                Locked::Kept(value) if value == field.value() => {}
                Locked::Kept(_) => return Err("kept value does not match snapshot".into()),
                Locked::Superseded { value, basis } => {
                    if &value.0 == field.value() || !accepts(field.shape(), &value.0) {
                        return Err("invalid refinement replacement value".into());
                    }
                    validate_basis(&basis.0, &citation_ids)?;
                }
            }
        }
        Ok(())
    }
}

fn json_node(value: &Value) -> Result<&Json, String> {
    match &value.repr {
        Repr::Json(data) => Ok(&data.node),
        _ => Err("expected a JSON value in refinement reply".into()),
    }
}

fn read_locked(node: &Json, field: &Field, visible_count: usize) -> Result<Locked, String> {
    match (node, field.value()) {
        (Json::Int(received), Atom::Integer(kept)) if received == kept => {
            Ok(Locked::Kept(field.value().clone()))
        }
        (Json::Str(received), Atom::Text(kept)) if received.as_str() == kept => {
            Ok(Locked::Kept(field.value().clone()))
        }
        (Json::Object(entries), _) => read_supersession(entries, visible_count),
        _ => Err("kept value does not match snapshot".into()),
    }
}

fn read_supersession(entries: &[(Value, Value)], visible_count: usize) -> Result<Locked, String> {
    let mut value = None;
    let mut basis = None;
    for (key, node) in entries {
        match key.as_text() {
            Some("supersede_value") => {
                value = Some(match json_node(node)? {
                    Json::Int(value) => Atom::Integer(*value),
                    Json::Str(value) => Atom::Text(value.as_str().to_owned()),
                    _ => return Err("invalid refinement replacement value".into()),
                });
            }
            Some("basis") => basis = Some(read_basis(json_node(node)?, visible_count)?),
            _ => return Err("refinement supersession has an unknown property".into()),
        }
    }

    Ok(Locked::Superseded {
        value: Untrusted(value.ok_or("refinement supersession is missing a value")?),
        basis: Untrusted(basis.ok_or("refinement supersession is missing a basis")?),
    })
}

fn read_basis(node: &Json, visible_count: usize) -> Result<Vec<String>, String> {
    let Json::Array(ids) = node else {
        return Err("refinement basis must be an array".into());
    };
    if ids.len() > visible_count as u64 {
        return Err("too many refinement citations".into());
    }
    ids.iter()
        .map(|item| match json_node(item)? {
            Json::Str(id) => Ok(id.as_str().to_owned()),
            _ => Err("refinement citation must be text".into()),
        })
        .collect()
}

fn validate_basis(basis: &[String], citation_ids: &[&str]) -> Result<(), String> {
    if basis.is_empty() || basis.len() > citation_ids.len() {
        return Err("invalid refinement citation count".into());
    }
    let mut seen = BTreeSet::new();
    for id in basis.iter().map(String::as_str) {
        if citation_ids.binary_search(&id).is_err() || !seen.insert(id) {
            return Err("unknown or repeated refinement citation".into());
        }
    }
    Ok(())
}

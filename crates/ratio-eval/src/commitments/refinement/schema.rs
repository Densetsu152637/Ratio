use super::{Atom, Field, MAX_JSON_BYTES, Shape, Snapshot};
use crate::json::quote;

const TOO_LARGE: &str = "refinement schema exceeds 1 MiB";

impl Snapshot {
    /// Emits a locked field's inline schema with the current eligible citation IDs.
    ///
    /// # Errors
    ///
    /// Returns an error if the field is absent or the schema exceeds 1 MiB.
    pub fn field_schema(&self, name: &str) -> Result<String, String> {
        let field = self
            .fields()
            .get(name)
            .ok_or_else(|| "unknown refinement field".to_owned())?;
        let citations = quote_array(self.citation_ids());
        let mut schema = String::new();
        append_field(field, &citations, &mut schema);
        if schema.len() > MAX_JSON_BYTES {
            return Err(TOO_LARGE.to_owned());
        }
        Ok(schema)
    }

    /// Emits a closed object schema requiring all locked fields.
    ///
    /// # Errors
    ///
    /// Returns an error if the schema exceeds 1 MiB.
    pub fn object_schema(&self) -> Result<String, String> {
        let citations = quote_array(self.citation_ids());
        let mut schema = String::from(r#"{"type":"object","properties":{"#);
        for (index, (name, field)) in self.fields().iter().enumerate() {
            let mut property = String::new();
            if index != 0 {
                property.push(',');
            }
            quote(name, &mut property);
            property.push(':');
            append_field(field, &citations, &mut property);
            append_bounded(&mut schema, &property)?;
        }
        append_bounded(&mut schema, r#"},"required":"#)?;
        let required = quote_array(self.fields().keys().map(String::as_str));
        append_bounded(&mut schema, &required)?;
        append_bounded(&mut schema, r#","additionalProperties":false}"#)?;
        Ok(schema)
    }
}

fn append_bounded(out: &mut String, text: &str) -> Result<(), String> {
    if text.len() > MAX_JSON_BYTES - out.len() {
        return Err(TOO_LARGE.to_owned());
    }
    out.push_str(text);
    Ok(())
}

fn append_field(field: &Field, citations: &str, out: &mut String) {
    out.push_str(r#"{"anyOf":[{"const":"#);
    match field.value() {
        Atom::Integer(value) => out.push_str(&value.to_string()),
        Atom::Text(value) => quote(value, out),
    }
    out.push_str(r#"},{"type":"object","properties":{"supersede_value":"#);
    append_shape(field.shape(), out);
    out.push_str(r#","basis":{"type":"array","minItems":1,"items":{"enum":"#);
    out.push_str(citations);
    out.push_str(concat!(
        r#"}}},"required":["supersede_value","basis"],"#,
        r#""additionalProperties":false}]}"#,
    ));
}

fn append_shape(shape: &Shape, out: &mut String) {
    match shape {
        Shape::Integer => out.push_str(r#"{"type":"integer"}"#),
        Shape::Choice(values) => {
            out.push_str(r#"{"type":"string","enum":"#);
            out.push_str(&quote_array(values.iter().map(String::as_str)));
            out.push('}');
        }
        Shape::Identifier => {
            out.push_str(r#"{"type":"string","pattern":"^[A-Za-z_][A-Za-z0-9_]{0,127}$"}"#);
        }
        Shape::Path => {
            // The decoder applies the exact path rules, including UTF-8 byte length.
            out.push_str(r#"{"type":"string","minLength":1,"maxLength":4096,"pattern":"#);
            quote(r"^[^/\\:]+(/[^/\\:]+)*$", out);
            out.push('}');
        }
    }
}

fn quote_array<'a>(values: impl IntoIterator<Item = &'a str>) -> String {
    let mut out = String::from("[");
    for (index, value) in values.into_iter().enumerate() {
        if index != 0 {
            out.push(',');
        }
        quote(value, &mut out);
    }
    out.push(']');
    out
}

#[cfg(test)]
mod tests;

//! The exact source items a patch candidate changes.

use crate::behavioral_diff::UntrustedText;

/// One top-level item whose source differs between the base and the candidate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceChange {
    pub before: UntrustedText,
    pub after: UntrustedText,
}

/// Pair the items of two canonical sources and keep the pairs that differ. The pieces
/// cover every byte of both sources, so a difference cannot go unreported. Returns `None`
/// when the sources do not have the same number of items.
pub(super) fn between(base: &str, candidate: &str) -> Option<Vec<SourceChange>> {
    let (before, after) = (pieces(base)?, pieces(candidate)?);
    if before.len() != after.len() {
        return None;
    }
    Some(
        before
            .into_iter()
            .zip(after)
            .filter(|(before, after)| before != after)
            .map(|(before, after)| SourceChange {
                before: untrusted(before),
                after: untrusted(after),
            })
            .collect(),
    )
}

/// Split a source after its header and after each item, with any rest as the last piece.
fn pieces(source: &str) -> Option<Vec<&str>> {
    let module = crate::parse(source).module;
    let ends = module
        .meta
        .iter()
        .map(|meta| meta.span.end)
        .chain(module.items.iter().map(|item| item.span.end))
        .chain([source.len()]);
    let mut start = 0;
    ends.map(|end| {
        let piece = source.get(start..end)?;
        start = end;
        Some(piece)
    })
    .collect()
}

fn untrusted(piece: &str) -> UntrustedText {
    UntrustedText {
        untrusted: true,
        text: piece.trim_matches('\n').to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &str =
        "meta { version: \"1.0.0\" }\n\nfn a() -> Int {\n    1\n}\n\nfn b() -> Int {\n    2\n}\n";

    #[test]
    fn only_the_changed_item_is_reported() {
        let changes = between(BASE, &BASE.replace("    2", "    3")).unwrap();
        assert_eq!(
            changes,
            [SourceChange {
                before: untrusted("fn b() -> Int {\n    2\n}"),
                after: untrusted("fn b() -> Int {\n    3\n}"),
            }],
        );
        assert_eq!(between(BASE, BASE), Some(Vec::new()));
    }

    #[test]
    fn a_header_change_is_reported_and_an_added_item_is_refused() {
        let header = between(BASE, &BASE.replace("1.0.0", "1.0.1")).unwrap();
        assert_eq!(header.len(), 1);
        assert_eq!(header[0].after.text, "meta { version: \"1.0.1\" }");
        assert_eq!(between(BASE, &format!("{BASE}\nfn c() {{}}\n")), None);
    }
}

//! The subset of regular expressions a schema validator and the standard library both read.

/// Why `p` is not a regular expression a schema validator and the standard library's `re`
/// both read, if it is not: the conservative common subset of ECMAScript and RE2 syntax
/// (alternation, groups including `(?:`, classes with ranges, the quantifiers `*`, `+`, `?`
/// and `{m}`, `{m,}`, `{m,n}`, anchors and `\`-escapes of punctuation and the classes `d`,
/// `w`, `s`, `D`, `W`, `S`, `n`, `r`, `t`; not `\b` and `\B`, whose word characters differ). Anything else (look-around,
/// back-references, named groups, an unbalanced bracket, a quantifier with nothing to repeat)
/// is refused rather than guessed.
#[must_use]
#[allow(
    clippy::too_many_lines,
    clippy::many_single_char_names,
    reason = "one arm per token; the scanner's indexes"
)]
pub fn regex_problem(p: &str) -> Option<String> {
    let chars: Vec<char> = p.chars().collect();
    let mut i = 0;
    let mut depth = 0usize;
    // Whether the last item can take a quantifier.
    let mut atom = false;
    while i < chars.len() {
        let c = chars[i];
        match c {
            '\\' => {
                let Some(&e) = chars.get(i + 1) else {
                    return Some("it ends with `\\`".to_owned());
                };
                if !(e.is_ascii_punctuation() || "dwsDWSnrt".contains(e)) {
                    return Some(format!("`\\{e}` is not an escape both dialects read"));
                }
                atom = true;
                i += 2;
            }
            '(' => {
                if chars.get(i + 1) == Some(&'?') {
                    if chars.get(i + 2) != Some(&':') {
                        return Some("only `(?:` groups are allowed".to_owned());
                    }
                    i += 3;
                } else {
                    i += 1;
                }
                depth += 1;
                if depth > 64 {
                    return Some("groups are nested too deeply".to_owned());
                }
                atom = false;
            }
            ')' => {
                if depth == 0 {
                    return Some("a `)` closes no group".to_owned());
                }
                depth -= 1;
                atom = true;
                i += 1;
            }
            '[' => {
                let mut j = i + 1;
                if chars.get(j) == Some(&'^') {
                    j += 1;
                }
                let start = j;
                loop {
                    match chars.get(j) {
                        None => return Some("a `[` is not closed".to_owned()),
                        Some(']') if j > start => break,
                        Some('\\') => {
                            let Some(&e) = chars.get(j + 1) else {
                                return Some("it ends with `\\`".to_owned());
                            };
                            if !(e.is_ascii_punctuation() || "dwsDWSnrt".contains(e)) {
                                return Some(format!(
                                    "`\\{e}` is not an escape both dialects read"
                                ));
                            }
                            j += 2;
                        }
                        Some('[') => {
                            return Some("a `[` inside a class must be escaped".to_owned());
                        }
                        Some(_) => j += 1,
                    }
                }
                atom = true;
                i = j + 1;
            }
            ']' => return Some("a `]` opens no class (escape it as `\\]`)".to_owned()),
            '*' | '+' | '?' => {
                if !atom {
                    return Some(format!("`{c}` has nothing to repeat"));
                }
                atom = false;
                i += 1;
                // A lazy quantifier.
                if chars.get(i) == Some(&'?') {
                    i += 1;
                }
            }
            '{' => {
                if !atom {
                    return Some("`{` has nothing to repeat (escape it as `\\{`)".to_owned());
                }
                let Some(close) = chars[i..].iter().position(|x| *x == '}') else {
                    return Some("a `{` is not closed".to_owned());
                };
                let inner: String = chars[i + 1..i + close].iter().collect();
                let ok = match inner.split_once(',') {
                    None => inner.parse::<u32>().is_ok(),
                    Some((lo, "")) => lo.parse::<u32>().is_ok(),
                    Some((lo, hi)) => match (lo.parse::<u32>(), hi.parse::<u32>()) {
                        (Ok(lo), Ok(hi)) => lo <= hi,
                        _ => false,
                    },
                };
                if !ok {
                    return Some(format!(
                        "`{{{inner}}}` is not a repetition `{{m}}`, `{{m,}}` or `{{m,n}}`"
                    ));
                }
                atom = false;
                i += close + 1;
            }
            '}' => return Some("a `}` closes no repetition (escape it as `\\}`)".to_owned()),
            '|' | '^' | '$' => {
                atom = false;
                i += 1;
            }
            _ => {
                atom = true;
                i += 1;
            }
        }
    }
    (depth > 0).then(|| "a `(` is not closed".to_owned())
}

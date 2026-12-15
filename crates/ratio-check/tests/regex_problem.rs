//! `regex_problem`: each way a pattern is refused, with the text of the reason, and a few
//! patterns it accepts. The scanner is refactored by token, so this pins its messages and the
//! order in which it meets problems.

use ratio_check::regex_problem;

fn problem(pattern: &str) -> Option<String> {
    regex_problem(pattern)
}

#[test]
fn accepts_the_common_subset() {
    for ok in [
        "",
        "a+b*",
        "(?:ab)+",
        "[a-z]{2,3}",
        "a|b^$",
        "a{2,}",
        "a*?",
        "[]a]",
        r"\d+\.\w",
        r"[\d\]]",
    ] {
        assert_eq!(problem(ok), None, "{ok}");
    }
}

#[test]
fn refuses_with_the_reason() {
    let cases: [(&str, &str); 17] = [
        ("ab\\", "it ends with `\\`"),
        (r"\q", r"`\q` is not an escape both dialects read"),
        (r"\b", r"`\b` is not an escape both dialects read"),
        ("(?=a)", "only `(?:` groups are allowed"),
        ("(?", "only `(?:` groups are allowed"),
        (")", "a `)` closes no group"),
        ("(a", "a `(` is not closed"),
        ("[a", "a `[` is not closed"),
        ("[a[b]", "a `[` inside a class must be escaped"),
        (r"[\q]", r"`\q` is not an escape both dialects read"),
        ("[a\\", "it ends with `\\`"),
        ("]", r"a `]` opens no class (escape it as `\]`)"),
        ("*", "`*` has nothing to repeat"),
        ("{2}", r"`{` has nothing to repeat (escape it as `\{`)"),
        ("a{2", "a `{` is not closed"),
        ("a{x}", "`{x}` is not a repetition `{m}`, `{m,}` or `{m,n}`"),
        ("}", r"a `}` closes no repetition (escape it as `\}`)"),
    ];
    for (pattern, why) in cases {
        assert_eq!(problem(pattern).as_deref(), Some(why), "{pattern}");
    }
    assert_eq!(
        problem("a{3,2}").as_deref(),
        Some("`{3,2}` is not a repetition `{m}`, `{m,}` or `{m,n}`")
    );
    assert_eq!(
        problem(&"(".repeat(65)).as_deref(),
        Some("groups are nested too deeply")
    );
    assert_eq!(
        problem(&"(".repeat(3)).as_deref(),
        Some("a `(` is not closed")
    );
}

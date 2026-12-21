//! Suite files: every field's refusal names the field, and a good file reads back canonically.

use ratio_eval::suite::{EntryKind, ScorerSpec, Suite};

const GOOD: &str =
    r#"{"suite":"s","entry":"turn","tasks":"t.jsonl","runs":2,"scorer":"self","pass_at":0.5}"#;

fn with(extra: &str) -> String {
    format!("{},{extra}}}", &GOOD[..GOOD.len() - 1])
}

fn refused(text: &str) -> String {
    Suite::parse(text).expect_err("refused")
}

#[test]
fn a_suite_file_is_refused_naming_the_field() {
    assert!(refused("[").starts_with("not JSON: "));
    assert_eq!(refused("[]"), "a suite is a JSON object");
    assert_eq!(refused(&with(r#""extra":1"#)), "unknown field `extra`");
    let no_entry = GOOD.replace("\"entry\":\"turn\",", "");
    assert_eq!(refused(&no_entry), "`entry` must be a string");
    let bad_entry = GOOD.replace("\"turn\"", "\"chat\"");
    assert_eq!(refused(&bad_entry), "`entry` must be \"turn\" or \"task\"");
    for runs in ["0", "21", "\"2\""] {
        let bad_runs = GOOD.replace("\"runs\":2", &format!("\"runs\":{runs}"));
        assert_eq!(refused(&bad_runs), "`runs` must be 1 to 20", "{runs}");
    }
    for scorer in ["x", "#f", "p#"] {
        let bad = GOOD.replace("\"self\"", &format!("\"{scorer}\""));
        assert_eq!(
            refused(&bad),
            "`scorer` must be \"<path>#<function>\" or \"self\"",
            "{scorer}"
        );
    }
    let bad_pass = GOOD.replace("0.5", "1.5");
    assert_eq!(refused(&bad_pass), "`pass_at` must be a number in 0..1");
    assert_eq!(
        refused(&with(r#""limits":[]"#)),
        "`limits` must be an object"
    );
    assert_eq!(
        refused(&with(r#""limits":{"depth":1}"#)),
        "unknown limit `depth`"
    );
    assert_eq!(
        refused(&with(r#""limits":{"steps":"many"}"#)),
        "`limits.steps` must be a whole number"
    );
    assert_eq!(
        refused(&with(r#""budget":1"#)),
        "`budget` must be an object"
    );
    assert_eq!(
        refused(&with(r#""budget":{"gold":1}"#)),
        "unknown budget `gold`"
    );
    assert_eq!(
        refused(&with(r#""budget":{"cost":"2"}"#)),
        "`budget.cost` must be money, as \"$2.00\""
    );
    assert_eq!(
        refused(&with(r#""budget":{"tokens":-1}"#)),
        "`budget.tokens` must be a whole number"
    );
    let no_name = GOOD.replace("\"suite\":\"s\",", "");
    assert_eq!(refused(&no_name), "`suite` must be a string");
}

#[test]
fn a_good_suite_file_reads_back_canonically() {
    let s = Suite::parse(&with(
        r#""limits":{"steps":500},"budget":{"tokens":1000,"cost":"$1.50"}"#,
    ))
    .expect("parses");
    assert_eq!(s.name, "s");
    assert_eq!(s.entry, EntryKind::Turn);
    assert_eq!(s.runs, 2);
    assert_eq!(s.scorer, ScorerSpec::OwnScores);
    assert_eq!(s.steps, Some(500));
    assert_eq!(s.limits_text, "{\"steps\":500}");
    assert_eq!(s.budget_text, "{\"cost\":1500000,\"tokens\":1000}");
    assert_eq!(
        (s.budget.cost, s.budget.tokens),
        (Some(1_500_000), Some(1000))
    );
    let plain = Suite::parse(GOOD).expect("parses");
    assert_eq!(
        (plain.limits_text.as_str(), plain.budget_text.as_str()),
        ("{}", "{}")
    );
    assert_eq!(plain.steps, None);
    let scored = Suite::parse(&GOOD.replace("\"self\"", "\"scorers/s#grade\"")).expect("parses");
    assert_eq!(
        scored.scorer,
        ScorerSpec::Package {
            path: "scorers/s".to_owned(),
            function: "grade".to_owned()
        }
    );
}

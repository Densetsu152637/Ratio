//! Tests of the suite: statistics, seeds, suite files and comparison.

use super::comparison::{compare, sign_test};
use super::entry::{run_seed, scorer_seed};
use super::report::{RunResult, SuiteReport, TaskResult};
use super::spec::{ScorerSpec, Suite, money, parse_tasks};
use super::stats::{median, percentile, wilson};
use super::summary::{Summary, strip_walls};

#[test]
fn statistics() {
    let (lo, hi) = wilson(5, 10);
    assert!(
        (lo - 0.236_593).abs() < 1e-5 && (hi - 0.763_407).abs() < 1e-5,
        "{lo} {hi}"
    );
    assert_eq!(wilson(0, 0), (0.0, 1.0));
    assert!((sign_test(0, 5) - 0.0625).abs() < 1e-12);
    assert!((sign_test(1, 1) - 1.0).abs() < 1e-12);
    assert!((sign_test(2, 8) - 0.109_375).abs() < 1e-9);
    assert_eq!(money("$2.00"), Some(2_000_000));
    assert_eq!(money("$0.5"), Some(500_000));
    assert_eq!(money("2"), None);
    assert_eq!(percentile(vec![5, 1, 9, 3], 50), 3);
    assert_eq!(percentile(vec![5, 1, 9, 3], 90), 9);
    assert!((median(vec![1.0, 3.0, 2.0, 4.0]) - 2.5).abs() < 1e-12);
    assert_eq!(
        strip_walls("{\"a\":1,\"wall_ms\":12,\"b\":2}"),
        "{\"a\":1,\"b\":2}"
    );
}

#[test]
fn seeds_are_pinned() {
    // Test vectors: a host that derives the seeds itself must get these.
    let hex = |s: [u8; 32]| ratio_check::hex(&s);
    assert_eq!(
        hex(run_seed("s", "a", 0)),
        "e8c52566b5a005872362360a4da20a26bcd0b022c4d28865efa148d3252d6a32"
    );
    assert_eq!(
        hex(run_seed("s", "a", 1)),
        "010bd5d793c6891e28c275862eb416c86c42179426c1a5219826cdc40b5d1156"
    );
    assert_eq!(
        hex(run_seed("demo", "task-1", 19)),
        "352361a88811285dcad3dcb13fcb108aa23400cc3e0a093dd4ea0c5fe4bcdaea"
    );
    assert_eq!(
        hex(run_seed("", "", 0)),
        "997721c111e31eb5dc27449a97d28cbfc3170ea1f82b8314ed09d424b55031bc"
    );
    assert_eq!(
        hex(scorer_seed("a")),
        "f327fbdd0c4e25a61ad9891e7436a283886c0dab0a443a1b711d636b5534a3d2"
    );
    assert_eq!(scorer_seed("a"), run_seed("score", "a", 0));
    // The suite name and the task id are separated, the run index is not a text.
    assert_ne!(run_seed("ab", "c", 0), run_seed("a", "bc", 0));
    assert_ne!(run_seed("s", "a", 0), run_seed("s", "a", 1));
}

#[test]
fn suite_files() {
    let s = Suite::parse(
        r#"{ "suite": "s", "entry": "turn", "tasks": "t.jsonl", "runs": 3, "scorer": "scorers/a.ratio#score", "pass_at": 1.0, "limits": { "steps": 5000 }, "budget": { "cost": "$2.00", "tokens": 400 } }"#,
    )
    .unwrap();
    assert_eq!(s.runs, 3);
    assert_eq!(s.steps, Some(5000));
    assert_eq!(s.budget.cost, Some(2_000_000));
    assert_eq!(
        s.scorer,
        ScorerSpec::Package {
            path: "scorers/a.ratio".into(),
            function: "score".into()
        }
    );
    for bad in [
        r#"{ "suite": "s", "entry": "x", "tasks": "t", "runs": 1, "scorer": "self", "pass_at": 1 }"#,
        r#"{ "suite": "s", "entry": "turn", "tasks": "t", "runs": 21, "scorer": "self", "pass_at": 1 }"#,
        r#"{ "suite": "s", "entry": "turn", "tasks": "t", "runs": 1, "scorer": "nohash", "pass_at": 1 }"#,
        r#"{ "suite": "s", "entry": "turn", "tasks": "t", "runs": 1, "scorer": "self", "pass_at": 2 }"#,
        r#"{ "suite": "s", "entry": "turn", "tasks": "t", "runs": 1, "scorer": "self", "pass_at": 1, "extra": 1 }"#,
    ] {
        assert!(Suite::parse(bad).is_err(), "{bad}");
    }
    let tasks = parse_tasks("{\"id\":\"b\",\"text\":\"x\"}\n{\"id\":\"a\",\"text\":\"y\",\"ratio_fixtures\":{\"model\":[]}}\n").unwrap();
    assert_eq!(tasks[0].id, "a");
    assert_eq!(tasks[0].fixtures[0].0, "model");
    assert!(parse_tasks("{\"id\":\"a\",\"text\":\"x\"}\n{\"id\":\"a\",\"text\":\"y\"}").is_err());
}

type Edit = fn(&mut Summary);

/// A summary of tasks `(id, runs passing, runs, mean cost, mean tokens)`.
fn summary(tasks: &[(&str, u64, u64, f64, f64)], digest: u8) -> Summary {
    Summary {
        task_set: "ts".to_owned(),
        scorer: "s.ratio#score".to_owned(),
        scorer_hash: Some("h".to_owned()),
        runs: tasks.first().map_or(1, |t| t.2),
        pass_at: "1.000000".to_owned(),
        limits: "{}".to_owned(),
        budget: "{}".to_owned(),
        tasks: tasks
            .iter()
            .map(|(i, p, n, c, t)| ((*i).to_owned(), *p, *n, *c, *t))
            .collect(),
        digest: [digest; 32],
    }
}

#[test]
fn a_task_passes_on_a_strict_majority_and_a_tie_does_not() {
    // Four runs: 2 of 4 is a tie (not passing) in both reports alike; 3 of 4 passes.
    let base = summary(
        &[
            ("a", 2, 4, 1.0, 1.0),
            ("b", 2, 4, 1.0, 1.0),
            ("c", 3, 4, 1.0, 1.0),
            ("d", 3, 4, 1.0, 1.0),
        ],
        1,
    );
    let new = summary(
        &[
            ("a", 2, 4, 1.0, 1.0),
            ("b", 3, 4, 1.0, 1.0),
            ("c", 2, 4, 1.0, 1.0),
            ("d", 4, 4, 1.0, 1.0),
        ],
        2,
    );
    let c = compare(&base, &new).unwrap();
    assert_eq!(c.improved, ["b"]);
    assert_eq!(c.regressed, ["c"]);
    assert_eq!(c.unchanged, ["a", "d"]);
    // One discordant each way: p = 1.
    assert!((c.sign_test_p - 1.0).abs() < 1e-12);
    // An odd number of runs has no tie: 1 of 3 does not pass, 2 of 3 does.
    let b3 = summary(&[("a", 1, 3, 1.0, 1.0)], 1);
    let n3 = summary(&[("a", 2, 3, 1.0, 1.0)], 2);
    assert_eq!(compare(&b3, &n3).unwrap().improved, ["a"]);
}

#[test]
fn reports_that_do_not_compare_are_refused_naming_the_field() {
    let base = summary(&[("a", 1, 1, 1.0, 1.0)], 1);
    let edits: [(&str, Edit); 9] = [
        ("task set", |s| s.task_set = "other".to_owned()),
        ("scorer function", |s| s.scorer = "s.ratio#other".to_owned()),
        ("scorer", |s| {
            s.scorer = "self".to_owned();
            s.scorer_hash = None;
        }),
        ("pass_at", |s| s.pass_at = "0.500000".to_owned()),
        ("limits", |s| s.limits = "{\"steps\":1}".to_owned()),
        ("budget", |s| s.budget = "{\"tokens\":1}".to_owned()),
        ("scorer hash", |s| s.scorer_hash = Some("other".to_owned())),
        ("runs", |s| s.runs = 2),
        ("tasks", |s| s.tasks.push(("b".to_owned(), 1, 1, 1.0, 1.0))),
    ];
    for (field, edit) in edits {
        let mut other = base.clone();
        edit(&mut other);
        let e = compare(&base, &other).unwrap_err();
        assert!(e.contains(field), "{field}: {e}");
        // Both ways round.
        let e = compare(&other, &base).unwrap_err();
        assert!(e.contains(field), "{field}: {e}");
    }
    assert!(compare(&base, &base.clone()).is_ok());
    // The scorer is pinned by its hash and function, not by how its path is spelled.
    let mut moved = base.clone();
    moved.scorer = "../elsewhere/./s.ratio#score".to_owned();
    assert!(compare(&base, &moved).is_ok());
}

#[test]
fn a_task_file_with_no_task_is_refused() {
    for empty in ["", "\n  \n"] {
        let e = parse_tasks(empty).unwrap_err();
        assert!(e.contains("no tasks"), "{e}");
    }
    assert!(parse_tasks("{\"id\":\"a\",\"text\":\"x\"}").is_ok());
}

#[test]
fn the_comparison_is_reproducible_and_never_gives_a_verdict() {
    let tasks_a = [
        ("a", 1, 1, 100.0, 10.0),
        ("b", 1, 1, 200.0, 20.0),
        ("c", 0, 1, 300.0, 30.0),
        ("d", 1, 1, 400.0, 40.0),
    ];
    let tasks_b = [
        ("a", 1, 1, 150.0, 12.0),
        ("b", 1, 1, 150.0, 25.0),
        ("c", 1, 1, 350.0, 30.0),
        ("d", 0, 1, 400.0, 30.0),
    ];
    let (base, new) = (summary(&tasks_a, 1), summary(&tasks_b, 2));
    let one = compare(&base, &new).unwrap();
    let two = compare(&base, &new).unwrap();
    assert_eq!(one.to_json(), two.to_json());
    let (ratio, lo, hi) = one.cost_ratio.unwrap();
    assert!((ratio - 1050.0 / 1000.0).abs() < 1e-12);
    assert!(lo <= ratio && ratio <= hi, "{lo} {ratio} {hi}");
    // Other digests seed another resampling: with enough tasks the interval differs.
    let ids: Vec<String> = (0..16).map(|i| format!("t{i:02}")).collect();
    let rows = |k: f64| -> Vec<(&str, u64, u64, f64, f64)> {
        ids.iter()
            .enumerate()
            .map(|(i, id)| {
                (
                    id.as_str(),
                    1,
                    1,
                    f64::from(u8::try_from((i * i + 1) % 200).unwrap())
                        + k * f64::from(u8::try_from((i * 7) % 11).unwrap()),
                    10.0,
                )
            })
            .collect()
    };
    let a = compare(&summary(&rows(0.0), 3), &summary(&rows(5.0), 4)).unwrap();
    let b = compare(&summary(&rows(0.0), 5), &summary(&rows(5.0), 6)).unwrap();
    assert_ne!(a.cost_ratio.unwrap().1, b.cost_ratio.unwrap().1);
    // The text carries numbers and task ids, no verdict word.
    let text = one.to_text(&|s| s.to_owned()).to_lowercase();
    for word in [
        "better",
        "worse",
        "significant",
        "faster",
        "slower",
        "cheaper",
        "winner",
        "verdict",
    ] {
        assert!(!text.contains(word), "{word}: {text}");
    }
    assert!(
        text.contains("1 improved, 1 regressed, 2 unchanged"),
        "{text}"
    );
    // A baseline with no cost has no cost ratio.
    let free = compare(
        &summary(&[("a", 1, 1, 0.0, 10.0)], 1),
        &summary(&[("a", 1, 1, 5.0, 10.0)], 2),
    )
    .unwrap();
    assert!(free.cost_ratio.is_none() && free.tokens_ratio.is_some());
    assert!(free.to_text(&|s| s.to_owned()).contains("no ratio"));
}

#[test]
fn the_report_text_gives_every_figure_and_its_json_reads_back() {
    let run = |index, score: Option<f64>, pass, tokens, cost| RunResult {
        index,
        score,
        pass,
        tokens,
        cost,
        model_calls: 1,
        steps: 10,
        wall_ms: 7,
        reply: "r".to_owned(),
        ..RunResult::default()
    };
    let report = SuiteReport {
        suite: "s".to_owned(),
        package: "user:p".to_owned(),
        package_hash: "00".to_owned(),
        scorer: "self".to_owned(),
        scorer_hash: None,
        task_set: "ts".to_owned(),
        runs: 2,
        pass_at: 0.5,
        limits: "{}".to_owned(),
        budget: "{}".to_owned(),
        tasks: vec![
            TaskResult {
                id: "a".to_owned(),
                runs: vec![
                    run(0, Some(1.0), true, 10, 100),
                    run(1, Some(0.0), false, 20, 300),
                ],
            },
            TaskResult {
                id: "b".to_owned(),
                runs: vec![
                    run(0, Some(1.0), true, 30, 0),
                    run(1, Some(1.0), true, 30, 0),
                ],
            },
        ],
    };
    let st = report.stats();
    assert_eq!((st.runs, st.passes), (4, 3));
    assert!((st.all_runs - 0.5).abs() < 1e-12);
    assert!((st.mean_tokens - 22.5).abs() < 1e-12, "{}", st.mean_tokens);
    assert!((st.cost_per_pass - 400.0 / 3.0).abs() < 1e-9);
    let text = report.to_text(true, &|s| s.to_owned());
    for want in [
        "scorer self (the run's own `eval.score`s",
        "task a: 1/2 runs passed",
        "run 1: score 0.000000, fail, tokens 20, cost 300",
        "pass rate 0.750000 (Wilson 95 % interval",
        "3 of 4 runs passed",
        "tasks passing in every run 0.500000",
        "wall time: p50 7 ms, p90 7 ms",
    ] {
        assert!(text.contains(want), "{want}: {text}");
    }
    assert!(!report.to_text(false, &|s| s.to_owned()).contains("wall"));
    // The text is the same twice, and the JSON reads back as the summary a comparison uses.
    assert_eq!(text, report.to_text(true, &|s| s.to_owned()));
    let sum = Summary::parse(&report.to_json(true)).unwrap();
    assert_eq!(sum.tasks[0], ("a".to_owned(), 1, 2, 200.0, 15.0));
    assert_eq!(sum.digest, report.digest());
}

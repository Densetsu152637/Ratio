//! Characterisation of the problem texts a model job's reply check reports, pinned before the
//! `model/jobs` split and kept so the texts stay the same.

#![allow(
    clippy::format_push_string,
    clippy::needless_raw_string_hashes,
    reason = "requests rendered by appending; programs and JSON written as raw strings"
)]

mod support;

use std::sync::Arc;

use ratio_eval::frame::{Card, Location, Prices, Scope};
use ratio_eval::host::{Host, ModelCard};
use ratio_eval::scripted::ScriptedHost;
use ratio_eval::{CancelToken, Finished, Labels, Limits, Outcome, Prepared, Value};

fn card(name: &str, location: Location) -> ModelCard {
    ModelCard {
        name: Arc::from(name),
        location,
        card: Card {
            max_output: Some(200),
            window: Some(8000),
            prices: (location == Location::Cloud).then_some(Prices {
                input: 1,
                output: 1,
            }),
            local: location == Location::Local,
            ..Card::default()
        },
    }
}

fn host(replies: &[&str]) -> Arc<ScriptedHost> {
    let h = Arc::new(ScriptedHost::new("turn", Scope::session()));
    h.card(card("m", Location::Local))
        .card(card("default", Location::Local))
        .card(card("cloud", Location::Cloud));
    for r in replies {
        h.reply(r, Labels::NONE);
    }
    h
}

fn start(
    p: &Arc<Prepared>,
    name: &str,
    args: Vec<Value>,
    h: Arc<dyn Host>,
    session: &ratio_eval::frame::Session,
) -> ratio_eval::Evaluation {
    let entry = p.find("main.ratio", name).expect("an entry");
    ratio_eval::evaluate_with(
        Arc::clone(p),
        entry,
        args,
        Limits::default(),
        CancelToken::new(),
        session,
        h,
    )
    .expect("starts")
}

fn run_args(p: &Arc<Prepared>, name: &str, args: Vec<Value>, h: &Arc<ScriptedHost>) -> Finished {
    h.load(p);
    let session = h.session();
    let eval = start(p, name, args, Arc::clone(h) as Arc<dyn Host>, &session);
    support::with_timeout(move || ratio_eval::block_on(eval))
}

fn run(p: &Arc<Prepared>, name: &str, h: &Arc<ScriptedHost>) -> Finished {
    run_args(p, name, Vec::new(), h)
}

fn shown(p: &Prepared, f: &Finished) -> String {
    match &f.outcome {
        Outcome::Returned(v) => ratio_eval::to_json_text(p, v),
        Outcome::Raised(e) => format!("raise {} {}", e.kind(p), e.message().unwrap_or_default()),
    }
}

/// Every call's whole rendered request (system, then each message), for assertions.
fn requests(h: &ScriptedHost) -> Vec<String> {
    h.model_calls()
        .iter()
        .map(|m| {
            let mut s = format!("system: {}", m.rendered.system_text());
            for msg in &m.rendered.messages {
                s.push_str(&format!("\n{}: {}", msg.role.name(), msg.text()));
            }
            s
        })
        .collect()
}

/// Runs `main` of `src` with these replies and checks what it shows.
fn expect(src: &str, replies: &[&str], want: &str) -> Arc<ScriptedHost> {
    let p = support::prepared(src);
    let h = host(replies);
    let f = run(&p, "main", &h);
    let got = shown(&p, &f);
    if want.starts_with(['{', '[']) && got.starts_with(['{', '[']) {
        assert_eq!(
            support::normal(&got),
            support::normal(want),
            "got {got}
requests: {:#?}",
            requests(&h)
        );
    } else {
        assert_eq!(got, want, "requests: {:#?}", requests(&h));
    }
    h
}

// ---- rendering ----

// ---- the problems a job's reply check reports ----

/// The problem lines a job's check names, in the words a repair request or an error carries.
#[test]
fn job_reply_checks_report_their_problems_in_the_same_words() {
    // Zero repairs: the problems are the error's message.
    let score = r#"fn main() -> Untrusted<Scores> {
  model.score("draft", criteria: [{ name: "clear", description: "is clear", weight: 1.0 }, { name: "short", description: "is short", weight: 3.0 }], opts: { model: "m" })
}"#;
    let p = support::prepared(score);
    let h = host(&[
        "{\"scores\": [{\"name\": \"clear\", \"score\": 1.0, \"reason\": \"a\"}], \"total\": 0.5}",
    ]);
    let got = shown(&p, &run(&p, "main", &h));
    assert!(
        got.starts_with("raise SchemaMismatch")
            && got.contains("/scores: `short` must be scored once")
            && got.contains("/scores: one score per criterion, and no others"),
        "{got}"
    );
    let p = support::prepared(
        r#"fn main() -> Untrusted<[Hypothesis]> { think.hypothesize("it is slow", n: 2, opts: { model: "m" }) }"#,
    );
    let h = host(&["[{\"statement\": \"s\", \"check\": \"c\", \"likelihood\": 0.5}]"]);
    let got = shown(&p, &run(&p, "main", &h));
    assert!(
        got.starts_with("raise SchemaMismatch") && got.contains("/: exactly 2 items"),
        "{got}"
    );

    // Repairs: the problems are in the second request.
    let part = "{\"title\": \"t\", \"brief\": \"b\", \"depends_on\": [], \"kind\": \"change\"}";
    let h = expect(
        r#"fn main() -> Int { list.len(think.decompose("build it", max_parts: 2, opts: { model: "m" })) }"#,
        &[&format!("[{part}, {part}, {part}]"), &format!("[{part}]")],
        "1",
    );
    assert!(requests(&h)[1].contains("/: at most 2 items"));
    let step =
        |t: &str| format!("{{\"title\": \"{t}\", \"status\": \"pending\", \"depends_on\": []}}");
    let plan = |steps: &str| {
        format!(
            "{{\"goal\": \"g\", \"steps\": [{steps}], \"assumptions\": [], \"open_questions\": []}}"
        )
    };
    let h = expect(
        r#"fn main() -> Int { list.len(think.plan("ship it", max_steps: 1, opts: { model: "m" }).steps) }"#,
        &[
            &plan(&format!("{}, {}", step("a"), step("b"))),
            &plan(&step("a")),
        ],
        "1",
    );
    assert!(requests(&h)[1].contains("/steps: at most 1 steps"));
    let h = expect(
        r#"
fn plan() -> Plan {
  { goal: "g", steps: [{ title: "a", status: done, depends_on: [] }, { title: "b", status: pending, depends_on: [] }], assumptions: [], open_questions: [] }
}
fn main() -> Int { list.len(think.replan(plan(), "b", "it broke", opts: { model: "m" }).steps) }
"#,
        &[
            &plan(&step("c")),
            &plan(&format!(
                "{{\"title\": \"a\", \"status\": \"done\", \"depends_on\": []}}, {}",
                step("c")
            )),
        ],
        "2",
    );
    assert!(requests(&h)[1].contains("/steps: the done step `a` must be kept unchanged"));
    let issue = |pass: bool| {
        format!(
            "{{\"pass\": {pass}, \"issues\": [{{\"severity\": \"blocker\", \"problem\": \"crash\"}}], \"summary\": \"s\"}}"
        )
    };
    let h = expect(
        r#"fn main() -> Bool { think.critique("work", rubric: "r", opts: { model: "m" }).pass }"#,
        &[&issue(true), &issue(false)],
        "false",
    );
    assert!(requests(&h)[1].contains("/pass: must be false when an issue is a blocker"));
    let h = expect(
        r#"fn main() -> Int { list.len(think.verify("claim", ["only evidence"], opts: { model: "m" }).citations) }"#,
        &[
            "{\"status\": \"supported\", \"citations\": [2], \"reasons\": \"r\"}",
            "{\"status\": \"supported\", \"citations\": [1], \"reasons\": \"r\"}",
        ],
        "1",
    );
    assert!(
        requests(&h)[1]
            .contains("/citations: each must be the number of a piece of evidence, from 1 to 1")
    );
}

//! S7 taskreport-unfinished (chapter 06, `agents`): a subagent that stops at its step cap
//! reports `unfinished`, and the dispatcher resumes it. The program is the conformance file of
//! that name; the host keeps the sessions, as an engine does. `model_loop.rs` runs the `@task`
//! entries that report it to their step caps.

mod support;

use std::sync::{Arc, Mutex};

use ratio_eval::frame::Scope;
use ratio_eval::host::{Host, Operation};
use ratio_eval::scripted::ScriptedHost;
use ratio_eval::{CancelToken, Limits, Outcome, Prepared, Value};

const DISPATCHER: &str =
    include_str!("../../../conformance/types/ok-s7-taskreport-unfinished.ratio");

/// The subagents' kept conversations, by task number.
type Sessions = Arc<Mutex<Vec<Vec<String>>>>;

fn text(op: &Operation, name: &str) -> String {
    op.args
        .iter()
        .find(|(n, _)| &**n == name)
        .and_then(|(_, v)| v.as_text())
        .unwrap_or_else(|| panic!("`{}` has a text `{name}`", op.builtin))
        .to_owned()
}

/// A host whose subagents need `turns` turns: each turn before the last stops at the step cap.
fn host(p: &Arc<Prepared>, turns: usize) -> (Arc<ScriptedHost>, Sessions) {
    let sessions = Sessions::default();
    let (kept, program) = (Arc::clone(&sessions), Arc::clone(p));
    let h = Arc::new(ScriptedHost::new("turn", Scope::session()));
    h.operation_handler(move |_, op| {
        let mut kept = kept.lock().expect("the sessions");
        let index = |task: &str| task.parse::<usize>().expect("a task id");
        Some(Ok(match &*op.builtin {
            "agents.spawn" => {
                kept.push(vec![format!("user: {}", text(op, "brief"))]);
                Value::text(&(kept.len() - 1).to_string())
            }
            "agents.resume" => {
                let task = text(op, "task");
                kept[index(&task)].push(format!("user: {}", text(op, "text")));
                Value::text(&task)
            }
            "agents.join" => {
                let task = text(op, "task");
                let session = &mut kept[index(&task)];
                let done = session.len().div_ceil(2) >= turns;
                let report = if done { "all done" } else { "so far" };
                session.push(format!("assistant: {report}"));
                Value::record(vec![
                    ("task", Value::text(&task)),
                    ("ok", Value::bool(done)),
                    ("report", Value::text(report)),
                    (
                        "status",
                        program
                            .enum_value("AgentStatus", "idle", None)
                            .expect("builds"),
                    ),
                    ("unfinished", Value::bool(!done)),
                ])
                .expect("a report")
            }
            _ => return None,
        }))
    });
    (h, sessions)
}

fn finish(turns: usize, rounds: i64) -> (String, Vec<Vec<String>>) {
    let p = support::prepared(DISPATCHER);
    let (h, sessions) = host(&p, turns);
    h.load(&p);
    let session = h.session();
    let eval = ratio_eval::evaluate_with(
        Arc::clone(&p),
        p.find("main.ratio", "finish").expect("the dispatcher"),
        vec![Value::text("Fix the build."), Value::int(rounds)],
        Limits::default(),
        CancelToken::new(),
        &session,
        Arc::clone(&h) as Arc<dyn Host>,
    )
    .expect("starts");
    let f = support::with_timeout(move || ratio_eval::block_on(eval));
    let Outcome::Returned(report) = &f.outcome else {
        panic!("{f:?}")
    };
    let kept = sessions.lock().expect("the sessions").clone();
    (ratio_eval::to_json_text(&p, report), kept)
}

#[test]
fn s7_an_unfinished_subagent_is_resumed_in_its_one_session() {
    let (report, sessions) = finish(2, 5);
    assert!(
        report.contains(r#""report":"all done""#) && report.contains(r#""unfinished":false"#),
        "{report}"
    );
    assert_eq!(sessions.len(), 1, "no second agent: {sessions:?}");
    assert_eq!(
        sessions[0],
        [
            "user: Fix the build.",
            "assistant: so far",
            "user: Continue where you stopped.",
            "assistant: all done",
        ],
        "the conversation continues"
    );
}

#[test]
fn s7_a_dispatcher_that_stops_resuming_hands_the_unfinished_report_on() {
    let (report, sessions) = finish(3, 1);
    assert!(report.contains(r#""unfinished":true"#), "{report}");
    assert_eq!(sessions.len(), 1);
}

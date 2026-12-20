//! R-TC (hard thinking cap, host API 6): the cap a program sets (`thinking.budget_tokens`, on a
//! call's `opts` or the frame) crosses the host trait as `ModelRequest::thinking_cap`; a card
//! that cannot enforce one gets a once-per-site `log.warn`.

mod support;

use std::sync::Arc;

use ratio_eval::frame::{Card, Location, Scope};
use ratio_eval::host::{Host, ModelCard};
use ratio_eval::scripted::ScriptedHost;
use ratio_eval::{CancelToken, Finished, Labels, Limits, Prepared, Value};

fn card(name: &str, thinking_cap: bool) -> ModelCard {
    ModelCard {
        name: Arc::from(name),
        location: Location::Local,
        card: Card {
            max_output: Some(200),
            window: Some(8000),
            local: true,
            thinking_cap,
            ..Card::default()
        },
    }
}

fn host(replies: usize) -> Arc<ScriptedHost> {
    let h = Arc::new(ScriptedHost::new("turn", Scope::session()));
    h.card(card("default", false)).card(card("capable", true));
    for _ in 0..replies {
        h.reply("ok", Labels::NONE);
    }
    h
}

fn run(source: &str, h: &Arc<ScriptedHost>) -> Finished {
    let p: Arc<Prepared> = support::prepared(source);
    h.load(&p);
    let session = h.session();
    let entry = p.find("main.ratio", "main").expect("an entry");
    let eval = ratio_eval::evaluate_with(
        Arc::clone(&p),
        entry,
        Vec::<Value>::new(),
        Limits::default(),
        CancelToken::new(),
        &session,
        Arc::clone(h) as Arc<dyn Host>,
    )
    .expect("starts");
    support::with_timeout(move || ratio_eval::block_on(eval))
}

fn warnings(h: &ScriptedHost) -> Vec<String> {
    h.events()
        .into_iter()
        .filter(|e| &*e.builtin == "log.warn")
        .map(|e| format!("{:?}", e.args))
        .collect()
}

fn caps(h: &ScriptedHost) -> Vec<Option<u64>> {
    h.model_calls().iter().map(|m| m.thinking_cap).collect()
}

#[test]
fn a_call_option_cap_reaches_the_host() {
    let h = host(2);
    run(
        r#"
fn main() -> () {
  let a = model.generate(prompt { instruct "hi" }, opts: { thinking: { effort: high, budget_tokens: 512 } })
  let b = model.generate(prompt { instruct "hi" })
}
"#,
        &h,
    );
    assert_eq!(caps(&h), vec![Some(512), None]);
}

#[test]
fn a_backend_that_cannot_enforce_the_cap_is_warned_about_once_per_site() {
    let h = host(3);
    run(
        r#"
fn main() -> () {
  for _ in 0..2 {
    let r = model.generate(prompt { instruct "hi" }, opts: { thinking: { budget_tokens: 64 } })
  }
  let c = model.generate(prompt { instruct "hi" }, opts: { thinking: { budget_tokens: 64 }, model: "capable" })
}
"#,
        &h,
    );
    let w = warnings(&h);
    assert_eq!(w.len(), 1, "{w:?}");
    assert!(
        w[0].contains(
            "`thinking.budget_tokens` (64) is advisory: the backend of the model `default` cannot enforce a thinking cap"
        ),
        "{w:?}"
    );
    assert_eq!(caps(&h), vec![Some(64); 3]);
}

#[test]
fn no_cap_means_no_warning() {
    let h = host(1);
    run(
        "fn main() -> () {\n  let r = model.generate(prompt { instruct \"hi\" })\n}\n",
        &h,
    );
    assert_eq!(warnings(&h), Vec::<String>::new());
    assert_eq!(caps(&h), vec![None]);
}

#[test]
fn a_frame_cap_reaches_the_host() {
    let h = host(1);
    run(
        r#"
harness h(s: Str) -> Int with { thinking: { budget_tokens: 256 } } {
  let a = model.generate(prompt { instruct "hi" })
  1
}
fn main() -> () {
  let n = h("x")
}
"#,
        &h,
    );
    assert_eq!(caps(&h), vec![Some(256)]);
}

#[test]
fn a_conversation_carries_and_warns_about_the_cap_too() {
    let h = Arc::new(ScriptedHost::new("turn", Scope::session()));
    h.card(card("default", false));
    h.op("context.new", Ok(Value::int(7)));
    h.op("context.append_user", Ok(Value::unit()));
    h.reply("ok", Labels::NONE);
    h.reply("{\"n\": 1}", Labels::NONE);
    run(
        r#"
type Item = { n: Int }
fn main() -> () {
  let c = context.new()
  context.append_user(c, prompt { instruct "hi" })
  let a = model.chat(c, opts: { thinking: { budget_tokens: 32 } })
  let b = model.chat_as::<Item>(c, instructions: prompt { instruct "again" }, opts: { thinking: { budget_tokens: 32 } })
}
"#,
        &h,
    );
    assert_eq!(caps(&h), vec![Some(32), Some(32)]);
    assert_eq!(warnings(&h).len(), 2, "{:?}", warnings(&h));
}

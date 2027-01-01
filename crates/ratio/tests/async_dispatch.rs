use std::future::Future;
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};

#[path = "../../ratio-eval/tests/support/async_host.rs"]
mod async_host;

use async_host::AsyncHost;
use ratio::frame::{FrameOrigin, Scope};
use ratio::host::{Host, Labelled, ToolCall};
use ratio::scripted::Scripted;
use ratio::{CancelToken, Limits, Outcome, Prepared, ScriptedHost, Value};

const SOURCE: &str = r#"
import std:default
import std:workflow
fn available() -> Bool { tools.async_available() }
fn start_many(calls: [ToolCall]) -> ToolStartReceipt { tools.start(context.main(), calls) }
fn start_one() -> ToolStartReceipt { tools.start(context.main(), [{ id: "long", name: "slow", arguments: {} }]) }
fn wait_and_code(run: ToolRun) -> [Result<Int>] {
  workflow.parallel([
    || { let page = tools.await_next(run, 0); page.completions.len() },
    || { workflow.log("async-test", "independent code progressed"); 42 },
  ])
}
fn start_more(run: ToolRun, calls: [ToolCall]) -> ToolStartReceipt { tools.start_more(run, calls) }
fn cancel_run(run: ToolRun) -> ToolTake { tools.cancel(run) }
fn take_after(run: ToolRun, after: Int) -> ToolTake { tools.take(run, after, limit: 128) }
fn await_page(run: ToolRun, after: Int) -> ToolTake { tools.await_next(run, after) }
fn deliver_twice(run: ToolRun, completions: [ToolCompletion]) -> Int {
  let first = tools.deliver(context.main(), run, completions)
  let second = tools.deliver(context.main(), run, completions)
  first.delivered + second.duplicate
}
fn spawn_and_wait() -> Untrusted<Report> {
  let task = agents.spawn_as<Report>("work while tools are saturated")
  agents.join_as(task)
}
"#;

fn prepared() -> Arc<Prepared> {
    let package = ratio::PackageId::new(
        ratio::Source::User,
        ratio::names::PackageName::parse("async_probe").unwrap(),
    );
    let main = ratio::RelPath::parse("main.ratio").unwrap();
    let mut registry = ratio::MemoryRegistry::new();
    registry.set_entry(&package, main.clone());
    registry.add_file(&package, main, SOURCE.as_bytes().to_vec());
    let loaded = ratio::Loader::new(&registry, &ratio::StdRegistry::embedded())
        .load(&ratio::QualifiedName::parse("user:async_probe").unwrap());
    let checked = ratio::check(&loaded);
    assert!(checked.is_clean(), "{:?}", checked.diagnostics);
    ratio::prepare(&ratio::lower(&loaded, &checked).unwrap()).unwrap()
}

fn entry_origin(program: &Prepared) -> FrameOrigin {
    program
        .loaded()
        .harnesses
        .iter()
        .find_map(|origin| match origin {
            FrameOrigin::Harness {
                package,
                entry_hash,
                key,
            } if package.as_ref() == "std:default" && key.ends_with("::turn_streaming") => {
                Some(FrameOrigin::Entry {
                    package: Arc::clone(package),
                    entry_hash: *entry_hash,
                    key: Arc::clone(key),
                })
            }
            _ => None,
        })
        .expect("turn_streaming is a checked standard harness")
}

fn turn() -> Value {
    Value::record(vec![
        ("message", Value::text("start streaming tool work")),
        ("payloads", Value::list(vec![]).unwrap()),
        ("attachments", Value::list(vec![]).unwrap()),
        ("index", Value::int(1)),
        ("resumed", Value::bool(false)),
    ])
    .unwrap()
}

fn call(id: &str, name: &str) -> ToolCall {
    ToolCall::new(id, name, Labelled::plain("{}".to_owned()))
}

#[test]
fn legacy_host_declines_async_tool_capability_without_starting_work() {
    let program = prepared();
    let host = Arc::new(ScriptedHost::new("turn", Scope::session()));
    host.load(&program);
    let evaluation = ratio::evaluate_with(
        Arc::clone(&program),
        program.find_root("main.ratio", "available").unwrap(),
        vec![],
        Limits::default(),
        CancelToken::new(),
        &host.session(),
        Arc::clone(&host) as Arc<dyn ratio::Host>,
    )
    .unwrap();
    assert!(
        matches!(ratio::block_on(evaluation).outcome, Outcome::Returned(value) if value.as_bool() == Some(false))
    );
    assert!(host.operations().is_empty());
    assert!(host.chats().is_empty());

    let attempted = ratio::evaluate_with(
        Arc::clone(&program),
        program.find_root("main.ratio", "start_one").unwrap(),
        vec![],
        Limits::default(),
        CancelToken::new(),
        &host.session(),
        Arc::clone(&host) as Arc<dyn ratio::Host>,
    )
    .unwrap();
    assert!(matches!(
        ratio::block_on(attempted).outcome,
        Outcome::Raised(_)
    ));
    assert!(
        host.operations().is_empty(),
        "unsupported hosts refuse before any operation"
    );
    assert!(
        host.chats().is_empty(),
        "unsupported hosts refuse before any model or tool start"
    );
}

struct WakeCount(std::sync::atomic::AtomicUsize);
impl Wake for WakeCount {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
    fn wake_by_ref(self: &Arc<Self>) {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

#[test]
fn streaming_turn_starts_b_and_c_while_a_is_pending_then_waits_for_a_wakeup() {
    let program = prepared();
    let fixture = AsyncHost::new();
    fixture
        .scripted()
        .script(Scripted::text("A", ratio::Labels::NONE).with_tool_calls(vec![call("A", "slow")]));
    fixture
        .scripted()
        .script(Scripted::text("B", ratio::Labels::NONE).with_tool_calls(vec![call("B", "fast")]));
    fixture
        .scripted()
        .script(Scripted::text("C", ratio::Labels::NONE).with_tool_calls(vec![call("C", "fast")]));
    fixture
        .scripted()
        .script(Scripted::text("finish", ratio::Labels::NONE));
    fixture
        .scripted()
        .script(Scripted::text("resume after A", ratio::Labels::NONE));
    fixture.hold("A");
    let host = fixture.host_for(&program);
    fixture.start_entry(entry_origin(&program));
    let evaluation = ratio::evaluate_with(
        Arc::clone(&program),
        program
            .find_in("std:default", "main.ratio", "turn_streaming")
            .unwrap(),
        vec![turn()],
        Limits::default(),
        CancelToken::new(),
        &host.scripted().session(),
        Arc::clone(&host) as Arc<dyn Host>,
    )
    .expect("streaming turn starts");
    let mut evaluation = Box::pin(evaluation);
    let wake = Arc::new(WakeCount(std::sync::atomic::AtomicUsize::new(0)));
    let waker = Waker::from(Arc::clone(&wake));
    let mut context = Context::from_waker(&waker);
    assert!(matches!(
        evaluation.as_mut().poll(&mut context),
        Poll::Pending
    ));

    let starts = fixture.starts();
    assert_eq!(
        starts
            .iter()
            .flat_map(|start| start.call_ids.iter().map(|id| id.as_ref()))
            .collect::<Vec<_>>(),
        ["A", "B", "C"]
    );
    assert_eq!(starts[0].run, starts[1].run);
    assert_eq!(starts[1].run, starts[2].run);
    assert_eq!(
        starts
            .iter()
            .flat_map(|start| start.ordinals.iter().copied())
            .collect::<Vec<_>>(),
        [1, 2, 3]
    );
    let ready_before_a = fixture.ready(&starts[0].run);
    assert_eq!(
        ready_before_a
            .iter()
            .map(|item| item.ticket.call_id.as_ref())
            .collect::<Vec<_>>(),
        ["B", "C"],
        "B and C finish while A remains pending"
    );
    assert_eq!(
        fixture.await_wake_count(),
        0,
        "the pending call has not been released yet"
    );
    let ticket = starts[0].accepted[0].clone();
    assert!(fixture.release(&ticket));
    assert_eq!(
        fixture.await_wake_count(),
        1,
        "one release wakes the suspended call"
    );
    assert!(wake.0.load(std::sync::atomic::Ordering::SeqCst) > 0);
    let finished = ratio::block_on(evaluation);
    assert!(matches!(finished.outcome, Outcome::Returned(_)));
    let deliveries = fixture.deliveries();
    assert_eq!(
        deliveries
            .iter()
            .map(|receipt| receipt.delivered)
            .sum::<u64>(),
        3
    );
    assert_eq!(
        host.scripted().chats().len(),
        5,
        "model reacts after B and C before final resume after A"
    );
}
fn tool_call_value(id: &str) -> Value {
    Value::record(vec![
        ("id", Value::text(id)),
        ("name", Value::text("slow")),
        ("arguments", Value::text("{}")),
    ])
    .unwrap()
}

#[test]
fn queue_is_unbounded_and_active_effect_cap_is_shared_across_owners() {
    let program = prepared();
    let session = AsyncHost::new();
    let owner_a = session;
    let owner_b = owner_a.new_owner();
    let calls = (0..300)
        .map(|index| {
            let id = format!("owner-a-{index}");
            owner_a.hold(&id);
            tool_call_value(&id)
        })
        .collect::<Vec<_>>();
    let host_a = owner_a.host_for(&program);
    let first = ratio::evaluate_with(
        Arc::clone(&program),
        program.find_root("main.ratio", "start_many").unwrap(),
        vec![Value::list(calls).unwrap()],
        Limits::default(),
        CancelToken::new(),
        &host_a.scripted().session(),
        Arc::clone(&host_a) as Arc<dyn Host>,
    )
    .unwrap();
    let Outcome::Returned(receipt) = ratio::block_on(first).outcome else {
        panic!("all 300 calls are accepted into the active pool or queue");
    };
    assert_eq!(
        receipt.field("accepted").unwrap().elements().unwrap().len(),
        300,
        "queue length has no 128-call admission cap",
    );
    assert_eq!(owner_a.active_count(), 256, "only active effects use slots");
    assert_eq!(
        owner_a.queued_count(),
        44,
        "excess accepted calls remain queued"
    );

    owner_b.hold("owner-b-queued");
    let host_b = owner_b.host_for(&program);
    let second = ratio::evaluate_with(
        Arc::clone(&program),
        program.find_root("main.ratio", "start_many").unwrap(),
        vec![Value::list(vec![tool_call_value("owner-b-queued")]).unwrap()],
        Limits::default(),
        CancelToken::new(),
        &host_b.scripted().session(),
        Arc::clone(&host_b) as Arc<dyn Host>,
    )
    .unwrap();
    let Outcome::Returned(owner_b_receipt) = ratio::block_on(second).outcome else {
        panic!("second owner queues work instead of exceeding the shared active cap");
    };
    assert_eq!(
        owner_b_receipt
            .field("accepted")
            .unwrap()
            .elements()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        owner_a.active_count(),
        256,
        "owner B cannot exceed shared cap"
    );
    assert_eq!(owner_a.queued_count(), 45);

    // Agent lifecycle operations must use the host even when every async tool slot is occupied.
    host_a
        .scripted()
        .op("agents.spawn_as", Ok(Value::text("child")));
    host_a.scripted().op(
        "agents.join_as",
        Ok(Value::json_from_str(r#"{"title":"done"}"#, ratio::Labels::NONE).unwrap()),
    );
    let agent_lifecycle = ratio::evaluate_with(
        Arc::clone(&program),
        program.find_root("main.ratio", "spawn_and_wait").unwrap(),
        vec![],
        Limits::default(),
        CancelToken::new(),
        &host_a.scripted().session(),
        Arc::clone(&host_a) as Arc<dyn Host>,
    )
    .unwrap();
    assert!(matches!(
        ratio::block_on(agent_lifecycle).outcome,
        Outcome::Returned(_)
    ));
    let operations = host_a.scripted().operations();
    assert!(
        operations
            .iter()
            .any(|op| &*op.builtin == "agents.spawn_as")
    );
    assert!(operations.iter().any(|op| &*op.builtin == "agents.join_as"));

    // A completion releases exactly one slot and promotes exactly one queued call.
    let first_ticket = owner_a.starts()[0].accepted[0].clone();
    assert!(owner_a.release(&first_ticket));
    assert!(
        !owner_a.release(&first_ticket),
        "terminal completion refunds once"
    );
    assert_eq!(owner_a.active_count(), 256);
    assert_eq!(owner_a.queued_count(), 44);
    assert_eq!(
        owner_a.ready(&first_ticket.run).len(),
        1,
        "the completed call remains terminal while the next queued call becomes active",
    );

    let run_a = receipt.field("run").unwrap();
    let taken = ratio::evaluate_with(
        Arc::clone(&program),
        program.find_root("main.ratio", "take_after").unwrap(),
        vec![run_a.clone(), Value::int(0)],
        Limits::default(),
        CancelToken::new(),
        &host_a.scripted().session(),
        Arc::clone(&host_a) as Arc<dyn Host>,
    )
    .unwrap();
    let Outcome::Returned(page) = ratio::block_on(taken).outcome else {
        panic!("owner A can take its completed call");
    };
    let foreign_delivery = ratio::evaluate_with(
        Arc::clone(&program),
        program.find_root("main.ratio", "deliver_twice").unwrap(),
        vec![run_a.clone(), page.field("completions").unwrap().clone()],
        Limits::default(),
        CancelToken::new(),
        &host_b.scripted().session(),
        Arc::clone(&host_b) as Arc<dyn Host>,
    )
    .unwrap();
    assert!(matches!(
        ratio::block_on(foreign_delivery).outcome,
        Outcome::Raised(_)
    ));
    assert!(
        owner_a.deliveries().is_empty(),
        "foreign owner cannot deliver"
    );

    let foreign_cancel = ratio::evaluate_with(
        Arc::clone(&program),
        program.find_root("main.ratio", "cancel_run").unwrap(),
        vec![run_a],
        Limits::default(),
        CancelToken::new(),
        &host_b.scripted().session(),
        Arc::clone(&host_b) as Arc<dyn Host>,
    )
    .unwrap();
    assert!(matches!(
        ratio::block_on(foreign_cancel).outcome,
        Outcome::Raised(_)
    ));
    assert!(
        owner_a.cancellations().is_empty(),
        "foreign owner cannot cancel"
    );
    assert_eq!(
        owner_a.active_count(),
        256,
        "foreign cancel cannot refund slots"
    );
    assert_eq!(owner_a.queued_count(), 44);
}

#[test]
fn a_129_call_batch_is_not_limited_by_the_old_per_owner_budget() {
    let program = prepared();
    let fixture = AsyncHost::new();
    let calls = (0..129)
        .map(|index| {
            let id = format!("unlimited-{index}");
            fixture.hold(&id);
            tool_call_value(&id)
        })
        .collect::<Vec<_>>();
    let host = fixture.host_for(&program);
    let started = ratio::evaluate_with(
        Arc::clone(&program),
        program.find_root("main.ratio", "start_many").unwrap(),
        vec![Value::list(calls).unwrap()],
        Limits::default(),
        CancelToken::new(),
        &host.scripted().session(),
        Arc::clone(&host) as Arc<dyn Host>,
    )
    .unwrap();
    let Outcome::Returned(receipt) = ratio::block_on(started).outcome else {
        panic!("129 calls are admitted");
    };
    assert_eq!(
        receipt.field("accepted").unwrap().elements().unwrap().len(),
        129,
    );
    assert_eq!(fixture.active_count(), 129);
    assert_eq!(fixture.queued_count(), 0);
}

#[test]
fn completion_before_take_and_repeated_cursor_delivery_are_idempotent() {
    let program = prepared();
    let fixture = AsyncHost::new();
    let host = fixture.host_for(&program);
    let started = ratio::evaluate_with(
        Arc::clone(&program),
        program.find_root("main.ratio", "start_one").unwrap(),
        vec![],
        Limits::default(),
        CancelToken::new(),
        &host.scripted().session(),
        Arc::clone(&host) as Arc<dyn Host>,
    )
    .unwrap();
    let Outcome::Returned(receipt) = ratio::block_on(started).outcome else {
        panic!("admission receipt is distinct from terminal completion");
    };
    let run = receipt.field("run").unwrap().clone();
    assert_eq!(fixture.starts().len(), 1);

    let first = ratio::evaluate_with(
        Arc::clone(&program),
        program.find_root("main.ratio", "take_after").unwrap(),
        vec![run.clone(), Value::int(0)],
        Limits::default(),
        CancelToken::new(),
        &host.scripted().session(),
        Arc::clone(&host) as Arc<dyn Host>,
    )
    .unwrap();
    let Outcome::Returned(first) = ratio::block_on(first).outcome else {
        panic!("first page");
    };
    assert_eq!(
        first
            .field("completions")
            .unwrap()
            .elements()
            .unwrap()
            .len(),
        1
    );
    let cursor = first.field("cursor").unwrap().clone();

    let repeated = ratio::evaluate_with(
        Arc::clone(&program),
        program.find_root("main.ratio", "take_after").unwrap(),
        vec![run.clone(), Value::int(0)],
        Limits::default(),
        CancelToken::new(),
        &host.scripted().session(),
        Arc::clone(&host) as Arc<dyn Host>,
    )
    .unwrap();
    let Outcome::Returned(repeated) = ratio::block_on(repeated).outcome else {
        panic!("repeated page");
    };
    assert_eq!(
        ratio::interp::to_json_text(&program, &repeated.field("completions").unwrap()),
        ratio::interp::to_json_text(&program, &first.field("completions").unwrap()),
        "retrying the same cursor returns the stable completion page",
    );
    let delivered = ratio::evaluate_with(
        Arc::clone(&program),
        program.find_root("main.ratio", "deliver_twice").unwrap(),
        vec![run.clone(), first.field("completions").unwrap().clone()],
        Limits::default(),
        CancelToken::new(),
        &host.scripted().session(),
        Arc::clone(&host) as Arc<dyn Host>,
    )
    .unwrap();
    assert!(
        matches!(ratio::block_on(delivered).outcome, Outcome::Returned(value) if value.as_int() == Some(2))
    );

    let advanced = ratio::evaluate_with(
        Arc::clone(&program),
        program.find_root("main.ratio", "take_after").unwrap(),
        vec![run, cursor],
        Limits::default(),
        CancelToken::new(),
        &host.scripted().session(),
        Arc::clone(&host) as Arc<dyn Host>,
    )
    .unwrap();
    let Outcome::Returned(advanced) = ratio::block_on(advanced).outcome else {
        panic!("advanced page");
    };
    assert!(
        advanced
            .field("completions")
            .unwrap()
            .elements()
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        fixture.starts().len(),
        1,
        "retries and cursor advancement never restart the tool"
    );
    assert_eq!(
        fixture
            .deliveries()
            .iter()
            .map(|receipt| receipt.delivered)
            .sum::<u64>(),
        1
    );
}

#[test]
fn abort_cancellation_delivers_one_terminal_and_repeated_delivery_is_duplicate() {
    let program = prepared();
    let fixture = AsyncHost::new();
    fixture.set_class("slow", ratio::host::ToolClass::abort(false));
    fixture.hold("cancel-me");
    let host = fixture.host_for(&program);
    let start = ratio::evaluate_with(
        Arc::clone(&program),
        program.find_root("main.ratio", "start_many").unwrap(),
        vec![Value::list(vec![tool_call_value("cancel-me")]).unwrap()],
        Limits::default(),
        CancelToken::new(),
        &host.scripted().session(),
        Arc::clone(&host) as Arc<dyn Host>,
    )
    .unwrap();
    let Outcome::Returned(receipt) = ratio::block_on(start).outcome else {
        panic!("start receipt");
    };
    let run = receipt.field("run").unwrap().clone();
    let cancelled = ratio::evaluate_with(
        Arc::clone(&program),
        program.find_root("main.ratio", "cancel_run").unwrap(),
        vec![run.clone()],
        Limits::default(),
        CancelToken::new(),
        &host.scripted().session(),
        Arc::clone(&host) as Arc<dyn Host>,
    )
    .unwrap();
    let Outcome::Returned(page) = ratio::block_on(cancelled).outcome else {
        panic!("cancel page");
    };
    assert_eq!(
        page.field("completions").unwrap().elements().unwrap().len(),
        1
    );
    let delivered = ratio::evaluate_with(
        Arc::clone(&program),
        program.find_root("main.ratio", "deliver_twice").unwrap(),
        vec![run, page.field("completions").unwrap().clone()],
        Limits::default(),
        CancelToken::new(),
        &host.scripted().session(),
        Arc::clone(&host) as Arc<dyn Host>,
    )
    .unwrap();
    assert!(
        matches!(ratio::block_on(delivered).outcome, Outcome::Returned(value) if value.as_int() == Some(2))
    );
    let cancelled = fixture.cancellations();
    assert_eq!(cancelled.len(), 1);
    assert_eq!(cancelled[0].aborted.len(), 1);
    assert!(cancelled[0].draining.is_empty());
    let receipts = fixture.deliveries();
    assert_eq!(receipts[0].delivered, 1);
    assert_eq!(receipts[1].duplicate, 1);
}
#[test]
fn drain_cancellation_keeps_ticket_pending_until_confirmed_completion() {
    let program = prepared();
    let fixture = AsyncHost::new();
    fixture.set_class(
        "slow",
        ratio::host::ToolClass::drain(std::time::Duration::from_secs(1)),
    );
    fixture.hold("drain-me");
    let host = fixture.host_for(&program);
    let start = ratio::evaluate_with(
        Arc::clone(&program),
        program.find_root("main.ratio", "start_many").unwrap(),
        vec![Value::list(vec![tool_call_value("drain-me")]).unwrap()],
        Limits::default(),
        CancelToken::new(),
        &host.scripted().session(),
        Arc::clone(&host) as Arc<dyn Host>,
    )
    .unwrap();
    let Outcome::Returned(receipt) = ratio::block_on(start).outcome else {
        panic!("start receipt");
    };
    let run = receipt.field("run").unwrap().clone();
    let ticket = fixture.starts()[0].accepted[0].clone();
    let cancelled = ratio::evaluate_with(
        Arc::clone(&program),
        program.find_root("main.ratio", "cancel_run").unwrap(),
        vec![run.clone()],
        Limits::default(),
        CancelToken::new(),
        &host.scripted().session(),
        Arc::clone(&host) as Arc<dyn Host>,
    )
    .unwrap();
    let Outcome::Returned(page) = ratio::block_on(cancelled).outcome else {
        panic!("cancel page");
    };
    assert!(
        page.field("completions")
            .unwrap()
            .elements()
            .unwrap()
            .is_empty()
    );
    assert_eq!(fixture.cancellations()[0].draining, [ticket.clone()]);
    assert!(
        fixture.release(&ticket),
        "drain must remain outstanding until its real terminal result"
    );

    let taken = ratio::evaluate_with(
        Arc::clone(&program),
        program.find_root("main.ratio", "take_after").unwrap(),
        vec![run.clone(), Value::int(0)],
        Limits::default(),
        CancelToken::new(),
        &host.scripted().session(),
        Arc::clone(&host) as Arc<dyn Host>,
    )
    .unwrap();
    let Outcome::Returned(page) = ratio::block_on(taken).outcome else {
        panic!("take page");
    };
    let completions = page.field("completions").unwrap().clone();
    assert_eq!(completions.elements().unwrap().len(), 1);
    let delivered = ratio::evaluate_with(
        Arc::clone(&program),
        program.find_root("main.ratio", "deliver_twice").unwrap(),
        vec![run, completions],
        Limits::default(),
        CancelToken::new(),
        &host.scripted().session(),
        Arc::clone(&host) as Arc<dyn Host>,
    )
    .unwrap();
    assert!(
        matches!(ratio::block_on(delivered).outcome, Outcome::Returned(value) if value.as_int() == Some(2))
    );
}
#[test]
fn lone_long_call_waits_on_wakeup_while_parallel_code_branch_progresses() {
    let program = prepared();
    let fixture = AsyncHost::new();
    fixture.hold("long");
    let host = fixture.host_for(&program);
    let start = ratio::evaluate_with(
        Arc::clone(&program),
        program.find_root("main.ratio", "start_one").unwrap(),
        vec![],
        Limits::default(),
        CancelToken::new(),
        &host.scripted().session(),
        Arc::clone(&host) as Arc<dyn Host>,
    )
    .unwrap();
    let Outcome::Returned(receipt) = ratio::block_on(start).outcome else {
        panic!("start receipt");
    };
    let run = receipt.field("run").unwrap().clone();
    let ticket = fixture.starts()[0].accepted[0].clone();
    let wait = ratio::evaluate_with(
        Arc::clone(&program),
        program.find_root("main.ratio", "wait_and_code").unwrap(),
        vec![run],
        Limits::default(),
        CancelToken::new(),
        &host.scripted().session(),
        Arc::clone(&host) as Arc<dyn Host>,
    )
    .unwrap();
    let mut wait = Box::pin(wait);
    let waker = Waker::from(Arc::new(WakeCount(std::sync::atomic::AtomicUsize::new(0))));
    let mut context = Context::from_waker(&waker);
    assert!(matches!(wait.as_mut().poll(&mut context), Poll::Pending));
    assert_eq!(
        fixture.await_wake_count(),
        0,
        "no completion has signalled the waiter yet"
    );
    assert!(
        host.scripted().events().iter().any(|event| {
            event.args.iter().any(|(_, value)| {
                ratio::interp::to_json_text(&program, value).contains("independent code progressed")
            })
        }),
        "parallel Code branch progresses while the async wait is pending"
    );
    assert!(fixture.release(&ticket));
    assert_eq!(
        fixture.await_wake_count(),
        1,
        "release wakes the suspended caller once"
    );
    assert!(matches!(
        ratio::block_on(wait).outcome,
        Outcome::Returned(_)
    ));
}

#[test]
fn one_release_wakes_128_independently_waiting_evaluations() {
    let program = prepared();
    let fixture = AsyncHost::new();
    let calls = (0..128)
        .map(|index| {
            let id = format!("waiter-{index}");
            fixture.hold(&id);
            tool_call_value(&id)
        })
        .collect::<Vec<_>>();
    let host = fixture.host_for(&program);
    let session = host.scripted().session();
    let started = ratio::evaluate_with(
        Arc::clone(&program),
        program.find_root("main.ratio", "start_many").unwrap(),
        vec![Value::list(calls).unwrap()],
        Limits::default(),
        CancelToken::new(),
        &session,
        Arc::clone(&host) as Arc<dyn Host>,
    )
    .unwrap();
    let Outcome::Returned(receipt) = ratio::block_on(started).outcome else {
        panic!("128-call admission receipt");
    };
    let run = receipt.field("run").unwrap().clone();
    let first_ticket = fixture.starts()[0].accepted[0].clone();

    let mut waiters = (0..128)
        .map(|index| {
            Box::pin(
                ratio::evaluate_with(
                    Arc::clone(&program),
                    program.find_root("main.ratio", "await_page").unwrap(),
                    vec![run.clone(), Value::int(index as i64)],
                    Limits::default(),
                    CancelToken::new(),
                    &session,
                    Arc::clone(&host) as Arc<dyn Host>,
                )
                .unwrap(),
            )
        })
        .collect::<Vec<_>>();
    let wakes = (0..128)
        .map(|_| Arc::new(WakeCount(std::sync::atomic::AtomicUsize::new(0))))
        .collect::<Vec<_>>();
    for (index, waiter) in waiters.iter_mut().enumerate() {
        let waker = Waker::from(Arc::clone(&wakes[index]));
        let mut context = Context::from_waker(&waker);
        assert!(matches!(waiter.as_mut().poll(&mut context), Poll::Pending));
    }
    assert_eq!(fixture.await_wake_count(), 0);

    for index in 0..128 {
        let ticket = if index == 0 {
            first_ticket.clone()
        } else {
            fixture.starts()[0].accepted[index].clone()
        };
        assert!(fixture.release(&ticket));
        for waiter_index in index..128 {
            let waker = Waker::from(Arc::clone(&wakes[waiter_index]));
            let mut context = Context::from_waker(&waker);
            let poll = waiters[waiter_index].as_mut().poll(&mut context);
            if waiter_index == index {
                let Poll::Ready(result) = poll else {
                    panic!("waiter {waiter_index} completes when its own ticket is released");
                };
                let Outcome::Returned(page) = result.outcome else {
                    panic!("waiter {waiter_index} returns a take page");
                };
                let completion = &page.field("completions").unwrap().elements().unwrap()[0];
                let ticket = completion.field("ticket").unwrap();
                let expected_call_id = format!("waiter-{index}");
                assert_eq!(
                    ticket.field("ordinal").as_ref().and_then(Value::as_int),
                    Some(index as i64 + 1)
                );
                assert_eq!(
                    ticket.field("input_index").as_ref().and_then(Value::as_int),
                    Some(index as i64)
                );
                assert_eq!(
                    ticket
                        .field("call_id")
                        .and_then(|value| value.as_text().map(str::to_owned)),
                    Some(expected_call_id.clone())
                );
                assert_eq!(
                    completion
                        .field("result")
                        .and_then(|result| result.field("call_id"))
                        .and_then(|value| value.as_text().map(str::to_owned)),
                    Some(expected_call_id.clone()),
                );
                assert_eq!(
                    completion
                        .field("result")
                        .and_then(|result| result.field("outcome"))
                        .and_then(|value| value.as_text().map(str::to_owned)),
                    Some("ok".to_owned()),
                );
            } else {
                assert!(matches!(poll, Poll::Pending));
            }
        }
    }
    assert_eq!(fixture.await_wake_count(), (1..=128).sum::<usize>());
    for (index, wake) in wakes.iter().enumerate() {
        assert_eq!(wake.0.load(std::sync::atomic::Ordering::SeqCst), index + 1);
    }
    assert_eq!(
        fixture.starts().len(),
        1,
        "waiting and waking never starts another tool"
    );
}

#[test]
fn policy_rejection_is_admission_only_and_creates_no_terminal_result() {
    let program = prepared();
    let fixture = AsyncHost::new();
    fixture.reject("slow", "policy denied admission");
    let host = fixture.host_for(&program);
    let result = ratio::evaluate_with(
        Arc::clone(&program),
        program.find_root("main.ratio", "start_one").unwrap(),
        vec![],
        Limits::default(),
        CancelToken::new(),
        &host.scripted().session(),
        Arc::clone(&host) as Arc<dyn Host>,
    )
    .unwrap();
    let Outcome::Returned(receipt) = ratio::block_on(result).outcome else {
        panic!("admission receipt");
    };
    assert!(
        receipt
            .field("accepted")
            .unwrap()
            .elements()
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        receipt.field("rejected").unwrap().elements().unwrap().len(),
        1
    );
    assert_eq!(
        receipt.field("rejected").unwrap().elements().unwrap()[0]
            .field("input_index")
            .as_ref()
            .and_then(Value::as_int),
        Some(0),
        "the refusal maps back to its original call position",
    );
    assert!(
        receipt.field("results").is_none(),
        "admission never fabricates a ToolResult"
    );
    let run = receipt.field("run").unwrap();
    assert!(
        fixture
            .ready(&ratio::host::ToolRun {
                id: ratio::host::ToolRun::from_value(&run).unwrap().id
            })
            .is_empty()
    );
    assert!(fixture.deliveries().is_empty());
}

#[test]
fn mismatched_run_owner_cannot_deliver_another_runs_completion() {
    let program = prepared();
    let fixture = AsyncHost::new();
    let host = fixture.host_for(&program);
    let started = ratio::evaluate_with(
        Arc::clone(&program),
        program.find_root("main.ratio", "start_one").unwrap(),
        vec![],
        Limits::default(),
        CancelToken::new(),
        &host.scripted().session(),
        Arc::clone(&host) as Arc<dyn Host>,
    )
    .unwrap();
    let Outcome::Returned(receipt) = ratio::block_on(started).outcome else {
        panic!("start receipt");
    };
    let run = receipt.field("run").unwrap().clone();
    let taken = ratio::evaluate_with(
        Arc::clone(&program),
        program.find_root("main.ratio", "take_after").unwrap(),
        vec![run, Value::int(0)],
        Limits::default(),
        CancelToken::new(),
        &host.scripted().session(),
        Arc::clone(&host) as Arc<dyn Host>,
    )
    .unwrap();
    let Outcome::Returned(page) = ratio::block_on(taken).outcome else {
        panic!("take page");
    };
    let foreign_run = Value::record(vec![("id", Value::text("another-run"))]).unwrap();
    let delivered = ratio::evaluate_with(
        Arc::clone(&program),
        program.find_root("main.ratio", "deliver_twice").unwrap(),
        vec![foreign_run, page.field("completions").unwrap().clone()],
        Limits::default(),
        CancelToken::new(),
        &host.scripted().session(),
        Arc::clone(&host) as Arc<dyn Host>,
    )
    .unwrap();
    assert!(
        matches!(ratio::block_on(delivered).outcome, Outcome::Returned(value) if value.as_int() == Some(0))
    );
    let receipts = fixture.deliveries();
    assert!(receipts.iter().all(|receipt| receipt.delivered == 0));
    assert_eq!(
        receipts[0].rejected.len(),
        1,
        "the wrong run owner is reported as refused"
    );
    assert_eq!(receipts[0].rejected[0].input_index, 0);
}

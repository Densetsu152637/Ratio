//! Slice D4: `list.scan` and `list.zip_with` make one result per element or pair, so their
//! buffer is paid for before any callback runs (as `map_indexed`'s is, LV-4a).

mod support;

use ratio_eval::{Limits, Outcome, Value};
use support::{prepared, run, run_with};

fn ints(n: i64) -> Value {
    Value::list((0..n).map(Value::int).collect()).unwrap()
}

#[test]
fn a_known_size_buffer_is_refused_before_the_callbacks_run() {
    let p = prepared(
        "fn sc(xs: [Int]) -> Int { list.len(list.scan(xs, 0, |a, x| a + x)) }\nfn zw(xs: [Int]) -> Int { list.len(list.zip_with(xs, xs, |a, b| a + b)) }",
    );
    // 20,000 slots are 480,000 bytes.
    let tight = Limits {
        heap: 400_000,
        ..Limits::default()
    };
    for name in ["sc", "zw"] {
        let f = run_with(&p, name, vec![ints(20_000)], tight);
        let Outcome::Raised(e) = f.outcome else {
            panic!("{name} returned")
        };
        assert_eq!(e.budget(&p).as_deref(), Some("heap"), "{name}");
        assert!(f.steps < 10_000, "{name} ran callbacks: {} steps", f.steps);
        let ok = run(&p, name, vec![ints(20_000)]);
        assert!(matches!(ok.outcome, Outcome::Returned(_)), "{name}");
        assert!(ok.steps > 20_000, "{name}: {} steps", ok.steps);
    }
}

/// `either.sequence` is `linear`: over 6,400 results it costs `1 + 100` steps and the output
/// part, where a `const` built-in would cost 1.
#[test]
fn sequence_is_charged_for_its_list() {
    let p = prepared(
        "fn rs(n: Int) -> [Result<Int>] { list.map(list.range(0, n), |x| Ok { value: x }) }
fn base(n: Int) -> Int { list.len(rs(n)) }
fn seq(n: Int) -> Int { list.len(either.or_raise(either.sequence(rs(n)))) }",
    );
    let n = vec![Value::int(6400)];
    let base = run(&p, "base", n.clone()).steps;
    let seq = run(&p, "seq", n).steps;
    assert!(seq >= base + 100, "base {base}, with sequence {seq}");
}

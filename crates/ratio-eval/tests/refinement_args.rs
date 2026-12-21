mod support;

use ratio_eval::Labels;
use ratio_eval::args::{ArgumentsError, decode_arguments, offerable};

#[test]
fn genuine_locks_are_refused_in_external_harness_arguments() {
    let p = support::prepared(
        r"
enum Holder<T> { Value { item: T } }
enum Wrapper<T> { Value { item: Holder<T> } }

pub harness direct(value: Locked<Int>) -> Int { 1 }
pub harness nested(value: { items: [Locked<Int>] }) -> Int { 1 }
pub harness generic(value: Wrapper<[Locked<Int>]>) -> Int { 1 }
pub harness mixed(value: (Wrapper<Int>, Wrapper<Locked<Int>>)) -> Int { 1 }
pub harness plain(value: (Wrapper<Int>, Wrapper<Bool>)) -> Int { 1 }
",
    );

    for name in ["direct", "nested", "generic", "mixed"] {
        let entry = p.find("main.ratio", name).expect("a harness");
        let expected = ArgumentsError::NotOfferable {
            param: "value".into(),
        };
        assert_eq!(offerable(&p, entry), Err(expected.clone()), "{name}");
        assert_eq!(
            decode_arguments(&p, entry, "{}", Labels::NONE, 1024 * 1024).unwrap_err(),
            expected,
            "{name}"
        );
    }

    let plain = p.find("main.ratio", "plain").expect("a harness");
    assert_eq!(offerable(&p, plain), Ok(()));
}

#[test]
fn a_user_enum_named_locked_remains_offerable_and_decodable() {
    let p = support::prepared(
        r"
enum Locked { Open, Closed }
pub harness door(value: Locked) -> Int { 1 }
",
    );
    let entry = p.find("main.ratio", "door").expect("a harness");
    assert_eq!(offerable(&p, entry), Ok(()));
    let arguments = r#"{"value":"open"}"#;
    let values = decode_arguments(&p, entry, arguments, Labels::NONE, 1024 * 1024)
        .expect("the user enum decodes");
    assert_eq!(values.len(), 1);
}

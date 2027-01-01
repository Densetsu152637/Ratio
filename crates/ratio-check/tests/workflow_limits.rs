#[test]
fn agents_map_keeps_an_optional_per_call_limit() {
    let map = ratio_check::builtin_rules()
        .into_iter()
        .find(|builtin| builtin.name == "agents.map")
        .expect("agents.map has a checker signature");
    assert_eq!(
        map.param_specs,
        vec![
            ("briefs".to_owned(), false),
            ("package".to_owned(), true),
            ("limit".to_owned(), true),
            ("opts".to_owned(), true),
        ],
        "the host may choose the mapping limit when the caller omits it"
    );
}

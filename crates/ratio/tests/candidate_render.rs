use ratio::behavioral_diff::{BehavioralDiff, Group, GroupKind, UntrustedText};
use ratio::candidate::render::write_review;

fn text(text: &str) -> UntrustedText {
    UntrustedText {
        untrusted: true,
        text: text.to_owned(),
    }
}

#[test]
fn s3_b_untrusted_render() {
    let mut diff = BehavioralDiff {
        groups: [
            GroupKind::InstructionText,
            GroupKind::Effects,
            GroupKind::Tools,
            GroupKind::Prompts,
            GroupKind::Budgets,
            GroupKind::ProtectedRegions,
        ]
        .map(|kind| Group {
            kind,
            removed: Vec::new(),
            added: Vec::new(),
        }),
        tuning: Vec::new(),
    };
    diff.groups[0].added.push(text("Review the summary."));
    let hypothesis = text("**Fewer retries**\n[Baseline](https://example.org)");
    let prediction = text("Three fewer calls.\r\nCounts: <3.\u{001b}\u{202e}");
    let mut rendered = String::new();
    write_review(&mut rendered, &diff, &hypothesis, &prediction).unwrap();

    assert_eq!(
        rendered,
        concat!(
            "Behavioral diff\n",
            "Instruction text changed\n",
            "  Added\n",
            "    Review the summary.\n",
            "\nHypothesis (untrusted)\n",
            "    **Fewer retries**\n",
            "    [Baseline](https://example.org)\n",
            "\nPredicted effect (untrusted)\n",
            "    Three fewer calls.\\u{d}\n",
            "    Counts: <3.\\u{1b}\\u{202e}\n",
        )
    );
}

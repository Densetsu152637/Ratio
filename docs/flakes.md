# Flaky tests

| Test | Failure signature | Observed frequency | First seen | Owner | Expiry |
| --- | --- | --- | --- | --- | --- |
| `ratio-eval::p2_golden::every_program_behaves_as_before_the_hot_path_rewrite` | `eval/width-single-flight.ratio:main` fast-path heap peak 4,882 bytes, expected 6,920 | 1 failure in 2 Ubuntu attempts on 2026-12-26 | 2026-12-26 at `73473269886567bd519d20417b64c11b2c65d405` | RATIO-157 implementer | Remove with the RATIO-157 deterministic-scheduling fix |

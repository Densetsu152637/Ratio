---
section: Changed
---

- `meta.evaluate` answers carry `canary_passed` and no longer carry `steps` or `wall_micros`. A missing or failed canary leaves only `canary_passed` and `held_out_cases`. The host keeps the exact evidence, read with `EvaluationBinding::evidence`.
- A host can cancel a pinned evaluation with `EvaluationBinding::operate_cancellable`, `EvaluationLab::evaluate_cancellable` or `evaluate_cancellable`. Source changes: `LabError` has a `Cancelled` variant and `CanaryRun` a `cancel` field.
- Added `BuiltinCanary`, which runs refusal fixtures 16 to 19 itself, `Evidence::capability_gate` with `PromotionRefusal`, `ScriptedHost::tool_handler` and `ScriptedHost::embed_calls`.
- Added `Value::json_members`, the members of a JSON object in document order. `BuiltinCanary::try_run` returns `UnreadableCall` when it cannot read a dispatched call's arguments.

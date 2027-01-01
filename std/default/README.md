# std:default

`std:default` provides the ordinary single-call agent loop and an opt-in streaming loop. Use `turn` for the existing wait-for-tools behavior. Use `turn_streaming` when the host advertises asynchronous tool support and should let a completed tool result continue the model while other calls remain active.

The streaming loop checks for ready completions first and delivers terminal `ToolResult` values to the conversation. When a call is admitted but has no ready completion, the loop gives the model a reaction turn so it can start independent work while earlier calls remain active. If that reaction has no tool calls and tickets are still pending, the loop preserves its response and waits for readiness. If a reaction's calls are all rejected while older tickets remain, the loop gives the model another bounded reaction instead of waiting behind those tickets. Each reaction counts toward `max_steps`. The host must make admission observations available to the model as provider-closed pending state; they are not `ToolResult` values or canonical tool messages. The same run accepts later calls from model continuations, so a continuation can start another call while an earlier ticket remains active.

When the model returns no tool calls while tickets remain active, the loop preserves that response and waits for a real completion or deliberate cancellation before continuing. It returns a final answer when no calls remain, or returns at its model step limit, without cancelling active tickets. Their run and ticket identities remain owned by the runtime. Callers that explicitly cancel a run use the runtime cancellation API. The streaming loop does not invent provider result formats; hosts own projection of admission receipts and pending observations.

Async tool operations are opt-in host capabilities. The loop checks `tools.async_available()` before appending the turn or starting tools. A legacy host reports the capability as unavailable and the loop returns without tool side effects. The runtime enforces a shared limit of 128 active calls across starts; an over-cap addition is rejected as a whole before any call in that addition starts.

## Runtime API

The host exposes `tools.start(conv, calls)`, `tools.start_more(run, calls)`, `tools.take(run, after, limit)`, `tools.await_next(run, after)`, `tools.cancel(run)`, and `tools.deliver(conv, run, completions)`. `start` and `start_more` return admission receipts without waiting for provider completion. `take` is immediate and the std loop requests a page of up to 128 completions. `await_next` suspends until a readiness signal rather than polling. Start receipts identify accepted tickets and admission failures. A completion carries its typed ticket identity and terminal `ToolResult`; only completions are delivered as tool results.

This package describes the std loop contract. It does not establish a provider grammar or deployed provider integration.

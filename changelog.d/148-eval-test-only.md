---
section: Changed
---

- **Breaking for programs:** `eval.script_model`, `eval.script_tool`, `eval.script_agent` and `eval.agent_calls` are test code only: outside a `test` block the checker reports `C0072`. Make the call in the `test` block; a helper returns the replies (for example `[ScriptedAgentReply]`) or takes the calls (`[AgentCall]`) as a parameter.
- **Breaking for programs:** `AgentCall.brief` is `Untrusted<Str>?`, not `Str?`. A test that compares it or searches it is unaffected; where it is passed on as a plain `Str`, handle it as any other untrusted text (chapter 07).
- The specification says what a typed agent stopped at its step limit looks like to a program: collecting its report raises `Timeout`, under every host.
- Because a prelude type changed, every closure hash changes, as described under the closure-hash entry: re-evaluate and re-accept stored pins. IR and overlay hashes do not change.

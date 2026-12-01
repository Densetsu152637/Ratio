# std:consul_escalation

The Consul escalation workflow as a package. It has two entries.

- **`@task`:** a subagent's turn. Consul reviews each result. After two rejections in the turn (a refused approval, a failed tool or command, or a review that does not pass), Consul takes over the remaining work in the task's own frame, with the task's own tools and permissions. After a takeover, a separate frontier critic reviews the results, so Consul never grades work it directed.
- **`@turn`:** the root. Consul reviews every new or changed plan. The review comes before execution when `update_plan` arrives alone in a reply.

## Setting `critic`

The package reviews subagent results and the root's plans with an inline critic shaped after Consul. To use another critic, set this in the user or environment configuration, never in a project's:

```toml
[harness.settings."std:consul_escalation"]
critic = "<qualified harness name>"     # for example "user:consul.critic"
```

- **Type.** The named harness must have type `harness(Untrusted<Str>, Untrusted<Str>, Str) -> Untrusted<Critique>`: the work, the goals, and the review kind (`"result"` or `"plan"`). It returns Ratio's `Critique`. Its result is treated as untrusted data.
- **Fails closed.** The package logs a warning, records `eval.label("consul_critic", "inline-fallback")`, and uses the inline critic if the named harness:
  - is missing;
  - has another signature;
  - is refused by the trust rules.

  It never runs without a review.
- **Read-only.** A configured critic runs in plan mode (`with { permissions: { mode: plan } }`), as the inline critic does. It reads untrusted work, so it gets no authority to act on it.
- **Failure when called.** If the configured critic loads but then fails while reviewing (`Denied`, `ModelFailed`, `Budget`, or a refusal under the authored tiers), the error propagates and fails that task or turn. That is fail-closed: no result passes unreviewed.
- **After a takeover**, the separate frontier critic reviews the results, whatever this setting says.
- **Labels.** Every review records which critic ran: `inline`, `inline-fallback`, the configured name, or `frontier` for the review after a takeover.
- **The inline critic** is `pub harness consul`, as in spec example 7, so other packages can call it directly. It takes trusted `goals`, so models cannot run it through `run_harness`.

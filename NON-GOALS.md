# NON-GOALS

This repository observes and exports evidence; external systems may use it to
evaluate, orchestrate or enforce policies. See [the roadmap](docs/ROADMAP.md)
for proposed release gates.

- Sandboxing, blocking, prevention, process control, or a security boundary.
  No guarantee of complete capture, tamper resistance, safe commands or correctness.
- Being an agent, agent framework, task scheduler, hosted observability service,
  generic telemetry dashboard, or autonomous merge controller.
- LLM judgments, efficiency rankings or semantic task-success verdicts in core.
  Core can validate reference/revision/hash consistency and report factual
  denominators; independent verification and interpretation live outside it.
- Catching side effects inside arbitrary scripts using hook records alone.
  PTY, filesystem, process and network observation are deferred research, not
  committed v0.2/v0.3 features. Any experiment needs explicit scope and attribution.
- Mandatory daemon, cloud sync, automatic raw transcript upload, or sharing
  private code/prompts by default.
- First-class Windows support in v0.1 (best effort only).
- Live token/spend metering in `top`. Retrospective token/model usage facts
  in `digest` remain in scope; missing usage is not zero and tokens are not cost.
- In-app split panes; use Cmux/tmux with `show --follow`.

The proposed evidence manifest (#100) is not a truth oracle: a matching hash or
revision identifies evidence, not its adequacy or the correctness of a change.
Hash-chain/signature research does not establish capture completeness or a
security boundary against the agent's local user.

# Research brief — agentic software engineering evidence, 2026-12-05

Scope: late 2026, with recent October–December primary announcements and
preprints prioritized; older sources only where foundational. This is a design
synthesis, not an independent reproduction or market-size estimate.

| Source (date) | Observed development | Implication / limitation |
|---|---|---|
| [Anthropic: Agent observability on the Claude Platform](https://claude.com/resources/articles/agent-observability-on-the-claude-platform) (2026-10-14) | Standard OTel traces for supported agent/API/SDK execution | Interoperate with native tracing; don't recreate generic spans/dashboard. Vendor announcement, not our measured coverage. |
| [Harness October shipping report](https://www.harness.io/blog/shipped-in-october-2026) (published 2026-11-02) | Cosmos can take tickets through changes, tests, PRs and review feedback | Task identity and evidence must outlive individual sessions. Vendor report, not independent success measurement. |
| [VS Code agent monitoring](https://code.visualstudio.com/docs/agents/guides/monitoring-agents) (consulted 2026-12-05) | Hierarchical traces across agent/model/tool and subagents, including native integrations | Explicit relationships and native telemetry interop; don't infer parentage from timestamps. |
| [Trial by Trace](https://arxiv.org/abs/2610.32285) (2026-10-23, preprint) | Separates harness reliability from outcome and uses multi-source evidence; 31.1% of evaluated runs succeeded despite a failed harness criterion | Capture health and independent outcome are separate measures. Reported result is benchmark-specific, not universal. |
| [Toward Evidence-Based Agentic Software Engineering](https://arxiv.org/abs/2610.35348) (2026-10-26, preprint) | Review of 325 experiments / 146 papers finds harness configuration and traces often underreported | Version task, model, harness and configuration; control variables in experiments. |
| [Soei](https://arxiv.org/abs/2610.39468) (2026-10-29, preprint) | Analyzes 45 coding sessions, reports 23.4% of code-editing episodes without independent post-edit check and 57.8% of completed post-edit to-dos without intervening proof; studies lineage, credential-like trace content and a hash-chained ledger | Most directly aligned prior art. Sample/heuristic-specific; no claim of population prevalence or reproduction. Prioritize revision-specific checks, explicit lineage and minimized export. |
| [Agenttrail observability design](https://github.com/sodiumsun/agenttrail/blob/main/docs/OBSERVABILITY.md) (consulted 2026-12-05) | Combines project plan, local file changes and agent logs in a live map | Useful UX reference for cross-session visibility. File change alone is not attribution or verification. |
| [Anthropic: Measuring pace of AI development](https://www.anthropic.com/institute/measuring-pace-of-ai-development) (August 2026 measurements, consulted 2026-12-05) | Internal fleet oversight separates coverage, latency, and escalation; persistent agent identity | Record denominators/identity, separate observation and enforcement. Internal platform measurements do not generalize to our local tool. |
| [OpenAI Agents API](https://openai.com/index/introducing-the-agents-api/) (2026-09-10) | Managed harness with long-running execution and coordinated subagents | Support task/run identity separate from transient session or model. |
| [OpenAI Harness Engineering](https://openai.com/index/harness-engineering/) (2026-02-11, foundational) | Agent-oriented plans, tests, evidence, review loops and doc maintenance | Use evidence to improve harnesses; keep independent checks and versioned plans. Team-specific report, not a general speed claim. |
| [OTel GenAI conventions](https://opentelemetry.io/docs/specs/semconv/gen-ai/) and [AAIF Agent Trace reference](https://github.com/aaif/wg-observability-and-traceability/blob/main/tracing_landscape/05-ai-agent-observability/agent-trace.md) (Agent Trace RFC 0.1.0; reference dated 2026-06-25; consulted 2026-12-05) | Runtime traces vs. source-code attribution have different semantics | Pin the current convention version at implementation; map missing fields explicitly; do not derive line ownership from a path reference. |

## Strategic conclusions

1. **Native observability commoditizes logging.** Compete on local,
   cross-harness evidence relationships and verification handoff; export to
   standards rather than make a proprietary fleet dashboard.
2. **Delegation needs durable identity.** Explicit task/run/attempt context and
   known subagent links beat heuristic temporal joins.
3. **Claim vs evidence is the wedge.** Associate checks with exact revisions
   and independent sources. A recorded command, a successful exit, a matching
   artifact hash and semantic success are different statements.
4. **Privacy and scale are enabling requirements.** Raw transcripts can expose
   sensitive content; minimize data by policy and make retention and sharing
   explicit. A local append log is not a tamper-proof security boundary.
5. **Make the harness improvable.** Capture reproducible facts and compare
   variants with independent outcomes. Do not use token counts or agent
   self-ratings as productivity proxies.

These are product hypotheses, not evidence that agent-witness is uniquely
positioned or that the market will adopt it. Further competition assessment
(e.g. Git-native checkpoint tools and agent-native telemetry) is part of #101;
differentiation should be demonstrated through the end-to-end #100/#102 demos.
The [roadmap](../ROADMAP.md) translates findings into issue-level deliverables.

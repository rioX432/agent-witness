//! Intervention and wait facts per session, for `digest` (issue #89).
//!
//! Answers "where did a person step in, and where did work wait?" from the
//! record, with every number labelled by what it is:
//!
//! - **Prompts after the first** — `UserPromptSubmit` hooks outside a worker,
//!   after the session's first one. A submitted prompt is recorded; whether a
//!   person typed it (or a script did) is not.
//! - **Interrupts** — Codex `Interrupt` hooks and `PostToolUseFailure` with
//!   `is_interrupt: true`.
//! - **Permission requests** — `PermissionRequest` hooks. **Automatic denials**
//!   — `PermissionDenied` hooks (Claude Code auto mode). A manual refusal is
//!   not recorded as such.
//! - **Wait notifications** — `Notification` hooks of a waiting type, counted
//!   apart from permission requests: one permission dialog can fire both, so
//!   the two counts are never summed.
//! - **Waits** — an episode starts at a waiting signal and ends at the next
//!   recorded hook event that moves the session's activity (the
//!   [`liveness::event_activity`] rule). Its elapsed time is a receive-time
//!   difference to that event, *known*; a wait with no later event is
//!   *unknown*, and, after [`liveness::DEFAULT_STALE_WAIT_MS`] of silence at
//!   digest time, labelled `stale_wait` (inferred). It is never a measure of
//!   how long a person took.
//! - **Questions** — `AskUserQuestion` calls and the receive-time difference
//!   to their paired result or failure. The question being seen, or a person
//!   being present, is not observed. No result means the gap is unknown.
//!
//! Nested workers are never double counted: every fact comes from exactly one
//! event, counted once as `main` or `workers` (by the hook's `agent_id`), and a
//! session's facts are never added to another session's.
//!
//! Each fact keeps the `aw:v1:` reference of the event it came from (ADR-0008)
//! when the event has a citable `raw_event_ref`.

use agent_witness_core::liveness::{self, ActivityState};
use agent_witness_core::{AgentEvent, EventKind, Source, FIELD_AGENT_ID};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::citations::event_ref;
use crate::timefmt::format_duration_ms;
use crate::timeline::{build_timeline, ToolStatus};

/// Tools whose call asks the user a question. Other agents' question tools are
/// not recognized (a documented gap).
pub const QUESTION_TOOLS: &[&str] = &["AskUserQuestion"];
/// Payload field naming the tool.
const FIELD_TOOL_NAME: &str = "tool_name";
/// Payload field set on a `PostToolUseFailure` that was an interrupt.
const FIELD_IS_INTERRUPT: &str = "is_interrupt";
/// Payload field of a `Notification` naming its type.
const FIELD_NOTIFICATION_TYPE: &str = "notification_type";
/// The notification type that announces a permission dialog.
const PERMISSION_PROMPT: &str = "permission_prompt";
/// Wait kind label for permission waits.
pub const WAIT_PERMISSION: &str = "permission";
/// Wait kind label for input waits.
pub const WAIT_INPUT: &str = "input";

/// One counted event: its citation reference and whether a worker sent it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FactEvent {
    /// `aw:v1:` reference of the event, when citable.
    pub evidence_ref: Option<String>,
    /// The event carried an `agent_id` (a subagent or teammate sent it).
    pub worker: bool,
}

/// An `AskUserQuestion` call and what was recorded after it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionGap {
    /// Reference of the call.
    pub call_ref: Option<String>,
    /// Reference of the paired result or failure, if one was recorded.
    pub result_ref: Option<String>,
    /// Timeline status of the call (`ok`, `completed`, `failed`,
    /// `interrupted`, `no-result`).
    pub status: String,
    /// Result receive time minus call receive time; `None` without a result.
    pub gap_ms: Option<i64>,
    /// The call carried an `agent_id`.
    pub worker: bool,
}

/// One wait episode: from a waiting signal to the next activity change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitEpisode {
    /// [`WAIT_PERMISSION`] or [`WAIT_INPUT`].
    pub kind: String,
    /// Receive time of the first waiting signal.
    pub start_ms: i64,
    /// Reference of the first waiting signal.
    pub start_ref: Option<String>,
    /// Waiting signals of the same kind inside the episode.
    pub signals: usize,
    /// Receive time of the event that moved activity on; `None` when nothing
    /// was recorded after the wait (elapsed time unknown).
    pub end_ms: Option<i64>,
    /// Reference of that event.
    pub end_ref: Option<String>,
    /// The first signal carried an `agent_id`.
    pub worker: bool,
}

impl WaitEpisode {
    /// Known elapsed receive-time difference, if the wait was followed by an
    /// activity change.
    pub fn elapsed_ms(&self) -> Option<i64> {
        self.end_ms.map(|end| (end - self.start_ms).max(0))
    }
}

/// Every intervention and wait fact of one session, derived purely from its
/// events. Persisted in the digest's `summary.json` sidecar.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionInterventions {
    /// Root `UserPromptSubmit` hooks, the first one included.
    pub prompts: usize,
    /// Root `UserPromptSubmit` hooks after the first.
    pub prompts_after_first: Vec<FactEvent>,
    /// `Interrupt` hooks and interrupt-flagged tool failures.
    pub interrupts: Vec<FactEvent>,
    /// `PermissionRequest` hooks.
    pub permission_requests: Vec<FactEvent>,
    /// `PermissionDenied` hooks (automatic denials).
    pub automatic_denials: Vec<FactEvent>,
    /// `Notification` hooks of type `permission_prompt`.
    pub permission_prompt_notifications: Vec<FactEvent>,
    /// `Notification` hooks of an input-waiting type.
    pub input_wait_notifications: Vec<FactEvent>,
    /// `AskUserQuestion` calls.
    pub questions: Vec<QuestionGap>,
    /// Wait episodes, in order; only the last can be open.
    pub waits: Vec<WaitEpisode>,
    /// Receive time of the last hook event (to label an open wait stale).
    pub last_hook_event_ms: Option<i64>,
}

fn is_worker(event: &AgentEvent) -> bool {
    event.payload.get(FIELD_AGENT_ID).is_some()
}

fn fact(event: &AgentEvent) -> FactEvent {
    FactEvent {
        evidence_ref: event_ref(&event.session, event.raw_event_ref.as_deref()),
        worker: is_worker(event),
    }
}

fn str_field<'a>(event: &'a AgentEvent, key: &str) -> Option<&'a str> {
    event.payload.get(key).and_then(Value::as_str)
}

/// The wait kind an activity state stands for, if it is a wait.
fn wait_kind(state: ActivityState) -> Option<&'static str> {
    match state {
        ActivityState::WaitingPermission => Some(WAIT_PERMISSION),
        ActivityState::WaitingInput => Some(WAIT_INPUT),
        ActivityState::Running | ActivityState::Idle => None,
    }
}

/// Derive one session's facts. Pure: a function of its events (file order).
pub fn session_interventions(events: &[AgentEvent]) -> SessionInterventions {
    let mut out = SessionInterventions::default();
    let hook_events: Vec<&AgentEvent> = events
        .iter()
        .filter(|e| e.source == Source::Hooks)
        .collect();
    for event in &hook_events {
        out.last_hook_event_ms = Some(event.ts);
        match event.kind {
            EventKind::Prompt if !is_worker(event) => {
                out.prompts += 1;
                if out.prompts > 1 {
                    out.prompts_after_first.push(fact(event));
                }
            }
            EventKind::Interrupt => out.interrupts.push(fact(event)),
            EventKind::ToolFailure
                if event
                    .payload
                    .get(FIELD_IS_INTERRUPT)
                    .and_then(Value::as_bool)
                    == Some(true) =>
            {
                out.interrupts.push(fact(event));
            }
            EventKind::PermissionRequest => out.permission_requests.push(fact(event)),
            EventKind::PermissionDenied => out.automatic_denials.push(fact(event)),
            EventKind::Notification => match liveness::event_activity(event) {
                Some(ActivityState::WaitingPermission)
                    if str_field(event, FIELD_NOTIFICATION_TYPE) == Some(PERMISSION_PROMPT) =>
                {
                    out.permission_prompt_notifications.push(fact(event));
                }
                Some(ActivityState::WaitingInput) => out.input_wait_notifications.push(fact(event)),
                _ => {}
            },
            _ => {}
        }
    }
    out.waits = wait_episodes(&hook_events);
    out.questions = question_gaps(events);
    out
}

/// Wait episodes over hook events, using the liveness transition rule so the
/// digest and `ls`/`top` agree on what counts as a wait and its end.
fn wait_episodes(hook_events: &[&AgentEvent]) -> Vec<WaitEpisode> {
    let mut episodes = Vec::new();
    let mut open: Option<WaitEpisode> = None;
    for event in hook_events {
        let Some(next) = liveness::event_activity(event) else {
            continue;
        };
        let kind = wait_kind(next);
        match open.take() {
            Some(mut episode) if Some(episode.kind.as_str()) == kind => {
                episode.signals += 1;
                open = Some(episode);
            }
            Some(mut episode) => {
                episode.end_ms = Some(event.ts);
                episode.end_ref = fact(event).evidence_ref;
                episodes.push(episode);
                open = kind.map(|k| start_episode(k, event));
            }
            None => open = kind.map(|k| start_episode(k, event)),
        }
    }
    episodes.extend(open);
    episodes
}

fn start_episode(kind: &str, event: &AgentEvent) -> WaitEpisode {
    let start = fact(event);
    WaitEpisode {
        kind: kind.to_string(),
        start_ms: event.ts,
        start_ref: start.evidence_ref,
        signals: 1,
        end_ms: None,
        end_ref: None,
        worker: start.worker,
    }
}

/// `AskUserQuestion` calls paired with their result by `tool_use_id` (the
/// timeline's pairing), with the receive-time difference when paired.
fn question_gaps(events: &[AgentEvent]) -> Vec<QuestionGap> {
    build_timeline(events)
        .into_iter()
        .filter(|entry| entry.call.kind == EventKind::ToolCall)
        .filter(|entry| {
            str_field(&entry.call, FIELD_TOOL_NAME).is_some_and(|t| QUESTION_TOOLS.contains(&t))
        })
        .map(|entry| {
            let call = fact(&entry.call);
            let result_ref = entry
                .result
                .as_ref()
                .and_then(|r| event_ref(&r.session, r.raw_event_ref.as_deref()));
            QuestionGap {
                call_ref: call.evidence_ref,
                result_ref,
                status: entry
                    .tool_status
                    .unwrap_or(ToolStatus::NoResult)
                    .json_label()
                    .to_string(),
                gap_ms: entry.result.as_ref().map(|r| (r.ts - entry.call.ts).max(0)),
                worker: call.worker,
            }
        })
        .collect()
}

// --- aggregation -------------------------------------------------------------

/// A counted fact across sessions: main agent and workers apart, never summed
/// into a parent twice.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct FactCount {
    /// `main + workers`.
    pub total: usize,
    /// Events without an `agent_id`.
    pub main: usize,
    /// Events with an `agent_id` (subagents, teammates).
    pub workers: usize,
    /// References of the counted events (task level only).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub refs: Vec<String>,
}

impl FactCount {
    fn add(&mut self, facts: &[FactEvent]) {
        for f in facts {
            self.total += 1;
            if f.worker {
                self.workers += 1;
            } else {
                self.main += 1;
            }
            self.refs.extend(f.evidence_ref.clone());
        }
    }

    fn merge(&mut self, other: &FactCount) {
        self.total += other.total;
        self.main += other.main;
        self.workers += other.workers;
        self.refs.extend(other.refs.iter().cloned());
    }
}

/// Wait episodes of one kind, with known and unknown elapsed times apart.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct WaitSummary {
    /// Wait episodes (the denominator).
    pub episodes: usize,
    /// Episodes started by a worker's signal.
    pub worker_episodes: usize,
    /// Episodes followed by an activity change: elapsed time known.
    pub elapsed_known: usize,
    /// Episodes with nothing recorded after them: elapsed time unknown.
    pub elapsed_unknown: usize,
    /// Of the unknown ones, silent past the stale-wait threshold at digest
    /// time: labelled `stale_wait` (inferred).
    pub stale_wait_inferred: usize,
    /// Sum of known elapsed receive-time differences.
    pub known_elapsed_total_ms: i64,
    /// Largest known elapsed receive-time difference.
    pub known_elapsed_max_ms: Option<i64>,
    /// References of the signals that started each episode (task level only).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub refs: Vec<String>,
}

impl WaitSummary {
    fn add(&mut self, episode: &WaitEpisode, stale: bool) {
        self.episodes += 1;
        if episode.worker {
            self.worker_episodes += 1;
        }
        match episode.elapsed_ms() {
            Some(ms) => {
                self.elapsed_known += 1;
                self.known_elapsed_total_ms = self.known_elapsed_total_ms.saturating_add(ms);
                self.known_elapsed_max_ms = Some(self.known_elapsed_max_ms.unwrap_or(0).max(ms));
            }
            None => {
                self.elapsed_unknown += 1;
                if stale {
                    self.stale_wait_inferred += 1;
                }
            }
        }
        self.refs.extend(episode.start_ref.clone());
    }

    fn merge(&mut self, other: &WaitSummary) {
        self.episodes += other.episodes;
        self.worker_episodes += other.worker_episodes;
        self.elapsed_known += other.elapsed_known;
        self.elapsed_unknown += other.elapsed_unknown;
        self.stale_wait_inferred += other.stale_wait_inferred;
        self.known_elapsed_total_ms = self
            .known_elapsed_total_ms
            .saturating_add(other.known_elapsed_total_ms);
        self.known_elapsed_max_ms = match (self.known_elapsed_max_ms, other.known_elapsed_max_ms) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        self.refs.extend(other.refs.iter().cloned());
    }
}

/// `AskUserQuestion` calls with known and unknown receive-time gaps apart.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct QuestionSummary {
    /// Calls (the denominator).
    pub asked: usize,
    /// Calls made by a worker.
    pub worker_calls: usize,
    /// Calls with a paired result or failure: gap known.
    pub gap_known: usize,
    /// Calls with no paired result: gap unknown.
    pub gap_unknown: usize,
    /// Sum of known gaps.
    pub known_gap_total_ms: i64,
    /// Largest known gap.
    pub known_gap_max_ms: Option<i64>,
    /// References of the calls (task level only).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub refs: Vec<String>,
}

impl QuestionSummary {
    fn add(&mut self, question: &QuestionGap) {
        self.asked += 1;
        if question.worker {
            self.worker_calls += 1;
        }
        match question.gap_ms {
            Some(ms) => {
                self.gap_known += 1;
                self.known_gap_total_ms = self.known_gap_total_ms.saturating_add(ms);
                self.known_gap_max_ms = Some(self.known_gap_max_ms.unwrap_or(0).max(ms));
            }
            None => self.gap_unknown += 1,
        }
        self.refs.extend(question.call_ref.clone());
    }

    fn merge(&mut self, other: &QuestionSummary) {
        self.asked += other.asked;
        self.worker_calls += other.worker_calls;
        self.gap_known += other.gap_known;
        self.gap_unknown += other.gap_unknown;
        self.known_gap_total_ms = self
            .known_gap_total_ms
            .saturating_add(other.known_gap_total_ms);
        self.known_gap_max_ms = match (self.known_gap_max_ms, other.known_gap_max_ms) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        self.refs.extend(other.refs.iter().cloned());
    }
}

/// Intervention and wait facts summed over a group of sessions.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct InterventionSummary {
    /// Sessions summed (each counted once).
    pub sessions: usize,
    /// Root prompts after each session's first.
    pub prompts_after_first: FactCount,
    /// Interrupts.
    pub interrupts: FactCount,
    /// Permission requests (decisions are not recorded).
    pub permission_requests: FactCount,
    /// Automatic (auto-mode) denials; manual refusals are not recorded as such.
    pub automatic_denials: FactCount,
    /// `permission_prompt` notifications (never summed with requests).
    pub permission_prompt_notifications: FactCount,
    /// Input-waiting notifications.
    pub input_wait_notifications: FactCount,
    /// Permission wait episodes.
    pub permission_waits: WaitSummary,
    /// Input wait episodes.
    pub input_waits: WaitSummary,
    /// `AskUserQuestion` calls and receive-time gaps.
    pub questions: QuestionSummary,
}

impl InterventionSummary {
    /// Add one session. `now_ms` labels a trailing open wait `stale_wait` when
    /// nothing was heard for longer than [`liveness::DEFAULT_STALE_WAIT_MS`].
    pub fn add_session(&mut self, facts: &SessionInterventions, now_ms: i64) {
        self.sessions += 1;
        self.prompts_after_first.add(&facts.prompts_after_first);
        self.interrupts.add(&facts.interrupts);
        self.permission_requests.add(&facts.permission_requests);
        self.automatic_denials.add(&facts.automatic_denials);
        self.permission_prompt_notifications
            .add(&facts.permission_prompt_notifications);
        self.input_wait_notifications
            .add(&facts.input_wait_notifications);
        let stale = facts
            .last_hook_event_ms
            .is_some_and(|last| now_ms.saturating_sub(last) > liveness::DEFAULT_STALE_WAIT_MS);
        for episode in &facts.waits {
            let summary = if episode.kind == WAIT_PERMISSION {
                &mut self.permission_waits
            } else {
                &mut self.input_waits
            };
            summary.add(episode, stale);
        }
        for question in &facts.questions {
            self.questions.add(question);
        }
    }

    /// Add another summary (already counted sessions; never re-derived).
    pub fn merge(&mut self, other: &InterventionSummary) {
        self.sessions += other.sessions;
        self.prompts_after_first.merge(&other.prompts_after_first);
        self.interrupts.merge(&other.interrupts);
        self.permission_requests.merge(&other.permission_requests);
        self.automatic_denials.merge(&other.automatic_denials);
        self.permission_prompt_notifications
            .merge(&other.permission_prompt_notifications);
        self.input_wait_notifications
            .merge(&other.input_wait_notifications);
        self.permission_waits.merge(&other.permission_waits);
        self.input_waits.merge(&other.input_waits);
        self.questions.merge(&other.questions);
    }

    /// The same counts without references (for repository, agent and overall
    /// roll-ups: the references live on the tasks they were summed from).
    pub fn without_refs(&self) -> Self {
        let mut out = self.clone();
        for count in [
            &mut out.prompts_after_first,
            &mut out.interrupts,
            &mut out.permission_requests,
            &mut out.automatic_denials,
            &mut out.permission_prompt_notifications,
            &mut out.input_wait_notifications,
        ] {
            count.refs.clear();
        }
        out.permission_waits.refs.clear();
        out.input_waits.refs.clear();
        out.questions.refs.clear();
        out
    }
}

// --- rendering ---------------------------------------------------------------

fn worker_suffix(count: &FactCount) -> String {
    if count.workers > 0 {
        format!(" (main {}, workers {})", count.main, count.workers)
    } else {
        String::new()
    }
}

fn known_line(known: usize, total_ms: i64, max_ms: Option<i64>) -> String {
    if known == 0 {
        return "0 known".to_string();
    }
    format!(
        "{known} known (total {}, max {})",
        format_duration_ms(total_ms),
        format_duration_ms(max_ms.unwrap_or(0))
    )
}

fn wait_line(label: &str, w: &WaitSummary) -> String {
    let worker = if w.worker_episodes > 0 {
        format!(", {} started by workers", w.worker_episodes)
    } else {
        String::new()
    };
    format!(
        "{label} waits: {} episode(s){worker} — elapsed {}, {} unknown ({} labelled \
         stale_wait, inferred)",
        w.episodes,
        known_line(
            w.elapsed_known,
            w.known_elapsed_total_ms,
            w.known_elapsed_max_ms
        ),
        w.elapsed_unknown,
        w.stale_wait_inferred,
    )
}

/// Markdown bullet lines for one summary, facts only.
pub fn markdown_lines(s: &InterventionSummary) -> Vec<String> {
    let q = &s.questions;
    vec![
        format!(
            "Prompts after each session's first (UserPromptSubmit): {}",
            s.prompts_after_first.total
        ),
        format!(
            "Interrupts: {}{}",
            s.interrupts.total,
            worker_suffix(&s.interrupts)
        ),
        format!(
            "Permission requests: {}{}; automatic denials: {}",
            s.permission_requests.total,
            worker_suffix(&s.permission_requests),
            s.automatic_denials.total
        ),
        format!(
            "Wait notifications (not summed with requests): permission prompt {}, input {}",
            s.permission_prompt_notifications.total, s.input_wait_notifications.total
        ),
        wait_line("Permission", &s.permission_waits),
        wait_line("Input", &s.input_waits),
        format!(
            "Questions (AskUserQuestion): {} asked{} — call-to-result receive-time difference \
             {}, {} unknown",
            q.asked,
            if q.worker_calls > 0 {
                format!(" ({} by workers)", q.worker_calls)
            } else {
                String::new()
            },
            known_line(q.gap_known, q.known_gap_total_ms, q.known_gap_max_ms),
            q.gap_unknown
        ),
    ]
}

/// Milliseconds per minute, for stating the stale-wait threshold in minutes.
const MS_PER_MINUTE: i64 = 60_000;

/// The stale-wait threshold ([`liveness::DEFAULT_STALE_WAIT_MS`]) in whole
/// minutes, as stated in the scope lines and the docs.
pub fn stale_wait_minutes() -> i64 {
    liveness::DEFAULT_STALE_WAIT_MS / MS_PER_MINUTE
}

/// Scope lines explaining every number above, for the digest's Scope section.
/// The stale-wait threshold is derived from [`liveness::DEFAULT_STALE_WAIT_MS`].
pub fn scope_lines() -> Vec<String> {
    vec![
        "Intervention facts count recorded hook events. A prompt after a session's first is a \
         recorded `UserPromptSubmit`; whether a person or a script submitted it is not recorded."
            .to_string(),
        "Permission requests are not paired with decisions; automatic denials are Claude Code \
         auto-mode `PermissionDenied` hooks, and a manual refusal is not recorded as such. \
         Permission-prompt notifications can describe the same dialog as a request, so the two \
         are never added together."
            .to_string(),
        format!(
            "Wait and question times are receive-time differences between recorded hook events \
             (to the next event that changes activity, or to the paired result). They are not \
             how long a person took, and a person's presence is not observed. A wait or question \
             with nothing recorded after it has an unknown time; after {} minutes of silence a \
             trailing wait is labelled stale_wait (inferred).",
            stale_wait_minutes()
        ),
        "Worker (subagent) events are counted once, as workers, inside the session that recorded \
         them; no session's facts are added to another's."
            .to_string(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_witness_core::{Attribution, CONFIDENCE_CERTAIN};
    use serde_json::json;

    fn ev(ts: i64, kind: EventKind, payload: Value, raw: &str) -> AgentEvent {
        let mut event = AgentEvent::new(
            ts,
            "s1",
            Source::Hooks,
            kind,
            Attribution::Direct,
            CONFIDENCE_CERTAIN,
            payload,
        );
        event.raw_event_ref = Some(raw.to_string());
        event
    }

    #[test]
    fn prompts_after_the_first_skip_the_first_and_worker_prompts() {
        let events = [
            ev(1, EventKind::Prompt, json!({}), "raw-0"),
            ev(2, EventKind::Prompt, json!({"agent_id": "a"}), "raw-1"),
            ev(3, EventKind::Prompt, json!({}), "raw-2"),
        ];

        let facts = session_interventions(&events);

        assert_eq!(facts.prompts, 2);
        assert_eq!(facts.prompts_after_first.len(), 1);
        assert_eq!(
            facts.prompts_after_first[0].evidence_ref.as_deref(),
            Some("aw:v1:s1#raw-2")
        );
    }

    #[test]
    fn interrupts_come_from_interrupt_hooks_and_flagged_failures_only() {
        let events = [
            ev(1, EventKind::Interrupt, json!({}), "raw-0"),
            ev(
                2,
                EventKind::ToolFailure,
                json!({"is_interrupt": true, "agent_id": "w"}),
                "raw-1",
            ),
            ev(
                3,
                EventKind::ToolFailure,
                json!({"is_interrupt": false}),
                "raw-2",
            ),
            ev(
                4,
                EventKind::ToolFailure,
                json!({"error": "interrupt"}),
                "raw-3",
            ),
        ];

        let mut summary = InterventionSummary::default();
        summary.add_session(&session_interventions(&events), 10);

        assert_eq!(summary.interrupts.total, 2);
        assert_eq!(summary.interrupts.main, 1);
        assert_eq!(summary.interrupts.workers, 1);
    }

    #[test]
    fn a_wait_ends_at_the_next_activity_change_and_repeats_extend_it() {
        let events = [
            ev(1_000, EventKind::PermissionRequest, json!({}), "raw-0"),
            ev(
                2_000,
                EventKind::Notification,
                json!({"notification_type": "permission_prompt"}),
                "raw-1",
            ),
            ev(
                9_000,
                EventKind::ToolCall,
                json!({"tool_name": "Bash"}),
                "raw-2",
            ),
        ];

        let facts = session_interventions(&events);

        assert_eq!(facts.waits.len(), 1);
        let wait = &facts.waits[0];
        assert_eq!(wait.signals, 2);
        assert_eq!(wait.elapsed_ms(), Some(8_000));
        assert_eq!(wait.end_ref.as_deref(), Some("aw:v1:s1#raw-2"));
        assert_eq!(facts.permission_requests.len(), 1);
        assert_eq!(facts.permission_prompt_notifications.len(), 1);
    }

    #[test]
    fn a_trailing_wait_is_unknown_and_stale_only_past_the_threshold() {
        let events = [ev(
            1_000,
            EventKind::Notification,
            json!({"notification_type": "idle_prompt"}),
            "raw-0",
        )];
        let facts = session_interventions(&events);

        let mut fresh = InterventionSummary::default();
        fresh.add_session(&facts, 1_000 + liveness::DEFAULT_STALE_WAIT_MS);
        let mut stale = InterventionSummary::default();
        stale.add_session(&facts, 1_001 + liveness::DEFAULT_STALE_WAIT_MS);

        assert_eq!(fresh.input_waits.elapsed_unknown, 1);
        assert_eq!(fresh.input_waits.stale_wait_inferred, 0);
        assert_eq!(stale.input_waits.stale_wait_inferred, 1);
        assert_eq!(stale.input_waits.known_elapsed_max_ms, None);
    }

    #[test]
    fn question_gaps_are_receive_time_differences_or_unknown() {
        let call = |ts, id: &str, raw: &str| {
            ev(
                ts,
                EventKind::ToolCall,
                json!({"tool_name": "AskUserQuestion", "tool_use_id": id}),
                raw,
            )
        };
        let events = [
            call(1_000, "q1", "raw-0"),
            ev(
                4_500,
                EventKind::ToolResult,
                json!({"tool_name": "AskUserQuestion", "tool_use_id": "q1"}),
                "raw-1",
            ),
            call(5_000, "q2", "raw-2"),
        ];

        let facts = session_interventions(&events);
        let mut summary = InterventionSummary::default();
        summary.add_session(&facts, 6_000);

        assert_eq!(facts.questions[0].gap_ms, Some(3_500));
        assert_eq!(
            facts.questions[0].result_ref.as_deref(),
            Some("aw:v1:s1#raw-1")
        );
        assert_eq!(facts.questions[1].gap_ms, None);
        assert_eq!(facts.questions[1].status, "no-result");
        assert_eq!(summary.questions.asked, 2);
        assert_eq!(summary.questions.gap_known, 1);
        assert_eq!(summary.questions.gap_unknown, 1);
    }

    #[test]
    fn roll_ups_without_refs_keep_counts_and_drop_references() {
        let events = [ev(1, EventKind::PermissionDenied, json!({}), "raw-0")];
        let mut summary = InterventionSummary::default();
        summary.add_session(&session_interventions(&events), 2);

        let rolled = summary.without_refs();

        assert_eq!(summary.automatic_denials.refs, ["aw:v1:s1#raw-0"]);
        assert_eq!(rolled.automatic_denials.total, 1);
        assert!(rolled.automatic_denials.refs.is_empty());
    }
}

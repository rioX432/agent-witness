//! `agent-witness export --format otlp-json` (issue #101): one recorded
//! session as an OpenTelemetry traces document, written as one line of the
//! OTLP file-exporter format (OTLP/JSON `TracesData`).
//!
//! This is a bounded interoperability spike, not a telemetry pipeline:
//!
//! - Offline only. The document goes to stdout; nothing is sent anywhere.
//! - Nothing is invented. Spans are built only from recorded hook events: one
//!   session span, one `execute_tool` span per tool call (paired by
//!   `tool_use_id` through [`crate::timeline`], the same pairing the report
//!   uses), and one `invoke_agent` span per recorded `SubagentStart`. No model
//!   or LLM spans, no token counts, no durations that were not recorded.
//! - Times are hook receive times (when the recorder got the event), not tool
//!   or model execution times. A span whose end was never observed ends at its
//!   start and says so (`aw.span.end_observed = false`).
//! - Outcomes are never upgraded. A failure the hook reported is `ERROR`; every
//!   other span stays `UNSET`, and an unobserved result is `aw.outcome =
//!   "unknown"`.
//! - Nesting only where it was recorded: a tool call is a child of a subagent
//!   span only when its own hook carried that worker's `agent_id`. The link
//!   between a parent's `Agent` tool call and the worker it started is not in
//!   the hook stream, so it is not drawn.
//! - Privacy: by default every payload is first reduced to the `minimal-v1`
//!   allowlist (the same as the default `export`), and the span mapping then
//!   reads only a fixed set of ids and names from it — no prompts, tool input,
//!   file paths, cwd, command text, tool output, error text or final messages.
//!   `full` (an explicit flag) adds the opt-in content attributes.
//!
//! Trace and span ids are derived deterministically from the session id and a
//! per-span key (FNV-1a, see [`trace_id`] and [`span_id`]): a tool span is
//! keyed by its `tool_use_id`, any other span by its starting
//! `raw_event_ref`. Re-exporting a session yields the same ids and a consumer
//! can drop duplicates by `(traceId, spanId)`. Hook delivery is at-least-once,
//! so a re-delivered tool hook is folded into the span of its `tool_use_id`
//! and cited there (`aw.duplicate_refs`) instead of drawing a second span.
//!
//! A span never ends before it starts: an end event received earlier than its
//! start is clamped to the start and flagged `aw.span.time_order_anomaly`.
//!
//! The mapping, the pinned specification versions and what is lost relative to
//! the canonical record are documented in `docs/interop/otel-mapping.md`; the
//! import/export decision is ADR-0011. This module is pure apart from
//! [`build_otlp_export`], which reads the store.

use std::collections::{HashMap, HashSet, VecDeque};

use agent_witness_core::capture::{self, CAPTURE_MINIMAL_V1};
use agent_witness_core::{
    session_agent, AgentBasis, AgentEvent, Attribution, EventKind, SessionRead, SessionStore,
    Source,
};
use anyhow::Result;
use serde::Serialize;
use serde_json::Value;

use crate::citations;
use crate::timeline::{build_timeline, TimelineEntry, ToolStatus};

/// Version of the agent-witness → OTLP mapping (span shapes and `aw.*`
/// attribute names). Changing either requires a new version.
pub const OTLP_MAPPING_VERSION: &str = "aw-otlp-v1";
/// `service.name` of every exported resource: the recorder produced these
/// spans from its records; the agent itself emitted none of them.
pub const SERVICE_NAME: &str = "agent-witness";
/// Instrumentation scope name.
const SCOPE_NAME: &str = "agent-witness";
/// OTLP `SpanKind.SPAN_KIND_INTERNAL` (enums are integers in OTLP/JSON).
const SPAN_KIND_INTERNAL: u8 = 1;
/// OTLP `Status.STATUS_CODE_UNSET`.
const STATUS_UNSET: u8 = 0;
/// OTLP `Status.STATUS_CODE_ERROR`.
const STATUS_ERROR: u8 = 2;
const NANOS_PER_MILLI: u64 = 1_000_000;
/// `error.type` when the failure carried no error code (GenAI execute_tool).
const ERROR_TYPE_OTHER: &str = "_OTHER";
const OP_EXECUTE_TOOL: &str = "execute_tool";
const OP_INVOKE_AGENT: &str = "invoke_agent";
const SESSION_SPAN_NAME: &str = "aw.session";
/// `aw.outcome` when no result was observed (the report's `no-result`).
pub const OUTCOME_UNKNOWN: &str = "unknown";
/// `aw.outcome` of a subagent whose `SubagentStop` was recorded. A stop says
/// the worker finished responding, not that it succeeded.
const OUTCOME_STOPPED: &str = "stopped";
/// What the export leaves out beyond the allowlist, stated in the document.
const SCOPE_NOTE: &str = "Spans are built from recorded hook events only: no model spans, \
     token counts or unrecorded durations. Times are hook receive times. Default exports also \
     leave out file paths, cwd and transcript locations that minimal-v1 keeps. See \
     docs/interop/otel-mapping.md.";
/// `aw.content` values.
const CONTENT_MINIMIZED: &str = "minimized";
const CONTENT_FULL: &str = "full";
/// Separates the parts hashed into an id (ASCII unit separator; never part of
/// a session id or a `raw_event_ref`).
const ID_SEPARATOR: &str = "\u{1f}";
const SPAN_KEY_SESSION: &str = "session";
const SPAN_KEY_REF_PREFIX: &str = "ref:";
const SPAN_KEY_TOOL_PREFIX: &str = "tool:";
const SPAN_KEY_FALLBACK_PREFIX: &str = "seq:";
/// `aw.span.id_basis` values: what the span key was derived from.
const ID_BASIS_TOOL_USE_ID: &str = "tool_use_id";
const ID_BASIS_RAW_REF: &str = "raw_event_ref";
const ID_BASIS_POSITION: &str = "position";
/// Default export: an omitted member of a payload object (`tool_input.<key>`)
/// is named by its parent and this wildcard only, because the member name is
/// payload data (an MCP tool's argument names are arbitrary).
const OMITTED_MEMBER_WILDCARD: &str = ".*";

// FNV-1a parameters (http://www.isthe.com/chongo/tech/comp/fnv/).
const FNV64_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV64_PRIME: u64 = 0x0000_0100_0000_01b3;
const FNV128_OFFSET_BASIS: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
const FNV128_PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013b;

// Payload fields read by the mapping (all inside the minimal-v1 allowlist).
const FIELD_TOOL_NAME: &str = "tool_name";
const FIELD_TOOL_USE_ID: &str = "tool_use_id";
const FIELD_AGENT_ID: &str = "agent_id";
const FIELD_AGENT_TYPE: &str = "agent_type";
const FIELD_HOOK_EVENT_NAME: &str = "hook_event_name";
const FIELD_NOTIFICATION_TYPE: &str = "notification_type";
const FIELD_SOURCE: &str = "source";
const FIELD_REASON: &str = "reason";
// Content fields read only for a `full` export.
const FIELD_TOOL_INPUT: &str = "tool_input";
const FIELD_TOOL_RESPONSE: &str = "tool_response";
const FIELD_ERROR: &str = "error";

/// OTLP/JSON `TracesData`: the top-level object of one file-exporter line.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TracesData {
    pub resource_spans: Vec<ResourceSpans>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceSpans {
    pub resource: Resource,
    pub scope_spans: Vec<ScopeSpans>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Resource {
    pub attributes: Vec<KeyValue>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ScopeSpans {
    pub scope: Scope,
    pub spans: Vec<Span>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Scope {
    pub name: &'static str,
}

/// One OTLP span. Ids are lowercase hex; times are decimal-string nanoseconds.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Span {
    pub trace_id: String,
    pub span_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_span_id: Option<String>,
    pub name: String,
    pub kind: u8,
    pub start_time_unix_nano: String,
    pub end_time_unix_nano: String,
    pub attributes: Vec<KeyValue>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<SpanEvent>,
    pub status: Status,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SpanEvent {
    pub time_unix_nano: String,
    pub name: String,
    pub attributes: Vec<KeyValue>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Status {
    pub code: u8,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct KeyValue {
    pub key: String,
    pub value: AnyValue,
}

/// OTLP `AnyValue` (int64 is a decimal string in OTLP/JSON).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum AnyValue {
    StringValue(String),
    BoolValue(bool),
    IntValue(String),
    DoubleValue(f64),
    ArrayValue(ArrayValue),
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ArrayValue {
    pub values: Vec<AnyValue>,
}

/// Attribute list builder.
#[derive(Debug, Default)]
struct Attrs(Vec<KeyValue>);

impl Attrs {
    fn put(&mut self, key: &str, value: AnyValue) {
        self.0.push(KeyValue {
            key: key.to_string(),
            value,
        });
    }
    fn str(&mut self, key: &str, value: impl Into<String>) {
        self.put(key, AnyValue::StringValue(value.into()));
    }
    fn opt_str(&mut self, key: &str, value: Option<&str>) {
        if let Some(value) = value {
            self.str(key, value);
        }
    }
    fn bool(&mut self, key: &str, value: bool) {
        self.put(key, AnyValue::BoolValue(value));
    }
    fn int(&mut self, key: &str, value: i64) {
        self.put(key, AnyValue::IntValue(value.to_string()));
    }
    fn strs(&mut self, key: &str, values: &[String]) {
        if values.is_empty() {
            return;
        }
        let values = values
            .iter()
            .map(|v| AnyValue::StringValue(v.clone()))
            .collect();
        self.put(key, AnyValue::ArrayValue(ArrayValue { values }));
    }
}

/// Deterministic 128-bit trace id for a session: FNV-1a-128 over
/// `aw-otlp-v1 ␟ trace ␟ <session id>`, as 32 lowercase hex digits.
pub fn trace_id(session_id: &str) -> String {
    let input = [OTLP_MAPPING_VERSION, "trace", session_id].join(ID_SEPARATOR);
    format!("{:032x}", non_zero_u128(fnv1a128(input.as_bytes())))
}

/// Deterministic 64-bit span id: FNV-1a-64 over
/// `aw-otlp-v1 ␟ span ␟ <session id> ␟ <span key>`, as 16 lowercase hex
/// digits. The key is `session` for the session span, `tool:<tool_use_id>`
/// for a tool span whose events carry one ([`tool_span_key`]), and
/// `ref:<raw_event_ref>` of the span's first recorded event otherwise.
pub fn span_id(session_id: &str, span_key: &str) -> String {
    let input = [OTLP_MAPPING_VERSION, "span", session_id, span_key].join(ID_SEPARATOR);
    format!("{:016x}", non_zero_u64(fnv1a64(input.as_bytes())))
}

/// The span key for a span that starts at `event`, or `None` when the event
/// has no `raw_event_ref` (then a positional fallback key is used).
pub fn span_key_for(event: &AgentEvent) -> Option<String> {
    event
        .raw_event_ref
        .as_deref()
        .map(|r| format!("{SPAN_KEY_REF_PREFIX}{r}"))
}

/// The span key of a tool call with this `tool_use_id`: every recorded event of
/// the call (and every re-delivery of one) maps to the same span.
pub fn tool_span_key(tool_use_id: &str) -> String {
    format!("{SPAN_KEY_TOOL_PREFIX}{tool_use_id}")
}

/// A span's end, never before its start: `(end, true)` when the recorded end
/// preceded the start and was clamped to it.
fn clamp_end(start_ms: i64, end_ms: i64) -> (i64, bool) {
    if end_ms < start_ms {
        (start_ms, true)
    } else {
        (end_ms, false)
    }
}

/// Collapse payload-derived member names in an omitted-field list
/// (`tool_input.<key>` → `tool_input.*`), keeping top-level field names.
fn collapse_omitted(fields: Vec<String>) -> Vec<String> {
    let mut collapsed: Vec<String> = fields
        .into_iter()
        .map(|field| match field.split_once('.') {
            Some((parent, _)) => format!("{parent}{OMITTED_MEMBER_WILDCARD}"),
            None => field,
        })
        .collect();
    collapsed.sort();
    collapsed.dedup();
    collapsed
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    bytes.iter().fold(FNV64_OFFSET_BASIS, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(FNV64_PRIME)
    })
}

fn fnv1a128(bytes: &[u8]) -> u128 {
    bytes.iter().fold(FNV128_OFFSET_BASIS, |hash, byte| {
        (hash ^ u128::from(*byte)).wrapping_mul(FNV128_PRIME)
    })
}

/// An all-zero id is invalid in OTLP; map it to 1 (never expected in practice).
fn non_zero_u64(value: u64) -> u64 {
    value.max(1)
}

fn non_zero_u128(value: u128) -> u128 {
    value.max(1)
}

/// Epoch milliseconds → OTLP decimal-string nanoseconds (negative → 0).
fn nanos(ts_ms: i64) -> String {
    u64::try_from(ts_ms)
        .unwrap_or(0)
        .saturating_mul(NANOS_PER_MILLI)
        .to_string()
}

fn str_field<'e>(event: &'e AgentEvent, key: &str) -> Option<&'e str> {
    event.payload.get(key).and_then(Value::as_str)
}

fn attribution_label(attribution: Attribution) -> &'static str {
    match attribution {
        Attribution::Direct => "direct",
        Attribution::Observed => "observed",
        Attribution::Inferred => "inferred",
    }
}

fn source_label(source: Source) -> &'static str {
    match source {
        Source::Hooks => "hooks",
        Source::Transcript => "transcript",
    }
}

fn kind_label(kind: EventKind) -> String {
    serde_json::to_value(kind)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

fn outcome_label(status: ToolStatus) -> &'static str {
    match status {
        ToolStatus::NoResult => OUTCOME_UNKNOWN,
        other => other.json_label(),
    }
}

/// Compact JSON of a payload value, for `full` content attributes.
fn json_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// Read a session from `store` and build its traces document. `full` must come
/// from an explicit flag.
pub fn build_otlp_export(store: &SessionStore, session_id: &str, full: bool) -> Result<TracesData> {
    let read = store.read(session_id)?;
    Ok(build_traces(session_id, &read, full))
}

/// Build the traces document for one session read. Unless `full`, every event
/// is reduced to the `minimal-v1` allowlist before any field is read.
pub fn build_traces(session_id: &str, read: &SessionRead, full: bool) -> TracesData {
    let events: Vec<AgentEvent> = if full {
        read.events.clone()
    } else {
        read.events
            .iter()
            .cloned()
            .map(|mut event| {
                capture::minimize_event(&mut event, CAPTURE_MINIMAL_V1);
                event
            })
            .collect()
    };
    let mut builder = Builder::new(session_id, full);
    for entry in build_timeline(&events) {
        builder.add(entry);
    }
    let spans = builder.finish(&events);
    TracesData {
        resource_spans: vec![ResourceSpans {
            resource: Resource {
                attributes: resource_attributes(session_id, &events, read.skipped_lines, full),
            },
            scope_spans: vec![ScopeSpans {
                scope: Scope { name: SCOPE_NAME },
                spans,
            }],
        }],
    }
}

fn resource_attributes(
    session_id: &str,
    events: &[AgentEvent],
    skipped: usize,
    full: bool,
) -> Vec<KeyValue> {
    let mut attrs = Attrs::default();
    attrs.str("service.name", SERVICE_NAME);
    attrs.str("aw.otlp.mapping", OTLP_MAPPING_VERSION);
    attrs.str(
        "aw.content",
        if full {
            CONTENT_FULL
        } else {
            CONTENT_MINIMIZED
        },
    );
    if !full {
        attrs.str("aw.allowlist", CAPTURE_MINIMAL_V1);
    }
    attrs.str("aw.time.basis", "hook_receive_time");
    attrs.str("aw.otlp.scope_note", SCOPE_NOTE);
    attrs.str("aw.session.id", session_id);
    attrs.opt_str(
        "aw.session.ref",
        citations::session_ref(session_id).as_deref(),
    );
    if let Some(agent) = session_agent(events) {
        attrs.str("aw.agent.name", agent.name.label());
        attrs.str(
            "aw.agent.basis",
            match agent.basis {
                AgentBasis::Configured => "configured",
                AgentBasis::Inferred => "inferred",
            },
        );
    }
    attrs.int(
        "aw.session.skipped_lines",
        i64::try_from(skipped).unwrap_or(i64::MAX),
    );
    attrs.0
}

/// Accumulates spans while walking the timeline in file order.
struct Builder<'a> {
    session_id: &'a str,
    full: bool,
    trace_id: String,
    session_span_id: String,
    spans: Vec<Span>,
    session_events: Vec<SpanEvent>,
    /// Latest subagent span per `agent_id`, for parenting later worker events.
    current_agent: HashMap<String, usize>,
    /// Subagent spans per `agent_id` still waiting for a `SubagentStop`.
    open_agents: HashMap<String, VecDeque<usize>>,
    /// Start time (ms) of each span in `spans`, for clamping a later end.
    starts: Vec<i64>,
    /// Tool span per `tool_use_id`: later events of the same call (a
    /// re-delivered hook) fold into it, and a `PermissionDenied` attaches to it.
    tool_spans: HashMap<String, usize>,
    /// `raw_event_ref`s already cited by each tool span.
    tool_refs: HashMap<usize, HashSet<String>>,
    /// Folded duplicate events per tool span.
    duplicate_counts: HashMap<usize, i64>,
    /// Counter for events without a `raw_event_ref`.
    fallback_seq: usize,
}

impl<'a> Builder<'a> {
    fn new(session_id: &'a str, full: bool) -> Self {
        Self {
            session_id,
            full,
            trace_id: trace_id(session_id),
            session_span_id: span_id(session_id, SPAN_KEY_SESSION),
            spans: Vec::new(),
            session_events: Vec::new(),
            current_agent: HashMap::new(),
            open_agents: HashMap::new(),
            starts: Vec::new(),
            tool_spans: HashMap::new(),
            tool_refs: HashMap::new(),
            duplicate_counts: HashMap::new(),
            fallback_seq: 0,
        }
    }

    fn add(&mut self, entry: TimelineEntry) {
        match entry.call.kind {
            EventKind::ToolCall | EventKind::ToolResult | EventKind::ToolFailure => {
                self.tool_span(&entry);
            }
            EventKind::SubagentStart => self.open_agent(&entry.call),
            EventKind::SubagentStop => self.close_agent(&entry.call),
            EventKind::PermissionDenied => self.permission_denied(&entry.call),
            _ => self.route_event(&entry.call),
        }
    }

    /// Span key and its basis: the event's `raw_event_ref`, else its position.
    fn key(&mut self, event: &AgentEvent) -> (String, &'static str) {
        match span_key_for(event) {
            Some(key) => (key, ID_BASIS_RAW_REF),
            None => {
                self.fallback_seq += 1;
                (
                    format!("{SPAN_KEY_FALLBACK_PREFIX}{}", self.fallback_seq),
                    ID_BASIS_POSITION,
                )
            }
        }
    }

    /// Tool span key: the call's `tool_use_id` when recorded, else [`Self::key`].
    fn tool_key(&mut self, event: &AgentEvent) -> (String, &'static str) {
        match str_field(event, FIELD_TOOL_USE_ID) {
            Some(id) => (tool_span_key(id), ID_BASIS_TOOL_USE_ID),
            None => self.key(event),
        }
    }

    /// Evidence attributes of one event: citation, raw ref, attribution,
    /// confidence, source and capture marker. `suffix` is `""` for a span's
    /// first event and `".end"` for the event that closed it.
    fn evidence(&self, attrs: &mut Attrs, event: &AgentEvent, suffix: &str) {
        let ref_text = event.raw_event_ref.as_deref();
        attrs.opt_str(
            &format!("aw.evidence_ref{suffix}"),
            citations::event_ref(self.session_id, ref_text).as_deref(),
        );
        attrs.opt_str(&format!("aw.raw_event_ref{suffix}"), ref_text);
        attrs.str(
            &format!("aw.attribution{suffix}"),
            attribution_label(event.attribution),
        );
        attrs.put(
            &format!("aw.confidence{suffix}"),
            AnyValue::DoubleValue(event.confidence),
        );
        attrs.str(&format!("aw.source{suffix}"), source_label(event.source));
        attrs.opt_str(
            &format!("aw.capture.profile{suffix}"),
            capture::capture_profile_marker(&event.payload),
        );
        let omitted = capture::omitted_fields(&event.payload);
        let omitted = if self.full {
            omitted
        } else {
            collapse_omitted(omitted)
        };
        attrs.strs(&format!("aw.capture.omitted{suffix}"), &omitted);
    }

    /// Parent span for an event: the current subagent span of the `agent_id`
    /// its own hook carried, else the session span.
    fn parent_of(&self, event: &AgentEvent) -> (String, &'static str) {
        str_field(event, FIELD_AGENT_ID)
            .and_then(|id| self.current_agent.get(id))
            .map(|&idx| (self.spans[idx].span_id.clone(), "recorded_agent_id"))
            .unwrap_or_else(|| (self.session_span_id.clone(), "session_id"))
    }

    fn tool_span(&mut self, entry: &TimelineEntry) {
        let call = &entry.call;
        let existing =
            str_field(call, FIELD_TOOL_USE_ID).and_then(|id| self.tool_spans.get(id).copied());
        if let Some(idx) = existing {
            self.fold_duplicate(idx, entry);
            return;
        }
        let orphan_result = call.kind != EventKind::ToolCall;
        let end_event = entry.result.as_ref();
        let status = entry.tool_status.unwrap_or(ToolStatus::NoResult);
        let (key, id_basis) = self.tool_key(call);
        let (parent, parent_basis) = self.parent_of(call);
        let tool_name = str_field(call, FIELD_TOOL_NAME);

        let mut attrs = Attrs::default();
        attrs.str("gen_ai.operation.name", OP_EXECUTE_TOOL);
        attrs.opt_str("gen_ai.tool.name", tool_name);
        attrs.opt_str("gen_ai.tool.call.id", str_field(call, FIELD_TOOL_USE_ID));
        attrs.str("gen_ai.conversation.id", self.session_id);
        attrs.opt_str("gen_ai.agent.name", str_field(call, FIELD_AGENT_TYPE));
        attrs.str("aw.span.type", "tool");
        attrs.opt_str("aw.agent.id", str_field(call, FIELD_AGENT_ID));
        attrs.str("aw.outcome", outcome_label(status));
        attrs.str("aw.parent.basis", parent_basis);
        attrs.bool("aw.span.start_observed", !orphan_result);
        attrs.bool("aw.span.end_observed", orphan_result || end_event.is_some());
        attrs.str("aw.span.id_basis", id_basis);
        if let Some(ms) = entry.duration_ms {
            attrs.int("aw.tool.reported_duration_ms", ms);
        }
        let error = matches!(status, ToolStatus::Failed | ToolStatus::Interrupted);
        if error {
            attrs.str("error.type", ERROR_TYPE_OTHER);
        }
        self.evidence(&mut attrs, call, "");
        if let Some(end) = end_event {
            self.evidence(&mut attrs, end, ".end");
        }
        if self.full {
            full_tool_content(&mut attrs, call, end_event);
        }

        let name = match tool_name {
            Some(tool) => format!("{OP_EXECUTE_TOOL} {tool}"),
            None => OP_EXECUTE_TOOL.to_string(),
        };
        let (end_ts, clamped) = clamp_end(call.ts, end_event.map_or(call.ts, |e| e.ts));
        if clamped {
            attrs.bool("aw.span.time_order_anomaly", true);
        }
        let span = self.span(key, Some(parent), name, (call.ts, end_ts), attrs, error);
        let cited = std::iter::once(call)
            .chain(end_event)
            .filter_map(|e| e.raw_event_ref.clone())
            .collect();
        self.tool_refs.insert(span, cited);
        if let Some(id) = str_field(call, FIELD_TOOL_USE_ID) {
            self.tool_spans.insert(id.to_string(), span);
        }
    }

    /// Fold a later timeline entry that shares an existing tool span's
    /// `tool_use_id` (a re-delivered hook, or a call recorded after its result)
    /// into that span. Each of its events not yet cited is listed in
    /// `aw.duplicate_refs` / `aw.duplicate_evidence_refs` and counted in
    /// `aw.duplicate_count`, so every event is cited exactly once and one call
    /// never becomes two spans. Folded events change neither the span's times
    /// nor its outcome; their content is in the canonical record.
    fn fold_duplicate(&mut self, idx: usize, entry: &TimelineEntry) {
        let cited = self.tool_refs.entry(idx).or_default();
        let mut raw_refs = Vec::new();
        let mut evidence_refs = Vec::new();
        let mut folded = 0_i64;
        // A paired result is always the first result of this `tool_use_id`,
        // which the span already cites; only an uncited ref is new.
        // An event without a ref cannot be told apart, so only the entry's own
        // call is counted then.
        let events = std::iter::once((&entry.call, true))
            .chain(entry.result.as_ref().map(|result| (result, false)));
        for (event, is_call) in events {
            match event.raw_event_ref.as_deref() {
                Some(raw) if cited.insert(raw.to_string()) => {
                    raw_refs.push(raw.to_string());
                    evidence_refs.extend(citations::event_ref(self.session_id, Some(raw)));
                    folded += 1;
                }
                Some(_) => {}
                None if is_call => folded += 1,
                None => {}
            }
        }
        if folded == 0 {
            return;
        }
        let count = self.duplicate_counts.entry(idx).or_default();
        *count += folded;
        let count = *count;
        let span = &mut self.spans[idx];
        append_strs(span, "aw.duplicate_refs", raw_refs);
        append_strs(span, "aw.duplicate_evidence_refs", evidence_refs);
        upsert_attr(
            span,
            "aw.duplicate_count",
            AnyValue::IntValue(count.to_string()),
        );
    }

    fn open_agent(&mut self, start: &AgentEvent) {
        let agent_id = str_field(start, FIELD_AGENT_ID).map(str::to_owned);
        let agent_type = str_field(start, FIELD_AGENT_TYPE);
        let (key, id_basis) = self.key(start);
        let mut attrs = Attrs::default();
        attrs.str("gen_ai.operation.name", OP_INVOKE_AGENT);
        attrs.opt_str("gen_ai.agent.name", agent_type);
        attrs.str("gen_ai.conversation.id", self.session_id);
        attrs.str("aw.span.type", "subagent");
        attrs.opt_str("aw.agent.id", agent_id.as_deref());
        attrs.str("aw.outcome", OUTCOME_UNKNOWN);
        attrs.str("aw.parent.basis", "session_id");
        attrs.bool("aw.span.start_observed", true);
        attrs.bool("aw.span.end_observed", false);
        attrs.str("aw.span.id_basis", id_basis);
        self.evidence(&mut attrs, start, "");
        if self.full {
            attrs.str("aw.payload", json_text(&start.payload));
        }
        let name = match agent_type {
            Some(kind) => format!("{OP_INVOKE_AGENT} {kind}"),
            None => OP_INVOKE_AGENT.to_string(),
        };
        let parent = Some(self.session_span_id.clone());
        let idx = self.span(key, parent, name, (start.ts, start.ts), attrs, false);
        if let Some(id) = agent_id {
            self.current_agent.insert(id.clone(), idx);
            self.open_agents.entry(id).or_default().push_back(idx);
        }
    }

    /// Close the oldest open span of the stop's `agent_id`; a stop with no open
    /// span stays a plain event (its start was not recorded).
    fn close_agent(&mut self, stop: &AgentEvent) {
        let open = str_field(stop, FIELD_AGENT_ID)
            .and_then(|id| self.open_agents.get_mut(id))
            .and_then(VecDeque::pop_front);
        let Some(idx) = open else {
            self.route_event(stop);
            return;
        };
        let mut attrs = Attrs::default();
        self.evidence(&mut attrs, stop, ".end");
        if self.full {
            attrs.str("aw.payload.end", json_text(&stop.payload));
        }
        let (end_ts, clamped) = clamp_end(self.starts[idx], stop.ts);
        if clamped {
            attrs.bool("aw.span.time_order_anomaly", true);
        }
        let span = &mut self.spans[idx];
        span.end_time_unix_nano = nanos(end_ts);
        set_attr(
            span,
            "aw.outcome",
            AnyValue::StringValue(OUTCOME_STOPPED.into()),
        );
        set_attr(span, "aw.span.end_observed", AnyValue::BoolValue(true));
        span.attributes.extend(attrs.0);
    }

    /// A denial naming a recorded tool call becomes an event on that call's span.
    fn permission_denied(&mut self, event: &AgentEvent) {
        let target = str_field(event, FIELD_TOOL_USE_ID).and_then(|id| self.tool_spans.get(id));
        match target.copied() {
            Some(idx) => {
                let span_event = self.span_event(event);
                self.spans[idx].events.push(span_event);
            }
            None => self.route_event(event),
        }
    }

    /// A non-span event goes to its recorded worker's span, else the session.
    fn route_event(&mut self, event: &AgentEvent) {
        let span_event = self.span_event(event);
        let target = str_field(event, FIELD_AGENT_ID)
            .and_then(|id| self.current_agent.get(id))
            .copied();
        match target {
            Some(idx) => self.spans[idx].events.push(span_event),
            None => self.session_events.push(span_event),
        }
    }

    fn span_event(&self, event: &AgentEvent) -> SpanEvent {
        let mut attrs = Attrs::default();
        self.evidence(&mut attrs, event, "");
        attrs.opt_str(
            "aw.hook_event_name",
            str_field(event, FIELD_HOOK_EVENT_NAME),
        );
        attrs.opt_str("aw.agent.id", str_field(event, FIELD_AGENT_ID));
        attrs.opt_str("gen_ai.tool.call.id", str_field(event, FIELD_TOOL_USE_ID));
        attrs.opt_str("gen_ai.tool.name", str_field(event, FIELD_TOOL_NAME));
        match event.kind {
            EventKind::Notification => attrs.opt_str(
                "aw.notification_type",
                str_field(event, FIELD_NOTIFICATION_TYPE),
            ),
            EventKind::SessionStart => {
                attrs.opt_str("aw.session_start.source", str_field(event, FIELD_SOURCE));
            }
            EventKind::SessionEnd => {
                attrs.opt_str("aw.session_end.reason", str_field(event, FIELD_REASON));
            }
            _ => {}
        }
        if self.full {
            attrs.str("aw.payload", json_text(&event.payload));
        }
        SpanEvent {
            time_unix_nano: nanos(event.ts),
            name: format!("aw.{}", kind_label(event.kind)),
            attributes: attrs.0,
        }
    }

    fn span(
        &mut self,
        key: String,
        parent: Option<String>,
        name: String,
        (start_ms, end_ms): (i64, i64),
        attrs: Attrs,
        error: bool,
    ) -> usize {
        self.starts.push(start_ms);
        self.spans.push(Span {
            trace_id: self.trace_id.clone(),
            span_id: span_id(self.session_id, &key),
            parent_span_id: parent,
            name,
            kind: SPAN_KIND_INTERNAL,
            start_time_unix_nano: nanos(start_ms),
            end_time_unix_nano: nanos(end_ms),
            attributes: attrs.0,
            events: Vec::new(),
            status: Status {
                code: if error { STATUS_ERROR } else { STATUS_UNSET },
            },
        });
        self.spans.len() - 1
    }

    /// The session span first, then every other span in creation order.
    fn finish(self, events: &[AgentEvent]) -> Vec<Span> {
        let start = events.iter().map(|e| e.ts).min().unwrap_or(0);
        let end = events.iter().map(|e| e.ts).max().unwrap_or(start);
        let mut attrs = Attrs::default();
        attrs.str("gen_ai.conversation.id", self.session_id);
        attrs.str("aw.span.type", "session");
        attrs.opt_str(
            "aw.evidence_ref",
            citations::session_ref(self.session_id).as_deref(),
        );
        attrs.int(
            "aw.events.count",
            i64::try_from(events.len()).unwrap_or(i64::MAX),
        );
        attrs.str("aw.span.end_basis", "last_recorded_event");
        attrs.bool(
            "aw.session.end_observed",
            events.iter().any(|e| e.kind == EventKind::SessionEnd),
        );
        let mut spans = Vec::with_capacity(self.spans.len() + 1);
        spans.push(Span {
            trace_id: self.trace_id.clone(),
            span_id: self.session_span_id.clone(),
            parent_span_id: None,
            name: SESSION_SPAN_NAME.to_string(),
            kind: SPAN_KIND_INTERNAL,
            start_time_unix_nano: nanos(start),
            end_time_unix_nano: nanos(end),
            attributes: attrs.0,
            events: self.session_events,
            status: Status { code: STATUS_UNSET },
        });
        spans.extend(self.spans);
        spans
    }
}

/// `full` only: the GenAI opt-in content attributes for a tool span.
fn full_tool_content(attrs: &mut Attrs, call: &AgentEvent, end: Option<&AgentEvent>) {
    if let Some(input) = call.payload.get(FIELD_TOOL_INPUT) {
        attrs.str("gen_ai.tool.call.arguments", json_text(input));
    }
    let result = end.or_else(|| (call.kind != EventKind::ToolCall).then_some(call));
    if let Some(result) = result {
        if let Some(response) = result.payload.get(FIELD_TOOL_RESPONSE) {
            attrs.str("gen_ai.tool.call.result", json_text(response));
        }
        if let Some(error) = result.payload.get(FIELD_ERROR) {
            attrs.str("aw.error.message", json_text(error));
        }
    }
}

/// Replace an existing attribute's value in place.
fn set_attr(span: &mut Span, key: &str, value: AnyValue) {
    if let Some(kv) = span.attributes.iter_mut().find(|kv| kv.key == key) {
        kv.value = value;
    }
}

/// Replace an attribute's value, or append the attribute when it is absent.
fn upsert_attr(span: &mut Span, key: &str, value: AnyValue) {
    match span.attributes.iter_mut().find(|kv| kv.key == key) {
        Some(kv) => kv.value = value,
        None => span.attributes.push(KeyValue {
            key: key.to_string(),
            value,
        }),
    }
}

/// Append strings to a string-array attribute, creating it when absent.
fn append_strs(span: &mut Span, key: &str, values: Vec<String>) {
    if values.is_empty() {
        return;
    }
    let mut values: Vec<AnyValue> = values.into_iter().map(AnyValue::StringValue).collect();
    if let Some(KeyValue {
        value: AnyValue::ArrayValue(array),
        ..
    }) = span.attributes.iter_mut().find(|kv| kv.key == key)
    {
        array.values.append(&mut values);
        return;
    }
    span.attributes.push(KeyValue {
        key: key.to_string(),
        value: AnyValue::ArrayValue(ArrayValue { values }),
    });
}

/// Serialize as one compact OTLP/JSON line with a trailing newline: a valid
/// line of the OTLP file-exporter (JSON Lines) format.
pub fn to_otlp_json_line(traces: &TracesData) -> Result<String> {
    let mut line = serde_json::to_string(traces)?;
    line.push('\n');
    Ok(line)
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_witness_core::CONFIDENCE_CERTAIN;
    use serde_json::json;

    #[test]
    fn fnv_matches_published_test_vectors() {
        // FNV-1a test vectors: empty input is the offset basis; "a".
        assert_eq!(fnv1a64(b""), FNV64_OFFSET_BASIS);
        assert_eq!(fnv1a64(b"a"), 0xaf63_dc4c_8601_ec8c);
        assert_eq!(fnv1a128(b""), FNV128_OFFSET_BASIS);
        assert_eq!(fnv1a128(b"a"), 0xd228_cb69_6f1a_8caf_7891_2b70_4e4a_8964);
    }

    #[test]
    fn ids_are_hex_of_the_right_width_and_depend_on_session_and_key() {
        let trace = trace_id("s1");
        assert_eq!(trace.len(), 32);
        assert!(trace
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
        assert_eq!(trace, trace_id("s1"));
        assert_ne!(trace, trace_id("s2"));
        let span = span_id("s1", "ref:raw-1");
        assert_eq!(span.len(), 16);
        assert_ne!(span, span_id("s2", "ref:raw-1"));
        assert_ne!(span, span_id("s1", "ref:raw-2"));
        assert_ne!(
            span_id("s1", SPAN_KEY_SESSION),
            span_id("s1", "ref:session")
        );
    }

    #[test]
    fn nanos_are_decimal_strings_and_never_negative() {
        assert_eq!(nanos(1_700_000_000_000), "1700000000000000000");
        assert_eq!(nanos(-5), "0");
        assert_eq!(nanos(i64::MAX), u64::MAX.to_string());
    }

    fn event(kind: EventKind, raw: Option<&str>, payload: Value) -> AgentEvent {
        let mut e = AgentEvent::new(
            1_000,
            "s1",
            Source::Hooks,
            kind,
            Attribution::Direct,
            CONFIDENCE_CERTAIN,
            payload,
        );
        e.raw_event_ref = raw.map(str::to_owned);
        e
    }

    #[test]
    fn events_without_raw_refs_get_positional_keys_and_say_so() {
        let read = SessionRead {
            events: vec![
                event(EventKind::ToolCall, None, json!({"tool_name": "Bash"})),
                event(EventKind::ToolCall, None, json!({"tool_name": "Bash"})),
            ],
            skipped_lines: 0,
        };
        let spans = &build_traces("s1", &read, false).resource_spans[0].scope_spans[0].spans;
        assert_eq!(spans.len(), 3);
        assert_ne!(spans[1].span_id, spans[2].span_id);
        let basis = spans[1]
            .attributes
            .iter()
            .find(|kv| kv.key == "aw.span.id_basis")
            .unwrap();
        assert_eq!(basis.value, AnyValue::StringValue(ID_BASIS_POSITION.into()));
    }

    #[test]
    fn omitted_member_names_collapse_to_their_parent() {
        let collapsed = collapse_omitted(vec![
            "prompt".into(),
            "tool_input.AW_CANARY_KEY".into(),
            "tool_input.command".into(),
            "tool_response".into(),
        ]);
        assert_eq!(collapsed, vec!["prompt", "tool_input.*", "tool_response"]);
    }

    #[test]
    fn a_recorded_end_before_the_start_is_clamped_and_flagged() {
        assert_eq!(clamp_end(2_000, 1_000), (2_000, true));
        assert_eq!(clamp_end(1_000, 2_000), (2_000, false));
        assert_eq!(clamp_end(1_000, 1_000), (1_000, false));
    }
}

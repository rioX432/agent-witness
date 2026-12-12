//! Replay of the synthetic harness-evaluation corpus (issue #102).
//!
//! Shared by the `harness_eval_replay` example (which builds a store a person
//! can run the recipe against) and by `tests/harness_eval.rs` (which asserts
//! the facts the recipe relies on). Hook payloads go through the same calls
//! `emit` makes (`Receiver::ingest_with_agent`, then
//! `tasks::record_env_declaration` with the case's `AGENT_WITNESS_*`
//! variables), with each line's receive time taken from the run ledger, so
//! the store is identical on every replay.
//!
//! Nothing here reads `expected-outcome.json` into the store: the
//! independent outcome stays outside agent-witness.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use agent_witness::{init, tasks};
use agent_witness_core::task::DeclarationInput;
use agent_witness_core::{AgentIdentity, AgentName, FixedClock, Receiver, SessionStore};
use anyhow::{anyhow, Context, Result};
use serde_json::Value;

/// Fixed time used for the `init` backup name when settings are written.
const SETTINGS_WRITE_TS: i64 = 1_700_000_000_000;
/// `claude_settings` value meaning "exactly what `init` writes".
const SETTINGS_INIT_DEFAULT: &str = "init-default";

/// One corpus case as committed under `tests/fixtures/harness-eval/<name>/`.
pub struct Case {
    /// Case directory name.
    pub name: String,
    /// `case.json`: the run ledger.
    pub ledger: Value,
    /// `expected-outcome.json`: the independent verifier's result.
    pub outcome: Value,
    /// `expected-facts.json`: what the recipe should derive. Read by
    /// `tests/harness_eval.rs` only.
    #[allow(dead_code)]
    pub facts: Value,
    /// `hooks.jsonl` lines in receive order.
    pub hooks: Vec<String>,
}

impl Case {
    /// Session ids of this case, in ledger order.
    pub fn session_ids(&self) -> Vec<String> {
        self.ledger["sessions"]
            .as_array()
            .map(|sessions| {
                sessions
                    .iter()
                    .filter_map(|s| s["session_id"].as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Hook events this case's Claude Code settings leave unregistered.
    pub fn removed_hook_events(&self) -> Vec<String> {
        self.ledger["harness"]["claude_settings"]["removed_hook_events"]
            .as_array()
            .map(|events| {
                events
                    .iter()
                    .filter_map(|e| e.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// `tests/fixtures/harness-eval` in this repository.
pub fn corpus_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("tests")
        .join("fixtures")
        .join("harness-eval")
}

fn read_json(path: &Path) -> Result<Value> {
    let text = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    serde_json::from_str(&text).with_context(|| format!("parse {}", path.display()))
}

/// Load every case listed in the corpus `provenance.json`, in listed order.
pub fn load_corpus(root: &Path) -> Result<Vec<Case>> {
    let provenance = read_json(&root.join("provenance.json"))?;
    let names = provenance["cases"]
        .as_array()
        .ok_or_else(|| anyhow!("provenance.json has no `cases` list"))?;
    let mut cases = Vec::new();
    for name in names {
        let name = name
            .as_str()
            .ok_or_else(|| anyhow!("case name is not a string"))?;
        let dir = root.join(name);
        let hooks_path = dir.join("hooks.jsonl");
        let hooks = std::fs::read_to_string(&hooks_path)
            .with_context(|| format!("read {}", hooks_path.display()))?
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(str::to_owned)
            .collect();
        cases.push(Case {
            name: name.to_string(),
            ledger: read_json(&dir.join("case.json"))?,
            outcome: read_json(&dir.join("expected-outcome.json"))?,
            facts: read_json(&dir.join("expected-facts.json"))?,
            hooks,
        });
    }
    Ok(cases)
}

/// One hook line ready to ingest.
struct Delivery {
    ts: i64,
    payload: String,
    env: BTreeMap<String, String>,
}

/// Per session: receive times, declared environment, next line index.
struct SessionCursor {
    receive: Vec<i64>,
    env: BTreeMap<String, String>,
    next: usize,
}

fn deliveries(case: &Case) -> Result<Vec<Delivery>> {
    let mut by_session: BTreeMap<String, SessionCursor> = BTreeMap::new();
    for session in case.ledger["sessions"].as_array().into_iter().flatten() {
        let id = session["session_id"]
            .as_str()
            .ok_or_else(|| anyhow!("{}: session without id", case.name))?;
        let receive: Vec<i64> = session["receive_ts"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_i64)
            .collect();
        let env: BTreeMap<String, String> = session["env"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_string())))
            .collect();
        by_session.insert(
            id.to_string(),
            SessionCursor {
                receive,
                env,
                next: 0,
            },
        );
    }
    let mut out = Vec::new();
    for line in &case.hooks {
        let payload: Value = serde_json::from_str(line)
            .with_context(|| format!("{}: hook line is not JSON", case.name))?;
        let id = payload["session_id"].as_str().unwrap_or_default();
        let cursor = by_session
            .get_mut(id)
            .ok_or_else(|| anyhow!("{}: session {id} is not in case.json", case.name))?;
        let ts = *cursor
            .receive
            .get(cursor.next)
            .ok_or_else(|| anyhow!("{}: session {id} has too few receive times", case.name))?;
        cursor.next += 1;
        out.push(Delivery {
            ts,
            payload: line.clone(),
            env: cursor.env.clone(),
        });
    }
    Ok(out)
}

/// Replay `cases` into the store at `sessions_root`, interleaving all hook
/// lines by receive time as concurrent sessions would arrive.
pub fn replay(cases: &[&Case], sessions_root: &Path) -> Result<SessionStore> {
    let store = SessionStore::new(sessions_root);
    let mut receiver = Receiver::new(store.clone());
    let mut all = Vec::new();
    for case in cases {
        all.extend(deliveries(case)?);
    }
    all.sort_by_key(|d| d.ts);
    let agent = AgentIdentity::configured(AgentName::ClaudeCode);
    for delivery in all {
        receiver
            .ingest_with_agent(&delivery.payload, &FixedClock(delivery.ts), Some(agent))
            .map_err(|e| anyhow!("ingest: {e}"))?;
        if let Some(input) = DeclarationInput::from_env(|name| delivery.env.get(name).cloned()) {
            tasks::record_env_declaration(&store, &delivery.payload, &input, delivery.ts)?;
        }
    }
    Ok(store)
}

/// Write Claude Code settings under `home` as the cases' ledgers describe:
/// what `init` registers, minus hook events that every selected case lists
/// as removed. Returns the events removed.
pub fn write_claude_settings(cases: &[&Case], home: &Path) -> Result<Vec<String>> {
    let path = init::agent_settings_path(home, AgentName::ClaudeCode);
    init::run_init_for_agent(
        &path,
        false,
        &FixedClock(SETTINGS_WRITE_TS),
        AgentName::ClaudeCode,
    )?;
    let mut removed: Option<Vec<String>> = None;
    for case in cases {
        let events = if case.ledger["harness"]["claude_settings"] == SETTINGS_INIT_DEFAULT {
            Vec::new()
        } else {
            case.removed_hook_events()
        };
        removed = Some(match removed {
            None => events,
            Some(prev) => prev.into_iter().filter(|e| events.contains(e)).collect(),
        });
    }
    let removed = removed.unwrap_or_default();
    if removed.is_empty() {
        return Ok(removed);
    }
    let mut settings = read_json(&path)?;
    let hooks = settings["hooks"]
        .as_object_mut()
        .ok_or_else(|| anyhow!("init wrote no hooks object"))?;
    for event in &removed {
        hooks.remove(event);
    }
    std::fs::write(&path, serde_json::to_string_pretty(&settings)?)?;
    Ok(removed)
}

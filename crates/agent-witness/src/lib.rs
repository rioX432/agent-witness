//! Binary-side library for `agent-witness`.
//!
//! Split from `main.rs` so the `emit` bridge and `watch` server are directly
//! integration-testable (see `tests/`). The core event model, normalizer, and
//! store live in `agent-witness-core`.

mod backup;
mod file_refs;

pub mod capture;
pub mod citations;
pub mod claim;
pub mod codex_rollout;
pub mod digest;
pub mod digest_task;
pub mod doctor;
pub mod emit;
pub mod evidence;
pub mod export;
pub mod flags;
pub mod init;
pub mod interventions;
pub mod inventory;
pub mod ls;
pub mod otlp;
pub mod paths;
pub mod pick;
pub mod project;
pub mod prune;
pub mod repo;
pub mod report;
pub mod skill;
pub mod statusline;
pub mod summary;
pub mod tasks;
pub mod terminal;
pub mod testcmd;
pub mod timefmt;
pub mod timeline;
pub mod top;
pub mod transcript;
pub mod tui;
pub mod watch;

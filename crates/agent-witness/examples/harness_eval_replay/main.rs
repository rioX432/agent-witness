//! Build a session store from the synthetic harness-evaluation corpus
//! (issue #102), so the recipe in `docs/recipes/harness-eval.md` can be run
//! against it with ordinary `agent-witness` commands.
//!
//! ```text
//! cargo run -p agent-witness --example harness_eval_replay -- <empty-dir> [--case <name>]...
//! HOME=<empty-dir> agent-witness tasks --json
//! ```
//!
//! `<empty-dir>` becomes a throwaway HOME: the store is written to
//! `<empty-dir>/.agent-witness/sessions` and Claude Code settings to
//! `<empty-dir>/.claude/settings.json`. The real HOME is refused. All data is
//! synthetic; no agent runs.

mod replay;

use std::path::PathBuf;

use anyhow::{bail, Context, Result};

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let target = PathBuf::from(
        args.next()
            .context("usage: harness_eval_replay <empty-dir> [--case <name>]...")?,
    );
    let mut selected = Vec::new();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--case" => selected.push(args.next().context("--case needs a name")?),
            other => bail!("unexpected argument {other:?}"),
        }
    }
    std::fs::create_dir_all(&target)?;
    let target = target.canonicalize()?;
    if let Some(home) = std::env::var_os("HOME") {
        if PathBuf::from(home).canonicalize().ok().as_ref() == Some(&target) {
            bail!("refusing to write into the real HOME; pass an empty directory");
        }
    }
    if std::fs::read_dir(&target)?.next().is_some() {
        bail!("{} is not empty", target.display());
    }

    let cases = replay::load_corpus(&replay::corpus_root())?;
    let chosen: Vec<&replay::Case> = cases
        .iter()
        .filter(|c| selected.is_empty() || selected.contains(&c.name))
        .collect();
    if chosen.is_empty() {
        bail!("no case matched {selected:?}");
    }
    let sessions_root = target.join(".agent-witness").join("sessions");
    replay::replay(&chosen, &sessions_root)?;
    let removed = replay::write_claude_settings(&chosen, &target)?;
    let sessions: usize = chosen.iter().map(|c| c.session_ids().len()).sum();
    println!(
        "replayed {} case(s), {sessions} session(s) into {}",
        chosen.len(),
        sessions_root.display()
    );
    println!("independent outcomes (expected-outcome.json; not in the store):");
    for case in &chosen {
        for run in case.outcome["runs"].as_array().into_iter().flatten() {
            println!(
                "  {:<24} {:<14} {}",
                case.name,
                run["session_id"].as_str().unwrap_or("?"),
                run["outcome"].as_str().unwrap_or("?")
            );
        }
    }
    if !removed.is_empty() {
        println!("Claude Code settings omit: {}", removed.join(", "));
    }
    println!("run the recipe with HOME={}", target.display());
    Ok(())
}

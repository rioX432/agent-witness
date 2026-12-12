//! Codex rollout bridge: read the rollout file at the edge, incrementally.
//!
//! Hooks are canonical (ADR-0001). On a Codex `Stop` / `SessionEnd`, this reads
//! exactly the hook's `transcript_path` — never a glob — and folds new complete
//! lines into the session's `codex_rollout.json` sidecar via the pure core parser
//! ([`agent_witness_core::codex_rollout`]), then rewrites `usage.json` from it.
//!
//! Representation: the path is read as given. A path ending in `.jsonl.zst` is
//! decompressed (pure-Rust `ruzstd`). If a `.jsonl` path no longer exists but its
//! exact `<path>.zst` sibling does (Codex compresses cold rollouts in place),
//! that one file is read instead. No other file is ever opened.
//!
//! Incremental reads (roadmap note on multi-day transcripts): the sidecar keeps
//! a cursor — the byte offset just past the last complete line and an FNV-1a
//! hash of up to 4 KiB before it. The next read seeks to `offset - 4 KiB`,
//! verifies the hash, and parses only the new bytes. A partial trailing line
//! (Codex mid-write) is left for the next read. If the hash, path, or
//! representation no longer match (file rewritten, truncated, compressed), the
//! sidecar is discarded and the whole file is parsed again from scratch, so
//! dedup state never mixes two file versions. A compressed file is always
//! decompressed in full (no random access), but only new lines are parsed.
//!
//! Memory bound: one read holds at most [`MAX_ROLLOUT_READ_BYTES`] (plain bytes
//! from the read start, or decompressed output). A larger read is skipped and
//! recorded in the sidecar ([`RolloutReadSkip`]) instead of loaded.
//!
//! Isolation: every failure is returned to the caller, which logs and swallows
//! it. Nothing here can affect the canonical hook record.

use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use agent_witness_core::codex_rollout::{CURSOR_TAIL_BYTES, SKIP_REASON_OVER_BYTE_CAP};
use agent_witness_core::{
    apply_codex_rollout_chunk, fnv1a64, CodexRolloutEvidence, RolloutReadSkip, SessionStore,
};
use anyhow::{bail, Context, Result};

/// The Codex rollout adapter is OFF unless `--codex-rollout` is passed. Unlike
/// the Claude transcript adapter (default on, validated against a real
/// sanitized capture), this one is built from upstream source reading and
/// synthetic fixtures only (#97), so it is opt-in until a live capture confirms
/// the line shapes on current CLI releases.
pub const CODEX_ROLLOUT_ENABLED_DEFAULT: bool = false;

const JSONL_SUFFIX: &str = ".jsonl";
const ZST_SUFFIX: &str = ".zst";
/// The most bytes one read may hold in memory: for a plain `.jsonl`, the bytes
/// from where the read starts to the end of the file; for a `.jsonl.zst`, the
/// decompressed output (the compressed input is streamed, never buffered). A
/// read that would exceed it is skipped, logged by the caller, and recorded in
/// the sidecar as [`RolloutReadSkip`]; a corrupt or oversized rollout must not
/// exhaust memory in a hook process. 256 MiB is roughly ten times the largest
/// rollout measured locally (26.5 MB, see `docs/codex-rollout.md`).
pub const MAX_ROLLOUT_READ_BYTES: u64 = 256 * 1024 * 1024;
const NEWLINE: u8 = b'\n';

/// How a read used the stored cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadMode {
    /// Parsed from byte 0 (no usable sidecar, or the cursor no longer matched).
    Full,
    /// Resumed at the stored offset; only new bytes were parsed.
    Incremental,
}

/// What one ingest did — surfaced for logging, tests and measurement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RolloutIngested {
    /// Whether the cursor was used.
    pub mode: ReadMode,
    /// Whether the bytes came from a `.jsonl.zst` representation.
    pub compressed: bool,
    /// Bytes of complete lines parsed by this call.
    pub bytes_parsed: u64,
    /// Non-blank lines parsed by this call.
    pub lines_parsed: usize,
    /// The sidecar as written.
    pub evidence: CodexRolloutEvidence,
}

/// Resolve the file to read: the path itself, or its exact `.zst` sibling when
/// the plain `.jsonl` is gone. Returns the path and whether it is compressed.
fn resolve(path: &str) -> Result<(PathBuf, bool)> {
    let given = Path::new(path);
    if given.is_file() {
        return Ok((given.to_path_buf(), path.ends_with(ZST_SUFFIX)));
    }
    if path.ends_with(JSONL_SUFFIX) {
        let sibling = PathBuf::from(format!("{path}{ZST_SUFFIX}"));
        if sibling.is_file() {
            return Ok((sibling, true));
        }
    }
    bail!("rollout file not found: {path}")
}

/// Decompress a whole `.zst` file (all frames), streaming the compressed input
/// and stopping once the output would exceed `limit` bytes (`None`).
fn decompress(path: &Path, limit: u64) -> Result<Option<Vec<u8>>> {
    let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut reader = BufReader::new(file);
    let mut out = Vec::new();
    loop {
        let at_eof = reader
            .fill_buf()
            .with_context(|| format!("reading {}", path.display()))?
            .is_empty();
        if at_eof {
            break;
        }
        let decoder = ruzstd::decoding::StreamingDecoder::new(&mut reader)
            .map_err(|e| anyhow::anyhow!("zstd frame header in {}: {e}", path.display()))?;
        let remaining = limit.saturating_sub(out.len() as u64);
        // Read one byte past the budget so an over-limit stream is detected.
        decoder
            .take(remaining.saturating_add(1))
            .read_to_end(&mut out)
            .with_context(|| format!("decompressing {}", path.display()))?;
        if out.len() as u64 > limit {
            return Ok(None);
        }
    }
    Ok(Some(out))
}

/// Bytes loaded for one read: `buf` holds the file's bytes from `base`, and
/// parsing starts at `buf[resume_at..]`.
struct Loaded {
    buf: Vec<u8>,
    base: u64,
    resume_at: usize,
    mode: ReadMode,
}

/// The outcome of loading: bytes to parse, or a refusal over the byte cap.
enum Load {
    Bytes(Loaded),
    OverCap { would_read_bytes: Option<u64> },
}

/// Whether `buf[..end]`'s last up-to-4-KiB matches the cursor hash.
fn tail_matches(buf: &[u8], end: usize, expected: u64) -> bool {
    let tail = CURSOR_TAIL_BYTES as usize;
    end <= buf.len() && fnv1a64(&buf[end.saturating_sub(tail)..end]) == expected
}

/// Read at most `limit` bytes of `file` from `start`. A file that grows past
/// the limit during the read is cut there; the trailing partial line is then
/// left for the next read like any other.
fn read_from(file: &mut File, path: &Path, start: u64, limit: u64) -> Result<Vec<u8>> {
    file.seek(SeekFrom::Start(start))
        .with_context(|| format!("seeking {}", path.display()))?;
    let mut buf = Vec::new();
    file.take(limit)
        .read_to_end(&mut buf)
        .with_context(|| format!("reading {}", path.display()))?;
    Ok(buf)
}

fn load_plain(path: &Path, prior: Option<&CodexRolloutEvidence>, limit: u64) -> Result<Load> {
    let mut file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let len = file
        .metadata()
        .with_context(|| format!("reading metadata of {}", path.display()))?
        .len();
    if let Some(prior) = prior.filter(|p| p.cursor.offset <= len) {
        let offset = prior.cursor.offset;
        let start = offset.saturating_sub(CURSOR_TAIL_BYTES);
        let would_read = len - start;
        if would_read > limit {
            return Ok(Load::OverCap {
                would_read_bytes: Some(would_read),
            });
        }
        let buf = read_from(&mut file, path, start, limit)?;
        let resume_at = (offset - start) as usize;
        if tail_matches(&buf, resume_at, prior.cursor.tail_fnv1a) {
            return Ok(Load::Bytes(Loaded {
                buf,
                base: start,
                resume_at,
                mode: ReadMode::Incremental,
            }));
        }
    }
    if len > limit {
        return Ok(Load::OverCap {
            would_read_bytes: Some(len),
        });
    }
    let buf = read_from(&mut file, path, 0, limit)?;
    Ok(Load::Bytes(Loaded {
        buf,
        base: 0,
        resume_at: 0,
        mode: ReadMode::Full,
    }))
}

fn load_compressed(path: &Path, prior: Option<&CodexRolloutEvidence>, limit: u64) -> Result<Load> {
    let Some(buf) = decompress(path, limit)? else {
        return Ok(Load::OverCap {
            would_read_bytes: None,
        });
    };
    let resume = prior.and_then(|p| {
        let offset = usize::try_from(p.cursor.offset).ok()?;
        tail_matches(&buf, offset, p.cursor.tail_fnv1a).then_some(offset)
    });
    let (resume_at, mode) = match resume {
        Some(resume_at) => (resume_at, ReadMode::Incremental),
        None => (0, ReadMode::Full),
    };
    Ok(Load::Bytes(Loaded {
        buf,
        base: 0,
        resume_at,
        mode,
    }))
}

/// Read new complete lines from the rollout at `path` into the session's
/// sidecar, then rewrite `usage.json` from it. A read over
/// [`MAX_ROLLOUT_READ_BYTES`] is skipped: see [`ingest_rollout_with_limit`].
pub fn ingest_rollout(store: &SessionStore, session: &str, path: &str) -> Result<RolloutIngested> {
    ingest_rollout_with_limit(store, session, path, MAX_ROLLOUT_READ_BYTES)
}

/// [`ingest_rollout`] with an explicit byte cap (tests inject a small one).
///
/// Over the cap nothing is parsed: the sidecar keeps what earlier reads
/// produced (or starts empty) and records a [`RolloutReadSkip`], `usage.json`
/// is left as it was, and an error is returned for the caller to log.
pub fn ingest_rollout_with_limit(
    store: &SessionStore,
    session: &str,
    path: &str,
    limit: u64,
) -> Result<RolloutIngested> {
    let (resolved, compressed) = resolve(path)?;
    let path_hash = fnv1a64(path.as_bytes());
    let prior = store.read_codex_rollout(session)?.filter(|ev| {
        ev.is_current()
            && ev.session == session
            && ev.cursor.path_fnv1a == path_hash
            && ev.cursor.compressed == compressed
    });

    let load = if compressed {
        load_compressed(&resolved, prior.as_ref(), limit)?
    } else {
        load_plain(&resolved, prior.as_ref(), limit)?
    };
    let loaded = match load {
        Load::Bytes(loaded) => loaded,
        Load::OverCap { would_read_bytes } => {
            let mut evidence = prior.unwrap_or_else(|| CodexRolloutEvidence::new(session));
            evidence.read_skipped = Some(RolloutReadSkip {
                reason: SKIP_REASON_OVER_BYTE_CAP.to_string(),
                limit_bytes: limit,
                would_read_bytes,
                compressed,
            });
            store.write_codex_rollout(&evidence)?;
            let size = would_read_bytes.map_or_else(
                || "decompressed output".to_string(),
                |n| format!("{n} bytes"),
            );
            bail!(
                "rollout read over the {limit}-byte cap ({size}), not parsed: {}",
                resolved.display()
            );
        }
    };

    let mut evidence = match (loaded.mode, prior) {
        (ReadMode::Incremental, Some(prior)) => prior,
        _ => CodexRolloutEvidence::new(session),
    };
    evidence.read_skipped = None;

    // Only complete lines: a trailing partial line is left for the next read.
    let new_bytes = &loaded.buf[loaded.resume_at..];
    let complete_len = new_bytes
        .iter()
        .rposition(|&b| b == NEWLINE)
        .map_or(0, |i| i + 1);
    let lines_before = evidence.stats.total_lines;
    if complete_len > 0 {
        let chunk = String::from_utf8_lossy(&new_bytes[..complete_len]);
        apply_codex_rollout_chunk(&mut evidence, &chunk);
    }

    let end = loaded.resume_at + complete_len;
    let tail_start = end.saturating_sub(CURSOR_TAIL_BYTES as usize);
    let cursor = &mut evidence.cursor;
    cursor.path_fnv1a = path_hash;
    cursor.compressed = compressed;
    cursor.offset = loaded.base + end as u64;
    cursor.tail_fnv1a = fnv1a64(&loaded.buf[tail_start..end]);
    match loaded.mode {
        ReadMode::Full => cursor.full_reads += 1,
        ReadMode::Incremental => cursor.incremental_reads += 1,
    }

    store.write_codex_rollout(&evidence)?;
    store.write_usage(&evidence.to_session_usage())?;

    Ok(RolloutIngested {
        mode: loaded.mode,
        compressed,
        bytes_parsed: complete_len as u64,
        lines_parsed: evidence.stats.total_lines - lines_before,
        evidence,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    const META: &str = r#"{"timestamp":"2026-12-11T00:00:00.000Z","type":"session_meta","payload":{"id":"th","timestamp":"t","cwd":"/x","originator":"codex_cli_rs","cli_version":"0.177.3","history_mode":"paginated"}}"#;

    fn end_line(call: &str, code: i32) -> String {
        format!(
            r#"{{"timestamp":"t","type":"event_msg","payload":{{"type":"item_completed","thread_id":"th","turn_id":"turn-1","item":{{"type":"CommandExecution","id":"{call}","status":"completed","exit_code":{code}}},"completed_at_ms":1}}}}"#
        )
    }

    fn setup() -> (tempfile::TempDir, SessionStore, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let store = SessionStore::new(tmp.path().join("sessions"));
        let rollout = tmp.path().join("rollout-test.jsonl");
        (tmp, store, rollout)
    }

    fn append(path: &Path, text: &str) {
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .unwrap();
        f.write_all(text.as_bytes()).unwrap();
    }

    #[test]
    fn second_read_resumes_and_parses_only_new_lines() {
        let (_tmp, store, rollout) = setup();
        append(&rollout, &format!("{META}\n{}\n", end_line("call_1", 0)));
        let p = rollout.to_str().unwrap();

        let first = ingest_rollout(&store, "s", p).unwrap();
        assert_eq!(first.mode, ReadMode::Full);
        assert_eq!(first.lines_parsed, 2);

        append(&rollout, &format!("{}\n", end_line("call_2", 1)));
        let second = ingest_rollout(&store, "s", p).unwrap();
        assert_eq!(second.mode, ReadMode::Incremental);
        assert_eq!(second.lines_parsed, 1);
        assert_eq!(second.evidence.outcomes.len(), 2);
        assert_eq!(second.evidence.stats.total_lines, 3);

        // Nothing new: a third read parses nothing and changes no evidence.
        let third = ingest_rollout(&store, "s", p).unwrap();
        assert_eq!(third.lines_parsed, 0);
        assert_eq!(third.evidence.outcomes, second.evidence.outcomes);
        assert_eq!(third.evidence.cursor.incremental_reads, 2);
    }

    #[test]
    fn partial_trailing_line_waits_for_the_next_read() {
        let (_tmp, store, rollout) = setup();
        let line = end_line("call_1", 3);
        let (head, tail) = line.split_at(line.len() / 2);
        append(&rollout, &format!("{META}\n{head}"));
        let p = rollout.to_str().unwrap();
        let first = ingest_rollout(&store, "s", p).unwrap();
        assert_eq!(first.lines_parsed, 1);
        assert!(first.evidence.outcomes.is_empty());
        assert_eq!(first.evidence.stats.skipped_unparseable, 0);

        append(&rollout, &format!("{tail}\n"));
        let second = ingest_rollout(&store, "s", p).unwrap();
        assert_eq!(second.mode, ReadMode::Incremental);
        assert_eq!(second.evidence.outcomes["call_1"].exit_code, Some(3));
    }

    #[test]
    fn rewritten_file_falls_back_to_a_clean_full_read() {
        let (_tmp, store, rollout) = setup();
        append(&rollout, &format!("{META}\n{}\n", end_line("call_1", 0)));
        let p = rollout.to_str().unwrap();
        ingest_rollout(&store, "s", p).unwrap();

        // Replace the file with different content of similar size.
        std::fs::write(&rollout, format!("{META}\n{}\n", end_line("call_9", 7))).unwrap();
        let again = ingest_rollout(&store, "s", p).unwrap();
        assert_eq!(again.mode, ReadMode::Full);
        assert!(!again.evidence.outcomes.contains_key("call_1"));
        assert_eq!(again.evidence.outcomes["call_9"].exit_code, Some(7));
        assert_eq!(again.evidence.stats.total_lines, 2);
    }

    #[test]
    fn compressed_rollout_and_plain_sibling_fallback_are_read() {
        let (tmp, store, _) = setup();
        let plain = format!("{META}\n{}\n", end_line("call_1", 2));
        let zst = ruzstd::encoding::compress_to_vec(
            plain.as_bytes(),
            ruzstd::encoding::CompressionLevel::Fastest,
        );
        // A `.jsonl` path whose file was compressed in place to `.jsonl.zst`.
        let gone = tmp.path().join("rollout-cold.jsonl");
        std::fs::write(tmp.path().join("rollout-cold.jsonl.zst"), &zst).unwrap();
        let read = ingest_rollout(&store, "s", gone.to_str().unwrap()).unwrap();
        assert!(read.compressed);
        assert_eq!(read.evidence.outcomes["call_1"].exit_code, Some(2));
        assert_eq!(read.evidence.cli_version(), Some("0.177.3"));

        // Re-reading the compressed file resumes and parses nothing new.
        let again = ingest_rollout(&store, "s", gone.to_str().unwrap()).unwrap();
        assert_eq!(again.mode, ReadMode::Incremental);
        assert_eq!(again.lines_parsed, 0);
    }

    #[test]
    fn missing_file_is_an_error_and_writes_nothing() {
        let (tmp, store, _) = setup();
        let missing = tmp.path().join("nope.jsonl");
        assert!(ingest_rollout(&store, "s", missing.to_str().unwrap()).is_err());
        assert_eq!(store.read_codex_rollout("s").unwrap(), None);
        assert_eq!(store.read_usage("s").unwrap(), None);
    }

    #[test]
    fn corrupt_zst_is_an_error_not_a_panic() {
        let (tmp, store, _) = setup();
        let bad = tmp.path().join("bad.jsonl.zst");
        std::fs::write(&bad, b"not zstd at all").unwrap();
        assert!(ingest_rollout(&store, "s", bad.to_str().unwrap()).is_err());
    }

    #[test]
    fn full_read_over_the_byte_cap_is_skipped_and_recorded() {
        let (_tmp, store, rollout) = setup();
        let text = format!("{META}\n{}\n", end_line("call_1", 0));
        append(&rollout, &text);
        let p = rollout.to_str().unwrap();
        let limit = (text.len() - 1) as u64;

        let err = ingest_rollout_with_limit(&store, "s", p, limit).unwrap_err();
        assert!(format!("{err:#}").contains("cap"));

        // Nothing parsed, no usage claimed, the skip recorded with its sizes.
        let sidecar = store.read_codex_rollout("s").unwrap().unwrap();
        let skip = sidecar.read_skipped.clone().unwrap();
        assert_eq!(skip.reason, SKIP_REASON_OVER_BYTE_CAP);
        assert_eq!(skip.limit_bytes, limit);
        assert_eq!(skip.would_read_bytes, Some(text.len() as u64));
        assert!(!skip.compressed);
        assert!(sidecar.outcomes.is_empty());
        assert_eq!(sidecar.stats.total_lines, 0);
        assert_eq!(store.read_usage("s").unwrap(), None);

        // Within the cap the file is read and the skip record is cleared.
        let read = ingest_rollout_with_limit(&store, "s", p, text.len() as u64).unwrap();
        assert_eq!(read.mode, ReadMode::Full);
        assert_eq!(read.evidence.outcomes["call_1"].exit_code, Some(0));
        assert_eq!(read.evidence.read_skipped, None);
        assert_eq!(
            store.read_codex_rollout("s").unwrap().unwrap().read_skipped,
            None
        );
    }

    #[test]
    fn incremental_read_over_the_byte_cap_keeps_earlier_evidence() {
        let (_tmp, store, rollout) = setup();
        let first = format!("{META}\n{}\n", end_line("call_1", 4));
        append(&rollout, &first);
        let p = rollout.to_str().unwrap();
        let limit = (first.len() + 64) as u64;
        ingest_rollout_with_limit(&store, "s", p, limit).unwrap();
        let usage_before = store.read_usage("s").unwrap();

        // The appended bytes push this read past the cap.
        let more: String = (0..10)
            .map(|i| format!("{}\n", end_line(&format!("c{i}"), 1)))
            .collect();
        append(&rollout, &more);
        assert!(ingest_rollout_with_limit(&store, "s", p, limit).is_err());

        let sidecar = store.read_codex_rollout("s").unwrap().unwrap();
        assert_eq!(sidecar.outcomes.len(), 1);
        assert_eq!(sidecar.outcomes["call_1"].exit_code, Some(4));
        assert_eq!(sidecar.cursor.offset, first.len() as u64);
        let skip = sidecar.read_skipped.unwrap();
        // The read would start 4 KiB before the cursor (here: byte 0).
        let start = (first.len() as u64).saturating_sub(CURSOR_TAIL_BYTES);
        assert_eq!(
            skip.would_read_bytes,
            Some((first.len() + more.len()) as u64 - start)
        );
        assert_eq!(store.read_usage("s").unwrap(), usage_before);
    }

    #[test]
    fn decompressed_output_over_the_byte_cap_is_skipped_and_recorded() {
        let (tmp, store, _) = setup();
        let plain = format!("{META}\n{}\n", end_line("call_1", 2));
        let zst = ruzstd::encoding::compress_to_vec(
            plain.as_bytes(),
            ruzstd::encoding::CompressionLevel::Fastest,
        );
        let path = tmp.path().join("rollout-big.jsonl.zst");
        std::fs::write(&path, &zst).unwrap();
        let p = path.to_str().unwrap();

        assert!(ingest_rollout_with_limit(&store, "s", p, (plain.len() - 1) as u64).is_err());
        let skip = store
            .read_codex_rollout("s")
            .unwrap()
            .unwrap()
            .read_skipped
            .unwrap();
        assert_eq!(skip.reason, SKIP_REASON_OVER_BYTE_CAP);
        assert_eq!(skip.would_read_bytes, None);
        assert!(skip.compressed);
        assert_eq!(store.read_usage("s").unwrap(), None);

        // Exactly at the cap is allowed.
        let read = ingest_rollout_with_limit(&store, "s", p, plain.len() as u64).unwrap();
        assert_eq!(read.evidence.outcomes["call_1"].exit_code, Some(2));
    }
}

//! The working-tree fingerprint an evidence bundle describes (`aw-worktree-v0`,
//! ADR-0012 §3).
//!
//! Git is run as a subprocess with fixed argument lists, only in the directory
//! the user passed as `--repo`, and never in a directory or with arguments
//! taken from a manifest, an attestation or a recorded event (a recorded cwd
//! is store data the user did not choose). `core.fsmonitor` is disabled,
//! `--no-optional-locks` keeps `status` from rewriting the index, and the
//! variables that would redirect git to another repository are removed from
//! the child environment. Git still applies the chosen repository's own
//! configuration (clean filters, for example, which can run commands),
//! exactly as when the user runs `git status` there; that cannot be
//! neutralised generically, which is why the directory must be the user's
//! explicit choice.
//!
//! The digest itself is computed here by reading the listed files; nothing is
//! written into the repository (no `git write-tree`, no temporary index).

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::chain::{hex, ALGORITHM};

/// Fingerprint scheme label; part of the digest input.
pub const WORKTREE_SCHEME: &str = "aw-worktree-v0";
/// Variables that point git at another repository, index or object store.
const GIT_REDIRECT_VARS: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
    "GIT_NAMESPACE",
];
/// Read buffer for hashing files.
const READ_CHUNK: usize = 64 * 1024;
/// Unix permission bits that make a file executable.
#[cfg(unix)]
const EXEC_BITS: u32 = 0o111;

/// Where the repository directory came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RevisionBasis {
    /// `--repo` on the command line.
    RepoFlag,
    /// No directory was named; git was not run.
    None,
}

/// `observed` (read from git when the bundle was built) or `unavailable`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RevisionStatus {
    Observed,
    Unavailable,
}

/// The revision a bundle describes. Read once, when the bundle is built.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Revision {
    pub status: RevisionStatus,
    pub basis: RevisionBasis,
    /// Why the revision is unavailable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub scheme: String,
    /// Always `bundle_build`: the tree as it was when the bundle was built,
    /// not when any recorded command ran.
    pub observed_at: String,
    /// `HEAD` commit; `None` on an unborn branch or when unavailable.
    pub head: Option<String>,
    /// `HEAD^{tree}`.
    pub head_tree: Option<String>,
    /// Any modified, deleted, staged or untracked (not ignored) path.
    pub dirty: Option<bool>,
    pub modified: usize,
    pub deleted: usize,
    pub untracked: usize,
    /// Listed paths that could not be read (each hashed as `u`).
    pub unreadable: usize,
    /// Paths covered by the digest.
    pub paths: usize,
    /// `sha256:` over tracked and untracked, not ignored, paths.
    pub worktree_digest: Option<String>,
}

impl Revision {
    /// An unavailable revision with a reason code.
    pub fn unavailable(basis: RevisionBasis, reason: &str) -> Self {
        Self {
            status: RevisionStatus::Unavailable,
            basis,
            reason: Some(reason.to_string()),
            scheme: WORKTREE_SCHEME.to_string(),
            observed_at: OBSERVED_AT.to_string(),
            head: None,
            head_tree: None,
            dirty: None,
            modified: 0,
            deleted: 0,
            untracked: 0,
            unreadable: 0,
            paths: 0,
            worktree_digest: None,
        }
    }

    pub fn is_observed(&self) -> bool {
        self.status == RevisionStatus::Observed
    }
}

const OBSERVED_AT: &str = "bundle_build";
/// Reason code when no `--repo` was given: git is never run in a directory
/// the user did not name, such as a recorded cwd.
pub const REASON_REPO_NOT_SPECIFIED: &str = "repo_not_specified";

/// The repository's top-level directory, or a reason code.
pub fn toplevel(dir: &Path) -> Result<PathBuf, &'static str> {
    let out = git(dir, &["rev-parse", "--show-toplevel"])?;
    if !out.status.success() {
        return Err("not_a_git_repository");
    }
    let text = String::from_utf8(out.stdout).map_err(|_| "git_output_not_utf8")?;
    let top = text.trim_end_matches(['\n', '\r']);
    if top.is_empty() {
        return Err("not_a_git_repository");
    }
    Ok(PathBuf::from(top))
}

/// Read the fingerprint of the working tree containing `dir`.
pub fn fingerprint(dir: &Path, basis: RevisionBasis) -> Revision {
    match read_fingerprint(dir, basis) {
        Ok(revision) => revision,
        Err(reason) => Revision::unavailable(basis, reason),
    }
}

fn read_fingerprint(dir: &Path, basis: RevisionBasis) -> Result<Revision, &'static str> {
    let top = toplevel(dir)?;
    let head = rev(&top, "HEAD")?;
    let head_tree = match head {
        Some(_) => rev(&top, "HEAD^{tree}")?,
        None => None,
    };
    let status = git(
        &top,
        &[
            "--no-optional-locks",
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
        ],
    )?;
    if !status.status.success() {
        return Err("git_status_failed");
    }
    let counts = count_status(&status.stdout);
    let listed = git(
        &top,
        &[
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ],
    )?;
    if !listed.status.success() {
        return Err("git_ls_files_failed");
    }
    let digest = worktree_digest(&top, &listed.stdout);
    Ok(Revision {
        status: RevisionStatus::Observed,
        basis,
        reason: None,
        scheme: WORKTREE_SCHEME.to_string(),
        observed_at: OBSERVED_AT.to_string(),
        head,
        head_tree,
        dirty: Some(counts.dirty),
        modified: counts.modified,
        deleted: counts.deleted,
        untracked: counts.untracked,
        unreadable: digest.unreadable,
        paths: digest.paths,
        worktree_digest: Some(digest.digest),
    })
}

fn git(dir: &Path, args: &[&str]) -> Result<std::process::Output, &'static str> {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(dir)
        .args(["-c", "core.fsmonitor=false"])
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    for var in GIT_REDIRECT_VARS {
        command.env_remove(var);
    }
    command.output().map_err(|_| "git_unavailable")
}

/// `rev-parse --verify -q <name>`: `None` when the name does not resolve
/// (an unborn branch).
fn rev(top: &Path, name: &str) -> Result<Option<String>, &'static str> {
    let out = git(top, &["rev-parse", "--verify", "-q", name])?;
    if !out.status.success() {
        return Ok(None);
    }
    let text = String::from_utf8(out.stdout).map_err(|_| "git_output_not_utf8")?;
    let id = text.trim();
    Ok(is_object_id(id).then(|| id.to_string()))
}

/// A lowercase hex SHA-1 (40) or SHA-256 (64) object id.
pub fn is_object_id(value: &str) -> bool {
    matches!(value.len(), 40 | 64)
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[derive(Debug, Default, PartialEq, Eq)]
struct StatusCounts {
    dirty: bool,
    modified: usize,
    deleted: usize,
    untracked: usize,
}

/// Count `status --porcelain=v1 -z` entries. A rename or copy entry is
/// followed by its original path, which is skipped.
fn count_status(output: &[u8]) -> StatusCounts {
    let mut counts = StatusCounts::default();
    let mut fields = output.split(|b| *b == 0).filter(|f| !f.is_empty());
    while let Some(entry) = fields.next() {
        if entry.len() < 3 {
            continue;
        }
        let (x, y) = (entry[0], entry[1]);
        counts.dirty = true;
        if x == b'?' && y == b'?' {
            counts.untracked += 1;
        } else if x == b'D' || y == b'D' {
            counts.deleted += 1;
        } else {
            counts.modified += 1;
        }
        if matches!(x, b'R' | b'C') {
            fields.next();
        }
    }
    counts
}

struct WorktreeDigest {
    digest: String,
    paths: usize,
    unreadable: usize,
}

/// SHA-256 over `aw-worktree-v0\n` then `<path>\0<state>\n` per listed path in
/// byte order (see ADR-0012 §3 for the states).
fn worktree_digest(top: &Path, listing: &[u8]) -> WorktreeDigest {
    let mut paths: Vec<&[u8]> = listing
        .split(|b| *b == 0)
        .filter(|p| !p.is_empty())
        .collect();
    paths.sort_unstable();
    paths.dedup();
    let mut hasher = Sha256::new();
    hasher.update(WORKTREE_SCHEME.as_bytes());
    hasher.update(b"\n");
    let mut unreadable = 0;
    for path in &paths {
        let state = path_state(&top.join(bytes_to_path(path)));
        if state == "u" {
            unreadable += 1;
        }
        hasher.update(path);
        hasher.update(b"\0");
        hasher.update(state.as_bytes());
        hasher.update(b"\n");
    }
    WorktreeDigest {
        digest: format!("{ALGORITHM}:{}", hex(&hasher.finalize())),
        paths: paths.len(),
        unreadable,
    }
}

#[cfg(unix)]
fn bytes_to_path(bytes: &[u8]) -> PathBuf {
    use std::os::unix::ffi::OsStrExt;
    PathBuf::from(std::ffi::OsStr::from_bytes(bytes))
}

#[cfg(not(unix))]
fn bytes_to_path(bytes: &[u8]) -> PathBuf {
    PathBuf::from(String::from_utf8_lossy(bytes).into_owned())
}

#[cfg(unix)]
fn link_bytes(target: &Path) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    target.as_os_str().as_bytes().to_vec()
}

#[cfg(not(unix))]
fn link_bytes(target: &Path) -> Vec<u8> {
    target.to_string_lossy().into_owned().into_bytes()
}

#[cfg(unix)]
fn is_executable(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & EXEC_BITS != 0
}

#[cfg(not(unix))]
fn is_executable(_meta: &std::fs::Metadata) -> bool {
    false
}

fn path_state(path: &Path) -> String {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return "d".into(),
        Err(_) => return "u".into(),
    };
    if meta.file_type().is_symlink() {
        return match std::fs::read_link(path) {
            Ok(target) => format!("l {}", hex(&Sha256::digest(link_bytes(&target)))),
            Err(_) => "u".into(),
        };
    }
    if meta.is_dir() {
        return "g".into();
    }
    match file_sha256(path) {
        Ok(digest) if is_executable(&meta) => format!("x {digest}"),
        Ok(digest) => format!("f {digest}"),
        Err(_) => "u".into(),
    }
}

/// Streamed lowercase hex SHA-256 of a file's content, and its size.
pub fn file_sha256_and_size(path: &Path) -> std::io::Result<(String, u64)> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; READ_CHUNK];
    let mut size = 0u64;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        size += n as u64;
        hasher.update(&buf[..n]);
    }
    Ok((hex(&hasher.finalize()), size))
}

fn file_sha256(path: &Path) -> std::io::Result<String> {
    file_sha256_and_size(path).map(|(digest, _)| digest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn porcelain_entries_are_counted_and_rename_sources_skipped() {
        let out = b" M src/a.rs\0R  new.rs\0old.rs\0 D gone.rs\0?? new/u.txt\0A  added.rs\0";
        assert_eq!(
            count_status(out),
            StatusCounts {
                dirty: true,
                modified: 3,
                deleted: 1,
                untracked: 1
            }
        );
        assert_eq!(count_status(b""), StatusCounts::default());
    }

    #[test]
    fn object_ids_are_lowercase_hex_of_sha1_or_sha256_length() {
        assert!(is_object_id(&"a".repeat(40)));
        assert!(is_object_id(&"0".repeat(64)));
        assert!(!is_object_id(&"A".repeat(40)));
        assert!(!is_object_id(&"a".repeat(41)));
        assert!(!is_object_id("HEAD"));
    }

    #[test]
    fn worktree_digest_depends_on_content_and_missing_files_but_not_listing_order() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(dir.path().join("a.txt"), "one").unwrap();
        std::fs::write(dir.path().join("b.txt"), "two").unwrap();
        let first = worktree_digest(dir.path(), b"b.txt\0a.txt\0a.txt\0");
        let second = worktree_digest(dir.path(), b"a.txt\0b.txt\0");
        assert_eq!(first.digest, second.digest);
        assert_eq!(first.paths, 2);
        std::fs::write(dir.path().join("a.txt"), "changed").unwrap();
        assert_ne!(
            worktree_digest(dir.path(), b"a.txt\0b.txt\0").digest,
            second.digest
        );
        let with_missing = worktree_digest(dir.path(), b"a.txt\0b.txt\0gone.txt\0");
        assert_eq!(with_missing.paths, 3);
        assert_eq!(with_missing.unreadable, 0);
    }

    #[test]
    fn a_directory_that_is_not_a_repository_is_unavailable_with_a_reason() {
        let dir = tempfile::TempDir::new().unwrap();
        let revision = fingerprint(dir.path(), RevisionBasis::RepoFlag);
        assert_eq!(revision.status, RevisionStatus::Unavailable);
        assert!(matches!(
            revision.reason.as_deref(),
            Some("not_a_git_repository" | "git_unavailable")
        ));
        assert_eq!(revision.worktree_digest, None);
    }
}

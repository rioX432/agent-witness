//! Owning repository and task (checkout) of a recorded working directory, for
//! `digest`'s two-level grouping (issue #88).
//!
//! A *task* here is the checkout a session ran in: a Claude Code worktree, a git
//! worktree, or the repository's main checkout. It is a presentation grouping,
//! never a task's explicit identity (see #99): two sessions in one checkout are
//! grouped together whether or not they worked on the same thing, and a branch
//! is not used because hooks do not record it (reading `HEAD` now would
//! misattribute past sessions to whatever is checked out today).
//!
//! Resolution rules, in order. The [`RepoBasis`] of every result says which one
//! applied, and anything read from the current filesystem is flagged
//! [`RepoResolution::inferred_as_of_now`], because a checkout can move, change
//! or disappear after the session:
//!
//! 1. **Claude Code worktree path** — a cwd containing `/.claude/worktrees/<id>`
//!    belongs to the repository ahead of the marker, task `<id>`. Derived from
//!    the recorded path string alone, so it is not "as of now".
//! 2. **git worktree `.git` file** — walking up from the cwd, a `.git` FILE whose
//!    `gitdir:` points at a linked worktree's admin dir belongs to the
//!    repository owning git's common dir (read from that admin dir's
//!    `commondir`; the parent of a `.git` common dir, or a bare repository's
//!    dir itself); the directory holding the `.git` file is the task.
//! 3. **`.git` directory / other `.git` file** — the directory holding it is
//!    both the repository and the task (a main checkout, or a submodule).
//! 4. **Recorded cwd** — nothing resolved now: the recorded cwd is relative,
//!    no longer exists, or has no repository above it. The cwd itself is the
//!    repository and the task, so a removed worktree stays its own group
//!    instead of being guessed into an enclosing repository.

use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;

/// Path segment marking a Claude Code worktree root.
const CLAUDE_WORKTREE_MARKER: &str = "/.claude/worktrees/";
/// Name of git's checkout marker (a directory, or a file in a linked worktree).
const DOT_GIT: &str = ".git";
/// Prefix of the single line in a linked worktree's `.git` file.
const GITDIR_PREFIX: &str = "gitdir:";
/// Path segment between a repository's git dir and a linked worktree's name,
/// used when the worktree's admin dir has no readable `commondir`.
const GIT_WORKTREES_SEGMENT: &str = "/.git/worktrees/";
/// File in a linked worktree's admin dir naming git's common dir.
const COMMONDIR_FILE: &str = "commondir";
/// Path separator. Recorded cwds are POSIX paths (hook payloads, macOS/Linux);
/// on Windows, rules 2-3 are best effort.
const SEP: char = '/';

/// Which rule resolved a cwd. Serialized `snake_case`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RepoBasis {
    /// Rule 1: the recorded cwd is under `<repo>/.claude/worktrees/<id>`.
    ClaudeWorktreePath,
    /// Rule 2: a `.git` file pointing into `<repo>/.git/worktrees/`.
    GitWorktreeFile,
    /// Rule 3: a `.git` directory (or a `.git` file that is not a worktree link).
    GitDir,
    /// Rule 4: nothing resolved now; grouped by the recorded cwd itself.
    RecordedCwd,
}

impl RepoBasis {
    /// Short human description, used in the markdown digest.
    pub fn describe(self) -> &'static str {
        match self {
            RepoBasis::ClaudeWorktreePath => "Claude Code worktree path in the recorded cwd",
            RepoBasis::GitWorktreeFile => "git worktree `.git` file",
            RepoBasis::GitDir => "`.git` directory or non-worktree `.git` file",
            RepoBasis::RecordedCwd => "recorded cwd (no repository found now)",
        }
    }
}

/// The owning repository and task of one recorded cwd.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RepoResolution {
    /// Repository path (the group key).
    pub repo_path: String,
    /// Task (checkout) path, at or below the repository or under its git dir.
    pub task_path: String,
    /// Which rule applied.
    pub basis: RepoBasis,
    /// Whether the result was read from the filesystem at digest time rather
    /// than from the recorded path: it describes the checkout *now*.
    pub inferred_as_of_now: bool,
}

impl RepoResolution {
    /// Grouping by the recorded cwd itself (rule 4).
    pub(crate) fn recorded_cwd(cwd: &str) -> Self {
        let path = trim_sep(cwd).to_string();
        Self {
            repo_path: path.clone(),
            task_path: path,
            basis: RepoBasis::RecordedCwd,
            inferred_as_of_now: false,
        }
    }
}

/// Rule 1 only: resolve from the recorded path string, touching no filesystem.
pub fn resolve_from_path(cwd: &str) -> Option<RepoResolution> {
    let path = trim_sep(cwd);
    let (repo, rest) = path.split_once(CLAUDE_WORKTREE_MARKER)?;
    let id = rest.split(SEP).find(|s| !s.is_empty())?;
    if repo.is_empty() {
        return None;
    }
    Some(RepoResolution {
        repo_path: repo.to_string(),
        task_path: format!("{repo}{CLAUDE_WORKTREE_MARKER}{id}"),
        basis: RepoBasis::ClaudeWorktreePath,
        inferred_as_of_now: false,
    })
}

/// Rules 1 and 4 only: the recorded-path rule, else the recorded cwd itself.
/// Touches no filesystem, so the result depends on the record alone.
pub fn resolve_without_fs(cwd: &str) -> RepoResolution {
    resolve_from_path(cwd).unwrap_or_else(|| RepoResolution::recorded_cwd(cwd))
}

/// Resolve with rules 1-3 against the current filesystem, falling back to the
/// recorded cwd (rule 4). Never fails: an unreadable path is simply unresolved.
pub fn resolve(cwd: &str) -> RepoResolution {
    if let Some(found) = resolve_from_path(cwd) {
        return found;
    }
    let start = Path::new(trim_sep(cwd));
    // A relative cwd would resolve against the digest's own working directory,
    // and a vanished one against whatever repository encloses it now.
    if !start.is_absolute() || fs::metadata(start).is_err() {
        return RepoResolution::recorded_cwd(cwd);
    }
    for dir in start.ancestors() {
        let marker = dir.join(DOT_GIT);
        let Ok(meta) = fs::metadata(&marker) else {
            continue;
        };
        let checkout = path_string(dir);
        if meta.is_file() {
            if let Some(repo) = worktree_owner(dir, &marker) {
                return RepoResolution {
                    repo_path: repo,
                    task_path: checkout,
                    basis: RepoBasis::GitWorktreeFile,
                    inferred_as_of_now: true,
                };
            }
        }
        return RepoResolution {
            repo_path: checkout.clone(),
            task_path: checkout,
            basis: RepoBasis::GitDir,
            inferred_as_of_now: true,
        };
    }
    RepoResolution::recorded_cwd(cwd)
}

/// The repository owning a linked worktree, from its `.git` file's `gitdir:`
/// line. The admin dir's `commondir` names git's common dir; the repository is
/// that dir's parent when it is a `.git` dir, else the (bare) common dir itself.
/// Without a readable `commondir`, a `gitdir:` pointing into
/// `<repo>/.git/worktrees/` still names `<repo>`. Anything else (a submodule's
/// `.git` file) is not a worktree link.
fn worktree_owner(checkout: &Path, dot_git_file: &Path) -> Option<String> {
    let content = fs::read_to_string(dot_git_file).ok()?;
    let target = content
        .lines()
        .find_map(|line| line.strip_prefix(GITDIR_PREFIX))?
        .trim();
    let admin_dir = normalize_lexically(&join_relative(checkout, target));
    if let Ok(common) = fs::read_to_string(admin_dir.join(COMMONDIR_FILE)) {
        let common = normalize_lexically(&join_relative(&admin_dir, common.trim()));
        let repo = if common.file_name().is_some_and(|name| name == DOT_GIT) {
            common.parent()?.to_path_buf()
        } else {
            common
        };
        let repo = path_string(&repo);
        return (!repo.is_empty()).then_some(repo);
    }
    let target = path_string(&admin_dir);
    let (repo, _) = target.split_once(GIT_WORKTREES_SEGMENT)?;
    (!repo.is_empty()).then(|| repo.to_string())
}

/// `path` itself when absolute, else `path` resolved against `base`.
fn join_relative(base: &Path, path: &str) -> PathBuf {
    if Path::new(path).is_absolute() {
        PathBuf::from(path)
    } else {
        base.join(path)
    }
}

/// Display name for a repository or task path: its last component.
pub fn display_name(path: &str) -> String {
    let path = trim_sep(path);
    path.rsplit(SEP)
        .find(|s| !s.is_empty())
        .unwrap_or(path)
        .to_string()
}

fn trim_sep(path: &str) -> &str {
    let trimmed = path.trim_end_matches(SEP);
    if trimmed.is_empty() {
        path
    } else {
        trimmed
    }
}

/// Remove `.` and `..` components without touching the filesystem, so a
/// relative `gitdir:` yields the same repository key as an absolute one.
/// (Canonicalizing would resolve symlinks and diverge from the unresolved
/// paths the other rules produce.)
fn normalize_lexically(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn path_string(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn s(path: &Path) -> String {
        path.to_string_lossy().into_owned()
    }

    #[test]
    fn claude_worktree_path_resolves_without_the_filesystem() {
        let got = resolve_from_path("/work/app/.claude/worktrees/agent-a1/apps/web/").unwrap();
        assert_eq!(got.repo_path, "/work/app");
        assert_eq!(got.task_path, "/work/app/.claude/worktrees/agent-a1");
        assert_eq!(got.basis, RepoBasis::ClaudeWorktreePath);
        assert!(!got.inferred_as_of_now);
        // A removed Claude worktree still resolves: nothing is read from disk.
        assert_eq!(
            resolve("/gone/app/.claude/worktrees/x").repo_path,
            "/gone/app"
        );
    }

    #[test]
    fn plain_path_is_not_a_claude_worktree() {
        assert_eq!(resolve_from_path("/work/app/src"), None);
        assert_eq!(resolve_from_path("/work/app/.claude/worktrees/"), None);
    }

    #[test]
    fn subdirectory_of_a_main_checkout_resolves_to_the_checkout_as_of_now() {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("app");
        fs::create_dir_all(repo.join(".git")).unwrap();
        fs::create_dir_all(repo.join("crates/core")).unwrap();

        let got = resolve(&s(&repo.join("crates/core")));

        assert_eq!(got.repo_path, s(&repo));
        assert_eq!(got.task_path, s(&repo));
        assert_eq!(got.basis, RepoBasis::GitDir);
        assert!(got.inferred_as_of_now);
    }

    #[test]
    fn git_worktrees_resolve_to_their_owning_repo_as_separate_tasks() {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("app");
        fs::create_dir_all(repo.join(".git/worktrees/feature-a")).unwrap();
        fs::create_dir_all(repo.join(".git/worktrees/feature-b")).unwrap();
        // Two worktrees, possibly on the same branch: each is its own task.
        let wt_a = tmp.path().join("app-feature-a");
        let wt_b = tmp.path().join("elsewhere/app-feature-b");
        fs::create_dir_all(&wt_a).unwrap();
        fs::create_dir_all(wt_b.join("src")).unwrap();
        fs::write(
            wt_a.join(".git"),
            format!("gitdir: {}\n", s(&repo.join(".git/worktrees/feature-a"))),
        )
        .unwrap();
        // A relative gitdir is resolved against the worktree directory.
        fs::write(
            wt_b.join(".git"),
            "gitdir: ../../app/.git/worktrees/feature-b\n",
        )
        .unwrap();

        let a = resolve(&s(&wt_a));
        let b = resolve(&s(&wt_b.join("src")));

        assert_eq!(a.repo_path, s(&repo));
        assert_eq!(a.task_path, s(&wt_a));
        assert_eq!(a.basis, RepoBasis::GitWorktreeFile);
        assert!(a.inferred_as_of_now);
        assert_eq!(b.repo_path, s(&repo));
        assert_eq!(b.task_path, s(&wt_b));
        assert_ne!(a.task_path, b.task_path);
    }

    #[test]
    fn a_removed_worktree_or_non_repo_path_groups_by_its_recorded_cwd() {
        let tmp = TempDir::new().unwrap();
        let gone = tmp.path().join("removed-worktree/src/");

        let got = resolve(&s(&gone));

        assert_eq!(got.basis, RepoBasis::RecordedCwd);
        assert_eq!(got.repo_path, s(&tmp.path().join("removed-worktree/src")));
        assert_eq!(got.repo_path, got.task_path);
        assert!(!got.inferred_as_of_now);
    }

    #[test]
    fn a_removed_worktree_inside_a_repository_is_not_merged_into_it() {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("app");
        fs::create_dir_all(repo.join(".git")).unwrap();
        // `git worktree remove` left nothing at the recorded cwd.
        let gone = repo.join(".worktrees/feat");

        let got = resolve(&s(&gone));

        assert_eq!(got.basis, RepoBasis::RecordedCwd);
        assert_eq!(got.repo_path, s(&gone));
        assert!(!got.inferred_as_of_now);
    }

    #[test]
    fn a_relative_cwd_is_never_resolved_against_the_digest_directory() {
        let got = resolve("app/src");

        assert_eq!(got.basis, RepoBasis::RecordedCwd);
        assert_eq!(got.repo_path, "app/src");
    }

    #[test]
    fn worktrees_of_a_bare_repository_group_under_it_via_commondir() {
        let tmp = TempDir::new().unwrap();
        let bare = tmp.path().join("app.git");
        let admin = bare.join("worktrees/feat");
        fs::create_dir_all(&admin).unwrap();
        fs::write(admin.join("commondir"), "../..\n").unwrap();
        let wt = tmp.path().join("feat");
        fs::create_dir_all(&wt).unwrap();
        fs::write(wt.join(".git"), format!("gitdir: {}\n", s(&admin))).unwrap();

        let got = resolve(&s(&wt));

        assert_eq!(got.repo_path, s(&bare));
        assert_eq!(got.task_path, s(&wt));
        assert_eq!(got.basis, RepoBasis::GitWorktreeFile);
    }

    #[test]
    fn commondir_naming_a_dot_git_dir_resolves_to_its_parent() {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("app");
        // A renamed admin dir: only `commondir` links it back to the repository.
        let admin = repo.join(".git/worktrees/feat1");
        fs::create_dir_all(&admin).unwrap();
        fs::write(admin.join("commondir"), "../..\n").unwrap();
        let wt = tmp.path().join("feat");
        fs::create_dir_all(&wt).unwrap();
        fs::write(wt.join(".git"), format!("gitdir: {}\n", s(&admin))).unwrap();

        assert_eq!(resolve(&s(&wt)).repo_path, s(&repo));
    }

    #[test]
    fn a_dot_git_file_that_is_not_a_worktree_link_is_its_own_repo() {
        let tmp = TempDir::new().unwrap();
        let sub = tmp.path().join("parent/vendor/lib");
        fs::create_dir_all(&sub).unwrap();
        fs::write(sub.join(".git"), "gitdir: ../../.git/modules/lib\n").unwrap();

        let got = resolve(&s(&sub));

        assert_eq!(got.repo_path, s(&sub));
        assert_eq!(got.basis, RepoBasis::GitDir);
    }

    #[test]
    fn display_name_is_the_last_component() {
        assert_eq!(display_name("/work/app/"), "app");
        assert_eq!(display_name("app"), "app");
        assert_eq!(display_name("/"), "/");
    }
}

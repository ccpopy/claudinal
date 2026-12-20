//! Opt-in Git worktree isolation for parallel write workers in V2 Swarm mode.
//!
//! Worktrees are stored exclusively under `<claudinal_dir>/collaboration-v2/worktrees/<swarm_id>/<worker_name>`.
//! Removal strictly verifies containment inside the `worktrees/` directory and
//! only deletes branches prefixed with `claudinal/swarm-`.

use std::path::{Component, Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::child_process::hide_std_window;
use crate::collab::store::validate_id;
use crate::collab::types::normalize_worker_name;
use crate::error::{Error, Result};

const WORKTREE_BRANCH_PREFIX: &str = "claudinal/swarm-";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WorkerWorktree {
    pub path: PathBuf,
    pub branch: String,
    pub repo_root: PathBuf,
}

pub fn is_git_repo(cwd: &Path) -> bool {
    if !cwd.is_dir() {
        return false;
    }
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(cwd)
        .args(["rev-parse", "--is-inside-work-tree"]);
    hide_std_window(&mut cmd);
    cmd.output().ok().is_some_and(|out| {
        out.status.success() && String::from_utf8_lossy(&out.stdout).trim() == "true"
    })
}

pub fn git_repo_root(cwd: &Path) -> Result<PathBuf> {
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(cwd)
        .args(["rev-parse", "--show-toplevel"]);
    hide_std_window(&mut cmd);
    let out = cmd
        .output()
        .map_err(|err| Error::Other(format!("failed to run git rev-parse: {err}")))?;
    if !out.status.success() {
        return Err(Error::Other(format!(
            "not a git repository: {}",
            cwd.display()
        )));
    }
    let raw = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if raw.is_empty() {
        return Err(Error::Other(format!(
            "empty git root for {}",
            cwd.display()
        )));
    }
    Ok(PathBuf::from(raw))
}

pub fn create_worker_worktree_in(
    worktrees_root: &Path,
    repo_cwd: &Path,
    swarm_id: &str,
    worker_name: &str,
) -> Result<WorkerWorktree> {
    validate_id(swarm_id)?;
    let normalized_worker = normalize_worker_name(worker_name)?;

    if !is_git_repo(repo_cwd) {
        return Err(Error::Other(format!(
            "worktree isolation requires a git repository: {}",
            repo_cwd.display()
        )));
    }
    let repo_root = git_repo_root(repo_cwd)?;
    if !git_ref_exists(&repo_root, "HEAD") {
        return Err(Error::Other(
            "git repository has no commits (HEAD missing); commit once before using worktree mode"
                .into(),
        ));
    }

    std::fs::create_dir_all(worktrees_root).map_err(Error::from)?;
    let swarm_dir = worktrees_root.join(swarm_id);
    std::fs::create_dir_all(&swarm_dir).map_err(Error::from)?;

    let target_path = swarm_dir.join(&normalized_worker);
    ensure_strictly_inside(worktrees_root, &target_path)?;

    if target_path.try_exists()? {
        return Err(Error::Other(format!(
            "工作树已存在，请先处理已有目录：{}",
            target_path.display()
        )));
    }

    let short_swarm: String = swarm_id
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(8)
        .map(|c| c.to_ascii_lowercase())
        .collect();
    let short_swarm = if short_swarm.is_empty() {
        "run".to_string()
    } else {
        short_swarm
    };

    let base_branch = format!("{WORKTREE_BRANCH_PREFIX}{short_swarm}-{normalized_worker}");
    let branch = if git_branch_exists(&repo_root, &base_branch) {
        let suffix = &Uuid::new_v4().simple().to_string()[..4];
        format!("{base_branch}-{suffix}")
    } else {
        base_branch
    };

    run_git_checked(
        &repo_root,
        &[
            "worktree",
            "add",
            "-b",
            &branch,
            &target_path.display().to_string(),
            "HEAD",
        ],
    )?;

    Ok(WorkerWorktree {
        path: target_path,
        branch,
        repo_root,
    })
}

pub enum WorktreeRemoval {
    Merged,
    Squashed { tip: String, landed: String },
    Discard,
}

/// Returns false when the tree or branch was retained. Only the desktop's
/// explicit discard action may discard a dirty tree or an unmerged branch.
pub fn remove_worker_worktree_in(
    worktrees_root: &Path,
    repo_cwd: &Path,
    worktree_path: &Path,
    branch: Option<&str>,
    removal: WorktreeRemoval,
) -> Result<bool> {
    let discard = matches!(removal, WorktreeRemoval::Discard);
    ensure_strictly_inside(worktrees_root, worktree_path)?;
    let Some(branch) = branch.filter(|name| name.starts_with(WORKTREE_BRANCH_PREFIX)) else {
        return Ok(false);
    };
    let present = worktree_path.try_exists()?;
    if !present && !git_branch_exists(repo_cwd, branch) {
        return Ok(true);
    }
    if present {
        // A user may have switched branches, detached HEAD or moved the original repo.
        if !worktree_path.join(".git").is_file()
            || run_git_checked(worktree_path, &["rev-parse", "--abbrev-ref", "HEAD"])?.trim()
                != branch
        {
            return Ok(false);
        }
    }
    if !discard {
        if present
            && !run_git_checked(
                worktree_path,
                &[
                    "--no-optional-locks",
                    "status",
                    "--porcelain",
                    "--untracked-files=all",
                    "--ignored=matching",
                ],
            )?
            .is_empty()
        {
            return Ok(false);
        }
        let full_ref = format!("refs/heads/{branch}");
        if let WorktreeRemoval::Squashed { tip, landed } = &removal {
            if run_git_checked(repo_cwd, &["rev-parse", "--verify", &full_ref])?.trim() != tip
                || run_git_checked(repo_cwd, &["merge-base", landed, "HEAD"])?.trim() != landed
            {
                return Ok(false);
            }
        } else if run_git_checked(
            repo_cwd,
            &[
                "branch",
                "--merged",
                "HEAD",
                "--format=%(refname)",
                "--list",
                branch,
            ],
        )?
        .lines()
        .all(|name| name != full_ref)
        {
            return Ok(false);
        }
    }
    if present {
        let path = worktree_path.to_string_lossy();
        let mut args = vec!["worktree", "remove"];
        if discard {
            args.push("--force");
        }
        args.push(&path);
        run_git_checked(repo_cwd, &args)?;
    }
    if let WorktreeRemoval::Squashed { tip, .. } = removal {
        run_git_checked(
            repo_cwd,
            &["update-ref", "-d", &format!("refs/heads/{branch}"), &tip],
        )?;
    } else {
        run_git_checked(
            repo_cwd,
            &["branch", if discard { "-D" } else { "-d" }, "--", branch],
        )?;
    }
    if let Some(parent) = worktree_path
        .parent()
        .filter(|parent| *parent != worktrees_root)
    {
        let _ = std::fs::remove_dir(parent); // Only removes an empty swarm directory.
    }
    Ok(true)
}

/// Result of folding a worker's worktree branch back into the main checkout.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeMergeOutcome {
    /// `merged`, `conflict`, or `nothing_to_merge`.
    pub status: String,
    pub base_branch: String,
    pub worker_branch: String,
    pub worker_commit: String,
    pub commit: Option<String>,
    pub files: Vec<String>,
    pub conflicted_files: Vec<String>,
    /// True when pending worker edits were snapshotted into a commit first.
    pub snapshot_committed: bool,
}

/// Commit pending worktree edits, then merge the worker branch into the main
/// checkout's current branch. A conflict rolls back only this merge.
pub fn merge_worker_worktree(
    repo_cwd: &Path,
    worktree_path: &Path,
    branch: &str,
    squash: bool,
    message: &str,
) -> Result<WorktreeMergeOutcome> {
    if !branch.starts_with(WORKTREE_BRANCH_PREFIX) {
        return Err(Error::Other(format!(
            "refusing to merge non-swarm branch: {branch}"
        )));
    }
    let repo_root = git_repo_root(repo_cwd)?;
    let repo_cwd = repo_root.as_path();
    let base_branch = run_git_checked(repo_cwd, &["symbolic-ref", "--short", "-q", "HEAD"])
        .map(|s| s.trim().to_string())
        .ok()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| Error::Other("主工作区处于分离 HEAD，无法合并，请先切回分支".into()))?;
    if base_branch == branch {
        return Err(Error::Other(
            "主工作区当前就在助手分支上，无法自我合并".into(),
        ));
    }
    let main_git = idle_git_dir(repo_cwd)?;
    let before = run_git_checked(repo_cwd, &["rev-parse", "HEAD"])?;
    let before = before.trim();
    let main_dirty = run_git_checked(
        repo_cwd,
        &[
            "--no-optional-locks",
            "status",
            "--porcelain",
            "--untracked-files=no",
        ],
    )?;
    if !main_dirty.trim().is_empty() {
        return Err(Error::Other(format!(
            "主工作区有未提交的改动，请先提交或用 git stash 收起后再合并：\n{}",
            main_dirty.trim()
        )));
    }

    let mut snapshot_committed = false;
    if worktree_path.try_exists()? {
        if !worktree_path.join(".git").is_file() {
            return Err(Error::Other("助手目录不是独立 Git 工作树".into()));
        }
        let common = |cwd: &Path| -> Result<PathBuf> {
            let dir = run_git_checked(
                cwd,
                &["rev-parse", "--path-format=absolute", "--git-common-dir"],
            )?;
            Ok(std::fs::canonicalize(dir.trim())?)
        };
        if common(repo_cwd)? != common(worktree_path)? {
            return Err(Error::Other("助手工作树不属于当前仓库".into()));
        }
        idle_git_dir(worktree_path)?;
        let head = run_git_checked(worktree_path, &["rev-parse", "--abbrev-ref", "HEAD"])?;
        if head.trim() != branch {
            return Err(Error::Other(format!(
                "助手工作树当前不在分支 {branch} 上（实际为 {}），已停止合并",
                head.trim()
            )));
        }
        let dirty = run_git_checked(
            worktree_path,
            &[
                "--no-optional-locks",
                "status",
                "--porcelain",
                "--untracked-files=all",
            ],
        )?;
        if !dirty.trim().is_empty() {
            run_git_checked(worktree_path, &["add", "-A"])?;
            run_git_with_identity(worktree_path, &["commit", "-m", message])?;
            snapshot_committed = true;
        }
    }

    let tip = run_git_checked(
        repo_cwd,
        &["rev-parse", "--verify", &format!("refs/heads/{branch}")],
    )?;
    let tip = tip.trim();
    // merge-ort can overwrite ignored files even with --no-overwrite-ignore.
    // Check incoming additions and directory/file replacements against the actual checkout.
    let incoming = git_paths(
        repo_cwd,
        &[
            "diff",
            "--no-renames",
            "--name-only",
            "-z",
            "--diff-filter=AT",
            &format!("{before}...{tip}"),
        ],
    )?;
    for name in &incoming {
        let path = Path::new(name);
        for part in path.ancestors().filter(|p| !p.as_os_str().is_empty()) {
            if !repo_cwd
                .join(part)
                .symlink_metadata()
                .is_ok_and(|m| part == path || !m.is_dir())
            {
                continue;
            }
            let untracked = git_paths(
                repo_cwd,
                &[
                    "--literal-pathspecs",
                    "ls-files",
                    "--others",
                    "--directory",
                    "-z",
                    "--",
                    part.to_str().unwrap(),
                ],
            )?;
            if let Some(local) = untracked.first() {
                return Err(Error::Other(format!(
                    "合并会覆盖主工作区的本地文件：{local}"
                )));
            }
        }
    }
    let mut result = WorktreeMergeOutcome {
        status: "nothing_to_merge".into(),
        base_branch,
        worker_branch: branch.to_string(),
        worker_commit: tip.into(),
        commit: Some(before.into()),
        files: Vec::new(),
        conflicted_files: Vec::new(),
        snapshot_committed,
    };
    let merge = if squash {
        run_git_with_identity(
            repo_cwd,
            &[
                "merge",
                "--no-autostash",
                "--no-overwrite-ignore",
                "--squash",
                tip,
            ],
        )
    } else {
        run_git_with_identity(
            repo_cwd,
            &[
                "merge",
                "--no-autostash",
                "--no-overwrite-ignore",
                "--no-ff",
                "--commit",
                "-m",
                message,
                tip,
            ],
        )
    };
    if let Err(err) = merge {
        result.conflicted_files =
            git_paths(repo_cwd, &["diff", "--name-only", "-z", "--diff-filter=U"])?;
        if main_git.join("MERGE_HEAD").is_file() {
            run_git_checked(repo_cwd, &["merge", "--abort"])?;
        } else if squash && !result.conflicted_files.is_empty() {
            run_git_checked(repo_cwd, &["reset", "--merge", before])?;
        }
        if result.conflicted_files.is_empty() {
            return Err(err);
        }
        result.status = "conflict".into();
        result.commit = None;
        return Ok(result);
    }
    if squash {
        if git_paths(repo_cwd, &["diff", "--cached", "--name-only", "-z"])?.is_empty() {
            let msg = main_git.join("SQUASH_MSG");
            if msg.try_exists()? {
                std::fs::remove_file(msg)?;
            }
            return Ok(result);
        }
        if let Err(err) = run_git_with_identity(repo_cwd, &["commit", "-m", message]) {
            run_git_checked(repo_cwd, &["reset", "--merge", before])?;
            return Err(err);
        }
    }
    let after = run_git_checked(repo_cwd, &["rev-parse", "HEAD"])?;
    if after.trim() != before {
        result.status = "merged".into();
        result.files = git_paths(
            repo_cwd,
            &["diff", "--name-only", "-z", before, after.trim()],
        )?;
        result.commit = Some(after.trim().into());
    }
    Ok(result)
}

fn git_paths(cwd: &Path, args: &[&str]) -> Result<Vec<String>> {
    Ok(run_git_checked(cwd, args)?
        .split_terminator('\0')
        .map(str::to_string)
        .collect())
}

fn idle_git_dir(cwd: &Path) -> Result<PathBuf> {
    let dir = PathBuf::from(run_git_checked(cwd, &["rev-parse", "--absolute-git-dir"])?.trim());
    for marker in [
        "MERGE_HEAD",
        "SQUASH_MSG",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
        "rebase-merge",
        "rebase-apply",
        "sequencer",
    ] {
        if dir.join(marker).try_exists()? {
            return Err(Error::Other(format!(
                "{} 中有未结束的 Git 操作（{marker}）",
                cwd.display()
            )));
        }
    }
    Ok(dir)
}

/// Runs a committing git command, supplying a fallback identity only when the
/// repository has none configured (never overrides the user's identity).
fn run_git_with_identity(cwd: &Path, args: &[&str]) -> Result<String> {
    let has_identity = run_git_checked(cwd, &["config", "user.email"])
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);
    if has_identity {
        return run_git_checked(cwd, args);
    }
    let mut full = vec![
        "-c",
        "user.name=Claudinal Swarm",
        "-c",
        "user.email=swarm@claudinal.local",
    ];
    full.extend_from_slice(args);
    run_git_checked(cwd, &full)
}

fn git_ref_exists(repo_root: &Path, rev: &str) -> bool {
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(repo_root)
        .args(["rev-parse", "--verify", rev]);
    hide_std_window(&mut cmd);
    cmd.output().ok().is_some_and(|out| out.status.success())
}

fn git_branch_exists(repo_root: &Path, branch: &str) -> bool {
    let full_ref = format!("refs/heads/{branch}");
    git_ref_exists(repo_root, &full_ref)
}

fn run_git_checked(cwd: &Path, args: &[&str]) -> Result<String> {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(cwd).args(args);
    hide_std_window(&mut cmd);
    let out = cmd
        .output()
        .map_err(|err| Error::Other(format!("failed to run git {:?}: {err}", args)))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(Error::Other(format!(
            "git {:?} failed (exit {:?}): {}",
            args,
            out.status.code(),
            String::from_utf8_lossy(&out.stderr).trim()
        )))
    }
}

/// Ensure `target` is strictly a descendant of `root` (never equal to `root` and
/// never escaping via `..` or symlinks).
fn ensure_strictly_inside(root: &Path, target: &Path) -> Result<()> {
    let norm_root = canonical_or_lexical(root);
    let norm_target = canonical_or_lexical(target);
    let root_key = path_compare_key(&norm_root);
    let target_key = path_compare_key(&norm_target);

    if target_key == root_key
        || !target_key
            .strip_prefix(&root_key)
            .is_some_and(|rest| rest.starts_with('/'))
    {
        return Err(Error::Other(format!(
            "refusing to operate on path outside collaboration worktrees directory: {}",
            target.display()
        )));
    }
    Ok(())
}

fn canonical_or_lexical(path: &Path) -> PathBuf {
    if let Ok(canon) = std::fs::canonicalize(path) {
        return strip_verbatim_prefix(canon);
    }
    // Canonicalize the deepest existing ancestor so symlinks/short-names match on Windows/macOS.
    let mut tail = Vec::new();
    let mut cursor = path;
    while !cursor.exists() {
        if let Some(name) = cursor.file_name() {
            tail.push(name.to_os_string());
        } else {
            break;
        }
        match cursor.parent() {
            Some(parent) => cursor = parent,
            None => break,
        }
    }
    let mut base = if cursor.exists() {
        std::fs::canonicalize(cursor)
            .map(strip_verbatim_prefix)
            .unwrap_or_else(|_| lexical_normalize(cursor))
    } else {
        lexical_normalize(path)
    };
    for part in tail.into_iter().rev() {
        base.push(part);
    }
    lexical_normalize(&base)
}

fn strip_verbatim_prefix(path: PathBuf) -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        let s = path.to_string_lossy();
        if let Some(stripped) = s.strip_prefix(r"\\?\") {
            return PathBuf::from(stripped);
        }
    }
    path
}

fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(part) => out.push(part),
        }
    }
    out
}

fn path_compare_key(path: &Path) -> String {
    let unified = path.to_string_lossy().replace('\\', "/");
    let trimmed = unified.trim_end_matches('/').to_string();
    if cfg!(target_os = "windows") {
        trimmed.to_ascii_lowercase()
    } else {
        trimmed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(prefix: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("{prefix}-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn init_temp_repo(dir: &Path) {
        run_git_checked(dir, &["init"]).unwrap();
        run_git_checked(dir, &["config", "user.email", "test@claudinal.local"]).unwrap();
        run_git_checked(dir, &["config", "user.name", "Claudinal Test"]).unwrap();
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/main.rs"), "fn main() {}\n").unwrap();
        run_git_checked(dir, &["add", "."]).unwrap();
        run_git_checked(dir, &["commit", "-m", "init"]).unwrap();
    }

    #[test]
    fn worktree_preserves_dirty_and_unmerged_changes_until_explicit_discard() {
        let tmp = TempDir::new("claudinal-worktree-test");
        let repo = tmp.0.join("repo");
        let wt_root = tmp.0.join("worktrees");
        std::fs::create_dir_all(&repo).unwrap();
        assert!(!is_git_repo(&repo));

        init_temp_repo(&repo);
        assert!(is_git_repo(&repo));

        let wt = create_worker_worktree_in(&wt_root, &repo, "swarm-abcdef12", "Coder_1").unwrap();
        assert!(wt.path.is_dir());
        assert_eq!(wt.branch, "claudinal/swarm-swarmabc-coder_1");
        assert!(wt.path.join("src/main.rs").is_file());

        // Modify file in isolated worktree; main repo remains untouched.
        std::fs::write(
            wt.path.join("src/main.rs"),
            "fn main() { println!(\"wt\"); }\n",
        )
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(repo.join("src/main.rs")).unwrap(),
            "fn main() {}\n"
        );

        assert!(!remove_worker_worktree_in(
            &wt_root,
            &repo,
            &wt.path,
            Some(&wt.branch),
            WorktreeRemoval::Merged
        )
        .unwrap());
        assert!(wt.path.join("src/main.rs").is_file());
        assert!(create_worker_worktree_in(&wt_root, &repo, "swarm-abcdef12", "Coder_1").is_err());
        run_git_checked(&wt.path, &["add", "src/main.rs"]).unwrap();
        run_git_checked(&wt.path, &["commit", "-m", "unmerged worker edit"]).unwrap();
        assert!(!remove_worker_worktree_in(
            &wt_root,
            &repo,
            &wt.path,
            Some(&wt.branch),
            WorktreeRemoval::Merged
        )
        .unwrap());
        assert!(git_branch_exists(&repo, &wt.branch));

        // Safety check: refusing to remove arbitrary user directory outside `wt_root`.
        assert!(remove_worker_worktree_in(
            &wt_root,
            &repo,
            &repo,
            Some("main"),
            WorktreeRemoval::Discard
        )
        .is_err());
        assert!(repo.join("src/main.rs").is_file());

        // Safe removal deletes worktree folder and `claudinal/swarm-*` branch.
        remove_worker_worktree_in(
            &wt_root,
            &repo,
            &wt.path,
            Some(&wt.branch),
            WorktreeRemoval::Discard,
        )
        .unwrap();
        assert!(!wt.path.exists());
        assert!(!git_branch_exists(&repo, &wt.branch));
    }

    #[test]
    fn merge_snapshots_worker_edits_and_merges_into_main() {
        let tmp = TempDir::new("claudinal-worktree-merge");
        let repo = tmp.0.join("repo");
        let wt_root = tmp.0.join("worktrees");
        std::fs::create_dir_all(&repo).unwrap();
        init_temp_repo(&repo);

        let wt = create_worker_worktree_in(&wt_root, &repo, "swarm-merge01", "coder").unwrap();
        std::fs::write(wt.path.join("src/lib.rs"), "pub fn f() {}\n").unwrap();

        let out = merge_worker_worktree(&repo, &wt.path, &wt.branch, false, "merge coder").unwrap();
        assert_eq!(out.status, "merged");
        assert!(out.snapshot_committed);
        assert_eq!(out.files, vec!["src/lib.rs".to_string()]);
        assert!(repo.join("src/lib.rs").is_file());

        // Nothing new: second merge is a no-op, and the merged branch is now removable.
        let again = merge_worker_worktree(&repo, &wt.path, &wt.branch, false, "again").unwrap();
        assert_eq!(again.status, "nothing_to_merge");
        assert!(remove_worker_worktree_in(
            &wt_root,
            &repo,
            &wt.path,
            Some(&wt.branch),
            WorktreeRemoval::Merged
        )
        .unwrap());
    }

    #[test]
    fn merge_conflict_is_aborted_and_reported() {
        let tmp = TempDir::new("claudinal-worktree-conflict");
        let repo = tmp.0.join("repo");
        let wt_root = tmp.0.join("worktrees");
        std::fs::create_dir_all(&repo).unwrap();
        init_temp_repo(&repo);

        let wt = create_worker_worktree_in(&wt_root, &repo, "swarm-conf01", "coder").unwrap();
        std::fs::write(wt.path.join("src/main.rs"), "fn main() { worker(); }\n").unwrap();
        std::fs::write(repo.join("src/main.rs"), "fn main() { base(); }\n").unwrap();
        run_git_checked(&repo, &["commit", "-am", "base edit"]).unwrap();

        let out = merge_worker_worktree(&repo, &wt.path, &wt.branch, true, "squash").unwrap();
        assert_eq!(out.status, "conflict");
        assert_eq!(out.conflicted_files, vec!["src/main.rs".to_string()]);
        // Compare trimmed: core.autocrlf may restore CRLF on Windows.
        assert_eq!(
            std::fs::read_to_string(repo.join("src/main.rs"))
                .unwrap()
                .trim_end(),
            "fn main() { base(); }"
        );
        assert!(run_git_checked(&repo, &["status", "--porcelain"])
            .unwrap()
            .trim()
            .is_empty());

        // Dirty main checkout is refused before touching anything.
        std::fs::write(repo.join("src/main.rs"), "dirty\n").unwrap();
        assert!(merge_worker_worktree(&repo, &wt.path, &wt.branch, false, "m").is_err());
    }

    #[test]
    fn squash_retry_and_cleanup_preserve_ignored_files_and_new_commits() {
        let tmp = TempDir::new("claudinal-squash-cleanup");
        let repo = tmp.0.join("repo");
        let root = tmp.0.join("worktrees");
        std::fs::create_dir_all(&repo).unwrap();
        init_temp_repo(&repo);
        let wt = create_worker_worktree_in(&root, &repo, "squash01", "coder").unwrap();
        std::fs::write(wt.path.join(".gitignore"), "keep.local\n").unwrap();
        std::fs::write(wt.path.join("中文.txt"), "new\n").unwrap();
        let merge = || merge_worker_worktree(&repo, &wt.path, &wt.branch, true, "squash").unwrap();
        let first = merge();
        assert_eq!(first.files, [".gitignore", "中文.txt"]);
        assert_eq!(merge().status, "nothing_to_merge");
        let cleanup = |out: &WorktreeMergeOutcome| {
            remove_worker_worktree_in(
                &root,
                &repo,
                &wt.path,
                Some(&wt.branch),
                WorktreeRemoval::Squashed {
                    tip: out.worker_commit.clone(),
                    landed: out.commit.clone().unwrap(),
                },
            )
            .unwrap()
        };
        std::fs::write(wt.path.join("keep.local"), "retain").unwrap();
        assert!(!cleanup(&first));
        assert_eq!(
            std::fs::read_to_string(wt.path.join("keep.local")).unwrap(),
            "retain"
        );
        std::fs::remove_file(wt.path.join("keep.local")).unwrap();
        std::fs::write(wt.path.join("later"), "more").unwrap();
        assert!(!cleanup(&first));
        run_git_checked(&wt.path, &["add", "later"]).unwrap();
        run_git_checked(&wt.path, &["commit", "-m", "later"]).unwrap();
        assert!(!cleanup(&first));
        let second = merge();
        assert_eq!(second.files, ["later"]);
        assert!(cleanup(&second));
        assert!(!wt.path.exists());
        assert!(!git_branch_exists(&repo, &wt.branch));
    }

    #[test]
    fn merge_preserves_an_existing_merge_and_ignored_target_file() {
        let tmp = TempDir::new("claudinal-merge-in-progress");
        let repo = tmp.0.join("repo");
        let root = tmp.0.join("worktrees");
        std::fs::create_dir_all(&repo).unwrap();
        init_temp_repo(&repo);
        let wt = create_worker_worktree_in(&root, &repo, "guard01", "coder").unwrap();
        std::fs::write(wt.path.join("local.txt"), "worker").unwrap();
        let marker = repo.join(".git/MERGE_HEAD");
        let head = run_git_checked(&repo, &["rev-parse", "HEAD"]).unwrap();
        std::fs::write(&marker, &head).unwrap();
        assert!(merge_worker_worktree(&repo, &wt.path, &wt.branch, false, "merge").is_err());
        assert_eq!(std::fs::read_to_string(&marker).unwrap(), head);
        assert_eq!(
            run_git_checked(&wt.path, &["rev-parse", "HEAD"]).unwrap(),
            head
        );
        std::fs::remove_file(marker).unwrap();
        std::fs::write(repo.join(".git/info/exclude"), "local.txt\n").unwrap();
        run_git_checked(&wt.path, &["add", "-f", "local.txt"]).unwrap();
        std::fs::write(repo.join("local.txt"), "local").unwrap();
        assert!(merge_worker_worktree(&repo, &wt.path, &wt.branch, false, "merge").is_err());
        assert_eq!(
            std::fs::read_to_string(repo.join("local.txt")).unwrap(),
            "local"
        );
    }

    #[test]
    fn worktree_rejects_path_traversal_inputs() {
        let tmp = TempDir::new("claudinal-worktree-safety");
        let repo = tmp.0.join("repo");
        let wt_root = tmp.0.join("worktrees");
        std::fs::create_dir_all(&repo).unwrap();
        init_temp_repo(&repo);

        assert!(create_worker_worktree_in(&wt_root, &repo, "../escape", "coder").is_err());
        assert!(create_worker_worktree_in(&wt_root, &repo, "swarm-1", "../escape").is_err());
        assert!(remove_worker_worktree_in(
            &wt_root,
            &repo,
            &wt_root,
            None,
            WorktreeRemoval::Discard
        )
        .is_err());
    }
}

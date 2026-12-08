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

/// Returns false when the tree or branch was retained. Only the desktop's
/// explicit discard action may discard a dirty tree or an unmerged branch.
pub fn remove_worker_worktree_in(
    worktrees_root: &Path,
    repo_cwd: &Path,
    worktree_path: &Path,
    branch: Option<&str>,
    discard: bool,
) -> Result<bool> {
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
        if run_git_checked(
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
    run_git_checked(
        repo_cwd,
        &["branch", if discard { "-D" } else { "-d" }, "--", branch],
    )?;
    if let Some(parent) = worktree_path
        .parent()
        .filter(|parent| *parent != worktrees_root)
    {
        let _ = std::fs::remove_dir(parent); // Only removes an empty swarm directory.
    }
    Ok(true)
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

        assert!(
            !remove_worker_worktree_in(&wt_root, &repo, &wt.path, Some(&wt.branch), false).unwrap()
        );
        assert!(wt.path.join("src/main.rs").is_file());
        assert!(create_worker_worktree_in(&wt_root, &repo, "swarm-abcdef12", "Coder_1").is_err());
        run_git_checked(&wt.path, &["add", "src/main.rs"]).unwrap();
        run_git_checked(&wt.path, &["commit", "-m", "unmerged worker edit"]).unwrap();
        assert!(
            !remove_worker_worktree_in(&wt_root, &repo, &wt.path, Some(&wt.branch), false).unwrap()
        );
        assert!(git_branch_exists(&repo, &wt.branch));

        // Safety check: refusing to remove arbitrary user directory outside `wt_root`.
        assert!(remove_worker_worktree_in(&wt_root, &repo, &repo, Some("main"), true).is_err());
        assert!(repo.join("src/main.rs").is_file());

        // Safe removal deletes worktree folder and `claudinal/swarm-*` branch.
        remove_worker_worktree_in(&wt_root, &repo, &wt.path, Some(&wt.branch), true).unwrap();
        assert!(!wt.path.exists());
        assert!(!git_branch_exists(&repo, &wt.branch));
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
        assert!(remove_worker_worktree_in(&wt_root, &repo, &wt_root, None, true).is_err());
    }
}

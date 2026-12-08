use std::path::{Component, Path, PathBuf};

use crate::collab::store::FileChangeRecord;
use crate::error::{Error, Result};
use crate::review_snapshot::{self, ReviewSnapshotStart, ReviewState};

const IGNORED_DIRS: &[&str] = &[
    ".git",
    ".claudinal",
    "node_modules",
    "target",
    "dist",
    "build",
    ".next",
    ".nuxt",
    ".venv",
    "venv",
    "__pycache__",
    ".cache",
    ".turbo",
    "out",
    "coverage",
    ".playwright",
    ".playwright-cli",
];

/// Compare the two frozen boundaries of this turn, including files that were dirty at dispatch.
pub async fn finish_turn_changes(
    baseline: Result<ReviewSnapshotStart>,
    allowed_paths: Option<&[String]>,
) -> Result<(Vec<FileChangeRecord>, Option<String>)> {
    let baseline = baseline?;
    if baseline.state == ReviewState::Unavailable {
        return Ok((Vec::new(), baseline.reason));
    }
    let end = review_snapshot::freeze(baseline.id.clone()).await?;
    if end.state == ReviewState::Unavailable {
        return Ok((Vec::new(), end.reason));
    }
    let result = review_snapshot::finish(baseline.id).await?;
    let changes = result
        .diff
        .files
        .into_iter()
        .filter(|file| {
            !file
                .path
                .split('/')
                .any(|name| IGNORED_DIRS.contains(&name))
        })
        .map(|file| {
            let lines: Vec<_> = file
                .hunks
                .iter()
                .flat_map(|hunk| &hunk.lines)
                .map(String::as_str)
                .collect();
            FileChangeRecord {
                allowed: allowed_paths.map(|paths| path_allowed(&file.path, paths)),
                path: file.path,
                change_type: match file.status.as_str() {
                    "A" => "added",
                    "D" => "deleted",
                    _ => "modified",
                }
                .into(),
                diff_preview: (!lines.is_empty())
                    .then(|| crate::collab::store::preview(&lines.join("\n"))),
            }
        })
        .collect();
    Ok((changes, result.review_reason))
}

pub fn normalize_allowed_paths(cwd: &str, raw_paths: &[String]) -> Result<Vec<String>> {
    let root = std::fs::canonicalize(cwd).map_err(Error::from)?;
    if !root.is_dir() {
        return Err(Error::Other(format!("cwd not a directory: {cwd}")));
    }
    let root = normalize_path(&root);
    let mut out = Vec::new();
    for raw in raw_paths {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let candidate = if Path::new(trimmed).is_absolute() {
            PathBuf::from(trimmed)
        } else {
            root.join(trimmed)
        };
        let normalized = normalize_path(&candidate);
        if !is_inside_or_equal(&normalized, &root) {
            return Err(Error::Other(format!(
                "allowed path is outside workspace: {trimmed}"
            )));
        }
        let rel = normalized
            .strip_prefix(&root)
            .map_err(|_| Error::Other(format!("allowed path is outside workspace: {trimmed}")))?;
        let rel = rel_to_slash(rel);
        out.push(if rel.is_empty() { ".".into() } else { rel });
    }
    out.sort();
    out.dedup();
    Ok(out)
}

pub fn path_allowed(path: &str, allowed_paths: &[String]) -> bool {
    let normalized = path.replace('\\', "/");
    let normalized = normalized.trim_start_matches("./");
    allowed_paths.iter().any(|allowed| {
        let allowed_norm = allowed.replace('\\', "/");
        let allowed_norm = allowed_norm.trim_start_matches("./").trim_end_matches('/');
        allowed_norm == "."
            || normalized == allowed_norm
            || normalized
                .strip_prefix(allowed_norm)
                .is_some_and(|tail| tail.starts_with('/'))
    })
}

fn normalize_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
            Component::RootDir => out.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(part) => out.push(part),
        }
    }
    out
}

fn is_inside_or_equal(path: &Path, root: &Path) -> bool {
    path == root || path.starts_with(root)
}

fn rel_to_slash(path: &Path) -> String {
    path.components()
        .filter_map(|component| match component {
            Component::Normal(part) => Some(part.to_string_lossy().to_string()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

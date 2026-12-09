use super::*;
use crate::commands::{parse_git_patch_with_paths, FileDiffNotice, WorktreeFileDiff};

/// One Git process identifies the starting commit and the exceptions to its tree.
pub(super) fn git_baseline(
    root: &Path,
    control: &Control,
    capture: &mut Capture,
) -> Option<(String, Vec<PathBuf>)> {
    let repo = root.ancestors().find(|dir| dir.join(".git").exists())?;
    let prefix = root.strip_prefix(repo).ok()?;
    let started = Instant::now();
    let bytes = review_git(
        root,
        &[
            "status",
            "--porcelain=v2",
            "--branch",
            "--no-ahead-behind",
            "--no-renames",
            "--ignore-submodules=all",
            "-z",
            "--untracked-files=all",
            "--",
            ".",
        ],
        control,
        MAX_COMMAND_BYTES,
    )
    .ok()?;
    let mut head = None;
    let mut paths = Vec::new();
    for record in std::str::from_utf8(&bytes).ok()?.split_terminator('\0') {
        if let Some(oid) = record.strip_prefix("# branch.oid ") {
            head = Some(oid);
            continue;
        }
        if record.starts_with('#') {
            continue;
        }
        let name = match record.as_bytes().first()? {
            b'1' => record.splitn(9, ' ').last()?,
            b'u' => record.splitn(11, ' ').last()?,
            b'?' => record.strip_prefix("? ")?,
            _ => return None,
        };
        let path = Path::new(name).strip_prefix(prefix).ok()?;
        if review_path(path) {
            paths.push(root.join(path));
        }
        if paths.len() > MAX_ENTRIES || control.check().is_err() {
            return None;
        }
    }
    capture.stats.enumerated_entries = paths.len();
    paths.sort_unstable();
    paths.dedup();
    capture.timings.enumeration_ms += started.elapsed().as_millis() as u64;
    Some((head.filter(|oid| valid_git_oid(oid))?.to_owned(), paths))
}

fn review_path(path: &Path) -> bool {
    safe_relative(path)
        && !path
            .components()
            .any(|c| c.as_os_str().to_str().is_some_and(skip))
}

struct GitChange<'a> {
    path: &'a str,
    status: &'a str,
    additions: u32,
    deletions: u32,
    binary: bool,
}

/// --raw --numstat -z --patch emits NUL-delimited status/path pairs, then
/// counts for the same paths in order, before the first byte of patch text.
fn split_diff(raw: &str) -> std::result::Result<(Vec<GitChange<'_>>, &str), String> {
    if raw.is_empty() {
        return Ok((Vec::new(), ""));
    }
    let (header, patch) = raw.split_once("\0\0").ok_or("Git 差异清单不完整")?;
    let mut records = header.split('\0').peekable();
    let mut changes = Vec::new();
    while let Some(meta) = records.next_if(|r| r.starts_with(':')) {
        let status = meta.rsplit(' ').next().ok_or("Git 状态缺失")?;
        let path = records.next().ok_or("Git 路径缺失")?;
        changes.push(GitChange {
            path,
            status,
            additions: 0,
            deletions: 0,
            binary: false,
        });
        if changes.len() > MAX_ENTRIES {
            return Err("Git 差异达到条目预算".into());
        }
    }
    for change in &mut changes {
        let mut stat = records.next().ok_or("Git 行数缺失")?.splitn(3, '\t');
        let additions = stat.next().unwrap_or_default();
        let deletions = stat.next().unwrap_or_default();
        if stat.next() != Some(change.path) {
            return Err("Git 行数与文件不匹配".into());
        }
        change.binary = additions == "-" && deletions == "-";
        if !change.binary {
            change.additions = additions.parse().map_err(|_| "无效的 Git 增加行数")?;
            change.deletions = deletions.parse().map_err(|_| "无效的 Git 删除行数")?;
        }
    }
    Ok((changes, patch))
}

pub(super) fn freeze_git(
    root: &Path,
    head: &str,
    dir: &Path,
    baseline: &Capture,
    known: &HashSet<String>,
    control: &Control,
    capture: &mut Capture,
) -> std::result::Result<(), String> {
    let started = Instant::now();
    let (output, untracked) = std::thread::scope(|scope| {
        let others = scope.spawn(|| {
            review_git(
                root,
                &[
                    "ls-files",
                    "--others",
                    "--exclude-standard",
                    "-z",
                    "--",
                    ".",
                ],
                control,
                MAX_COMMAND_BYTES,
            )
        });
        let mut cmd = std::process::Command::new("git");
        cmd.arg("-C").arg(root).args([
            "-c",
            "core.quotePath=false",
            "diff",
            "--raw",
            "--numstat",
            "-z",
            "--patch",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "--no-color",
            "--ignore-submodules=all",
            "--relative",
            "--unified=80",
            head,
            "--",
            ".",
        ]);
        (
            command_output(&mut cmd, control, MAX_COMMAND_BYTES),
            others.join().unwrap(),
        )
    });
    let (code, raw, truncated) = output?;
    let others = untracked?;
    if code != 0 && !truncated {
        return Err(format!("Git 审查读取失败（退出码 {code}）"));
    }
    let raw = String::from_utf8_lossy(&raw);
    let (changes, patch) = split_diff(&raw)?;
    let stored = if truncated {
        capture.partial("Git 差异达到预算，仅保留已确认的文件和行数");
        &raw[..raw.len() - patch.len()]
    } else {
        &raw
    };
    std::fs::write(dir.join("git.patch"), stored.as_bytes()).map_err(|err| err.to_string())?;
    capture.timings.enumeration_ms += started.elapsed().as_millis() as u64;
    capture.stats.enumerated_entries += changes.len();
    let paths: HashSet<_> = changes.iter().map(|f| f.path).collect();
    let others = std::str::from_utf8(&others).map_err(|err| err.to_string())?;
    let mut candidates: std::collections::BTreeSet<_> = others.split_terminator('\0').collect();
    candidates.extend(baseline.missing.iter().map(String::as_str));
    capture.excluded.extend(
        candidates
            .iter()
            .filter(|p| paths.contains(**p))
            .map(|p| (*p).to_owned()),
    );
    for path in candidates {
        if known.contains(path) || baseline.excluded.contains(path) || !review_path(Path::new(path))
        {
            continue;
        }
        control.check()?;
        // git rm --cached can leave a previously tracked file on disk. Compare
        // its two contents instead of reporting both a deletion and an addition.
        if paths.contains(path) && !baseline.missing.contains(path) {
            let object = format!("{head}:./{path}");
            let limit = control
                .max_file_bytes
                .min(control.max_bytes - capture.stats.captured_bytes);
            let bytes = review_git(
                root,
                &["cat-file", "--filters", &object],
                control,
                limit as usize,
            )?;
            let old = store_bytes(dir, "git", path.to_owned(), &bytes, 0, control, capture)?;
            capture.git_before.push(old);
        }
        capture_file(root, &root.join(path), dir, "end", control, capture, true);
    }
    Ok(())
}

pub(super) fn frozen_git_files(
    dir: &Path,
    baseline: &Capture,
    end: &Capture,
    control: &Control,
) -> Result<Vec<WorktreeFileDiff>> {
    let path = dir.join("git.patch");
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let bytes = bounded_read(&path, (3 * MAX_COMMAND_BYTES) as u64, Some(control))?;
    let raw = std::str::from_utf8(&bytes).map_err(|err| Error::Other(err.to_string()))?;
    let (changes, patch) = split_diff(raw).map_err(Error::Other)?;
    let mut hunks =
        parse_git_patch_with_paths(patch, changes.iter().map(|file| file.path)).into_iter();
    let overrides: HashSet<&str> = baseline
        .files
        .iter()
        .map(|f| f.path.as_str())
        .chain(
            baseline
                .missing
                .iter()
                .chain(&baseline.excluded)
                .chain(&end.excluded)
                .map(String::as_str),
        )
        .collect();
    let mut files = Vec::new();
    for change in changes {
        let parsed = hunks.next();
        if overrides.contains(change.path) || !review_path(Path::new(change.path)) {
            continue;
        }
        let notice = parsed
            .is_none()
            .then_some(FileDiffNotice::Truncated { shown_lines: 0 });
        files.push(WorktreeFileDiff {
            path: change.path.into(),
            old_path: None,
            status: change.status.into(),
            additions: change.additions,
            deletions: change.deletions,
            binary: change.binary,
            hunks: parsed.map_or_else(Vec::new, |f| f.hunks),
            eol_only: None,
            notice,
        });
    }
    Ok(files)
}

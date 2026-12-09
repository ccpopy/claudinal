use std::path::{Path, PathBuf};

use chrono::Utc;
use serde::{Deserialize, Serialize};

use crate::app_paths::claudinal_dir;
use crate::collab::types::{BoardMessage, SwarmSession};
use crate::error::{Error, Result};
use crate::fs_atomic::atomic_write_str;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CollabFlow {
    pub id: String,
    pub cwd: String,
    pub claude_session_id: Option<String>,
    pub user_prompt: String,
    pub status: String,
    pub created_at: String,
    pub updated_at: String,
    pub steps: Vec<CollabStep>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CollabStep {
    pub id: String,
    pub index: u32,
    pub provider: String,
    pub responsibility_scope: String,
    pub allowed_paths: Vec<String>,
    pub write_allowed: bool,
    pub status: String,
    pub input_prompt: String,
    pub started_at: Option<String>,
    pub ended_at: Option<String>,
    pub agent_run: Option<AgentRun>,
    pub changed_files: Vec<FileChangeRecord>,
    pub validation_results: Vec<VerificationRecord>,
    pub approval: Option<ApprovalRecord>,
    pub failure_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentRun {
    pub id: String,
    pub provider: String,
    pub command: Vec<String>,
    pub cwd: String,
    pub permission_mode: String,
    pub started_at: String,
    pub ended_at: String,
    pub exit_code: i32,
    pub stdout_path: String,
    pub stderr_path: String,
    pub output_path: Option<String>,
    pub stdout_preview: String,
    pub stderr_preview: String,
    pub structured_output: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FileChangeRecord {
    pub path: String,
    pub change_type: String,
    pub allowed: Option<bool>,
    #[serde(default)]
    pub diff_preview: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct VerificationRecord {
    pub id: String,
    pub command: String,
    pub cwd: String,
    pub started_at: String,
    pub ended_at: String,
    pub exit_code: i32,
    pub stdout_path: String,
    pub stderr_path: String,
    pub stdout_preview: String,
    pub stderr_preview: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApprovalRecord {
    pub decision: String,
    pub note: Option<String>,
    pub recorded_at: String,
}

pub fn now_rfc3339() -> String {
    Utc::now().to_rfc3339()
}

/// 协同存储根目录（V1 兼容）：跟随 Claudinal 应用本身的位置，不污染用户的 %APPDATA%
/// 也不污染每个项目的 cwd。
/// - 开发模式：current_exe 通常在 `target/debug/`，会沿 target → src-tauri 上溯到
///   仓库根，写到 `<repo>/.claudinal/collaboration-v1/`（cargo clean 不会清掉）
/// - Windows / Linux 打包：`<exe-dir>/.claudinal/collaboration-v1/`
/// - macOS .app bundle：跳出 `Foo.app/Contents/MacOS/` 写到 .app 同级目录
pub fn storage_root() -> Result<PathBuf> {
    Ok(claudinal_dir()?.join("collaboration-v1"))
}

pub fn flows_dir() -> Result<PathBuf> {
    Ok(storage_root()?.join("flows"))
}

pub fn runs_dir() -> Result<PathBuf> {
    Ok(storage_root()?.join("runs"))
}

/// V2 蜂群协同存储根目录：`<claudinal_dir>/collaboration-v2/`。
pub fn v2_storage_root() -> Result<PathBuf> {
    Ok(claudinal_dir()?.join("collaboration-v2"))
}

#[allow(dead_code)]
pub fn swarms_dir() -> Result<PathBuf> {
    Ok(v2_storage_root()?.join("swarms"))
}

fn runtime_sessions_path() -> Result<PathBuf> {
    Ok(storage_root()?.join("runtime-sessions.json"))
}

pub fn flow_path(flow_id: &str) -> Result<PathBuf> {
    validate_id(flow_id)?;
    Ok(flows_dir()?.join(format!("{flow_id}.json")))
}

pub fn read_flow(flow_id: &str) -> Result<CollabFlow> {
    let path = flow_path(flow_id)?;
    let raw = std::fs::read_to_string(&path).map_err(Error::from)?;
    serde_json::from_str(&raw).map_err(Error::from)
}

pub fn list_flows(cwd: Option<&str>) -> Result<Vec<CollabFlow>> {
    let dir = flows_dir()?;
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let target = cwd.map(normalize_cwd_for_match);
    let mut out = Vec::new();
    for entry in std::fs::read_dir(&dir).map_err(Error::from)? {
        let entry = entry.map_err(Error::from)?;
        let path = entry.path();
        if path.extension().and_then(|x| x.to_str()) != Some("json") {
            continue;
        }
        let raw = std::fs::read_to_string(&path).map_err(Error::from)?;
        let flow: CollabFlow = serde_json::from_str(&raw).map_err(Error::from)?;
        if let Some(t) = target.as_deref() {
            if normalize_cwd_for_match(&flow.cwd) != t {
                continue;
            }
        }
        out.push(flow);
    }
    out.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    Ok(out)
}

pub fn delete_flow(flow_id: &str) -> Result<bool> {
    let flow = match read_flow(flow_id) {
        Ok(flow) => flow,
        Err(Error::Io(err)) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(err),
    };
    delete_flow_artifacts(&flow)?;
    remove_file_if_exists(&flow_path(flow_id)?)?;
    remove_file_if_exists(&flows_dir()?.join(format!("{flow_id}.lock")))?;
    Ok(true)
}

pub fn delete_flows_for_session(cwd: &str, session_id: &str) -> Result<usize> {
    let flows = list_flows(Some(cwd))?;
    let mut deleted = 0;
    for flow in flows {
        let stored_session_id = flow.claude_session_id.as_deref();
        let resolved_session_id = stored_session_id
            .map(resolve_runtime_session_id)
            .transpose()?
            .flatten();
        let matches_session = stored_session_id == Some(session_id)
            || resolved_session_id.as_deref() == Some(session_id);
        if matches_session && delete_flow(&flow.id)? {
            deleted += 1;
        }
    }
    Ok(deleted)
}

// ---------------------------------------------------------------------------
// V2 Swarm Persistence (`<claudinal_dir>/collaboration-v2/swarms/`)
// ---------------------------------------------------------------------------

pub fn swarm_path_in(dir: &Path, swarm_id: &str) -> Result<PathBuf> {
    validate_id(swarm_id)?;
    Ok(dir.join(format!("{swarm_id}.json")))
}

pub fn swarm_board_jsonl_path_in(dir: &Path, swarm_id: &str) -> Result<PathBuf> {
    validate_id(swarm_id)?;
    Ok(dir.join(format!("{swarm_id}.board.jsonl")))
}

pub fn swarm_spills_dir_in(dir: &Path, swarm_id: &str) -> Result<PathBuf> {
    validate_id(swarm_id)?;
    Ok(dir.join(format!("{swarm_id}.spills")))
}

pub fn write_swarm_spill_in(
    dir: &Path,
    swarm_id: &str,
    name: &str,
    content: &str,
) -> Result<PathBuf> {
    validate_spill_filename(name)?;
    let spills_dir = swarm_spills_dir_in(dir, swarm_id)?;
    std::fs::create_dir_all(&spills_dir).map_err(Error::from)?;
    let path = spills_dir.join(name);
    atomic_write_str(&path, content)?;
    Ok(path)
}

pub fn write_swarm_in(dir: &Path, swarm: &mut SwarmSession) -> Result<()> {
    validate_id(&swarm.id)?;
    std::fs::create_dir_all(dir).map_err(Error::from)?;
    swarm.updated_at = now_rfc3339();
    let path = swarm_path_in(dir, &swarm.id)?;
    let text = serde_json::to_string_pretty(swarm).map_err(Error::from)?;
    atomic_write_str(&path, &text)
}

pub fn append_board_jsonl_in(dir: &Path, swarm_id: &str, message: &BoardMessage) -> Result<()> {
    validate_id(swarm_id)?;
    std::fs::create_dir_all(dir).map_err(Error::from)?;
    let path = swarm_board_jsonl_path_in(dir, swarm_id)?;
    let line = serde_json::to_string(message).map_err(Error::from)?;
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(Error::from)?;
    writeln!(file, "{line}").map_err(Error::from)?;
    file.flush().map_err(Error::from)?;
    Ok(())
}

pub fn read_swarm_in(dir: &Path, swarm_id: &str) -> Result<SwarmSession> {
    let path = swarm_path_in(dir, swarm_id)?;
    let raw = std::fs::read_to_string(&path).map_err(Error::from)?;
    serde_json::from_str(&raw).map_err(Error::from)
}

pub fn list_swarms_in(dir: &Path, cwd: Option<&str>) -> Result<Vec<SwarmSession>> {
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let target = cwd.map(normalize_cwd_for_match);
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).map_err(Error::from)? {
        let entry = entry.map_err(Error::from)?;
        let path = entry.path();
        if path.extension().and_then(|x| x.to_str()) != Some("json") {
            continue;
        }
        let raw = match std::fs::read_to_string(&path) {
            Ok(raw) => raw,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => return Err(Error::from(err)),
        };
        let swarm: SwarmSession = match serde_json::from_str(&raw) {
            Ok(swarm) => swarm,
            Err(err) => {
                tracing::warn!("skipping unreadable swarm file {}: {err}", path.display());
                continue;
            }
        };
        if let Some(t) = target.as_deref() {
            if normalize_cwd_for_match(&swarm.cwd) != t {
                continue;
            }
        }
        out.push(swarm);
    }
    out.sort_by(|a, b| {
        b.updated_at
            .cmp(&a.updated_at)
            .then_with(|| b.created_at.cmp(&a.created_at))
            .then_with(|| a.id.cmp(&b.id))
    });
    Ok(out)
}

pub fn delete_swarm_in(dir: &Path, swarm_id: &str) -> Result<bool> {
    let path = swarm_path_in(dir, swarm_id)?;
    let existed = path.is_file();
    if !existed {
        // Still clean up any stray board jsonl or spilled artifacts if present.
        let _ = remove_file_if_exists(&swarm_board_jsonl_path_in(dir, swarm_id)?);
        let _ = remove_dir_if_exists(&swarm_spills_dir_in(dir, swarm_id)?);
        return Ok(false);
    }
    remove_file_if_exists(&path)?;
    remove_file_if_exists(&swarm_board_jsonl_path_in(dir, swarm_id)?)?;
    remove_dir_if_exists(&swarm_spills_dir_in(dir, swarm_id)?)?;
    Ok(true)
}

fn delete_flow_artifacts(flow: &CollabFlow) -> Result<()> {
    for step in &flow.steps {
        if let Some(run) = &step.agent_run {
            remove_run_dir_if_exists(&run.id)?;
        }
        for record in &step.validation_results {
            remove_run_dir_if_exists(&record.id)?;
        }
    }
    Ok(())
}

fn remove_run_dir_if_exists(run_id: &str) -> Result<()> {
    validate_id(run_id)?;
    let dir = runs_dir()?.join(run_id);
    match std::fs::remove_dir_all(&dir) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(Error::from(err)),
    }
}

fn remove_file_if_exists(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(Error::from(err)),
    }
}

fn remove_dir_if_exists(path: &Path) -> Result<()> {
    match std::fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(Error::from(err)),
    }
}

pub fn record_runtime_session(runtime_session_id: &str, claude_session_id: &str) -> Result<()> {
    validate_id(runtime_session_id)?;
    validate_id(claude_session_id)?;

    std::fs::create_dir_all(storage_root()?)?;
    let path = runtime_sessions_path()?;
    let mut map = if path.is_file() {
        let raw = std::fs::read_to_string(&path).map_err(Error::from)?;
        serde_json::from_str::<std::collections::BTreeMap<String, String>>(&raw)
            .map_err(Error::from)?
    } else {
        std::collections::BTreeMap::new()
    };
    map.insert(
        runtime_session_id.to_string(),
        claude_session_id.to_string(),
    );
    let text = serde_json::to_string_pretty(&map).map_err(Error::from)?;
    atomic_write_str(&path, &text)?;
    rebind_swarms_for_runtime_session(runtime_session_id, claude_session_id)?;
    Ok(())
}

pub fn resolve_runtime_session_id(session_id: &str) -> Result<Option<String>> {
    validate_id(session_id)?;
    let path = runtime_sessions_path()?;
    if !path.is_file() {
        return Ok(None);
    }
    let raw = std::fs::read_to_string(&path).map_err(Error::from)?;
    let map = serde_json::from_str::<std::collections::BTreeMap<String, String>>(&raw)
        .map_err(Error::from)?;
    Ok(map.get(session_id).cloned())
}

fn rebind_swarms_for_runtime_session(
    runtime_session_id: &str,
    claude_session_id: &str,
) -> Result<()> {
    let dir = v2_storage_root()?.join("swarms");
    let mut swarms = list_swarms_in(&dir, None)?;
    for swarm in &mut swarms {
        if swarm.claude_session_id.as_deref() == Some(runtime_session_id) {
            swarm.claude_session_id = Some(claude_session_id.to_string());
            write_swarm_in(&dir, swarm)?;
        }
    }
    Ok(())
}

/// 跨平台 / 跨写法的 cwd 相等比较：
/// Windows 上 `F:\project\x` 与 `F:/project/x` 是同一目录，但严格字符串比较会判不等。
pub(crate) fn normalize_cwd_for_match(cwd: &str) -> String {
    let unified = cwd.replace('\\', "/");
    let trimmed = unified.trim_end_matches('/').to_string();
    if cfg!(target_os = "windows") {
        trimmed.to_ascii_lowercase()
    } else {
        trimmed
    }
}

pub fn write_text(path: &Path, text: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(Error::from)?;
    }
    std::fs::write(path, text).map_err(Error::from)
}

pub fn preview(text: &str) -> String {
    const MAX: usize = 4000;
    let normalized = text.replace('\0', "");
    let mut out = normalized.chars().take(MAX).collect::<String>();
    if normalized.chars().count() > MAX {
        out.push_str("\n...<truncated>");
    }
    out
}

pub(crate) fn validate_id(id: &str) -> Result<()> {
    let ok = !id.is_empty()
        && id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_');
    if ok {
        Ok(())
    } else {
        Err(Error::Other(format!("invalid collaboration id: {id}")))
    }
}

fn validate_spill_filename(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains("..")
        && name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'));
    if ok {
        Ok(())
    } else {
        Err(Error::Other(format!("invalid spill filename: {name}")))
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

    fn sample_swarm(id: &str, cwd: &str, session: Option<&str>) -> SwarmSession {
        SwarmSession {
            id: id.into(),
            title: "Architecture review".into(),
            goal: "Verify ACP transport".into(),
            cwd: cwd.into(),
            claude_session_id: session.map(str::to_string),
            mode: "discussion".into(),
            status: "active".into(),
            max_workers: 4,
            max_challenge_rounds: 3,
            created_at: "2026-12-08T10:00:00Z".into(),
            updated_at: "2026-12-08T10:00:00Z".into(),
            last_seq: 1,
            workers: vec![],
            board: vec![],
            verifications: vec![],
            pending_permissions: vec![],
        }
    }

    #[test]
    fn file_change_record_v1_json_backwards_compatible() {
        let legacy = r#"{"path":"src/main.rs","changeType":"modified","allowed":true}"#;
        let parsed: FileChangeRecord = serde_json::from_str(legacy).unwrap();
        assert_eq!(parsed.path, "src/main.rs");
        assert_eq!(parsed.change_type, "modified");
        assert_eq!(parsed.allowed, Some(true));
        assert_eq!(parsed.diff_preview, None);
    }

    #[test]
    fn swarm_atomic_write_read_list_board_jsonl_and_delete() {
        let temp = TempDir::new("claudinal-swarm-store");
        let dir = temp.0.join("swarms");

        let demo = temp.0.join("demo");
        let other = temp.0.join("other");
        let mut sw1 = sample_swarm("swarm-alpha", &demo.to_string_lossy(), Some("sess-1"));
        let mut sw2 = sample_swarm("swarm-beta", &other.to_string_lossy(), Some("sess-2"));
        write_swarm_in(&dir, &mut sw1).unwrap();
        write_swarm_in(&dir, &mut sw2).unwrap();

        let loaded = read_swarm_in(&dir, "swarm-alpha").unwrap();
        assert_eq!(loaded.id, "swarm-alpha");
        assert_eq!(loaded.title, "Architecture review");

        // Append board JSONL entries and ensure list_swarms skips .board.jsonl.
        let msg = BoardMessage {
            seq: 1,
            id: "msg-1".into(),
            swarm_id: "swarm-alpha".into(),
            author: "coordinator".into(),
            author_provider: Some("claude".into()),
            mentions: vec!["reviewer".into()],
            tags: vec!["DECISION".into()],
            text: "@reviewer [DECISION] ship stage 1".into(),
            reply_to_seq: None,
            spill_path: None,
            created_at: now_rfc3339(),
        };
        append_board_jsonl_in(&dir, "swarm-alpha", &msg).unwrap();
        append_board_jsonl_in(&dir, "swarm-alpha", &msg).unwrap();
        let jsonl =
            std::fs::read_to_string(swarm_board_jsonl_path_in(&dir, "swarm-alpha").unwrap())
                .unwrap();
        assert_eq!(jsonl.lines().count(), 2);

        let cwd = format!("{}/", demo.to_string_lossy().replace('\\', "/"));
        let filtered = list_swarms_in(&dir, Some(&cwd)).unwrap();
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].id, "swarm-alpha");
        let different_case = temp.0.join("Demo");
        let case_matches = list_swarms_in(&dir, Some(&different_case.to_string_lossy())).unwrap();
        assert_eq!(case_matches.len(), usize::from(cfg!(windows)));

        let all = list_swarms_in(&dir, None).unwrap();
        assert_eq!(all.len(), 2);

        // Delete removes both .json and .board.jsonl.
        assert!(delete_swarm_in(&dir, "swarm-alpha").unwrap());
        assert!(!delete_swarm_in(&dir, "swarm-alpha").unwrap());
        assert!(!swarm_path_in(&dir, "swarm-alpha").unwrap().exists());
        assert!(!swarm_board_jsonl_path_in(&dir, "swarm-alpha")
            .unwrap()
            .exists());
    }

    #[test]
    fn reject_invalid_swarm_ids() {
        let temp = TempDir::new("claudinal-swarm-id");
        assert!(swarm_path_in(&temp.0, "../evil").is_err());
        assert!(swarm_path_in(&temp.0, "").is_err());
        assert!(swarm_path_in(&temp.0, "foo/bar").is_err());
    }

    #[test]
    fn swarm_spill_write_validation_and_delete_cleanup() {
        let temp = TempDir::new("claudinal-swarm-spills");
        let dir = temp.0.join("swarms");
        let work = temp.0.join("repo");
        std::fs::create_dir_all(&work).unwrap();

        let mut sw = sample_swarm("swarm-spill-1", &work.to_string_lossy(), None);
        write_swarm_in(&dir, &mut sw).unwrap();

        let spill_path =
            write_swarm_spill_in(&dir, "swarm-spill-1", "board-7.md", "full detailed body")
                .unwrap();
        assert!(spill_path.is_file());
        assert_eq!(
            std::fs::read_to_string(&spill_path).unwrap(),
            "full detailed body"
        );
        assert_eq!(
            spill_path.parent().unwrap(),
            swarm_spills_dir_in(&dir, "swarm-spill-1").unwrap()
        );

        // Reject unsafe spill filenames and invalid swarm IDs.
        for bad_name in [
            "",
            ".",
            "..",
            "../evil.md",
            "sub/file.md",
            "a..b.md",
            "a b.md",
        ] {
            assert!(
                write_swarm_spill_in(&dir, "swarm-spill-1", bad_name, "x").is_err(),
                "expected invalid spill filename '{bad_name}' to fail"
            );
        }
        assert!(swarm_spills_dir_in(&dir, "../evil").is_err());

        // `list_swarms_in` ignores the `.spills` directory cleanly.
        assert_eq!(list_swarms_in(&dir, None).unwrap().len(), 1);

        // Deleting swarm removes `.json`, `.board.jsonl`, AND `.spills/` directory.
        assert!(delete_swarm_in(&dir, "swarm-spill-1").unwrap());
        assert!(!swarm_spills_dir_in(&dir, "swarm-spill-1").unwrap().exists());

        // Even when `.json` does not exist, delete cleans up stray `.spills/` directories.
        let stray = write_swarm_spill_in(&dir, "swarm-stray", "handoff-coder.md", "stray").unwrap();
        assert!(stray.is_file());
        assert!(!delete_swarm_in(&dir, "swarm-stray").unwrap());
        assert!(!swarm_spills_dir_in(&dir, "swarm-stray").unwrap().exists());
    }
}

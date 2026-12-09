//! Async ACP v1 JSON-RPC 2.0 over stdio client.
//!
//! Spawns unmodified ACP agents (such as `agy acp`, `codex-acp`, `opencode acp`,
//! or user-configured custom ACP servers) supervised by Claudinal's `ProcessTree`
//! (Windows Job Object / Unix process group) and streams normalized updates and
//! permission callbacks over Tokio channels.

#![allow(dead_code)]

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use uuid::Uuid;

use crate::child_process::hide_tokio_window;
use crate::collab::types::{
    PermissionOption, WorkerConfigOption, WorkerConfigOptionChoice, WorkerUsage,
};
use crate::error::Error;
use crate::proc::ProcessTree;

/// Maximum single NDJSON frame accepted from an ACP agent (16 MiB).
pub const MAX_ACP_LINE_BYTES: usize = 16 * 1024 * 1024;

/// Maximum stderr diagnostic lines retained per client.
const MAX_STDERR_LINES: usize = 200;

/// Default RPC timeout for non-prompt lifecycle calls (`initialize`, `session/new`, etc.).
const DEFAULT_RPC_TIMEOUT: Duration = Duration::from_secs(30);

/// Fast timeout for `probe_acp_initialize` in Settings UI.
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// Parent-host environment variables stripped before spawning child ACP agents
/// so nested CLIs never cross-bind to Claudinal's host Claude session or proxy.
pub const PARENT_HOST_ENV_KEYS: &[&str] = &[
    "CLAUDINAL_RUNTIME_SESSION_ID",
    "CLAUDINAL_RUNTIME_CWD",
    "CLAUDINAL_PERMISSION_BRIDGE_URL",
    "CLAUDINAL_PERMISSION_BRIDGE_TOKEN",
    "CLAUDINAL_COLLAB_BROKER_URL",
    "CLAUDINAL_COLLAB_BROKER_TOKEN",
    "CLAUDINAL_COLLAB_ENABLED",
    "CLAUDINAL_COLLAB_SETTINGS",
    "CLAUDECODE",
    "CLAUDE_CODE_ENTRYPOINT",
    "ANTHROPIC_BASE_URL",
    "ANTHROPIC_AUTH_TOKEN",
];

/// Marker prefix embedded when converting `AcpError::AuthRequired` into `crate::error::Error`.
pub const ACP_AUTH_REQUIRED_MARKER: &str = "ACP_AUTH_REQUIRED:";

#[derive(Debug, thiserror::Error)]
pub enum AcpError {
    #[error("{ACP_AUTH_REQUIRED_MARKER} {message}")]
    AuthRequired {
        message: String,
        data: Option<Value>,
    },
    #[error("ACP JSON-RPC error ({code}): {message}")]
    Rpc {
        code: i64,
        message: String,
        data: Option<Value>,
    },
    #[error("ACP request timed out: {method}")]
    Timeout { method: String },
    #[error("ACP process closed: {reason}")]
    Closed { reason: String },
    #[error("ACP protocol error: {0}")]
    Protocol(String),
    #[error("ACP io error: {0}")]
    Io(#[from] std::io::Error),
}

pub type AcpResult<T> = std::result::Result<T, AcpError>;

impl From<AcpError> for Error {
    fn from(err: AcpError) -> Self {
        match err {
            AcpError::Io(io) => Error::Io(io),
            other => Error::Other(other.to_string()),
        }
    }
}

pub fn is_auth_required_error(err: &Error) -> bool {
    err.to_string().contains(ACP_AUTH_REQUIRED_MARKER)
}

#[derive(Debug, Clone)]
pub struct AcpLaunchConfig {
    pub command: PathBuf,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub env: HashMap<String, String>,
    pub strip_parent_host_env: bool,
    pub is_antigravity: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AcpMcpEnvVar {
    pub name: String,
    pub value: String,
}

/// ACP v1 stdio MCP server entry. Note that `env` MUST serialize as an array of
/// `{ "name": "...", "value": "..." }` objects rather than a JSON map.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AcpMcpServer {
    pub name: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: Vec<AcpMcpEnvVar>,
}

impl AcpMcpServer {
    pub fn stdio(
        name: impl Into<String>,
        command: impl Into<String>,
        args: Vec<String>,
        env_map: HashMap<String, String>,
    ) -> Self {
        let mut env: Vec<AcpMcpEnvVar> = env_map
            .into_iter()
            .map(|(k, v)| AcpMcpEnvVar { name: k, value: v })
            .collect();
        env.sort_by(|a, b| a.name.cmp(&b.name));
        Self {
            name: name.into(),
            command: command.into(),
            args,
            env,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AcpAuthMethod {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default, rename = "type")]
    pub method_type: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AcpAgentCapabilities {
    pub load_session: bool,
    pub supports_resume: bool,
    pub supports_fork: bool,
    pub supports_close: bool,
    pub supports_additional_directories: bool,
    pub supports_system_prompt: bool,
    pub supports_image: bool,
    pub supports_embedded_context: bool,
    pub supports_auth_status: bool,
    pub raw: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AcpInitializeResult {
    pub protocol_version: u64,
    pub agent_name: Option<String>,
    pub agent_version: Option<String>,
    pub capabilities: AcpAgentCapabilities,
    pub auth_methods: Vec<AcpAuthMethod>,
    pub raw: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AcpSessionInfo {
    pub session_id: String,
    pub config_options: Vec<WorkerConfigOption>,
    pub meta: Option<Value>,
    pub system_prompt_accepted: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AcpPromptResult {
    pub stop_reason: String,
    pub raw: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AcpDiffContent {
    pub path: String,
    pub old_text: Option<String>,
    pub new_text: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AcpPlanEntry {
    pub content: String,
    pub priority: Option<String>,
    pub status: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum AcpUpdateEvent {
    AgentMessageChunk {
        #[serde(rename = "sessionId")]
        session_id: String,
        #[serde(rename = "messageId")]
        message_id: Option<String>,
        text: String,
    },
    AgentThoughtChunk {
        #[serde(rename = "sessionId")]
        session_id: String,
        #[serde(rename = "messageId")]
        message_id: Option<String>,
        text: String,
    },
    ToolCall {
        #[serde(rename = "sessionId")]
        session_id: String,
        #[serde(rename = "toolCallId")]
        tool_call_id: String,
        title: String,
        #[serde(rename = "toolKind")]
        tool_kind: Option<String>,
        status: Option<String>,
        #[serde(rename = "rawInput")]
        raw_input: Option<Value>,
        diffs: Vec<AcpDiffContent>,
    },
    ToolCallUpdate {
        #[serde(rename = "sessionId")]
        session_id: String,
        #[serde(rename = "toolCallId")]
        tool_call_id: String,
        title: Option<String>,
        #[serde(rename = "toolKind")]
        tool_kind: Option<String>,
        status: Option<String>,
        text: Option<String>,
        diffs: Vec<AcpDiffContent>,
        #[serde(rename = "rawOutput")]
        raw_output: Option<Value>,
    },
    Plan {
        #[serde(rename = "sessionId")]
        session_id: String,
        entries: Vec<AcpPlanEntry>,
    },
    ConfigOptionUpdate {
        #[serde(rename = "sessionId")]
        session_id: String,
        #[serde(rename = "configOptions")]
        config_options: Vec<WorkerConfigOption>,
    },
    UsageUpdate {
        #[serde(rename = "sessionId")]
        session_id: String,
        usage: WorkerUsage,
    },
    SessionInfoUpdate {
        #[serde(rename = "sessionId")]
        session_id: String,
        title: Option<String>,
        raw: Value,
    },
    Unknown {
        #[serde(rename = "sessionId")]
        session_id: String,
        #[serde(rename = "updateType")]
        update_type: String,
        raw: Value,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AcpPermissionRequest {
    pub request_id: String,
    pub session_id: String,
    pub tool_call_id: Option<String>,
    pub title: String,
    pub kind: Option<String>,
    pub raw_input: Option<Value>,
    pub options: Vec<PermissionOption>,
}

/// Resolve an executable path and arguments for spawning, unwrapping Windows
/// `.cmd`/`.bat` npm/pnpm/vfox shims directly to `node.exe <script.js>` when
/// possible (avoiding Rust's CVE-2024-24576 batch-argument rejection and extra
/// `cmd.exe` quoting layers), falling back to `cmd.exe /C` for non-JS batches.
pub fn resolve_spawn_command(executable: &Path, args: &[String]) -> (PathBuf, Vec<String>) {
    #[cfg(target_os = "windows")]
    {
        if is_windows_batch(executable) {
            if let Some((node, entry)) = resolve_npm_js_shim(executable) {
                let mut full_args = Vec::with_capacity(args.len() + 1);
                full_args.push(entry.display().to_string());
                full_args.extend(args.iter().cloned());
                return (node, full_args);
            }
            let comspec = std::env::var_os("COMSPEC")
                .map(PathBuf::from)
                .filter(|p| p.is_file())
                .unwrap_or_else(|| PathBuf::from("cmd.exe"));
            let mut full_args = Vec::with_capacity(args.len() + 2);
            full_args.push("/C".to_string());
            full_args.push(executable.display().to_string());
            full_args.extend(args.iter().cloned());
            return (comspec, full_args);
        }
    }
    (executable.to_path_buf(), args.to_vec())
}

#[cfg(any(target_os = "windows", test))]
fn is_windows_batch(executable: &Path) -> bool {
    executable
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"))
}

#[cfg(target_os = "windows")]
fn resolve_npm_js_shim(executable: &Path) -> Option<(PathBuf, PathBuf)> {
    let content = std::fs::read_to_string(executable).ok()?;
    let shim_dir = executable.parent()?;
    let entry = extract_shim_js_path(&content, shim_dir)?;
    if !entry.is_file() {
        return None;
    }
    let sibling_node = shim_dir.join("node.exe");
    let node = if sibling_node.is_file() {
        sibling_node
    } else {
        which::which("node").ok()?
    };
    Some((node, entry))
}

#[cfg(any(target_os = "windows", test))]
fn extract_shim_js_path(content: &str, shim_dir: &Path) -> Option<PathBuf> {
    let mut last: Option<&str> = None;
    let mut rest = content;
    while let Some(start) = rest.find('"') {
        let after = &rest[start + 1..];
        let Some(end) = after.find('"') else {
            break;
        };
        let candidate = &after[..end];
        let lower = candidate.to_ascii_lowercase();
        if lower.ends_with(".js") || lower.ends_with(".mjs") || lower.ends_with(".cjs") {
            last = Some(candidate);
        }
        rest = &after[end + 1..];
    }
    let raw = last?;
    let dir_str = shim_dir.display().to_string();
    let dir_clean = dir_str.trim_end_matches(['\\', '/']);
    let resolved = raw
        .replace("%~dp0\\", &format!("{dir_clean}\\"))
        .replace("%~dp0/", &format!("{dir_clean}/"))
        .replace("%~dp0", &format!("{dir_clean}\\"))
        .replace("%dp0%\\", &format!("{dir_clean}\\"))
        .replace("%dp0%/", &format!("{dir_clean}/"))
        .replace("%dp0%", dir_clean);
    Some(PathBuf::from(resolved))
}

struct AcpShared {
    next_id: AtomicU64,
    stdin_tx: StdMutex<Option<mpsc::UnboundedSender<String>>>,
    pending_requests: StdMutex<HashMap<u64, oneshot::Sender<AcpResult<Value>>>>,
    pending_permissions: StdMutex<HashMap<String, Value>>,
    stderr_lines: StdMutex<VecDeque<String>>,
    initialize_result: StdMutex<Option<AcpInitializeResult>>,
    active_session_id: StdMutex<Option<String>>,
}

impl AcpShared {
    fn send_raw(&self, line: String) -> AcpResult<()> {
        let tx = self.stdin_tx.lock().unwrap().clone();
        match tx {
            Some(sender) => sender.send(line).map_err(|_| AcpError::Closed {
                reason: self.closed_reason("stdin channel closed"),
            }),
            None => Err(AcpError::Closed {
                reason: self.closed_reason("stdin already closed"),
            }),
        }
    }

    fn send_json(&self, value: &Value) -> AcpResult<()> {
        let line = serde_json::to_string(value)
            .map_err(|err| AcpError::Protocol(format!("serialize JSON-RPC frame: {err}")))?;
        self.send_raw(line)
    }

    fn close_stdin(&self) {
        let _ = self.stdin_tx.lock().unwrap().take();
    }

    fn push_stderr(&self, line: String) {
        let mut ring = self.stderr_lines.lock().unwrap();
        if ring.len() >= MAX_STDERR_LINES {
            ring.pop_front();
        }
        ring.push_back(line);
    }

    fn recent_stderr(&self) -> Vec<String> {
        self.stderr_lines.lock().unwrap().iter().cloned().collect()
    }

    fn closed_reason(&self, base: &str) -> String {
        let tail: Vec<String> = self
            .stderr_lines
            .lock()
            .unwrap()
            .iter()
            .rev()
            .take(5)
            .cloned()
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        if tail.is_empty() {
            base.to_string()
        } else {
            format!("{base} (stderr: {})", tail.join(" | "))
        }
    }

    fn fail_all_pending(&self, reason: &str) {
        let msg = self.closed_reason(reason);
        let drained: Vec<_> = self.pending_requests.lock().unwrap().drain().collect();
        for (_, tx) in drained {
            let _ = tx.send(Err(AcpError::Closed {
                reason: msg.clone(),
            }));
        }
        self.pending_permissions.lock().unwrap().clear();
    }

    fn cancel_all_pending_permissions(&self) {
        let drained: Vec<_> = self.pending_permissions.lock().unwrap().drain().collect();
        for (_, rpc_id) in drained {
            let resp = json!({
                "jsonrpc": "2.0",
                "id": rpc_id,
                "result": {
                    "outcome": {
                        "outcome": "cancelled"
                    }
                }
            });
            let _ = self.send_json(&resp);
        }
    }
}

pub struct AcpClient {
    config: AcpLaunchConfig,
    shared: Arc<AcpShared>,
    stop_tx: watch::Sender<bool>,
    supervisor_task: Option<JoinHandle<std::io::Result<std::process::ExitStatus>>>,
    reader_task: Option<JoinHandle<()>>,
    stderr_task: Option<JoinHandle<()>>,
    writer_task: Option<JoinHandle<()>>,
}

impl AcpClient {
    pub fn spawn(
        config: AcpLaunchConfig,
        update_tx: mpsc::UnboundedSender<AcpUpdateEvent>,
        permission_tx: mpsc::UnboundedSender<AcpPermissionRequest>,
    ) -> AcpResult<Self> {
        let (program, resolved_args) = resolve_spawn_command(&config.command, &config.args);
        let mut cmd = Command::new(&program);
        cmd.args(&resolved_args)
            .current_dir(&config.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        if config.strip_parent_host_env {
            for key in PARENT_HOST_ENV_KEYS {
                cmd.env_remove(key);
            }
        }
        for (k, v) in &config.env {
            cmd.env(k, v);
        }

        #[cfg(unix)]
        cmd.process_group(0);
        hide_tokio_window(&mut cmd);

        let mut child = cmd.spawn().map_err(AcpError::Io)?;
        let tree = ProcessTree::attach(&child).map_err(AcpError::Io)?;

        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| AcpError::Protocol("failed to capture ACP stdin".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| AcpError::Protocol("failed to capture ACP stdout".into()))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| AcpError::Protocol("failed to capture ACP stderr".into()))?;

        let (stdin_tx, mut stdin_rx) = mpsc::unbounded_channel::<String>();
        let (stop_tx, stop_rx) = watch::channel(false);

        let shared = Arc::new(AcpShared {
            next_id: AtomicU64::new(1),
            stdin_tx: StdMutex::new(Some(stdin_tx)),
            pending_requests: StdMutex::new(HashMap::new()),
            pending_permissions: StdMutex::new(HashMap::new()),
            stderr_lines: StdMutex::new(VecDeque::with_capacity(MAX_STDERR_LINES)),
            initialize_result: StdMutex::new(None),
            active_session_id: StdMutex::new(None),
        });

        let supervisor_task = tokio::spawn(supervise_acp_child(child, stop_rx, tree));

        let writer_shared = shared.clone();
        let writer_task = tokio::spawn(async move {
            while let Some(line) = stdin_rx.recv().await {
                if stdin.write_all(line.as_bytes()).await.is_err()
                    || stdin.write_all(b"\n").await.is_err()
                    || stdin.flush().await.is_err()
                {
                    break;
                }
            }
            let _ = stdin.shutdown().await;
            writer_shared.close_stdin();
        });

        let stderr_shared = shared.clone();
        let stderr_task = tokio::spawn(async move {
            let mut reader = BufReader::new(stderr);
            loop {
                match read_bounded_line(&mut reader, 256 * 1024).await {
                    Ok(Some(line)) => {
                        let trimmed = line.trim_end_matches(['\r', '\n']);
                        if !trimmed.is_empty() {
                            stderr_shared.push_stderr(trimmed.to_string());
                        }
                    }
                    Ok(None) | Err(_) => break,
                }
            }
        });

        let reader_shared = shared.clone();
        let reader_task = tokio::spawn(async move {
            let mut reader = BufReader::new(stdout);
            loop {
                match read_bounded_line(&mut reader, MAX_ACP_LINE_BYTES).await {
                    Ok(Some(line)) => {
                        let trimmed = line.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        let value: Value = match serde_json::from_str(trimmed) {
                            Ok(v) => v,
                            Err(err) => {
                                tracing::debug!(
                                    "ignoring non-JSON ACP stdout line ({err}): {}",
                                    trimmed.chars().take(160).collect::<String>()
                                );
                                continue;
                            }
                        };
                        dispatch_incoming_frame(&reader_shared, value, &update_tx, &permission_tx);
                    }
                    Ok(None) => {
                        reader_shared.fail_all_pending("ACP stdout reached EOF");
                        break;
                    }
                    Err(err) => {
                        reader_shared.fail_all_pending(&format!("ACP stdout read error: {err}"));
                        break;
                    }
                }
            }
        });

        Ok(Self {
            config,
            shared,
            stop_tx,
            supervisor_task: Some(supervisor_task),
            reader_task: Some(reader_task),
            stderr_task: Some(stderr_task),
            writer_task: Some(writer_task),
        })
    }

    pub fn recent_stderr(&self) -> Vec<String> {
        self.shared.recent_stderr()
    }

    async fn send_request(
        &self,
        method: &str,
        params: Value,
        timeout: Option<Duration>,
    ) -> AcpResult<Value> {
        let id = self.shared.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.shared.pending_requests.lock().unwrap().insert(id, tx);

        let frame = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        if let Err(err) = self.shared.send_json(&frame) {
            self.shared.pending_requests.lock().unwrap().remove(&id);
            return Err(err);
        }

        let response = match timeout {
            Some(dur) => match tokio::time::timeout(dur, rx).await {
                Ok(res) => res,
                Err(_) => {
                    self.shared.pending_requests.lock().unwrap().remove(&id);
                    return Err(AcpError::Timeout {
                        method: method.to_string(),
                    });
                }
            },
            None => rx.await,
        };

        match response {
            Ok(result) => result,
            Err(_) => Err(AcpError::Closed {
                reason: self
                    .shared
                    .closed_reason(&format!("channel dropped waiting for {method}")),
            }),
        }
    }

    fn send_notification(&self, method: &str, params: Value) -> AcpResult<()> {
        let frame = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });
        self.shared.send_json(&frame)
    }

    pub async fn initialize(&self) -> AcpResult<AcpInitializeResult> {
        let params = json!({
            "protocolVersion": 1,
            "clientCapabilities": {
                "auth": { "terminal": false },
                "fs": { "readTextFile": false, "writeTextFile": false },
                "terminal": false
            },
            "clientInfo": {
                "name": "claudinal",
                "title": "Claudinal",
                "version": env!("CARGO_PKG_VERSION")
            }
        });
        let raw = self
            .send_request("initialize", params, Some(DEFAULT_RPC_TIMEOUT))
            .await?;
        let parsed = parse_initialize_result(raw);
        *self.shared.initialize_result.lock().unwrap() = Some(parsed.clone());
        Ok(parsed)
    }

    pub async fn authenticate(&self, method_id: &str) -> AcpResult<Value> {
        self.send_request(
            "authenticate",
            json!({ "methodId": method_id }),
            Some(Duration::from_secs(120)),
        )
        .await
    }

    pub async fn session_new(
        &self,
        cwd: &str,
        mcp_servers: Vec<AcpMcpServer>,
        additional_dirs: Vec<String>,
        system_prompt_append: Option<String>,
    ) -> AcpResult<AcpSessionInfo> {
        let caps = self
            .shared
            .initialize_result
            .lock()
            .unwrap()
            .as_ref()
            .map(|init| init.capabilities.clone());

        let mut params = serde_json::Map::new();
        params.insert("cwd".into(), json!(cwd));
        params.insert(
            "mcpServers".into(),
            serde_json::to_value(&mcp_servers).unwrap_or_else(|_| json!([])),
        );

        let allow_additional_dirs = caps
            .as_ref()
            .map_or(true, |c| c.supports_additional_directories);
        if !additional_dirs.is_empty() && allow_additional_dirs {
            params.insert("additionalDirectories".into(), json!(additional_dirs));
        }

        let mut system_prompt_accepted = false;
        if let Some(prompt_text) = system_prompt_append
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let allow_sys_prompt = caps.as_ref().is_some_and(|c| c.supports_system_prompt);
            if allow_sys_prompt {
                params.insert(
                    "systemPrompt".into(),
                    json!({
                        "mode": "append",
                        "content": [{ "type": "text", "text": prompt_text }]
                    }),
                );
                system_prompt_accepted = true;
            }
        }

        if self.config.is_antigravity {
            params.insert(
                "_meta".into(),
                json!({
                    "antigravity": {
                        "disabledTools": ["run_workflow"]
                    }
                }),
            );
        }

        let raw = self
            .send_request(
                "session/new",
                Value::Object(params),
                Some(DEFAULT_RPC_TIMEOUT),
            )
            .await?;

        let session_id = pick_str(&raw, &["sessionId", "session_id"])
            .ok_or_else(|| AcpError::Protocol("session/new response missing sessionId".into()))?;
        let config_options = parse_session_config_options(&raw);
        let meta = raw.get("_meta").cloned();

        *self.shared.active_session_id.lock().unwrap() = Some(session_id.clone());

        Ok(AcpSessionInfo {
            session_id,
            config_options,
            meta,
            system_prompt_accepted,
        })
    }

    pub async fn session_resume(
        &self,
        session_id: &str,
        cwd: &str,
        mcp_servers: Vec<AcpMcpServer>,
    ) -> AcpResult<Value> {
        let mut params = serde_json::Map::new();
        params.insert("sessionId".into(), json!(session_id));
        params.insert("cwd".into(), json!(cwd));
        params.insert(
            "mcpServers".into(),
            serde_json::to_value(&mcp_servers).unwrap_or_else(|_| json!([])),
        );
        if self.config.is_antigravity {
            params.insert(
                "_meta".into(),
                json!({
                    "antigravity": {
                        "disabledTools": ["run_workflow"]
                    }
                }),
            );
        }
        let res = self
            .send_request(
                "session/resume",
                Value::Object(params),
                Some(DEFAULT_RPC_TIMEOUT),
            )
            .await?;
        *self.shared.active_session_id.lock().unwrap() = Some(session_id.to_string());
        Ok(res)
    }

    pub async fn session_fork(
        &self,
        session_id: &str,
        cwd: &str,
        mcp_servers: Vec<AcpMcpServer>,
    ) -> AcpResult<AcpSessionInfo> {
        let mut params = serde_json::Map::new();
        params.insert("sessionId".into(), json!(session_id));
        params.insert("cwd".into(), json!(cwd));
        params.insert(
            "mcpServers".into(),
            serde_json::to_value(&mcp_servers).unwrap_or_else(|_| json!([])),
        );
        if self.config.is_antigravity {
            params.insert(
                "_meta".into(),
                json!({
                    "antigravity": {
                        "disabledTools": ["run_workflow"]
                    }
                }),
            );
        }

        let raw = self
            .send_request(
                "session/fork",
                Value::Object(params),
                Some(DEFAULT_RPC_TIMEOUT),
            )
            .await?;

        let forked_session_id = pick_str(&raw, &["sessionId", "session_id"])
            .filter(|id| !id.trim().is_empty() && id != session_id)
            .ok_or_else(|| {
                AcpError::Protocol("session/fork did not return a new sessionId".into())
            })?;
        let config_options = parse_session_config_options(&raw);
        let meta = raw.get("_meta").cloned();

        *self.shared.active_session_id.lock().unwrap() = Some(forked_session_id.clone());

        Ok(AcpSessionInfo {
            session_id: forked_session_id,
            config_options,
            meta,
            system_prompt_accepted: false,
        })
    }

    pub async fn session_set_config_option(
        &self,
        session_id: &str,
        config_id: &str,
        value: &str,
    ) -> AcpResult<Vec<WorkerConfigOption>> {
        let params = json!({
            "sessionId": session_id,
            "configId": config_id,
            "value": value,
        });
        match self
            .send_request(
                "session/set_config_option",
                params,
                Some(DEFAULT_RPC_TIMEOUT),
            )
            .await
        {
            Ok(raw) => Ok(parse_session_config_options(&raw)),
            Err(AcpError::Rpc { code, .. })
                if (code == -32601 || code == -32602) && config_id == "mode" =>
            {
                // Fallback to legacy `session/set_mode` for agents that don't implement `set_config_option`.
                let _ = self
                    .send_request(
                        "session/set_mode",
                        json!({ "sessionId": session_id, "modeId": value }),
                        Some(DEFAULT_RPC_TIMEOUT),
                    )
                    .await?;
                Ok(Vec::new())
            }
            Err(err) => Err(err),
        }
    }

    pub async fn session_prompt(
        &self,
        session_id: &str,
        prompt: Vec<Value>,
    ) -> AcpResult<AcpPromptResult> {
        let raw = self
            .send_request(
                "session/prompt",
                json!({
                    "sessionId": session_id,
                    "prompt": prompt,
                }),
                None,
            )
            .await?;
        let stop_reason = pick_str(&raw, &["stopReason", "stop_reason"])
            .unwrap_or_else(|| "end_turn".to_string());
        Ok(AcpPromptResult { stop_reason, raw })
    }

    /// Cancel an active prompt turn.
    ///
    /// CRITICAL: Immediately answers every in-flight `session/request_permission`
    /// callback with `{"outcome":{"outcome":"cancelled"}}` BEFORE sending
    /// `session/cancel` so the agent can unwind without deadlocking.
    pub fn session_cancel(&self, session_id: &str) -> AcpResult<()> {
        self.shared.cancel_all_pending_permissions();
        self.send_notification("session/cancel", json!({ "sessionId": session_id }))
    }

    pub fn respond_permission(
        &self,
        request_id: &str,
        option_id: Option<&str>,
        cancelled: bool,
    ) -> AcpResult<()> {
        let rpc_id = self
            .shared
            .pending_permissions
            .lock()
            .unwrap()
            .remove(request_id)
            .ok_or_else(|| {
                AcpError::Protocol(format!(
                    "unknown or already resolved permission request: {request_id}"
                ))
            })?;

        let outcome = match option_id.filter(|_| !cancelled) {
            Some(opt) => json!({
                "outcome": "selected",
                "optionId": opt,
            }),
            None => json!({ "outcome": "cancelled" }),
        };

        self.shared.send_json(&json!({
            "jsonrpc": "2.0",
            "id": rpc_id,
            "result": { "outcome": outcome }
        }))
    }

    pub async fn session_close(&self, session_id: &str) -> AcpResult<()> {
        self.shared.cancel_all_pending_permissions();
        let _ = self
            .send_request(
                "session/close",
                json!({ "sessionId": session_id }),
                Some(Duration::from_millis(1500)),
            )
            .await?;
        let mut active = self.shared.active_session_id.lock().unwrap();
        if active.as_deref() == Some(session_id) {
            *active = None;
        }
        Ok(())
    }

    /// Immediately terminate the underlying ACP child process tree without
    /// consuming `self` (safe to call through an `Arc<AcpClient>` during synchronous
    /// app exit even while `session_prompt` still holds another `Arc` clone).
    pub fn terminate_now(&self) {
        self.shared.cancel_all_pending_permissions();
        self.shared.close_stdin();
        let _ = self.stop_tx.send(true);
    }

    /// Graceful teardown: sends `session/close` if active, closes stdin, waits
    /// up to 1.5s for clean exit so session state flushes, then terminates the
    /// `ProcessTree` (Windows Job Object / Unix process group).
    pub async fn shutdown(mut self) {
        let active_sid = self.shared.active_session_id.lock().unwrap().take();
        if let Some(sid) = active_sid {
            let _ = tokio::time::timeout(
                Duration::from_millis(1000),
                self.send_request(
                    "session/close",
                    json!({ "sessionId": sid }),
                    Some(Duration::from_millis(1000)),
                ),
            )
            .await;
        }

        self.shared.cancel_all_pending_permissions();
        self.shared.close_stdin();

        if let Some(writer) = self.writer_task.take() {
            let _ = tokio::time::timeout(Duration::from_millis(500), writer).await;
        }

        if let Some(mut supervisor) = self.supervisor_task.take() {
            let exited_cleanly = tokio::time::timeout(Duration::from_millis(1500), &mut supervisor)
                .await
                .is_ok();
            if !exited_cleanly {
                let _ = self.stop_tx.send(true);
                let _ = tokio::time::timeout(Duration::from_secs(2), supervisor).await;
            }
        }

        if let Some(reader) = self.reader_task.take() {
            reader.abort();
        }
        if let Some(stderr) = self.stderr_task.take() {
            stderr.abort();
        }
    }
}

impl Drop for AcpClient {
    fn drop(&mut self) {
        self.shared.close_stdin();
        let _ = self.stop_tx.send(true);
        if let Some(reader) = self.reader_task.take() {
            reader.abort();
        }
        if let Some(stderr) = self.stderr_task.take() {
            stderr.abort();
        }
        if let Some(writer) = self.writer_task.take() {
            writer.abort();
        }
    }
}

async fn supervise_acp_child(
    mut child: tokio::process::Child,
    mut stop: watch::Receiver<bool>,
    tree: ProcessTree,
) -> std::io::Result<std::process::ExitStatus> {
    let mut tree = Some(tree);
    let status = tokio::select! {
        biased;
        status = child.wait() => status,
        _ = stop.changed() => {
            match tokio::time::timeout(Duration::from_millis(50), child.wait()).await {
                Ok(status) => status,
                Err(_) => {
                    drop(tree.take());
                    let _ = child.start_kill();
                    child.wait().await
                }
            }
        }
    };
    drop(tree.take());
    status
}

/// Fast Settings probe: spawns an ACP command, runs `initialize`, and shuts down
/// cleanly within 10 seconds.
pub async fn probe_acp_initialize(
    command: PathBuf,
    args: Vec<String>,
    cwd: PathBuf,
    env: HashMap<String, String>,
) -> AcpResult<AcpInitializeResult> {
    let config = AcpLaunchConfig {
        command,
        args,
        cwd,
        env,
        strip_parent_host_env: true,
        is_antigravity: false,
    };
    let (update_tx, _update_rx) = mpsc::unbounded_channel();
    let (perm_tx, _perm_rx) = mpsc::unbounded_channel();
    let client = AcpClient::spawn(config, update_tx, perm_tx)?;

    let res = tokio::time::timeout(PROBE_TIMEOUT, client.initialize()).await;
    client.shutdown().await;
    match res {
        Ok(inner) => inner,
        Err(_) => Err(AcpError::Timeout {
            method: "initialize".to_string(),
        }),
    }
}

// ---------------------------------------------------------------------------
// Frame dispatch & lenient ACP v1 parsing
// ---------------------------------------------------------------------------

async fn read_bounded_line<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    limit: usize,
) -> std::io::Result<Option<String>> {
    let mut buf = Vec::new();
    loop {
        let chunk = reader.fill_buf().await?;
        if chunk.is_empty() {
            if buf.is_empty() {
                return Ok(None);
            }
            break;
        }
        let end = chunk.iter().position(|b| *b == b'\n');
        let count = end.map_or(chunk.len(), |n| n + 1);
        if buf.len() + count > limit {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "ACP output line exceeds frame limit",
            ));
        }
        buf.extend_from_slice(&chunk[..count]);
        reader.consume(count);
        if end.is_some() {
            break;
        }
    }
    Ok(Some(String::from_utf8_lossy(&buf).into_owned()))
}

fn dispatch_incoming_frame(
    shared: &Arc<AcpShared>,
    frame: Value,
    update_tx: &mpsc::UnboundedSender<AcpUpdateEvent>,
    permission_tx: &mpsc::UnboundedSender<AcpPermissionRequest>,
) {
    let method = frame.get("method").and_then(Value::as_str);
    let id = frame.get("id").cloned();

    match (method, id) {
        // Response to one of our outgoing JSON-RPC requests.
        (None, Some(rpc_id)) => {
            let Some(num_id) = rpc_id.as_u64() else {
                return;
            };
            let sender = shared.pending_requests.lock().unwrap().remove(&num_id);
            let Some(tx) = sender else {
                return;
            };
            if let Some(err_obj) = frame.get("error") {
                let code = err_obj
                    .get("code")
                    .and_then(Value::as_i64)
                    .unwrap_or(-32001);
                let message = err_obj
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown JSON-RPC error")
                    .to_string();
                let data = err_obj.get("data").cloned();
                let acp_err = if code == -32000 {
                    AcpError::AuthRequired { message, data }
                } else {
                    AcpError::Rpc {
                        code,
                        message,
                        data,
                    }
                };
                let _ = tx.send(Err(acp_err));
            } else {
                let result = frame.get("result").cloned().unwrap_or(Value::Null);
                let _ = tx.send(Ok(result));
            }
        }
        // Agent -> Client notification (no id).
        (Some(method_name), None) => {
            if method_name == "session/update" {
                let params = frame.get("params").cloned().unwrap_or(Value::Null);
                let event = parse_session_update(params);
                let _ = update_tx.send(event);
            }
        }
        // Agent -> Client request (has both method and id).
        (Some(method_name), Some(rpc_id)) => {
            if method_name == "session/request_permission" {
                let params = frame.get("params").cloned().unwrap_or(Value::Null);
                let request_id = Uuid::new_v4().to_string();
                let req = parse_permission_request(request_id.clone(), params);
                shared
                    .pending_permissions
                    .lock()
                    .unwrap()
                    .insert(request_id.clone(), rpc_id.clone());
                if permission_tx.send(req).is_err() {
                    // No permission receiver listening: immediately cancel so agent never hangs.
                    shared
                        .pending_permissions
                        .lock()
                        .unwrap()
                        .remove(&request_id);
                    let _ = shared.send_json(&json!({
                        "jsonrpc": "2.0",
                        "id": rpc_id,
                        "result": { "outcome": { "outcome": "cancelled" } }
                    }));
                }
            } else {
                // Unknown agent->client request: return JSON-RPC Method Not Found cleanly.
                let _ = shared.send_json(&json!({
                    "jsonrpc": "2.0",
                    "id": rpc_id,
                    "error": {
                        "code": -32601,
                        "message": format!("client does not implement method: {method_name}")
                    }
                }));
            }
        }
        (None, None) => {}
    }
}

fn pick_value<'a>(obj: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    for key in keys {
        if let Some(val) = obj.get(*key) {
            if !val.is_null() {
                return Some(val);
            }
        }
    }
    None
}

fn pick_str(obj: &Value, keys: &[&str]) -> Option<String> {
    pick_value(obj, keys)
        .and_then(Value::as_str)
        .map(str::to_string)
}

fn pick_bool(obj: &Value, keys: &[&str]) -> bool {
    pick_value(obj, keys)
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

fn parse_initialize_result(raw: Value) -> AcpInitializeResult {
    let protocol_version = pick_value(&raw, &["protocolVersion", "protocol_version"])
        .and_then(Value::as_u64)
        .unwrap_or(1);

    let agent_info = pick_value(&raw, &["agentInfo", "agent_info"]);
    let agent_name = agent_info.and_then(|info| pick_str(info, &["name", "title"]));
    let agent_version = agent_info.and_then(|info| pick_str(info, &["version"]));

    let caps_val = pick_value(&raw, &["agentCapabilities", "agent_capabilities"])
        .cloned()
        .unwrap_or(Value::Null);
    let session_caps = pick_value(&caps_val, &["sessionCapabilities", "session_capabilities"]);
    let prompt_caps = pick_value(&caps_val, &["promptCapabilities", "prompt_capabilities"]);
    let auth_caps = pick_value(&caps_val, &["auth"]);

    let agy_sys_prompt = caps_val
        .pointer("/_meta/antigravity/systemPrompt/append")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || raw
            .pointer("/_meta/antigravity/systemPrompt/append")
            .and_then(Value::as_bool)
            .unwrap_or(false);

    let capabilities = AcpAgentCapabilities {
        load_session: pick_bool(&caps_val, &["loadSession", "load_session"]),
        supports_resume: session_caps
            .and_then(|s| pick_value(s, &["resume"]))
            .is_some(),
        supports_fork: session_caps
            .and_then(|s| pick_value(s, &["fork"]))
            .is_some_and(|v| v.is_object() || v.as_bool() == Some(true)),
        supports_close: session_caps
            .and_then(|s| pick_value(s, &["close"]))
            .is_some(),
        supports_additional_directories: session_caps
            .and_then(|s| pick_value(s, &["additionalDirectories", "additional_directories"]))
            .is_some(),
        supports_system_prompt: session_caps
            .and_then(|s| pick_value(s, &["systemPrompt", "system_prompt"]))
            .is_some()
            || agy_sys_prompt,
        supports_image: prompt_caps.is_some_and(|p| pick_bool(p, &["image"])),
        supports_embedded_context: prompt_caps
            .is_some_and(|p| pick_bool(p, &["embeddedContext", "embedded_context"])),
        supports_auth_status: auth_caps.and_then(|a| pick_value(a, &["status"])).is_some(),
        raw: caps_val,
    };

    let auth_methods = pick_value(&raw, &["authMethods", "auth_methods"])
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let id = pick_str(item, &["id"])?;
                    let name = pick_str(item, &["name"]).unwrap_or_else(|| id.clone());
                    let description = pick_str(item, &["description"]);
                    let method_type = pick_str(item, &["type"]);
                    let args = item
                        .get("args")
                        .and_then(Value::as_array)
                        .map(|a| {
                            a.iter()
                                .filter_map(Value::as_str)
                                .map(str::to_string)
                                .collect()
                        })
                        .unwrap_or_default();
                    Some(AcpAuthMethod {
                        id,
                        name,
                        description,
                        method_type,
                        args,
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    AcpInitializeResult {
        protocol_version,
        agent_name,
        agent_version,
        capabilities,
        auth_methods,
        raw,
    }
}

fn parse_config_option_choices(options_val: Option<&Value>) -> Vec<WorkerConfigOptionChoice> {
    let Some(arr) = options_val.and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut choices = Vec::new();
    for item in arr {
        // Grouped config option form: `{ "group": "...", "name": "...", "options": [...] }`
        if let Some(group_opts) = item.get("options").and_then(Value::as_array) {
            for sub in group_opts {
                if let Some(choice) = parse_single_choice(sub) {
                    choices.push(choice);
                }
            }
        } else if let Some(choice) = parse_single_choice(item) {
            choices.push(choice);
        }
    }
    choices
}

fn parse_single_choice(item: &Value) -> Option<WorkerConfigOptionChoice> {
    let value = pick_str(item, &["value", "id", "modelId", "model_id"])?;
    let name = pick_str(item, &["name", "label"]).unwrap_or_else(|| value.clone());
    let description = pick_str(item, &["description"]);
    Some(WorkerConfigOptionChoice {
        value,
        name,
        description,
    })
}

fn parse_config_options_array(arr: &[Value]) -> Vec<WorkerConfigOption> {
    arr.iter()
        .filter_map(|item| {
            let id = pick_str(item, &["id"])?;
            let name = pick_str(item, &["name"]).unwrap_or_else(|| id.clone());
            let category = pick_str(item, &["category"]);
            let current_value =
                pick_str(item, &["currentValue", "current_value", "value"]).unwrap_or_default();
            let options = parse_config_option_choices(item.get("options"));
            Some(WorkerConfigOption {
                id,
                name,
                category,
                current_value,
                options,
            })
        })
        .collect()
}

fn parse_session_config_options(raw: &Value) -> Vec<WorkerConfigOption> {
    if let Some(arr) =
        pick_value(raw, &["configOptions", "config_options"]).and_then(Value::as_array)
    {
        let parsed = parse_config_options_array(arr);
        if !parsed.is_empty() {
            return parsed;
        }
    }

    // Fallback to legacy `modes` / `models` fields.
    let mut out = Vec::new();
    if let Some(modes) = raw.get("modes") {
        let current = pick_str(modes, &["currentModeId", "current_mode_id"]).unwrap_or_default();
        let options =
            parse_config_option_choices(pick_value(modes, &["availableModes", "available_modes"]));
        if !current.is_empty() || !options.is_empty() {
            out.push(WorkerConfigOption {
                id: "mode".into(),
                name: "Mode".into(),
                category: Some("mode".into()),
                current_value: current,
                options,
            });
        }
    }
    if let Some(models) = raw.get("models") {
        let current = pick_str(models, &["currentModelId", "current_model_id"]).unwrap_or_default();
        let options = parse_config_option_choices(pick_value(
            models,
            &["availableModels", "available_models"],
        ));
        if !current.is_empty() || !options.is_empty() {
            out.push(WorkerConfigOption {
                id: "model".into(),
                name: "Model".into(),
                category: Some("model".into()),
                current_value: current,
                options,
            });
        }
    }
    out
}

fn extract_content_text(val: Option<&Value>) -> Option<String> {
    let val = val?;
    if let Some(s) = val.as_str() {
        return Some(s.to_string());
    }
    if let Some(text) = val.get("text").and_then(Value::as_str) {
        return Some(text.to_string());
    }
    if let Some(inner) = val.get("content") {
        if let Some(text) = extract_content_text(Some(inner)) {
            return Some(text);
        }
    }
    if let Some(arr) = val.as_array() {
        let joined: Vec<String> = arr
            .iter()
            .filter_map(|item| extract_content_text(Some(item)))
            .collect();
        if !joined.is_empty() {
            return Some(joined.join(""));
        }
    }
    None
}

fn extract_diffs_and_text(content: Option<&Value>) -> (Vec<AcpDiffContent>, Option<String>) {
    let mut diffs = Vec::new();
    let mut texts = Vec::new();
    if let Some(arr) = content.and_then(Value::as_array) {
        for item in arr {
            let kind = item.get("type").and_then(Value::as_str).unwrap_or("");
            if kind == "diff" {
                if let Some(path) = pick_str(item, &["path"]) {
                    diffs.push(AcpDiffContent {
                        path,
                        old_text: pick_str(item, &["oldText", "old_text"]),
                        new_text: pick_str(item, &["newText", "new_text"]),
                    });
                }
            } else if let Some(text) = extract_content_text(Some(item)) {
                if !text.is_empty() {
                    texts.push(text);
                }
            }
        }
    } else if let Some(text) = extract_content_text(content) {
        if !text.is_empty() {
            texts.push(text);
        }
    }
    let combined = if texts.is_empty() {
        None
    } else {
        Some(texts.join("\n"))
    };
    (diffs, combined)
}

fn parse_session_update(params: Value) -> AcpUpdateEvent {
    let session_id = pick_str(&params, &["sessionId", "session_id"]).unwrap_or_default();
    let update = params.get("update").cloned().unwrap_or(Value::Null);
    let update_type = pick_str(&update, &["sessionUpdate", "session_update", "type"])
        .unwrap_or_else(|| "unknown".to_string());

    match update_type.as_str() {
        "agent_message_chunk" => AcpUpdateEvent::AgentMessageChunk {
            session_id,
            message_id: pick_str(&update, &["messageId", "message_id"]),
            text: extract_content_text(update.get("content")).unwrap_or_default(),
        },
        "agent_thought_chunk" => AcpUpdateEvent::AgentThoughtChunk {
            session_id,
            message_id: pick_str(&update, &["messageId", "message_id"]),
            text: extract_content_text(update.get("content")).unwrap_or_default(),
        },
        "tool_call" => {
            let tool_call_id =
                pick_str(&update, &["toolCallId", "tool_call_id"]).unwrap_or_default();
            let title =
                pick_str(&update, &["title", "name"]).unwrap_or_else(|| tool_call_id.clone());
            let (diffs, _) = extract_diffs_and_text(update.get("content"));
            AcpUpdateEvent::ToolCall {
                session_id,
                tool_call_id,
                title,
                tool_kind: pick_str(&update, &["kind"]),
                status: pick_str(&update, &["status"]),
                raw_input: pick_value(&update, &["rawInput", "raw_input"]).cloned(),
                diffs,
            }
        }
        "tool_call_update" => {
            let tool_call_id =
                pick_str(&update, &["toolCallId", "tool_call_id"]).unwrap_or_default();
            let (diffs, text) = extract_diffs_and_text(update.get("content"));
            AcpUpdateEvent::ToolCallUpdate {
                session_id,
                tool_call_id,
                title: pick_str(&update, &["title", "name"]),
                tool_kind: pick_str(&update, &["kind"]),
                status: pick_str(&update, &["status"]),
                text,
                diffs,
                raw_output: pick_value(&update, &["rawOutput", "raw_output"]).cloned(),
            }
        }
        "plan" => {
            let entries = update
                .get("entries")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|item| {
                            let content = pick_str(item, &["content", "title"])?;
                            Some(AcpPlanEntry {
                                content,
                                priority: pick_str(item, &["priority"]),
                                status: pick_str(item, &["status"]),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            AcpUpdateEvent::Plan {
                session_id,
                entries,
            }
        }
        "config_option_update" => {
            let config_options = parse_session_config_options(&update);
            AcpUpdateEvent::ConfigOptionUpdate {
                session_id,
                config_options,
            }
        }
        "usage_update" => {
            let used_tokens = pick_value(&update, &["used", "usedTokens", "used_tokens"])
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let context_size = pick_value(&update, &["size", "contextSize", "context_size"])
                .and_then(Value::as_u64);
            AcpUpdateEvent::UsageUpdate {
                session_id,
                usage: WorkerUsage {
                    used_tokens,
                    context_size,
                },
            }
        }
        "session_info_update" => AcpUpdateEvent::SessionInfoUpdate {
            session_id,
            title: pick_str(&update, &["title"]),
            raw: update,
        },
        _ => AcpUpdateEvent::Unknown {
            session_id,
            update_type,
            raw: update,
        },
    }
}

fn parse_permission_request(request_id: String, params: Value) -> AcpPermissionRequest {
    let session_id = pick_str(&params, &["sessionId", "session_id"]).unwrap_or_default();
    let tool_call = pick_value(&params, &["toolCall", "tool_call"]);
    let tool_call_id = tool_call.and_then(|tc| pick_str(tc, &["toolCallId", "tool_call_id"]));
    let title = tool_call
        .and_then(|tc| pick_str(tc, &["title", "name"]))
        .or_else(|| pick_str(&params, &["title"]))
        .unwrap_or_else(|| "Tool Permission Request".to_string());
    let kind = tool_call.and_then(|tc| pick_str(tc, &["kind"]));
    let raw_input = tool_call.and_then(|tc| pick_value(tc, &["rawInput", "raw_input"]).cloned());

    let options = params
        .get("options")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|opt| {
                    let option_id = pick_str(opt, &["optionId", "option_id", "id"])?;
                    let name =
                        pick_str(opt, &["name", "label"]).unwrap_or_else(|| option_id.clone());
                    let kind = pick_str(opt, &["kind"]).unwrap_or_else(|| "allow_once".to_string());
                    Some(PermissionOption {
                        option_id,
                        name,
                        kind,
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    AcpPermissionRequest {
        request_id,
        session_id,
        tool_call_id,
        title,
        kind,
        raw_input,
        options,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, Write};

    /// Real subprocess test harness speaking ACP v1 JSON-RPC over stdio.
    /// Invoked via `current_exe --exact collab::acp::tests::mock_acp_child_process --nocapture`.
    #[test]
    fn mock_acp_child_process() {
        let Ok(mode) = std::env::var("CLAUDINAL_MOCK_ACP_MODE") else {
            return;
        };

        let stdin = std::io::stdin();
        let mut stdout = std::io::stdout();
        let mut lines = stdin.lock().lines();

        let write_frame = |out: &mut std::io::Stdout, val: &Value| {
            writeln!(out, "{}", serde_json::to_string(val).unwrap()).unwrap();
            out.flush().unwrap();
        };

        while let Some(Ok(line)) = lines.next() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let msg: Value = match serde_json::from_str(trimmed) {
                Ok(v) => v,
                Err(_) => continue,
            };
            let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
            let id = msg.get("id").cloned();

            match method {
                "initialize" => {
                    let mut session_caps = serde_json::Map::new();
                    session_caps.insert("resume".into(), json!({}));
                    if mode != "no_fork" {
                        session_caps.insert("fork".into(), json!({}));
                    }
                    session_caps.insert("close".into(), json!({}));
                    session_caps.insert("additionalDirectories".into(), json!({}));
                    let resp = json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "protocolVersion": 1,
                            "agentInfo": { "name": "Mock ACP Agent", "version": "1.2.3" },
                            "agentCapabilities": {
                                "loadSession": true,
                                "sessionCapabilities": Value::Object(session_caps),
                                "_meta": {
                                    "antigravity": {
                                        "systemPrompt": { "append": true }
                                    }
                                }
                            },
                            "authMethods": [
                                { "id": "oauth-personal", "name": "Google OAuth" }
                            ]
                        }
                    });
                    write_frame(&mut stdout, &resp);
                }
                "session/new" => {
                    if mode == "auth_error" {
                        write_frame(
                            &mut stdout,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "error": {
                                    "code": -32000,
                                    "message": "Authentication required"
                                }
                            }),
                        );
                        continue;
                    }
                    // Verify parent env was stripped and explicit env passed through.
                    let stripped_ok = std::env::var("CLAUDECODE").is_err()
                        && std::env::var("CLAUDINAL_RUNTIME_SESSION_ID").is_err()
                        && std::env::var("CLAUDINAL_COLLAB_SETTINGS").is_err()
                        && std::env::var("ANTHROPIC_AUTH_TOKEN").is_err();
                    let explicit_val = std::env::var("MOCK_EXPLICIT_ENV").ok();
                    let params = msg.get("params").cloned().unwrap_or(Value::Null);
                    write_frame(
                        &mut stdout,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "sessionId": "mock-sess-1",
                                "configOptions": [
                                    {
                                        "id": "model",
                                        "name": "Model",
                                        "category": "model",
                                        "currentValue": "gemini-4-neon",
                                        "options": [
                                            { "value": "gemini-4-neon", "name": "Gemini 4 Neon" },
                                            { "value": "claude-sonnet-5-5", "name": "Claude Sonnet 5.5" }
                                        ]
                                    },
                                    {
                                        "id": "mode",
                                        "name": "Mode",
                                        "category": "mode",
                                        "currentValue": "default",
                                        "options": [
                                            { "value": "default", "name": "Default" },
                                            { "value": "plan", "name": "Plan" }
                                        ]
                                    }
                                ],
                                "_meta": {
                                    "strippedOk": stripped_ok,
                                    "explicitEnv": explicit_val,
                                    "receivedParams": params
                                }
                            }
                        }),
                    );
                }
                "session/set_config_option" => {
                    if mode == "legacy_mode_only" {
                        write_frame(
                            &mut stdout,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "error": { "code": -32601, "message": "method not found" }
                            }),
                        );
                    } else {
                        let new_val = msg
                            .pointer("/params/value")
                            .and_then(Value::as_str)
                            .unwrap_or("default");
                        write_frame(
                            &mut stdout,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {
                                    "configOptions": [{
                                        "id": "mode",
                                        "name": "Mode",
                                        "category": "mode",
                                        "currentValue": new_val,
                                        "options": [{ "value": new_val, "name": new_val }]
                                    }]
                                }
                            }),
                        );
                    }
                }
                "session/set_mode" => {
                    write_frame(
                        &mut stdout,
                        &json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
                    );
                }
                "session/prompt" => {
                    if let Ok(log_path) = std::env::var("CLAUDINAL_MOCK_ACP_PROMPT_LOG") {
                        if let Some(prompt_text) =
                            msg.pointer("/params/prompt/0/text").and_then(Value::as_str)
                        {
                            let sid = msg
                                .pointer("/params/sessionId")
                                .and_then(Value::as_str)
                                .unwrap_or("");
                            if let Ok(mut f) = std::fs::OpenOptions::new()
                                .create(true)
                                .append(true)
                                .open(&log_path)
                            {
                                let _ = writeln!(
                                    f,
                                    "{}",
                                    json!({ "sessionId": sid, "prompt": prompt_text })
                                );
                            }
                        }
                    }
                    if mode == "empty_reply" {
                        write_frame(
                            &mut stdout,
                            &json!({
                                "jsonrpc": "2.0", "id": id, "result": { "stopReason": "end_turn" }
                            }),
                        );
                        continue;
                    }
                    if mode == "prompt_auth_error" {
                        write_frame(
                            &mut stdout,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "error": {
                                    "code": -32000,
                                    "message": "Session token expired"
                                }
                            }),
                        );
                        continue;
                    }
                    let sid = msg
                        .pointer("/params/sessionId")
                        .and_then(Value::as_str)
                        .unwrap_or("mock-sess-1");

                    if msg
                        .pointer("/params/prompt/0/text")
                        .and_then(Value::as_str)
                        .is_some_and(|text| text.ends_with("Return long report"))
                    {
                        for part in ["证".repeat(70000), "REPORT_TAIL".into()] {
                            write_frame(
                                &mut stdout,
                                &json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":sid,"update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":part}}}}),
                            );
                        }
                        write_frame(
                            &mut stdout,
                            &json!({"jsonrpc":"2.0","id":id,"result":{"stopReason":"end_turn"}}),
                        );
                        continue;
                    }

                    // Emit diagnostic noise line (must be ignored safely by client).
                    writeln!(stdout, "non-json diagnostic banner").unwrap();
                    stdout.flush().unwrap();

                    // Stream thought, message, tool call, diff update, plan, usage, unknown.
                    write_frame(
                        &mut stdout,
                        &json!({
                            "jsonrpc": "2.0",
                            "method": "session/update",
                            "params": {
                                "sessionId": sid,
                                "update": {
                                    "sessionUpdate": "agent_thought_chunk",
                                    "content": { "type": "text", "text": "thinking..." }
                                }
                            }
                        }),
                    );
                    write_frame(
                        &mut stdout,
                        &json!({
                            "jsonrpc": "2.0",
                            "method": "session/update",
                            "params": {
                                "sessionId": sid,
                                "update": {
                                    "sessionUpdate": "agent_message_chunk",
                                    "content": { "type": "text", "text": "hello world" }
                                }
                            }
                        }),
                    );
                    write_frame(
                        &mut stdout,
                        &json!({
                            "jsonrpc": "2.0",
                            "method": "session/update",
                            "params": {
                                "sessionId": sid,
                                "update": {
                                    "sessionUpdate": "tool_call",
                                    "toolCallId": "tc-1",
                                    "title": "Edit main.rs",
                                    "kind": "edit",
                                    "status": "in_progress"
                                }
                            }
                        }),
                    );
                    write_frame(
                        &mut stdout,
                        &json!({
                            "jsonrpc": "2.0",
                            "method": "session/update",
                            "params": {
                                "sessionId": sid,
                                "update": {
                                    "sessionUpdate": "tool_call_update",
                                    "toolCallId": "tc-1",
                                    "status": "completed",
                                    "content": [{
                                        "type": "diff",
                                        "path": "src/main.rs",
                                        "oldText": "old",
                                        "newText": "new"
                                    }]
                                }
                            }
                        }),
                    );
                    write_frame(
                        &mut stdout,
                        &json!({
                            "jsonrpc": "2.0",
                            "method": "session/update",
                            "params": {
                                "sessionId": sid,
                                "update": {
                                    "sessionUpdate": "usage_update",
                                    "used": 1234,
                                    "size": 1048576
                                }
                            }
                        }),
                    );
                    write_frame(
                        &mut stdout,
                        &json!({
                            "jsonrpc": "2.0",
                            "method": "session/update",
                            "params": {
                                "sessionId": sid,
                                "update": {
                                    "sessionUpdate": "vendor_future_event",
                                    "payload": 42
                                }
                            }
                        }),
                    );

                    if mode == "permission_approve" || mode == "permission_cancel" {
                        // Send Agent -> Client `session/request_permission` and BLOCK until answered.
                        write_frame(
                            &mut stdout,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": 9001,
                                "method": "session/request_permission",
                                "params": {
                                    "sessionId": sid,
                                    "toolCall": {
                                        "toolCallId": "tc-perm",
                                        "title": "Run shell command",
                                        "kind": "execute",
                                        "rawInput": { "cmd": "cargo test" }
                                    },
                                    "options": [
                                        { "optionId": "allow_once", "name": "Allow once", "kind": "allow_once" },
                                        { "optionId": "reject_once", "name": "Reject", "kind": "reject_once" }
                                    ]
                                }
                            }),
                        );

                        // Wait strictly for response to id 9001! If client fails to cancel
                        // pending permission before session/cancel, this deadlocks.
                        let mut outcome_kind = String::new();
                        let mut selected_option = None;
                        while let Some(Ok(resp_line)) = lines.next() {
                            let Ok(resp_msg) = serde_json::from_str::<Value>(resp_line.trim())
                            else {
                                continue;
                            };
                            if resp_msg.get("id") == Some(&json!(9001)) {
                                outcome_kind = resp_msg
                                    .pointer("/result/outcome/outcome")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string();
                                selected_option = resp_msg
                                    .pointer("/result/outcome/optionId")
                                    .and_then(Value::as_str)
                                    .map(str::to_string);
                                break;
                            }
                        }

                        let stop_reason = if outcome_kind == "cancelled" {
                            "cancelled"
                        } else {
                            "end_turn"
                        };
                        write_frame(
                            &mut stdout,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {
                                    "stopReason": stop_reason,
                                    "selectedOption": selected_option
                                }
                            }),
                        );
                        continue;
                    }

                    write_frame(
                        &mut stdout,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": { "stopReason": "end_turn" }
                        }),
                    );
                }
                "session/close" => {
                    write_frame(
                        &mut stdout,
                        &json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
                    );
                }
                "session/resume" if mode == "resume_error" => {
                    write_frame(
                        &mut stdout,
                        &json!({"jsonrpc":"2.0", "id":id, "error":{"code":-32602,"message":"session not found"}}),
                    );
                }
                "session/resume" => {
                    write_frame(
                        &mut stdout,
                        &json!({ "jsonrpc": "2.0", "id": id, "result": { "resumed": true } }),
                    );
                }
                "session/fork" => {
                    if mode == "fork_error" {
                        write_frame(
                            &mut stdout,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "error": {
                                    "code": -32601,
                                    "message": "session/fork failed"
                                }
                            }),
                        );
                        continue;
                    }
                    let params = msg.get("params").cloned().unwrap_or(Value::Null);
                    let src_sid = params
                        .get("sessionId")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown");
                    write_frame(
                        &mut stdout,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "sessionId": if mode == "echo_fork_id" { src_sid.to_string() } else { format!("mock-fork-{src_sid}") },
                                "configOptions": [
                                    {
                                        "id": "model",
                                        "name": "Model",
                                        "category": "model",
                                        "currentValue": "gemini-4-neon",
                                        "options": [
                                            { "value": "gemini-4-neon", "name": "Gemini 4 Neon" }
                                        ]
                                    },
                                    {
                                        "id": "mode",
                                        "name": "Mode",
                                        "category": "mode",
                                        "currentValue": "default",
                                        "options": [
                                            { "value": "default", "name": "Default" },
                                            { "value": "plan", "name": "Plan" }
                                        ]
                                    }
                                ],
                                "_meta": {
                                    "forkedFrom": src_sid,
                                    "receivedParams": params
                                }
                            }
                        }),
                    );
                }
                _ => {}
            }
        }
        std::process::exit(0);
    }

    fn spawn_mock(
        mode: &str,
        is_antigravity: bool,
    ) -> (
        AcpClient,
        mpsc::UnboundedReceiver<AcpUpdateEvent>,
        mpsc::UnboundedReceiver<AcpPermissionRequest>,
    ) {
        let mut env = HashMap::new();
        env.insert("CLAUDINAL_MOCK_ACP_MODE".into(), mode.into());
        env.insert("MOCK_EXPLICIT_ENV".into(), "kept-value".into());
        let config = AcpLaunchConfig {
            command: std::env::current_exe().unwrap(),
            args: vec![
                "--exact".into(),
                "collab::acp::tests::mock_acp_child_process".into(),
                "--nocapture".into(),
            ],
            cwd: std::env::temp_dir(),
            env,
            strip_parent_host_env: true,
            is_antigravity,
        };
        let (update_tx, update_rx) = mpsc::unbounded_channel();
        let (perm_tx, perm_rx) = mpsc::unbounded_channel();
        let client = AcpClient::spawn(config, update_tx, perm_tx).unwrap();
        (client, update_rx, perm_rx)
    }

    #[tokio::test]
    async fn acp_initialize_session_new_env_mcp_and_streaming() {
        let (client, mut updates, _perms) = spawn_mock("normal", true);
        let init = client.initialize().await.unwrap();
        assert_eq!(init.protocol_version, 1);
        assert_eq!(init.agent_name.as_deref(), Some("Mock ACP Agent"));
        assert_eq!(init.agent_version.as_deref(), Some("1.2.3"));
        assert!(init.capabilities.load_session);
        assert!(init.capabilities.supports_resume);
        assert!(init.capabilities.supports_close);
        assert!(init.capabilities.supports_system_prompt);

        let mut mcp_env = HashMap::new();
        mcp_env.insert("TOKEN".into(), "secret-123".into());
        let mcp = AcpMcpServer::stdio(
            "claudinal_collab",
            "claudinal.exe",
            vec!["--collab-mcp-server".into()],
            mcp_env,
        );

        let session = client
            .session_new(
                "/workspace/demo",
                vec![mcp],
                vec!["/workspace/extra".into()],
                Some("Be concise.".into()),
            )
            .await
            .unwrap();
        assert_eq!(session.session_id, "mock-sess-1");
        assert!(session.system_prompt_accepted);
        assert_eq!(session.config_options.len(), 2);
        assert_eq!(session.config_options[0].id, "model");

        let meta = session.meta.unwrap();
        assert_eq!(meta["strippedOk"], json!(true));
        assert_eq!(meta["explicitEnv"], json!("kept-value"));
        // Verify MCP env serialized as array of {name, value} objects.
        assert_eq!(
            meta["receivedParams"]["mcpServers"][0]["env"],
            json!([{ "name": "TOKEN", "value": "secret-123" }])
        );
        // Verify Antigravity disabledTools _meta injected.
        assert_eq!(
            meta["receivedParams"]["_meta"]["antigravity"]["disabledTools"],
            json!(["run_workflow"])
        );

        let updated_opts = client
            .session_set_config_option("mock-sess-1", "mode", "plan")
            .await
            .unwrap();
        assert_eq!(updated_opts[0].current_value, "plan");

        let prompt_res = client
            .session_prompt(
                "mock-sess-1",
                vec![json!({ "type": "text", "text": "Review this" })],
            )
            .await
            .unwrap();
        assert_eq!(prompt_res.stop_reason, "end_turn");

        let mut collected = Vec::new();
        while let Ok(ev) = updates.try_recv() {
            collected.push(ev);
        }
        assert!(collected.iter().any(
            |e| matches!(e, AcpUpdateEvent::AgentThoughtChunk { text, .. } if text == "thinking...")
        ));
        assert!(collected.iter().any(
            |e| matches!(e, AcpUpdateEvent::AgentMessageChunk { text, .. } if text == "hello world")
        ));
        assert!(collected.iter().any(
            |e| matches!(e, AcpUpdateEvent::ToolCall { tool_call_id, .. } if tool_call_id == "tc-1")
        ));
        assert!(collected.iter().any(|e| matches!(e, AcpUpdateEvent::ToolCallUpdate { diffs, .. } if diffs.len() == 1 && diffs[0].path == "src/main.rs")));
        assert!(collected.iter().any(
            |e| matches!(e, AcpUpdateEvent::UsageUpdate { usage, .. } if usage.used_tokens == 1234)
        ));
        assert!(collected.iter().any(|e| matches!(e, AcpUpdateEvent::Unknown { update_type, .. } if update_type == "vendor_future_event")));

        client.shutdown().await;
    }

    #[tokio::test]
    async fn acp_permission_approve_completes_turn() {
        let (client, _updates, mut perms) = spawn_mock("permission_approve", false);
        client.initialize().await.unwrap();
        let sess = client
            .session_new("/tmp", vec![], vec![], None)
            .await
            .unwrap();

        let prompt_fut = client.session_prompt(
            &sess.session_id,
            vec![json!({ "type": "text", "text": "run test" })],
        );
        let responder_fut = async {
            let req = tokio::time::timeout(Duration::from_secs(5), perms.recv())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(req.title, "Run shell command");
            assert_eq!(req.options.len(), 2);
            client
                .respond_permission(&req.request_id, Some("allow_once"), false)
                .unwrap();
        };

        let (prompt_res, ()) = tokio::join!(prompt_fut, responder_fut);
        let prompt_res = prompt_res.unwrap();
        assert_eq!(prompt_res.stop_reason, "end_turn");
        assert_eq!(prompt_res.raw["selectedOption"], json!("allow_once"));
        client.shutdown().await;
    }

    #[tokio::test]
    async fn acp_session_cancel_resolves_inflight_permission_without_deadlock() {
        let (client, _updates, mut perms) = spawn_mock("permission_cancel", false);
        client.initialize().await.unwrap();
        let sess = client
            .session_new("/tmp", vec![], vec![], None)
            .await
            .unwrap();

        let prompt_fut = client.session_prompt(
            &sess.session_id,
            vec![json!({ "type": "text", "text": "cancel me" })],
        );
        let cancel_fut = async {
            let _req = tokio::time::timeout(Duration::from_secs(5), perms.recv())
                .await
                .unwrap()
                .unwrap();
            // Do NOT call respond_permission: session_cancel MUST auto-cancel it!
            client.session_cancel(&sess.session_id).unwrap();
        };

        let (prompt_res, ()) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(prompt_fut, cancel_fut)
        })
        .await
        .expect("session_cancel must never deadlock with pending permission");
        let prompt_res = prompt_res.unwrap();
        assert_eq!(prompt_res.stop_reason, "cancelled");
        client.shutdown().await;
    }

    #[tokio::test]
    async fn acp_detects_auth_required_minus_32000() {
        let (client, _updates, _perms) = spawn_mock("auth_error", true);
        client.initialize().await.unwrap();
        let err = client
            .session_new("/tmp", vec![], vec![], None)
            .await
            .unwrap_err();
        assert!(matches!(err, AcpError::AuthRequired { .. }));
        let crate_err: Error = err.into();
        assert!(is_auth_required_error(&crate_err));
        client.shutdown().await;
    }

    #[tokio::test]
    async fn acp_legacy_set_mode_fallback_works() {
        let (client, _updates, _perms) = spawn_mock("legacy_mode_only", false);
        client.initialize().await.unwrap();
        let sess = client
            .session_new("/tmp", vec![], vec![], None)
            .await
            .unwrap();
        let opts = client
            .session_set_config_option(&sess.session_id, "mode", "plan")
            .await
            .unwrap();
        assert!(opts.is_empty());
        let resumed = client
            .session_resume(&sess.session_id, "/tmp", vec![])
            .await
            .unwrap();
        assert_eq!(resumed["resumed"], json!(true));
        client.session_close(&sess.session_id).await.unwrap();
        client.shutdown().await;
    }

    #[tokio::test]
    async fn acp_probe_initialize_succeeds_cleanly() {
        let mut env = HashMap::new();
        env.insert("CLAUDINAL_MOCK_ACP_MODE".into(), "normal".into());
        let init = probe_acp_initialize(
            std::env::current_exe().unwrap(),
            vec![
                "--exact".into(),
                "collab::acp::tests::mock_acp_child_process".into(),
                "--nocapture".into(),
            ],
            std::env::temp_dir(),
            env,
        )
        .await
        .unwrap();
        assert_eq!(init.protocol_version, 1);
        assert_eq!(init.agent_name.as_deref(), Some("Mock ACP Agent"));
    }

    #[tokio::test]
    async fn acp_terminate_now_kills_inflight_prompt_through_arc() {
        let (client, _updates, mut perms) = spawn_mock("permission_cancel", false);
        let client = Arc::new(client);
        client.initialize().await.unwrap();
        let sess = client
            .session_new("/tmp", vec![], vec![], None)
            .await
            .unwrap();

        let client_prompt = client.clone();
        let sid = sess.session_id.clone();
        let prompt_task = tokio::spawn(async move {
            client_prompt
                .session_prompt(&sid, vec![json!({ "type": "text", "text": "block" })])
                .await
        });

        // Wait until child is actively blocked inside permission request, then terminate via Arc.
        let _perm = tokio::time::timeout(Duration::from_secs(5), perms.recv())
            .await
            .unwrap()
            .unwrap();
        client.terminate_now();

        let res = tokio::time::timeout(Duration::from_secs(5), prompt_task)
            .await
            .expect("terminate_now must promptly unblock inflight prompt")
            .unwrap();
        assert!(res.is_ok() || matches!(res, Err(AcpError::Closed { .. })));
    }

    #[test]
    fn extract_npm_cmd_shim_js_path_parses_dp0_variants() {
        let shim_dir = PathBuf::from(r"C:\Users\dev\AppData\Roaming\npm");
        let content = r#"
@ECHO off
IF EXIST "%~dp0\node.exe" (
  "%~dp0\node.exe"  "%~dp0\node_modules\@openai\codex\bin\codex.js" %*
) ELSE (
  node  "%~dp0\node_modules\@openai\codex\bin\codex.js" %*
)
"#;
        let parsed = extract_shim_js_path(content, &shim_dir).unwrap();
        assert_eq!(
            parsed,
            PathBuf::from(
                r"C:\Users\dev\AppData\Roaming\npm\node_modules\@openai\codex\bin\codex.js"
            )
        );
    }

    #[tokio::test]
    async fn acp_supports_fork_discovery_and_session_fork_roundtrip() {
        // 1) Normal mock advertises `sessionCapabilities.fork` and completes `session/fork` RPC.
        let (client, _updates, _perms) = spawn_mock("normal", true);
        let init = client.initialize().await.unwrap();
        assert!(init.capabilities.supports_fork);

        let mut mcp_env = HashMap::new();
        mcp_env.insert("CLAUDINAL_COLLAB_ROLE".into(), "worker".into());
        let mcp = AcpMcpServer::stdio(
            "claudinal_collab",
            "claudinal.exe",
            vec!["--collab-mcp-server".into()],
            mcp_env,
        );

        let forked = client
            .session_fork("src-sess-42", "/workspace/demo", vec![mcp])
            .await
            .unwrap();
        assert_eq!(forked.session_id, "mock-fork-src-sess-42");
        assert!(!forked.system_prompt_accepted);
        assert_eq!(forked.config_options.len(), 2);
        let meta = forked.meta.unwrap();
        assert_eq!(meta["forkedFrom"], json!("src-sess-42"));
        assert_eq!(meta["receivedParams"]["sessionId"], json!("src-sess-42"));
        assert_eq!(meta["receivedParams"]["cwd"], json!("/workspace/demo"));
        assert_eq!(
            meta["receivedParams"]["mcpServers"][0]["env"],
            json!([{ "name": "CLAUDINAL_COLLAB_ROLE", "value": "worker" }])
        );
        assert_eq!(
            meta["receivedParams"]["_meta"]["antigravity"]["disabledTools"],
            json!(["run_workflow"])
        );
        assert_eq!(
            client.shared.active_session_id.lock().unwrap().as_deref(),
            Some("mock-fork-src-sess-42")
        );
        client.shutdown().await;

        // 2) Agent omitting `sessionCapabilities.fork` sets `supports_fork == false`.
        let (no_fork_client, _u2, _p2) = spawn_mock("no_fork", false);
        let no_fork_init = no_fork_client.initialize().await.unwrap();
        assert!(!no_fork_init.capabilities.supports_fork);
        no_fork_client.shutdown().await;

        // 3) `session/fork` RPC failure surfaces clean `AcpError::Rpc`.
        let (err_client, _u3, _p3) = spawn_mock("fork_error", false);
        let err_init = err_client.initialize().await.unwrap();
        assert!(err_init.capabilities.supports_fork);
        let err = err_client
            .session_fork("src-sess-42", "/workspace/demo", vec![])
            .await
            .unwrap_err();
        assert!(matches!(err, AcpError::Rpc { code: -32601, .. }));
        err_client.shutdown().await;

        let (echo_client, _u4, _p4) = spawn_mock("echo_fork_id", false);
        echo_client.initialize().await.unwrap();
        assert!(matches!(
            echo_client
                .session_fork("source", "/workspace/demo", vec![])
                .await,
            Err(AcpError::Protocol(_))
        ));
        assert!(echo_client
            .shared
            .active_session_id
            .lock()
            .unwrap()
            .is_none());
        echo_client.shutdown().await;
    }
}

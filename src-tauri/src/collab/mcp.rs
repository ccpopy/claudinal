//! Async Tokio stdio JSON-RPC MCP server for Claudinal V2 Swarm collaboration.
//!
//! Proxies tool calls over localhost TCP NDJSON (+ bearer token) to the in-app
//! `CollabBroker`, with an automatic in-process standalone fallback when launched
//! outside the desktop host (e.g., offline tests).
//!
//! Role-based tool surface (`MaxDepth = 1` enforcement):
//! - Coordinator (`CLAUDINAL_COLLAB_ROLE != "worker"`): exposes 9 `swarm_*` tools
//! - Worker (`CLAUDINAL_COLLAB_ROLE == "worker"`): exposes ONLY 3 tools
//!   (`swarm_status`, `swarm_board_read`, `swarm_board_post`).

use std::sync::Arc;
use std::time::Duration;

use dashmap::DashMap;
use serde_json::{json, Value};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::Mutex as AsyncMutex;
use tokio::task::JoinHandle;

use crate::collab::broker::{CollabBroker, TokenScope};
use crate::collab::types::CollabRuntimeSettings;
use crate::error::{Error, Result};

const MAX_MCP_LINE_BYTES: usize = 8 * 1024 * 1024;
const WORKER_ALLOWED_TOOLS: &[&str] = &["swarm_status", "swarm_board_read", "swarm_board_post"];

#[derive(Debug, Clone)]
pub(crate) struct McpConfig {
    pub role: String,
    pub broker_url: Option<String>,
    pub broker_token: Option<String>,
    pub swarm_id: Option<String>,
    pub worker_name: Option<String>,
    pub runtime_cwd: Option<String>,
    pub runtime_session_id: Option<String>,
    pub settings: CollabRuntimeSettings,
}

impl McpConfig {
    pub fn from_env() -> Self {
        let role = std::env::var("CLAUDINAL_COLLAB_ROLE")
            .ok()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "coordinator".into());
        let broker_url = std::env::var("CLAUDINAL_COLLAB_BROKER_URL")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let broker_token = std::env::var("CLAUDINAL_COLLAB_BROKER_TOKEN")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let swarm_id = std::env::var("CLAUDINAL_COLLAB_SWARM_ID")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let worker_name = std::env::var("CLAUDINAL_COLLAB_WORKER_NAME")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let runtime_cwd = std::env::var("CLAUDINAL_RUNTIME_CWD")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let runtime_session_id = crate::collab::runtime_session_from_env();
        let settings = crate::collab::runtime_settings_from_env();

        Self {
            role,
            broker_url,
            broker_token,
            swarm_id,
            worker_name,
            runtime_cwd,
            runtime_session_id,
            settings,
        }
    }

    fn is_worker(&self) -> bool {
        self.role == "worker"
    }
}

pub fn run_stdio_mcp_server() -> Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let config = McpConfig::from_env();
    runtime.block_on(async move {
        run_stdio_loop(tokio::io::stdin(), tokio::io::stdout(), config, None).await
    })
}

pub(crate) async fn run_stdio_loop<R, W>(
    input: R,
    output: W,
    config: McpConfig,
    standalone_broker: Option<CollabBroker>,
) -> Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let config = Arc::new(config);
    let writer = Arc::new(AsyncMutex::new(output));
    let inflight: Arc<DashMap<String, JoinHandle<()>>> = Arc::new(DashMap::new());
    let fallback_broker = Arc::new(standalone_broker.unwrap_or_else(CollabBroker::new));

    let mut reader = BufReader::new(input);
    loop {
        let Some(line) = read_bounded_line(&mut reader, MAX_MCP_LINE_BYTES).await? else {
            break;
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let message: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(err) => {
                let _ = write_json_line(
                    &writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": Value::Null,
                        "error": {
                            "code": -32700,
                            "message": format!("parse error: {err}")
                        }
                    }),
                )
                .await;
                continue;
            }
        };

        let method = message
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let id = message.get("id").cloned();

        // Notifications (no id).
        let Some(id) = id else {
            if method == "notifications/cancelled" {
                if let Some(req_id) = message.pointer("/params/requestId") {
                    let key = canonical_id_key(req_id);
                    if let Some((_, handle)) = inflight.remove(&key) {
                        handle.abort();
                    }
                }
            }
            continue;
        };

        match method.as_str() {
            "initialize" => {
                let protocol_version = message
                    .pointer("/params/protocolVersion")
                    .and_then(Value::as_str)
                    .unwrap_or("2024-11-05");
                let resp = json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "protocolVersion": protocol_version,
                        "capabilities": { "tools": {} },
                        "serverInfo": {
                            "name": "claudinal-collab",
                            "version": env!("CARGO_PKG_VERSION")
                        }
                    }
                });
                write_json_line(&writer, &resp).await?;
            }
            "ping" => {
                let resp = json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {}
                });
                write_json_line(&writer, &resp).await?;
            }
            "tools/list" => {
                let resp = json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": tools_list(config.is_worker())
                });
                write_json_line(&writer, &resp).await?;
            }
            "tools/call" => {
                let params = message.get("params").cloned().unwrap_or_else(|| json!({}));
                let key = canonical_id_key(&id);
                let writer_task = writer.clone();
                let cfg_task = config.clone();
                let broker_task = fallback_broker.clone();
                let inflight_task = inflight.clone();
                let key_cleanup = key.clone();
                let id_clone = id.clone();

                let handle = tokio::spawn(async move {
                    let result = match call_tool(&cfg_task, &broker_task, params).await {
                        Ok(value) => value,
                        Err(err) => tool_error(err.to_string()),
                    };
                    inflight_task.remove(&key_cleanup);
                    let resp = json!({
                        "jsonrpc": "2.0",
                        "id": id_clone,
                        "result": result
                    });
                    let _ = write_json_line(&writer_task, &resp).await;
                });
                inflight.insert(key, handle);
            }
            _ => {
                let resp = json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": {
                        "code": -32601,
                        "message": format!("unknown MCP method: {method}")
                    }
                });
                write_json_line(&writer, &resp).await?;
            }
        }
    }

    // Drain any in-flight tasks before exiting cleanly (important for piped stdio tests!).
    let pending: Vec<JoinHandle<()>> = inflight
        .iter()
        .map(|entry| entry.key().clone())
        .collect::<Vec<_>>()
        .into_iter()
        .filter_map(|k| inflight.remove(&k).map(|(_, h)| h))
        .collect();
    for handle in pending {
        let _ = tokio::time::timeout(Duration::from_secs(5), handle).await;
    }

    Ok(())
}

fn canonical_id_key(id: &Value) -> String {
    serde_json::to_string(id).unwrap_or_else(|_| id.to_string())
}

async fn write_json_line<W: AsyncWrite + Unpin>(
    writer: &Arc<AsyncMutex<W>>,
    value: &Value,
) -> Result<()> {
    let mut bytes = serde_json::to_vec(value)?;
    bytes.push(b'\n');
    let mut guard = writer.lock().await;
    guard.write_all(&bytes).await?;
    guard.flush().await?;
    Ok(())
}

async fn read_bounded_line<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    limit: usize,
) -> Result<Option<String>> {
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
            return Err(Error::Other("MCP stdio line exceeded frame limit".into()));
        }
        buf.extend_from_slice(&chunk[..count]);
        reader.consume(count);
        if end.is_some() {
            break;
        }
    }
    Ok(Some(String::from_utf8_lossy(&buf).into_owned()))
}

pub(crate) fn tools_list(is_worker: bool) -> Value {
    let swarm_status = json!({
        "name": "swarm_status",
        "description": "Return Claudinal Swarm enablement, available providers, settings, and active swarms for the current project.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "cwd": { "type": "string" },
                "swarmId": { "type": "string" }
            },
            "additionalProperties": false
        }
    });

    let swarm_board_read = json!({
        "name": "swarm_board_read",
        "description": "Read shared message board messages since a given #seq, or fetch exact messages in full by #seq (seqs), along with worker statuses and pending permissions.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "swarmId": { "type": "string" },
                "sinceSeq": { "type": "integer", "minimum": 0 },
                "limit": { "type": "integer", "minimum": 1, "maximum": 200 },
                "seqs": {
                    "type": "array",
                    "items": { "type": "integer", "minimum": 1 },
                    "description": "Fetch exact board messages by #seq in full (Inline & Spill retrieval)."
                }
            },
            "required": ["swarmId"],
            "additionalProperties": false
        }
    });

    let swarm_board_post = json!({
        "name": "swarm_board_post",
        "description": "Post a message to the shared Swarm board. Use @worker / @all mentions and semantic tags ([DECISION], [STATUS], [RESULT], [DONE], [QUESTION], [CHALLENGE]).",
        "inputSchema": {
            "type": "object",
            "properties": {
                "swarmId": { "type": "string" },
                "text": { "type": "string" },
                "replyToSeq": { "type": "integer", "minimum": 1 },
                "wakeMentions": { "type": "boolean" }
            },
            "required": ["swarmId", "text"],
            "additionalProperties": false
        }
    });

    if is_worker {
        return json!({
            "tools": [swarm_status, swarm_board_read, swarm_board_post]
        });
    }

    json!({
        "tools": [
            swarm_status,
            {
                "name": "swarm_create",
                "description": "Create a new Swarm collaboration session for the current project and goal.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "cwd": { "type": "string" },
                        "title": { "type": "string" },
                        "goal": { "type": "string" },
                        "claudeSessionId": { "type": "string" },
                        "mode": { "type": "string", "description": "e.g. discussion, review, parallel_write, swarm" },
                        "maxWorkers": { "type": "integer", "minimum": 1, "maximum": 10 },
                        "maxChallengeRounds": { "type": "integer", "minimum": 1, "maximum": 5 }
                    },
                    "required": ["title", "goal"],
                    "additionalProperties": false
                }
            },
            {
                "name": "swarm_add_worker",
                "description": "Spawn a persistent ACP or CLI worker in the swarm and start its initial brief asynchronously (call multiple times for parallel execution).",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "swarmId": { "type": "string" },
                        "name": { "type": "string", "description": "Unique lowercase roster name (e.g. reviewer-1, coder-backend)" },
                        "role": { "type": "string" },
                        "provider": { "type": "string", "description": "Built-in (antigravity, codex, claude, opencode) or custom ACP id" },
                        "brief": { "type": "string" },
                        "workspaceMode": { "type": "string", "enum": ["inherit", "worktree"] },
                        "writeAllowed": { "type": "boolean" },
                        "allowedPaths": { "type": "array", "items": { "type": "string" } },
                        "permissionPolicy": { "type": "string", "enum": ["follow_session", "ask_user", "auto_allow", "read_only"] },
                        "model": { "type": "string" },
                        "thoughtLevel": { "type": "string" },
                        "mode": { "type": "string" },
                        "clearOnNewTask": { "type": "boolean" },
                        "contextMode": {
                            "type": "string",
                            "enum": ["handoff", "minimal", "fork"],
                            "description": "Startup context mode: handoff (default), minimal (independent verifier), or fork (native session fork from forkFromWorker with structured fallback)."
                        },
                        "forkFromWorker": {
                            "type": "string",
                            "description": "Source worker for contextMode='fork'. Omit to request the main Claude session."
                        },
                        "contextNote": {
                            "type": "string",
                            "description": "Concise inline fact/conclusion note (<= 150 words) handed off to the worker."
                        },
                        "evidenceRefs": {
                            "type": "array",
                            "items": { "type": "string" },
                            "description": "Traceable evidence references (file:line, #seq, or spill paths) to read on demand."
                        },
                        "contextSeqs": {
                            "type": "array",
                            "items": { "type": "integer", "minimum": 1 },
                            "description": "Pinned board #seq entries included inline (or with spill pointer if long)."
                        }
                    },
                    "required": ["swarmId", "name", "role", "provider", "brief"],
                    "additionalProperties": false
                }
            },
            {
                "name": "swarm_send",
                "description": "Send a follow-up steering message or adversarial challenge to an existing worker's persistent session (subject to maxChallengeRounds circuit breaker).",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "swarmId": { "type": "string" },
                        "workerName": { "type": "string" },
                        "message": { "type": "string" },
                        "challenge": { "type": "boolean" },
                        "contextNote": {
                            "type": "string",
                            "description": "Concise inline fact/conclusion note (<= 150 words) prepended to the follow-up message."
                        },
                        "evidenceRefs": {
                            "type": "array",
                            "items": { "type": "string" },
                            "description": "Traceable evidence references (file:line, #seq, or spill paths)."
                        },
                        "contextSeqs": {
                            "type": "array",
                            "items": { "type": "integer", "minimum": 1 },
                            "description": "Pinned board #seq entries attached inline (or with spill pointer if long)."
                        }
                    },
                    "required": ["swarmId", "workerName", "message"],
                    "additionalProperties": false
                }
            },
            swarm_board_post,
            swarm_board_read,
            {
                "name": "swarm_wait",
                "description": "Wait for workers to finish (waitForIdle=true), new board messages, or permissions/auth. Long messages arrive as excerpts. Fetch originals with swarm_board_read(seqs=[...]).",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "swarmId": { "type": "string" },
                        "sinceSeq": { "type": "integer", "minimum": 0 },
                        "waitForIdle": {
                            "type": "boolean",
                            "description": "When true, wait until all active workers become idle/finished or require human attention (ideal after dispatching parallel coding workers)."
                        },
                        "timeoutSecs": { "type": "integer", "minimum": 1, "maximum": 120 }
                    },
                    "required": ["swarmId"],
                    "additionalProperties": false
                }
            },
            {
                "name": "swarm_control_worker",
                "description": "Cancel an in-flight worker turn, gracefully close a worker session (optionally removing its git worktree), or switch an ACP config option (model/thought_level/mode).",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "swarmId": { "type": "string" },
                        "workerName": { "type": "string" },
                        "action": { "type": "string", "enum": ["cancel", "close", "set_config"] },
                        "cleanupWorktree": { "type": "boolean" },
                        "configId": { "type": "string" },
                        "value": { "type": "string" }
                    },
                    "required": ["swarmId", "workerName", "action"],
                    "additionalProperties": false
                }
            },
            {
                "name": "swarm_merge",
                "description": "With full access, merge a reviewed worker branch into this project's current branch. Pending worker edits are committed first. Conflicts are rolled back and sent to the worker by default. cleanup=true closes the worker and removes its clean worktree.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "swarmId": { "type": "string" },
                        "workerName": { "type": "string" },
                        "strategy": { "type": "string", "enum": ["merge", "squash"] },
                        "message": { "type": "string", "description": "Commit message; defaults to a conventional chore(swarm) message." },
                        "cleanup": { "type": "boolean" },
                        "challengeOnConflict": { "type": "boolean" }
                    },
                    "required": ["swarmId", "workerName"],
                    "additionalProperties": false
                }
            },
            {
                "name": "swarm_verify",
                "description": "Run a supervised shell verification under full access and post its [RESULT]. With a restricted grant, use the main session's normal command tool.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "swarmId": { "type": "string" },
                        "command": { "type": "string" },
                        "cwd": { "type": "string" },
                        "workerName": { "type": "string" }
                    },
                    "required": ["swarmId", "command"],
                    "additionalProperties": false
                }
            }
        ]
    })
}

async fn call_tool(
    config: &McpConfig,
    fallback_broker: &CollabBroker,
    params: Value,
) -> Result<Value> {
    let name = params
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let arguments = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));

    if config.is_worker() && !WORKER_ALLOWED_TOOLS.contains(&name) {
        return Err(Error::Other(format!(
            "forbidden: worker role cannot invoke '{name}' (MaxDepth=1 restricts workers to swarm_status, swarm_board_read, swarm_board_post)"
        )));
    }

    let result = if let (Some(url), Some(token)) = (&config.broker_url, &config.broker_token) {
        call_remote_broker(url, token, name, arguments).await?
    } else {
        let scope = TokenScope {
            role: config.role.clone(),
            swarm_id: config.swarm_id.clone(),
            worker_name: config.worker_name.clone(),
            cwd: config.runtime_cwd.clone(),
            runtime_session_id: config.runtime_session_id.clone(),
            settings: config.settings.clone(),
        };
        fallback_broker
            .execute_broker_action(&scope, name, arguments)
            .await?
    };

    Ok(tool_text(result))
}

async fn call_remote_broker(
    url: &str,
    token: &str,
    action: &str,
    arguments: Value,
) -> Result<Value> {
    let stream = TcpStream::connect(url)
        .await
        .map_err(|err| Error::Other(format!("connect collab broker {url}: {err}")))?;
    let (read_half, mut write_half) = stream.into_split();

    let frame = json!({
        "token": token,
        "action": action,
        "arguments": arguments
    });
    let mut bytes = serde_json::to_vec(&frame)?;
    bytes.push(b'\n');
    write_half.write_all(&bytes).await?;
    write_half.flush().await?;

    let mut reader = BufReader::new(read_half);
    let Some(line) = read_bounded_line(&mut reader, MAX_MCP_LINE_BYTES).await? else {
        return Err(Error::Other(
            "collab broker closed connection without response".into(),
        ));
    };
    let resp: Value = serde_json::from_str(line.trim())?;
    if resp.get("ok").and_then(Value::as_bool) == Some(true) {
        Ok(resp.get("result").cloned().unwrap_or(Value::Null))
    } else {
        let message = resp
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("unknown broker error");
        Err(Error::Other(message.to_string()))
    }
}

fn tool_text(value: Value) -> Value {
    json!({
        "content": [
            {
                "type": "text",
                "text": serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string())
            }
        ]
    })
}

fn tool_error(message: String) -> Value {
    json!({
        "content": [
            {
                "type": "text",
                "text": message
            }
        ],
        "isError": true
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collab::broker::CollabCreateSwarmRequest;
    use std::path::PathBuf;
    use uuid::Uuid;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(prefix: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("{prefix}-{}", Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    async fn run_mcp_session(
        requests: Vec<Value>,
        config: McpConfig,
        standalone_broker: Option<CollabBroker>,
    ) -> Vec<Value> {
        let mut input_bytes = Vec::new();
        for req in requests {
            input_bytes.extend_from_slice(&serde_json::to_vec(&req).unwrap());
            input_bytes.push(b'\n');
        }
        let (mut client_read, server_write) = tokio::io::duplex(256 * 1024);
        let reader_task = tokio::spawn(async move {
            use tokio::io::AsyncReadExt;
            let mut out = Vec::new();
            client_read.read_to_end(&mut out).await.unwrap();
            out
        });
        run_stdio_loop(
            std::io::Cursor::new(input_bytes),
            server_write,
            config,
            standalone_broker,
        )
        .await
        .unwrap();
        let output_bytes = reader_task.await.unwrap();
        let out_str = String::from_utf8(output_bytes).unwrap();
        out_str
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str::<Value>(l).unwrap())
            .collect()
    }

    #[test]
    fn coordinator_exposes_9_swarm_tools_and_worker_exposes_only_3() {
        let coord_tools = tools_list(false)["tools"].as_array().unwrap().clone();
        let coord_names: Vec<&str> = coord_tools
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            coord_names,
            vec![
                "swarm_status",
                "swarm_create",
                "swarm_add_worker",
                "swarm_send",
                "swarm_board_post",
                "swarm_board_read",
                "swarm_wait",
                "swarm_control_worker",
                "swarm_merge",
                "swarm_verify",
            ]
        );

        let worker_tools = tools_list(true)["tools"].as_array().unwrap().clone();
        let worker_names: Vec<&str> = worker_tools
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            worker_names,
            vec!["swarm_status", "swarm_board_read", "swarm_board_post"]
        );

        let wait_tool = coord_tools
            .iter()
            .find(|t| t["name"] == "swarm_wait")
            .unwrap();
        assert_eq!(wait_tool["inputSchema"]["required"], json!(["swarmId"]));
        assert_eq!(
            wait_tool["inputSchema"]["properties"]["waitForIdle"]["type"],
            json!("boolean")
        );
        assert_eq!(
            wait_tool["inputSchema"]["properties"]["sinceSeq"]["type"],
            json!("integer")
        );
    }

    #[tokio::test]
    async fn mcp_proxy_coordinator_and_worker_role_roundtrip_over_tcp() {
        let tmp = TempDir::new("claudinal-mcp-tcp");
        let work_dir = tmp.0.join("workspace");
        std::fs::create_dir_all(&work_dir).unwrap();
        let broker = CollabBroker::new_in(tmp.0.join("store"));

        let coord_env = broker
            .coordinator_env(
                &work_dir.display().to_string(),
                Some("rt-mcp-1".into()),
                Some(CollabRuntimeSettings::default()),
            )
            .await
            .unwrap();
        let url = coord_env["CLAUDINAL_COLLAB_BROKER_URL"].clone();
        let coord_token = coord_env["CLAUDINAL_COLLAB_BROKER_TOKEN"].clone();

        // 1) Coordinator calls initialize, tools/list, swarm_create, swarm_board_post.
        let coord_cfg = McpConfig {
            role: "coordinator".into(),
            broker_url: Some(url.clone()),
            broker_token: Some(coord_token),
            swarm_id: None,
            worker_name: None,
            runtime_cwd: Some(work_dir.display().to_string()),
            runtime_session_id: Some("rt-mcp-1".into()),
            settings: CollabRuntimeSettings::default(),
        };

        let responses = run_mcp_session(
            vec![
                json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} }),
                json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }),
                json!({
                    "jsonrpc": "2.0",
                    "id": 3,
                    "method": "tools/call",
                    "params": {
                        "name": "swarm_create",
                        "arguments": {
                            "title": "MCP Swarm",
                            "goal": "Verify async MCP proxy"
                        }
                    }
                }),
            ],
            coord_cfg,
            None,
        )
        .await;

        assert_eq!(responses.len(), 3);
        let init_resp = responses.iter().find(|r| r["id"] == 1).unwrap();
        assert_eq!(
            init_resp["result"]["serverInfo"]["name"],
            "claudinal-collab"
        );

        let list_resp = responses.iter().find(|r| r["id"] == 2).unwrap();
        assert_eq!(list_resp["result"]["tools"].as_array().unwrap().len(), 10);

        let create_resp = responses.iter().find(|r| r["id"] == 3).unwrap();
        assert!(create_resp["result"].get("isError").is_none());
        let created_text = create_resp["result"]["content"][0]["text"]
            .as_str()
            .unwrap();
        let created_swarm: Value = serde_json::from_str(created_text).unwrap();
        let swarm_id = created_swarm["id"].as_str().unwrap().to_string();

        // 2) Worker session over MCP: sees only 3 tools, can post & read, CANNOT call swarm_add_worker.
        let worker_env = broker
            .mint_worker_env(
                &swarm_id,
                "reviewer",
                &work_dir.display().to_string(),
                &CollabRuntimeSettings::default(),
            )
            .await
            .unwrap();
        let worker_cfg = McpConfig {
            role: "worker".into(),
            broker_url: Some(url),
            broker_token: Some(worker_env["CLAUDINAL_COLLAB_BROKER_TOKEN"].clone()),
            swarm_id: Some(swarm_id.clone()),
            worker_name: Some("reviewer".into()),
            runtime_cwd: Some(work_dir.display().to_string()),
            runtime_session_id: None,
            settings: CollabRuntimeSettings::default(),
        };

        let worker_responses = run_mcp_session(
            vec![
                json!({ "jsonrpc": "2.0", "id": 10, "method": "tools/list" }),
                json!({
                    "jsonrpc": "2.0",
                    "id": 11,
                    "method": "tools/call",
                    "params": {
                        "name": "swarm_add_worker",
                        "arguments": {
                            "swarmId": swarm_id,
                            "name": "nested",
                            "role": "Sub",
                            "provider": "antigravity",
                            "brief": "Should fail"
                        }
                    }
                }),
                json!({
                    "jsonrpc": "2.0",
                    "id": 12,
                    "method": "tools/call",
                    "params": {
                        "name": "swarm_board_post",
                        "arguments": {
                            "swarmId": swarm_id,
                            "text": "@coordinator [RESULT] Looks solid"
                        }
                    }
                }),
            ],
            worker_cfg,
            None,
        )
        .await;

        assert_eq!(worker_responses.len(), 3);
        let w_list = worker_responses.iter().find(|r| r["id"] == 10).unwrap();
        assert_eq!(w_list["result"]["tools"].as_array().unwrap().len(), 3);

        let w_denied = worker_responses.iter().find(|r| r["id"] == 11).unwrap();
        assert_eq!(w_denied["result"]["isError"], json!(true));
        assert!(w_denied["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("MaxDepth=1"));

        let w_posted = worker_responses.iter().find(|r| r["id"] == 12).unwrap();
        assert!(w_posted["result"].get("isError").is_none());
        let posted_json: Value =
            serde_json::from_str(w_posted["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(posted_json["author"], json!("reviewer"));
        assert_eq!(posted_json["seq"], json!(1));

        broker.shutdown().await;
    }

    #[tokio::test]
    async fn mcp_standalone_fallback_works_without_tcp_broker() {
        let tmp = TempDir::new("claudinal-mcp-standalone");
        let work_dir = tmp.0.join("workspace");
        std::fs::create_dir_all(&work_dir).unwrap();
        let broker = CollabBroker::new_in(tmp.0.join("store"));

        let cfg = McpConfig {
            role: "coordinator".into(),
            broker_url: None,
            broker_token: None,
            swarm_id: None,
            worker_name: None,
            runtime_cwd: Some(work_dir.display().to_string()),
            runtime_session_id: None,
            settings: CollabRuntimeSettings::default(),
        };

        let responses = run_mcp_session(
            vec![json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": {
                    "name": "swarm_create",
                    "arguments": { "title": "Offline", "goal": "Fallback test" }
                }
            })],
            cfg,
            Some(broker.clone()),
        )
        .await;

        assert_eq!(responses.len(), 1);
        assert!(responses[0]["result"].get("isError").is_none());
        let swarms = broker.list_swarms(None).await.unwrap();
        assert_eq!(swarms.len(), 1);
        assert_eq!(swarms[0].title, "Offline");
        broker.shutdown().await;
    }

    #[tokio::test]
    async fn mcp_notifications_cancelled_aborts_inflight_swarm_wait_and_allows_concurrent_ping() {
        let tmp = TempDir::new("claudinal-mcp-cancel");
        let work_dir = tmp.0.join("workspace");
        std::fs::create_dir_all(&work_dir).unwrap();
        let broker = CollabBroker::new_in(tmp.0.join("store"));

        let swarm = broker
            .create_swarm(CollabCreateSwarmRequest {
                cwd: work_dir.display().to_string(),
                title: "Cancel Wait".into(),
                goal: "Test async cancellation".into(),
                claude_session_id: None,
                mode: None,
                max_workers: None,
                max_challenge_rounds: None,
                settings: None,
            })
            .await
            .unwrap();

        let cfg = McpConfig {
            role: "coordinator".into(),
            broker_url: None,
            broker_token: None,
            swarm_id: None,
            worker_name: None,
            runtime_cwd: Some(work_dir.display().to_string()),
            runtime_session_id: None,
            settings: CollabRuntimeSettings::default(),
        };

        let (mut client_write, server_read) = tokio::io::duplex(64 * 1024);
        let (client_read, server_write) = tokio::io::duplex(64 * 1024);
        let broker_srv = broker.clone();
        let server_task = tokio::spawn(async move {
            run_stdio_loop(server_read, server_write, cfg, Some(broker_srv))
                .await
                .unwrap();
        });

        let mut reader = BufReader::new(client_read);
        async fn send(w: &mut tokio::io::DuplexStream, v: Value) {
            let mut bytes = serde_json::to_vec(&v).unwrap();
            bytes.push(b'\n');
            w.write_all(&bytes).await.unwrap();
            w.flush().await.unwrap();
        }

        // Start a 30s swarm_wait that would block a single-threaded MCP server!
        send(
            &mut client_write,
            json!({
                "jsonrpc": "2.0",
                "id": 99,
                "method": "tools/call",
                "params": {
                    "name": "swarm_wait",
                    "arguments": { "swarmId": swarm.id, "sinceSeq": 0, "timeoutSecs": 30 }
                }
            }),
        )
        .await;

        // Immediately send `ping` — async server MUST respond without waiting 30s!
        send(
            &mut client_write,
            json!({ "jsonrpc": "2.0", "id": 100, "method": "ping" }),
        )
        .await;

        let ping_line = tokio::time::timeout(
            Duration::from_secs(2),
            read_bounded_line(&mut reader, MAX_MCP_LINE_BYTES),
        )
        .await
        .expect("ping must not be blocked by inflight swarm_wait")
        .unwrap()
        .unwrap();
        let ping_resp: Value = serde_json::from_str(ping_line.trim()).unwrap();
        assert_eq!(ping_resp["id"], json!(100));

        // Now send `notifications/cancelled` for request 99 and close stdin; server MUST exit promptly!
        send(
            &mut client_write,
            json!({
                "jsonrpc": "2.0",
                "method": "notifications/cancelled",
                "params": { "requestId": 99 }
            }),
        )
        .await;
        drop(client_write);

        tokio::time::timeout(Duration::from_secs(3), server_task)
            .await
            .expect("cancelled swarm_wait must not delay shutdown")
            .unwrap();
        broker.shutdown().await;
    }

    #[tokio::test]
    async fn mcp_swarm_status_workflow_hint_and_swarm_wait_wait_for_idle() {
        let tmp = TempDir::new("claudinal-mcp-wait-idle");
        let work_dir = tmp.0.join("workspace");
        std::fs::create_dir_all(&work_dir).unwrap();
        let broker = CollabBroker::new_in(tmp.0.join("store"));

        let mut settings = CollabRuntimeSettings::default();
        settings.enabled = true;
        settings.session_permission_mode = Some("bypassPermissions".into());
        settings.default_provider = "mock-acp".into();
        settings.enabled_providers = vec!["mock-acp".into()];
        settings.custom_acp_providers = vec![crate::collab::types::CustomAcpProviderConfig {
            id: "mock-acp".into(),
            label: "Mock ACP".into(),
            command: std::env::current_exe().unwrap().display().to_string(),
            args: vec![
                "--exact".into(),
                "collab::acp::tests::mock_acp_child_process".into(),
                "--nocapture".into(),
            ],
            env: std::collections::HashMap::from([(
                "CLAUDINAL_MOCK_ACP_MODE".into(),
                "normal".into(),
            )]),
            responsibility_scope: "test".into(),
            enabled: true,
        }];

        let cfg = McpConfig {
            role: "coordinator".into(),
            broker_url: None,
            broker_token: None,
            swarm_id: None,
            worker_name: None,
            runtime_cwd: Some(work_dir.display().to_string()),
            runtime_session_id: None,
            settings,
        };

        let status_res = run_mcp_session(
            vec![json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": { "name": "swarm_status", "arguments": {} }
            })],
            cfg.clone(),
            Some(broker.clone()),
        )
        .await;
        let status_json: Value = serde_json::from_str(
            status_res[0]["result"]["content"][0]["text"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(status_json["settings"]["effectiveFullAccess"], json!(true));
        assert_eq!(
            status_json["settings"]["effectiveWriteAllowed"],
            json!(true)
        );
        assert_eq!(
            status_json["settings"]["effectivePermissionPolicy"],
            json!("auto_allow")
        );
        assert!(status_json["workflowHint"]
            .as_str()
            .unwrap()
            .contains("waitForIdle=true"));

        let swarm = broker
            .create_swarm(CollabCreateSwarmRequest {
                cwd: work_dir.display().to_string(),
                title: "Wait Idle MCP".into(),
                goal: "Test waitForIdle over MCP".into(),
                claude_session_id: None,
                mode: None,
                max_workers: Some(4),
                max_challenge_rounds: Some(2),
                settings: Some(cfg.settings.clone()),
            })
            .await
            .unwrap();

        let (r1, r2) = tokio::join!(
            broker.add_worker(
                crate::collab::broker::CollabAddWorkerRequest {
                    swarm_id: swarm.id.clone(),
                    name: "coder-a".into(),
                    role: "Frontend".into(),
                    provider: "mock-acp".into(),
                    brief: "Implement UI".into(),
                    workspace_mode: None,
                    write_allowed: None,
                    allowed_paths: None,
                    permission_policy: None,
                    model: None,
                    thought_level: None,
                    mode: None,
                    clear_on_new_task: None,
                    context_mode: None,
                    fork_from_worker: None,
                    context_note: None,
                    evidence_refs: None,
                    context_seqs: None,
                },
                None
            ),
            broker.add_worker(
                crate::collab::broker::CollabAddWorkerRequest {
                    swarm_id: swarm.id.clone(),
                    name: "coder-b".into(),
                    role: "Backend".into(),
                    provider: "mock-acp".into(),
                    brief: "Implement API".into(),
                    workspace_mode: None,
                    write_allowed: None,
                    allowed_paths: None,
                    permission_policy: None,
                    model: None,
                    thought_level: None,
                    mode: None,
                    clear_on_new_task: None,
                    context_mode: None,
                    fork_from_worker: None,
                    context_note: None,
                    evidence_refs: None,
                    context_seqs: None,
                },
                None
            ),
        );
        r1.unwrap();
        r2.unwrap();

        let wait_responses = run_mcp_session(
            vec![json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {
                    "name": "swarm_wait",
                    "arguments": {
                        "swarmId": swarm.id,
                        "waitForIdle": true,
                        "timeoutSecs": 15
                    }
                }
            })],
            cfg,
            Some(broker.clone()),
        )
        .await;
        assert_eq!(wait_responses.len(), 1);
        assert!(wait_responses[0]["result"].get("isError").is_none());
        let wait_json: Value = serde_json::from_str(
            wait_responses[0]["result"]["content"][0]["text"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(wait_json["timedOut"], json!(false));
        assert_eq!(wait_json["allWorkersIdle"], json!(true));
        let workers = wait_json["workersSummary"].as_array().unwrap();
        assert_eq!(workers.len(), 2);
        assert!(workers.iter().all(|w| w["status"] == json!("idle")));

        broker.shutdown().await;
    }

    #[tokio::test]
    async fn mcp_exposes_handoff_schemas_and_board_read_targeted_seqs() {
        let coord_tools = tools_list(false)["tools"].as_array().unwrap().clone();
        let worker_tools = tools_list(true)["tools"].as_array().unwrap().clone();

        // Both coordinator and worker see `swarm_board_read.seqs`.
        for tools in [&coord_tools, &worker_tools] {
            let read_tool = tools
                .iter()
                .find(|t| t["name"] == "swarm_board_read")
                .unwrap();
            assert_eq!(
                read_tool["inputSchema"]["properties"]["seqs"]["type"],
                json!("array")
            );
            assert_eq!(
                read_tool["inputSchema"]["properties"]["seqs"]["items"]["type"],
                json!("integer")
            );
        }

        // Coordinator sees handoff fields on `swarm_add_worker` and `swarm_send`.
        let add_tool = coord_tools
            .iter()
            .find(|t| t["name"] == "swarm_add_worker")
            .unwrap();
        let add_props = &add_tool["inputSchema"]["properties"];
        assert_eq!(
            add_props["contextMode"]["enum"],
            json!(["handoff", "minimal", "fork"])
        );
        assert_eq!(add_props["forkFromWorker"]["type"], json!("string"));
        assert_eq!(add_props["contextNote"]["type"], json!("string"));
        assert_eq!(add_props["evidenceRefs"]["type"], json!("array"));
        assert_eq!(add_props["contextSeqs"]["type"], json!("array"));

        let send_tool = coord_tools
            .iter()
            .find(|t| t["name"] == "swarm_send")
            .unwrap();
        let send_props = &send_tool["inputSchema"]["properties"];
        assert_eq!(send_props["contextNote"]["type"], json!("string"));
        assert_eq!(send_props["evidenceRefs"]["type"], json!("array"));
        assert_eq!(send_props["contextSeqs"]["type"], json!("array"));

        // Functional MCP test: post short + long (spilled) messages and retrieve via `seqs` ignoring `sinceSeq`.
        let tmp = TempDir::new("claudinal-mcp-seqs");
        let work_dir = tmp.0.join("workspace");
        std::fs::create_dir_all(&work_dir).unwrap();
        let broker = CollabBroker::new_in(tmp.0.join("store"));
        let swarm = broker
            .create_swarm(CollabCreateSwarmRequest {
                cwd: work_dir.display().to_string(),
                title: "Targeted Read".into(),
                goal: "Test Inline & Spill retrieval".into(),
                claude_session_id: None,
                mode: None,
                max_workers: None,
                max_challenge_rounds: None,
                settings: None,
            })
            .await
            .unwrap();

        let long_body = format!("[RESULT] Detailed audit: {}", "x".repeat(1500));
        broker
            .post_board(
                crate::collab::broker::CollabPostBoardRequest {
                    swarm_id: swarm.id.clone(),
                    author: Some("architect".into()),
                    text: "[DECISION] Keep protocol stateless".into(),
                    reply_to_seq: None,
                    wake_mentions: Some(false),
                },
                None,
            )
            .await
            .unwrap();
        broker
            .post_board(
                crate::collab::broker::CollabPostBoardRequest {
                    swarm_id: swarm.id.clone(),
                    author: Some("coder".into()),
                    text: "[STATUS] working on handler".into(),
                    reply_to_seq: None,
                    wake_mentions: Some(false),
                },
                None,
            )
            .await
            .unwrap();
        broker
            .post_board(
                crate::collab::broker::CollabPostBoardRequest {
                    swarm_id: swarm.id.clone(),
                    author: Some("auditor".into()),
                    text: long_body.clone(),
                    reply_to_seq: None,
                    wake_mentions: Some(false),
                },
                None,
            )
            .await
            .unwrap();

        let cfg = McpConfig {
            role: "worker".into(),
            broker_url: None,
            broker_token: None,
            swarm_id: Some(swarm.id.clone()),
            worker_name: Some("verifier".into()),
            runtime_cwd: Some(work_dir.display().to_string()),
            runtime_session_id: None,
            settings: CollabRuntimeSettings::default(),
        };
        let responses = run_mcp_session(
            vec![json!({
                "jsonrpc": "2.0",
                "id": 7,
                "method": "tools/call",
                "params": {
                    "name": "swarm_board_read",
                    "arguments": {
                        "swarmId": swarm.id,
                        "sinceSeq": 999,
                        "seqs": [3, 1, 3, 99]
                    }
                }
            })],
            cfg,
            Some(broker.clone()),
        )
        .await;
        assert_eq!(responses.len(), 1);
        assert!(responses[0]["result"].get("isError").is_none());
        let payload: Value = serde_json::from_str(
            responses[0]["result"]["content"][0]["text"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
        let msgs = payload["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0]["seq"], json!(1));
        assert_eq!(msgs[0]["text"], json!("[DECISION] Keep protocol stateless"));
        assert!(msgs[0].get("spillPath").is_none());
        assert_eq!(msgs[1]["seq"], json!(3));
        assert_eq!(msgs[1]["text"], json!(long_body));
        let spill_path = msgs[1]["spillPath"].as_str().unwrap();
        assert!(std::path::Path::new(spill_path).is_file());

        broker.shutdown().await;
    }
}

//! In-app Swarm Host Broker for Claudinal V2 collaboration ("协同").
//!
//! Owns:
//! - Managed Tauri state (`CollabBroker`) with loopback TCP NDJSON IPC server
//!   (bearer-token scoped for Coordinator vs Worker roles, enforcing `MaxDepth = 1`).
//! - Live persistent worker lifecycle for both ACP v1 agents (`agy acp`,
//!   `codex-acp`, `opencode acp`, custom ACP servers) and native CLIs
//!   (`codex exec --json`, `claude -p --output-format stream-json`, `opencode run --format json`).
//! - Shared message board (`#seq`, `@mentions`, `[TAGS]`), auto-waking mentioned
//!   peer workers with `max_challenge_rounds` circuit breaker, and zero-polling
//!   `wait_for_board` event wakeups.
//! - Real-time `collab:event` Tauri event emission + atomic disk persistence.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use dashmap::DashMap;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::process::Command;
use tokio::sync::{broadcast, mpsc, oneshot, watch, Mutex as AsyncMutex};
use tokio::task::JoinHandle;
use tracing::{debug, error, info, warn};
use uuid::Uuid;

use crate::child_process::{disable_socket_inheritance, hide_tokio_window};
use crate::collab::acp::{
    is_auth_required_error, resolve_spawn_command, AcpAgentCapabilities, AcpClient, AcpError,
    AcpLaunchConfig, AcpMcpServer, AcpPermissionRequest, AcpUpdateEvent, PARENT_HOST_ENV_KEYS,
};
use crate::collab::changes::{finish_turn_changes, normalize_allowed_paths};
use crate::collab::providers::{
    detect_providers_with_custom, provider_path_overrides_from_env, resolve_provider_launch,
    ProviderPathOverride, ResolvedProviderLaunch,
};
use crate::collab::store::{
    append_board_jsonl_in, delete_swarm_in, list_swarms_in, normalize_cwd_for_match, now_rfc3339,
    preview, read_swarm_in, resolve_runtime_session_id, v2_storage_root, write_swarm_in,
    write_swarm_spill_in, write_text, VerificationRecord,
};
use crate::collab::types::{
    normalize_worker_name, parse_board_mentions, parse_board_tags, BoardMessage, CollabEvent,
    CollabRuntimeSettings, EffectiveCollabPolicy, NormalizedEntry, PendingPermissionRequest,
    SwarmSession, SwarmWorker, WorkerConfigOption, WorkerUsage,
};
use crate::collab::worktree::{
    create_worker_worktree_in, merge_worker_worktree, remove_worker_worktree_in, WorkerWorktree,
    WorktreeRemoval,
};
use crate::error::{Error, Result};
use crate::proc::ProcessTree;

/// Maximum single NDJSON frame accepted over the localhost broker TCP socket (4 MiB).
const MAX_BROKER_FRAME_BYTES: usize = 4 * 1024 * 1024;
/// Maximum stored normalized entries per worker to keep state JSON & IPC light.
const MAX_WORKER_ENTRIES: usize = 400;
/// Maximum characters stored inside a single entry's text payload.
const MAX_ENTRY_TEXT_CHARS: usize = 64 * 1024;
/// Maximum characters retained in a worker's compact status summary.
const MAX_SUMMARY_CHARS: usize = 2400;
/// Maximum characters for a board message kept inline before spilling full text to disk.
const INLINE_BOARD_MSG_MAX_CHARS: usize = 1200;
/// Excerpt length included inline when a board message is spilled to disk.
const INLINE_SPILL_EXCERPT_CHARS: usize = 900;
/// Maximum characters for an explicit `contextNote` kept inline before spilling to disk.
const HANDOFF_NOTE_INLINE_MAX_CHARS: usize = 800;
/// Maximum characters per compact digest line in structured startup context.
const DIGEST_ITEM_MAX_CHARS: usize = 220;
/// Maximum characters per compact peer index line in relevance-filtered wakeups.
const WAKEUP_PEER_INDEX_MAX_CHARS: usize = 120;
/// Default timeout for a single native CLI worker turn (10 minutes).
const NATIVE_TURN_TIMEOUT: Duration = Duration::from_secs(600);
/// Default timeout for a single ACP prompt turn (15 minutes).
const ACP_TURN_TIMEOUT: Duration = Duration::from_secs(900);
/// Default timeout for swarm shell verification commands (5 minutes).
const VERIFY_TIMEOUT: Duration = Duration::from_secs(300);
/// Hard cap on workers per swarm regardless of user configuration.
const HARD_MAX_WORKERS: u32 = 10;
/// Internal sentinel update type for FIFO-draining the ACP update pump before finalizing a turn.
const FLUSH_UPDATE_TYPE: &str = "__claudinal_flush__";

// ---------------------------------------------------------------------------
// Public IPC Request Structs (`#[serde(rename_all = "camelCase")]`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CollabCreateSwarmRequest {
    pub cwd: String,
    pub title: String,
    pub goal: String,
    #[serde(default)]
    pub claude_session_id: Option<String>,
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub max_workers: Option<u32>,
    #[serde(default)]
    pub max_challenge_rounds: Option<u32>,
    #[serde(default)]
    pub settings: Option<CollabRuntimeSettings>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CollabAddWorkerRequest {
    pub swarm_id: String,
    pub name: String,
    pub role: String,
    pub provider: String,
    pub brief: String,
    #[serde(default)]
    pub workspace_mode: Option<String>,
    #[serde(default)]
    pub write_allowed: Option<bool>,
    #[serde(default)]
    pub allowed_paths: Option<Vec<String>>,
    #[serde(default)]
    pub permission_policy: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub thought_level: Option<String>,
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub clear_on_new_task: Option<bool>,
    #[serde(default)]
    pub context_mode: Option<String>,
    #[serde(default)]
    pub fork_from_worker: Option<String>,
    #[serde(default)]
    pub context_note: Option<String>,
    #[serde(default)]
    pub evidence_refs: Option<Vec<String>>,
    #[serde(default)]
    pub context_seqs: Option<Vec<u64>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CollabSendWorkerRequest {
    pub swarm_id: String,
    pub worker_name: String,
    pub message: String,
    #[serde(default)]
    pub challenge: Option<bool>,
    #[serde(default)]
    pub context_note: Option<String>,
    #[serde(default)]
    pub evidence_refs: Option<Vec<String>>,
    #[serde(default)]
    pub context_seqs: Option<Vec<u64>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CollabPostBoardRequest {
    pub swarm_id: String,
    #[serde(default)]
    pub author: Option<String>,
    pub text: String,
    #[serde(default)]
    pub reply_to_seq: Option<u64>,
    #[serde(default)]
    pub wake_mentions: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CollabMergeWorkerRequest {
    pub swarm_id: String,
    pub worker_name: String,
    /// `merge` (default, --no-ff) or `squash`.
    #[serde(default)]
    pub strategy: Option<String>,
    #[serde(default)]
    pub message: Option<String>,
    /// Close the worker and remove its worktree after a successful merge.
    #[serde(default)]
    pub cleanup: Option<bool>,
    /// On conflict, send the worker a challenge to resolve it (default true).
    #[serde(default)]
    pub challenge_on_conflict: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CollabVerifySwarmRequest {
    pub swarm_id: String,
    pub command: String,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub worker_name: Option<String>,
}

// ---------------------------------------------------------------------------
// Broker Internal State
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct BrokerEndpoint {
    url: String,
}

#[derive(Debug, Clone)]
pub struct TokenScope {
    pub role: String,
    pub swarm_id: Option<String>,
    pub worker_name: Option<String>,
    pub cwd: Option<String>,
    pub runtime_session_id: Option<String>,
    pub settings: CollabRuntimeSettings,
}

#[derive(Debug, Clone)]
struct BoardWakeEvent {
    swarm_id: String,
    seq: u64,
    reason: String,
}

struct LiveAcpSession {
    client: Arc<AcpClient>,
    session_id: String,
    capabilities: AcpAgentCapabilities,
    system_prompt_accepted: bool,
    update_tx: mpsc::UnboundedSender<AcpUpdateEvent>,
    flush_rx: watch::Receiver<u64>,
    next_flush_seq: AtomicU64,
    /// Full current reply for the board. The UI transcript retains bounded entries.
    reply_text: Arc<StdMutex<String>>,
    pump_tasks: StdMutex<Vec<JoinHandle<()>>>,
}

impl LiveAcpSession {
    async fn wait_for_updates_flush(&self) -> Result<()> {
        let seq = self.next_flush_seq.fetch_add(1, Ordering::SeqCst);
        self.update_tx
            .send(AcpUpdateEvent::Unknown {
                session_id: self.session_id.clone(),
                update_type: FLUSH_UPDATE_TYPE.into(),
                raw: json!(seq),
            })
            .map_err(|_| Error::Other("ACP update channel closed before final report".into()))?;
        let mut rx = self.flush_rx.clone();
        tokio::time::timeout(ACP_TURN_TIMEOUT, rx.wait_for(|seen| *seen >= seq))
            .await
            .map_err(|_| Error::Other("ACP final report updates timed out".into()))?
            .map_err(|_| Error::Other("ACP update pump closed before final report".into()))?;
        Ok(())
    }

    fn abort_pumps(&self) {
        let tasks: Vec<JoinHandle<()>> = self.pump_tasks.lock().unwrap().drain(..).collect();
        for task in tasks {
            task.abort();
        }
    }
}

struct QueuedTurn {
    generation: u64,
    previous: Option<oneshot::Receiver<()>>,
    finished: oneshot::Sender<()>,
    handoff: Option<QueuedHandoff>,
}

struct QueuedHandoff {
    dispatch_seq: u64,
    note: Option<String>,
    evidence_refs: Vec<String>,
    context_seqs: Vec<u64>,
}

struct LiveWorkerHandle {
    turn_tail: StdMutex<Option<oneshot::Receiver<()>>>,
    acp: StdMutex<Option<Arc<LiveAcpSession>>>,
    native_cancel: StdMutex<Option<watch::Sender<bool>>>,
    last_seen_board_seq: AtomicU64,
    initial_dispatch_seq: Option<u64>,
    peer_wake_count: AtomicU32,
    posted_report: StdMutex<Option<String>>,
    external_session_id: StdMutex<Option<String>>,
    /// `(source_provider, source_external_session_id)` captured for initial-turn native fork.
    fork_source_session: Option<(String, String)>,
    /// Monotonic turn generation counter (prevents cancel/send races between unwinding and queued turns).
    turn_gen: AtomicU64,
    cancelled_gen: AtomicU64,
    closed: AtomicBool,
    launch: ResolvedProviderLaunch,
    claude_child_sessions: StdMutex<Vec<String>>,
}

impl LiveWorkerHandle {
    fn new(
        launch: ResolvedProviderLaunch,
        initial_seq: u64,
        external_session_id: Option<String>,
        initial_dispatch_seq: Option<u64>,
        fork_source_session: Option<(String, String)>,
    ) -> Self {
        Self {
            turn_tail: StdMutex::new(None),
            acp: StdMutex::new(None),
            native_cancel: StdMutex::new(None),
            last_seen_board_seq: AtomicU64::new(initial_seq),
            initial_dispatch_seq,
            peer_wake_count: AtomicU32::new(0),
            posted_report: StdMutex::new(None),
            external_session_id: StdMutex::new(external_session_id),
            fork_source_session,
            turn_gen: AtomicU64::new(0),
            cancelled_gen: AtomicU64::new(0),
            closed: AtomicBool::new(false),
            launch,
            claude_child_sessions: StdMutex::new(Vec::new()),
        }
    }

    fn queue_turn(&self) -> QueuedTurn {
        let mut tail = self.turn_tail.lock().unwrap();
        let (finished, next) = oneshot::channel();
        QueuedTurn {
            generation: self.turn_gen.fetch_add(1, Ordering::SeqCst) + 1,
            previous: tail.replace(next),
            finished,
            handoff: None,
        }
    }

    fn status_after_turn(&self, generation: u64, status: &'static str) -> &'static str {
        let latest = self.turn_gen.load(Ordering::SeqCst);
        if latest > generation && !self.is_turn_cancelled(latest) {
            "starting"
        } else {
            status
        }
    }

    fn mark_cancelled(&self) {
        let current = self.turn_gen.load(Ordering::SeqCst);
        self.cancelled_gen.fetch_max(current, Ordering::SeqCst);
    }

    fn is_turn_cancelled(&self, expected_gen: u64) -> bool {
        self.closed.load(Ordering::SeqCst)
            || self.cancelled_gen.load(Ordering::SeqCst) >= expected_gen
    }

    fn take_acp(&self) -> Option<Arc<LiveAcpSession>> {
        self.acp.lock().unwrap().take()
    }

    fn current_acp(&self) -> Option<Arc<LiveAcpSession>> {
        self.acp.lock().unwrap().clone()
    }

    fn set_acp(&self, session: Arc<LiveAcpSession>) {
        let old = self.acp.lock().unwrap().replace(session);
        if let Some(old) = old {
            old.abort_pumps();
        }
    }

    fn signal_native_cancel(&self) {
        if let Some(tx) = self.native_cancel.lock().unwrap().as_ref() {
            let _ = tx.send(true);
        }
    }

    fn record_claude_session(&self, sid: &str) {
        let mut guard = self.claude_child_sessions.lock().unwrap();
        if !guard.iter().any(|existing| existing == sid) {
            guard.push(sid.to_owned());
        }
    }

    fn cleanup_claude_sessions(&self, cwd: &str) {
        let sids: Vec<String> = self
            .claude_child_sessions
            .lock()
            .unwrap()
            .drain(..)
            .collect();
        if sids.is_empty() {
            return;
        }
        let Ok(dirs) = crate::session::reader::project_dirs(cwd) else {
            return;
        };
        for sid in sids {
            for dir in &dirs {
                let _ = std::fs::remove_file(dir.join(format!("{sid}.jsonl")));
                let _ = std::fs::remove_file(dir.join(format!("{sid}.claudinal.json")));
            }
        }
    }
}

struct BrokerInner {
    app: StdMutex<Option<AppHandle>>,
    storage_override: Option<PathBuf>,
    listener_state: AsyncMutex<Option<BrokerEndpoint>>,
    listener_shutdown: StdMutex<Option<watch::Sender<bool>>>,
    tokens: DashMap<String, TokenScope>,
    swarms: DashMap<String, Arc<AsyncMutex<SwarmSession>>>,
    swarm_settings: DashMap<String, CollabRuntimeSettings>,
    live_workers: DashMap<(String, String), Arc<LiveWorkerHandle>>,
    pending_permissions: DashMap<String, (String, String)>,
    board_notify: broadcast::Sender<BoardWakeEvent>,
    event_notify: broadcast::Sender<CollabEvent>,
    /// Serializes worktree merges into the shared main checkout.
    merge_lock: AsyncMutex<()>,
}

/// Managed in-app Swarm Host Broker (cheap to clone via `Arc`).
#[derive(Clone)]
pub struct CollabBroker {
    inner: Arc<BrokerInner>,
}

impl Default for CollabBroker {
    fn default() -> Self {
        Self::new()
    }
}

impl CollabBroker {
    pub fn new() -> Self {
        Self::build(None)
    }

    #[cfg(test)]
    pub fn new_in(storage_root: PathBuf) -> Self {
        Self::build(Some(storage_root))
    }

    fn build(storage_override: Option<PathBuf>) -> Self {
        let (board_notify, _) = broadcast::channel(256);
        let (event_notify, _) = broadcast::channel(512);
        Self {
            inner: Arc::new(BrokerInner {
                app: StdMutex::new(None),
                storage_override,
                listener_state: AsyncMutex::new(None),
                listener_shutdown: StdMutex::new(None),
                tokens: DashMap::new(),
                swarms: DashMap::new(),
                swarm_settings: DashMap::new(),
                live_workers: DashMap::new(),
                pending_permissions: DashMap::new(),
                board_notify,
                event_notify,
                merge_lock: AsyncMutex::new(()),
            }),
        }
    }

    pub fn init(&self, app: AppHandle) {
        *self.inner.app.lock().unwrap() = Some(app);
    }

    #[cfg(test)]
    pub fn subscribe_events(&self) -> broadcast::Receiver<CollabEvent> {
        self.inner.event_notify.subscribe()
    }

    fn emit(&self, event: CollabEvent) {
        let _ = self.inner.event_notify.send(event.clone());
        let app = self.inner.app.lock().unwrap().clone();
        if let Some(app) = app {
            if let Err(err) = app.emit("collab:event", &event) {
                debug!("failed to emit collab:event: {err}");
            }
        }
    }

    fn notify_board(&self, swarm_id: &str, seq: u64, reason: &str) {
        let _ = self.inner.board_notify.send(BoardWakeEvent {
            swarm_id: swarm_id.to_string(),
            seq,
            reason: reason.to_string(),
        });
    }

    // -----------------------------------------------------------------------
    // Storage & Worktree Helpers (respecting `storage_override` in tests)
    // -----------------------------------------------------------------------

    fn storage_root(&self) -> Result<PathBuf> {
        match &self.inner.storage_override {
            Some(root) => Ok(root.clone()),
            None => v2_storage_root(),
        }
    }

    fn swarms_dir(&self) -> Result<PathBuf> {
        Ok(self.storage_root()?.join("swarms"))
    }

    fn worktrees_dir(&self) -> Result<PathBuf> {
        Ok(self.storage_root()?.join("worktrees"))
    }

    fn runs_dir_for_verify(&self, run_id: &str) -> Result<PathBuf> {
        let dir = self.storage_root()?.join("runs").join(run_id);
        std::fs::create_dir_all(&dir)?;
        Ok(dir)
    }

    fn disk_write_swarm(&self, swarm: &mut SwarmSession) -> Result<()> {
        write_swarm_in(&self.swarms_dir()?, swarm)
    }

    fn disk_append_board(&self, swarm_id: &str, message: &BoardMessage) -> Result<()> {
        append_board_jsonl_in(&self.swarms_dir()?, swarm_id, message)
    }

    fn disk_read_swarm(&self, swarm_id: &str) -> Result<SwarmSession> {
        read_swarm_in(&self.swarms_dir()?, swarm_id)
    }

    fn disk_list_swarms(&self, cwd: Option<&str>) -> Result<Vec<SwarmSession>> {
        list_swarms_in(&self.swarms_dir()?, cwd)
    }

    fn disk_delete_swarm(&self, swarm_id: &str) -> Result<bool> {
        delete_swarm_in(&self.swarms_dir()?, swarm_id)
    }

    fn disk_write_spill(&self, swarm_id: &str, name: &str, content: &str) -> Result<PathBuf> {
        write_swarm_spill_in(&self.swarms_dir()?, swarm_id, name, content)
    }

    fn spill_board_message_if_long(&self, swarm_id: &str, seq: u64, text: &str) -> Option<String> {
        if text.chars().count() <= INLINE_BOARD_MSG_MAX_CHARS {
            return None;
        }
        match self.disk_write_spill(swarm_id, &format!("board-{seq}.md"), text) {
            Ok(path) => Some(path.display().to_string()),
            Err(err) => {
                warn!(
                    swarm = %swarm_id,
                    seq,
                    "failed to spill long board message to disk: {err}"
                );
                None
            }
        }
    }

    async fn get_or_load_swarm(&self, swarm_id: &str) -> Result<Arc<AsyncMutex<SwarmSession>>> {
        if let Some(entry) = self.inner.swarms.get(swarm_id) {
            return Ok(entry.value().clone());
        }
        let mut loaded = self.disk_read_swarm(swarm_id)?;
        // Reconcile any persisted in-flight worker status from before an app restart.
        for worker in &mut loaded.workers {
            let key = (swarm_id.to_string(), worker.name.clone());
            if !self.inner.live_workers.contains_key(&key)
                && matches!(
                    worker.status.as_str(),
                    "starting" | "working" | "waiting_permission"
                )
            {
                worker.status = "idle".into();
            }
        }
        loaded
            .pending_permissions
            .retain(|perm| self.inner.pending_permissions.contains_key(&perm.id));
        let arc = Arc::new(AsyncMutex::new(loaded));
        let entry = self
            .inner
            .swarms
            .entry(swarm_id.to_string())
            .or_insert_with(|| arc.clone());
        Ok(entry.value().clone())
    }

    fn effective_settings(
        &self,
        swarm_id: Option<&str>,
        override_settings: Option<CollabRuntimeSettings>,
    ) -> CollabRuntimeSettings {
        if let Some(settings) = override_settings {
            if let Some(id) = swarm_id {
                self.inner
                    .swarm_settings
                    .insert(id.to_string(), settings.clone());
            }
            return settings;
        }
        if let Some(id) = swarm_id {
            if let Some(entry) = self.inner.swarm_settings.get(id) {
                return entry.value().clone();
            }
        }
        CollabRuntimeSettings::default()
    }

    // -----------------------------------------------------------------------
    // Loopback TCP NDJSON IPC Server & Token Minting
    // -----------------------------------------------------------------------

    async fn ensure_tcp_server(&self) -> Result<BrokerEndpoint> {
        let mut guard = self.inner.listener_state.lock().await;
        if let Some(endpoint) = guard.as_ref() {
            return Ok(endpoint.clone());
        }

        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        disable_socket_inheritance(&listener);
        let addr = listener.local_addr()?;
        let endpoint = BrokerEndpoint {
            url: addr.to_string(),
        };

        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
        *self.inner.listener_shutdown.lock().unwrap() = Some(shutdown_tx);

        let broker = self.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    _ = shutdown_rx.changed() => {
                        if *shutdown_rx.borrow() {
                            break;
                        }
                    }
                    accept_res = listener.accept() => {
                        match accept_res {
                            Ok((stream, peer)) => {
                                disable_socket_inheritance(&stream);
                                if !peer.ip().is_loopback() {
                                    continue;
                                }
                                let broker_conn = broker.clone();
                                tokio::spawn(async move {
                                    if let Err(err) = broker_conn.handle_tcp_connection(stream).await {
                                        debug!("collab broker TCP connection ended: {err}");
                                    }
                                });
                            }
                            Err(err) => {
                                error!("collab broker TCP accept failed: {err}");
                                break;
                            }
                        }
                    }
                }
            }
        });

        *guard = Some(endpoint.clone());
        info!("collab host broker listening on {}", endpoint.url);
        Ok(endpoint)
    }

    /// Mint coordinator environment variables for a host Claude session (`spawn_session`).
    pub async fn coordinator_env(
        &self,
        cwd: &str,
        runtime_session_id: Option<String>,
        settings: Option<CollabRuntimeSettings>,
    ) -> Result<HashMap<String, String>> {
        let endpoint = self.ensure_tcp_server().await?;
        let effective = settings.unwrap_or_default();

        let token = Uuid::new_v4().to_string();
        self.inner.tokens.insert(
            token.clone(),
            TokenScope {
                role: "coordinator".into(),
                swarm_id: None,
                worker_name: None,
                cwd: Some(cwd.to_string()),
                runtime_session_id,
                settings: effective.clone(),
            },
        );

        let mut env = HashMap::new();
        env.insert("CLAUDINAL_COLLAB_ENABLED".into(), "1".into());
        env.insert("CLAUDINAL_COLLAB_BROKER_URL".into(), endpoint.url);
        env.insert("CLAUDINAL_COLLAB_BROKER_TOKEN".into(), token);
        env.insert("CLAUDINAL_COLLAB_ROLE".into(), "coordinator".into());
        Ok(env)
    }

    /// Mint a strictly scoped worker token & env for ACP MCP injection (`MaxDepth = 1`).
    pub async fn mint_worker_env(
        &self,
        swarm_id: &str,
        worker_name: &str,
        cwd: &str,
        settings: &CollabRuntimeSettings,
    ) -> Result<HashMap<String, String>> {
        let endpoint = self.ensure_tcp_server().await?;
        let token = Uuid::new_v4().to_string();
        self.inner.tokens.insert(
            token.clone(),
            TokenScope {
                role: "worker".into(),
                swarm_id: Some(swarm_id.to_string()),
                worker_name: Some(worker_name.to_string()),
                cwd: Some(cwd.to_string()),
                runtime_session_id: None,
                settings: settings.clone(),
            },
        );

        let mut env = HashMap::new();
        env.insert("CLAUDINAL_COLLAB_ENABLED".into(), "1".into());
        env.insert("CLAUDINAL_COLLAB_BROKER_URL".into(), endpoint.url);
        env.insert("CLAUDINAL_COLLAB_BROKER_TOKEN".into(), token);
        env.insert("CLAUDINAL_COLLAB_ROLE".into(), "worker".into());
        env.insert("CLAUDINAL_COLLAB_SWARM_ID".into(), swarm_id.to_string());
        env.insert(
            "CLAUDINAL_COLLAB_WORKER_NAME".into(),
            worker_name.to_string(),
        );
        Ok(env)
    }

    async fn handle_tcp_connection(&self, stream: TcpStream) -> Result<()> {
        let (read_half, mut write_half) = stream.into_split();
        let mut reader = BufReader::new(read_half);

        loop {
            let Some(line) = read_bounded_ndjson_line(&mut reader, MAX_BROKER_FRAME_BYTES).await?
            else {
                break;
            };
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let response = match serde_json::from_str::<Value>(trimmed) {
                Ok(frame) => self.dispatch_broker_frame(frame).await,
                Err(err) => json!({
                    "ok": false,
                    "error": format!("invalid broker JSON frame: {err}")
                }),
            };
            let mut bytes = serde_json::to_vec(&response)?;
            bytes.push(b'\n');
            write_half.write_all(&bytes).await?;
            write_half.flush().await?;
        }
        Ok(())
    }

    fn dispatch_broker_frame<'a>(
        &'a self,
        frame: Value,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let token = frame
                .get("token")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let Some(scope_ref) = self.inner.tokens.get(token) else {
                return json!({
                    "ok": false,
                    "error": "unauthorized: invalid or expired broker token"
                });
            };
            let scope = scope_ref.value().clone();
            drop(scope_ref);

            let action = frame
                .get("action")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let arguments = frame.get("arguments").cloned().unwrap_or_else(|| json!({}));

            // Protocol-level MaxDepth = 1 enforcement: workers can ONLY inspect status/board and post!
            if scope.role == "worker"
                && !matches!(
                    action,
                    "swarm_status" | "swarm_board_read" | "swarm_board_post"
                )
            {
                return json!({
                    "ok": false,
                    "error": format!(
                        "forbidden: worker token cannot call '{action}' (MaxDepth=1 restricts workers to swarm_status, swarm_board_read, swarm_board_post)"
                    )
                });
            }

            match self.execute_broker_action(&scope, action, arguments).await {
                Ok(result) => json!({ "ok": true, "result": result }),
                Err(err) => json!({ "ok": false, "error": err.to_string() }),
            }
        })
    }

    pub(super) async fn execute_broker_action(
        &self,
        scope: &TokenScope,
        action: &str,
        mut arguments: Value,
    ) -> Result<Value> {
        match action {
            "swarm_status" => {
                if scope.role == "worker" {
                    let swarm_id = scope
                        .swarm_id
                        .as_deref()
                        .ok_or_else(|| Error::Other("worker token missing swarm_id".into()))?;
                    let swarm = self.read_swarm(swarm_id).await?;
                    return Ok(json!({
                        "role": "worker",
                        "swarmId": swarm.id,
                        "workerName": scope.worker_name,
                        "title": swarm.title,
                        "goal": swarm.goal,
                        "status": swarm.status,
                        "lastSeq": swarm.last_seq,
                        "workers": summarize_workers(&swarm.workers),
                        "pendingPermissionsCount": swarm.pending_permissions.len()
                    }));
                }

                let cwd = arguments
                    .get("cwd")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .or_else(|| scope.cwd.clone());
                let swarm_id = arguments
                    .get("swarmId")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());

                let overrides: Vec<ProviderPathOverride> = scope
                    .settings
                    .provider_paths
                    .iter()
                    .map(|(provider, path)| ProviderPathOverride {
                        provider: provider.clone(),
                        path: path.clone(),
                    })
                    .collect();
                let custom = scope.settings.custom_acp_providers.clone();
                let providers = detect_providers_with_custom(Some(overrides), Some(custom)).await?;

                let swarms = if let Some(id) = swarm_id {
                    match self.read_swarm(id).await {
                        Ok(sw) => vec![summarize_swarm(&sw)],
                        Err(_) => vec![],
                    }
                } else {
                    self.list_swarms(cwd.as_deref())
                        .await?
                        .into_iter()
                        .take(10)
                        .map(|sw| summarize_swarm(&sw))
                        .collect()
                };

                let runtime_session = scope.runtime_session_id.as_deref().map(|rid| {
                    resolve_runtime_session_id(rid)
                        .ok()
                        .flatten()
                        .unwrap_or_else(|| rid.to_string())
                });

                Ok(json!({
                    "enabled": true,
                    "role": "coordinator",
                    "cwd": cwd,
                    "runtimeSessionId": runtime_session,
                    "settings": scope.settings.coordinator_status(),
                    "workflowHint": build_workflow_hint(&scope.settings),
                    "providers": providers,
                    "swarms": swarms
                }))
            }
            "swarm_create" => {
                if arguments
                    .get("cwd")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .is_none()
                {
                    let cwd = scope
                        .cwd
                        .clone()
                        .ok_or_else(|| Error::Other("cwd is required".into()))?;
                    arguments["cwd"] = json!(cwd);
                }
                let mut req: CollabCreateSwarmRequest = serde_json::from_value(arguments)?;
                if req.claude_session_id.is_none() {
                    req.claude_session_id = scope.runtime_session_id.as_deref().map(|rid| {
                        resolve_runtime_session_id(rid)
                            .ok()
                            .flatten()
                            .unwrap_or_else(|| rid.to_string())
                    });
                }
                req.settings = Some(scope.settings.clone());
                let swarm = self.create_swarm(req).await?;
                Ok(serde_json::to_value(swarm)?)
            }
            "swarm_add_worker" => {
                let req: CollabAddWorkerRequest = serde_json::from_value(arguments)?;
                let swarm = self.add_worker(req, Some(scope.settings.clone())).await?;
                Ok(summarize_swarm(&swarm))
            }
            "swarm_send" => {
                let req: CollabSendWorkerRequest = serde_json::from_value(arguments)?;
                let swarm = self
                    .send_to_worker(req, Some(scope.settings.clone()))
                    .await?;
                Ok(summarize_swarm(&swarm))
            }
            "swarm_board_post" => {
                let mut req: CollabPostBoardRequest = serde_json::from_value(arguments)?;
                if scope.role == "worker" {
                    let expected_swarm = scope
                        .swarm_id
                        .as_deref()
                        .ok_or_else(|| Error::Other("worker token missing swarm_id".into()))?;
                    if req.swarm_id.trim().is_empty() {
                        req.swarm_id = expected_swarm.to_string();
                    } else if req.swarm_id != expected_swarm {
                        return Err(Error::Other(
                            "forbidden: worker cannot post to another swarm's board".into(),
                        ));
                    }
                    let worker_name = scope
                        .worker_name
                        .clone()
                        .ok_or_else(|| Error::Other("worker token missing worker_name".into()))?;
                    req.author = Some(worker_name);
                } else if req
                    .author
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .is_none()
                {
                    req.author = Some("coordinator".into());
                }
                let msg = if scope.role == "worker" {
                    let msg = self
                        .publish_board_message(req, scope.settings.clone(), true)
                        .await?;
                    if msg
                        .tags
                        .iter()
                        .any(|tag| matches!(tag.as_str(), "RESULT" | "QUESTION"))
                    {
                        if let Some(handle) = self
                            .inner
                            .live_workers
                            .get(&(msg.swarm_id.clone(), msg.author.clone()))
                        {
                            *handle.posted_report.lock().unwrap() =
                                Some(truncate_chars(&msg.text, MAX_SUMMARY_CHARS));
                        }
                    }
                    msg
                } else {
                    self.post_board(req, Some(scope.settings.clone())).await?
                };
                Ok(serde_json::to_value(msg)?)
            }
            "swarm_board_read" => {
                let swarm_id = if scope.role == "worker" {
                    let expected = scope
                        .swarm_id
                        .as_deref()
                        .ok_or_else(|| Error::Other("worker token missing swarm_id".into()))?;
                    if let Some(requested) = arguments
                        .get("swarmId")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        if requested != expected {
                            return Err(Error::Other(
                                "forbidden: worker cannot read another swarm's board".into(),
                            ));
                        }
                    }
                    expected.to_string()
                } else {
                    arguments
                        .get("swarmId")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| Error::Other("swarmId is required".into()))?
                        .to_string()
                };
                let since_seq = arguments
                    .get("sinceSeq")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let limit = arguments
                    .get("limit")
                    .and_then(Value::as_u64)
                    .unwrap_or(50)
                    .clamp(1, 200) as usize;
                let requested_seqs = arguments
                    .get("seqs")
                    .map(|seqs| serde_json::from_value::<HashSet<u64>>(seqs.clone()))
                    .transpose()?;
                let swarm = self.read_swarm(&swarm_id).await?;
                let messages: Vec<BoardMessage> = if let Some(wanted) = requested_seqs {
                    swarm
                        .board
                        .iter()
                        .filter(|m| wanted.contains(&m.seq))
                        .cloned()
                        .collect()
                } else {
                    swarm
                        .board
                        .iter()
                        .filter(|m| m.seq > since_seq)
                        .take(limit)
                        .cloned()
                        .collect()
                };
                Ok(json!({
                    "swarmId": swarm.id,
                    "lastSeq": swarm.last_seq,
                    "messages": messages,
                    "workersSummary": summarize_workers(&swarm.workers),
                    "pendingPermissions": swarm.pending_permissions
                }))
            }
            "swarm_wait" => {
                let swarm_id = arguments
                    .get("swarmId")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| Error::Other("swarmId is required".into()))?;
                let since_seq = arguments.get("sinceSeq").and_then(Value::as_u64);
                let wait_for_idle = arguments
                    .get("waitForIdle")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let timeout_secs = arguments
                    .get("timeoutSecs")
                    .and_then(Value::as_u64)
                    .unwrap_or(30);
                self.wait_for_board(swarm_id, since_seq, wait_for_idle, timeout_secs)
                    .await
            }
            "swarm_control_worker" => {
                let swarm_id = arguments
                    .get("swarmId")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| Error::Other("swarmId is required".into()))?;
                let worker_name = arguments
                    .get("workerName")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| Error::Other("workerName is required".into()))?;
                let ctrl_action = arguments
                    .get("action")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("");
                let swarm = match ctrl_action {
                    "cancel" => self.cancel_worker(swarm_id, worker_name).await?,
                    "close" => {
                        let cleanup = arguments
                            .get("cleanupWorktree")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        self.close_worker(swarm_id, worker_name, cleanup).await?
                    }
                    "set_config" => {
                        let config_id = arguments
                            .get("configId")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .ok_or_else(|| {
                                Error::Other("configId is required for set_config".into())
                            })?;
                        let value =
                            arguments
                                .get("value")
                                .and_then(Value::as_str)
                                .ok_or_else(|| {
                                    Error::Other("value is required for set_config".into())
                                })?;
                        self.set_worker_config(
                            swarm_id,
                            worker_name,
                            config_id,
                            value,
                            Some(scope.settings.clone()),
                        )
                        .await?
                    }
                    other => {
                        return Err(Error::Other(format!(
                            "invalid swarm_control_worker action: '{other}'; expected cancel, close, or set_config"
                        )));
                    }
                };
                Ok(summarize_swarm(&swarm))
            }
            "swarm_merge" => {
                let req: CollabMergeWorkerRequest = serde_json::from_value(arguments)?;
                self.merge_worker(req, scope).await
            }
            "swarm_verify" => {
                if !scope.settings.session_has_full_access() {
                    return Err(Error::Other(
                        "当前协同权限下，请用主会话的命令工具运行检查，或由用户在检查面板执行"
                            .into(),
                    ));
                }
                let req: CollabVerifySwarmRequest = serde_json::from_value(arguments)?;
                let swarm = self.verify_swarm(req).await?;
                Ok(summarize_swarm(&swarm))
            }
            other => Err(Error::Other(format!("unknown broker action: {other}"))),
        }
    }

    // -----------------------------------------------------------------------
    // Core Swarm Operations (used by BOTH Tauri commands and MCP TCP broker)
    // -----------------------------------------------------------------------

    pub async fn list_swarms(&self, cwd: Option<&str>) -> Result<Vec<SwarmSession>> {
        let mut by_id: HashMap<String, SwarmSession> = HashMap::new();
        for mut swarm in self.disk_list_swarms(cwd)? {
            for worker in &mut swarm.workers {
                let key = (swarm.id.clone(), worker.name.clone());
                if !self.inner.live_workers.contains_key(&key)
                    && matches!(
                        worker.status.as_str(),
                        "starting" | "working" | "waiting_permission"
                    )
                {
                    worker.status = "idle".into();
                }
            }
            swarm
                .pending_permissions
                .retain(|p| self.inner.pending_permissions.contains_key(&p.id));
            by_id.insert(swarm.id.clone(), swarm);
        }

        let target_cwd = cwd.map(normalize_cwd_for_match);
        let mem_arcs: Vec<Arc<AsyncMutex<SwarmSession>>> = self
            .inner
            .swarms
            .iter()
            .map(|entry| entry.value().clone())
            .collect();
        for arc in mem_arcs {
            let guard = arc.lock().await;
            if let Some(target) = target_cwd.as_deref() {
                if normalize_cwd_for_match(&guard.cwd) != target {
                    continue;
                }
            }
            by_id.insert(guard.id.clone(), guard.clone());
        }

        let mut out: Vec<SwarmSession> = by_id.into_values().collect();
        out.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| b.created_at.cmp(&a.created_at))
                .then_with(|| a.id.cmp(&b.id))
        });
        Ok(out)
    }

    pub async fn read_swarm(&self, swarm_id: &str) -> Result<SwarmSession> {
        let arc = self.get_or_load_swarm(swarm_id).await?;
        let guard = arc.lock().await;
        Ok(guard.clone())
    }

    pub async fn create_swarm(&self, req: CollabCreateSwarmRequest) -> Result<SwarmSession> {
        if !Path::new(&req.cwd).is_dir() {
            return Err(Error::Other(format!("cwd not a directory: {}", req.cwd)));
        }
        let raw_title = req.title.trim();
        let raw_goal = req.goal.trim();
        if raw_title.is_empty() && raw_goal.is_empty() {
            return Err(Error::Other("swarm title or goal is required".into()));
        }
        let title = if raw_title.is_empty() {
            raw_goal.chars().take(60).collect::<String>()
        } else {
            raw_title.to_string()
        };
        let goal = if raw_goal.is_empty() {
            title.clone()
        } else {
            raw_goal.to_string()
        };

        let settings = self.effective_settings(None, req.settings);

        let max_workers = req
            .max_workers
            .unwrap_or(settings.max_workers)
            .clamp(1, HARD_MAX_WORKERS);
        let max_challenge_rounds = req
            .max_challenge_rounds
            .unwrap_or(settings.max_challenge_rounds)
            .clamp(1, 5);
        let mode = req
            .mode
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("swarm")
            .to_string();
        let claude_session_id = req.claude_session_id.map(|sid| {
            resolve_runtime_session_id(&sid)
                .ok()
                .flatten()
                .unwrap_or(sid)
        });

        let now = now_rfc3339();
        let swarm_id = format!("swarm-{}", &Uuid::new_v4().simple().to_string()[..12]);
        let mut swarm = SwarmSession {
            id: swarm_id.clone(),
            title,
            goal,
            cwd: req.cwd,
            claude_session_id,
            mode,
            status: "active".into(),
            max_workers,
            max_challenge_rounds,
            created_at: now.clone(),
            updated_at: now,
            last_seq: 0,
            workers: Vec::new(),
            board: Vec::new(),
            verifications: Vec::new(),
            pending_permissions: Vec::new(),
        };

        self.disk_write_swarm(&mut swarm)?;
        self.inner.swarm_settings.insert(swarm_id.clone(), settings);
        self.inner
            .swarms
            .insert(swarm_id.clone(), Arc::new(AsyncMutex::new(swarm.clone())));

        self.emit(CollabEvent::SwarmUpdated {
            swarm_id: swarm_id.clone(),
            swarm: swarm.clone(),
        });
        self.notify_board(&swarm_id, 0, "swarm");
        Ok(swarm)
    }

    pub async fn add_worker(
        &self,
        req: CollabAddWorkerRequest,
        settings_override: Option<CollabRuntimeSettings>,
    ) -> Result<SwarmSession> {
        let worker_name = normalize_worker_name(&req.name)?;
        let brief = req.brief.trim().to_string();
        if brief.is_empty() {
            return Err(Error::Other("worker brief is required".into()));
        }
        let role = if req.role.trim().is_empty() {
            worker_name.clone()
        } else {
            req.role.trim().to_string()
        };
        let provider_id = req.provider.trim().to_string();
        if provider_id.is_empty() {
            return Err(Error::Other("worker provider is required".into()));
        }
        if provider_id.eq_ignore_ascii_case("gemini") {
            return Err(Error::Other(
                "Gemini CLI 个人 OAuth 模式已弃用，请改用内置 Antigravity (ACP) 或在设置中添加自定义 ACP（gemini --acp，需 API Key / Vertex）".into(),
            ));
        }

        let context_mode = normalize_context_mode(req.context_mode.as_deref())?;
        let fork_from_worker = req
            .fork_from_worker
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(normalize_worker_name)
            .transpose()?;
        if fork_from_worker.is_some() && context_mode != "fork" {
            return Err(Error::Other(
                "forkFromWorker requires contextMode=fork".into(),
            ));
        }
        let context_note = req
            .context_note
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let evidence_refs = clean_evidence_refs(req.evidence_refs);
        let context_seqs = clean_context_seqs(req.context_seqs);

        let settings = self.effective_settings(Some(&req.swarm_id), settings_override);
        settings.require_enabled_provider(&provider_id)?;
        let swarm_arc = self.get_or_load_swarm(&req.swarm_id).await?;

        // Pre-validate swarm capacity, duplicate name, fork source, and fetch swarm cwd before expensive I/O.
        let (swarm_cwd, max_workers) = {
            let guard = swarm_arc.lock().await;
            if guard.workers.iter().any(|w| w.name == worker_name) {
                return Err(Error::Other(format!(
                    "worker '{worker_name}' already exists in swarm {}",
                    req.swarm_id
                )));
            }
            if let Some(src_name) = fork_from_worker.as_deref() {
                if !guard.workers.iter().any(|w| w.name == src_name) {
                    return Err(Error::Other(format!(
                        "forkFromWorker '{src_name}' not found in swarm {}",
                        req.swarm_id
                    )));
                }
            }
            let cap = guard.max_workers.clamp(1, HARD_MAX_WORKERS) as usize;
            if guard.workers.len() >= cap {
                return Err(Error::Other(format!(
                    "swarm {} reached max workers limit ({cap})",
                    req.swarm_id
                )));
            }
            (guard.cwd.clone(), cap)
        };

        // Resolve provider binary & protocol.
        let mut overrides = provider_path_overrides_from_env();
        for (k, v) in &settings.provider_paths {
            if !v.trim().is_empty() {
                overrides.insert(k.clone(), PathBuf::from(v));
            }
        }
        let launch =
            resolve_provider_launch(&provider_id, &overrides, &settings.custom_acp_providers)
                .await?;

        let workspace_mode = req
            .workspace_mode
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&settings.default_workspace_mode)
            .to_string();
        if workspace_mode != "inherit" && workspace_mode != "worktree" {
            return Err(Error::Other(format!(
                "invalid workspaceMode '{workspace_mode}'; expected inherit or worktree"
            )));
        }

        let worker_policy = resolve_worker_policy(
            &settings,
            req.write_allowed,
            req.permission_policy.as_deref(),
        );
        let mode = req.mode.as_deref().map(str::trim).filter(|v| !v.is_empty());
        if mode.is_some_and(|m| !permits_mode(&worker_policy, m)) {
            return Err(Error::Other("助手模式超出当前授权".into()));
        }
        let write_allowed = worker_policy.write_allowed;
        let permission_policy = worker_policy.permission_policy;
        let assigned_policy = if req.write_allowed == Some(false) {
            "read_only"
        } else {
            req.permission_policy
                .as_deref()
                .unwrap_or("follow_session")
                .trim()
        };
        let clear_on_new_task = req.clear_on_new_task.unwrap_or(false);

        let raw_allowed_paths = req
            .allowed_paths
            .unwrap_or_else(|| settings.default_allowed_paths.clone());

        // Create optional isolated Git worktree off the async executor thread.
        let created_worktree: Option<WorkerWorktree> = if workspace_mode == "worktree" {
            let wt_root = self.worktrees_dir()?;
            let repo_cwd = PathBuf::from(&swarm_cwd);
            let sw_id = req.swarm_id.clone();
            let w_name = worker_name.clone();
            let wt = tokio::task::spawn_blocking(move || {
                create_worker_worktree_in(&wt_root, &repo_cwd, &sw_id, &w_name)
            })
            .await
            .map_err(|err| Error::Other(format!("worktree task failed: {err}")))??;
            Some(wt)
        } else {
            None
        };

        let worker_cwd = created_worktree
            .as_ref()
            .map(|wt| wt.path.display().to_string())
            .unwrap_or_else(|| swarm_cwd.clone());
        let worktree_branch = created_worktree.as_ref().map(|wt| wt.branch.clone());
        let abort_add = |reason: Error| {
            let Some(wt) = &created_worktree else {
                return reason;
            };
            let removed = self.worktrees_dir().and_then(|root| {
                remove_worker_worktree_in(
                    &root,
                    &wt.repo_root,
                    &wt.path,
                    Some(&wt.branch),
                    WorktreeRemoval::Merged,
                )
            });
            match removed {
                Ok(true) => reason,
                Ok(false) => Error::Other(format!("{reason}；已保留工作树 {}", wt.path.display())),
                Err(err) => Error::Other(format!(
                    "{reason}；清理工作树 {} 失败：{err}",
                    wt.path.display()
                )),
            }
        };

        let allowed_paths = if raw_allowed_paths.is_empty() {
            if write_allowed {
                vec![".".to_string()]
            } else {
                Vec::new()
            }
        } else {
            normalize_allowed_paths(&worker_cwd, &raw_allowed_paths).map_err(&abort_add)?
        };

        let now = now_rfc3339();
        let worker = SwarmWorker {
            id: Uuid::new_v4().to_string(),
            name: worker_name.clone(),
            role,
            provider: provider_id,
            protocol: launch.protocol.clone(),
            model: req
                .model
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            thought_level: req
                .thought_level
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            mode: mode.map(str::to_string),
            workspace_mode,
            cwd: worker_cwd.clone(),
            worktree_branch: worktree_branch.clone(),
            write_allowed,
            allowed_paths,
            permission_policy,
            assigned_permission_policy: Some(assigned_policy.to_owned()),
            full_access: worker_policy.full_access,
            permission_caveat: launch.permission_caveat.clone(),
            clear_on_new_task,
            context_mode: Some(context_mode.clone()),
            forked_from: fork_from_worker.clone(),
            forked: None,
            context_note,
            evidence_refs,
            context_seqs,
            status: "starting".into(),
            external_session_id: None,
            config_options: Vec::new(),
            entries: Vec::new(),
            turn_start_seq: 0,
            changed_files: Vec::new(),
            change_notice: None,
            challenge_round: 0,
            usage: None,
            last_summary: None,
            created_at: now.clone(),
            updated_at: now,
        };

        let (snapshot, board_msg, handle, turn) = {
            let mut guard = swarm_arc.lock().await;
            if guard.workers.iter().any(|w| w.name == worker_name) {
                return Err(abort_add(Error::Other(format!(
                    "worker '{worker_name}' already exists in swarm {}",
                    req.swarm_id
                ))));
            }
            if guard.workers.len() >= max_workers {
                return Err(abort_add(Error::Other(format!(
                    "swarm {} reached max workers limit ({max_workers})",
                    req.swarm_id
                ))));
            }
            if let Some(src_name) = fork_from_worker.as_deref() {
                if !guard.workers.iter().any(|w| w.name == src_name) {
                    return Err(abort_add(Error::Other(format!(
                        "forkFromWorker '{src_name}' not found in swarm {}",
                        req.swarm_id
                    ))));
                }
            }

            let fork_source_session = if context_mode == "fork" {
                if let Some(src_name) = fork_from_worker.as_deref() {
                    guard
                        .workers
                        .iter()
                        .find(|w| w.name == src_name)
                        .and_then(|src| {
                            let sid = src.external_session_id.clone().or_else(|| {
                                self.inner
                                    .live_workers
                                    .get(&(req.swarm_id.clone(), src_name.to_string()))
                                    .and_then(|h| h.external_session_id.lock().unwrap().clone())
                            });
                            sid.filter(|s| !s.trim().is_empty())
                                .map(|s| (src.provider.clone(), s))
                        })
                } else {
                    guard
                        .claude_session_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(|s| ("claude".to_string(), s.to_string()))
                }
            } else {
                None
            };

            guard.workers.push(worker.clone());
            guard.last_seq += 1;
            let text = if brief.starts_with(&format!("@{worker_name}")) {
                brief.clone()
            } else {
                format!("@{worker_name} {brief}")
            };
            let spill_path = self.spill_board_message_if_long(&req.swarm_id, guard.last_seq, &text);
            let msg = BoardMessage {
                seq: guard.last_seq,
                id: Uuid::new_v4().to_string(),
                swarm_id: req.swarm_id.clone(),
                author: "coordinator".into(),
                author_provider: Some("claude".into()),
                mentions: vec![worker_name.clone()],
                tags: Vec::new(),
                text,
                reply_to_seq: None,
                spill_path,
                created_at: now_rfc3339(),
            };
            guard.board.push(msg.clone());
            self.disk_append_board(&req.swarm_id, &msg)?;
            self.disk_write_swarm(&mut guard)?;
            let handle = Arc::new(LiveWorkerHandle::new(
                launch,
                msg.seq,
                None,
                Some(msg.seq),
                fork_source_session,
            ));
            let turn = handle.queue_turn();
            self.inner
                .live_workers
                .insert((req.swarm_id.clone(), worker_name.clone()), handle.clone());
            (guard.clone(), msg, handle, turn)
        };

        self.emit(CollabEvent::SwarmUpdated {
            swarm_id: req.swarm_id.clone(),
            swarm: snapshot.clone(),
        });
        self.emit(CollabEvent::BoardMessage {
            swarm_id: req.swarm_id.clone(),
            message: board_msg.clone(),
        });
        self.notify_board(&req.swarm_id, board_msg.seq, "board");

        // Spawn the initial worker turn.
        let broker = self.clone();
        let sw_id = req.swarm_id.clone();
        let w_name = worker_name.clone();
        tokio::spawn(async move {
            broker
                .execute_worker_turn(sw_id, w_name, handle, brief, true, turn, settings)
                .await;
        });

        Ok(snapshot)
    }

    pub async fn send_to_worker(
        &self,
        req: CollabSendWorkerRequest,
        settings: Option<CollabRuntimeSettings>,
    ) -> Result<SwarmSession> {
        let worker_name = normalize_worker_name(&req.worker_name)?;
        let message = req.message.trim().to_string();
        if message.is_empty() {
            return Err(Error::Other("message is required".into()));
        }
        let context_note = req
            .context_note
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let evidence_refs = clean_evidence_refs(req.evidence_refs);
        let context_seqs = clean_context_seqs(req.context_seqs);

        let swarm_arc = self.get_or_load_swarm(&req.swarm_id).await?;
        let is_challenge = req.challenge.unwrap_or(false)
            || parse_board_tags(&message)
                .iter()
                .any(|tag| tag == "CHALLENGE");

        let settings = self.effective_settings(Some(&req.swarm_id), settings);
        let (provider, ext_sid, last_seq) = {
            let guard = swarm_arc.lock().await;
            let worker = guard
                .workers
                .iter()
                .find(|w| w.name == worker_name)
                .ok_or_else(|| {
                    Error::Other(format!(
                        "worker '{worker_name}' not found in swarm {}",
                        req.swarm_id
                    ))
                })?;
            if worker.status == "closed" {
                return Err(Error::Other(format!("worker '{worker_name}' is closed")));
            }
            (
                worker.provider.clone(),
                worker.external_session_id.clone(),
                guard.last_seq,
            )
        };
        let handle = self
            .ensure_live_worker_handle(
                &req.swarm_id,
                &worker_name,
                &provider,
                last_seq,
                ext_sid,
                &settings,
            )
            .await?;

        let (snapshot, board_msg, turn) = {
            let mut guard = swarm_arc.lock().await;
            let max_rounds = guard.max_challenge_rounds;
            let worker = guard
                .workers
                .iter_mut()
                .find(|w| w.name == worker_name)
                .ok_or_else(|| {
                    Error::Other(format!(
                        "worker '{worker_name}' not found in swarm {}",
                        req.swarm_id
                    ))
                })?;
            if worker.status == "closed" {
                return Err(Error::Other(format!(
                    "worker '{worker_name}' is closed and cannot accept new messages"
                )));
            }
            if is_challenge {
                if worker.challenge_round >= max_rounds {
                    return Err(Error::Other(format!(
                        "worker '{worker_name}' 已达到最大质询轮次上限（{}/{max_rounds}），触发熔断保护",
                        worker.challenge_round
                    )));
                }
                worker.challenge_round += 1;
            }
            worker.updated_at = now_rfc3339();
            if !matches!(worker.status.as_str(), "working" | "waiting_permission") {
                worker.status = "starting".into();
            }

            guard.last_seq += 1;
            let stripped_body = message
                .strip_prefix(&format!("@{worker_name}"))
                .map(str::trim_start)
                .filter(|rest| !rest.is_empty());
            let mut text = if stripped_body.is_some() {
                message.clone()
            } else {
                format!("@{worker_name} {message}")
            };
            if req.challenge == Some(true)
                && !parse_board_tags(&text).iter().any(|t| t == "CHALLENGE")
            {
                let body = stripped_body.unwrap_or(&message);
                text = format!("@{worker_name} [CHALLENGE] {body}");
            }
            let tags = if is_challenge {
                vec!["CHALLENGE".to_string()]
            } else {
                parse_board_tags(&text)
            };
            let spill_path = self.spill_board_message_if_long(&req.swarm_id, guard.last_seq, &text);
            let msg = BoardMessage {
                seq: guard.last_seq,
                id: Uuid::new_v4().to_string(),
                swarm_id: req.swarm_id.clone(),
                author: "coordinator".into(),
                author_provider: Some("claude".into()),
                mentions: vec![worker_name.clone()],
                tags,
                text,
                reply_to_seq: None,
                spill_path,
                created_at: now_rfc3339(),
            };
            guard.board.push(msg.clone());
            self.disk_append_board(&req.swarm_id, &msg)?;
            self.disk_write_swarm(&mut guard)?;
            let mut turn = handle.queue_turn();
            if context_note.is_some() || !evidence_refs.is_empty() || !context_seqs.is_empty() {
                turn.handoff = Some(QueuedHandoff {
                    dispatch_seq: msg.seq,
                    note: context_note,
                    evidence_refs,
                    context_seqs,
                });
            }
            (guard.clone(), msg, turn)
        };

        self.emit(CollabEvent::BoardMessage {
            swarm_id: req.swarm_id.clone(),
            message: board_msg.clone(),
        });
        self.emit(CollabEvent::SwarmUpdated {
            swarm_id: req.swarm_id.clone(),
            swarm: snapshot.clone(),
        });
        self.notify_board(&req.swarm_id, board_msg.seq, "board");

        handle.peer_wake_count.store(0, Ordering::SeqCst);
        handle
            .last_seen_board_seq
            .fetch_max(board_msg.seq, Ordering::SeqCst);

        let broker = self.clone();
        let sw_id = req.swarm_id.clone();
        let w_name = worker_name.clone();
        tokio::spawn(async move {
            broker
                .execute_worker_turn(sw_id, w_name, handle, message, false, turn, settings)
                .await;
        });

        Ok(snapshot)
    }

    pub async fn post_board(
        &self,
        req: CollabPostBoardRequest,
        settings: Option<CollabRuntimeSettings>,
    ) -> Result<BoardMessage> {
        let settings = self.effective_settings(Some(&req.swarm_id), settings);
        self.publish_board_message(req, settings, false).await
    }

    async fn publish_board_message(
        &self,
        req: CollabPostBoardRequest,
        settings: CollabRuntimeSettings,
        peer: bool,
    ) -> Result<BoardMessage> {
        let text = req.text.trim().to_string();
        if text.is_empty() {
            return Err(Error::Other("board message text cannot be empty".into()));
        }
        let author = req
            .author
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("user")
            .to_string();

        let mentions = parse_board_mentions(&text);
        let tags = parse_board_tags(&text);
        let wake_mentions = req.wake_mentions.unwrap_or(true);

        let swarm_arc = self.get_or_load_swarm(&req.swarm_id).await?;
        let (msg, wake_targets, max_challenge_rounds) = {
            let mut guard = swarm_arc.lock().await;
            let author_provider = if author == "coordinator" {
                Some("claude".to_string())
            } else {
                guard
                    .workers
                    .iter()
                    .find(|w| w.name == author)
                    .map(|w| w.provider.clone())
            };

            guard.last_seq += 1;
            let spill_path = self.spill_board_message_if_long(&req.swarm_id, guard.last_seq, &text);
            let msg = BoardMessage {
                seq: guard.last_seq,
                id: Uuid::new_v4().to_string(),
                swarm_id: req.swarm_id.clone(),
                author: author.clone(),
                author_provider,
                mentions: mentions.clone(),
                tags: tags.clone(),
                text: text.clone(),
                reply_to_seq: req.reply_to_seq,
                spill_path,
                created_at: now_rfc3339(),
            };
            guard.board.push(msg.clone());
            self.disk_append_board(&req.swarm_id, &msg)?;
            self.disk_write_swarm(&mut guard)?;

            let targets: Vec<(String, String, Option<String>)> =
                if wake_mentions && (!mentions.is_empty() || msg.reply_to_seq.is_some()) {
                    let wake_all = mentions.iter().any(|m| m == "all");
                    let reply_author = msg
                        .reply_to_seq
                        .and_then(|seq| guard.board.iter().find(|m| m.seq == seq))
                        .map(|m| m.author.as_str());
                    guard
                        .workers
                        .iter()
                        .filter(|w| {
                            w.name != author
                                && !matches!(
                                    w.status.as_str(),
                                    "closed" | "auth_required" | "waiting_permission"
                                )
                                && (wake_all
                                    || mentions.iter().any(|m| m == &w.name)
                                    || reply_author == Some(w.name.as_str()))
                        })
                        .map(|w| {
                            (
                                w.name.clone(),
                                w.provider.clone(),
                                w.external_session_id.clone(),
                            )
                        })
                        .collect()
                } else {
                    Vec::new()
                };

            (msg, targets, guard.max_challenge_rounds)
        };

        self.emit(CollabEvent::BoardMessage {
            swarm_id: req.swarm_id.clone(),
            message: msg.clone(),
        });

        if !wake_targets.is_empty() {
            let is_peer_post = peer || !matches!(author.as_str(), "coordinator" | "user" | "human");

            for (target_name, target_provider, target_ext_sid) in wake_targets {
                let handle = match self
                    .ensure_live_worker_handle(
                        &req.swarm_id,
                        &target_name,
                        &target_provider,
                        msg.seq.saturating_sub(1),
                        target_ext_sid,
                        &settings,
                    )
                    .await
                {
                    Ok(h) => h,
                    Err(err) => {
                        warn!("failed to prepare wake handle for @{target_name}: {err}");
                        continue;
                    }
                };

                // Atomically verify the worker is idle/cancelled, check peer_wake_count budget,
                // build the unread prompt, and transition status -> "starting" BEFORE spawning so
                // an immediate `wait_for_board(wait_for_idle = true)` never returns prematurely!
                let (woken_worker, unread_prompt, turn) = {
                    let mut guard = swarm_arc.lock().await;
                    let Some(index) = guard.workers.iter().position(|w| {
                        w.name == target_name && matches!(w.status.as_str(), "idle" | "cancelled")
                    }) else {
                        continue;
                    };
                    if is_peer_post
                        && handle.peer_wake_count.load(Ordering::SeqCst) >= max_challenge_rounds
                    {
                        info!(
                            swarm = %req.swarm_id,
                            worker = %target_name,
                            rounds = handle.peer_wake_count.load(Ordering::SeqCst),
                            "skipping peer @mention wake: reached max_challenge_rounds circuit breaker"
                        );
                        continue;
                    }
                    if is_peer_post {
                        handle.peer_wake_count.fetch_add(1, Ordering::SeqCst);
                    } else {
                        handle.peer_wake_count.store(0, Ordering::SeqCst);
                    }
                    let last_seen = handle
                        .last_seen_board_seq
                        .fetch_max(msg.seq, Ordering::SeqCst);
                    let unread_prompt = format_unread_board_prompt(
                        &guard.board,
                        &guard.workers[index],
                        last_seen,
                        msg.seq,
                    );
                    let worker = &mut guard.workers[index];
                    worker.status = "starting".into();
                    worker.updated_at = now_rfc3339();
                    let w_clone = worker.clone();
                    let _ = self.disk_write_swarm(&mut guard);
                    (w_clone, unread_prompt, handle.queue_turn())
                };

                self.emit(CollabEvent::WorkerUpdated {
                    swarm_id: req.swarm_id.clone(),
                    worker: woken_worker,
                });

                let broker = self.clone();
                let sw_id = req.swarm_id.clone();
                let settings_clone = settings.clone();
                tokio::spawn(async move {
                    broker
                        .execute_worker_turn(
                            sw_id,
                            target_name,
                            handle,
                            unread_prompt,
                            false,
                            turn,
                            settings_clone,
                        )
                        .await;
                });
            }
        }

        // Notify board listeners AFTER mentioned workers have been marked "starting" so
        // concurrent `wait_for_board(wait_for_idle = true)` observers see active woke workers.
        self.notify_board(&req.swarm_id, msg.seq, "board");

        Ok(msg)
    }

    pub fn wait_for_board<'a>(
        &'a self,
        swarm_id: &'a str,
        since_seq: Option<u64>,
        wait_for_idle: bool,
        timeout_secs: u64,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value>> + Send + 'a>> {
        Box::pin(async move {
            // Subscribe BEFORE inspecting state to avoid missing an event between check and await.
            let mut rx = self.inner.board_notify.subscribe();
            let swarm_arc = self.get_or_load_swarm(swarm_id).await?;

            let effective_since = {
                let guard = swarm_arc.lock().await;
                let since = match since_seq {
                    Some(s) => s,
                    None => {
                        if has_active_workers(&guard) {
                            guard.last_seq
                        } else {
                            0
                        }
                    }
                };
                if is_wait_ready(&guard, since, wait_for_idle, false) {
                    return Ok(build_wait_payload(&guard, since, false));
                }
                since
            };

            let deadline = Duration::from_secs(timeout_secs.clamp(1, 120));
            let wait_result = tokio::time::timeout(deadline, async {
                loop {
                    match rx.recv().await {
                        Ok(ev) if ev.swarm_id == swarm_id => {
                            let completion_event = matches!(
                                ev.reason.as_str(),
                                "worker" | "verification" | "permission" | "auth"
                            );
                            if wait_for_idle || ev.seq > effective_since || completion_event {
                                let guard = swarm_arc.lock().await;
                                if is_wait_ready(
                                    &guard,
                                    effective_since,
                                    wait_for_idle,
                                    completion_event,
                                ) {
                                    return build_wait_payload(&guard, effective_since, false);
                                }
                            }
                        }
                        Ok(_) => continue,
                        Err(broadcast::error::RecvError::Lagged(_)) => {
                            let guard = swarm_arc.lock().await;
                            if is_wait_ready(&guard, effective_since, wait_for_idle, false) {
                                return build_wait_payload(&guard, effective_since, false);
                            }
                        }
                        Err(broadcast::error::RecvError::Closed) => {
                            let guard = swarm_arc.lock().await;
                            return build_wait_payload(&guard, effective_since, true);
                        }
                    }
                }
            })
            .await;

            match wait_result {
                Ok(payload) => Ok(payload),
                Err(_) => {
                    let guard = swarm_arc.lock().await;
                    Ok(build_wait_payload(&guard, effective_since, true))
                }
            }
        })
    }

    pub async fn cancel_worker(&self, swarm_id: &str, worker_name: &str) -> Result<SwarmSession> {
        let worker_name = normalize_worker_name(worker_name)?;
        let key = (swarm_id.to_string(), worker_name.clone());

        let swarm_arc = self.get_or_load_swarm(swarm_id).await?;
        let (snapshot, updated_worker, removed_perms) = {
            let mut guard = swarm_arc.lock().await;
            if let Some(handle_ref) = self.inner.live_workers.get(&key) {
                let handle = handle_ref.value().clone();
                drop(handle_ref);
                handle.mark_cancelled();
                if let Some(acp) = handle.current_acp() {
                    // `session_cancel` immediately answers all in-flight permission requests
                    // with `cancelled` BEFORE emitting `session/cancel` to prevent deadlocks!
                    let _ = acp.client.session_cancel(&acp.session_id);
                }
                handle.signal_native_cancel();
            }
            let mut removed = Vec::new();
            guard.pending_permissions.retain(|perm| {
                if perm.worker_name == worker_name {
                    removed.push(perm.id.clone());
                    false
                } else {
                    true
                }
            });
            for req_id in &removed {
                self.inner.pending_permissions.remove(req_id);
            }

            let worker = guard
                .workers
                .iter_mut()
                .find(|w| w.name == worker_name)
                .ok_or_else(|| {
                    Error::Other(format!(
                        "worker '{worker_name}' not found in swarm {swarm_id}"
                    ))
                })?;
            if worker.status != "closed" {
                worker.status = "cancelled".into();
                worker.updated_at = now_rfc3339();
            }
            let w_clone = worker.clone();
            self.disk_write_swarm(&mut guard)?;
            (guard.clone(), w_clone, removed)
        };

        for request_id in removed_perms {
            self.emit(CollabEvent::PermissionResolved {
                swarm_id: swarm_id.to_string(),
                request_id,
            });
        }
        self.emit(CollabEvent::WorkerUpdated {
            swarm_id: swarm_id.to_string(),
            worker: updated_worker,
        });
        self.notify_board(swarm_id, snapshot.last_seq, "worker");
        Ok(snapshot)
    }

    pub async fn close_worker(
        &self,
        swarm_id: &str,
        worker_name: &str,
        cleanup_worktree: bool,
    ) -> Result<SwarmSession> {
        let _guard = self.inner.merge_lock.lock().await;
        self.close_worker_with(
            swarm_id,
            worker_name,
            cleanup_worktree,
            WorktreeRemoval::Merged,
        )
        .await
    }

    async fn close_worker_with(
        &self,
        swarm_id: &str,
        worker_name: &str,
        cleanup_worktree: bool,
        removal: WorktreeRemoval,
    ) -> Result<SwarmSession> {
        let worker_name = normalize_worker_name(worker_name)?;
        let key = (swarm_id.to_string(), worker_name.clone());

        let live_handle = self.inner.live_workers.remove(&key).map(|(_, h)| h);
        let swarm_arc = self.get_or_load_swarm(swarm_id).await?;

        let (repo_cwd, worker_cwd, workspace_mode, worktree_branch) = {
            let guard = swarm_arc.lock().await;
            let worker = guard
                .workers
                .iter()
                .find(|w| w.name == worker_name)
                .ok_or_else(|| {
                    Error::Other(format!(
                        "worker '{worker_name}' not found in swarm {swarm_id}"
                    ))
                })?;
            (
                guard.cwd.clone(),
                worker.cwd.clone(),
                worker.workspace_mode.clone(),
                worker.worktree_branch.clone(),
            )
        };

        if let Some(handle) = live_handle {
            teardown_worker_handle(handle, &worker_cwd).await;
        }

        // Revoke any worker tokens belonging to this closed worker.
        self.inner.tokens.retain(|_, scope| {
            !(scope.role == "worker"
                && scope.swarm_id.as_deref() == Some(swarm_id)
                && scope.worker_name.as_deref() == Some(worker_name.as_str()))
        });

        let cleanup = if cleanup_worktree && workspace_mode == "worktree" {
            let root = self.worktrees_dir()?;
            tokio::task::spawn_blocking(move || {
                remove_worker_worktree_in(
                    &root,
                    Path::new(&repo_cwd),
                    Path::new(&worker_cwd),
                    worktree_branch.as_deref(),
                    removal,
                )
            })
            .await
            .map_err(|error| Error::Other(error.to_string()))?
        } else {
            Ok(false)
        };

        let (snapshot, updated_worker, removed_perms) = {
            let mut guard = swarm_arc.lock().await;
            let mut removed = Vec::new();
            guard.pending_permissions.retain(|perm| {
                if perm.worker_name == worker_name {
                    removed.push(perm.id.clone());
                    false
                } else {
                    true
                }
            });
            for req_id in &removed {
                self.inner.pending_permissions.remove(req_id);
            }

            let worker = guard
                .workers
                .iter_mut()
                .find(|w| w.name == worker_name)
                .ok_or_else(|| {
                    Error::Other(format!(
                        "worker '{worker_name}' not found in swarm {swarm_id}"
                    ))
                })?;
            worker.status = "closed".into();
            if matches!(cleanup, Ok(true)) {
                worker.worktree_branch = None;
            }
            worker.updated_at = now_rfc3339();
            let w_clone = worker.clone();
            self.disk_write_swarm(&mut guard)?;
            (guard.clone(), w_clone, removed)
        };

        for request_id in removed_perms {
            self.emit(CollabEvent::PermissionResolved {
                swarm_id: swarm_id.to_string(),
                request_id,
            });
        }
        self.emit(CollabEvent::WorkerUpdated {
            swarm_id: swarm_id.to_string(),
            worker: updated_worker,
        });
        self.notify_board(swarm_id, snapshot.last_seq, "worker");
        cleanup?;
        Ok(snapshot)
    }

    pub async fn set_worker_config(
        &self,
        swarm_id: &str,
        worker_name: &str,
        config_id: &str,
        value: &str,
        settings: Option<CollabRuntimeSettings>,
    ) -> Result<SwarmSession> {
        let worker_name = normalize_worker_name(worker_name)?;
        let config_id = config_id.trim();
        if config_id.is_empty() {
            return Err(Error::Other("configId is required".into()));
        }

        let settings = self.effective_settings(Some(swarm_id), settings);
        let swarm_arc = self.get_or_load_swarm(swarm_id).await?;
        let (snapshot, updated_worker) = {
            let mut guard = swarm_arc.lock().await;
            let worker = guard
                .workers
                .iter_mut()
                .find(|w| w.name == worker_name)
                .ok_or_else(|| {
                    Error::Other(format!(
                        "worker '{worker_name}' not found in swarm {swarm_id}"
                    ))
                })?;
            let is_mode = config_id == "mode"
                || worker
                    .config_options
                    .iter()
                    .any(|o| o.id == config_id && o.category.as_deref() == Some("mode"));
            if is_mode {
                if !permits_mode(&assigned_worker_policy(worker, &settings), value) {
                    return Err(Error::Other("助手模式超出当前授权".into()));
                }
                if matches!(
                    worker.status.as_str(),
                    "starting" | "working" | "waiting_permission"
                ) {
                    return Err(Error::Other("请在助手空闲后切换模式".into()));
                }
            }
            let acp = self
                .inner
                .live_workers
                .get(&(swarm_id.to_string(), worker_name.clone()))
                .and_then(|h| h.current_acp());
            if let Some(acp) = acp {
                let options = acp
                    .client
                    .session_set_config_option(&acp.session_id, config_id, value)
                    .await?;
                if !options.is_empty() {
                    worker.config_options = options;
                }
            }
            if let Some(opt) = worker.config_options.iter_mut().find(|o| o.id == config_id) {
                opt.current_value = value.to_string();
            }
            if is_mode {
                worker.mode = Some(value.into());
            } else {
                apply_config_field_to_worker(worker, config_id, value);
            }
            worker.updated_at = now_rfc3339();
            let w_clone = worker.clone();
            self.disk_write_swarm(&mut guard)?;
            (guard.clone(), w_clone)
        };

        self.emit(CollabEvent::WorkerUpdated {
            swarm_id: swarm_id.to_string(),
            worker: updated_worker,
        });
        Ok(snapshot)
    }

    pub async fn resolve_permission(
        &self,
        swarm_id: &str,
        request_id: &str,
        option_id: Option<&str>,
        cancelled: bool,
    ) -> Result<SwarmSession> {
        let swarm_arc = self.get_or_load_swarm(swarm_id).await?;

        // Validate swarm ownership BEFORE removing the pending permission entry.
        let mapped_entry = self
            .inner
            .pending_permissions
            .get(request_id)
            .map(|r| r.value().clone());
        let worker_name = if let Some((mapped_swarm, w_name)) = mapped_entry {
            if mapped_swarm != swarm_id {
                return Err(Error::Other(format!(
                    "permission request {request_id} belongs to swarm {mapped_swarm}, not {swarm_id}"
                )));
            }
            self.inner.pending_permissions.remove(request_id);
            w_name
        } else {
            let guard = swarm_arc.lock().await;
            guard
                .pending_permissions
                .iter()
                .find(|p| p.id == request_id)
                .map(|p| p.worker_name.clone())
                .ok_or_else(|| {
                    Error::Other(format!(
                        "permission request not found or already resolved: {request_id}"
                    ))
                })?
        };

        let key = (swarm_id.to_string(), worker_name.clone());
        let acp = self
            .inner
            .live_workers
            .get(&key)
            .and_then(|h| h.current_acp());

        let Some(acp) = acp else {
            // Clear stale pending permission from swarm state so UI doesn't remain stuck.
            let (updated_worker, last_seq) = {
                let mut guard = swarm_arc.lock().await;
                guard.pending_permissions.retain(|p| p.id != request_id);
                let still_waiting = guard
                    .pending_permissions
                    .iter()
                    .any(|p| p.worker_name == worker_name);
                let mut w_clone = None;
                if let Some(worker) = guard.workers.iter_mut().find(|w| w.name == worker_name) {
                    if !still_waiting && worker.status == "waiting_permission" {
                        worker.status = "idle".into();
                        worker.updated_at = now_rfc3339();
                    }
                    w_clone = Some(worker.clone());
                }
                let _ = self.disk_write_swarm(&mut guard);
                (w_clone, guard.last_seq)
            };
            self.emit(CollabEvent::PermissionResolved {
                swarm_id: swarm_id.to_string(),
                request_id: request_id.to_string(),
            });
            if let Some(worker) = updated_worker {
                self.emit(CollabEvent::WorkerUpdated {
                    swarm_id: swarm_id.to_string(),
                    worker,
                });
            }
            self.notify_board(swarm_id, last_seq, "permission");
            return Err(Error::Other(format!(
                "worker '{worker_name}' is no longer running an active ACP session"
            )));
        };

        acp.client
            .respond_permission(request_id, option_id, cancelled)
            .map_err(Error::from)?;

        let (snapshot, updated_worker) = {
            let mut guard = swarm_arc.lock().await;
            guard.pending_permissions.retain(|p| p.id != request_id);
            let still_waiting = guard
                .pending_permissions
                .iter()
                .any(|p| p.worker_name == worker_name);
            let mut w_clone = None;
            if let Some(worker) = guard.workers.iter_mut().find(|w| w.name == worker_name) {
                if !still_waiting && worker.status == "waiting_permission" {
                    worker.status = "working".into();
                    worker.updated_at = now_rfc3339();
                }
                w_clone = Some(worker.clone());
            }
            self.disk_write_swarm(&mut guard)?;
            (guard.clone(), w_clone)
        };

        self.emit(CollabEvent::PermissionResolved {
            swarm_id: swarm_id.to_string(),
            request_id: request_id.to_string(),
        });
        if let Some(worker) = updated_worker {
            self.emit(CollabEvent::WorkerUpdated {
                swarm_id: swarm_id.to_string(),
                worker,
            });
        }
        self.notify_board(swarm_id, snapshot.last_seq, "permission");
        Ok(snapshot)
    }

    /// Fold a finished worktree worker's branch back into the main checkout.
    async fn merge_worker(
        &self,
        req: CollabMergeWorkerRequest,
        scope: &TokenScope,
    ) -> Result<Value> {
        if !scope.settings.resolve_effective_policy().full_access {
            return Err(Error::Other(
                "swarm_merge 需要全部权限；当前会话请通过常规命令审批合并".into(),
            ));
        }
        let settings = Some(scope.settings.clone());
        let worker_name = normalize_worker_name(&req.worker_name)?;
        let squash = match req
            .strategy
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            None | Some("merge") => false,
            Some("squash") => true,
            Some(other) => {
                return Err(Error::Other(format!(
                    "invalid strategy '{other}'; expected merge or squash"
                )))
            }
        };
        let _merge_guard = self.inner.merge_lock.lock().await;
        let swarm_arc = self.get_or_load_swarm(&req.swarm_id).await?;
        let (outcome, worker_closed) = {
            let mut guard = swarm_arc.lock().await;
            if scope.cwd.as_deref().map(normalize_cwd_for_match)
                != Some(normalize_cwd_for_match(&guard.cwd))
            {
                return Err(Error::Other("只能合并当前项目的助手工作树".into()));
            }
            let repo = guard.cwd.clone();
            let worker = guard
                .workers
                .iter_mut()
                .find(|w| w.name == worker_name)
                .ok_or_else(|| {
                    Error::Other(format!(
                        "worker '{worker_name}' not found in swarm {}",
                        req.swarm_id
                    ))
                })?;
            if worker.workspace_mode != "worktree" {
                return Err(Error::Other(format!(
                    "@{worker_name} 使用共享目录，改动已在主工作区中，无需合并"
                )));
            }
            if !matches!(worker.status.as_str(), "idle" | "closed") {
                return Err(Error::Other(format!(
                    "@{worker_name} 当前状态为 {}。请等待任务完成，或关闭助手并保留工作树后再合并",
                    worker.status
                )));
            }
            let branch = worker.worktree_branch.clone().ok_or_else(|| {
                Error::Other(format!(
                    "@{worker_name} 的工作树分支已清理，没有可合并的内容"
                ))
            })?;
            let message = req
                .message
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| format!("chore(swarm): 合并 @{worker_name} 的改动"));

            let wt = worker.cwd.clone();
            let outcome = tokio::task::spawn_blocking(move || {
                merge_worker_worktree(Path::new(&repo), Path::new(&wt), &branch, squash, &message)
            })
            .await
            .map_err(|error| Error::Other(error.to_string()))??;
            // A queued send or board wake rechecks this status under the same lock.
            if outcome.status != "conflict" && req.cleanup.unwrap_or(false) {
                worker.status = "closed".into();
            }
            (outcome, worker.status == "closed")
        };

        let mut cleaned = false;
        let mut cleanup_error = None;
        if let Some(landed) = outcome
            .commit
            .as_ref()
            .filter(|_| req.cleanup.unwrap_or(false))
        {
            let removal = if squash {
                WorktreeRemoval::Squashed {
                    tip: outcome.worker_commit.clone(),
                    landed: landed.clone(),
                }
            } else {
                WorktreeRemoval::Merged
            };
            match self
                .close_worker_with(&req.swarm_id, &worker_name, true, removal)
                .await
            {
                Ok(snap) => {
                    cleaned = snap
                        .workers
                        .iter()
                        .find(|w| w.name == worker_name)
                        .is_some_and(|w| w.worktree_branch.is_none());
                }
                Err(err) => cleanup_error = Some(err.to_string()),
            }
        }

        let board_text = match outcome.status.as_str() {
            "merged" => format!(
                "[RESULT] 已将 @{worker_name} 的改动合并到 `{}`（{}，{} 个文件）",
                outcome.base_branch,
                outcome
                    .commit
                    .as_deref()
                    .map(|c| &c[..c.len().min(8)])
                    .unwrap_or("-"),
                outcome.files.len()
            ),
            "conflict" => format!(
                "[STATUS] 合并 @{worker_name} 到 `{}` 时冲突，已撤销本次合并：{}",
                outcome.base_branch,
                outcome.conflicted_files.join("、")
            ),
            _ => format!("[STATUS] @{worker_name} 没有需要合并的新改动"),
        };
        let board_error = self
            .post_board(
                CollabPostBoardRequest {
                    swarm_id: req.swarm_id.clone(),
                    author: Some("coordinator".into()),
                    text: board_text,
                    reply_to_seq: None,
                    wake_mentions: Some(false),
                },
                settings.clone(),
            )
            .await
            .err()
            .map(|err| err.to_string());

        let mut challenge_sent = false;
        let mut challenge_error = None;
        if outcome.status == "conflict" && req.challenge_on_conflict.unwrap_or(true) {
            if worker_closed {
                challenge_error = Some("助手已关闭，需由统筹者手动解决冲突".to_string());
            } else {
                let files = outcome
                    .conflicted_files
                    .iter()
                    .map(|f| format!("- {f}"))
                    .collect::<Vec<_>>()
                    .join("\n");
                let text = format!(
                    "[CHALLENGE] 你的分支 `{branch}` 合并到 `{base}` 时以下文件冲突：\n{files}\n请在你的工作树中合入目标分支，只在你负责的范围内解决冲突并提交，完成后回复 [DONE]。",
                    branch = outcome.worker_branch,
                    base = outcome.base_branch
                );
                match self
                    .send_to_worker(
                        CollabSendWorkerRequest {
                            swarm_id: req.swarm_id.clone(),
                            worker_name: worker_name.clone(),
                            message: text,
                            challenge: Some(true),
                            context_note: None,
                            evidence_refs: None,
                            context_seqs: None,
                        },
                        settings.clone(),
                    )
                    .await
                {
                    Ok(_) => challenge_sent = true,
                    Err(err) => challenge_error = Some(err.to_string()),
                }
            }
        }

        let swarm = self.read_swarm(&req.swarm_id).await?;
        Ok(json!({
            "merge": outcome,
            "boardError": board_error,
            "challengeSent": challenge_sent,
            "challengeError": challenge_error,
            "cleaned": cleaned,
            "cleanupError": cleanup_error,
            "swarm": summarize_swarm(&swarm),
        }))
    }

    pub async fn verify_swarm(&self, req: CollabVerifySwarmRequest) -> Result<SwarmSession> {
        let command = req.command.trim().to_string();
        if command.is_empty() {
            return Err(Error::Other("verification command is empty".into()));
        }

        let swarm_arc = self.get_or_load_swarm(&req.swarm_id).await?;
        let target_cwd = {
            let guard = swarm_arc.lock().await;
            if let Some(explicit) = req.cwd.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                explicit.to_string()
            } else if let Some(w_name) = req
                .worker_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let norm = normalize_worker_name(w_name)?;
                guard
                    .workers
                    .iter()
                    .find(|w| w.name == norm)
                    .map(|w| w.cwd.clone())
                    .ok_or_else(|| {
                        Error::Other(format!(
                            "worker '{norm}' not found in swarm {}",
                            req.swarm_id
                        ))
                    })?
            } else {
                guard.cwd.clone()
            }
        };

        if !Path::new(&target_cwd).is_dir() {
            return Err(Error::Other(format!("cwd not a directory: {target_cwd}")));
        }

        let run_id = Uuid::new_v4().to_string();
        let started_at = now_rfc3339();
        let output = run_supervised_shell(&command, &target_cwd, VERIFY_TIMEOUT).await?;
        let ended_at = now_rfc3339();

        let dir = self.runs_dir_for_verify(&run_id)?;
        let stdout_path = dir.join("verification-stdout.log");
        let stderr_path = dir.join("verification-stderr.log");
        write_text(&stdout_path, &output.stdout)?;
        write_text(&stderr_path, &output.stderr)?;

        let stdout_prev = preview(&output.stdout);
        let stderr_prev = preview(&output.stderr);
        let record = VerificationRecord {
            id: run_id,
            command: command.clone(),
            cwd: target_cwd.clone(),
            started_at,
            ended_at,
            exit_code: output.exit_code,
            stdout_path: stdout_path.display().to_string(),
            stderr_path: stderr_path.display().to_string(),
            stdout_preview: stdout_prev.clone(),
            stderr_preview: stderr_prev.clone(),
        };

        let (snapshot, board_msg) = {
            let mut guard = swarm_arc.lock().await;
            guard.verifications.push(record);
            guard.last_seq += 1;
            let status_label = if output.exit_code == 0 {
                "PASS"
            } else {
                "FAIL"
            };
            let snippet = if !stdout_prev.trim().is_empty() {
                truncate_chars(stdout_prev.trim(), 600)
            } else if !stderr_prev.trim().is_empty() {
                truncate_chars(stderr_prev.trim(), 600)
            } else {
                "(no output)".to_string()
            };
            let text = format!(
                "[RESULT] 验证命令 `{command}` ({status_label}, exit={})\n目录: `{target_cwd}`\n{snippet}",
                output.exit_code
            );
            let spill_path = self.spill_board_message_if_long(&req.swarm_id, guard.last_seq, &text);
            let msg = BoardMessage {
                seq: guard.last_seq,
                id: Uuid::new_v4().to_string(),
                swarm_id: req.swarm_id.clone(),
                author: "coordinator".into(),
                author_provider: None,
                mentions: parse_board_mentions(&text),
                tags: parse_board_tags(&text),
                text,
                reply_to_seq: None,
                spill_path,
                created_at: now_rfc3339(),
            };
            guard.board.push(msg.clone());
            self.disk_append_board(&req.swarm_id, &msg)?;
            self.disk_write_swarm(&mut guard)?;
            (guard.clone(), msg)
        };

        self.emit(CollabEvent::BoardMessage {
            swarm_id: req.swarm_id.clone(),
            message: board_msg.clone(),
        });
        self.emit(CollabEvent::SwarmUpdated {
            swarm_id: req.swarm_id.clone(),
            swarm: snapshot.clone(),
        });
        self.notify_board(&req.swarm_id, board_msg.seq, "verification");
        Ok(snapshot)
    }

    pub async fn delete_swarm(
        &self,
        swarm_id: &str,
        discard_worktrees: bool,
    ) -> Result<Option<Vec<String>>> {
        let _guard = self.inner.merge_lock.lock().await;
        let existing = match self.get_or_load_swarm(swarm_id).await {
            Ok(arc) => {
                let guard = arc.lock().await;
                Some(guard.clone())
            }
            Err(Error::Io(io)) if io.kind() == std::io::ErrorKind::NotFound => None,
            Err(err) => return Err(err),
        };

        // Tear down all live workers and clean up collab worktrees for this swarm.
        let matching_keys: Vec<(String, String)> = self
            .inner
            .live_workers
            .iter()
            .filter(|entry| entry.key().0 == swarm_id)
            .map(|entry| entry.key().clone())
            .collect();
        for key in matching_keys {
            if let Some((_, handle)) = self.inner.live_workers.remove(&key) {
                let cwd = existing
                    .as_ref()
                    .and_then(|s| s.workers.iter().find(|w| w.name == key.1))
                    .map(|w| w.cwd.clone())
                    .unwrap_or_default();
                teardown_worker_handle(handle, &cwd).await;
            }
        }

        let mut retained = Vec::new();
        if let Some(swarm) = &existing {
            for worker in swarm.workers.iter().filter(|worker| {
                worker.workspace_mode == "worktree" && worker.worktree_branch.is_some()
            }) {
                let root = self.worktrees_dir()?;
                let repo = PathBuf::from(&swarm.cwd);
                let path = PathBuf::from(&worker.cwd);
                let branch = worker.worktree_branch.clone();
                let removed = tokio::task::spawn_blocking(move || {
                    remove_worker_worktree_in(
                        &root,
                        &repo,
                        &path,
                        branch.as_deref(),
                        if discard_worktrees {
                            WorktreeRemoval::Discard
                        } else {
                            WorktreeRemoval::Merged
                        },
                    )
                })
                .await
                .map_err(|error| Error::Other(error.to_string()))??;
                if !removed {
                    retained.push(worker.cwd.clone());
                }
            }
        }

        self.inner
            .pending_permissions
            .retain(|_, (sid, _)| sid != swarm_id);
        self.inner
            .tokens
            .retain(|_, scope| scope.swarm_id.as_deref() != Some(swarm_id));
        self.inner.swarm_settings.remove(swarm_id);
        let removed_mem = self.inner.swarms.remove(swarm_id).is_some();
        let removed_disk = self.disk_delete_swarm(swarm_id)?;

        let existed = removed_mem || removed_disk || existing.is_some();
        if existed {
            self.emit(CollabEvent::SwarmDeleted {
                swarm_id: swarm_id.to_string(),
            });
        }
        Ok(existed.then_some(retained))
    }

    pub async fn delete_swarms_for_session(&self, cwd: &str, session_id: &str) -> Result<usize> {
        let swarms = self.list_swarms(Some(cwd)).await?;
        let mut deleted = 0;
        for swarm in swarms {
            let stored = swarm.claude_session_id.as_deref();
            let resolved = stored
                .map(resolve_runtime_session_id)
                .transpose()?
                .flatten();
            if stored == Some(session_id) || resolved.as_deref() == Some(session_id) {
                if self.delete_swarm(&swarm.id, false).await?.is_some() {
                    deleted += 1;
                }
            }
        }
        Ok(deleted)
    }

    /// Rebind any in-memory swarms and tokens from a runtime session ID to the real Claude session ID.
    pub fn rebind_runtime_session(&self, runtime_session_id: &str, claude_session_id: &str) {
        for mut entry in self.inner.tokens.iter_mut() {
            if entry.value().runtime_session_id.as_deref() == Some(runtime_session_id) {
                entry.value_mut().runtime_session_id = Some(claude_session_id.to_string());
            }
        }
        let broker = self.clone();
        let rid = runtime_session_id.to_string();
        let cid = claude_session_id.to_string();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let arcs: Vec<Arc<AsyncMutex<SwarmSession>>> = broker
                    .inner
                    .swarms
                    .iter()
                    .map(|e| e.value().clone())
                    .collect();
                for arc in arcs {
                    let mut guard = arc.lock().await;
                    if guard.claude_session_id.as_deref() == Some(rid.as_str()) {
                        guard.claude_session_id = Some(cid.clone());
                        let _ = broker.disk_write_swarm(&mut guard);
                    }
                }
            });
        }
    }

    /// Graceful async shutdown: sends `session/close` to live ACP workers, stops native workers & TCP server.
    #[allow(dead_code)]
    pub async fn shutdown(&self) {
        if let Some(tx) = self.inner.listener_shutdown.lock().unwrap().take() {
            let _ = tx.send(true);
        }
        *self.inner.listener_state.lock().await = None;

        let keys: Vec<(String, String)> = self
            .inner
            .live_workers
            .iter()
            .map(|e| e.key().clone())
            .collect();
        for key in keys {
            if let Some((_, handle)) = self.inner.live_workers.remove(&key) {
                // Clone Arc and drop DashMap shard guard BEFORE awaiting lock.
                let swarm_arc = self.inner.swarms.get(&key.0).map(|e| e.value().clone());
                let cwd = if let Some(sw) = swarm_arc {
                    let guard = sw.lock().await;
                    guard
                        .workers
                        .iter()
                        .find(|w| w.name == key.1)
                        .map(|w| w.cwd.clone())
                        .unwrap_or_default()
                } else {
                    String::new()
                };
                teardown_worker_handle(handle, &cwd).await;
            }
        }
        self.inner.pending_permissions.clear();
        self.inner.tokens.clear();
    }

    /// Synchronous non-blocking shutdown safe for Tauri `RunEvent::Exit` / `ExitRequested`.
    pub fn shutdown_sync(&self) {
        if let Some(tx) = self.inner.listener_shutdown.lock().unwrap().take() {
            let _ = tx.send(true);
        }
        let keys: Vec<(String, String)> = self
            .inner
            .live_workers
            .iter()
            .map(|e| e.key().clone())
            .collect();
        for key in keys {
            if let Some((_, handle)) = self.inner.live_workers.remove(&key) {
                handle.closed.store(true, Ordering::SeqCst);
                handle.mark_cancelled();
                handle.signal_native_cancel();
                if let Some(acp) = handle.take_acp() {
                    let _ = acp.client.session_cancel(&acp.session_id);
                    // Terminate process tree immediately even if an inflight turn holds another Arc clone.
                    acp.client.terminate_now();
                    acp.abort_pumps();
                    drop(acp);
                }
            }
        }
        self.inner.pending_permissions.clear();
        self.inner.tokens.clear();
    }

    // -----------------------------------------------------------------------
    // Worker Execution Engine (ACP + Native CLIs)
    // -----------------------------------------------------------------------

    async fn ensure_live_worker_handle(
        &self,
        swarm_id: &str,
        worker_name: &str,
        provider_id: &str,
        initial_seq: u64,
        external_session_id: Option<String>,
        settings: &CollabRuntimeSettings,
    ) -> Result<Arc<LiveWorkerHandle>> {
        settings.require_enabled_provider(provider_id)?;
        let key = (swarm_id.to_string(), worker_name.to_string());
        if let Some(existing) = self.inner.live_workers.get(&key) {
            if !existing.closed.load(Ordering::SeqCst) {
                return Ok(existing.value().clone());
            }
        }

        let mut overrides = provider_path_overrides_from_env();
        for (k, v) in &settings.provider_paths {
            if !v.trim().is_empty() {
                overrides.insert(k.clone(), PathBuf::from(v));
            }
        }
        let launch =
            resolve_provider_launch(provider_id, &overrides, &settings.custom_acp_providers)
                .await?;
        let handle = Arc::new(LiveWorkerHandle::new(
            launch,
            initial_seq,
            external_session_id,
            None,
            None,
        ));
        let mut entry = self
            .inner
            .live_workers
            .entry(key)
            .or_insert_with(|| handle.clone());
        if entry.closed.load(Ordering::SeqCst) {
            *entry = handle;
        }
        Ok(entry.value().clone())
    }

    fn execute_worker_turn<'a>(
        &'a self,
        swarm_id: String,
        worker_name: String,
        handle: Arc<LiveWorkerHandle>,
        user_message: String,
        is_initial_turn: bool,
        turn: QueuedTurn,
        settings: CollabRuntimeSettings,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>> {
        Box::pin(async move {
            if let Some(previous) = turn.previous {
                let _ = previous.await;
            }
            self.execute_worker_turn_inner(
                swarm_id,
                worker_name,
                handle,
                user_message,
                is_initial_turn,
                turn.generation,
                turn.handoff,
                settings,
            )
            .await;
            let _ = turn.finished.send(());
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_worker_turn_inner(
        &self,
        swarm_id: String,
        worker_name: String,
        handle: Arc<LiveWorkerHandle>,
        user_message: String,
        is_initial_turn: bool,
        expected_gen: u64,
        handoff: Option<QueuedHandoff>,
        settings: CollabRuntimeSettings,
    ) {
        if handle.is_turn_cancelled(expected_gen) {
            return;
        }
        handle.posted_report.lock().unwrap().take();

        let Ok(swarm_arc) = self.get_or_load_swarm(&swarm_id).await else {
            return;
        };

        // Mark worker working & snapshot parameters.
        let (
            worker_snap,
            swarm_title,
            swarm_goal,
            swarm_cwd,
            base_startup_context,
            fork_fallback_context,
            user_message,
        ) = {
            let mut guard = swarm_arc.lock().await;
            let Some(worker) = guard.workers.iter_mut().find(|w| w.name == worker_name) else {
                return;
            };
            if worker.status == "closed" || handle.is_turn_cancelled(expected_gen) {
                return;
            }
            // Both the dispatching session and the current swarm grant limit queued turns and peer wakeups.
            let dispatch = assigned_worker_policy(worker, &settings);
            let current = self.effective_settings(Some(&swarm_id), None);
            let mut policy = resolve_worker_policy(
                &current,
                Some(dispatch.write_allowed),
                Some(&dispatch.permission_policy),
            );
            policy.full_access &= dispatch.full_access;
            if let Some(mode) = worker.mode.as_deref().filter(|m| permits_mode(&policy, m)) {
                if let Some(restriction) = mode_policy(mode) {
                    policy.permission_policy = restriction.into();
                    policy.write_allowed = restriction != "read_only";
                    policy.full_access = false;
                }
            }
            let legacy = worker.assigned_permission_policy.is_none();
            if legacy {
                worker.assigned_permission_policy = Some(if worker.write_allowed {
                    worker.permission_policy.clone()
                } else {
                    "read_only".into()
                });
            }
            if worker.protocol == "acp"
                && (legacy
                    || policy.full_access != worker.full_access
                    || policy.permission_policy != worker.permission_policy)
            {
                if let Some(previous) = handle.take_acp() {
                    previous.abort_pumps();
                    previous.client.terminate_now();
                }
                *handle.external_session_id.lock().unwrap() = None;
                worker.external_session_id = None;
                worker.config_options.clear();
            }
            worker.write_allowed = policy.write_allowed;
            worker.permission_policy = policy.permission_policy;
            worker.full_access = policy.full_access;
            worker.status = "working".into();
            worker.turn_start_seq = worker.entries.last().map_or(0, |entry| entry.seq);
            worker.updated_at = now_rfc3339();
            // A queued send only changes the displayed handoff when its turn starts.
            let new_handoff_seq = handoff.as_ref().map(|h| h.dispatch_seq);
            if let Some(handoff) = handoff {
                worker.context_note = handoff.note;
                worker.evidence_refs = handoff.evidence_refs;
                worker.context_seqs = handoff.context_seqs;
            }
            let w_clone = worker.clone();
            let title = guard.title.clone();
            let goal = guard.goal.clone();
            let sw_cwd = guard.cwd.clone();
            let needs_startup_context = is_initial_turn
                || w_clone.clear_on_new_task
                || w_clone.external_session_id.is_none()
                || (w_clone.protocol == "acp" && handle.current_acp().is_none());
            let dispatch_seq = is_initial_turn
                .then_some(handle.initial_dispatch_seq)
                .flatten();
            let write_spill = |name: &str, content: &str| {
                self.disk_write_spill(&swarm_id, name, content)
                    .ok()
                    .map(|p| p.display().to_string())
            };
            let handoff = new_handoff_seq.and_then(|seq| {
                let filename = format!("handoff-{worker_name}-seq-{seq}.md");
                format_handoff_attachments(
                    &guard.board,
                    w_clone.context_note.as_deref(),
                    &w_clone.evidence_refs,
                    &w_clone.context_seqs,
                    Some(seq),
                    BoardAccess::for_worker(&w_clone),
                    |content| write_spill(&filename, content),
                )
            });
            let user_message = match handoff {
                Some(context) => format!("{context}\n\n{user_message}"),
                None => user_message,
            };
            let (base_ctx, fallback_ctx) = if needs_startup_context {
                let base = build_startup_context(
                    &guard,
                    &w_clone,
                    dispatch_seq,
                    new_handoff_seq.is_none(),
                    write_spill,
                );
                let fallback = if is_initial_turn && w_clone.context_mode.as_deref() == Some("fork")
                {
                    build_fork_fallback_handoff(&guard, &w_clone)
                } else {
                    None
                };
                (base, fallback)
            } else {
                (None, None)
            };
            let _ = self.disk_write_swarm(&mut guard);
            (
                w_clone,
                title,
                goal,
                sw_cwd,
                base_ctx,
                fallback_ctx,
                user_message,
            )
        };

        self.emit(CollabEvent::WorkerUpdated {
            swarm_id: swarm_id.clone(),
            worker: worker_snap.clone(),
        });

        let baseline = if worker_snap.write_allowed || worker_snap.workspace_mode == "worktree" {
            Some(crate::review_snapshot::start(worker_snap.cwd.clone(), None).await)
        } else {
            None
        };

        let role_contract = build_worker_system_contract(
            &swarm_id,
            &swarm_title,
            &swarm_goal,
            &worker_snap,
            handle.launch.protocol == "acp",
        );

        let turn_outcome = if handle.is_turn_cancelled(expected_gen) {
            Ok(TurnFinish::Cancelled)
        } else if handle.launch.protocol == "acp" {
            self.run_acp_worker_turn(
                &swarm_id,
                &worker_snap,
                &swarm_cwd,
                &handle,
                &role_contract,
                &user_message,
                base_startup_context.as_deref(),
                fork_fallback_context.as_deref(),
                is_initial_turn,
                expected_gen,
                &settings,
            )
            .await
        } else {
            self.run_native_worker_turn(
                &swarm_id,
                &worker_snap,
                &handle,
                &role_contract,
                &user_message,
                base_startup_context.as_deref(),
                fork_fallback_context.as_deref(),
                is_initial_turn,
                expected_gen,
            )
            .await
        };

        if let Some(baseline) = baseline {
            let allowed = (worker_snap.workspace_mode == "worktree")
                .then_some(worker_snap.allowed_paths.as_slice());
            let (changes, notice) =
                finish_turn_changes(baseline, allowed)
                    .await
                    .unwrap_or_else(|error| {
                        warn!(
                            swarm = %swarm_id,
                            worker = %worker_name,
                            "failed to compute worker turn file changes: {error}"
                        );
                        (Vec::new(), Some("本轮文件改动未能读取。".into()))
                    });
            let mut swarm = swarm_arc.lock().await;
            if let Some(worker) = swarm
                .workers
                .iter_mut()
                .find(|worker| worker.name == worker_name)
            {
                worker.changed_files = changes;
                worker.change_notice = notice;
            }
        }
        if handle.closed.load(Ordering::SeqCst) {
            return;
        }

        // Finalize turn state.
        match turn_outcome {
            Ok(TurnFinish::Completed { reply_text }) => {
                if handle.is_turn_cancelled(expected_gen) {
                    return;
                }
                let reply = {
                    let guard = swarm_arc.lock().await;
                    let worker = guard
                        .workers
                        .iter()
                        .find(|w| w.name == worker_name)
                        .unwrap();
                    reply_text
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .or_else(|| current_worker_reply(worker))
                        .map(str::to_owned)
                };
                let posted = handle
                    .posted_report
                    .lock()
                    .unwrap()
                    .take()
                    .filter(|report| {
                        parse_board_tags(report).iter().any(|tag| tag == "RESULT")
                            || reply.as_deref().is_none_or(|s| {
                                parse_board_tags(s).iter().any(|tag| tag == "QUESTION")
                            })
                    });
                let summary = if let Some(report) = posted {
                    report
                } else {
                    let board_text = match reply.as_deref() {
                        None => {
                            "@coordinator [STATUS] 本轮已结束，助手未返回结果正文。".to_string()
                        }
                        Some(s) if !parse_board_tags(s).is_empty() => s.to_string(),
                        Some(s) if s.starts_with('@') => format!("[RESULT] {s}"),
                        Some(s) => format!("@coordinator [RESULT] {s}"),
                    };
                    if let Err(err) = self
                        .publish_board_message(
                            CollabPostBoardRequest {
                                swarm_id: swarm_id.clone(),
                                author: Some(worker_name.clone()),
                                text: board_text.clone(),
                                reply_to_seq: None,
                                wake_mentions: Some(true),
                            },
                            settings.clone(),
                            true,
                        )
                        .await
                    {
                        warn!(swarm = %swarm_id, worker = %worker_name, "failed to auto-post worker summary to board: {err}");
                    }
                    reply.unwrap_or(board_text)
                };
                let (updated_worker, last_seq) = {
                    let mut guard = swarm_arc.lock().await;
                    let Some(worker) = guard.workers.iter_mut().find(|w| w.name == worker_name)
                    else {
                        return;
                    };
                    if !matches!(worker.status.as_str(), "closed" | "cancelled") {
                        worker.status = handle.status_after_turn(expected_gen, "idle").into();
                    }
                    worker.last_summary = Some(truncate_chars(&summary, MAX_SUMMARY_CHARS));
                    worker.updated_at = now_rfc3339();
                    let updated = worker.clone();
                    let _ = self.disk_write_swarm(&mut guard);
                    (updated, guard.last_seq)
                };
                self.emit(CollabEvent::WorkerUpdated {
                    swarm_id: swarm_id.clone(),
                    worker: updated_worker,
                });
                self.notify_board(&swarm_id, last_seq, "worker");
            }
            Ok(TurnFinish::Cancelled) => {
                let (updated_worker, removed_perms, last_seq) = {
                    let mut guard = swarm_arc.lock().await;
                    let mut removed = Vec::new();
                    guard.pending_permissions.retain(|p| {
                        if p.worker_name == worker_name {
                            removed.push(p.id.clone());
                            false
                        } else {
                            true
                        }
                    });
                    for id in &removed {
                        self.inner.pending_permissions.remove(id);
                    }
                    let Some(worker) = guard.workers.iter_mut().find(|w| w.name == worker_name)
                    else {
                        return;
                    };
                    if worker.status != "closed" {
                        worker.status = handle.status_after_turn(expected_gen, "cancelled").into();
                        worker.updated_at = now_rfc3339();
                    }
                    let w_clone = worker.clone();
                    let _ = self.disk_write_swarm(&mut guard);
                    (w_clone, removed, guard.last_seq)
                };
                for request_id in removed_perms {
                    self.emit(CollabEvent::PermissionResolved {
                        swarm_id: swarm_id.clone(),
                        request_id,
                    });
                }
                self.emit(CollabEvent::WorkerUpdated {
                    swarm_id: swarm_id.clone(),
                    worker: updated_worker,
                });
                self.notify_board(&swarm_id, last_seq, "worker");
            }
            Err(err) => {
                if handle.is_turn_cancelled(expected_gen) {
                    return;
                }
                let is_auth = is_auth_required_error(&err);
                let status_str = if is_auth { "auth_required" } else { "failed" };
                let entry_kind = if is_auth { "auth_required" } else { "error" };
                let entry_title = if is_auth {
                    "需要登录认证"
                } else {
                    "Worker 执行失败"
                };
                let detail = err.to_string();

                let (updated_worker, new_entry, removed_perms, last_seq) = {
                    let mut guard = swarm_arc.lock().await;
                    let mut removed = Vec::new();
                    guard.pending_permissions.retain(|p| {
                        if p.worker_name == worker_name {
                            removed.push(p.id.clone());
                            false
                        } else {
                            true
                        }
                    });
                    for id in &removed {
                        self.inner.pending_permissions.remove(id);
                    }
                    let Some(worker) = guard.workers.iter_mut().find(|w| w.name == worker_name)
                    else {
                        return;
                    };
                    if worker.status == "closed" {
                        return;
                    }
                    worker.status = handle.status_after_turn(expected_gen, status_str).into();
                    worker.last_summary = Some(truncate_chars(&detail, 400));
                    let entry = push_worker_entry(
                        worker,
                        entry_kind,
                        Some(entry_title.into()),
                        Some(detail.clone()),
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                    );
                    worker.updated_at = now_rfc3339();
                    let w_clone = worker.clone();
                    let _ = self.disk_write_swarm(&mut guard);
                    (w_clone, entry, removed, guard.last_seq)
                };

                for request_id in removed_perms {
                    self.emit(CollabEvent::PermissionResolved {
                        swarm_id: swarm_id.clone(),
                        request_id,
                    });
                }
                self.emit(CollabEvent::WorkerEntry {
                    swarm_id: swarm_id.clone(),
                    worker_name: worker_name.clone(),
                    entry: new_entry,
                    append: false,
                });
                self.emit(CollabEvent::WorkerUpdated {
                    swarm_id: swarm_id.clone(),
                    worker: updated_worker,
                });
                self.notify_board(&swarm_id, last_seq, if is_auth { "auth" } else { "worker" });
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_acp_worker_turn(
        &self,
        swarm_id: &str,
        worker: &SwarmWorker,
        swarm_cwd: &str,
        handle: &Arc<LiveWorkerHandle>,
        role_contract: &str,
        user_message: &str,
        base_startup_context: Option<&str>,
        fork_fallback_context: Option<&str>,
        is_initial_turn: bool,
        expected_gen: u64,
        settings: &CollabRuntimeSettings,
    ) -> Result<TurnFinish> {
        let needs_new_session = worker.clear_on_new_task && !is_initial_turn;
        let mut live_session = handle.current_acp();

        // If `clear_on_new_task` is enabled on a follow-up turn, start a fresh ACP session on the live client.
        if needs_new_session {
            if let Some(existing) = live_session.take() {
                let _ = existing.client.session_close(&existing.session_id).await;
                let worker_mcp = self
                    .build_worker_acp_mcp_server(swarm_id, &worker.name, &worker.cwd, settings)
                    .await?;
                let additional_dirs = if worker.cwd != swarm_cwd {
                    vec![swarm_cwd.to_string()]
                } else {
                    Vec::new()
                };
                let info = existing
                    .client
                    .session_new(
                        &worker.cwd,
                        vec![worker_mcp],
                        additional_dirs,
                        Some(role_contract.to_string()),
                    )
                    .await
                    .map_err(Error::from)?;

                let worker_full_access = worker.full_access;
                let config_options = match apply_requested_acp_options(
                    &existing.client,
                    &info.session_id,
                    worker,
                    worker_full_access,
                    info.config_options,
                )
                .await
                {
                    Ok(options) => options,
                    Err(err) => {
                        handle.take_acp();
                        existing.abort_pumps();
                        existing.client.terminate_now();
                        return Err(err);
                    }
                };
                *handle.external_session_id.lock().unwrap() = Some(info.session_id.clone());
                self.update_worker_session_meta(
                    swarm_id,
                    &worker.name,
                    Some(info.session_id.clone()),
                    config_options,
                    None,
                )
                .await;

                let refreshed = Arc::new(LiveAcpSession {
                    client: existing.client.clone(),
                    session_id: info.session_id,
                    capabilities: existing.capabilities.clone(),
                    system_prompt_accepted: info.system_prompt_accepted,
                    update_tx: existing.update_tx.clone(),
                    flush_rx: existing.flush_rx.clone(),
                    next_flush_seq: AtomicU64::new(existing.next_flush_seq.load(Ordering::SeqCst)),
                    reply_text: existing.reply_text.clone(),
                    pump_tasks: StdMutex::new(
                        existing.pump_tasks.lock().unwrap().drain(..).collect(),
                    ),
                });
                handle.set_acp(refreshed.clone());
                live_session = Some(refreshed);
            }
        }

        let (session, origin) = match live_session {
            Some(existing) => (
                existing,
                if needs_new_session {
                    AcpSessionOrigin::Fresh
                } else {
                    AcpSessionOrigin::Resumed
                },
            ),
            None => {
                self.spawn_and_init_acp_session(
                    swarm_id,
                    worker,
                    swarm_cwd,
                    handle,
                    role_contract,
                    is_initial_turn,
                    settings,
                )
                .await?
            }
        };

        if handle.is_turn_cancelled(expected_gen) {
            return Ok(TurnFinish::Cancelled);
        }

        let prompt_text = if origin == AcpSessionOrigin::Resumed {
            format_turn_prompt(None, user_message, None)
        } else {
            let previous_summary = (!is_initial_turn && !needs_new_session)
                .then(|| {
                    worker
                        .last_summary
                        .as_deref()
                        .map(|s| format!("Your previous result:\n{s}"))
                })
                .flatten();
            let extra = if origin == AcpSessionOrigin::Fresh {
                fork_fallback_context.or(previous_summary.as_deref())
            } else {
                None
            };
            let context = combine_startup_context(base_startup_context, extra);
            format_turn_prompt(
                (!session.system_prompt_accepted).then_some(role_contract),
                user_message,
                context.as_deref(),
            )
        };

        session.reply_text.lock().unwrap().clear();
        let prompt_res = tokio::time::timeout(
            ACP_TURN_TIMEOUT,
            session.client.session_prompt(
                &session.session_id,
                vec![json!({ "type": "text", "text": prompt_text })],
            ),
        )
        .await;

        let result = match prompt_res {
            Ok(Ok(res)) => res,
            Ok(Err(acp_err)) => {
                if matches!(
                    acp_err,
                    AcpError::Closed { .. } | AcpError::Io(_) | AcpError::AuthRequired { .. }
                ) {
                    if let Some(dead) = handle.take_acp() {
                        dead.client.terminate_now();
                        dead.abort_pumps();
                    }
                }
                return Err(Error::from(acp_err));
            }
            Err(_) => {
                let _ = session.client.session_cancel(&session.session_id);
                return Err(Error::Other(format!(
                    "ACP worker '{}' turn timed out after {}s",
                    worker.name,
                    ACP_TURN_TIMEOUT.as_secs()
                )));
            }
        };

        // Deterministic FIFO barrier: ensure every `session/update` emitted during
        // `session/prompt` has been applied to `SwarmSession` before finalizing!
        session.wait_for_updates_flush().await?;

        if result.stop_reason == "cancelled" || handle.is_turn_cancelled(expected_gen) {
            return Ok(TurnFinish::Cancelled);
        }

        let reply_text = std::mem::take(&mut *session.reply_text.lock().unwrap());
        Ok(TurnFinish::Completed {
            reply_text: Some(reply_text),
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn spawn_and_init_acp_session(
        &self,
        swarm_id: &str,
        worker: &SwarmWorker,
        swarm_cwd: &str,
        handle: &Arc<LiveWorkerHandle>,
        role_contract: &str,
        is_initial_turn: bool,
        settings: &CollabRuntimeSettings,
    ) -> Result<(Arc<LiveAcpSession>, AcpSessionOrigin)> {
        let worker_mcp = self
            .build_worker_acp_mcp_server(swarm_id, &worker.name, &worker.cwd, settings)
            .await?;

        let worker_full_access = worker.full_access;
        let launch_cfg = build_acp_launch_config(&handle.launch, &worker.cwd, worker_full_access);

        let (update_tx, update_rx) = mpsc::unbounded_channel();
        let (perm_tx, perm_rx) = mpsc::unbounded_channel();
        let (flush_tx, flush_rx) = watch::channel(0u64);

        let client = Arc::new(
            AcpClient::spawn(launch_cfg, update_tx.clone(), perm_tx).map_err(Error::from)?,
        );

        let reply_text = Arc::new(StdMutex::new(String::new()));
        let update_pump = self.spawn_acp_update_pump(
            swarm_id.to_string(),
            worker.name.clone(),
            update_rx,
            flush_tx,
            reply_text.clone(),
        );
        let perm_pump = self.spawn_acp_permission_pump(
            swarm_id.to_string(),
            worker.name.clone(),
            worker.permission_policy.clone(),
            worker.write_allowed,
            client.clone(),
            perm_rx,
        );

        let init = match client.initialize().await {
            Ok(init) => init,
            Err(err) => {
                update_pump.abort();
                perm_pump.abort();
                return Err(Error::from(err));
            }
        };

        // 1) Attempt native ACP `session/fork` on initial turn when requested & supported.
        let fork_source = if is_initial_turn {
            handle.fork_source_session.clone()
        } else {
            None
        };
        let mut session_choice: Option<(String, Vec<WorkerConfigOption>, bool)> = None;
        let mut origin = AcpSessionOrigin::Fresh;
        if let Some((src_provider, src_sid)) = fork_source {
            if src_provider == worker.provider && init.capabilities.supports_fork {
                match client
                    .session_fork(&src_sid, &worker.cwd, vec![worker_mcp.clone()])
                    .await
                {
                    Ok(info) => {
                        session_choice = Some((
                            info.session_id,
                            info.config_options,
                            info.system_prompt_accepted,
                        ));
                        origin = AcpSessionOrigin::Forked;
                    }
                    Err(err) => {
                        warn!(
                            swarm = %swarm_id,
                            worker = %worker.name,
                            source_session = %src_sid,
                            "ACP session/fork failed, falling back to session/new + structured handoff: {err}"
                        );
                    }
                }
            } else {
                debug!(
                    swarm = %swarm_id,
                    worker = %worker.name,
                    src_provider = %src_provider,
                    worker_provider = %worker.provider,
                    supports_fork = init.capabilities.supports_fork,
                    "ACP native session/fork not applicable; using structured fork fallback"
                );
            }
        }

        // 2) Attempt resume if we have a persisted session ID and agent supports resume.
        if session_choice.is_none() {
            let prev_sid = handle.external_session_id.lock().unwrap().clone();
            if let Some(sid) = prev_sid {
                if !worker.clear_on_new_task && init.capabilities.supports_resume {
                    if client
                        .session_resume(&sid, &worker.cwd, vec![worker_mcp.clone()])
                        .await
                        .is_ok()
                    {
                        session_choice = Some((sid, worker.config_options.clone(), false));
                        origin = AcpSessionOrigin::Resumed;
                    }
                }
            }
        }

        let (session_id, initial_options, system_prompt_accepted) = match session_choice {
            Some(info) => info,
            None => {
                let additional_dirs = if worker.cwd != swarm_cwd {
                    vec![swarm_cwd.to_string()]
                } else {
                    Vec::new()
                };
                match client
                    .session_new(
                        &worker.cwd,
                        vec![worker_mcp],
                        additional_dirs,
                        Some(role_contract.to_string()),
                    )
                    .await
                {
                    Ok(info) => (
                        info.session_id,
                        info.config_options,
                        info.system_prompt_accepted,
                    ),
                    Err(err) => {
                        update_pump.abort();
                        perm_pump.abort();
                        return Err(Error::from(err));
                    }
                }
            }
        };

        let config_options = match apply_requested_acp_options(
            &client,
            &session_id,
            worker,
            worker_full_access,
            initial_options,
        )
        .await
        {
            Ok(options) => options,
            Err(err) => {
                update_pump.abort();
                perm_pump.abort();
                client.terminate_now();
                return Err(err);
            }
        };

        *handle.external_session_id.lock().unwrap() = Some(session_id.clone());
        self.update_worker_session_meta(
            swarm_id,
            &worker.name,
            Some(session_id.clone()),
            config_options,
            (is_initial_turn && worker.context_mode.as_deref() == Some("fork"))
                .then_some(origin == AcpSessionOrigin::Forked),
        )
        .await;

        let live = Arc::new(LiveAcpSession {
            client,
            session_id,
            capabilities: init.capabilities,
            system_prompt_accepted,
            update_tx,
            flush_rx,
            next_flush_seq: AtomicU64::new(1),
            reply_text,
            pump_tasks: StdMutex::new(vec![update_pump, perm_pump]),
        });
        handle.set_acp(live.clone());
        Ok((live, origin))
    }

    async fn build_worker_acp_mcp_server(
        &self,
        swarm_id: &str,
        worker_name: &str,
        worker_cwd: &str,
        settings: &CollabRuntimeSettings,
    ) -> Result<AcpMcpServer> {
        let exe = std::env::current_exe()?;
        let env = self
            .mint_worker_env(swarm_id, worker_name, worker_cwd, settings)
            .await?;
        Ok(AcpMcpServer::stdio(
            crate::collab::COLLAB_MCP_SERVER_NAME,
            exe.display().to_string(),
            vec!["--collab-mcp-server".into()],
            env,
        ))
    }

    fn spawn_acp_update_pump(
        &self,
        swarm_id: String,
        worker_name: String,
        mut update_rx: mpsc::UnboundedReceiver<AcpUpdateEvent>,
        flush_tx: watch::Sender<u64>,
        reply_text: Arc<StdMutex<String>>,
    ) -> JoinHandle<()> {
        let broker = self.clone();
        tokio::spawn(async move {
            let mut updates_since_persist: usize = 0;
            while let Some(event) = update_rx.recv().await {
                if let AcpUpdateEvent::Unknown {
                    ref update_type,
                    ref raw,
                    ..
                } = event
                {
                    if update_type == FLUSH_UPDATE_TYPE {
                        if let Some(seq) = raw.as_u64() {
                            let _ = flush_tx.send(seq);
                        }
                        continue;
                    }
                }
                broker
                    .apply_acp_update(
                        &swarm_id,
                        &worker_name,
                        event,
                        &mut updates_since_persist,
                        &reply_text,
                    )
                    .await;
            }
        })
    }

    async fn apply_acp_update(
        &self,
        swarm_id: &str,
        worker_name: &str,
        event: AcpUpdateEvent,
        updates_since_persist: &mut usize,
        reply_text: &StdMutex<String>,
    ) {
        let Ok(swarm_arc) = self.get_or_load_swarm(swarm_id).await else {
            return;
        };

        let mut emitted_entries: Vec<(NormalizedEntry, bool)> = Vec::new();
        let mut emitted_worker: Option<SwarmWorker> = None;

        {
            let mut guard = swarm_arc.lock().await;
            let Some(worker) = guard.workers.iter_mut().find(|w| w.name == worker_name) else {
                return;
            };

            let mut should_persist = false;
            match event {
                AcpUpdateEvent::AgentMessageChunk { text, .. } => {
                    if !text.is_empty() {
                        let (entry, append) = append_or_push_text_entry(worker, "message", &text);
                        let mut reply = reply_text.lock().unwrap();
                        if append {
                            reply.push_str(&text);
                        } else {
                            *reply = text;
                        }
                        emitted_entries.push((entry, append));
                        *updates_since_persist += 1;
                        if *updates_since_persist >= 24 {
                            should_persist = true;
                        }
                    }
                }
                AcpUpdateEvent::AgentThoughtChunk { text, .. } => {
                    if !text.is_empty() {
                        let (entry, append) = append_or_push_text_entry(worker, "thought", &text);
                        emitted_entries.push((entry, append));
                        *updates_since_persist += 1;
                        if *updates_since_persist >= 24 {
                            should_persist = true;
                        }
                    }
                }
                AcpUpdateEvent::ToolCall {
                    tool_call_id,
                    title,
                    tool_kind,
                    status,
                    raw_input,
                    diffs,
                    ..
                } => {
                    let input_preview = raw_input.map(|v| {
                        truncate_chars(&serde_json::to_string(&v).unwrap_or_default(), 2000)
                    });
                    let entry = upsert_tool_call_entry(
                        worker,
                        &tool_call_id,
                        Some(title),
                        tool_kind,
                        status.or_else(|| Some("in_progress".into())),
                        input_preview,
                    );
                    emitted_entries.push((entry, false));
                    for diff in diffs {
                        let diff_entry = push_worker_entry(
                            worker,
                            "diff",
                            Some(diff.path.clone()),
                            None,
                            Some(tool_call_id.clone()),
                            Some("edit".into()),
                            Some("completed".into()),
                            Some(diff.path),
                            diff.old_text,
                            diff.new_text,
                        );
                        emitted_entries.push((diff_entry, false));
                    }
                    should_persist = true;
                }
                AcpUpdateEvent::ToolCallUpdate {
                    tool_call_id,
                    title,
                    tool_kind,
                    status,
                    text,
                    diffs,
                    raw_output,
                    ..
                } => {
                    let output_text = text.or_else(|| {
                        raw_output.map(|v| {
                            truncate_chars(&serde_json::to_string(&v).unwrap_or_default(), 4000)
                        })
                    });
                    let entry = upsert_tool_call_entry(
                        worker,
                        &tool_call_id,
                        title,
                        tool_kind,
                        status,
                        output_text,
                    );
                    emitted_entries.push((entry, false));
                    for diff in diffs {
                        let diff_entry = push_worker_entry(
                            worker,
                            "diff",
                            Some(diff.path.clone()),
                            None,
                            Some(tool_call_id.clone()),
                            Some("edit".into()),
                            Some("completed".into()),
                            Some(diff.path),
                            diff.old_text,
                            diff.new_text,
                        );
                        emitted_entries.push((diff_entry, false));
                    }
                    should_persist = true;
                }
                AcpUpdateEvent::Plan { entries, .. } => {
                    let formatted = entries
                        .iter()
                        .map(|item| {
                            let st = item.status.as_deref().unwrap_or("pending");
                            format!("[{st}] {}", item.content)
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    if !formatted.is_empty() {
                        let entry = push_worker_entry(
                            worker,
                            "plan",
                            Some("执行计划".into()),
                            Some(formatted),
                            None,
                            None,
                            None,
                            None,
                            None,
                            None,
                        );
                        emitted_entries.push((entry, false));
                        should_persist = true;
                    }
                }
                AcpUpdateEvent::ConfigOptionUpdate { config_options, .. } => {
                    if !config_options.is_empty() {
                        for opt in &config_options {
                            apply_config_field_to_worker(worker, &opt.id, &opt.current_value);
                        }
                        worker.config_options = config_options;
                        worker.updated_at = now_rfc3339();
                        emitted_worker = Some(worker.clone());
                        should_persist = true;
                    }
                }
                AcpUpdateEvent::UsageUpdate { usage, .. } => {
                    worker.usage = Some(usage);
                    worker.updated_at = now_rfc3339();
                    emitted_worker = Some(worker.clone());
                    should_persist = true;
                }
                AcpUpdateEvent::SessionInfoUpdate { .. } | AcpUpdateEvent::Unknown { .. } => {}
            }

            if should_persist {
                *updates_since_persist = 0;
                let _ = self.disk_write_swarm(&mut guard);
            }
        }

        for (entry, append) in emitted_entries {
            self.emit(CollabEvent::WorkerEntry {
                swarm_id: swarm_id.to_string(),
                worker_name: worker_name.to_string(),
                entry,
                append,
            });
        }
        if let Some(worker) = emitted_worker {
            self.emit(CollabEvent::WorkerUpdated {
                swarm_id: swarm_id.to_string(),
                worker,
            });
        }
    }

    fn spawn_acp_permission_pump(
        &self,
        swarm_id: String,
        worker_name: String,
        permission_policy: String,
        write_allowed: bool,
        client: Arc<AcpClient>,
        mut perm_rx: mpsc::UnboundedReceiver<AcpPermissionRequest>,
    ) -> JoinHandle<()> {
        let broker = self.clone();
        tokio::spawn(async move {
            while let Some(req) = perm_rx.recv().await {
                if let Some(allow) =
                    automatic_permission(&permission_policy, write_allowed, req.kind.as_deref())
                {
                    let kinds = if allow {
                        ["allow_once", "allow_always"]
                    } else {
                        ["reject_once", "reject_always"]
                    };
                    let chosen = kinds
                        .into_iter()
                        .find_map(|kind| req.options.iter().find(|option| option.kind == kind))
                        .map(|option| option.option_id.as_str());
                    let _ = client.respond_permission(&req.request_id, chosen, chosen.is_none());
                    continue;
                }

                // `ask_user` policy: surface to UI + Coordinator and wait for `resolve_permission`.
                let pending = PendingPermissionRequest {
                    id: req.request_id.clone(),
                    swarm_id: swarm_id.clone(),
                    worker_name: worker_name.clone(),
                    tool_call_id: req.tool_call_id.clone(),
                    title: req.title.clone(),
                    kind: req.kind.clone(),
                    raw_input: req.raw_input.clone(),
                    options: req.options.clone(),
                    created_at: now_rfc3339(),
                };

                broker
                    .inner
                    .pending_permissions
                    .insert(pending.id.clone(), (swarm_id.clone(), worker_name.clone()));

                let Ok(swarm_arc) = broker.get_or_load_swarm(&swarm_id).await else {
                    let _ = client.respond_permission(&req.request_id, None, true);
                    continue;
                };

                let (updated_worker, last_seq) = {
                    let mut guard = swarm_arc.lock().await;
                    guard.pending_permissions.push(pending.clone());
                    let mut w_clone = None;
                    if let Some(worker) = guard.workers.iter_mut().find(|w| w.name == worker_name) {
                        worker.status = "waiting_permission".into();
                        worker.updated_at = now_rfc3339();
                        w_clone = Some(worker.clone());
                    }
                    let _ = broker.disk_write_swarm(&mut guard);
                    (w_clone, guard.last_seq)
                };

                broker.emit(CollabEvent::PermissionRequested {
                    swarm_id: swarm_id.clone(),
                    request: pending,
                });
                if let Some(worker) = updated_worker {
                    broker.emit(CollabEvent::WorkerUpdated {
                        swarm_id: swarm_id.clone(),
                        worker,
                    });
                }
                broker.notify_board(&swarm_id, last_seq, "permission");
            }
        })
    }

    // -----------------------------------------------------------------------
    // Native CLI Streaming Worker Engine (Codex / Claude / OpenCode)
    // -----------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    async fn run_native_worker_turn(
        &self,
        swarm_id: &str,
        worker: &SwarmWorker,
        handle: &Arc<LiveWorkerHandle>,
        role_contract: &str,
        user_message: &str,
        base_startup_context: Option<&str>,
        fork_fallback_context: Option<&str>,
        is_initial_turn: bool,
        expected_gen: u64,
    ) -> Result<TurnFinish> {
        let prev_sid = if worker.clear_on_new_task {
            None
        } else {
            handle.external_session_id.lock().unwrap().clone()
        };

        let fork_source = if is_initial_turn && prev_sid.is_none() {
            handle.fork_source_session.clone()
        } else {
            None
        };
        let mut fork_sid = match (handle.launch.protocol.as_str(), fork_source) {
            ("native_claude", Some((src_provider, sid)))
                if src_provider == "claude" && !sid.trim().is_empty() =>
            {
                Some(sid)
            }
            ("native_codex", Some((src_provider, sid)))
                if src_provider == "codex" && !sid.trim().is_empty() =>
            {
                Some(sid)
            }
            _ => None,
        };
        loop {
            if handle.is_turn_cancelled(expected_gen) {
                return Ok(TurnFinish::Cancelled);
            }
            let effective_startup_context = combine_startup_context(
                base_startup_context,
                fork_sid
                    .is_none()
                    .then_some(fork_fallback_context)
                    .flatten(),
            );
            let prompt_text = if is_initial_turn || prev_sid.is_none() {
                format_turn_prompt(
                    Some(role_contract),
                    user_message,
                    effective_startup_context.as_deref(),
                )
            } else {
                format_turn_prompt(None, user_message, None)
            };

            let preset_claude_sid = if handle.launch.protocol == "native_claude"
                && prev_sid.is_none()
                && fork_sid.is_none()
            {
                Some(Uuid::new_v4().to_string())
            } else {
                None
            };
            let worker_full_access = worker.full_access;
            let args = build_native_worker_args(
                &handle.launch.protocol,
                worker,
                prev_sid.as_deref(),
                fork_sid.as_deref(),
                worker_full_access,
                preset_claude_sid.as_deref(),
            )?;

            if let Some(sid) = &preset_claude_sid {
                handle.record_claude_session(sid);
            }
            let forked = (is_initial_turn && worker.context_mode.as_deref() == Some("fork"))
                .then_some(fork_sid.is_some());
            match self
                .run_native_attempt(
                    swarm_id,
                    worker,
                    handle,
                    &args,
                    prompt_text,
                    fork_sid.as_deref(),
                    forked,
                    expected_gen,
                )
                .await?
            {
                NativeAttempt::ForkRejected => fork_sid = None,
                NativeAttempt::Finished(finish) => return Ok(finish),
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_native_attempt(
        &self,
        swarm_id: &str,
        worker: &SwarmWorker,
        handle: &Arc<LiveWorkerHandle>,
        args: &[String],
        prompt_text: String,
        fork_source: Option<&str>,
        forked: Option<bool>,
        expected_gen: u64,
    ) -> Result<NativeAttempt> {
        let (program, resolved_args) = resolve_spawn_command(&handle.launch.executable, args);
        let mut cmd = Command::new(&program);
        cmd.args(&resolved_args)
            .current_dir(&worker.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        for key in PARENT_HOST_ENV_KEYS {
            cmd.env_remove(key);
        }
        for (k, v) in &handle.launch.env {
            cmd.env(k, v);
        }
        #[cfg(unix)]
        cmd.process_group(0);
        hide_tokio_window(&mut cmd);

        let mut child = cmd.spawn().map_err(|err| {
            Error::Other(format!("spawn native worker {}: {err}", worker.provider))
        })?;
        let tree = ProcessTree::attach(&child)?;

        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| Error::Other("failed to capture native worker stdin".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| Error::Other("failed to capture native worker stdout".into()))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| Error::Other("failed to capture native worker stderr".into()))?;

        let (stop_tx, stop_rx) = watch::channel(false);
        *handle.native_cancel.lock().unwrap() = Some(stop_tx.clone());
        if handle.is_turn_cancelled(expected_gen) {
            let _ = stop_tx.send(true);
        }

        // Write prompt via stdin and close stdin cleanly so CLI executes immediately.
        let prompt_bytes = prompt_text.into_bytes();
        let stdin_task = tokio::spawn(async move {
            let _ = stdin.write_all(&prompt_bytes).await;
            let _ = stdin.write_all(b"\n").await;
            let _ = stdin.flush().await;
            let _ = stdin.shutdown().await;
        });

        let stderr_task = tokio::spawn(async move {
            let mut reader = BufReader::new(stderr);
            let mut lines = Vec::new();
            while let Ok(Some(line)) = read_bounded_ndjson_line(&mut reader, 256 * 1024).await {
                let trimmed = line.trim();
                if !trimmed.is_empty() && lines.len() < 80 {
                    lines.push(trimmed.to_string());
                }
            }
            lines.join("\n")
        });

        let broker = self.clone();
        let sw_id = swarm_id.to_string();
        let w_name = worker.name.clone();
        let handle_for_out = handle.clone();
        let source = fork_source.map(str::to_owned);

        let stdout_task = tokio::spawn(async move {
            let mut reader = BufReader::new(stdout);
            let mut final_result_text: Option<String> = None;
            let mut saw_activity = false;
            let mut fork_rejected = false;
            while let Some(line) =
                read_bounded_ndjson_line(&mut reader, MAX_BROKER_FRAME_BYTES).await?
            {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let parsed = serde_json::from_str::<Value>(trimmed).ok();
                if source.is_some()
                    && handle_for_out.launch.protocol == "native_claude"
                    && parsed.as_ref().is_some_and(claude_fork_target_missing)
                {
                    fork_rejected = true;
                    continue;
                }
                saw_activity = true;
                if let Some(res_text) = broker
                    .apply_native_stdout_line(
                        &sw_id,
                        &w_name,
                        &handle_for_out,
                        trimmed,
                        parsed,
                        forked,
                    )
                    .await
                {
                    final_result_text = Some(res_text);
                }
            }
            Ok::<_, Error>((final_result_text, saw_activity, fork_rejected))
        });

        let sup_res =
            tokio::time::timeout(NATIVE_TURN_TIMEOUT, supervise_child(child, stop_rx, tree)).await;
        *handle.native_cancel.lock().unwrap() = None;

        let _ = stdin_task.await;
        let stdout_result = stdout_task.await;
        let stderr_text = stderr_task.await.unwrap_or_default();

        if handle.is_turn_cancelled(expected_gen) {
            return Ok(NativeAttempt::Finished(TurnFinish::Cancelled));
        }

        let status = match sup_res {
            Ok(Ok(status)) => status,
            Ok(Err(err)) => {
                return Err(Error::Other(format!(
                    "native worker '{}' wait error: {err}",
                    worker.name
                )));
            }
            Err(_) => {
                let _ = stop_tx.send(true);
                return Err(Error::Other(format!(
                    "native worker '{}' timed out after {}s",
                    worker.name,
                    NATIVE_TURN_TIMEOUT.as_secs()
                )));
            }
        };

        let (result_text, saw_activity, fork_rejected) =
            stdout_result.map_err(|err| Error::Other(format!("native worker stdout: {err}")))??;
        let exit_code = status.code().unwrap_or(-1);
        if exit_code != 0 {
            if let Some(sid) = fork_source {
                if !saw_activity
                    && (fork_rejected
                        || native_fork_startup_error(&handle.launch.protocol, sid, &stderr_text))
                {
                    return Ok(NativeAttempt::ForkRejected);
                }
            }
            let err_tail = if stderr_text.trim().is_empty() {
                format!("{} CLI exited with code {exit_code}", worker.provider)
            } else {
                format!(
                    "{} CLI exited with code {exit_code}: {}",
                    worker.provider,
                    truncate_chars(stderr_text.trim(), 500)
                )
            };
            return Err(Error::Other(err_tail));
        }

        if fork_source.is_some() && handle.external_session_id.lock().unwrap().is_none() {
            return Err(Error::Other(
                "native fork did not report a distinct child session".into(),
            ));
        }
        Ok(NativeAttempt::Finished(TurnFinish::Completed {
            reply_text: result_text,
        }))
    }

    async fn apply_native_stdout_line(
        &self,
        swarm_id: &str,
        worker_name: &str,
        handle: &Arc<LiveWorkerHandle>,
        line: &str,
        parsed: Option<Value>,
        forked: Option<bool>,
    ) -> Option<String> {
        let Ok(swarm_arc) = self.get_or_load_swarm(swarm_id).await else {
            return None;
        };
        let protocol = handle.launch.protocol.as_str();

        let mut new_entries: Vec<(NormalizedEntry, bool)> = Vec::new();
        let mut updated_worker: Option<SwarmWorker> = None;
        let mut result_text: Option<String> = None;

        {
            let mut guard = swarm_arc.lock().await;
            let Some(worker) = guard.workers.iter_mut().find(|w| w.name == worker_name) else {
                return None;
            };

            if let Some(event) = parsed.as_ref() {
                let sid = match (protocol, event["type"].as_str()) {
                    ("native_codex", Some("thread.started")) => event["thread_id"].as_str(),
                    ("native_claude", Some("system")) if event["subtype"] == "init" => {
                        event["session_id"].as_str()
                    }
                    ("native_claude", Some("result")) if event["is_error"] != true => {
                        event["session_id"].as_str()
                    }
                    ("native_opencode", _) => event
                        .get("sessionID")
                        .or_else(|| event.get("sessionId"))
                        .or_else(|| event.get("session_id"))
                        .and_then(Value::as_str),
                    _ => None,
                };
                let child_sid = sid.filter(|s| {
                    !s.is_empty()
                        && (protocol != "native_claude" || Uuid::parse_str(s).is_ok())
                        && !handle
                            .fork_source_session
                            .as_ref()
                            .is_some_and(|(provider, source)| {
                                provider == &worker.provider && s.eq_ignore_ascii_case(source)
                            })
                });
                if let Some(sid) = child_sid {
                    if protocol == "native_claude" {
                        handle.record_claude_session(sid);
                    }
                    if worker.external_session_id.as_deref() != Some(sid)
                        || (forked.is_some() && worker.forked != forked)
                    {
                        *handle.external_session_id.lock().unwrap() = Some(sid.to_string());
                        worker.external_session_id = Some(sid.to_string());
                        if forked.is_some() {
                            worker.forked = forked;
                        }
                        updated_worker = Some(worker.clone());
                    }
                }
            }
            match (protocol, parsed) {
                ("native_codex", Some(val)) => {
                    let ev_type = val.get("type").and_then(Value::as_str).unwrap_or("");
                    match ev_type {
                        "item.completed" | "item.updated" | "item.started" => {
                            if let Some(item) = val.get("item") {
                                let item_type =
                                    item.get("type").and_then(Value::as_str).unwrap_or("");
                                let item_id = item
                                    .get("id")
                                    .and_then(Value::as_str)
                                    .unwrap_or("codex-item");
                                match item_type {
                                    "agent_message" => {
                                        if let Some(text) = item.get("text").and_then(Value::as_str)
                                        {
                                            if !text.trim().is_empty() {
                                                let entry = push_worker_entry(
                                                    worker,
                                                    "message",
                                                    None,
                                                    Some(text.to_string()),
                                                    None,
                                                    None,
                                                    None,
                                                    None,
                                                    None,
                                                    None,
                                                );
                                                new_entries.push((entry, false));
                                                result_text = Some(text.to_string());
                                            }
                                        }
                                    }
                                    "reasoning" => {
                                        if let Some(text) = item.get("text").and_then(Value::as_str)
                                        {
                                            if !text.trim().is_empty() {
                                                let entry = push_worker_entry(
                                                    worker,
                                                    "thought",
                                                    None,
                                                    Some(text.to_string()),
                                                    None,
                                                    None,
                                                    None,
                                                    None,
                                                    None,
                                                    None,
                                                );
                                                new_entries.push((entry, false));
                                            }
                                        }
                                    }
                                    "command_execution" | "file_change" | "mcp_tool_call" => {
                                        let title = item
                                            .get("command")
                                            .or_else(|| item.get("tool"))
                                            .and_then(Value::as_str)
                                            .unwrap_or(item_type)
                                            .to_string();
                                        let status = item
                                            .get("status")
                                            .and_then(Value::as_str)
                                            .map(str::to_string)
                                            .or_else(|| {
                                                Some(if ev_type == "item.completed" {
                                                    "completed".into()
                                                } else {
                                                    "in_progress".into()
                                                })
                                            });
                                        let output = item
                                            .get("aggregated_output")
                                            .and_then(Value::as_str)
                                            .map(|s| truncate_chars(s, 3000));
                                        let entry = upsert_tool_call_entry(
                                            worker,
                                            item_id,
                                            Some(title),
                                            Some(item_type.into()),
                                            status,
                                            output,
                                        );
                                        new_entries.push((entry, false));
                                    }
                                    _ => {}
                                }
                            }
                        }
                        "turn.completed" => {
                            if let Some(usage) = val.get("usage") {
                                let input = usage
                                    .get("input_tokens")
                                    .and_then(Value::as_u64)
                                    .unwrap_or(0);
                                let output = usage
                                    .get("output_tokens")
                                    .and_then(Value::as_u64)
                                    .unwrap_or(0);
                                worker.usage = Some(WorkerUsage {
                                    used_tokens: input + output,
                                    context_size: None,
                                });
                                updated_worker = Some(worker.clone());
                            }
                        }
                        "error" => {
                            if let Some(msg) = val.get("message").and_then(Value::as_str) {
                                let entry = push_worker_entry(
                                    worker,
                                    "error",
                                    Some("Codex Error".into()),
                                    Some(msg.to_string()),
                                    None,
                                    None,
                                    None,
                                    None,
                                    None,
                                    None,
                                );
                                new_entries.push((entry, false));
                            }
                        }
                        _ => {}
                    }
                }
                ("native_claude", Some(val)) => {
                    let ev_type = val.get("type").and_then(Value::as_str).unwrap_or("");
                    match ev_type {
                        "assistant" => {
                            if let Some(blocks) =
                                val.pointer("/message/content").and_then(Value::as_array)
                            {
                                for block in blocks {
                                    let btype =
                                        block.get("type").and_then(Value::as_str).unwrap_or("");
                                    match btype {
                                        "thinking" => {
                                            if let Some(t) =
                                                block.get("thinking").and_then(Value::as_str)
                                            {
                                                if !t.trim().is_empty() {
                                                    let entry = push_worker_entry(
                                                        worker,
                                                        "thought",
                                                        None,
                                                        Some(t.to_string()),
                                                        None,
                                                        None,
                                                        None,
                                                        None,
                                                        None,
                                                        None,
                                                    );
                                                    new_entries.push((entry, false));
                                                }
                                            }
                                        }
                                        "text" => {
                                            if let Some(t) =
                                                block.get("text").and_then(Value::as_str)
                                            {
                                                if !t.trim().is_empty() {
                                                    let entry = push_worker_entry(
                                                        worker,
                                                        "message",
                                                        None,
                                                        Some(t.to_string()),
                                                        None,
                                                        None,
                                                        None,
                                                        None,
                                                        None,
                                                        None,
                                                    );
                                                    new_entries.push((entry, false));
                                                    result_text = Some(t.to_string());
                                                }
                                            }
                                        }
                                        "tool_use" => {
                                            let tid = block
                                                .get("id")
                                                .and_then(Value::as_str)
                                                .unwrap_or("tool");
                                            let name = block
                                                .get("name")
                                                .and_then(Value::as_str)
                                                .unwrap_or("tool")
                                                .to_string();
                                            let input_str = block.get("input").map(|v| {
                                                truncate_chars(
                                                    &serde_json::to_string(v).unwrap_or_default(),
                                                    2000,
                                                )
                                            });
                                            let entry = upsert_tool_call_entry(
                                                worker,
                                                tid,
                                                Some(name),
                                                Some("tool".into()),
                                                Some("in_progress".into()),
                                                input_str,
                                            );
                                            new_entries.push((entry, false));
                                        }
                                        _ => {}
                                    }
                                }
                            }
                        }
                        "user" => {
                            if let Some(blocks) =
                                val.pointer("/message/content").and_then(Value::as_array)
                            {
                                for block in blocks {
                                    if block.get("type").and_then(Value::as_str)
                                        == Some("tool_result")
                                    {
                                        if let Some(tid) =
                                            block.get("tool_use_id").and_then(Value::as_str)
                                        {
                                            let is_err = block
                                                .get("is_error")
                                                .and_then(Value::as_bool)
                                                .unwrap_or(false);
                                            let entry = upsert_tool_call_entry(
                                                worker,
                                                tid,
                                                None,
                                                None,
                                                Some(if is_err {
                                                    "failed".into()
                                                } else {
                                                    "completed".into()
                                                }),
                                                None,
                                            );
                                            new_entries.push((entry, false));
                                        }
                                    }
                                }
                            }
                        }
                        "result" => {
                            if let Some(res) = val.get("result").and_then(Value::as_str) {
                                if !res.trim().is_empty() {
                                    result_text = Some(res.to_string());
                                }
                            }
                            if let Some(usage) = val.get("usage") {
                                let input = usage
                                    .get("input_tokens")
                                    .and_then(Value::as_u64)
                                    .unwrap_or(0);
                                let output = usage
                                    .get("output_tokens")
                                    .and_then(Value::as_u64)
                                    .unwrap_or(0);
                                if input + output > 0 {
                                    worker.usage = Some(WorkerUsage {
                                        used_tokens: input + output,
                                        context_size: None,
                                    });
                                }
                            }
                            updated_worker = Some(worker.clone());
                        }
                        _ => {}
                    }
                }
                ("native_opencode", Some(val)) => {
                    let ev_type = val.get("type").and_then(Value::as_str).unwrap_or("");
                    if let Some(text) = val
                        .pointer("/part/text")
                        .or_else(|| val.get("text"))
                        .and_then(Value::as_str)
                    {
                        if !text.trim().is_empty() {
                            let kind = if ev_type.contains("reason") || ev_type.contains("think") {
                                "thought"
                            } else {
                                "message"
                            };
                            let (entry, append) = append_or_push_text_entry(worker, kind, text);
                            new_entries.push((entry, append));
                            if kind == "message" {
                                result_text = Some(text.to_string());
                            }
                        }
                    } else if ev_type == "tool_use" || ev_type == "tool" {
                        let tid = val
                            .pointer("/part/callID")
                            .or_else(|| val.get("id"))
                            .and_then(Value::as_str)
                            .unwrap_or("opencode-tool");
                        let title = val
                            .pointer("/part/tool")
                            .or_else(|| val.get("tool"))
                            .and_then(Value::as_str)
                            .unwrap_or("tool")
                            .to_string();
                        let entry = upsert_tool_call_entry(
                            worker,
                            tid,
                            Some(title),
                            Some("tool".into()),
                            Some("completed".into()),
                            None,
                        );
                        new_entries.push((entry, false));
                    }
                }
                (_, None) => {
                    // Fallback for plain text stdout lines from native CLIs.
                    let (entry, append) =
                        append_or_push_text_entry(worker, "message", &format!("{line}\n"));
                    new_entries.push((entry, append));
                }
                _ => {}
            }

            if !new_entries.is_empty() || updated_worker.is_some() {
                worker.updated_at = now_rfc3339();
                let _ = self.disk_write_swarm(&mut guard);
            }
        }

        for (entry, append) in new_entries {
            self.emit(CollabEvent::WorkerEntry {
                swarm_id: swarm_id.to_string(),
                worker_name: worker_name.to_string(),
                entry,
                append,
            });
        }
        if let Some(worker) = updated_worker {
            self.emit(CollabEvent::WorkerUpdated {
                swarm_id: swarm_id.to_string(),
                worker,
            });
        }
        result_text
    }

    async fn update_worker_session_meta(
        &self,
        swarm_id: &str,
        worker_name: &str,
        external_session_id: Option<String>,
        config_options: Vec<WorkerConfigOption>,
        forked: Option<bool>,
    ) {
        let Ok(swarm_arc) = self.get_or_load_swarm(swarm_id).await else {
            return;
        };
        let updated = {
            let mut guard = swarm_arc.lock().await;
            let Some(worker) = guard.workers.iter_mut().find(|w| w.name == worker_name) else {
                return;
            };
            if let Some(sid) = external_session_id {
                worker.external_session_id = Some(sid);
            }
            if forked.is_some() {
                worker.forked = forked;
            }
            if !config_options.is_empty() {
                for opt in &config_options {
                    apply_config_field_to_worker(worker, &opt.id, &opt.current_value);
                }
                worker.config_options = config_options;
            }
            worker.updated_at = now_rfc3339();
            let w_clone = worker.clone();
            let _ = self.disk_write_swarm(&mut guard);
            w_clone
        };
        self.emit(CollabEvent::WorkerUpdated {
            swarm_id: swarm_id.to_string(),
            worker: updated,
        });
    }
}

fn current_worker_reply(worker: &SwarmWorker) -> Option<&str> {
    worker
        .entries
        .iter()
        .rev()
        .take_while(|entry| entry.seq > worker.turn_start_seq)
        .filter(|entry| entry.kind == "message")
        .filter_map(|entry| entry.text.as_deref().map(str::trim))
        .find(|text| !text.is_empty())
}

enum TurnFinish {
    Completed { reply_text: Option<String> },
    Cancelled,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AcpSessionOrigin {
    Fresh,
    Resumed,
    Forked,
}

enum NativeAttempt {
    Finished(TurnFinish),
    ForkRejected,
}

fn claude_fork_target_missing(event: &Value) -> bool {
    event["type"] == "result"
        && event["is_error"] == true
        && event["num_turns"] == 0
        && event["startup_failure_reason"] == "resume_target_not_found"
}

// Only CLI diagnostics emitted before a turn starts may trigger a fresh dispatch.
fn native_fork_startup_error(protocol: &str, source: &str, stderr: &str) -> bool {
    let sid = source.to_ascii_lowercase();
    stderr.lines().any(|line| {
        let line = line.trim().to_ascii_lowercase();
        match protocol {
            "native_codex" => {
                let rejection = line.strip_prefix("error: thread/fork: thread/fork failed: ");
                line == "error: unrecognized subcommand 'fork'"
                    || rejection.is_some_and(|reason| {
                        reason == format!("no rollout found for thread id {sid} (code -32600)")
                            || reason == format!("invalid paginated history lineage for {sid}: missing source rollout (code -32600)")
                    })
            }
            "native_claude" => {
                line == "error: unknown option '--fork-session'"
                    || line.strip_prefix("error: ").unwrap_or(&line) == format!("no conversation found with session id: {sid}")
            }
            _ => false,
        }
    })
}

// ---------------------------------------------------------------------------
// Standalone Helpers
// ---------------------------------------------------------------------------

fn normalize_context_mode(raw: Option<&str>) -> Result<String> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok("handoff".into()),
        Some(val) => {
            let lower = val.to_ascii_lowercase();
            match lower.as_str() {
                "handoff" | "minimal" | "fork" => Ok(lower),
                _ => Err(Error::Other(format!(
                    "invalid contextMode '{val}'; expected handoff, minimal, or fork"
                ))),
            }
        }
    }
}

fn clean_evidence_refs(raw: Option<Vec<String>>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for item in raw.unwrap_or_default() {
        let trimmed = item.trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_string()) {
            out.push(trimmed.to_string());
        }
    }
    out
}

fn clean_context_seqs(raw: Option<Vec<u64>>) -> Vec<u64> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for seq in raw.unwrap_or_default() {
        if seq > 0 && seen.insert(seq) {
            out.push(seq);
        }
    }
    out
}

fn has_board_tag(msg: &BoardMessage, tag: &str) -> bool {
    msg.tags.iter().any(|t| t.eq_ignore_ascii_case(tag))
}

fn format_tag_suffix(tags: &[String]) -> String {
    if tags.is_empty() {
        String::new()
    } else {
        let joined = tags
            .iter()
            .map(|t| format!("[{t}]"))
            .collect::<Vec<_>>()
            .join(" ");
        format!(" {joined}")
    }
}

fn compact_one_line(text: &str, max_chars: usize) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    truncate_chars(&collapsed, max_chars)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BoardAccess {
    Mcp,
    SpillFile,
    Inline,
}

impl BoardAccess {
    fn for_worker(worker: &SwarmWorker) -> Self {
        if worker.protocol == "acp" {
            Self::Mcp
        } else if worker.full_access {
            Self::SpillFile
        } else {
            Self::Inline
        }
    }

    fn reference(self, msg: &BoardMessage) -> String {
        match (self, msg.spill_path.as_deref()) {
            (Self::Mcp, Some(path)) => {
                format!("call swarm_board_read(seqs=[{}]) or read {path}", msg.seq)
            }
            (Self::Mcp, None) => format!("call swarm_board_read(seqs=[{}])", msg.seq),
            (Self::SpillFile, Some(path)) => format!("read {path}"),
            _ => format!("ask @coordinator for #{}", msg.seq),
        }
    }
}

fn format_inline_or_spill(msg: &BoardMessage, access: BoardAccess) -> String {
    let tag_suffix = format_tag_suffix(&msg.tags);
    if msg.text.chars().count() <= INLINE_BOARD_MSG_MAX_CHARS
        || access == BoardAccess::Inline
        || (access == BoardAccess::SpillFile && msg.spill_path.is_none())
    {
        format!("#{} {}{}: {}", msg.seq, msg.author, tag_suffix, msg.text)
    } else {
        let excerpt = truncate_chars(&msg.text, INLINE_SPILL_EXCERPT_CHARS);
        format!(
            "#{} {}{}: {}\n[Full text: {}]",
            msg.seq,
            msg.author,
            tag_suffix,
            excerpt,
            access.reference(msg)
        )
    }
}

fn format_handoff_attachments<F>(
    board: &[BoardMessage],
    context_note: Option<&str>,
    evidence_refs: &[String],
    context_seqs: &[u64],
    skip_seq: Option<u64>,
    access: BoardAccess,
    mut spill_note: F,
) -> Option<String>
where
    F: FnMut(&str) -> Option<String>,
{
    let mut sections: Vec<String> = Vec::new();

    if let Some(note) = context_note.map(str::trim).filter(|s| !s.is_empty()) {
        let path = if access != BoardAccess::Inline
            && note.chars().count() > HANDOFF_NOTE_INLINE_MAX_CHARS
        {
            spill_note(note)
        } else {
            None
        };
        if let Some(path) = path {
            let excerpt = truncate_chars(note, HANDOFF_NOTE_INLINE_MAX_CHARS);
            sections.push(format!(
                "Confirmed handoff note:\n{excerpt}\n[Full handoff note spilled: read {path}]"
            ));
        } else {
            sections.push(format!("Confirmed handoff note:\n{note}"));
        }
    }

    if !evidence_refs.is_empty() {
        let bullets = evidence_refs
            .iter()
            .map(|r| format!("- {r}"))
            .collect::<Vec<_>>()
            .join("\n");
        sections.push(format!(
            "Traceable evidence references (read on demand):\n{bullets}"
        ));
    }

    if !context_seqs.is_empty() {
        let mut seen = HashSet::new();
        let mut pinned = Vec::new();
        for &seq in context_seqs {
            if Some(seq) == skip_seq || !seen.insert(seq) {
                continue;
            }
            if let Some(msg) = board.iter().find(|m| m.seq == seq) {
                pinned.push(format_inline_or_spill(msg, access));
            } else {
                pinned.push(format!("#{seq}: referenced board message not found"));
            }
        }
        if !pinned.is_empty() {
            sections.push(format!("Referenced conclusions:\n{}", pinned.join("\n")));
        }
    }

    if sections.is_empty() {
        None
    } else {
        Some(sections.join("\n\n"))
    }
}

fn build_fork_fallback_handoff(swarm: &SwarmSession, worker: &SwarmWorker) -> Option<String> {
    if worker.context_mode.as_deref() != Some("fork") {
        return None;
    }
    let Some(src_name) = worker.forked_from.as_deref() else {
        return Some(format!(
            "Fork fallback handoff:\n- Native session fork was unavailable for provider `{}`; rely on the confirmed swarm digest, handoff note, and evidence references above.",
            worker.provider
        ));
    };

    let Some(src) = swarm.workers.iter().find(|w| w.name == src_name) else {
        return None;
    };

    let mut lines: Vec<String> = Vec::new();
    if let Some(summary) = src
        .last_summary
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        lines.push(format!(
            "- Last summary: {}",
            truncate_chars(summary, HANDOFF_NOTE_INLINE_MAX_CHARS)
        ));
    }

    if let Some(latest_result) =
        swarm.board.iter().rev().find(|m| {
            m.author == src.name && (has_board_tag(m, "RESULT") || has_board_tag(m, "DONE"))
        })
    {
        let reference = BoardAccess::for_worker(worker).reference(latest_result);
        if lines.is_empty() {
            lines.push(format!(
                "- Latest result #{}: {} ({reference})",
                latest_result.seq,
                compact_one_line(&latest_result.text, DIGEST_ITEM_MAX_CHARS),
            ));
        } else {
            lines.push(format!(
                "- Latest result: #{} ({reference})",
                latest_result.seq
            ));
        }
    }

    if !src.changed_files.is_empty() {
        let paths = src
            .changed_files
            .iter()
            .map(|f| f.path.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        lines.push(format!("- Changed files: {paths}"));
    }

    if lines.is_empty() {
        lines.push(format!(
            "- Native session fork was unavailable; @{src_name} has no completed summary or changed files yet."
        ));
    }

    Some(format!(
        "Fork fallback handoff from @{src_name}:\n{}",
        lines.join("\n")
    ))
}

fn build_startup_context<F>(
    swarm: &SwarmSession,
    worker: &SwarmWorker,
    dispatch_seq: Option<u64>,
    include_attachments: bool,
    mut write_spill: F,
) -> Option<String>
where
    F: FnMut(&str, &str) -> Option<String>,
{
    let mode = worker
        .context_mode
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("handoff");

    let mut sections: Vec<String> = Vec::new();

    // Section 1 (handoff note + evidence refs) & Section 2 (pinned contextSeqs):
    // always included in ANY mode when non-empty.
    if include_attachments {
        let note_spill_name = if dispatch_seq.is_some() {
            format!("handoff-{}.md", worker.name)
        } else {
            format!("handoff-{}-seq-{}.md", worker.name, swarm.last_seq)
        };
        if let Some(attached) = format_handoff_attachments(
            &swarm.board,
            worker.context_note.as_deref(),
            &worker.evidence_refs,
            &worker.context_seqs,
            dispatch_seq,
            BoardAccess::for_worker(worker),
            |content| write_spill(&note_spill_name, content),
        ) {
            sections.push(attached);
        }
    }

    // Section 3 — Confirmed Swarm Decisions & Results Digest (skipped in `minimal` mode).
    if mode != "minimal" {
        let mut excluded: HashSet<u64> = worker.context_seqs.iter().copied().collect();
        if let Some(seq) = dispatch_seq {
            excluded.insert(seq);
        }

        let mut decisions: Vec<&BoardMessage> = Vec::new();
        let mut peer_results: Vec<&BoardMessage> = Vec::new();

        for m in &swarm.board {
            if excluded.contains(&m.seq) {
                continue;
            }
            if has_board_tag(m, "DECISION") {
                decisions.push(m);
            } else if m.author == "coordinator" {
                // Exclude unrelated coordinator task dispatches (without DECISION tag).
                continue;
            } else if m.author != worker.name
                && (has_board_tag(m, "RESULT") || has_board_tag(m, "DONE"))
            {
                peer_results.push(m);
            }
        }

        let selected_decisions: Vec<&BoardMessage> = if decisions.len() <= 6 {
            decisions
        } else {
            let mut kept = Vec::with_capacity(6);
            kept.extend_from_slice(&decisions[..2]);
            kept.extend_from_slice(&decisions[decisions.len() - 4..]);
            kept
        };

        let selected_results: &[&BoardMessage] = if peer_results.len() <= 4 {
            &peer_results
        } else {
            &peer_results[peer_results.len() - 4..]
        };

        let mut digest_lines: Vec<String> = Vec::new();
        for m in selected_decisions {
            let gist = compact_one_line(&m.text, DIGEST_ITEM_MAX_CHARS);
            let spill_hint = m
                .spill_path
                .as_deref()
                .map(|p| format!(" (full: {p})"))
                .unwrap_or_default();
            digest_lines.push(format!(
                "- #{} {} [DECISION]: {}{}",
                m.seq, m.author, gist, spill_hint
            ));
        }
        for m in selected_results {
            let label = if has_board_tag(m, "RESULT") {
                "RESULT"
            } else {
                "DONE"
            };
            let gist = compact_one_line(&m.text, DIGEST_ITEM_MAX_CHARS);
            let files_hint = swarm
                .workers
                .iter()
                .find(|w| w.name == m.author && !w.changed_files.is_empty())
                .map(|w| {
                    let count = w.changed_files.len();
                    if count == 1 {
                        " (1 changed file)".to_string()
                    } else {
                        format!(" ({count} changed files)")
                    }
                })
                .unwrap_or_default();
            let spill_hint = m
                .spill_path
                .as_deref()
                .map(|p| format!(" (full: {p})"))
                .unwrap_or_default();
            digest_lines.push(format!(
                "- #{} {} [{}]: {}{}{}",
                m.seq, m.author, label, gist, files_hint, spill_hint
            ));
        }

        if !digest_lines.is_empty() {
            digest_lines.push(match BoardAccess::for_worker(worker) {
                BoardAccess::Mcp => "For full detail on any #seq, call swarm_board_read(seqs=[...]) or open its spill file.",
                _ => "For more detail, request the relevant #seq from @coordinator.",
            }.into());
            sections.push(format!(
                "Confirmed swarm decisions & results digest:\n{}",
                digest_lines.join("\n")
            ));
        }
    }

    if sections.is_empty() {
        None
    } else {
        Some(sections.join("\n\n"))
    }
}

fn combine_startup_context(base: Option<&str>, fallback: Option<&str>) -> Option<String> {
    match (
        base.map(str::trim).filter(|s| !s.is_empty()),
        fallback.map(str::trim).filter(|s| !s.is_empty()),
    ) {
        (Some(a), Some(b)) => Some(format!("{a}\n\n{b}")),
        (Some(a), None) => Some(a.to_string()),
        (None, Some(b)) => Some(b.to_string()),
        (None, None) => None,
    }
}

fn format_unread_board_prompt(
    board: &[BoardMessage],
    worker: &SwarmWorker,
    last_seen: u64,
    up_to_seq: u64,
) -> String {
    let worker_name = worker.name.as_str();
    let minimal = worker.context_mode.as_deref() == Some("minimal");
    let access = BoardAccess::for_worker(worker);
    let mut direct_relevant: Vec<String> = Vec::new();
    let mut peer_results: Vec<&BoardMessage> = Vec::new();

    for m in board
        .iter()
        .filter(|m| m.seq > last_seen && m.seq <= up_to_seq && m.author != worker_name)
    {
        let mentions_me = m
            .mentions
            .iter()
            .any(|target| target == worker_name || target == "all");
        let replies_to_me = m.reply_to_seq.is_some_and(|reply_seq| {
            board
                .iter()
                .any(|orig| orig.seq == reply_seq && orig.author == worker_name)
        });
        let is_decision = has_board_tag(m, "DECISION");

        if mentions_me || replies_to_me || (!minimal && is_decision) {
            direct_relevant.push(format_inline_or_spill(m, access));
        } else if !minimal && (has_board_tag(m, "RESULT") || has_board_tag(m, "DONE")) {
            peer_results.push(m);
        }
    }

    let start = peer_results.len().saturating_sub(4);
    let peer_index: Vec<String> = peer_results[start..]
        .iter()
        .map(|m| {
            let label = if has_board_tag(m, "RESULT") {
                "RESULT"
            } else {
                "DONE"
            };
            let gist = compact_one_line(&m.text, WAKEUP_PEER_INDEX_MAX_CHARS);
            let spill_hint = format!(" (full: {})", access.reference(m));
            format!(
                "- #{} {} [{}]: {}{}",
                m.seq, m.author, label, gist, spill_hint
            )
        })
        .collect();

    if direct_relevant.is_empty() && peer_index.is_empty() {
        return format!(
            "You (@{worker_name}) were mentioned on the shared board. Please review and respond."
        );
    }

    let mut sections = Vec::new();
    if !direct_relevant.is_empty() {
        sections.push(format!(
            "New shared board messages relevant to @{worker_name}:\n{}",
            direct_relevant.join("\n")
        ));
    }
    if !peer_index.is_empty() {
        sections.push(format!(
            "Other unread peer results:\n{}",
            peer_index.join("\n")
        ));
    }
    sections.push("Please review and reply concisely.".to_string());
    sections.join("\n\n")
}

fn resolve_worker_policy(
    settings: &CollabRuntimeSettings,
    req_write_allowed: Option<bool>,
    req_permission_policy: Option<&str>,
) -> EffectiveCollabPolicy {
    let effective = settings.resolve_effective_policy();
    let requested = req_permission_policy.map(str::trim);
    let ceiling = effective.permission_policy.as_str();
    let policy = match requested {
        _ if !effective.write_allowed || req_write_allowed == Some(false) => "read_only",
        Some("read_only") => "read_only",
        None | Some("" | "follow_session" | "auto_allow") => ceiling,
        Some("accept_edits") if ceiling != "ask_user" => "accept_edits",
        _ => "ask_user",
    };
    EffectiveCollabPolicy {
        write_allowed: policy != "read_only",
        permission_policy: policy.into(),
        full_access: effective.full_access && policy == "auto_allow",
    }
}

fn mode_policy(mode: &str) -> Option<&'static str> {
    match mode {
        "plan" | "read-only" | "read_only" => Some("read_only"),
        "default" | "ask" => Some("ask_user"),
        "accept-edits" | "acceptEdits" => Some("accept_edits"),
        _ => None,
    }
}

fn permits_mode(policy: &EffectiveCollabPolicy, mode: &str) -> bool {
    match mode_policy(mode) {
        Some("read_only") => true,
        Some("ask_user") => policy.write_allowed,
        Some("accept_edits") => matches!(
            policy.permission_policy.as_str(),
            "accept_edits" | "auto_allow"
        ),
        _ => policy.full_access,
    }
}

fn assigned_worker_policy(
    worker: &SwarmWorker,
    settings: &CollabRuntimeSettings,
) -> EffectiveCollabPolicy {
    match worker.assigned_permission_policy.as_deref() {
        Some(assigned) => resolve_worker_policy(settings, None, Some(assigned)),
        None => resolve_worker_policy(
            settings,
            Some(worker.write_allowed),
            Some(&worker.permission_policy),
        ),
    }
}

fn build_acp_launch_config(
    launch: &ResolvedProviderLaunch,
    worker_cwd: &str,
    worker_full_access: bool,
) -> AcpLaunchConfig {
    let mut args = launch.base_args.clone();
    if launch.is_antigravity
        && worker_full_access
        && !args
            .iter()
            .any(|arg| arg == "--dangerously-skip-permissions")
    {
        args.push("--dangerously-skip-permissions".into());
    }
    AcpLaunchConfig {
        command: launch.executable.clone(),
        args,
        cwd: PathBuf::from(worker_cwd),
        env: launch.env.clone(),
        strip_parent_host_env: true,
        is_antigravity: launch.is_antigravity,
    }
}

fn build_native_worker_args(
    protocol: &str,
    worker: &SwarmWorker,
    prev_sid: Option<&str>,
    fork_sid: Option<&str>,
    worker_full_access: bool,
    new_claude_sid: Option<&str>,
) -> Result<Vec<String>> {
    let mut args: Vec<String> = Vec::new();
    match protocol {
        "native_codex" => {
            args.push("exec".into());
            if worker_full_access {
                args.push("--dangerously-bypass-approvals-and-sandbox".into());
            } else {
                #[cfg(target_os = "windows")]
                args.extend(["-c".into(), "windows.sandbox=unelevated".into()]);
                let sandbox = if worker.write_allowed {
                    "workspace-write"
                } else {
                    "read-only"
                };
                args.extend(["--sandbox".into(), sandbox.into()]);
            }
            if fork_sid.is_some() {
                args.push("fork".into());
            } else if prev_sid.is_some() {
                args.push("resume".into());
            } else {
                args.extend(["--cd".into(), worker.cwd.clone()]);
            }
            args.extend(["--json".into(), "--skip-git-repo-check".into()]);
            if let Some(model) = worker.model.as_deref().filter(|s| !s.is_empty()) {
                args.extend(["--model".into(), model.into()]);
            }
            if let Some(thread_id) = fork_sid.or(prev_sid) {
                args.push(thread_id.into());
            }
            args.push("-".into());
        }
        "native_claude" => {
            let perm_mode = match (
                worker.write_allowed,
                worker.permission_policy.as_str(),
                worker.mode.as_deref(),
            ) {
                (false, _, _) | (_, "read_only", _) | (_, _, Some("plan")) => "plan",
                (_, "ask_user", _) | (_, _, Some("default")) => "default",
                (_, _, Some("acceptEdits" | "accept-edits")) => "acceptEdits",
                _ if worker_full_access => "bypassPermissions",
                _ => "acceptEdits",
            };
            args.extend([
                "-p".into(),
                "--output-format".into(),
                "stream-json".into(),
                "--verbose".into(),
                "--permission-mode".into(),
                perm_mode.into(),
            ]);
            if let Some(sid) = fork_sid {
                args.extend(["--resume".into(), sid.to_string(), "--fork-session".into()]);
            } else if let Some(sid) = prev_sid {
                args.extend(["--resume".into(), sid.to_string()]);
            } else if let Some(sid) = new_claude_sid {
                args.extend(["--session-id".into(), sid.to_string()]);
            }
            if let Some(model) = worker.model.as_deref().filter(|s| !s.is_empty()) {
                args.extend(["--model".into(), model.into()]);
            }
        }
        "native_opencode" => {
            args.extend(["run".into(), "--format".into(), "json".into()]);
            if !worker.write_allowed {
                args.extend(["--agent".into(), "plan".into()]);
            }
            if let Some(sid) = prev_sid {
                args.extend(["--session".into(), sid.to_string()]);
            }
            if let Some(model) = worker.model.as_deref().filter(|s| !s.is_empty()) {
                args.extend(["--model".into(), model.into()]);
            }
        }
        other => {
            return Err(Error::Other(format!(
                "unsupported native worker protocol: {other}"
            )));
        }
    }
    Ok(args)
}

fn has_active_workers(swarm: &SwarmSession) -> bool {
    swarm.workers.iter().any(|w| {
        matches!(
            w.status.as_str(),
            "starting" | "working" | "waiting_permission" | "auth_required"
        )
    })
}

fn swarm_needs_attention(swarm: &SwarmSession) -> bool {
    !swarm.pending_permissions.is_empty()
        || swarm
            .workers
            .iter()
            .any(|w| matches!(w.status.as_str(), "auth_required" | "waiting_permission"))
}

fn is_wait_ready(
    swarm: &SwarmSession,
    since_seq: u64,
    wait_for_idle: bool,
    completion_event: bool,
) -> bool {
    if swarm_needs_attention(swarm) {
        return true;
    }
    let active = has_active_workers(swarm);
    if wait_for_idle {
        return !active;
    }
    if completion_event {
        return true;
    }
    if swarm
        .board
        .iter()
        .any(|m| m.seq > since_seq && m.author != "coordinator")
    {
        return true;
    }
    !active && swarm.board.iter().any(|m| m.seq > since_seq)
}

fn build_workflow_hint(settings: &CollabRuntimeSettings) -> String {
    let effective = settings.resolve_effective_policy();
    let verify = if settings.session_has_full_access() {
        "swarm_verify"
    } else {
        "the main session's permission-aware command tool"
    };
    let merge = if effective.full_access {
        "swarm_merge(cleanup=true)"
    } else {
        "the main session's permission-aware command tool"
    };
    let perm_summary = if effective.full_access {
        "Full-access session: coding workers inherit writeAllowed=true & auto_allow (full CLI/ACP access) by default."
    } else if effective.permission_policy == "accept_edits" {
        "Auto-edit session: edits are allowed; other sensitive operations require confirmation."
    } else if effective.permission_policy == "auto_allow" {
        "Project operations are automatically allowed within the assigned scope."
    } else if effective.write_allowed {
        "Write-capable session (ask_user): coding workers default to writeAllowed=true with user confirmation on sensitive actions."
    } else {
        "Read-only / plan mode: workers default to writeAllowed=false & read_only for analysis and review only."
    };
    let dispatch = if settings.delegate_execution {
        format!("DELEGATE MODE: dispatch a lead worker (name \"lead\", provider \"{}\") via swarm_add_worker with the request and relevant conversation context. The lead owns planning and execution within its grant. It may post a [DECISION] plan for parallel scopes. Dispatch remaining scopes from that plan and send rework to the owning worker.", settings.default_provider)
    } else {
        "Split disjoint scopes and dispatch via swarm_add_worker with the task and relevant conversation context.".into()
    };
    let acceptance = if effective.write_allowed {
        format!("Independently review diffs and verify with {verify}. Merge accepted worktrees with {merge} and re-verify in the target checkout. Shared-workspace workers need no merge.")
    } else {
        "Keep every assignment read-only. Review the findings and return them to the user.".into()
    };
    let context_rules = "Context handoff rules: (1) Reuse the original worker via swarm_send for follow-up questions/rework on the same task instead of spawning a duplicate worker. (2) For related downstream tasks, pass confirmed conclusions + traceable evidence (contextNote <= 150 words + evidenceRefs + contextSeqs) so new workers do not re-read the same files. (3) Reserve contextMode=\"fork\" (+ forkFromWorker) for tasks that genuinely share a large warm history; keep independent verifiers on contextMode=\"minimal\" so they check raw evidence independently.";
    format!(
        "{perm_summary} {dispatch} Call swarm_wait(waitForIdle=true) until the workers finish or need attention. On timeout, check workersSummary and pendingPermissions before waiting again. {acceptance} Challenge defects via swarm_send(challenge=true, max {} rounds). {context_rules}",
        settings.max_challenge_rounds
    )
}

fn automatic_permission(policy: &str, write_allowed: bool, kind: Option<&str>) -> Option<bool> {
    let read_only = matches!(kind, Some("read" | "search" | "think"));
    if !read_only && (!write_allowed || policy == "read_only") {
        Some(false)
    } else if matches!(policy, "auto_allow" | "read_only")
        || (policy == "accept_edits" && (read_only || kind == Some("edit")))
    {
        Some(true)
    } else {
        None
    }
}

async fn teardown_worker_handle(handle: Arc<LiveWorkerHandle>, worker_cwd: &str) {
    handle.closed.store(true, Ordering::SeqCst);
    handle.mark_cancelled();
    handle.signal_native_cancel();

    if let Some(acp) = handle.take_acp() {
        let _ = acp.client.session_cancel(&acp.session_id);
        let _ = tokio::time::timeout(
            Duration::from_millis(1000),
            acp.client.session_close(&acp.session_id),
        )
        .await;
        acp.abort_pumps();
        // Wait briefly for any in-flight `session_prompt` to unwind so we can run graceful `shutdown()`.
        let tail = handle.turn_tail.lock().unwrap().take();
        if let Some(tail) = tail {
            let _ = tokio::time::timeout(Duration::from_millis(600), tail).await;
        }
        match Arc::try_unwrap(acp) {
            Ok(live) => match Arc::try_unwrap(live.client) {
                Ok(client) => client.shutdown().await,
                Err(client) => client.terminate_now(),
            },
            Err(acp) => acp.client.terminate_now(),
        }
    }

    if !worker_cwd.is_empty() {
        handle.cleanup_claude_sessions(worker_cwd);
    }
}

fn select_default_acp_mode(
    worker: &SwarmWorker,
    worker_full_access: bool,
    current: &[WorkerConfigOption],
) -> Option<String> {
    let mode_opt = current
        .iter()
        .find(|o| o.id == "mode" || o.category.as_deref() == Some("mode"))?;
    let has_option = |val: &str| mode_opt.options.iter().any(|choice| choice.value == val);

    let grant = EffectiveCollabPolicy {
        permission_policy: worker.permission_policy.clone(),
        write_allowed: worker.write_allowed,
        full_access: worker_full_access,
    };
    let explicit = worker
        .mode
        .as_deref()
        .filter(|v| permits_mode(&grant, v) && has_option(v));
    let desired = if let Some(mode) = explicit {
        Some(mode)
    } else if !worker.write_allowed || worker.permission_policy == "read_only" {
        has_option("plan").then_some("plan")
    } else if worker_full_access {
        if has_option("auto") {
            Some("auto")
        } else if has_option("accept-edits") {
            Some("accept-edits")
        } else {
            None
        }
    } else if matches!(
        worker.permission_policy.as_str(),
        "auto_allow" | "accept_edits"
    ) && has_option("accept-edits")
    {
        Some("accept-edits")
    } else {
        has_option("default").then_some("default")
    }?;

    if mode_opt.current_value == desired {
        return None;
    }
    Some(desired.to_string())
}

async fn apply_requested_acp_options(
    client: &AcpClient,
    session_id: &str,
    worker: &SwarmWorker,
    worker_full_access: bool,
    mut current: Vec<WorkerConfigOption>,
) -> Result<Vec<WorkerConfigOption>> {
    let desired_mode = select_default_acp_mode(worker, worker_full_access, &current);
    let pairs: [(&str, Option<&str>); 3] = [
        ("model", worker.model.as_deref()),
        ("thought_level", worker.thought_level.as_deref()),
        ("mode", desired_mode.as_deref()),
    ];
    for (config_id, desired) in pairs {
        let Some(val) = desired.map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let target_id = current
            .iter()
            .find(|o| o.id == config_id || o.category.as_deref() == Some(config_id))
            .map(|o| o.id.clone())
            .unwrap_or_else(|| config_id.to_string());
        match client
            .session_set_config_option(session_id, &target_id, val)
            .await
        {
            Ok(updated) if !updated.is_empty() => current = updated,
            Ok(_) => {
                if let Some(opt) = current.iter_mut().find(|o| o.id == target_id) {
                    opt.current_value = val.to_string();
                }
            }
            Err(err) if config_id == "mode" => return Err(err.into()),
            Err(err) => {
                debug!("optional ACP set_config_option({target_id}={val}) skipped: {err}");
            }
        }
    }
    if let Some(mode) = current
        .iter()
        .find(|o| o.id == "mode" || o.category.as_deref() == Some("mode"))
    {
        let value = mode.current_value.as_str();
        let grant = EffectiveCollabPolicy {
            write_allowed: worker.write_allowed,
            permission_policy: worker.permission_policy.clone(),
            full_access: worker_full_access,
        };
        if matches!(
            value,
            "auto" | "fullAccess" | "bypassPermissions" | "accept-edits" | "acceptEdits"
        ) && !permits_mode(&grant, value)
        {
            return Err(Error::Other("助手未能切换到当前授权允许的模式".into()));
        }
    }
    Ok(current)
}

fn apply_config_field_to_worker(worker: &mut SwarmWorker, config_id: &str, value: &str) {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return;
    }
    match config_id {
        "model" => worker.model = Some(trimmed.to_string()),
        "thought_level" | "thoughtLevel" | "reasoning_effort" | "effort" => {
            worker.thought_level = Some(trimmed.to_string())
        }
        _ => {}
    }
}

fn append_or_push_text_entry(
    worker: &mut SwarmWorker,
    kind: &str,
    delta: &str,
) -> (NormalizedEntry, bool) {
    if let Some(last) = worker.entries.last_mut() {
        if last.kind == kind && last.seq > worker.turn_start_seq {
            let existing = last.text.get_or_insert_with(String::new);
            if existing.len() < MAX_ENTRY_TEXT_CHARS {
                existing.push_str(delta);
            }
            let delta_entry = NormalizedEntry {
                id: last.id.clone(),
                seq: last.seq,
                kind: kind.to_string(),
                title: None,
                text: Some(delta.to_string()),
                tool_call_id: None,
                tool_kind: None,
                tool_status: None,
                diff_path: None,
                old_text: None,
                new_text: None,
                created_at: last.created_at.clone(),
            };
            return (delta_entry, true);
        }
    }
    let entry = push_worker_entry(
        worker,
        kind,
        None,
        Some(truncate_chars(delta, MAX_ENTRY_TEXT_CHARS)),
        None,
        None,
        None,
        None,
        None,
        None,
    );
    (entry, false)
}

fn upsert_tool_call_entry(
    worker: &mut SwarmWorker,
    tool_call_id: &str,
    title: Option<String>,
    tool_kind: Option<String>,
    status: Option<String>,
    text: Option<String>,
) -> NormalizedEntry {
    if !tool_call_id.is_empty() {
        if let Some(existing) = worker
            .entries
            .iter_mut()
            .rev()
            .find(|e| e.kind == "tool_call" && e.tool_call_id.as_deref() == Some(tool_call_id))
        {
            if let Some(t) = title {
                existing.title = Some(t);
            }
            if let Some(k) = tool_kind {
                existing.tool_kind = Some(k);
            }
            if let Some(s) = status {
                existing.tool_status = Some(s);
            }
            if let Some(txt) = text {
                existing.text = Some(truncate_chars(&txt, 8000));
            }
            return existing.clone();
        }
    }
    let id = if tool_call_id.is_empty() {
        Uuid::new_v4().to_string()
    } else {
        format!("tc-{tool_call_id}")
    };
    let next_seq = worker.entries.last().map_or(1, |e| e.seq + 1);
    let entry = NormalizedEntry {
        id,
        seq: next_seq,
        kind: "tool_call".into(),
        title: title.or_else(|| Some(tool_call_id.to_string())),
        text: text.map(|s| truncate_chars(&s, 8000)),
        tool_call_id: if tool_call_id.is_empty() {
            None
        } else {
            Some(tool_call_id.to_string())
        },
        tool_kind,
        tool_status: status,
        diff_path: None,
        old_text: None,
        new_text: None,
        created_at: now_rfc3339(),
    };
    worker.entries.push(entry.clone());
    trim_worker_entries(worker);
    entry
}

#[allow(clippy::too_many_arguments)]
fn push_worker_entry(
    worker: &mut SwarmWorker,
    kind: &str,
    title: Option<String>,
    text: Option<String>,
    tool_call_id: Option<String>,
    tool_kind: Option<String>,
    tool_status: Option<String>,
    diff_path: Option<String>,
    old_text: Option<String>,
    new_text: Option<String>,
) -> NormalizedEntry {
    let next_seq = worker.entries.last().map_or(1, |e| e.seq + 1);
    let entry = NormalizedEntry {
        id: Uuid::new_v4().to_string(),
        seq: next_seq,
        kind: kind.to_string(),
        title,
        text,
        tool_call_id,
        tool_kind,
        tool_status,
        diff_path,
        old_text,
        new_text,
        created_at: now_rfc3339(),
    };
    worker.entries.push(entry.clone());
    trim_worker_entries(worker);
    entry
}

fn trim_worker_entries(worker: &mut SwarmWorker) {
    if worker.entries.len() > MAX_WORKER_ENTRIES {
        let excess = worker.entries.len() - MAX_WORKER_ENTRIES;
        worker.entries.drain(0..excess);
    }
}

fn build_worker_system_contract(
    swarm_id: &str,
    title: &str,
    goal: &str,
    worker: &SwarmWorker,
    has_board_mcp: bool,
) -> String {
    let ownership = if !worker.write_allowed {
        "read-only (do not modify files)".to_string()
    } else if worker.allowed_paths.is_empty()
        || (worker.allowed_paths.len() == 1 && worker.allowed_paths[0] == ".")
    {
        "entire workspace (scoped to assigned responsibility)".to_string()
    } else {
        worker.allowed_paths.join(", ")
    };

    let execution_rule = if worker.write_allowed {
        "Complete your assigned coding or review work directly within your ownership scope. Do not modify files outside your assigned scope."
    } else {
        "Complete your assigned reading, analysis, or review without modifying workspace files."
    };

    let reporting_note = if has_board_mcp {
        "Use `swarm_board_post` only when you have a meaningful result or blocker (avoid status chatter). Start your final report to `@coordinator` with `[RESULT]` structured concisely as: conclusion + traceable evidence (`file:line` / key events / changed files) + verification status so downstream handoffs stay lean (or `[QUESTION]` if blocked). You may also use `swarm_board_read` (including `seqs=[...]` for spilled details) / `swarm_status`. Do NOT attempt to spawn sub-workers."
    } else {
        "Avoid unnecessary chatter. Start your final reply to `@coordinator` with `[RESULT]` structured concisely as: conclusion + traceable evidence (`file:line` / key events / changed files) + verification status so downstream handoffs stay lean (or `[QUESTION]` if blocked)."
    };

    format!(
        "You are worker `@{}` (role: {}) in a Router-Worker Claudinal Swarm \"{}\" (`{}`).\n\
         Swarm goal: {}\n\
         Workspace: `{}` (mode: {})\n\
         Write allowed: {} | Ownership scope: {}\n\
         {}\n\
         {}\n\
         Report failures honestly and never claim unverified results.",
        worker.name,
        worker.role,
        title,
        swarm_id,
        goal,
        worker.cwd,
        worker.workspace_mode,
        worker.write_allowed,
        ownership,
        execution_rule,
        reporting_note,
    )
}

fn format_turn_prompt(
    contract: Option<&str>,
    message: &str,
    startup_context: Option<&str>,
) -> String {
    let mut parts = Vec::new();
    if let Some(header) = contract {
        parts.push(header.to_string());
    }
    if let Some(ctx) = startup_context.map(str::trim).filter(|s| !s.is_empty()) {
        parts.push(ctx.to_string());
    }
    parts.push(format!("Task / Message:\n{message}"));
    parts.join("\n\n")
}

fn summarize_workers(workers: &[SwarmWorker]) -> Vec<Value> {
    workers
        .iter()
        .map(|w| {
            json!({
                "name": w.name,
                "role": w.role,
                "provider": w.provider,
                "protocol": w.protocol,
                "status": w.status,
                "workspaceMode": w.workspace_mode,
                "cwd": w.cwd,
                "worktreeBranch": w.worktree_branch,
                "writeAllowed": w.write_allowed,
                "model": w.model,
                "contextMode": w.context_mode,
                "forkedFrom": w.forked_from,
                "forked": w.forked,
                "challengeRound": w.challenge_round,
                "changedFilesCount": if w.workspace_mode == "worktree" { w.changed_files.len() } else { 0 },
                "sharedWorkspaceChangedFilesCount": if w.workspace_mode == "inherit" { w.changed_files.len() } else { 0 },
                "lastSummary": w.last_summary,
                "updatedAt": w.updated_at
            })
        })
        .collect()
}

fn summarize_swarm(swarm: &SwarmSession) -> Value {
    json!({
        "id": swarm.id,
        "title": swarm.title,
        "goal": swarm.goal,
        "cwd": swarm.cwd,
        "claudeSessionId": swarm.claude_session_id,
        "mode": swarm.mode,
        "status": swarm.status,
        "maxWorkers": swarm.max_workers,
        "maxChallengeRounds": swarm.max_challenge_rounds,
        "lastSeq": swarm.last_seq,
        "workers": summarize_workers(&swarm.workers),
        "pendingPermissions": swarm.pending_permissions,
        "verificationsCount": swarm.verifications.len(),
        "updatedAt": swarm.updated_at
    })
}

fn build_wait_payload(swarm: &SwarmSession, since_seq: u64, timed_out: bool) -> Value {
    let new_messages: Vec<_> = swarm
        .board
        .iter()
        .filter(|m| m.seq > since_seq)
        .map(|m| {
            let mut item = json!(m);
            if m.text.chars().count() > INLINE_BOARD_MSG_MAX_CHARS {
                item["text"] = json!(format!(
                    "{}\n[Full text: {}]",
                    truncate_chars(&m.text, INLINE_SPILL_EXCERPT_CHARS),
                    BoardAccess::Mcp.reference(m)
                ));
            }
            item
        })
        .collect();
    json!({
        "swarmId": swarm.id,
        "lastSeq": swarm.last_seq,
        "newMessages": new_messages,
        "workersSummary": summarize_workers(&swarm.workers),
        "pendingPermissions": swarm.pending_permissions,
        "allWorkersIdle": !has_active_workers(swarm) && swarm.pending_permissions.is_empty(),
        "timedOut": timed_out
    })
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let mut out: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        out.push_str("...<truncated>");
    }
    out
}

async fn read_bounded_ndjson_line<R: AsyncBufRead + Unpin>(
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
            return Err(Error::Other("broker line exceeded frame limit".into()));
        }
        buf.extend_from_slice(&chunk[..count]);
        reader.consume(count);
        if end.is_some() {
            break;
        }
    }
    Ok(Some(String::from_utf8_lossy(&buf).into_owned()))
}

struct ShellOutput {
    stdout: String,
    stderr: String,
    exit_code: i32,
}

async fn supervise_child(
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

async fn run_supervised_shell(command: &str, cwd: &str, timeout: Duration) -> Result<ShellOutput> {
    #[cfg(target_os = "windows")]
    let mut cmd = {
        let mut c = Command::new("cmd");
        c.arg("/C").arg(command);
        c
    };
    #[cfg(not(target_os = "windows"))]
    let mut cmd = {
        let mut c = Command::new("sh");
        c.arg("-lc").arg(command);
        c
    };
    cmd.current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);
    hide_tokio_window(&mut cmd);

    let mut child = cmd
        .spawn()
        .map_err(|err| Error::Other(format!("run swarm verification: {err}")))?;
    let tree = ProcessTree::attach(&child)?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let (stop_tx, stop_rx) = watch::channel(false);

    let out_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(mut s) = stdout {
            use tokio::io::AsyncReadExt;
            let _ = s.read_to_end(&mut buf).await;
        }
        String::from_utf8_lossy(&buf).into_owned()
    });
    let err_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(mut s) = stderr {
            use tokio::io::AsyncReadExt;
            let _ = s.read_to_end(&mut buf).await;
        }
        String::from_utf8_lossy(&buf).into_owned()
    });

    let wait_res = tokio::time::timeout(timeout, supervise_child(child, stop_rx, tree)).await;
    let status = match wait_res {
        Ok(Ok(s)) => s,
        Ok(Err(err)) => {
            return Err(Error::Other(format!("verification wait failed: {err}")));
        }
        Err(_) => {
            let _ = stop_tx.send(true);
            return Err(Error::Other(format!(
                "verification command timed out after {}s",
                timeout.as_secs()
            )));
        }
    };

    let stdout_str = out_task.await.unwrap_or_default();
    let stderr_str = err_task.await.unwrap_or_default();
    Ok(ShellOutput {
        stdout: stdout_str,
        stderr: stderr_str,
        exit_code: status.code().unwrap_or(-1),
    })
}

// ---------------------------------------------------------------------------
// Unit & Integration Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collab::types::CustomAcpProviderConfig;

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

    fn mock_acp_settings(provider_id: &str, mode: &str) -> CollabRuntimeSettings {
        let mut env = HashMap::new();
        env.insert("CLAUDINAL_MOCK_ACP_MODE".into(), mode.into());
        let mut settings = CollabRuntimeSettings::default();
        settings.enabled = true;
        settings.default_provider = provider_id.into();
        settings.enabled_providers = vec![provider_id.into()];
        settings.custom_acp_providers = vec![CustomAcpProviderConfig {
            id: provider_id.into(),
            label: format!("Mock ACP ({mode})"),
            command: std::env::current_exe().unwrap().display().to_string(),
            args: vec![
                "--exact".into(),
                "collab::acp::tests::mock_acp_child_process".into(),
                "--nocapture".into(),
            ],
            env,
            responsibility_scope: "test".into(),
            enabled: true,
        }];
        settings
    }

    async fn wait_worker_status(
        broker: &CollabBroker,
        swarm_id: &str,
        worker_name: &str,
        expected: &[&str],
    ) -> SwarmSession {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let swarm = broker.read_swarm(swarm_id).await.unwrap();
            if let Some(w) = swarm.workers.iter().find(|w| w.name == worker_name) {
                if expected.contains(&w.status.as_str()) {
                    return swarm;
                }
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for worker '{worker_name}' to reach {expected:?}; current={:?}",
                swarm
                    .workers
                    .iter()
                    .find(|w| w.name == worker_name)
                    .map(|w| (&w.status, &w.last_summary))
            );
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    }

    async fn tcp_call(url: &str, payload: Value) -> Value {
        let stream = TcpStream::connect(url).await.unwrap();
        let (read_half, mut write_half) = stream.into_split();
        let mut line = serde_json::to_vec(&payload).unwrap();
        line.push(b'\n');
        write_half.write_all(&line).await.unwrap();
        write_half.flush().await.unwrap();
        let mut reader = BufReader::new(read_half);
        let resp_line = read_bounded_ndjson_line(&mut reader, MAX_BROKER_FRAME_BYTES)
            .await
            .unwrap()
            .unwrap();
        serde_json::from_str(&resp_line).unwrap()
    }

    #[tokio::test]
    async fn broker_parallel_acp_workers_board_wake_challenge_breaker_and_delete() {
        let tmp = TempDir::new("claudinal-broker-parallel");
        let work_dir = tmp.0.join("workspace");
        std::fs::create_dir_all(&work_dir).unwrap();
        let broker = CollabBroker::new_in(tmp.0.join("store"));
        let mut events_rx = broker.subscribe_events();

        let settings = mock_acp_settings("mock-acp", "normal");
        let swarm = broker
            .create_swarm(CollabCreateSwarmRequest {
                cwd: work_dir.display().to_string(),
                title: "Parallel Review".into(),
                goal: "Review broker design".into(),
                claude_session_id: Some("sess-1".into()),
                mode: Some("discussion".into()),
                max_workers: Some(4),
                max_challenge_rounds: Some(2),
                settings: Some(settings),
            })
            .await
            .unwrap();

        // Spawn 2 ACP workers concurrently without blocking add_worker!
        let (r1, r2) = tokio::join!(
            broker.add_worker(
                CollabAddWorkerRequest {
                    swarm_id: swarm.id.clone(),
                    name: "reviewer-1".into(),
                    role: "Code Reviewer".into(),
                    provider: "mock-acp".into(),
                    brief: "Inspect module A".into(),
                    workspace_mode: Some("inherit".into()),
                    write_allowed: Some(false),
                    allowed_paths: None,
                    permission_policy: Some("ask_user".into()),
                    model: Some("gemini-4-neon".into()),
                    thought_level: None,
                    mode: Some("plan".into()),
                    clear_on_new_task: Some(false),
                    context_mode: None,
                    fork_from_worker: None,
                    context_note: None,
                    evidence_refs: None,
                    context_seqs: None,
                },
                None
            ),
            broker.add_worker(
                CollabAddWorkerRequest {
                    swarm_id: swarm.id.clone(),
                    name: "reviewer-2".into(),
                    role: "Security Auditor".into(),
                    provider: "mock-acp".into(),
                    brief: "Inspect module B".into(),
                    workspace_mode: Some("inherit".into()),
                    write_allowed: Some(false),
                    allowed_paths: None,
                    permission_policy: Some("ask_user".into()),
                    model: None,
                    thought_level: None,
                    mode: None,
                    clear_on_new_task: Some(false),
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

        // Wait for both workers to finish their initial turn and become idle.
        wait_worker_status(&broker, &swarm.id, "reviewer-1", &["idle"]).await;
        let state = wait_worker_status(&broker, &swarm.id, "reviewer-2", &["idle"]).await;

        assert_eq!(state.workers.len(), 2);
        // Each worker streamed thought + message + tool_call + diff + usage and posted [RESULT] on board.
        for w in &state.workers {
            assert_eq!(w.external_session_id.as_deref(), Some("mock-sess-1"));
            assert!(w.entries.iter().any(|e| e.kind == "thought"));
            assert!(w
                .entries
                .iter()
                .any(|e| e.kind == "message"
                    && e.text.as_deref().unwrap_or("").contains("hello world")));
            assert!(w
                .entries
                .iter()
                .any(|e| e.kind == "tool_call" && e.tool_status.as_deref() == Some("completed")));
            assert!(w
                .entries
                .iter()
                .any(|e| e.kind == "diff" && e.diff_path.as_deref() == Some("src/main.rs")));
            assert_eq!(w.usage.as_ref().map(|u| u.used_tokens), Some(1234));
        }
        assert!(state
            .board
            .iter()
            .any(|m| m.author == "reviewer-1" && m.tags.contains(&"RESULT".to_string())));
        assert!(state
            .board
            .iter()
            .any(|m| m.author == "reviewer-2" && m.tags.contains(&"RESULT".to_string())));

        // Challenge circuit breaker: max_challenge_rounds = 2.
        broker
            .send_to_worker(
                CollabSendWorkerRequest {
                    swarm_id: swarm.id.clone(),
                    worker_name: "reviewer-1".into(),
                    message: "Challenge round 1".into(),
                    challenge: Some(true),
                    context_note: None,
                    evidence_refs: None,
                    context_seqs: None,
                },
                None,
            )
            .await
            .unwrap();
        wait_worker_status(&broker, &swarm.id, "reviewer-1", &["idle"]).await;

        broker
            .send_to_worker(
                CollabSendWorkerRequest {
                    swarm_id: swarm.id.clone(),
                    worker_name: "reviewer-1".into(),
                    message: "Challenge round 2".into(),
                    challenge: Some(true),
                    context_note: None,
                    evidence_refs: None,
                    context_seqs: None,
                },
                None,
            )
            .await
            .unwrap();
        wait_worker_status(&broker, &swarm.id, "reviewer-1", &["idle"]).await;

        // Round 3 MUST trip circuit breaker cleanly!
        let err = broker
            .send_to_worker(
                CollabSendWorkerRequest {
                    swarm_id: swarm.id.clone(),
                    worker_name: "reviewer-1".into(),
                    message: "Challenge round 3".into(),
                    challenge: Some(true),
                    context_note: None,
                    evidence_refs: None,
                    context_seqs: None,
                },
                None,
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("熔断"));

        // Verify wait_for_board wakes up immediately on new board post (zero polling!).
        let before_seq = broker.read_swarm(&swarm.id).await.unwrap().last_seq;
        let broker_for_wait = broker.clone();
        let sw_id_wait = swarm.id.clone();
        let wait_task = tokio::spawn(async move {
            broker_for_wait
                .wait_for_board(&sw_id_wait, Some(before_seq), false, 10)
                .await
                .unwrap()
        });
        tokio::time::sleep(Duration::from_millis(60)).await;
        broker
            .post_board(
                CollabPostBoardRequest {
                    swarm_id: swarm.id.clone(),
                    author: Some("user".into()),
                    text: "@reviewer-2 [QUESTION] Any security findings?".into(),
                    reply_to_seq: None,
                    wake_mentions: Some(true),
                },
                None,
            )
            .await
            .unwrap();
        let waited = tokio::time::timeout(Duration::from_secs(5), wait_task)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(waited["timedOut"], json!(false));
        assert!(waited["lastSeq"].as_u64().unwrap() > before_seq);

        // Wait for @mention-woken reviewer-2 to finish and post another result!
        wait_worker_status(&broker, &swarm.id, "reviewer-2", &["idle"]).await;

        // Close worker-1 cleanly.
        let after_close = broker
            .close_worker(&swarm.id, "reviewer-1", false)
            .await
            .unwrap();
        assert_eq!(
            after_close
                .workers
                .iter()
                .find(|w| w.name == "reviewer-1")
                .unwrap()
                .status,
            "closed"
        );

        // Delete swarm cleans up state & emits SwarmDeleted.
        assert!(broker
            .delete_swarm(&swarm.id, false)
            .await
            .unwrap()
            .is_some());
        assert!(broker.list_swarms(None).await.unwrap().is_empty());

        let mut saw_deleted = false;
        while let Ok(ev) = events_rx.try_recv() {
            if matches!(ev, CollabEvent::SwarmDeleted { ref swarm_id } if swarm_id == &swarm.id) {
                saw_deleted = true;
            }
        }
        assert!(saw_deleted);
        broker.shutdown().await;
    }

    #[tokio::test]
    async fn broker_permission_request_resolve_and_cancel_without_deadlock() {
        let tmp = TempDir::new("claudinal-broker-perm");
        let work_dir = tmp.0.join("workspace");
        std::fs::create_dir_all(&work_dir).unwrap();
        let broker = CollabBroker::new_in(tmp.0.join("store"));

        // Part 1: permission_approve + resolve_permission completes cleanly.
        let mut settings = mock_acp_settings("perm-approve", "permission_approve");
        settings
            .enabled_providers
            .extend(["perm-cancel".into(), "auth-err".into()]);
        settings.custom_acp_providers.push(CustomAcpProviderConfig {
            id: "perm-cancel".into(),
            label: "Mock Cancel".into(),
            command: std::env::current_exe().unwrap().display().to_string(),
            args: vec![
                "--exact".into(),
                "collab::acp::tests::mock_acp_child_process".into(),
                "--nocapture".into(),
            ],
            env: HashMap::from([("CLAUDINAL_MOCK_ACP_MODE".into(), "permission_cancel".into())]),
            responsibility_scope: "test".into(),
            enabled: true,
        });
        settings.custom_acp_providers.push(CustomAcpProviderConfig {
            id: "auth-err".into(),
            label: "Mock Auth".into(),
            command: std::env::current_exe().unwrap().display().to_string(),
            args: vec![
                "--exact".into(),
                "collab::acp::tests::mock_acp_child_process".into(),
                "--nocapture".into(),
            ],
            env: HashMap::from([("CLAUDINAL_MOCK_ACP_MODE".into(), "auth_error".into())]),
            responsibility_scope: "test".into(),
            enabled: true,
        });

        let swarm = broker
            .create_swarm(CollabCreateSwarmRequest {
                cwd: work_dir.display().to_string(),
                title: "Perm Test".into(),
                goal: "Test permissions & cancel".into(),
                claude_session_id: None,
                mode: None,
                max_workers: Some(4),
                max_challenge_rounds: Some(3),
                settings: Some(settings),
            })
            .await
            .unwrap();

        broker
            .add_worker(
                CollabAddWorkerRequest {
                    swarm_id: swarm.id.clone(),
                    name: "approver".into(),
                    role: "Builder".into(),
                    provider: "perm-approve".into(),
                    brief: "Run command".into(),
                    workspace_mode: Some("inherit".into()),
                    write_allowed: Some(true),
                    allowed_paths: Some(vec![".".into()]),
                    permission_policy: Some("ask_user".into()),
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
                None,
            )
            .await
            .unwrap();

        let waiting =
            wait_worker_status(&broker, &swarm.id, "approver", &["waiting_permission"]).await;
        assert_eq!(waiting.pending_permissions.len(), 1);
        let req_id = waiting.pending_permissions[0].id.clone();
        let reporter = TokenScope {
            role: "worker".into(),
            swarm_id: Some(swarm.id.clone()),
            worker_name: Some("approver".into()),
            cwd: None,
            runtime_session_id: None,
            settings: broker.effective_settings(Some(&swarm.id), None),
        };
        for (text, ok) in [("", false), ("@coordinator [STATUS] Tests started", true)] {
            assert_eq!(
                broker
                    .execute_broker_action(
                        &reporter,
                        "swarm_board_post",
                        json!({
                            "swarmId": swarm.id, "text": text
                        })
                    )
                    .await
                    .is_ok(),
                ok
            );
        }
        let queued = broker
            .send_to_worker(
                CollabSendWorkerRequest {
                    swarm_id: swarm.id.clone(),
                    worker_name: "approver".into(),
                    message: "Review the next file".into(),
                    challenge: None,
                    context_note: None,
                    evidence_refs: None,
                    context_seqs: None,
                },
                None,
            )
            .await
            .unwrap();
        assert_eq!(queued.workers[0].status, "waiting_permission");
        assert_eq!(
            build_wait_payload(&queued, queued.last_seq, false)["allWorkersIdle"],
            false
        );

        broker
            .resolve_permission(&swarm.id, &req_id, Some("allow_once"), false)
            .await
            .unwrap();
        let next = broker
            .wait_for_board(&swarm.id, Some(queued.last_seq), true, 10)
            .await
            .unwrap();
        assert_eq!(next["timedOut"], false);
        assert_eq!(next["allWorkersIdle"], false);
        assert!(next["newMessages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["author"] == "approver"
                && m["text"].as_str().unwrap().contains("hello world")));
        let next_id = next["pendingPermissions"][0]["id"].as_str().unwrap();
        assert_ne!(next_id, req_id);
        let explicit = "@coordinator [RESULT] Second review verified";
        broker
            .execute_broker_action(
                &reporter,
                "swarm_board_post",
                json!({
                    "swarmId": swarm.id, "text": explicit
                }),
            )
            .await
            .unwrap();
        broker
            .resolve_permission(&swarm.id, next_id, Some("allow_once"), false)
            .await
            .unwrap();
        let done = wait_worker_status(&broker, &swarm.id, "approver", &["idle"]).await;
        assert_eq!(
            done.board.iter().filter(|m| m.author == "approver").count(),
            3
        );
        assert_eq!(done.workers[0].last_summary.as_deref(), Some(explicit));
        let late = broker
            .wait_for_board(&swarm.id, Some(done.last_seq), true, 1)
            .await
            .unwrap();
        assert_eq!(late["timedOut"], false);
        assert_eq!(late["workersSummary"][0]["lastSummary"], explicit);
        assert!(done.pending_permissions.is_empty());

        // Part 2: cancel_worker with pending permission MUST NOT deadlock!
        broker
            .add_worker(
                CollabAddWorkerRequest {
                    swarm_id: swarm.id.clone(),
                    name: "canceller".into(),
                    role: "Builder".into(),
                    provider: "perm-cancel".into(),
                    brief: "Cancel while awaiting permission".into(),
                    workspace_mode: Some("inherit".into()),
                    write_allowed: Some(true),
                    allowed_paths: Some(vec![".".into()]),
                    permission_policy: Some("ask_user".into()),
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
                None,
            )
            .await
            .unwrap();
        wait_worker_status(&broker, &swarm.id, "canceller", &["waiting_permission"]).await;

        let cancelled = tokio::time::timeout(
            Duration::from_secs(5),
            broker.cancel_worker(&swarm.id, "canceller"),
        )
        .await
        .expect("cancel_worker must not deadlock")
        .unwrap();
        assert_eq!(
            cancelled
                .workers
                .iter()
                .find(|w| w.name == "canceller")
                .unwrap()
                .status,
            "cancelled"
        );
        assert!(cancelled.pending_permissions.is_empty());

        // Part 3: `-32000` auth required surfaces `auth_required` status + entry.
        broker
            .add_worker(
                CollabAddWorkerRequest {
                    swarm_id: swarm.id.clone(),
                    name: "unauthed".into(),
                    role: "Reviewer".into(),
                    provider: "auth-err".into(),
                    brief: "Needs auth".into(),
                    workspace_mode: Some("inherit".into()),
                    write_allowed: Some(false),
                    allowed_paths: None,
                    permission_policy: Some("ask_user".into()),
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
                None,
            )
            .await
            .unwrap();
        let auth_state =
            wait_worker_status(&broker, &swarm.id, "unauthed", &["auth_required"]).await;
        let unauthed = auth_state
            .workers
            .iter()
            .find(|w| w.name == "unauthed")
            .unwrap();
        assert!(unauthed.entries.iter().any(|e| e.kind == "auth_required"));

        broker.shutdown().await;
    }

    #[tokio::test]
    async fn broker_tcp_auth_and_worker_role_max_depth_enforcement() {
        let tmp = TempDir::new("claudinal-broker-tcp");
        let work_dir = tmp.0.join("workspace");
        std::fs::create_dir_all(&work_dir).unwrap();
        let broker = CollabBroker::new_in(tmp.0.join("store"));
        let settings = mock_acp_settings("mock-acp", "normal");

        let coord_env = broker
            .coordinator_env(
                &work_dir.display().to_string(),
                Some("rt-1".into()),
                Some(settings.clone()),
            )
            .await
            .unwrap();
        let url = coord_env["CLAUDINAL_COLLAB_BROKER_URL"].clone();
        let coord_token = coord_env["CLAUDINAL_COLLAB_BROKER_TOKEN"].clone();

        // 1) Invalid token is rejected.
        let unauth = tcp_call(
            &url,
            json!({ "token": "bad-token", "action": "swarm_status", "arguments": {} }),
        )
        .await;
        assert_eq!(unauth["ok"], json!(false));
        assert!(unauth["error"].as_str().unwrap().contains("unauthorized"));

        // 2) Coordinator token creates a swarm.
        let created = tcp_call(
            &url,
            json!({
                "token": coord_token,
                "action": "swarm_create",
                "arguments": {
                    "title": "TCP Swarm",
                    "goal": "Test MaxDepth=1"
                }
            }),
        )
        .await;
        assert_eq!(created["ok"], json!(true), "created={created}");
        let swarm_id = created["result"]["id"].as_str().unwrap().to_string();

        // 3) Mint a worker token scoped to that swarm.
        let worker_env = broker
            .mint_worker_env(
                &swarm_id,
                "auditor",
                &work_dir.display().to_string(),
                &settings,
            )
            .await
            .unwrap();
        let worker_token = worker_env["CLAUDINAL_COLLAB_BROKER_TOKEN"].clone();

        // 4) Worker token CANNOT call `swarm_add_worker` or `swarm_create` (MaxDepth = 1!).
        let forbidden_add = tcp_call(
            &url,
            json!({
                "token": worker_token,
                "action": "swarm_add_worker",
                "arguments": {
                    "swarmId": swarm_id,
                    "name": "sub-worker",
                    "role": "Sneaky",
                    "provider": "mock-acp",
                    "brief": "Escape!"
                }
            }),
        )
        .await;
        assert_eq!(forbidden_add["ok"], json!(false));
        assert!(forbidden_add["error"]
            .as_str()
            .unwrap()
            .contains("MaxDepth=1"));

        // 5) Worker token CAN post to its own swarm's board, and author is forced to "auditor" (anti-spoofing!).
        let posted = tcp_call(
            &url,
            json!({
                "token": worker_token,
                "action": "swarm_board_post",
                "arguments": {
                    "swarmId": swarm_id,
                    "author": "coordinator",
                    "text": "@coordinator [DONE] Audit complete"
                }
            }),
        )
        .await;
        assert_eq!(posted["ok"], json!(true), "posted={posted}");
        assert_eq!(posted["result"]["author"], json!("auditor"));
        assert_eq!(posted["result"]["seq"], json!(1));

        // 6) Worker token CAN read its own board, but CANNOT read a different swarm's board.
        let read_ok = tcp_call(
            &url,
            json!({
                "token": worker_token,
                "action": "swarm_board_read",
                "arguments": { "sinceSeq": 0 }
            }),
        )
        .await;
        assert_eq!(read_ok["ok"], json!(true));
        assert_eq!(read_ok["result"]["messages"].as_array().unwrap().len(), 1);

        let read_other = tcp_call(
            &url,
            json!({
                "token": worker_token,
                "action": "swarm_board_read",
                "arguments": { "swarmId": "swarm-other" }
            }),
        )
        .await;
        assert_eq!(read_other["ok"], json!(false));
        assert!(read_other["error"].as_str().unwrap().contains("forbidden"));

        broker.shutdown().await;
    }

    #[tokio::test]
    async fn broker_verify_swarm_runs_supervised_shell_and_posts_result() {
        let tmp = TempDir::new("claudinal-broker-verify");
        let work_dir = tmp.0.join("workspace");
        std::fs::create_dir_all(&work_dir).unwrap();
        let broker = CollabBroker::new_in(tmp.0.join("store"));

        let swarm = broker
            .create_swarm(CollabCreateSwarmRequest {
                cwd: work_dir.display().to_string(),
                title: "Verify Test".into(),
                goal: "Run echo".into(),
                claude_session_id: None,
                mode: None,
                max_workers: None,
                max_challenge_rounds: None,
                settings: None,
            })
            .await
            .unwrap();

        let verified = broker
            .verify_swarm(CollabVerifySwarmRequest {
                swarm_id: swarm.id.clone(),
                command: "echo swarm-verify-ok".into(),
                cwd: None,
                worker_name: None,
            })
            .await
            .unwrap();
        assert_eq!(verified.verifications.len(), 1);
        assert_eq!(verified.verifications[0].exit_code, 0);
        assert!(verified.verifications[0]
            .stdout_preview
            .contains("swarm-verify-ok"));
        assert!(verified
            .board
            .iter()
            .any(|m| m.tags.contains(&"RESULT".to_string())));

        broker.shutdown().await;
    }

    #[test]
    fn readonly_worker_cannot_auto_approve_writes_or_unclassified_tools() {
        for kind in [
            Some("edit"),
            Some("delete"),
            Some("move"),
            Some("execute"),
            Some("other"),
            None,
        ] {
            assert_eq!(automatic_permission("auto_allow", false, kind), Some(false));
            assert_eq!(automatic_permission("read_only", true, kind), Some(false));
        }
        assert_eq!(
            automatic_permission("auto_allow", false, Some("read")),
            Some(true)
        );
        assert_eq!(automatic_permission("ask_user", true, Some("edit")), None);
    }

    #[tokio::test]
    async fn broker_set_worker_config_and_auto_allow_and_read_only_policies() {
        let tmp = TempDir::new("claudinal-broker-policies");
        let work_dir = tmp.0.join("workspace");
        std::fs::create_dir_all(&work_dir).unwrap();
        let broker = CollabBroker::new_in(tmp.0.join("store"));

        let mut settings = mock_acp_settings("perm-mock", "permission_approve");
        settings.default_permission_policy = "auto_allow".into();
        let swarm = broker
            .create_swarm(CollabCreateSwarmRequest {
                cwd: work_dir.display().to_string(),
                title: "Policy Test".into(),
                goal: "Test auto_allow, read_only, and set_worker_config".into(),
                claude_session_id: None,
                mode: None,
                max_workers: Some(4),
                max_challenge_rounds: Some(2),
                settings: Some(settings),
            })
            .await
            .unwrap();

        // auto_allow worker should finish turn without ever stalling on pending_permissions!
        broker
            .add_worker(
                CollabAddWorkerRequest {
                    swarm_id: swarm.id.clone(),
                    name: "auto-builder".into(),
                    role: "Builder".into(),
                    provider: "perm-mock".into(),
                    brief: "Run command automatically".into(),
                    workspace_mode: Some("inherit".into()),
                    write_allowed: Some(true),
                    allowed_paths: Some(vec![".".into()]),
                    permission_policy: Some("auto_allow".into()),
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
                None,
            )
            .await
            .unwrap();
        let after_auto = wait_worker_status(&broker, &swarm.id, "auto-builder", &["idle"]).await;
        assert!(after_auto.pending_permissions.is_empty());

        let mut edits = mock_acp_settings("perm-mock", "permission_approve");
        edits.session_permission_mode = Some("acceptEdits".into());
        broker
            .post_board(
                CollabPostBoardRequest {
                    swarm_id: swarm.id.clone(),
                    author: Some("user".into()),
                    text: "@auto-builder Review again".into(),
                    reply_to_seq: None,
                    wake_mentions: Some(true),
                },
                Some(edits.clone()),
            )
            .await
            .unwrap();
        let awaiting = broker
            .wait_for_board(&swarm.id, None, true, 10)
            .await
            .unwrap();
        assert_eq!(awaiting["allWorkersIdle"], false);
        let approval = awaiting["pendingPermissions"][0]["id"].as_str().unwrap();
        broker
            .resolve_permission(&swarm.id, approval, Some("allow_once"), false)
            .await
            .unwrap();
        wait_worker_status(&broker, &swarm.id, "auto-builder", &["idle"]).await;
        edits.session_permission_mode = Some("plan".into());
        broker
            .send_to_worker(
                CollabSendWorkerRequest {
                    swarm_id: swarm.id.clone(),
                    worker_name: "auto-builder".into(),
                    message: "Review the plan".into(),
                    challenge: None,
                    context_note: None,
                    evidence_refs: None,
                    context_seqs: None,
                },
                Some(edits),
            )
            .await
            .unwrap();
        let planned = wait_worker_status(&broker, &swarm.id, "auto-builder", &["idle"]).await;
        assert!(!planned.workers[0].write_allowed);
        assert_eq!(planned.workers[0].permission_policy, "read_only");
        assert!(broker
            .set_worker_config(&swarm.id, "auto-builder", "mode", "auto", None)
            .await
            .is_err());

        // set_worker_config switches mode live via ACP `session/set_config_option`.
        let updated = broker
            .set_worker_config(&swarm.id, "auto-builder", "mode", "plan", None)
            .await
            .unwrap();
        let w = updated
            .workers
            .iter()
            .find(|w| w.name == "auto-builder")
            .unwrap();
        assert_eq!(w.mode.as_deref(), Some("plan"));
        assert!(w
            .config_options
            .iter()
            .any(|opt| opt.id == "mode" && opt.current_value == "plan"));

        // read_only worker auto-rejects mutating `execute` permission and completes without stalling!
        broker
            .add_worker(
                CollabAddWorkerRequest {
                    swarm_id: swarm.id.clone(),
                    name: "ro-auditor".into(),
                    role: "Auditor".into(),
                    provider: "perm-mock".into(),
                    brief: "Attempt execute under read_only".into(),
                    workspace_mode: Some("inherit".into()),
                    write_allowed: Some(false),
                    allowed_paths: None,
                    permission_policy: Some("read_only".into()),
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
                None,
            )
            .await
            .unwrap();
        let after_ro = wait_worker_status(&broker, &swarm.id, "ro-auditor", &["idle"]).await;
        assert!(after_ro.pending_permissions.is_empty());

        broker.shutdown().await;
    }

    #[tokio::test]
    async fn broker_worktree_worker_and_session_cascade_delete() {
        let tmp = TempDir::new("claudinal-broker-worktree");
        let repo = tmp.0.join("repo");
        std::fs::create_dir_all(&repo).unwrap();

        let run_git = |args: &[&str]| {
            let mut cmd = std::process::Command::new("git");
            cmd.arg("-C").arg(&repo).args(args);
            crate::child_process::hide_std_window(&mut cmd);
            let out = cmd.output().unwrap();
            assert!(out.status.success(), "git {args:?} failed");
        };
        run_git(&["init"]);
        run_git(&["config", "user.email", "test@claudinal.local"]);
        run_git(&["config", "user.name", "Claudinal Test"]);
        std::fs::write(repo.join("README.md"), "hello\n").unwrap();
        run_git(&["add", "."]);
        run_git(&["commit", "-m", "initial"]);

        let broker = CollabBroker::new_in(tmp.0.join("store"));
        let settings = mock_acp_settings("mock-acp", "normal");

        let swarm = broker
            .create_swarm(CollabCreateSwarmRequest {
                cwd: repo.display().to_string(),
                title: "Worktree Test".into(),
                goal: "Test isolated worktree lifecycle".into(),
                claude_session_id: Some("claude-sess-cascade".into()),
                mode: Some("parallel_write".into()),
                max_workers: Some(4),
                max_challenge_rounds: Some(3),
                settings: Some(settings),
            })
            .await
            .unwrap();

        let mut request = CollabAddWorkerRequest {
            swarm_id: swarm.id.clone(),
            name: "wt-coder".into(),
            role: "Coder".into(),
            provider: "mock-acp".into(),
            brief: "Work in isolated worktree".into(),
            workspace_mode: Some("worktree".into()),
            write_allowed: Some(true),
            allowed_paths: Some(vec!["../outside".into()]),
            permission_policy: Some("auto_allow".into()),
            model: None,
            thought_level: None,
            mode: None,
            clear_on_new_task: None,
            context_mode: None,
            fork_from_worker: None,
            context_note: None,
            evidence_refs: None,
            context_seqs: None,
        };
        let error = broker.add_worker(request.clone(), None).await.unwrap_err();
        assert!(error.to_string().contains("outside workspace"));
        request.allowed_paths = Some(vec![".".into()]);
        broker.add_worker(request.clone(), None).await.unwrap();
        let mut cascade_worker = request;
        cascade_worker.name = "cascade".into();

        let state = wait_worker_status(&broker, &swarm.id, "wt-coder", &["idle"]).await;
        let worker = state.workers.iter().find(|w| w.name == "wt-coder").unwrap();
        assert_eq!(worker.workspace_mode, "worktree");
        assert!(worker
            .worktree_branch
            .as_deref()
            .unwrap_or("")
            .starts_with("claudinal/swarm-"));
        let wt_path = PathBuf::from(&worker.cwd);
        assert!(wt_path.is_dir());
        assert_ne!(wt_path, repo);

        let mut caller = TokenScope {
            role: "coordinator".into(),
            swarm_id: None,
            worker_name: None,
            cwd: Some(repo.display().to_string()),
            runtime_session_id: None,
            settings: mock_acp_settings("mock-acp", "normal"),
        };
        let request = json!({"swarmId": swarm.id, "workerName": "wt-coder", "strategy": "squash"});
        std::fs::write(wt_path.join("merge.txt"), "accepted work").unwrap();
        for mode in ["plan", "acceptEdits", "default"] {
            caller.settings.session_permission_mode = Some(mode.into());
            assert!(broker
                .execute_broker_action(&caller, "swarm_merge", request.clone())
                .await
                .unwrap_err()
                .to_string()
                .contains("全部权限"));
        }
        caller.settings.session_permission_mode = Some("fullAccess".into());
        caller.cwd = Some(tmp.0.display().to_string());
        assert!(broker
            .execute_broker_action(&caller, "swarm_merge", request.clone())
            .await
            .unwrap_err()
            .to_string()
            .contains("当前项目"));
        assert!(!repo.join("merge.txt").exists());
        caller.cwd = Some(repo.display().to_string());
        let mut request = request;
        request["cleanup"] = json!(true);
        let merged = broker
            .execute_broker_action(&caller, "swarm_merge", request)
            .await
            .unwrap();
        assert_eq!(merged["merge"]["status"], "merged");
        assert_eq!(merged["cleaned"], true);
        assert_eq!(
            std::fs::read_to_string(repo.join("merge.txt")).unwrap(),
            "accepted work"
        );
        assert!(!wt_path.exists());

        broker.add_worker(cascade_worker, None).await.unwrap();
        let state = wait_worker_status(&broker, &swarm.id, "cascade", &["idle"]).await;
        let cascade_path = PathBuf::from(
            &state
                .workers
                .iter()
                .find(|w| w.name == "cascade")
                .unwrap()
                .cwd,
        );
        assert!(cascade_path.is_dir());

        // Session deletion cascades to swarm deletion AND cleans up the worktree directory!
        let deleted = broker
            .delete_swarms_for_session(&repo.display().to_string(), "claude-sess-cascade")
            .await
            .unwrap();
        assert_eq!(deleted, 1);
        assert!(!cascade_path.exists());
        assert!(broker.list_swarms(None).await.unwrap().is_empty());

        broker.shutdown().await;
    }

    #[tokio::test]
    async fn broker_stage3_regression_prompt_auth_teardown_perm_swarm_guard_and_shutdown_sync() {
        let tmp = TempDir::new("claudinal-broker-stage3");
        let work_dir = tmp.0.join("workspace");
        std::fs::create_dir_all(&work_dir).unwrap();
        let broker = CollabBroker::new_in(tmp.0.join("store"));

        let mut settings = mock_acp_settings("prompt-auth", "prompt_auth_error");
        settings.enabled_providers.push("perm-block".into());
        settings.custom_acp_providers.push(CustomAcpProviderConfig {
            id: "perm-block".into(),
            label: "Mock Perm Block".into(),
            command: std::env::current_exe().unwrap().display().to_string(),
            args: vec![
                "--exact".into(),
                "collab::acp::tests::mock_acp_child_process".into(),
                "--nocapture".into(),
            ],
            env: HashMap::from([(
                "CLAUDINAL_MOCK_ACP_MODE".into(),
                "permission_approve".into(),
            )]),
            responsibility_scope: "test".into(),
            enabled: true,
        });

        let swarm1 = broker
            .create_swarm(CollabCreateSwarmRequest {
                cwd: work_dir.display().to_string(),
                title: "Swarm 1".into(),
                goal: "Regression test".into(),
                claude_session_id: None,
                mode: None,
                max_workers: Some(4),
                max_challenge_rounds: Some(2),
                settings: Some(settings.clone()),
            })
            .await
            .unwrap();
        let swarm2 = broker
            .create_swarm(CollabCreateSwarmRequest {
                cwd: work_dir.display().to_string(),
                title: "Swarm 2".into(),
                goal: "Other swarm".into(),
                claude_session_id: None,
                mode: None,
                max_workers: Some(4),
                max_challenge_rounds: Some(2),
                settings: Some(settings),
            })
            .await
            .unwrap();

        // 1) AuthRequired (-32000) during `session/prompt` MUST evict cached ACP session so retry respawns cleanly.
        broker
            .add_worker(
                CollabAddWorkerRequest {
                    swarm_id: swarm1.id.clone(),
                    name: "reauth-worker".into(),
                    role: "Reviewer".into(),
                    provider: "prompt-auth".into(),
                    brief: "Trigger prompt auth error".into(),
                    workspace_mode: Some("inherit".into()),
                    write_allowed: Some(false),
                    allowed_paths: None,
                    permission_policy: Some("ask_user".into()),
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
                None,
            )
            .await
            .unwrap();
        wait_worker_status(&broker, &swarm1.id, "reauth-worker", &["auth_required"]).await;
        let cached_acp = broker
            .inner
            .live_workers
            .get(&(swarm1.id.clone(), "reauth-worker".into()))
            .and_then(|h| h.current_acp());
        assert!(
            cached_acp.is_none(),
            "stale unauthenticated ACP session must be evicted after -32000 on session/prompt"
        );

        // 2) resolve_permission with wrong swarmId MUST NOT evict the real pending permission!
        broker
            .add_worker(
                CollabAddWorkerRequest {
                    swarm_id: swarm1.id.clone(),
                    name: "perm-guard".into(),
                    role: "Builder".into(),
                    provider: "perm-block".into(),
                    brief: "Wait for permission".into(),
                    workspace_mode: Some("inherit".into()),
                    write_allowed: Some(true),
                    allowed_paths: Some(vec![".".into()]),
                    permission_policy: Some("ask_user".into()),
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
                None,
            )
            .await
            .unwrap();
        let waiting =
            wait_worker_status(&broker, &swarm1.id, "perm-guard", &["waiting_permission"]).await;
        let req_id = waiting.pending_permissions[0].id.clone();

        // Wrong swarmId fails WITHOUT deleting pending permission.
        assert!(broker
            .resolve_permission(&swarm2.id, &req_id, Some("allow_once"), false)
            .await
            .is_err());
        assert!(broker.inner.pending_permissions.contains_key(&req_id));

        // 3) Peer post while worker is NOT idle MUST NOT burn its peer_wake_count budget!
        let handle_before = broker
            .inner
            .live_workers
            .get(&(swarm1.id.clone(), "perm-guard".into()))
            .unwrap()
            .value()
            .clone();
        assert_eq!(handle_before.peer_wake_count.load(Ordering::SeqCst), 0);
        broker
            .post_board(
                CollabPostBoardRequest {
                    swarm_id: swarm1.id.clone(),
                    author: Some("reauth-worker".into()),
                    text: "@all [STATUS] ping while perm-guard is busy".into(),
                    reply_to_seq: None,
                    wake_mentions: Some(true),
                },
                None,
            )
            .await
            .unwrap();
        assert_eq!(
            handle_before.peer_wake_count.load(Ordering::SeqCst),
            0,
            "busy/waiting worker must not burn peer_wake_count"
        );

        // 4) shutdown_sync() terminates in-flight ACP worker cleanly without hanging!
        broker.shutdown_sync();
        assert!(broker.inner.live_workers.is_empty());
        assert!(broker.inner.pending_permissions.is_empty());
    }

    fn sample_worker(
        write_allowed: bool,
        permission_policy: &str,
        mode: Option<&str>,
    ) -> SwarmWorker {
        SwarmWorker {
            id: "w-1".into(),
            name: "coder".into(),
            role: "Coder".into(),
            provider: "codex".into(),
            protocol: "native_codex".into(),
            model: None,
            thought_level: None,
            mode: mode.map(str::to_string),
            workspace_mode: "inherit".into(),
            cwd: "/workspace/demo".into(),
            worktree_branch: None,
            write_allowed,
            allowed_paths: if write_allowed {
                vec![".".into()]
            } else {
                vec![]
            },
            permission_policy: permission_policy.into(),
            assigned_permission_policy: None,
            full_access: false,
            permission_caveat: None,
            clear_on_new_task: false,
            context_mode: None,
            forked_from: None,
            forked: None,
            context_note: None,
            evidence_refs: Vec::new(),
            context_seqs: Vec::new(),
            status: "starting".into(),
            external_session_id: None,
            config_options: Vec::new(),
            entries: Vec::new(),
            turn_start_seq: 0,
            changed_files: Vec::new(),
            change_notice: None,
            challenge_round: 0,
            usage: None,
            last_summary: None,
            created_at: "2026-12-09T00:00:00Z".into(),
            updated_at: "2026-12-09T00:00:00Z".into(),
        }
    }

    #[test]
    fn full_access_and_policy_alignment_for_acp_codex_and_claude() {
        // 1) resolve_worker_policy respects plan/read_only and follow_session inheritance.
        let mut full_settings = CollabRuntimeSettings::default();
        full_settings.default_permission_policy = "follow_session".into();
        full_settings.session_permission_mode = Some("fullAccess".into());

        let inherited = resolve_worker_policy(&full_settings, None, None);
        assert_eq!(
            inherited,
            EffectiveCollabPolicy {
                write_allowed: true,
                permission_policy: "auto_allow".into(),
                full_access: true,
            }
        );

        let follow_explicit = resolve_worker_policy(&full_settings, None, Some("follow_session"));
        assert_eq!(follow_explicit, inherited);

        // Explicit write_allowed=false normalizes to read_only even under ask_user so read-only
        // workers never prompt for harmless read/search/think tools.
        let ro_override = resolve_worker_policy(&full_settings, Some(false), None);
        assert_eq!(
            ro_override,
            EffectiveCollabPolicy {
                write_allowed: false,
                permission_policy: "read_only".into(),
                full_access: false,
            }
        );
        let ro_ask_user = resolve_worker_policy(&full_settings, Some(false), Some("ask_user"));
        assert_eq!(
            ro_ask_user,
            EffectiveCollabPolicy {
                write_allowed: false,
                permission_policy: "read_only".into(),
                full_access: false,
            }
        );

        // In plan mode, write_allowed=Some(true) WITHOUT overriding permission_policy stays read-only.
        let mut plan_settings = CollabRuntimeSettings::default();
        plan_settings.session_permission_mode = Some("plan".into());
        assert_eq!(
            resolve_worker_policy(&plan_settings, Some(true), None),
            EffectiveCollabPolicy {
                write_allowed: false,
                permission_policy: "read_only".into(),
                full_access: false,
            }
        );

        // 2) Antigravity ACP gets `--dangerously-skip-permissions` iff worker_full_access is true (and never duplicated).
        let agy_launch = ResolvedProviderLaunch {
            id: "antigravity".into(),
            label: "Antigravity".into(),
            protocol: "acp".into(),
            executable: PathBuf::from("agy"),
            base_args: vec!["acp".into()],
            env: HashMap::new(),
            is_antigravity: true,
            permission_caveat: None,
        };
        let cfg_full = build_acp_launch_config(&agy_launch, "/workspace/demo", true);
        assert_eq!(cfg_full.args, vec!["acp", "--dangerously-skip-permissions"]);
        let cfg_normal = build_acp_launch_config(&agy_launch, "/workspace/demo", false);
        assert_eq!(cfg_normal.args, vec!["acp"]);

        let mut agy_already = agy_launch.clone();
        agy_already
            .base_args
            .push("--dangerously-skip-permissions".into());
        let cfg_dedup = build_acp_launch_config(&agy_already, "/workspace/demo", true);
        assert_eq!(
            cfg_dedup.args,
            vec!["acp", "--dangerously-skip-permissions"]
        );

        // Non-antigravity ACP does NOT get `--dangerously-skip-permissions`.
        let mut other_acp = agy_launch.clone();
        other_acp.is_antigravity = false;
        assert_eq!(
            build_acp_launch_config(&other_acp, "/workspace/demo", true).args,
            vec!["acp"]
        );

        // 3) ACP auto-mode selection picks plan / auto / accept-edits / default accurately.
        let advertised_all = vec![WorkerConfigOption {
            id: "mode".into(),
            name: "Mode".into(),
            category: Some("mode".into()),
            current_value: "default".into(),
            options: vec![
                crate::collab::types::WorkerConfigOptionChoice {
                    value: "default".into(),
                    name: "Default".into(),
                    description: None,
                },
                crate::collab::types::WorkerConfigOptionChoice {
                    value: "plan".into(),
                    name: "Plan".into(),
                    description: None,
                },
                crate::collab::types::WorkerConfigOptionChoice {
                    value: "accept-edits".into(),
                    name: "Accept Edits".into(),
                    description: None,
                },
                crate::collab::types::WorkerConfigOptionChoice {
                    value: "auto".into(),
                    name: "Auto".into(),
                    description: None,
                },
            ],
        }];
        let advertised_no_auto = vec![WorkerConfigOption {
            id: "mode".into(),
            name: "Mode".into(),
            category: Some("mode".into()),
            current_value: "default".into(),
            options: vec![
                crate::collab::types::WorkerConfigOptionChoice {
                    value: "default".into(),
                    name: "Default".into(),
                    description: None,
                },
                crate::collab::types::WorkerConfigOptionChoice {
                    value: "accept-edits".into(),
                    name: "Accept Edits".into(),
                    description: None,
                },
            ],
        }];
        assert_eq!(
            select_default_acp_mode(
                &sample_worker(false, "read_only", None),
                false,
                &advertised_all
            ),
            Some("plan".into())
        );
        assert_eq!(
            select_default_acp_mode(
                &sample_worker(true, "auto_allow", None),
                true,
                &advertised_all
            ),
            Some("auto".into())
        );
        assert_eq!(
            select_default_acp_mode(
                &sample_worker(true, "auto_allow", None),
                true,
                &advertised_no_auto
            ),
            Some("accept-edits".into())
        );
        assert_eq!(
            select_default_acp_mode(
                &sample_worker(true, "auto_allow", None),
                false,
                &advertised_all
            ),
            Some("accept-edits".into())
        );
        assert_eq!(
            select_default_acp_mode(
                &sample_worker(true, "ask_user", None),
                false,
                &advertised_all
            ),
            None
        );

        // 4) Native Codex: full-access passes `--dangerously-bypass-approvals-and-sandbox` (no `--sandbox` / `-c`) on BOTH exec and resume!
        let w_full = sample_worker(true, "auto_allow", None);
        let codex_full_exec =
            build_native_worker_args("native_codex", &w_full, None, None, true, None).unwrap();
        assert!(codex_full_exec.contains(&"--dangerously-bypass-approvals-and-sandbox".to_string()));
        assert!(!codex_full_exec.contains(&"--sandbox".to_string()));
        assert!(!codex_full_exec.contains(&"windows.sandbox=unelevated".to_string()));

        let codex_full_resume =
            build_native_worker_args("native_codex", &w_full, Some("thread-9"), None, true, None)
                .unwrap();
        assert!(codex_full_resume.contains(&"resume".into()));
        assert!(
            codex_full_resume.contains(&"--dangerously-bypass-approvals-and-sandbox".to_string())
        );
        assert!(codex_full_resume.contains(&"thread-9".to_string()));
        assert!(!codex_full_resume.contains(&"--sandbox".to_string()));

        // Non-full-access Codex uses workspace-write vs read-only sandbox.
        let codex_write_exec =
            build_native_worker_args("native_codex", &w_full, None, None, false, None).unwrap();
        assert!(
            !codex_write_exec.contains(&"--dangerously-bypass-approvals-and-sandbox".to_string())
        );
        let sandbox_pos = codex_write_exec
            .iter()
            .position(|a| a == "--sandbox")
            .unwrap();
        assert_eq!(codex_write_exec[sandbox_pos + 1], "workspace-write");

        let w_ro = sample_worker(false, "read_only", None);
        let codex_ro_exec =
            build_native_worker_args("native_codex", &w_ro, None, None, false, None).unwrap();
        let ro_pos = codex_ro_exec.iter().position(|a| a == "--sandbox").unwrap();
        assert_eq!(codex_ro_exec[ro_pos + 1], "read-only");

        // 5) Native Claude: full-access -> bypassPermissions, write -> acceptEdits, read-only -> plan.
        let claude_full =
            build_native_worker_args("native_claude", &w_full, None, None, true, Some("sid-1"))
                .unwrap();
        let pm = claude_full
            .iter()
            .position(|a| a == "--permission-mode")
            .unwrap();
        assert_eq!(claude_full[pm + 1], "bypassPermissions");

        let claude_edits =
            build_native_worker_args("native_claude", &w_full, None, None, false, Some("sid-1"))
                .unwrap();
        let pm = claude_edits
            .iter()
            .position(|a| a == "--permission-mode")
            .unwrap();
        assert_eq!(claude_edits[pm + 1], "acceptEdits");

        let claude_plan =
            build_native_worker_args("native_claude", &w_ro, None, None, false, Some("sid-1"))
                .unwrap();
        let pm = claude_plan
            .iter()
            .position(|a| a == "--permission-mode")
            .unwrap();
        assert_eq!(claude_plan[pm + 1], "plan");

        // Explicit worker.mode overrides automatic selection.
        let w_explicit = sample_worker(true, "auto_allow", Some("default"));
        let claude_explicit = build_native_worker_args(
            "native_claude",
            &w_explicit,
            None,
            None,
            true,
            Some("sid-1"),
        )
        .unwrap();
        let pm = claude_explicit
            .iter()
            .position(|a| a == "--permission-mode")
            .unwrap();
        assert_eq!(claude_explicit[pm + 1], "default");
    }

    #[tokio::test]
    async fn broker_dispatch_mentions_tags_and_wait_for_idle_parallel_workers() {
        let tmp = TempDir::new("claudinal-broker-dispatch-wait");
        let work_dir = tmp.0.join("workspace");
        std::fs::create_dir_all(&work_dir).unwrap();
        let broker = CollabBroker::new_in(tmp.0.join("store"));

        let mut settings = mock_acp_settings("mock-acp", "normal");
        settings.default_permission_policy = "follow_session".into();
        settings.session_permission_mode = Some("bypassPermissions".into());

        let swarm = broker
            .create_swarm(CollabCreateSwarmRequest {
                cwd: work_dir.display().to_string(),
                title: "Router Worker Sync".into(),
                goal: "Test clean dispatch tags & wait_for_idle".into(),
                claude_session_id: None,
                mode: Some("parallel_write".into()),
                max_workers: Some(4),
                max_challenge_rounds: Some(2),
                settings: Some(settings),
            })
            .await
            .unwrap();

        // Dispatch two parallel workers whose briefs contain `[RESULT]` and `@coordinator` inside prose!
        let brief_a =
            "请审查并重构前端组件，完成后把结论作为 [RESULT] 发到 board 并通知 @coordinator";
        let brief_b = "请实现后端接口并运行测试，完成后用 @coordinator [RESULT] 汇报变更路径";

        let (snap_a, snap_b) = tokio::join!(
            broker.add_worker(
                CollabAddWorkerRequest {
                    swarm_id: swarm.id.clone(),
                    name: "copy-auditor".into(),
                    role: "Auditor".into(),
                    provider: "mock-acp".into(),
                    brief: brief_a.into(),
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
                CollabAddWorkerRequest {
                    swarm_id: swarm.id.clone(),
                    name: "backend-coder".into(),
                    role: "Backend".into(),
                    provider: "mock-acp".into(),
                    brief: brief_b.into(),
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
        let snap_a = snap_a.unwrap();
        let _snap_b = snap_b.unwrap();

        // Both workers inherit bypassPermissions -> write_allowed=true, permission_policy=auto_allow.
        let auditor = snap_a
            .workers
            .iter()
            .find(|w| w.name == "copy-auditor")
            .unwrap();
        assert!(auditor.write_allowed);
        assert_eq!(auditor.permission_policy, "auto_allow");

        // Coordinator's dispatch posts MUST have mentions == [worker_name] and tags == []!
        let current = broker.read_swarm(&swarm.id).await.unwrap();
        let dispatch_a = current
            .board
            .iter()
            .find(|m| m.author == "coordinator" && m.text.contains("copy-auditor"))
            .unwrap();
        assert_eq!(dispatch_a.mentions, vec!["copy-auditor"]);
        assert!(
            dispatch_a.tags.is_empty(),
            "task dispatch must never get a [RESULT] tag from body prose: {:?}",
            dispatch_a.tags
        );
        let dispatch_b = current
            .board
            .iter()
            .find(|m| m.author == "coordinator" && m.text.contains("backend-coder"))
            .unwrap();
        assert_eq!(dispatch_b.mentions, vec!["backend-coder"]);
        assert!(dispatch_b.tags.is_empty());

        // wait_for_board(since_seq = None, wait_for_idle = true) waits until BOTH parallel workers finish
        // and does NOT wake prematurely on coordinator's own dispatches!
        let waited = tokio::time::timeout(
            Duration::from_secs(15),
            broker.wait_for_board(&swarm.id, None, true, 15),
        )
        .await
        .expect("wait_for_board(wait_for_idle=true) should complete cleanly")
        .unwrap();
        assert_eq!(waited["timedOut"], json!(false));
        assert_eq!(waited["allWorkersIdle"], json!(true));
        let workers = waited["workersSummary"].as_array().unwrap();
        assert_eq!(workers.len(), 2);
        assert!(
            workers.iter().all(|w| w["status"] == json!("idle")),
            "every worker must be idle when wait_for_idle returns: {workers:?}"
        );

        let final_swarm = broker.read_swarm(&swarm.id).await.unwrap();
        assert!(final_swarm
            .board
            .iter()
            .any(|m| m.author == "copy-auditor" && m.tags.contains(&"RESULT".to_string())));
        assert!(final_swarm
            .board
            .iter()
            .any(|m| m.author == "backend-coder" && m.tags.contains(&"RESULT".to_string())));

        // send_to_worker keeps mentions == [worker_name] and ignores mid-prose [RESULT] / @coordinator.
        let after_send = broker
            .send_to_worker(
                CollabSendWorkerRequest {
                    swarm_id: swarm.id.clone(),
                    worker_name: "copy-auditor".into(),
                    message: "请补充测试，完成后发 [RESULT] 给 @coordinator".into(),
                    challenge: Some(false),
                    context_note: None,
                    evidence_refs: None,
                    context_seqs: None,
                },
                None,
            )
            .await
            .unwrap();
        let send_msg = after_send.board.last().unwrap();
        assert_eq!(send_msg.mentions, vec!["copy-auditor"]);
        assert!(send_msg.tags.is_empty());
        wait_worker_status(&broker, &swarm.id, "copy-auditor", &["idle"]).await;

        // Challenge sets tags == ["CHALLENGE"] and mentions == [worker_name].
        let after_challenge = broker
            .send_to_worker(
                CollabSendWorkerRequest {
                    swarm_id: swarm.id.clone(),
                    worker_name: "copy-auditor".into(),
                    message: "请修复第 42 行空指针，完成后发 [RESULT] 给 @coordinator".into(),
                    challenge: Some(true),
                    context_note: None,
                    evidence_refs: None,
                    context_seqs: None,
                },
                None,
            )
            .await
            .unwrap();
        let challenge_msg = after_challenge.board.last().unwrap();
        assert_eq!(challenge_msg.mentions, vec!["copy-auditor"]);
        assert_eq!(challenge_msg.tags, vec!["CHALLENGE"]);
        wait_worker_status(&broker, &swarm.id, "copy-auditor", &["idle"]).await;

        broker.shutdown().await;
    }

    #[tokio::test]
    async fn wait_for_board_with_none_since_does_not_wake_on_coordinator_dispatch_alone() {
        let tmp = TempDir::new("claudinal-broker-wait-none");
        let work_dir = tmp.0.join("workspace");
        std::fs::create_dir_all(&work_dir).unwrap();
        let broker = CollabBroker::new_in(tmp.0.join("store"));

        // Use permission_approve + ask_user so worker starts and blocks until permission arrives.
        let mut settings = mock_acp_settings("perm-mock", "permission_approve");
        settings.default_permission_policy = "ask_user".into();
        settings.allow_writes = true;

        let swarm = broker
            .create_swarm(CollabCreateSwarmRequest {
                cwd: work_dir.display().to_string(),
                title: "No Premature Wake".into(),
                goal: "Verify coordinator dispatch doesn't prematurely satisfy wait".into(),
                claude_session_id: None,
                mode: None,
                max_workers: Some(4),
                max_challenge_rounds: Some(2),
                settings: Some(settings),
            })
            .await
            .unwrap();

        // Dispatch worker -> creates seq #1 authored by coordinator, worker status == "starting".
        broker
            .add_worker(
                CollabAddWorkerRequest {
                    swarm_id: swarm.id.clone(),
                    name: "blocker".into(),
                    role: "Builder".into(),
                    provider: "perm-mock".into(),
                    brief: "Run gated command".into(),
                    workspace_mode: None,
                    write_allowed: Some(true),
                    allowed_paths: None,
                    permission_policy: Some("ask_user".into()),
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
                None,
            )
            .await
            .unwrap();

        // Wait with `since_seq = None, wait_for_idle = false`: MUST wait past coordinator's #1
        // until the permission request arrives (needs_attention)!
        let waited = tokio::time::timeout(
            Duration::from_secs(10),
            broker.wait_for_board(&swarm.id, None, false, 10),
        )
        .await
        .expect("wait_for_board should wake when permission prompt needs attention")
        .unwrap();
        assert_eq!(waited["timedOut"], json!(false));
        assert_eq!(
            waited["pendingPermissions"].as_array().unwrap().len(),
            1,
            "wait must not return before worker posts or needs attention; payload={waited}"
        );

        broker.shutdown().await;
    }

    #[test]
    fn workflow_hint_describes_delegate_mode_only_when_enabled() {
        let mut settings = CollabRuntimeSettings {
            default_provider: "codex".into(),
            ..Default::default()
        };
        assert!(!build_workflow_hint(&settings).contains("DELEGATE MODE"));
        settings.delegate_execution = true;
        let hint = build_workflow_hint(&settings);
        assert!(hint.contains("DELEGATE MODE"));
        assert!(hint.contains("provider \"codex\""));
        settings.session_permission_mode = Some("plan".into());
        let plan = build_workflow_hint(&settings);
        assert!(plan.contains("Keep every assignment read-only"));
        assert!(!plan.contains("Merge accepted worktrees"));
    }

    #[test]
    fn worker_reply_survives_history_trimming_and_stays_with_its_turn() {
        let mut w = sample_worker(false, "read_only", None);
        for _ in 0..MAX_WORKER_ENTRIES {
            append_or_push_text_entry(&mut w, "thought", "checking");
            append_or_push_text_entry(&mut w, "message", "previous");
        }
        w.turn_start_seq = w.entries.last().unwrap().seq;
        assert_eq!(current_worker_reply(&w), None);
        append_or_push_text_entry(&mut w, "message", "new");
        append_or_push_text_entry(&mut w, "message", " answer");
        assert_eq!(w.entries.len(), MAX_WORKER_ENTRIES);
        assert_eq!(current_worker_reply(&w), Some("new answer"));
    }

    #[tokio::test]
    async fn completed_empty_worker_turn_notifies_the_waiter() {
        let tmp = TempDir::new("claudinal-broker-empty-reply");
        let broker = CollabBroker::new_in(tmp.0.join("store"));
        let settings = mock_acp_settings("empty", "empty_reply");
        let swarm = broker
            .create_swarm(CollabCreateSwarmRequest {
                cwd: tmp.0.display().to_string(),
                title: "Empty reply".into(),
                goal: "Verify delivery".into(),
                claude_session_id: None,
                mode: None,
                max_workers: None,
                max_challenge_rounds: None,
                settings: Some(settings),
            })
            .await
            .unwrap();
        broker
            .add_worker(
                serde_json::from_value(json!({
                    "swarmId": swarm.id, "name": "reader", "role": "review", "provider": "empty",
                    "brief": "review", "writeAllowed": false
                }))
                .unwrap(),
                None,
            )
            .await
            .unwrap();
        let result = broker
            .wait_for_board(&swarm.id, Some(0), true, 10)
            .await
            .unwrap();
        assert_eq!(result["timedOut"], false);
        assert_eq!(result["allWorkersIdle"], true);
        assert_eq!(result["workersSummary"][0]["status"], "idle");
        let summary = result["workersSummary"][0]["lastSummary"].as_str().unwrap();
        assert!(summary.contains("未返回结果正文"));
        assert!(result["newMessages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["author"] == "reader" && m["text"] == summary));
        broker.shutdown().await;
    }

    #[test]
    fn task_and_mode_cannot_widen_the_session_grant() {
        for (mode, expected) in [
            ("plan", "read_only"),
            ("default", "ask_user"),
            ("acceptEdits", "accept_edits"),
        ] {
            let settings = CollabRuntimeSettings {
                session_permission_mode: Some(mode.into()),
                ..Default::default()
            };
            let grant = resolve_worker_policy(&settings, Some(true), Some("auto_allow"));
            assert_eq!(grant.permission_policy, expected);
            assert!(!grant.full_access);
            assert!(!permits_mode(&grant, "auto"));
            assert!(!permits_mode(&grant, "bypassPermissions"));
        }
        for kind in [Some("edit"), Some("read"), Some("search")] {
            assert_eq!(automatic_permission("accept_edits", true, kind), Some(true));
        }
        for kind in [Some("execute"), Some("other"), None] {
            assert_eq!(automatic_permission("accept_edits", true, kind), None);
        }
        let worker = sample_worker(false, "read_only", Some("bypassPermissions"));
        let args =
            build_native_worker_args("native_codex", &worker, Some("previous"), None, false, None)
                .unwrap();
        let sandbox = args.iter().position(|s| s == "--sandbox").unwrap();
        assert_eq!(args[sandbox + 1], "read-only");
        assert!(sandbox < args.iter().position(|s| s == "resume").unwrap());
        let worker = sample_worker(true, "ask_user", Some("acceptEdits"));
        let args =
            build_native_worker_args("native_claude", &worker, None, None, false, None).unwrap();
        assert_eq!(
            args[args.iter().position(|s| s == "--permission-mode").unwrap() + 1],
            "default"
        );
    }

    #[test]
    fn worker_system_contract_reflects_router_worker_boundaries() {
        let w_all = sample_worker(true, "auto_allow", None);
        let contract_all =
            build_worker_system_contract("sw-1", "Refactor", "Ship v2", &w_all, true);
        assert!(contract_all.contains("entire workspace (scoped to assigned responsibility)"));
        assert!(contract_all.contains("[RESULT]"));
        assert!(contract_all.contains("[QUESTION]"));

        let mut w_scoped = sample_worker(true, "auto_allow", None);
        w_scoped.allowed_paths = vec!["src-tauri/src/collab".into()];
        let contract_scoped =
            build_worker_system_contract("sw-1", "Refactor", "Ship v2", &w_scoped, false);
        assert!(contract_scoped.contains("src-tauri/src/collab"));
        assert!(contract_scoped.contains("@coordinator"));

        let w_ro = sample_worker(false, "read_only", None);
        let contract_ro = build_worker_system_contract("sw-1", "Audit", "Review", &w_ro, true);
        assert!(contract_ro.contains("read-only"));
    }

    #[tokio::test]
    async fn send_to_worker_challenge_and_post_board_wake_block_wait_for_idle_until_turn_completes()
    {
        let tmp = TempDir::new("claudinal-broker-challenge-wait-idle");
        let work_dir = tmp.0.join("workspace");
        std::fs::create_dir_all(&work_dir).unwrap();
        let broker = CollabBroker::new_in(tmp.0.join("store"));

        let mut settings = mock_acp_settings("mock-acp", "normal");
        settings.default_permission_policy = "follow_session".into();
        settings.session_permission_mode = Some("bypassPermissions".into());

        let swarm = broker
            .create_swarm(CollabCreateSwarmRequest {
                cwd: work_dir.display().to_string(),
                title: "Challenge Wait Sync".into(),
                goal: "Verify wait_for_idle waits after send_to_worker and post_board wakes".into(),
                claude_session_id: None,
                mode: Some("parallel_write".into()),
                max_workers: Some(4),
                max_challenge_rounds: Some(3),
                settings: Some(settings),
            })
            .await
            .unwrap();

        broker
            .add_worker(
                CollabAddWorkerRequest {
                    swarm_id: swarm.id.clone(),
                    name: "coder".into(),
                    role: "Coder".into(),
                    provider: "mock-acp".into(),
                    brief: "Initial implementation".into(),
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
                None,
            )
            .await
            .unwrap();

        let initial_wait = tokio::time::timeout(
            Duration::from_secs(15),
            broker.wait_for_board(&swarm.id, None, true, 15),
        )
        .await
        .expect("initial wait_for_idle should finish")
        .unwrap();
        assert_eq!(initial_wait["timedOut"], json!(false));
        assert_eq!(initial_wait["allWorkersIdle"], json!(true));

        // 1) Immediately follow `send_to_worker(challenge=true)` with `wait_for_board(None, true, 15)`:
        // worker MUST already be "starting"/"working" when `send_to_worker` returns, so
        // `wait_for_board` MUST NOT return early before the challenge turn posts its new result!
        let after_challenge = broker
            .send_to_worker(
                CollabSendWorkerRequest {
                    swarm_id: swarm.id.clone(),
                    worker_name: "coder".into(),
                    message: "Fix edge case on line 42".into(),
                    challenge: Some(true),
                    context_note: None,
                    evidence_refs: None,
                    context_seqs: None,
                },
                None,
            )
            .await
            .unwrap();
        let challenge_seq = after_challenge.last_seq;
        let challenge_worker = after_challenge
            .workers
            .iter()
            .find(|w| w.name == "coder")
            .unwrap();
        assert!(
            matches!(challenge_worker.status.as_str(), "starting" | "working"),
            "send_to_worker must transition idle worker to starting/working synchronously, got {}",
            challenge_worker.status
        );

        let waited_challenge = tokio::time::timeout(
            Duration::from_secs(15),
            broker.wait_for_board(&swarm.id, None, true, 15),
        )
        .await
        .expect("wait_for_idle after challenge should complete")
        .unwrap();
        assert_eq!(waited_challenge["timedOut"], json!(false));
        assert_eq!(waited_challenge["allWorkersIdle"], json!(true));
        assert!(
            waited_challenge["lastSeq"].as_u64().unwrap() > challenge_seq,
            "wait_for_idle returned prematurely before challenge worker turn finished: {waited_challenge}"
        );
        assert!(
            waited_challenge["newMessages"]
                .as_array()
                .unwrap()
                .iter()
                .any(
                    |m| m["author"] == json!("coder") && m["seq"].as_u64().unwrap() > challenge_seq
                ),
            "expected coder's post-challenge reply in newMessages: {waited_challenge}"
        );

        // 2) Same guarantee for `post_board` waking an idle worker via `@mention`!
        let mention_msg = broker
            .post_board(
                CollabPostBoardRequest {
                    swarm_id: swarm.id.clone(),
                    author: Some("user".into()),
                    text: "@coder [QUESTION] Double check error handling".into(),
                    reply_to_seq: None,
                    wake_mentions: Some(true),
                },
                None,
            )
            .await
            .unwrap();

        let waited_mention = tokio::time::timeout(
            Duration::from_secs(15),
            broker.wait_for_board(&swarm.id, None, true, 15),
        )
        .await
        .expect("wait_for_idle after @mention wake should complete")
        .unwrap();
        assert_eq!(waited_mention["timedOut"], json!(false));
        assert_eq!(waited_mention["allWorkersIdle"], json!(true));
        assert!(
            waited_mention["lastSeq"].as_u64().unwrap() > mention_msg.seq,
            "wait_for_idle returned prematurely before @mention-woken turn finished: {waited_mention}"
        );

        broker.shutdown().await;
    }

    fn make_board_msg(
        seq: u64,
        author: &str,
        text: &str,
        mentions: &[&str],
        tags: &[&str],
        reply_to_seq: Option<u64>,
        spill_path: Option<&str>,
    ) -> BoardMessage {
        BoardMessage {
            seq,
            id: format!("msg-{seq}"),
            swarm_id: "sw-test".into(),
            author: author.into(),
            author_provider: None,
            mentions: mentions.iter().map(|s| s.to_string()).collect(),
            tags: tags.iter().map(|s| s.to_string()).collect(),
            text: text.into(),
            reply_to_seq,
            spill_path: spill_path.map(str::to_string),
            created_at: "2026-12-09T00:00:00Z".into(),
        }
    }

    #[test]
    fn startup_context_retains_early_decisions_filters_noise_respects_minimal_and_spills() {
        let mut peer_a = sample_worker(true, "auto_allow", None);
        peer_a.name = "architect".into();
        peer_a.last_summary = Some("Chose SQLite + WAL mode".into());
        peer_a.changed_files = vec![
            crate::collab::store::FileChangeRecord {
                path: "src/db.rs".into(),
                change_type: "modified".into(),
                allowed: Some(true),
                diff_preview: None,
            },
            crate::collab::store::FileChangeRecord {
                path: "src/schema.sql".into(),
                change_type: "added".into(),
                allowed: Some(true),
                diff_preview: None,
            },
        ];

        let mut target = sample_worker(true, "auto_allow", None);
        target.protocol = "acp".into();
        target.name = "backend".into();
        target.context_mode = Some("handoff".into());
        target.context_note = Some("Short confirmed fact: use WAL".into());
        target.evidence_refs = vec!["src/db.rs:14".into(), "#2".into()];
        target.context_seqs = vec![4, 15];

        let long_result_text = format!("[RESULT] Deep trace: {}", "A".repeat(1500));
        let mut board = vec![
            make_board_msg(
                1,
                "coordinator",
                "@architect inspect db",
                &["architect"],
                &[],
                None,
                None,
            ),
            make_board_msg(
                2,
                "architect",
                "[DECISION] Foundational schema uses SQLite WAL",
                &["all"],
                &["DECISION"],
                None,
                None,
            ),
            make_board_msg(
                3,
                "architect",
                "[STATUS] scanning tables",
                &[],
                &["STATUS"],
                None,
                None,
            ),
            make_board_msg(
                4,
                "architect",
                "[RESULT] Short pinned conclusion",
                &["coordinator"],
                &["RESULT"],
                None,
                None,
            ),
        ];
        // Add 10+ later messages including routine [STATUS], coordinator dispatches, and peer [RESULT]s.
        for seq in 5..=14 {
            if seq % 3 == 0 {
                board.push(make_board_msg(
                    seq,
                    "coordinator",
                    &format!("@peer-{seq} unrelated task dispatch #{seq}"),
                    &[&format!("peer-{seq}")],
                    &[],
                    None,
                    None,
                ));
            } else if seq % 3 == 1 {
                board.push(make_board_msg(
                    seq,
                    "coder-x",
                    &format!("[STATUS] still compiling #{seq}"),
                    &[],
                    &["STATUS"],
                    None,
                    None,
                ));
            } else {
                board.push(make_board_msg(
                    seq,
                    "architect",
                    &format!("[RESULT] Peer result #{seq}"),
                    &["coordinator"],
                    &["RESULT"],
                    None,
                    None,
                ));
            }
        }
        board.push(make_board_msg(
            15,
            "researcher",
            &long_result_text,
            &["coordinator"],
            &["RESULT"],
            None,
            Some("/tmp/sw-test.spills/board-15.md"),
        ));
        // Own dispatch at #16 (must be skipped).
        board.push(make_board_msg(
            16,
            "coordinator",
            "@backend implement endpoint",
            &["backend"],
            &[],
            None,
            None,
        ));

        let swarm = SwarmSession {
            id: "sw-test".into(),
            title: "Context Handoff".into(),
            goal: "Verify digest".into(),
            cwd: "/repo".into(),
            claude_session_id: None,
            mode: "swarm".into(),
            status: "active".into(),
            max_workers: 4,
            max_challenge_rounds: 3,
            created_at: "2026-12-09T00:00:00Z".into(),
            updated_at: "2026-12-09T00:00:00Z".into(),
            last_seq: 16,
            workers: vec![peer_a.clone(), target.clone()],
            board: board.clone(),
            verifications: vec![],
            pending_permissions: vec![],
        };

        let ctx = build_startup_context(&swarm, &target, Some(16), true, |_, _| None).unwrap();
        // Section 1: short note + evidence refs.
        assert!(ctx.contains("Confirmed handoff note:\nShort confirmed fact: use WAL"));
        assert!(
            ctx.contains("Traceable evidence references (read on demand):\n- src/db.rs:14\n- #2")
        );
        // Section 2: #4 short inline, #15 long spilled with traceable swarm_board_read + file path!
        assert!(ctx.contains("#4 architect [RESULT]: [RESULT] Short pinned conclusion"));
        assert!(ctx.contains(
            "[Full text: call swarm_board_read(seqs=[15]) or read /tmp/sw-test.spills/board-15.md]"
        ));
        assert!(!ctx.contains(&"A".repeat(1200)));
        // Section 3: retains early #2 [DECISION] even after 12+ later messages!
        assert!(ctx
            .contains("- #2 architect [DECISION]: [DECISION] Foundational schema uses SQLite WAL"));
        assert!(ctx.contains("(2 changed files)"));
        assert!(ctx.contains("For full detail on any #seq, call swarm_board_read(seqs=[...]) or open its spill file."));
        // Excludes unrelated coordinator dispatches, routine [STATUS] chatter, and own dispatch #16.
        assert!(!ctx.contains("unrelated task dispatch"));
        assert!(!ctx.contains("still compiling"));
        assert!(!ctx.contains("scanning tables"));
        assert!(!ctx.contains("implement endpoint"));

        // Minimal mode: keeps explicit note/refs/contextSeqs, omits Section 3 digest!
        let mut minimal_target = target.clone();
        minimal_target.context_mode = Some("minimal".into());
        let min_ctx =
            build_startup_context(&swarm, &minimal_target, Some(16), true, |_, _| None).unwrap();
        assert!(min_ctx.contains("Short confirmed fact: use WAL"));
        assert!(min_ctx.contains("- src/db.rs:14"));
        assert!(min_ctx.contains("#4 architect [RESULT]"));
        assert!(!min_ctx.contains("Confirmed swarm decisions & results digest:"));
        assert!(!min_ctx.contains("Foundational schema uses SQLite WAL"));

        // Long context_note (>800 chars) spills cleanly to `handoff-<worker>.md`.
        let mut long_note_target = target.clone();
        long_note_target.context_note = Some("N".repeat(1000));
        let mut spilled_files: Vec<(String, usize)> = Vec::new();
        let spilled_ctx = build_startup_context(
            &swarm,
            &long_note_target,
            Some(16),
            true,
            |name, content| {
                spilled_files.push((name.to_string(), content.len()));
                Some(format!("/tmp/sw-test.spills/{name}"))
            },
        )
        .unwrap();
        assert_eq!(spilled_files, vec![("handoff-backend.md".into(), 1000)]);
        let inline_note =
            build_startup_context(&swarm, &long_note_target, Some(16), true, |_, _| None).unwrap();
        assert!(inline_note.contains(&"N".repeat(1000)));
        let mut native_target = long_note_target.clone();
        native_target.protocol = "native_codex".into();
        native_target.full_access = false;
        native_target.context_seqs.push(999);
        let native_context =
            build_startup_context(&swarm, &native_target, Some(16), true, |_, _| None).unwrap();
        assert!(!native_context.contains("swarm_board_read"));
        assert!(native_context.contains("#999: referenced board message not found"));
        assert!(
            native_context.contains(&swarm.board.iter().find(|msg| msg.seq == 15).unwrap().text)
        );
        assert!(spilled_ctx
            .contains("[Full handoff note spilled: read /tmp/sw-test.spills/handoff-backend.md]"));

        // Decision cap (>6 decisions): keeps earliest 2 + latest 4!
        let mut many_decisions_swarm = swarm.clone();
        many_decisions_swarm.board = (1..=8)
            .map(|seq| {
                make_board_msg(
                    seq,
                    "architect",
                    &format!("[DECISION] Rule #{seq}"),
                    &["all"],
                    &["DECISION"],
                    None,
                    None,
                )
            })
            .collect();
        let mut plain_target = sample_worker(false, "read_only", None);
        plain_target.name = "reviewer".into();
        plain_target.context_mode = Some("handoff".into());
        let dec_ctx =
            build_startup_context(&many_decisions_swarm, &plain_target, None, true, |_, _| {
                None
            })
            .unwrap();
        for kept in [1, 2, 5, 6, 7, 8] {
            assert!(
                dec_ctx.contains(&format!("- #{kept} architect [DECISION]:")),
                "expected decision #{kept} kept in digest:\n{dec_ctx}"
            );
        }
        for dropped in [3, 4] {
            assert!(
                !dec_ctx.contains(&format!("- #{dropped} architect [DECISION]:")),
                "expected middle decision #{dropped} dropped when >6:\n{dec_ctx}"
            );
        }

        // Fork fallback enrichment when `context_mode == "fork"` and `native_fork_used == false`.
        let mut fork_target = sample_worker(true, "auto_allow", None);
        fork_target.name = "forked".into();
        fork_target.context_mode = Some("fork".into());
        fork_target.protocol = "acp".into();
        fork_target.forked_from = Some("architect".into());
        let fallback_ctx = build_fork_fallback_handoff(&swarm, &fork_target).unwrap();
        assert!(fallback_ctx.contains("Fork fallback handoff from @architect:"));
        assert!(fallback_ctx.contains("Chose SQLite + WAL mode"));
        assert!(fallback_ctx.contains("src/db.rs, src/schema.sql"));
        assert!(fallback_ctx.contains("swarm_board_read(seqs=[14])"));

        // When native fork succeeded, no duplicate fork fallback block is appended.
        let native_fork_ctx =
            build_startup_context(&swarm, &fork_target, Some(16), true, |_, _| None).unwrap();
        assert!(!native_fork_ctx.contains("Fork fallback handoff from @architect:"));
    }

    #[test]
    fn relevance_filtered_wakeup_inlines_direct_and_decisions_indexes_peer_results_and_skips_noise()
    {
        let long_decision = format!("[DECISION] Full ADR: {}", "D".repeat(1400));
        let long_peer_result = format!("[RESULT] Verbose peer dump: {}", "P".repeat(400));
        let board = vec![
            // Prior message authored by `coder` (#1) so #4 can reply to it.
            make_board_msg(
                1,
                "coder",
                "[RESULT] Drafted API",
                &["coordinator"],
                &["RESULT"],
                None,
                None,
            ),
            // Unread starts after seq 1:
            make_board_msg(
                2,
                "coordinator",
                "@other-worker do unrelated task",
                &["other-worker"],
                &[],
                None,
                None,
            ),
            make_board_msg(
                3,
                "other-worker",
                "[STATUS] reading files",
                &[],
                &["STATUS"],
                None,
                None,
            ),
            make_board_msg(
                4,
                "reviewer",
                "Looks good on line 12",
                &[],
                &[],
                Some(1),
                None,
            ),
            make_board_msg(
                5,
                "architect",
                &long_decision,
                &[],
                &["DECISION"],
                None,
                Some("/tmp/sw.spills/board-5.md"),
            ),
            make_board_msg(
                6,
                "peer-1",
                "[RESULT] Peer 1 ok",
                &["coordinator"],
                &["RESULT"],
                None,
                None,
            ),
            make_board_msg(
                7,
                "peer-2",
                "[RESULT] Peer 2 ok",
                &["coordinator"],
                &["RESULT"],
                None,
                None,
            ),
            make_board_msg(
                8,
                "peer-3",
                "[RESULT] Peer 3 ok",
                &["coordinator"],
                &["RESULT"],
                None,
                None,
            ),
            make_board_msg(
                9,
                "peer-4",
                "[DONE] Peer 4 ok",
                &["coordinator"],
                &["DONE"],
                None,
                None,
            ),
            make_board_msg(
                10,
                "peer-5",
                &long_peer_result,
                &["coordinator"],
                &["RESULT"],
                None,
                Some("/tmp/sw.spills/board-10.md"),
            ),
            make_board_msg(
                11,
                "coder",
                "@all [STATUS] my own message",
                &["all"],
                &["STATUS"],
                None,
                None,
            ),
            make_board_msg(
                12,
                "coordinator",
                "@all please freeze schema",
                &["all"],
                &[],
                None,
                None,
            ),
            make_board_msg(
                13,
                "reviewer",
                "@coder [QUESTION] Check null case",
                &["coder"],
                &["QUESTION"],
                None,
                None,
            ),
        ];

        let mut worker = sample_worker(false, "read_only", None);
        worker.name = "coder".into();
        worker.protocol = "acp".into();
        let prompt = format_unread_board_prompt(&board, &worker, 1, 13);

        // Direct / relevant messages inlined: reply-to-coder (#4), [DECISION] (#5 spilled), @all (#12), @coder (#13).
        assert!(prompt.contains("#4 reviewer: Looks good on line 12"));
        assert!(prompt.contains("#5 architect [DECISION]:"));
        assert!(prompt.contains(
            "[Full text: call swarm_board_read(seqs=[5]) or read /tmp/sw.spills/board-5.md]"
        ));
        assert!(!prompt.contains(&"D".repeat(1200)));
        assert!(prompt.contains("#12 coordinator: @all please freeze schema"));
        assert!(prompt.contains("#13 reviewer [QUESTION]: @coder [QUESTION] Check null case"));

        // Unrelated peer [RESULT]/[DONE] rendered ONLY as compact 1-line index capped at 4 most recent (#7..#10, dropping #6).
        assert!(prompt.contains("Other unread peer results"));
        assert!(!prompt.contains("#6 peer-1"));
        assert!(prompt.contains("- #7 peer-2 [RESULT]:"));
        assert!(prompt.contains("- #8 peer-3 [RESULT]:"));
        assert!(prompt.contains("- #9 peer-4 [DONE]:"));
        assert!(prompt.contains("- #10 peer-5 [RESULT]:"));
        assert!(prompt.contains("swarm_board_read(seqs=[10]) or read /tmp/sw.spills/board-10.md"));
        assert!(!prompt.contains(&"P".repeat(250)));

        // Completely skips unrelated coordinator dispatches (#2), [STATUS] noise (#3), and own messages (#11).
        assert!(!prompt.contains("do unrelated task"));
        assert!(!prompt.contains("reading files"));
        assert!(!prompt.contains("my own message"));

        worker.context_mode = Some("minimal".into());
        let isolated = format_unread_board_prompt(&board, &worker, 1, 13);
        for seq in ["#4 ", "#12 ", "#13 "] {
            assert!(isolated.contains(seq));
        }
        assert!(!isolated.contains("[DECISION]"));
        assert!(!isolated.contains("peer-"));
    }

    #[test]
    fn native_claude_and_codex_fork_args_and_workflow_contract_rules() {
        let mut w_claude = sample_worker(true, "auto_allow", None);
        w_claude.provider = "claude".into();
        w_claude.protocol = "native_claude".into();
        let claude_fork = build_native_worker_args(
            "native_claude",
            &w_claude,
            None,
            Some("claude-src-99"),
            true,
            None,
        )
        .unwrap();
        assert_eq!(
            claude_fork,
            vec![
                "-p",
                "--output-format",
                "stream-json",
                "--verbose",
                "--permission-mode",
                "bypassPermissions",
                "--resume",
                "claude-src-99",
                "--fork-session",
            ]
        );
        assert!(!claude_fork.contains(&"--session-id".to_string()));

        let mut w_codex = sample_worker(true, "auto_allow", None);
        w_codex.model = Some("o3".into());
        let codex_fork_full = build_native_worker_args(
            "native_codex",
            &w_codex,
            None,
            Some("codex-thread-7"),
            true,
            None,
        )
        .unwrap();
        assert_eq!(
            codex_fork_full,
            vec![
                "exec",
                "--dangerously-bypass-approvals-and-sandbox",
                "fork",
                "--json",
                "--skip-git-repo-check",
                "--model",
                "o3",
                "codex-thread-7",
                "-",
            ]
        );
        assert!(!codex_fork_full.contains(&"resume".to_string()));
        assert!(!codex_fork_full.contains(&"--cd".to_string()));

        let codex_fork_sandboxed = build_native_worker_args(
            "native_codex",
            &w_codex,
            None,
            Some("codex-thread-7"),
            false,
            None,
        )
        .unwrap();
        let sandbox_pos = codex_fork_sandboxed
            .iter()
            .position(|a| a == "--sandbox")
            .unwrap();
        let fork_pos = codex_fork_sandboxed
            .iter()
            .position(|a| a == "fork")
            .unwrap();
        assert!(sandbox_pos < fork_pos);
        assert_eq!(codex_fork_sandboxed[sandbox_pos + 1], "workspace-write");
        assert!(codex_fork_sandboxed.contains(&"codex-thread-7".to_string()));
        assert_eq!(codex_fork_sandboxed.last().map(String::as_str), Some("-"));

        // Verify workflow hint includes all 3 context-handoff golden rules.
        let hint = build_workflow_hint(&CollabRuntimeSettings::default());
        assert!(hint.contains("swarm_send"));
        assert!(hint.contains("contextNote"));
        assert!(hint.contains("evidenceRefs"));
        assert!(hint.contains("contextSeqs"));
        assert!(hint.contains("contextMode=\"fork\""));
        assert!(hint.contains("contextMode=\"minimal\""));

        // Verify worker system contract instructs structured lean [RESULT].
        let contract = build_worker_system_contract("sw-1", "Handoff", "Goal", &w_codex, true);
        assert!(contract.contains("file:line"));
        assert!(contract.contains("verification status"));
        assert!(contract.contains("seqs=[...]"));
    }

    #[tokio::test]
    async fn broker_board_spill_targeted_seqs_read_and_delete_cleanup() {
        let tmp = TempDir::new("claudinal-broker-spill-seqs");
        let work_dir = tmp.0.join("workspace");
        std::fs::create_dir_all(&work_dir).unwrap();
        let store_dir = tmp.0.join("store");
        let broker = CollabBroker::new_in(store_dir.clone());

        let swarm = broker
            .create_swarm(CollabCreateSwarmRequest {
                cwd: work_dir.display().to_string(),
                title: "Spill Test".into(),
                goal: "Test Inline & Spill".into(),
                claude_session_id: None,
                mode: None,
                max_workers: None,
                max_challenge_rounds: None,
                settings: None,
            })
            .await
            .unwrap();

        let short_msg = broker
            .post_board(
                CollabPostBoardRequest {
                    swarm_id: swarm.id.clone(),
                    author: Some("architect".into()),
                    text: "[DECISION] Short decision".into(),
                    reply_to_seq: None,
                    wake_mentions: Some(false),
                },
                None,
            )
            .await
            .unwrap();
        assert_eq!(short_msg.spill_path, None);

        let long_text = format!("[RESULT] Large trace: {}", "Z".repeat(1600));
        let long_msg = broker
            .post_board(
                CollabPostBoardRequest {
                    swarm_id: swarm.id.clone(),
                    author: Some("auditor".into()),
                    text: long_text.clone(),
                    reply_to_seq: None,
                    wake_mentions: Some(false),
                },
                None,
            )
            .await
            .unwrap();
        let spill_path = long_msg
            .spill_path
            .as_deref()
            .expect("long board message must spill to disk");
        assert!(Path::new(spill_path).is_file());
        assert_eq!(std::fs::read_to_string(spill_path).unwrap(), long_text);

        let scope = TokenScope {
            role: "coordinator".into(),
            swarm_id: None,
            worker_name: None,
            cwd: Some(work_dir.display().to_string()),
            runtime_session_id: None,
            settings: CollabRuntimeSettings::default(),
        };
        let read_res = broker
            .execute_broker_action(
                &scope,
                "swarm_board_read",
                json!({
                    "swarmId": swarm.id,
                    "sinceSeq": 999,
                    "seqs": [long_msg.seq, short_msg.seq, long_msg.seq, 777]
                }),
            )
            .await
            .unwrap();
        let msgs = read_res["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0]["seq"], json!(short_msg.seq));
        assert_eq!(msgs[1]["seq"], json!(long_msg.seq));
        assert_eq!(msgs[1]["text"], json!(long_text));
        assert_eq!(msgs[1]["spillPath"], json!(spill_path));
        let empty = broker
            .execute_broker_action(
                &scope,
                "swarm_board_read",
                json!({"swarmId": swarm.id, "seqs": []}),
            )
            .await
            .unwrap();
        assert_eq!(empty["messages"], json!([]));
        assert!(broker
            .execute_broker_action(
                &scope,
                "swarm_board_read",
                json!({"swarmId": swarm.id, "seqs": ["bad"]})
            )
            .await
            .is_err());
        let waited = broker
            .wait_for_board(&swarm.id, Some(short_msg.seq), false, 1)
            .await
            .unwrap();
        let excerpt = waited["newMessages"][0]["text"].as_str().unwrap();
        assert!(excerpt.contains(&format!("swarm_board_read(seqs=[{}])", long_msg.seq)));
        assert!(!excerpt.contains(&"Z".repeat(1000)));

        // Deleting swarm cleans up the `.spills` directory as well!
        let spills_dir =
            crate::collab::store::swarm_spills_dir_in(&store_dir.join("swarms"), &swarm.id)
                .unwrap();
        assert!(spills_dir.is_dir());
        assert!(broker
            .delete_swarm(&swarm.id, false)
            .await
            .unwrap()
            .is_some());
        assert!(!spills_dir.exists());
        broker.shutdown().await;
    }

    #[tokio::test]
    async fn native_fork_rejection_retries_once_and_followups_resume_the_child() {
        let tmp = TempDir::new("claudinal-native-fork");
        let script = tmp.0.join("worker.cjs");
        std::fs::write(&script, r#"#!/usr/bin/env node
const fs = require('node:fs');
const args = process.argv.slice(2);
const prompt = fs.readFileSync(0, 'utf8');
fs.appendFileSync('calls.jsonl', JSON.stringify({args, prompt}) + '\n');
const emit = value => process.stdout.write(JSON.stringify(value) + '\n');
if (args.includes('--fork-session')) {
    if (prompt.includes('STARTED_THEN_FAILED')) {
        emit({type:'assistant', message:{content:[{type:'text', text:'already started'}]}});
    }
    emit({type:'result', is_error:true, num_turns:0, startup_failure_reason:'resume_target_not_found', session_id:'00000000-0000-4000-8000-000000000099'});
    process.exitCode = 1;
} else {
    const flag = args.includes('--resume') ? '--resume' : '--session-id';
    emit({type:'result', is_error:false, session_id:args[args.indexOf(flag)+1], result:'X'.repeat(3200)+'REPORT_TAIL'});
}
"#).unwrap();
        #[cfg(windows)]
        let exe = {
            let shim = tmp.0.join("claude.cmd");
            std::fs::write(&shim, "@node \"%~dp0worker.cjs\" %*\r\n").unwrap();
            shim
        };
        #[cfg(unix)]
        let exe = {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
            script
        };
        let settings = CollabRuntimeSettings {
            enabled: true,
            enabled_providers: vec!["claude".into()],
            provider_paths: HashMap::from([("claude".into(), exe.display().to_string())]),
            ..Default::default()
        };
        let broker = CollabBroker::new_in(tmp.0.join("store"));
        let parent = Uuid::new_v4().to_string();
        let swarm = broker
            .create_swarm(
                serde_json::from_value(json!({
                    "cwd": tmp.0, "title":"Fork recovery", "goal":"test",
                    "claudeSessionId":parent, "settings":settings
                }))
                .unwrap(),
            )
            .await
            .unwrap();
        let add = |name: &str, brief: &str| {
            serde_json::from_value(json!({
            "swarmId":swarm.id, "name":name, "role":"reader", "brief":brief, "provider":"claude",
            "workspaceMode":"inherit", "writeAllowed": false, "contextMode":"fork", "contextNote":"Evidence A"
        })).unwrap()
        };
        broker
            .add_worker(add("reader", "Check evidence"), None)
            .await
            .unwrap();
        let done = wait_worker_status(&broker, &swarm.id, "reader", &["idle"]).await;
        let worker = &done.workers[0];
        let child = worker.external_session_id.as_ref().unwrap();
        assert_ne!(child, &parent);
        assert_ne!(child, "00000000-0000-4000-8000-000000000099");
        assert_eq!(worker.forked, Some(false));
        assert!(!worker
            .last_summary
            .as_ref()
            .unwrap()
            .contains("REPORT_TAIL"));
        let result = done.board.iter().find(|m| m.author == "reader").unwrap();
        assert!(result.text.ends_with("REPORT_TAIL"));
        assert_eq!(
            std::fs::read_to_string(result.spill_path.as_ref().unwrap()).unwrap(),
            result.text
        );

        broker
            .send_to_worker(
                serde_json::from_value(
                    json!({"swarmId":swarm.id,"workerName":"reader","message":"Continue"}),
                )
                .unwrap(),
                None,
            )
            .await
            .unwrap();
        wait_worker_status(&broker, &swarm.id, "reader", &["idle"]).await;
        broker
            .add_worker(add("late", "STARTED_THEN_FAILED"), None)
            .await
            .unwrap();
        let failed = wait_worker_status(&broker, &swarm.id, "late", &["failed"]).await;
        assert!(failed
            .workers
            .iter()
            .find(|w| w.name == "late")
            .unwrap()
            .external_session_id
            .is_none());
        let calls: Vec<Value> = std::fs::read_to_string(tmp.0.join("calls.jsonl"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(calls.len(), 4);
        assert!(calls[0]["args"]
            .as_array()
            .unwrap()
            .contains(&json!(parent)));
        assert!(!calls[0]["prompt"]
            .as_str()
            .unwrap()
            .contains("Fork fallback handoff:"));
        assert!(calls[1]["prompt"]
            .as_str()
            .unwrap()
            .contains("Fork fallback handoff:"));
        assert!(calls[1]["prompt"].as_str().unwrap().contains("Evidence A"));
        assert!(calls[2]["args"].as_array().unwrap().contains(&json!(child)));
        assert_eq!(
            calls[2]["prompt"].as_str().unwrap().trim(),
            "Task / Message:\nContinue"
        );
        assert!(native_fork_startup_error("native_codex", &parent, &format!("Error: thread/fork: thread/fork failed: no rollout found for thread id {parent} (code -32600)")));
        assert!(!native_fork_startup_error(
            "native_codex",
            &parent,
            "Error: network timeout"
        ));
        assert!(native_fork_startup_error("native_codex", &parent, &format!(
            "WARNING: proceeding without PATH aliases\nError: thread/fork: thread/fork failed: invalid paginated history lineage for {parent}: missing source rollout (code -32600)")));
        broker.shutdown().await;
    }

    #[tokio::test]
    async fn broker_acp_native_fork_fallbacks_and_send_handoff_end_to_end() {
        let tmp = TempDir::new("claudinal-broker-fork-handoff");
        let work_dir = tmp.0.join("workspace");
        std::fs::create_dir_all(&work_dir).unwrap();
        let prompt_log_a = tmp.0.join("prompts-a.jsonl");
        let prompt_log_b = tmp.0.join("prompts-b.jsonl");
        let prompt_log_err = tmp.0.join("prompts-err.jsonl");

        let mk_provider = |id: &str, mode: &str, log_path: &Path| CustomAcpProviderConfig {
            id: id.into(),
            label: format!("Mock ({id})"),
            command: std::env::current_exe().unwrap().display().to_string(),
            args: vec![
                "--exact".into(),
                "collab::acp::tests::mock_acp_child_process".into(),
                "--nocapture".into(),
            ],
            env: HashMap::from([
                ("CLAUDINAL_MOCK_ACP_MODE".into(), mode.into()),
                (
                    "CLAUDINAL_MOCK_ACP_PROMPT_LOG".into(),
                    log_path.display().to_string(),
                ),
            ]),
            responsibility_scope: "test".into(),
            enabled: true,
        };

        let mut settings = CollabRuntimeSettings::default();
        settings.enabled = true;
        settings.default_provider = "mock-acp-a".into();
        settings.enabled_providers = vec![
            "mock-acp-a".into(),
            "mock-acp-b".into(),
            "mock-acp-fork-err".into(),
        ];
        settings.custom_acp_providers = vec![
            mk_provider("mock-acp-a", "normal", &prompt_log_a),
            mk_provider("mock-acp-b", "resume_error", &prompt_log_b),
            mk_provider("mock-acp-fork-err", "fork_error", &prompt_log_err),
        ];

        let broker = CollabBroker::new_in(tmp.0.join("store"));
        let swarm = broker
            .create_swarm(CollabCreateSwarmRequest {
                cwd: work_dir.display().to_string(),
                title: "Fork & Handoff E2E".into(),
                goal: "Verify ACP fork, fallback, and send handoff".into(),
                claude_session_id: Some("host-claude-1".into()),
                mode: Some("swarm".into()),
                max_workers: Some(6),
                max_challenge_rounds: Some(3),
                settings: Some(settings),
            })
            .await
            .unwrap();

        // Validation: unknown contextMode and missing forkFromWorker fail cleanly.
        assert!(broker
            .add_worker(
                CollabAddWorkerRequest {
                    swarm_id: swarm.id.clone(),
                    name: "bad-mode".into(),
                    role: "Test".into(),
                    provider: "mock-acp-a".into(),
                    brief: "Invalid mode".into(),
                    workspace_mode: None,
                    write_allowed: Some(false),
                    allowed_paths: None,
                    permission_policy: Some("read_only".into()),
                    model: None,
                    thought_level: None,
                    mode: None,
                    clear_on_new_task: None,
                    context_mode: Some("bogus".into()),
                    fork_from_worker: None,
                    context_note: None,
                    evidence_refs: None,
                    context_seqs: None,
                },
                None,
            )
            .await
            .is_err());

        assert!(broker
            .add_worker(
                CollabAddWorkerRequest {
                    swarm_id: swarm.id.clone(),
                    name: "bad-fork".into(),
                    role: "Test".into(),
                    provider: "mock-acp-a".into(),
                    brief: "Missing source".into(),
                    workspace_mode: None,
                    write_allowed: Some(false),
                    allowed_paths: None,
                    permission_policy: Some("read_only".into()),
                    model: None,
                    thought_level: None,
                    mode: None,
                    clear_on_new_task: None,
                    context_mode: Some("fork".into()),
                    fork_from_worker: Some("nonexistent".into()),
                    context_note: None,
                    evidence_refs: None,
                    context_seqs: None,
                },
                None,
            )
            .await
            .is_err());

        // 1) Spawn source worker on `mock-acp-a` and wait until idle (`external_session_id = "mock-sess-1"`).
        broker
            .add_worker(
                CollabAddWorkerRequest {
                    swarm_id: swarm.id.clone(),
                    name: "source".into(),
                    role: "Lead".into(),
                    provider: "mock-acp-a".into(),
                    brief: "Analyze architecture".into(),
                    workspace_mode: Some("inherit".into()),
                    write_allowed: Some(false),
                    allowed_paths: None,
                    permission_policy: Some("read_only".into()),
                    model: None,
                    thought_level: None,
                    mode: None,
                    clear_on_new_task: None,
                    context_mode: Some("handoff".into()),
                    fork_from_worker: None,
                    context_note: None,
                    evidence_refs: None,
                    context_seqs: None,
                },
                None,
            )
            .await
            .unwrap();
        let after_source = wait_worker_status(&broker, &swarm.id, "source", &["idle"]).await;
        assert_eq!(
            after_source.workers[0].external_session_id.as_deref(),
            Some("mock-sess-1")
        );

        // 2) Same-provider ACP fork succeeds via `session/fork` (`mock-fork-mock-sess-1`), NO fallback block!
        broker
            .add_worker(
                CollabAddWorkerRequest {
                    swarm_id: swarm.id.clone(),
                    name: "forked-same".into(),
                    role: "Follow-on".into(),
                    provider: "mock-acp-a".into(),
                    brief: "Continue with forked session".into(),
                    workspace_mode: Some("inherit".into()),
                    write_allowed: Some(false),
                    allowed_paths: None,
                    permission_policy: Some("read_only".into()),
                    model: None,
                    thought_level: None,
                    mode: None,
                    clear_on_new_task: None,
                    context_mode: Some("fork".into()),
                    fork_from_worker: Some("source".into()),
                    context_note: Some("Schema confirmed".into()),
                    evidence_refs: Some(vec!["src/schema.rs:10".into()]),
                    context_seqs: None,
                },
                None,
            )
            .await
            .unwrap();
        let after_same = wait_worker_status(&broker, &swarm.id, "forked-same", &["idle"]).await;
        let forked_same = after_same
            .workers
            .iter()
            .find(|w| w.name == "forked-same")
            .unwrap();
        assert_eq!(
            forked_same.external_session_id.as_deref(),
            Some("mock-fork-mock-sess-1")
        );
        let summary = summarize_workers(&after_same.workers);
        let forked_summary = summary
            .iter()
            .find(|w| w["name"] == json!("forked-same"))
            .unwrap();
        assert_eq!(forked_summary["contextMode"], json!("fork"));
        assert_eq!(forked_summary["forkedFrom"], json!("source"));
        assert_eq!(forked_summary["forked"], true);

        let log_a = std::fs::read_to_string(&prompt_log_a).unwrap();
        let forked_prompt_line = log_a
            .lines()
            .map(|l| serde_json::from_str::<Value>(l).unwrap())
            .find(|v| v["sessionId"] == json!("mock-fork-mock-sess-1"))
            .expect("expected prompt sent to forked ACP session");
        let forked_prompt = forked_prompt_line["prompt"].as_str().unwrap();
        assert!(forked_prompt.contains("Schema confirmed"));
        assert!(forked_prompt.contains("- src/schema.rs:10"));
        assert!(!forked_prompt.contains("Fork fallback handoff from @source:"));

        // 3) Cross-provider fork (`mock-acp-a` -> `mock-acp-b`) falls back cleanly to `session/new` + fallback handoff!
        broker
            .add_worker(
                CollabAddWorkerRequest {
                    swarm_id: swarm.id.clone(),
                    name: "forked-cross".into(),
                    role: "Cross-provider".into(),
                    provider: "mock-acp-b".into(),
                    brief: "Take over on provider B".into(),
                    workspace_mode: Some("inherit".into()),
                    write_allowed: Some(false),
                    allowed_paths: None,
                    permission_policy: Some("read_only".into()),
                    model: None,
                    thought_level: None,
                    mode: None,
                    clear_on_new_task: None,
                    context_mode: Some("fork".into()),
                    fork_from_worker: Some("source".into()),
                    context_note: None,
                    evidence_refs: None,
                    context_seqs: None,
                },
                None,
            )
            .await
            .unwrap();
        let after_cross = wait_worker_status(&broker, &swarm.id, "forked-cross", &["idle"]).await;
        let forked_cross = after_cross
            .workers
            .iter()
            .find(|w| w.name == "forked-cross")
            .unwrap();
        assert_eq!(
            forked_cross.external_session_id.as_deref(),
            Some("mock-sess-1")
        );
        let log_b = std::fs::read_to_string(&prompt_log_b).unwrap();
        assert_eq!(forked_cross.forked, Some(false));
        assert!(log_b.contains("Fork fallback handoff from @source:"));
        assert!(log_b.contains("hello world"));

        // Simulate a cold ACP connection whose stored session has expired.
        let cross_handle = broker
            .inner
            .live_workers
            .get(&(swarm.id.clone(), "forked-cross".into()))
            .unwrap()
            .clone();
        let old = cross_handle.take_acp().unwrap();
        old.abort_pumps();
        old.client.terminate_now();
        broker.send_to_worker(serde_json::from_value(json!({"swarmId":swarm.id,"workerName":"forked-cross","message":"Continue cold task", "contextNote":"Fresh cue"})).unwrap(), None).await.unwrap();
        wait_worker_status(&broker, &swarm.id, "forked-cross", &["idle"]).await;
        let cold_log = std::fs::read_to_string(&prompt_log_b).unwrap();
        let cold: Value = serde_json::from_str(cold_log.lines().last().unwrap()).unwrap();
        let cold_prompt = cold["prompt"].as_str().unwrap();
        assert!(cold_prompt.contains("Your previous result:\nhello world"));
        assert!(cold_prompt.contains("Confirmed swarm decisions & results digest:"));
        assert!(cold_prompt.contains("Continue cold task"));
        assert_eq!(cold_prompt.matches("Fresh cue").count(), 1);

        // 4) ACP `session/fork` RPC error falls back gracefully to `session/new` + fallback handoff!
        broker
            .add_worker(
                CollabAddWorkerRequest {
                    swarm_id: swarm.id.clone(),
                    name: "err-source".into(),
                    role: "Source".into(),
                    provider: "mock-acp-fork-err".into(),
                    brief: "Initial run".into(),
                    workspace_mode: Some("inherit".into()),
                    write_allowed: Some(false),
                    allowed_paths: None,
                    permission_policy: Some("read_only".into()),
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
                None,
            )
            .await
            .unwrap();
        wait_worker_status(&broker, &swarm.id, "err-source", &["idle"]).await;

        broker
            .add_worker(
                CollabAddWorkerRequest {
                    swarm_id: swarm.id.clone(),
                    name: "err-forked".into(),
                    role: "ForkFallback".into(),
                    provider: "mock-acp-fork-err".into(),
                    brief: "Try fork then fallback".into(),
                    workspace_mode: Some("inherit".into()),
                    write_allowed: Some(false),
                    allowed_paths: None,
                    permission_policy: Some("read_only".into()),
                    model: None,
                    thought_level: None,
                    mode: None,
                    clear_on_new_task: None,
                    context_mode: Some("fork".into()),
                    fork_from_worker: Some("err-source".into()),
                    context_note: None,
                    evidence_refs: None,
                    context_seqs: None,
                },
                None,
            )
            .await
            .unwrap();
        let after_err_fork = wait_worker_status(&broker, &swarm.id, "err-forked", &["idle"]).await;
        let err_forked = after_err_fork
            .workers
            .iter()
            .find(|w| w.name == "err-forked")
            .unwrap();
        assert_eq!(
            err_forked.external_session_id.as_deref(),
            Some("mock-sess-1")
        );
        let log_err = std::fs::read_to_string(&prompt_log_err).unwrap();
        assert!(log_err.contains("Fork fallback handoff from @err-source:"));

        // 5) `send_to_worker` with `contextNote` (short & spilled) + `evidenceRefs` + `contextSeqs`!
        let long_decision = format!("[DECISION] Critical contract: {}", "Q".repeat(1500));
        let dec_msg = broker
            .post_board(
                CollabPostBoardRequest {
                    swarm_id: swarm.id.clone(),
                    author: Some("coordinator".into()),
                    text: long_decision,
                    reply_to_seq: None,
                    wake_mentions: Some(false),
                },
                None,
            )
            .await
            .unwrap();
        assert!(dec_msg.spill_path.is_some());

        broker
            .send_to_worker(
                CollabSendWorkerRequest {
                    swarm_id: swarm.id.clone(),
                    worker_name: "source".into(),
                    message: "Verify the contract change".into(),
                    challenge: Some(false),
                    context_note: Some("API returns 204 on empty delete".into()),
                    evidence_refs: Some(vec!["src/api.rs:88".into()]),
                    context_seqs: Some(vec![dec_msg.seq]),
                },
                None,
            )
            .await
            .unwrap();
        let sent = wait_worker_status(&broker, &swarm.id, "source", &["idle"]).await;
        let source = sent.workers.iter().find(|w| w.name == "source").unwrap();
        assert_eq!(source.context_seqs, vec![dec_msg.seq]);
        assert_eq!(
            source.context_note.as_deref(),
            Some("API returns 204 on empty delete")
        );

        let log_a_after_send = std::fs::read_to_string(&prompt_log_a).unwrap();
        let last_prompt = log_a_after_send
            .lines()
            .last()
            .map(|l| {
                serde_json::from_str::<Value>(l).unwrap()["prompt"]
                    .as_str()
                    .unwrap()
                    .to_string()
            })
            .unwrap();
        assert!(last_prompt.contains("Confirmed handoff note:\nAPI returns 204 on empty delete"));
        assert!(last_prompt
            .contains("Traceable evidence references (read on demand):\n- src/api.rs:88"));
        assert!(last_prompt.contains("Referenced conclusions:"));
        assert!(last_prompt.contains(&format!(
            "[Full text: call swarm_board_read(seqs=[{}]) or read {}",
            dec_msg.seq,
            dec_msg.spill_path.as_deref().unwrap()
        )));
        assert!(last_prompt.contains("Verify the contract change"));

        // Long follow-up `context_note` (>800 chars) spills cleanly to `handoff-source-seq-<n>.md`.
        broker
            .send_to_worker(
                CollabSendWorkerRequest {
                    swarm_id: swarm.id.clone(),
                    worker_name: "source".into(),
                    message: "Follow-up with spilled note".into(),
                    challenge: Some(false),
                    context_note: Some("M".repeat(950)),
                    evidence_refs: None,
                    context_seqs: None,
                },
                None,
            )
            .await
            .unwrap();
        wait_worker_status(&broker, &swarm.id, "source", &["idle"]).await;

        let log_a_after_spilled = std::fs::read_to_string(&prompt_log_a).unwrap();
        let spilled_prompt = log_a_after_spilled
            .lines()
            .last()
            .map(|l| {
                serde_json::from_str::<Value>(l).unwrap()["prompt"]
                    .as_str()
                    .unwrap()
                    .to_string()
            })
            .unwrap();
        assert!(spilled_prompt.contains("[Full handoff note spilled: read "));
        assert!(spilled_prompt.contains("handoff-source-seq-"));
        assert!(spilled_prompt.contains("Follow-up with spilled note"));

        let source_result = after_same
            .board
            .iter()
            .find(|m| m.author == "source")
            .unwrap()
            .seq;
        broker.post_board(serde_json::from_value(json!({"swarmId":swarm.id,"author":"user","replyToSeq":source_result,"text":"Follow up on that result"})).unwrap(), None).await.unwrap();
        wait_worker_status(&broker, &swarm.id, "source", &["idle"]).await;
        let replies = std::fs::read_to_string(&prompt_log_a).unwrap();
        assert!(replies
            .lines()
            .last()
            .unwrap()
            .contains("Follow up on that result"));

        broker.send_to_worker(serde_json::from_value(json!({"swarmId":swarm.id,"workerName":"source","message":"Return long report"})).unwrap(), None).await.unwrap();
        let completed = wait_worker_status(&broker, &swarm.id, "source", &["idle"]).await;
        let latest = completed
            .board
            .iter()
            .rev()
            .find(|m| m.author == "source")
            .unwrap();
        assert!(latest.text.ends_with("REPORT_TAIL"));
        assert!(latest.text.contains(&"证".repeat(70000)));

        broker.shutdown().await;
    }
}

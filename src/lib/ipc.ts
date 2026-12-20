import { invoke } from "@tauri-apps/api/core"
import { listen, type UnlistenFn } from "@tauri-apps/api/event"
import type { ClaudeEvent, ProxyStatusEvent } from "../types/events"
import type { ClaudeWorkspaceTrustInfo } from "./claudeWorkspaceTrust"
import type {
  CollabPermissionPolicy,
  CollabRuntimeSettings,
  CollabWorkspaceMode,
  CustomAcpProviderConfig
} from "./collabSettings"
import { emitSettingsBus } from "./settingsBus"

export interface AppRuntimeInfo {
  executable_path: string
  executable_dir: string
}

export async function appRuntimeInfo(): Promise<AppRuntimeInfo> {
  return invoke<AppRuntimeInfo>("app_runtime_info")
}

export type SpawnArgs = {
  runtimeId: string
  forkSession?: boolean
  resumeSessionAt?: string | null
  cwd: string
  model: string | null
  effort: string | null
  permissionMode: string | null
  resumeSessionId?: string | null
  env?: Record<string, string> | null
  permissionMcpEnabled?: boolean | null
  computerUseEnabled?: boolean
  permissionPromptTool?: string | null
  mcpConfig?: string | null
  collabMcpEnabled?: boolean | null
  collabProviderPaths?: Record<string, string> | null
  collabEnabledProviders?: string[] | null
  collabSettings?: CollabRuntimeSettings | null
  promptSuggestions?: boolean
  ultracode?: boolean
  enableWorkflows?: boolean
  fastMode?: boolean
  modelSettings?: Record<string, SessionModelSettings>
}

export interface DirEntry {
  name: string
  path: string
  is_dir: boolean
}

export interface SessionMeta {
  id: string
  file_path: string
  modified_ts: number
  size_bytes: number
  msg_count: number
  ai_title: string | null
  first_user_text: string | null
}

export interface GitFileChange {
  path: string
  status: string
  additions: number
  deletions: number
}

export interface GitWorktreeStatus {
  isRepo: boolean
  branch: string | null
  upstream: string | null
  ahead: number
  behind: number
  changedFiles: number
  additions: number
  deletions: number
  files: GitFileChange[]
}

export interface DiffHunk {
  oldStart: number
  oldLines: number
  newStart: number
  newLines: number
  lines: string[]
}

export interface WorktreeFileDiff {
  path: string
  oldPath: string | null
  status: string
  additions: number
  deletions: number
  binary: boolean
  hunks: DiffHunk[]
  /** 仅行尾符变化时的说明（如 "CRLF → LF"），此时 hunks 为空。 */
  eolOnly?: string | null
  /** 审查预算导致此文件 diff 不完整（truncated）或未生成（timed_out）。 */
  notice?: FileDiffNotice
}

export type FileDiffNotice = { kind: "truncated"; shownLines: number } | { kind: "timed_out" }

export interface WorktreeDiff {
  isRepo: boolean
  files: WorktreeFileDiff[]
  /** 真实读取失败。 */
  patchError?: string | null
  /** 输出/时间预算说明，不是错误。 */
  patchNotice?: string | null
}

export type ReviewPreparationState = "pending" | "ready" | "partial" | "unavailable"

export interface ReviewTimings {
  enumerationMs: number
  readMs: number
  hashMs: number
  writeMs: number
  totalMs: number
  freezeMs: number
  diffMs: number
}

export interface ReviewStats {
  capturedFiles: number
  skippedFiles: number
  capturedBytes: number
  enumeratedEntries: number
}

export interface ReviewSnapshotStart {
  id: string
  cwd: string
  fileCount: number
  state: Exclude<ReviewPreparationState, "pending">
  reason: string | null
  coverageComplete: boolean
  timings: ReviewTimings
  stats: ReviewStats
}

export interface ReviewSnapshotFinish extends WorktreeDiff {
  reviewState: Exclude<ReviewPreparationState, "pending">
  reviewReason: string | null
  timings: ReviewTimings
  stats: ReviewStats
}

export interface OpenPathResult {
  action: "opened" | "revealed_parent"
  path: string
  fallbackPath?: string | null
}

export interface LocalPathInfo {
  path: string
  exists: boolean
  kind: "file" | "directory" | "missing" | "other"
}

export interface FileLocation {
  line?: number
  column?: number
}

export type PathOpenTarget =
  | "vscode"
  | "visual_studio"
  | "antigravity"
  | "github_desktop"
  | "default_app"
  | "file_explorer"
  | "terminal"
  | "git_bash"
  | "wsl"

export interface GithubCliStatus {
  installed: boolean
  path: string | null
  version: string | null
  authenticated: boolean
  user: string | null
  message: string
}

export interface GitBranchInfo {
  name: string
  current: boolean
}

export interface GitBranchList {
  isRepo: boolean
  current: string | null
  branches: GitBranchInfo[]
}

export interface GitWorktreeInfo {
  path: string
  head: string | null
  branch: string | null
  detached: boolean
  bare: boolean
  locked: string | null
  prunable: string | null
  current: boolean
  exists: boolean
  changedFiles: number | null
  statusError: string | null
}

export interface GitWorktreeList {
  isRepo: boolean
  currentRoot: string | null
  worktrees: GitWorktreeInfo[]
}

export interface GitCreateWorktreeResult {
  path: string
  branch: string
}

export async function detectClaudeCli(): Promise<string> {
  return invoke<string>("detect_claude_cli")
}

export interface ClaudeCliVersionInfo {
  installed: boolean
  path: string | null
  version: string | null
  version_error?: string | null
  min_supported_version: string
  supported: boolean
  update_command: string
  install_command: string
  docs_url: string
  setup_url: string
}

export async function claudeCliVersionInfo(
  env: ClaudeCliCommandEnv | null = null
): Promise<ClaudeCliVersionInfo> {
  return invoke<ClaudeCliVersionInfo>("claude_cli_version_info", { env })
}

export interface ClaudeCliCommandResult {
  command: string
  stdout: string
  stderr: string
  exit_code: number
}

export interface ClaudeCliCommandProgressEvent {
  stream: "stdout" | "stderr"
  chunk: string
}

export type ClaudeCliCommandEnv = Record<string, string>

export async function installClaudeCli(
  env: ClaudeCliCommandEnv | null = null,
  progressEvent: string | null = null
): Promise<ClaudeCliCommandResult> {
  return invoke<ClaudeCliCommandResult>("install_claude_cli", {
    env,
    progressEvent
  })
}

export async function updateClaudeCli(
  env: ClaudeCliCommandEnv | null = null,
  progressEvent: string | null = null
): Promise<ClaudeCliCommandResult> {
  return invoke<ClaudeCliCommandResult>("update_claude_cli", {
    env,
    progressEvent
  })
}

export interface ClaudeCliPackageManagerUpgradeArgs {
  manager: string
  args: string[]
  env?: ClaudeCliCommandEnv | null
  progressEvent?: string | null
}

export async function runClaudeCliPackageManagerUpgrade(
  args: ClaudeCliPackageManagerUpgradeArgs
): Promise<ClaudeCliCommandResult> {
  return invoke<ClaudeCliCommandResult>("run_claude_cli_package_manager_upgrade", {
    manager: args.manager,
    args: args.args,
    env: args.env ?? null,
    progressEvent: args.progressEvent ?? null
  })
}

export async function listenClaudeCliCommandProgress(
  progressEvent: string,
  handler: (event: ClaudeCliCommandProgressEvent) => void
): Promise<UnlistenFn> {
  return listen<ClaudeCliCommandProgressEvent>(progressEvent, (event) =>
    handler(event.payload)
  )
}

/** Listeners use args.runtimeId before launch. The receipt belongs to that process. */
export function spawnSession(args: SpawnArgs): Promise<CliCapabilities> {
  return invoke("spawn_session", args)
}

export type ComputerUseTier = "view" | "click" | "full"
export interface ComputerUseApp {
  appId: string
  name: string
  path: string
  pid: number
  windowId: string
  title: string
  tier: ComputerUseTier
}
export interface ComputerUsePermissionRequest {
  runtimeId: string
  requestId: string
  generation: number
  app: ComputerUseApp
  tier: ComputerUseTier
  reason: string
}
export interface ComputerUseRuntimeStatus {
  runtimeId: string
  cwd: string
  enabled: boolean
  generation: number
  state: "disabled" | "enabled" | "requested" | "granted" | "active" | "revoked"
  apps: ComputerUseApp[]
  pendingRequests: ComputerUsePermissionRequest[]
  reason: string | null
}
export interface ComputerUseStatus {
  revision: number
  foregroundKeys: boolean
  driver: {
    supported: boolean
    platform: string
    state: "notInstalled" | "checking" | "ready" | "error" | "unavailable"
    path: string | null
    version: string | null
    managed: boolean
    reason: string | null
  }
  runtime: ComputerUseRuntimeStatus | null
  controller: { runtimeId: string; cwd: string } | null
  cleanup: { state: "idle" | "stopping" | "failed"; reason: string | null }
}
/** One-shot title through a live session's provider environment. */
export const generateSessionTitle = (sessionId: string, conversation: string, model: string) =>
  invoke<string>("generate_session_title", { sessionId, conversation, model })

export const computerUseStatus = (runtimeId?: string) => invoke<ComputerUseStatus>("computer_use_status", { runtimeId })
export const computerUseInstallDriver = () => invoke<ComputerUseStatus>("computer_use_install_driver")
export const computerUseSetDriverPath = (path: string) => invoke<ComputerUseStatus>("computer_use_set_driver_path", { path })
export const computerUseListApps = (runtimeId: string) => invoke<ComputerUseApp[]>("computer_use_list_apps", { runtimeId })
export const computerUseSetEnabled = (runtimeId: string, enabled: boolean) => invoke<ComputerUseStatus>("computer_use_set_enabled", { runtimeId, enabled })
export const computerUseSetForegroundKeys = (enabled: boolean) => invoke<ComputerUseStatus>("computer_use_set_foreground_keys", { enabled })
export const computerUseRequestApp = (runtimeId: string, appId: string) => invoke<ComputerUsePermissionRequest>("computer_use_request_app", { runtimeId, appId })
export const computerUseRespond = (runtimeId: string, requestId: string, allow: boolean) => invoke<ComputerUseStatus>("computer_use_respond", { runtimeId, requestId, allow })
export const computerUseRevokeApp = (runtimeId: string, appId: string) => invoke<ComputerUseStatus>("computer_use_revoke_app", { runtimeId, appId })
export const computerUseTakeBack = (runtimeId?: string) => invoke<ComputerUseStatus>("computer_use_take_back", { runtimeId })
export const listenComputerUseStatus = (handler: (status: ComputerUseStatus) => void) => listen<ComputerUseStatus>("computer-use://status", (event) => handler(event.payload))
export const listenComputerUsePermission = (handler: (request: ComputerUsePermissionRequest) => void) => listen<ComputerUsePermissionRequest>("computer-use://permission-request", (event) => handler(event.payload))

export async function claudeWorkspaceTrustInfo(
  cwd: string
): Promise<ClaudeWorkspaceTrustInfo> {
  return invoke<ClaudeWorkspaceTrustInfo>("claude_workspace_trust_info", { cwd })
}

export async function trustClaudeWorkspace(
  cwd: string
): Promise<ClaudeWorkspaceTrustInfo> {
  return invoke<ClaudeWorkspaceTrustInfo>("trust_claude_workspace", { cwd })
}

export interface PermissionRule {
  toolName?: string
  ruleContent?: string
  [k: string]: unknown
}

export interface PermissionUpdate {
  type?: string
  mode?: string
  behavior?: "allow" | "deny" | "ask" | string
  destination?: "session" | "localSettings" | "projectSettings" | "userSettings" | string
  rules?: PermissionRule[]
  [k: string]: unknown
}

export interface PermissionToolRequest {
  subtype?: string
  tool_name?: string
  display_name?: string
  input?: Record<string, unknown>
  description?: string
  permission_suggestions?: PermissionUpdate[]
  tool_use_id?: string
  [k: string]: unknown
}

export interface PermissionRequestPayload {
  type: "control_request"
  transport?: "stdio" | "mcp" | string
  request_id: string
  session_id: string
  cwd?: string
  request: PermissionToolRequest
  [k: string]: unknown
}

export async function listenPermissionRequests(
  handler: (payload: PermissionRequestPayload) => void
): Promise<UnlistenFn> {
  return listen<PermissionRequestPayload>(
    "claudinal://permission/request",
    (e) => handler(e.payload)
  )
}

export async function resolvePermissionRequest(args: {
  sessionId: string
  requestId: string
  transport?: string | null
  response: Record<string, unknown>
}): Promise<void> {
  return invoke("resolve_permission_request", {
    resolution: {
      sessionId: args.sessionId,
      requestId: args.requestId,
      transport: args.transport ?? null,
      response: args.response
    }
  })
}

export function sendUserMessage(
  sessionId: string,
  contentBlocks: Array<Record<string, unknown>>,
  clientMessageId: string,
  delivery: "followup" | "guide"
): Promise<void> {
  return invoke("send_user_message", { sessionId, contentBlocks, clientMessageId, delivery })
}

export async function stopSession(sessionId: string): Promise<void> {
  return invoke("stop_session", { sessionId })
}

export type InterruptOutcome = { status: "interrupted"; cancelled: string[] } | { status: "stopped" }

export function interruptSession(sessionId: string, cancelQueued: boolean): Promise<InterruptOutcome> {
  return invoke("interrupt_session", { sessionId, cancelQueued })
}

export async function createDir(path: string): Promise<void> {
  return invoke("create_dir", { path })
}

export async function scratchDefaultDir(): Promise<string> {
  return invoke<string>("scratch_default_dir")
}

export function pathExists(path: string): Promise<boolean>
export function pathExists(path: string, details: true): Promise<LocalPathInfo>
export function pathExists(path: string, details?: true): Promise<boolean | LocalPathInfo> {
  return invoke<boolean | LocalPathInfo>("path_exists", { path, details: details ?? null })
}

export async function resolveLocalPath(path: string, cwd?: string | null): Promise<string> {
  return invoke<string>("resolve_local_path", { path, cwd: cwd ?? null })
}

export async function defaultWorkspaceRoot(): Promise<string> {
  return invoke<string>("default_workspace_root")
}

export async function listDir(path: string): Promise<DirEntry[]> {
  return invoke<DirEntry[]>("list_dir", { path })
}

export async function listProjectSessions(cwd: string): Promise<SessionMeta[]> {
  return invoke<SessionMeta[]>("list_project_sessions", { cwd })
}

export interface GlobalSessionMeta extends SessionMeta {
  cwd: string | null
  dirLabel: string
}

export async function listRecentSessionsAll(
  limit = 50
): Promise<GlobalSessionMeta[]> {
  return invoke<GlobalSessionMeta[]>("list_recent_sessions_all", { limit })
}

export async function gitWorktreeStatus(
  cwd: string
): Promise<GitWorktreeStatus> {
  return invoke<GitWorktreeStatus>("git_worktree_status", { cwd })
}

export async function worktreeDiff(cwd: string): Promise<WorktreeDiff> {
  return invoke<WorktreeDiff>("worktree_diff", { cwd })
}

export async function reviewSnapshotStart(
  cwd: string,
  id?: string
): Promise<ReviewSnapshotStart> {
  return invoke<ReviewSnapshotStart>("review_snapshot_start", { cwd, id: id ?? null })
}

export async function reviewSnapshotFreeze(id: string): Promise<ReviewSnapshotStart> {
  return invoke<ReviewSnapshotStart>("review_snapshot_freeze", { id })
}

export async function reviewSnapshotFinish(id: string): Promise<ReviewSnapshotFinish> {
  return invoke<ReviewSnapshotFinish>("review_snapshot_finish", { id })
}

export async function reviewSnapshotCancel(id: string): Promise<void> {
  return invoke<void>("review_snapshot_cancel", { id })
}

export async function gitBranchList(cwd: string): Promise<GitBranchList> {
  return invoke<GitBranchList>("git_branch_list", { cwd })
}

export async function gitCheckoutBranch(args: {
  cwd: string
  branch: string
  create?: boolean
}): Promise<void> {
  return invoke("git_checkout_branch", {
    cwd: args.cwd,
    branch: args.branch,
    create: args.create ?? false
  })
}

export async function gitWorktreeList(cwd: string): Promise<GitWorktreeList> {
  return invoke<GitWorktreeList>("git_worktree_list", { cwd })
}

export async function gitSuggestWorktreePath(args: {
  cwd: string
  branch: string
}): Promise<string> {
  return invoke<string>("git_suggest_worktree_path", args)
}

export async function gitCreateWorktree(args: {
  cwd: string
  path: string
  branch: string
  base?: string | null
}): Promise<GitCreateWorktreeResult> {
  return invoke<GitCreateWorktreeResult>("git_create_worktree", {
    req: {
      cwd: args.cwd,
      path: args.path,
      branch: args.branch,
      base: args.base ?? null
    }
  })
}

export async function gitRemoveWorktree(args: {
  cwd: string
  path: string
}): Promise<void> {
  return invoke("git_remove_worktree", args)
}

export async function normalizeProxyUrlForHttpClient(
  proxyUrl: string
): Promise<string> {
  return invoke<string>("normalize_proxy_url_for_http_client", { proxyUrl })
}

export async function githubCliStatus(
  env?: Record<string, string>
): Promise<GithubCliStatus> {
  return invoke<GithubCliStatus>("github_cli_status", { env: env ?? null })
}

export async function readSessionTranscript(
  cwd: string,
  sessionId: string
): Promise<ClaudeEvent[]> {
  return invoke<ClaudeEvent[]>("read_session_transcript", { cwd, sessionId })
}

export interface InputReceiptQuery { attemptId: string; sessionId: string | null }
export interface InputReceiptScan {
  accepted: Array<{ attemptId: string; sessionId: string }>
  complete: boolean
  reason: string | null
}

export async function findSessionInputReceipts(cwd: string, inputs: InputReceiptQuery[]): Promise<InputReceiptScan> {
  return invoke<InputReceiptScan>("find_session_input_receipts", { cwd, inputs })
}

export interface SubagentTranscriptChunk {
  events: ClaudeEvent[]
  nextOffset: number
  fileSize: number
  truncated: boolean
  reset: boolean
  available: boolean
}

export async function readSubagentTranscriptChunk(args: {
  cwd: string
  sessionId: string
  agentId: string
  offset?: number
  maxBytes?: number
}): Promise<SubagentTranscriptChunk> {
  return invoke<SubagentTranscriptChunk>("read_subagent_transcript_chunk", {
    cwd: args.cwd,
    sessionId: args.sessionId,
    agentId: args.agentId,
    offset: args.offset ?? 0,
    maxBytes: args.maxBytes ?? 256 * 1024
  })
}

export async function deleteSessionJsonl(
  cwd: string,
  sessionId: string
): Promise<void> {
  return invoke("delete_session_jsonl", { cwd, sessionId })
}

export async function truncateSessionTranscript(
  cwd: string,
  sessionId: string,
  cutoffTsMillis: number
): Promise<void> {
  return invoke("truncate_session_transcript", {
    cwd,
    sessionId,
    cutoffTsMillis
  })
}

export async function readSessionSidecar(
  cwd: string,
  sessionId: string
): Promise<unknown | null> {
  return invoke<unknown | null>("read_session_sidecar", { cwd, sessionId })
}

export async function writeSessionSidecar(
  cwd: string,
  sessionId: string,
  data: unknown
): Promise<void> {
  return invoke("write_session_sidecar", { cwd, sessionId, data })
}

/**
 * Merge top-level sidecar fields in the backend's per-session critical section.
 * `null` deletes a field; `setIfMissing` supplies non-overwriting defaults.
 */
export async function patchSessionSidecar(
  cwd: string,
  sessionId: string,
  patch: Record<string, unknown>,
  setIfMissing?: Record<string, unknown>
): Promise<void> {
  return invoke("patch_session_sidecar", {
    cwd,
    sessionId,
    patch,
    setIfMissing: setIfMissing ?? null
  })
}

export async function openPath(path: string): Promise<OpenPathResult> {
  return invoke<OpenPathResult>("open_path", { path })
}

export async function revealPath(path: string): Promise<void> {
  return invoke("reveal_path", { path })
}

export async function listAvailablePathOpenTargets(): Promise<PathOpenTarget[]> {
  return invoke<PathOpenTarget[]>("available_path_open_targets")
}

export async function openPathWith(
  path: string,
  opener: PathOpenTarget,
  location?: FileLocation
): Promise<void> {
  return invoke("open_path_with", { path, opener, line: location?.line ?? null, column: location?.column ?? null })
}

export async function readTextFile(path: string): Promise<string> {
  return invoke<string>("read_text_file", { path })
}

export interface ProjectActionResult {
  stdout: string
  stderr: string
  exit_code: number
}

export async function runProjectAction(args: {
  cwd: string
  command: string
}): Promise<ProjectActionResult> {
  return invoke<ProjectActionResult>("run_project_action", args)
}

export async function openExternal(url: string): Promise<void> {
  return invoke("open_external", { url })
}

export interface PlaywrightInstallState {
  root_path: string
  root_exists: boolean
  env_override: string | null
  chromium: boolean
  firefox: boolean
  webkit: boolean
}

export async function detectPlaywrightInstall(): Promise<PlaywrightInstallState> {
  return invoke<PlaywrightInstallState>("detect_playwright_install")
}

export interface ProxyTestResult {
  ok: boolean
  status: number | null
  latency_ms: number
  message: string
}

export async function testProxyConnection(args: {
  url: string
  target?: string
  timeoutMs?: number
}): Promise<ProxyTestResult> {
  return invoke<ProxyTestResult>("test_proxy_connection", {
    req: {
      url: args.url,
      target: args.target ?? null,
      timeoutMs: args.timeoutMs ?? null
    }
  })
}

export async function writeTextFile(path: string, contents: string): Promise<void> {
  return invoke("write_text_file", { path, contents })
}

export interface SessionIndexDiagnostics {
  path: string
  schemaVersion: number
  expectedSchemaVersion: number
  fileSizeBytes: number
  sessionIndexRows: number
  sessionUsageRows: number
  activityBucketRows: number
  heatmapProgressRows: number
  ftsProgressRows: number
  sessionTextRows: number
}

export async function sessionIndexDiagnostics(): Promise<SessionIndexDiagnostics> {
  return invoke<SessionIndexDiagnostics>("session_index_diagnostics")
}

export async function rebuildSessionIndex(): Promise<void> {
  return invoke("rebuild_session_index")
}

export async function keychainAvailable(): Promise<boolean> {
  return invoke<boolean>("keychain_available")
}

export async function keychainSet(account: string, secret: string): Promise<void> {
  return invoke("keychain_set", { account, secret })
}

export async function keychainGet(account: string): Promise<string | null> {
  return invoke<string | null>("keychain_get", { account })
}

export async function keychainDelete(account: string): Promise<void> {
  return invoke("keychain_delete", { account })
}

export interface AuthStatus {
  loggedIn: boolean
  authMethod: string | null
  apiProvider: string | null
  email: string | null
  orgId: string | null
  orgName: string | null
  subscriptionType: string | null
  raw: Record<string, unknown> | null
}

export async function getAuthStatus(): Promise<AuthStatus> {
  return invoke<AuthStatus>("auth_status")
}

export async function authLogout(): Promise<string> {
  return invoke<string>("auth_logout")
}

export async function authStartLogin(useConsole: boolean): Promise<void> {
  return invoke("auth_start_login", { useConsole })
}

export async function authCancelLogin(): Promise<void> {
  return invoke("auth_cancel_login")
}

export async function authOpenLoginTerminal(useConsole: boolean): Promise<void> {
  return invoke("auth_open_login_terminal", { useConsole })
}

export type {
  CollabPermissionPolicy,
  CollabRuntimeSettings,
  CollabWorkspaceMode,
  CustomAcpProviderConfig
} from "./collabSettings"

export type CollabProviderProtocol =
  | "acp"
  | "native_codex"
  | "native_claude"
  | "native_opencode"

export interface CollabProviderStatus {
  id: string
  label: string
  protocol: CollabProviderProtocol
  installed: boolean
  ready: boolean
  isCustom: boolean
  supportsSessionPersistence: boolean
  supportsStreaming: boolean
  path: string | null
  version: string | null
  helpOk: boolean
  detectedFlags: string[]
  missingFlags: string[]
  docsUrl: string
  message: string
  permissionCaveat?: string | null
  authHint?: string | null
}

export interface CollabProviderPathOverride {
  provider: string
  path: string
}

export interface CollabFileChange {
  path: string
  changeType: string
  allowed: boolean | null
  diffPreview?: string | null
}

export interface CollabAgentRun {
  id: string
  provider: string
  command: string[]
  cwd: string
  permissionMode: string
  startedAt: string
  endedAt: string
  exitCode: number
  stdoutPath: string
  stderrPath: string
  outputPath: string | null
  stdoutPreview: string
  stderrPreview: string
  structuredOutput: unknown | null
}

export interface CollabVerificationRecord {
  id: string
  command: string
  cwd: string
  startedAt: string
  endedAt: string
  exitCode: number
  stdoutPath: string
  stderrPath: string
  stdoutPreview: string
  stderrPreview: string
}

export interface CollabApprovalRecord {
  decision: string
  note: string | null
  recordedAt: string
}

export interface CollabStep {
  id: string
  index: number
  provider: string
  responsibilityScope: string
  allowedPaths: string[]
  writeAllowed: boolean
  status: string
  inputPrompt: string
  startedAt: string | null
  endedAt: string | null
  agentRun: CollabAgentRun | null
  changedFiles: CollabFileChange[]
  validationResults: CollabVerificationRecord[]
  approval: CollabApprovalRecord | null
  failureReason: string | null
}

export interface CollabFlow {
  id: string
  cwd: string
  claudeSessionId: string | null
  userPrompt: string
  status: string
  createdAt: string
  updatedAt: string
  steps: CollabStep[]
}

export interface WorkerConfigOptionChoice {
  value: string
  name: string
  description?: string | null
}

export interface WorkerConfigOption {
  id: string
  name: string
  category?: string | null
  currentValue: string
  options: WorkerConfigOptionChoice[]
}

export interface WorkerUsage {
  usedTokens: number
  contextSize?: number | null
}

export interface NormalizedEntry {
  id: string
  seq: number
  kind: string
  title?: string | null
  text?: string | null
  toolCallId?: string | null
  toolKind?: string | null
  toolStatus?: string | null
  diffPath?: string | null
  oldText?: string | null
  newText?: string | null
  createdAt: string
}

export interface PermissionOption {
  optionId: string
  name: string
  kind: string
}

export interface PendingPermissionRequest {
  id: string
  swarmId: string
  workerName: string
  toolCallId?: string | null
  title: string
  kind?: string | null
  rawInput?: unknown | null
  options: PermissionOption[]
  createdAt: string
}

export interface BoardMessage {
  seq: number
  id: string
  swarmId: string
  author: string
  authorProvider?: string | null
  mentions: string[]
  tags: string[]
  text: string
  replyToSeq?: number | null
  spillPath?: string | null
  createdAt: string
}

export type CollabContextMode = "handoff" | "minimal" | "fork"

export interface SwarmWorker {
  id: string
  name: string
  role: string
  provider: string
  protocol: string
  model?: string | null
  thoughtLevel?: string | null
  mode?: string | null
  workspaceMode: string
  cwd: string
  worktreeBranch?: string | null
  writeAllowed: boolean
  allowedPaths: string[]
  permissionPolicy: string
  permissionCaveat?: string | null
  clearOnNewTask: boolean
  contextMode?: CollabContextMode | string | null
  forkedFrom?: string | null
  forked?: boolean | null
  contextNote?: string | null
  evidenceRefs?: string[]
  contextSeqs?: number[]
  status: string
  externalSessionId?: string | null
  configOptions: WorkerConfigOption[]
  entries: NormalizedEntry[]
  changedFiles: CollabFileChange[]
  changeNotice?: string | null
  challengeRound: number
  usage?: WorkerUsage | null
  lastSummary?: string | null
  createdAt: string
  updatedAt: string
}

export interface SwarmSession {
  id: string
  title: string
  goal: string
  cwd: string
  claudeSessionId?: string | null
  mode: string
  status: string
  maxWorkers: number
  maxChallengeRounds: number
  createdAt: string
  updatedAt: string
  lastSeq: number
  workers: SwarmWorker[]
  board: BoardMessage[]
  verifications: CollabVerificationRecord[]
  pendingPermissions: PendingPermissionRequest[]
}

export type CollabEvent =
  | { type: "swarmUpdated"; swarmId: string; swarm: SwarmSession }
  | { type: "boardMessage"; swarmId: string; message: BoardMessage }
  | { type: "workerUpdated"; swarmId: string; worker: SwarmWorker }
  | {
      type: "workerEntry"
      swarmId: string
      workerName: string
      entry: NormalizedEntry
      append?: boolean
    }
  | {
      type: "permissionRequested"
      swarmId: string
      request: PendingPermissionRequest
    }
  | {
      type: "permissionResolved"
      swarmId: string
      requestId: string
    }
  | { type: "swarmDeleted"; swarmId: string }

export interface CollabCreateSwarmRequest {
  cwd: string
  title: string
  goal: string
  claudeSessionId?: string | null
  mode?: string | null
  maxWorkers?: number | null
  maxChallengeRounds?: number | null
  settings?: CollabRuntimeSettings | null
}

export interface CollabAddWorkerRequest {
  swarmId: string
  name: string
  role: string
  provider: string
  brief: string
  workspaceMode?: CollabWorkspaceMode | null
  writeAllowed?: boolean | null
  allowedPaths?: string[] | null
  permissionPolicy?: CollabPermissionPolicy | null
  model?: string | null
  thoughtLevel?: string | null
  mode?: string | null
  clearOnNewTask?: boolean | null
  contextMode?: CollabContextMode | null
  forkFromWorker?: string | null
  contextNote?: string | null
  evidenceRefs?: string[] | null
  contextSeqs?: number[] | null
}

export interface CollabSendWorkerRequest {
  swarmId: string
  workerName: string
  message: string
  challenge?: boolean | null
  contextNote?: string | null
  evidenceRefs?: string[] | null
  contextSeqs?: number[] | null
}

export interface CollabPostBoardRequest {
  swarmId: string
  author?: string | null
  text: string
  replyToSeq?: number | null
  wakeMentions?: boolean | null
}

export interface CollabVerifySwarmRequest {
  swarmId: string
  command: string
  cwd?: string | null
  workerName?: string | null
}

export async function collabDetectProviders(
  overrides?: CollabProviderPathOverride[],
  customAcpProviders?: CustomAcpProviderConfig[]
): Promise<CollabProviderStatus[]> {
  return invoke<CollabProviderStatus[]>("collab_detect_providers", {
    overrides: overrides ?? null,
    customAcpProviders: customAcpProviders ?? null
  })
}

export async function collabDetectProvider(
  provider: string,
  overrides?: CollabProviderPathOverride[],
  customAcpProviders?: CustomAcpProviderConfig[]
): Promise<CollabProviderStatus> {
  return invoke<CollabProviderStatus>("collab_detect_provider", {
    provider,
    overrides: overrides ?? null,
    customAcpProviders: customAcpProviders ?? null
  })
}

export async function collabProbeAcpProvider(
  provider: string,
  overrides?: CollabProviderPathOverride[],
  customAcpProviders?: CustomAcpProviderConfig[]
): Promise<CollabProviderStatus> {
  return invoke<CollabProviderStatus>("collab_probe_acp_provider", {
    provider,
    overrides: overrides ?? null,
    customAcpProviders: customAcpProviders ?? null
  })
}

export async function collabOpenProviderLogin(
  provider: string,
  overrides?: CollabProviderPathOverride[]
): Promise<void> {
  return invoke("collab_open_provider_login", {
    provider,
    overrides: overrides ?? null
  })
}

export async function collabListSwarms(
  cwd?: string | null
): Promise<SwarmSession[]> {
  return invoke<SwarmSession[]>("collab_list_swarms", { cwd: cwd ?? null })
}

export async function collabReadSwarm(swarmId: string): Promise<SwarmSession> {
  return invoke<SwarmSession>("collab_read_swarm", { swarmId })
}

export async function collabCreateSwarm(
  req: CollabCreateSwarmRequest
): Promise<SwarmSession> {
  return invoke<SwarmSession>("collab_create_swarm", { req })
}

export async function collabAddWorker(
  req: CollabAddWorkerRequest,
  settings?: CollabRuntimeSettings
): Promise<SwarmSession> {
  return invoke<SwarmSession>("collab_add_worker", { req, settings })
}

export async function collabSendWorker(
  req: CollabSendWorkerRequest,
  settings?: CollabRuntimeSettings
): Promise<SwarmSession> {
  return invoke<SwarmSession>("collab_send_worker", { req, settings })
}

export async function collabPostBoard(
  req: CollabPostBoardRequest,
  settings?: CollabRuntimeSettings
): Promise<BoardMessage> {
  return invoke<BoardMessage>("collab_post_board", { req, settings })
}

export async function collabCancelWorker(
  swarmId: string,
  workerName: string
): Promise<SwarmSession> {
  return invoke<SwarmSession>("collab_cancel_worker", { swarmId, workerName })
}

export async function collabCloseWorker(
  swarmId: string,
  workerName: string,
  cleanupWorktree?: boolean
): Promise<SwarmSession> {
  return invoke<SwarmSession>("collab_close_worker", {
    swarmId,
    workerName,
    cleanupWorktree: cleanupWorktree ?? false
  })
}

export async function collabSetWorkerConfig(
  swarmId: string,
  workerName: string,
  configId: string,
  value: string,
  settings?: CollabRuntimeSettings
): Promise<SwarmSession> {
  return invoke<SwarmSession>("collab_set_worker_config", {
    swarmId,
    workerName,
    configId,
    value,
    settings
  })
}

export async function collabResolvePermission(
  swarmId: string,
  requestId: string,
  optionId?: string | null,
  cancelled?: boolean
): Promise<SwarmSession> {
  return invoke<SwarmSession>("collab_resolve_permission", {
    swarmId,
    requestId,
    optionId: optionId ?? null,
    cancelled: cancelled ?? false
  })
}

export async function collabVerifySwarm(
  req: CollabVerifySwarmRequest
): Promise<SwarmSession> {
  return invoke<SwarmSession>("collab_verify_swarm", { req })
}

export async function collabDeleteSwarm(swarmId: string, discardWorktrees = false): Promise<string[] | null> {
  return invoke<string[] | null>("collab_delete_swarm", { swarmId, discardWorktrees })
}

export async function onCollabEvent(
  handler: (event: CollabEvent) => void
): Promise<UnlistenFn> {
  return listen<CollabEvent>("collab:event", (event) => handler(event.payload))
}

export async function collabListFlows(cwd?: string | null): Promise<CollabFlow[]> {
  return invoke<CollabFlow[]>("collab_list_flows", { cwd: cwd ?? null })
}

export async function watchSessions(cwd: string): Promise<void> {
  return invoke("watch_sessions", { cwd })
}

export async function unwatchSessions(cwd: string): Promise<void> {
  return invoke("unwatch_sessions", { cwd })
}

export async function listenSessionsChanged(
  cwd: string,
  handler: () => void
): Promise<UnlistenFn> {
  let active = true
  const unlisten = await listen<string>("sessions-changed", (event) => {
    if (active && event.payload === cwd) handler()
  })
  return () => {
    active = false
    unlisten()
  }
}

export interface FileMatch {
  path: string
  rel: string
  is_dir: boolean
}

export async function listFiles(
  cwd: string,
  prefix: string,
  exactName?: boolean
): Promise<FileMatch[]> {
  return invoke<FileMatch[]>("list_files", { cwd, prefix, exactName })
}

export type SettingsScope = "global" | "project" | "project-local"

export async function claudeSettingsPath(
  scope: SettingsScope,
  cwd?: string
): Promise<string> {
  return invoke<string>("claude_settings_path_for", { scope, cwd: cwd ?? null })
}

export async function readClaudeSettings(
  scope: SettingsScope,
  cwd?: string
): Promise<Record<string, unknown> | null> {
  return invoke<Record<string, unknown> | null>("read_claude_settings", {
    scope,
    cwd: cwd ?? null
  })
}

/** Apply changed fields to the latest settings.json. A null leaf removes that key. */
export function patchClaudeSettings(
  scope: SettingsScope,
  patch: Record<string, unknown>,
  cwd?: string
): Promise<Record<string, unknown>> {
  return invoke("patch_claude_settings", { scope, cwd: cwd ?? null, patch })
}

export type McpScope = "global" | "project"

export interface ClaudeJsonMcpConfigs {
  path: string
  global: Record<string, unknown> | null
  project: Record<string, unknown> | null
}

export async function claudeMcpPath(
  scope: McpScope,
  cwd?: string
): Promise<string> {
  return invoke<string>("claude_mcp_path_for", { scope, cwd: cwd ?? null })
}

export async function readClaudeMcpConfig(
  scope: McpScope,
  cwd?: string
): Promise<Record<string, unknown> | null> {
  return invoke<Record<string, unknown> | null>("read_claude_mcp_config", {
    scope,
    cwd: cwd ?? null
  })
}

export async function readClaudeJsonMcpConfigs(
  cwd?: string
): Promise<ClaudeJsonMcpConfigs> {
  return invoke<ClaudeJsonMcpConfigs>("read_claude_json_mcp_configs", {
    cwd: cwd ?? null
  })
}

export async function writeClaudeJsonMcpConfig(
  scope: McpScope,
  data: Record<string, unknown>,
  cwd?: string
): Promise<void> {
  return invoke("write_claude_json_mcp_config", {
    scope,
    cwd: cwd ?? null,
    data
  })
}

export async function writeClaudeMcpConfig(
  scope: McpScope,
  data: Record<string, unknown>,
  cwd?: string
): Promise<void> {
  return invoke("write_claude_mcp_config", {
    scope,
    cwd: cwd ?? null,
    data
  })
}

/** CLAUDE.md 三 scope：global = ~/.claude/CLAUDE.md，project = <cwd>/CLAUDE.md，project-local = <cwd>/.claude/CLAUDE.local.md */
export async function claudeMdPath(
  scope: SettingsScope,
  cwd?: string
): Promise<string> {
  return invoke<string>("claude_md_path_for", { scope, cwd: cwd ?? null })
}

export async function readClaudeMd(
  scope: SettingsScope,
  cwd?: string
): Promise<string> {
  return invoke<string>("read_claude_md", { scope, cwd: cwd ?? null })
}

export async function writeClaudeMd(
  scope: SettingsScope,
  contents: string,
  cwd?: string
): Promise<void> {
  return invoke("write_claude_md", {
    scope,
    cwd: cwd ?? null,
    contents
  })
}

export interface OauthUsageWindow {
  utilization: number
  resets_at: string | null
}

export interface OauthUsageExtra {
  is_enabled: boolean
  monthly_limit: number | null
  used_credits: number | null
  utilization: number | null
}

/** `kind` observed: session, weekly_all, weekly_scoped (model-scoped weekly limit). */
export interface OauthUsageLimit {
  kind: string
  group?: string
  percent: number
  severity?: string
  resets_at: string | null
  scope: { model: { id: string | null; display_name: string | null } | null; surface?: unknown } | null
  is_active?: boolean
}

/** `limit_index` points into `limits`. */
export interface OauthUsageScopedShare {
  limit_index: number
  used_percent_of_weekly: number
  allowance_percent_of_weekly: number
}

export interface OauthUsage {
  five_hour?: OauthUsageWindow
  seven_day?: OauthUsageWindow
  seven_day_opus?: OauthUsageWindow | null
  seven_day_sonnet?: OauthUsageWindow | null
  /** CLI rate-limit events only: the model-scoped weekly bucket (`weekly_scoped` row). */
  seven_day_overage_included?: OauthUsageWindow
  extra_usage?: OauthUsageExtra
  limits?: OauthUsageLimit[]
  weekly_scoped_shares?: OauthUsageScopedShare[]
  [k: string]: unknown
}

export async function readClaudeOauthToken(): Promise<string | null> {
  return invoke<string | null>("read_claude_oauth_token")
}

let pendingOauthUsage: Promise<OauthUsage> | null = null
export function invalidateOauthUsageRequest(): void {
  pendingOauthUsage = null
}
export function fetchOauthUsage(): Promise<OauthUsage> {
  if (!pendingOauthUsage) {
    const request = invoke<OauthUsage>("fetch_oauth_usage").finally(() => {
      if (pendingOauthUsage === request) pendingOauthUsage = null
    })
    pendingOauthUsage = request
  }
  return pendingOauthUsage
}

export interface ClaudeResetRequest {
  grantId: string
  requestId: string
  expectedOrgId: string
  expectedEmail: string
}

export interface ClaudeResetOutcome {
  code: "reset" | "already_used" | "not_limited" | "cooldown" | "ineligible" | "unavailable"
    | "auth_error" | "rate_limited" | "unknown" | "unknown_expired" | "in_flight"
  resetsLeft: number | null
  retryAt: number | null
}

export async function consumeClaudeUsageReset(request: ClaudeResetRequest): Promise<ClaudeResetOutcome> {
  try {
    return await invoke<ClaudeResetOutcome>("consume_claude_usage_reset", { request })
  } finally {
    invalidateOauthUsageRequest()
    emitSettingsBus("oauthUsage")
  }
}

export interface ProviderModelsRequest {
  requestUrl: string
  apiKey: string
  authField: string
  inputFormat: string
  useFullUrl: boolean
  proxyUrl?: string | null
  noProxy?: string
}

export async function fetchProviderModels(
  args: ProviderModelsRequest
): Promise<string[]> {
  return invoke<string[]>("fetch_provider_models", { ...args })
}

/** 解析当前 Claude CLI `--effort` 支持的档位；失败返回空数组（前端回退内置清单）。 */
export async function detectEffortLevels(): Promise<string[]> {
  try {
    return await invoke<string[]>("detect_effort_levels")
  } catch {
    return []
  }
}

export interface BillingUsage {
  message_id?: string
  iteration_index?: number
  input_tokens: number
  output_tokens: number
  cache_read_input_tokens: number
  cache_creation_input_tokens: number
  cache_creation_1h_input_tokens?: number
  speed?: string | null
  inference_geo?: string | null
}

export interface ModelUsageAgg extends BillingUsage {
  cost_usd: number
  billing?: BillingUsage[]
}

export interface GlobalUsage {
  total_cost_usd: number
  total_input_tokens: number
  total_output_tokens: number
  total_cache_read: number
  total_cache_write: number
  session_count: number
  with_sidecar_count: number
  skipped_sidecar_count: number
  scan_errors: Array<{ path: string; reason: string }>
  by_model: Record<string, ModelUsageAgg>
  last_updated: number
}

export interface ActivityCell {
  date: string
  hour: number
  count: number
}

export async function scanGlobalUsage(): Promise<GlobalUsage> {
  return invoke<GlobalUsage>("scan_global_usage")
}

export async function scanActivityHeatmap(days: number): Promise<ActivityCell[]> {
  return invoke<ActivityCell[]>("scan_activity_heatmap", { days })
}

export interface SessionSearchHit {
  sessionId: string
  cwd: string
  role: string
  messageUuid: string | null
  transcriptIndex: number
  ts: string | null
  snippet: string
  filePath: string | null
  modifiedTs: number | null
  aiTitle: string | null
  firstUserText: string | null
  dirLabel: string | null
}

export async function searchSessions(
  query: string,
  limit = 50
): Promise<SessionSearchHit[]> {
  return invoke<SessionSearchHit[]>("search_sessions", { query, limit })
}

export async function listenSessionEvents(
  sessionId: string,
  handler: (ev: ClaudeEvent) => void
): Promise<UnlistenFn> {
  return listen<ClaudeEvent>(`claude://session/${sessionId}/event`, (e) =>
    handler(e.payload)
  )
}

export async function listenSessionErrors(
  sessionId: string,
  handler: (line: string) => void
): Promise<UnlistenFn> {
  return listen<string>(`claude://session/${sessionId}/error`, (e) =>
    handler(e.payload)
  )
}

export async function listenSessionProxyStatus(
  sessionId: string,
  handler: (ev: ProxyStatusEvent) => void
): Promise<UnlistenFn> {
  return listen<ProxyStatusEvent>(
    `claude://session/${sessionId}/proxy-status`,
    (e) => handler(e.payload)
  )
}

export interface RuntimeLifecycleEvent {
  runtimeId: string
  state: "exited"
  exitCode: number | null
  reason?: string | null
}
export function listenSessionLifecycle(sessionId: string, handler: (event: RuntimeLifecycleEvent) => void): Promise<UnlistenFn> {
  return listen<RuntimeLifecycleEvent>(`claude://session/${sessionId}/lifecycle`, (event) => handler(event.payload))
}

export interface CliCapabilities {
  executablePath: string
  resolvedVersion: string
  installKind: string
  coreStream: "supported" | "unsupported" | "unknown"
  userMessageReplay: "supported" | "unsupported" | "unknown"
  midTurnInput: "supported" | "unsupported" | "unknown"
  immediateGuide: "supported" | "unsupported" | "unknown"
  hookEvents: "supported" | "unsupported" | "unknown"
  headlessModelCommand: "supported" | "unsupported" | "unknown"
  nativeUltracodeEffort: "supported" | "unsupported" | "unknown"
  forkSession: "supported" | "unsupported" | "unknown"
  checkedAt: string
  certification: string
  fingerprint: string
  evidence: Record<string, string>
  subagentTextForwarding: "supported" | "unsupported" | "unknown"
  fileCheckpoints: "supported" | "unsupported" | "unknown"
  runtimeSettingsControl: "supported" | "unsupported" | "unknown"
  settingsProbeEvidence?: "metadata" | "version_hint"
  settingsProbeReason?: "confirmed" | "unsupported" | "timeout" | "invalid_response" | "limit_exceeded" | "launch_failed"
  independentUltracode: "supported" | "unsupported" | "unknown"
  promptCacheTtl: "supported" | "unsupported" | "unknown"
  modelSettings: "supported" | "unsupported" | "unknown"
  autoCompactWindow: "supported" | "unsupported" | "unknown"
  headlessFastMode: "supported" | "unsupported" | "unknown"
  promptSuggestions: "supported" | "unsupported" | "unknown"
  contextUsageSummary: "supported" | "unsupported" | "unknown"
}
export function claudeCapabilities(refresh?: boolean): Promise<CliCapabilities> { return invoke("claude_capabilities", { refresh }) }

export type PersistedEffort = "low" | "medium" | "high" | "xhigh"
export interface SessionModelSettings {
  effortLevel?: PersistedEffort
  maxEffortLevel?: PersistedEffort | "max"
  autoCompactWindow?: "auto" | number
}
export interface SessionSettingsPatch {
  effortLevel?: PersistedEffort
  ultracode?: boolean
  enableWorkflows?: boolean
  fastMode?: boolean
  modelSettings?: Record<string, SessionModelSettings>
}
export interface SessionModel {
  value: string
  displayName?: string
  resolvedModel?: string
  supportsEffort?: boolean
  supportedEffortLevels?: readonly string[]
  supportsFastMode?: boolean
}
export interface SessionRuntimeSettings {
  effective: SessionSettingsPatch & { model?: string; lockedEffortLevel?: PersistedEffort; fastModePerSessionOptIn?: boolean; maxEffortLevel?: PersistedEffort | "max"; autoCompactWindow?: number }
  /** Composer fields only; native env/auth/hooks and provider endpoints are excluded. */
  sources: { source: string; settings: SessionRuntimeSettings["effective"] }[]
  applied: {
    model?: string
    effort?: string
    ultracode?: boolean
    ultracodeRequested?: boolean
    ultracodeAvailable?: boolean
  }
  fastModeState: "off" | "on" | "cooldown" | null
  fastModeDisabledReason: string | null
  certification: string
}
export interface SessionContextUsage {
  detail: "summary"
  source: string
  model?: string
  totalTokens?: number
  maxTokens?: number
  rawMaxTokens?: number
  percentage?: number
  autoCompactThreshold?: number
  isAutoCompactEnabled?: boolean
  categories: { name: string; tokens: number; kind: "used" | "free" | "buffer" | "deferred" }[]
}
export interface SessionRewindResult {
  canRewind: boolean
  error?: string
  filesChanged?: string[]
  insertions?: number
  deletions?: number
  skippedLinks?: number
  /** Single-use, captured-runtime token; expires after 5 minutes or another input. */
  previewId?: string
}
export function getSessionModels(sessionId: string): Promise<SessionModel[]> {
  return invoke("get_session_models", { sessionId })
}
export function getSessionRuntimeSettings(sessionId: string): Promise<SessionRuntimeSettings> {
  return invoke("get_session_runtime_settings", { sessionId })
}
export function applySessionRuntimeSettings(sessionId: string, settings: SessionSettingsPatch, model?: string): Promise<SessionRuntimeSettings> {
  return invoke("apply_session_runtime_settings", { sessionId, settings, model })
}
/** Explicit summary never invokes the default/full per-category token-count API. */
export function getSessionContextUsage(sessionId: string): Promise<SessionContextUsage> {
  return invoke("get_session_context_usage", { sessionId })
}
export function previewSessionRewind(sessionId: string, userMessageId: string): Promise<SessionRewindResult> {
  return invoke("preview_session_rewind", { sessionId, userMessageId })
}
export function rewindSessionFiles(sessionId: string, userMessageId: string, previewId: string): Promise<SessionRewindResult> {
  return invoke("rewind_session_files", { sessionId, userMessageId, previewId })
}

export interface CliInstallations {
  selectedPath: string | null
  environmentLocked: boolean
  installations: { path: string; version: string | null; runnable: boolean }[]
}
export interface RuntimeDiagnostics {
  schemaVersion: number
  appVersion: string
  capturedAt: string
  droppedEvents: number
  events: {
    at: string
    runtimeId: string
    stage: string
    bytes: number | null
    code: number | null
    installation: [string, string] | null
  }[]
}
export function claudeInstallations(): Promise<CliInstallations> { return invoke("claude_installations") }
export function selectClaudeInstallation(path: string | null): Promise<void> { return invoke("select_claude_installation", { path }) }
export function claudeRuntimeDiagnostics(): Promise<RuntimeDiagnostics> { return invoke("claude_runtime_diagnostics") }

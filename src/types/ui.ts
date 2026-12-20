import type { DeliveryState, LocalState, RunState } from "@/lib/submission"
export type UIBlockType =
  | "text"
  | "thinking"
  | "tool_use"
  | "tool_result"
  | "image"
  | "attachment"
  | "skill_load"
  | "activity"
  | "unknown"

export interface UIBlock {
  type: UIBlockType
  skill?: UISkillContent
  activity?: UIActivityContent
  text?: string
  toolName?: string
  toolInput?: unknown
  toolUseId?: string
  toolResultContent?: unknown
  toolUseResult?: unknown // 顶级 tool_use_result（含 file/structuredPatch/originalFile/type 等）
  isError?: boolean
  imageMediaType?: string
  imageData?: string
  imageAlt?: string
  attachmentName?: string
  attachmentMime?: string
  attachmentSize?: number
  attachmentText?: string
  attachmentContentMode?: "inline" | "document" | "metadata-only"
  partial?: boolean
  raw?: unknown
  startedAt?: number
  endedAt?: number
}

export interface ImagePayload {
  order?: number
  data: string
  mime: string
}

export interface DocumentPayload {
  order?: number
  data: string
  mime: string
  name: string
  size: number
}

export interface ContextUsage {
  model?: string
  usedTokens: number
  contextWindow?: number
  percent?: number
  inputTokens?: number
  cacheReadInputTokens?: number
  cacheCreationInputTokens?: number
  outputTokens?: number
}

export interface UIMessage {
  kind: "message"
  id: string
  role: "user" | "assistant"
  blocks: UIBlock[]
  model?: string
  usage?: Record<string, unknown>
  stopReason?: string | null
  /** 异步 Agent 尚未齐备时的 end_turn 文本属于运行进度，不是最终回复。 */
  backgroundActivity?: boolean
  streaming: boolean
  delivery?: "guide"
  deliveryState?: DeliveryState
  localState?: LocalState
  runState?: RunState
  inputRevision?: number
  attemptId?: string
  attemptIds?: string[]
  attemptDetails?: Array<{ id: string; revision: number; state: DeliveryState; error?: string; createdAt?: number; acknowledgedAt?: number;
    configuration?: { readonly conversationKey: string; readonly profileRevision: string; readonly context: unknown } }>
  submissionError?: string
  submissionPendingNames?: string[]
  submissionTimings?: { registered: number; saved?: number; writeStarted?: number; written?: number; firstResponse?: number }
  transcriptUuid?: string
  rawText?: string
  /** CLI 标记的 API 错误消息（isApiErrorMessage）：按错误卡片渲染而非普通 markdown */
  apiError?: boolean
  ts: number
  stopTs?: number
}

export interface UISystemInit {
  kind: "system_init"
  /** Host process generation; a repeated CLI init is a metadata update. */
  runtimeId?: string
  sessionId?: string
  model?: string
  requestedModel?: string
  cwd?: string
  permissionMode?: string
  mcpServers: Array<{ name: string; status: string }>
  tools: string[]
  skills: string[]
  slashCommands: string[]
  terminalSlashCommands?: string[]
  commandDescriptions?: Record<string, string>
  agents: string[]
  plugins?: string[]
  version?: string
  outputStyle?: string
  apiKeySource?: string
  fastModeState?: string
  ts: number
}

export interface UISystemStatus {
  kind: "system_status"
  status: string
  severity?: "warning" | "retry" | "notice"
  toolUseId?: string
  ts: number
}

export interface UIResult {
  kind: "result"
  subtype?: string
  result?: string
  /** 部分网关把错误详情放在 error 字段而非 result */
  error?: string
  turnCostUsd?: number
  durationMs?: number
  durationApiMs?: number
  numTurns?: number
  isError?: boolean
  stopReason?: string
  terminalReason?: string
  /** Provenance of the triggering input, independent of whether this response ended. */
  originKind?: string
  /** Written guides left for the next CLI stage of this request. */
  continuationInputIds?: string[]
  /** 同一回合已包含可见的 assistant API 错误卡，result 无需重复回显相同正文。 */
  hasApiErrorMessage?: boolean
  modelUsage?: Record<string, unknown>
  permissionDenials?: unknown[]
  ts: number
}

export interface UIRateLimit {
  kind: "rate_limit"
  rateLimitType?: string
  resetsAt?: number
  status?: string
  ts: number
}

export interface UIHookEvent {
  kind: "hook"
  hookEventName?: string
  toolName?: string
  raw: unknown
  ts: number
}

export interface UIRaw {
  kind: "raw"
  line?: string
  ts: number
}

export interface UIStderr {
  kind: "stderr"
  line: string
  ts: number
}

export interface UIUnknown {
  kind: "unknown"
  raw: unknown
  ts: number
}

export interface UISkillContent {
  name: string
  directory: string
  content: string
}

/** CLI-injected skill instructions are run activity, not authored input. */
export interface UISkillLoad extends UISkillContent {
  kind: "skill_load"
  id: string
  toolUseId?: string
  ts: number
}

export type UIActivityCategory = "context" | "task" | "command" | "hook" | "compact" | "teammate"
export interface UIActivityContent {
  category: UIActivityCategory
  label: string
  blocks: UIBlock[]
}
export interface UIActivity extends UIActivityContent {
  kind: "activity"
  id: string
  eventId?: string
  ts: number
}

export type UIEntry =
  | UIMessage
  | UISkillLoad
  | UIActivity
  | UISystemInit
  | UISystemStatus
  | UIResult
  | UIRateLimit
  | UIHookEvent
  | UIRaw
  | UIStderr
  | UIUnknown

import type { InputPayload } from "@/lib/submissionCoordinator"
import type { UnlistenFn } from "@tauri-apps/api/event"
import type { CliCapabilities, SessionMeta } from "@/lib/ipc"
import type { ReviewRunDiff } from "@/lib/diff"
import type { RunReviewLifecycle, ReviewStatus } from "@/lib/runReviewLifecycle"
import type { FramePublication } from "@/lib/framePublication"
import type { RuntimePhase } from "@/lib/runtimeStatus"
import type { PromptSuggestionTracker, CompactBoundary, ContextUsageSummary } from "@/lib/agentFeatures"
import type { StreamMetrics } from "@/lib/streamMetrics"
import type { UpstreamStatusState } from "@/lib/proxyStatus"
import type { AppSettings } from "@/lib/settings"
import type { sessionModelCatalog, ComposerRuntimeConfig, ComposerPrefs } from "@/lib/composerPrefs"
import type { CollaborationMode } from "@/lib/collabSettings"
import type { SlashCommandScope } from "@/lib/slashCommands"
import type { SkillInvocation } from "@/lib/plugins"
import type { State as ReducerState } from "@/lib/reducer"
import type { SubagentRegistry } from "@/lib/subagents"
import type { Project } from "@/lib/projects"
import type { DocumentPayload, ImagePayload } from "@/types/ui"
import type { SessionPermissionModeSource } from "@/lib/sessionPermissionMode"

type QueuedInputMode = "guide" | "followup"
export type RetryInput = {
  localId: string
  text: string
  images: ImagePayload[]
  documents: DocumentPayload[]
  cliBlocks: Array<Record<string, unknown>>
  skillInvocation?: SkillInvocation | null
  ts: number
  collaborationMode?: CollaborationMode
}
/** A receipt locates durable input; attachment base64 is not retained here. */
export type SentInput = { localId: string; attemptId: string; cwd: string; conversationKey: string; sessionId: string | null; ts: number }
export type SendOptions = {
  collaborationMode?: CollaborationMode
  mode?: QueuedInputMode
  localId?: string
  cliBlocks?: Array<Record<string, unknown>>
  skillInvocation?: SkillInvocation | null
  sentAt?: number
  bypassPreprocess?: boolean
  sourceDraftRevision?: number
  draftKey?: string
  payload?: InputPayload
}

export type ConversationOwner = {
  key: string
  project: Project
  sessionId: string | null
  runtimeId: string | null
  state: ReducerState
  selectedSessionMeta: SessionMeta | null
  reviewDiffs: ReviewRunDiff[]
  composerPrefs: ComposerPrefs
  sessionComposer: ComposerPrefs | null
  permissionMode: AppSettings["defaultPermissionMode"]
  permissionModeSource: SessionPermissionModeSource
  profileRevision: string
  fork: { sourceId: string; resumeAt: string } | null
}
export type InputContext = {
  providerId: string
  allowOriginalConfiguration?: boolean
  approvedCommand?: string
  authorizationRevision: string
  composerPrefs: ComposerPrefs
  sessionComposer: ComposerPrefs | null
  permissionMode: AppSettings["defaultPermissionMode"]
  owner: ConversationOwner
  options: SendOptions
  collaborationMode: CollaborationMode
  computerUseEnabled: boolean
  cliBlocks?: Array<Record<string, unknown>>
}

export type RunningSession = {
  commandScope: SlashCommandScope
  owner: ConversationOwner
  runtimeId: string
  project: Project
  jsonlSessionId: string | null
  launchModel: string | null
  launchComposerPrefs: ComposerPrefs
  launchPermissionMode: AppSettings["defaultPermissionMode"]
  actualConfig: ComposerRuntimeConfig
  capabilities: CliCapabilities | null
  canonicalModels: Record<string, string>
  modelCatalog?: ReturnType<typeof sessionModelCatalog>
  configurationUpdate: Promise<void> | null
  streamMetrics: StreamMetrics
  suggestionTracker: PromptSuggestionTracker
  suggestionTurnId: string | null
  contextSummary: ContextUsageSummary | null
  contextLoading: boolean
  contextError: string | null
  contextGeneration: number
  compactBoundary: CompactBoundary | null
  compacting: boolean
  apiProfileKey: string
  planUsageEpoch: number
  providerLabel: string
  titleModels: string[]
  apiLaunchProfileKey: string
  selectedSessionMeta: SessionMeta | null
  state: ReducerState
  /** 当前前台 turn 已发出、尚未收到该 turn 的 result。 */
  activeInputId: string | null
  deferredResultIds: Set<string>
  turnActive: boolean
  /** 主会话观察到的 Claude 异步 Agent 生命周期。 */
  subagents: SubagentRegistry
  /** 整体忙碌态：前台 turn 或异步 Agent 汇总周期仍在进行。 */
  streaming: boolean
  /** 软中断进行中：已写 interrupt control_request，等待 result 或兜底强杀 */
  interrupting: boolean
  /** 软中断超时强杀兜底定时器 id（清理点：result、兜底触发、closeRunningSession） */
  interruptTimer: number | null
  pendingPermissionRequestIds: Set<string>
  publication: FramePublication | null
  phase: RuntimePhase
  permissionSince: number | null
  timings: Record<string, number | undefined>
  unlisten: UnlistenFn[]
  permissionMode: AppSettings["defaultPermissionMode"]
  permissionModeSource: SessionPermissionModeSource
  composerPrefs: ComposerPrefs
  sessionComposer: ComposerPrefs | null
  collabMcpEnabled: boolean
  reviewLifecycle: RunReviewLifecycle | null
  reviewStatus: ReviewStatus
  reviewUnreliableReason: string | null
  reviewDiffs: ReviewRunDiff[]
  upstreamStatus: UpstreamStatusState | null
}

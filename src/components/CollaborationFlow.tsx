import { useCallback, useEffect, useMemo, useRef, useState } from "react"
import * as DialogPrimitive from "@radix-ui/react-dialog"
import {
  Ban,
  Bot,
  Check,
  CheckCircle2,
  ChevronRight,
  Clock,
  Copy,
  ExternalLink,
  FileDiff,
  FileEdit,
  FilePlus,
  FileX,
  Folder,
  GitBranch,
  KeyRound,
  ListChecks,
  Loader2,
  MessageSquare,
  Play,
  Plus,
  Power,
  RefreshCw,
  Reply,
  Send,
  ShieldAlert,
  Terminal,
  Trash2,
  Users,
  Wrench,
  X,
  XCircle
} from "lucide-react"
import { toast } from "sonner"
import { ConfirmDialog } from "@/components/ConfirmDialog"
import { AssistantMarkdown } from "@/components/AssistantMarkdown"
import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import { Input } from "@/components/ui/input"
import { Label } from "@/components/ui/label"
import { ScrollArea } from "@/components/ui/scroll-area"
import { Select } from "@/components/ui/select"
import { Switch } from "@/components/ui/switch"
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs"
import { Textarea } from "@/components/ui/textarea"
import {
  BUILTIN_COLLAB_PROVIDERS,
  enabledProviderList,
  loadCollabSettings,
  providerPathEnv,
  resolveEffectiveCollabPolicy,
  toCollabRuntimeSettings,
  type CollabSettings,
  type CollabWorkspaceMode,
  type SessionPermissionMode
} from "@/lib/collabSettings"
import {
  collabAddWorker,
  collabCancelWorker,
  collabCloseWorker,
  collabCreateSwarm,
  collabDeleteSwarm,
  collabListFlows,
  collabListSwarms,
  collabOpenProviderLogin,
  collabPostBoard,
  collabResolvePermission,
  collabSendWorker,
  collabSetWorkerConfig,
  collabVerifySwarm,
  onCollabEvent,
  openPath,
  type BoardMessage,
  type CollabEvent,
  type CollabFileChange,
  type CollabFlow,
  type CollabProviderPathOverride,
  type CollabStep,
  type NormalizedEntry,
  type PendingPermissionRequest,
  type PermissionOption,
  type SwarmSession,
  type SwarmWorker
} from "@/lib/ipc"
import { cn } from "@/lib/utils"

export interface CollaborationFlowProps {
  open: boolean
  onOpenChange: (open: boolean) => void
  cwd: string | null
  currentSessionId?: string | null
  currentPermissionMode?: SessionPermissionMode
}

export type SwarmConsoleTab = "board" | "workers" | "changes"

export interface SwarmTriageTarget {
  swarmId: string
  workerName: string
}

export interface SwarmTriageCounts {
  needsYou: number
  working: number
  idle: number
  done: number
  firstNeedsYouTarget: SwarmTriageTarget | null
  firstWorkingTarget: SwarmTriageTarget | null
}

export interface BoardPostDraft {
  text: string
  replyToSeq: number | null
  wakeMentions: boolean
}

export interface NewSwarmDraft {
  title: string
  goal: string
}

export interface AddWorkerDraft {
  name: string
  provider: string
  role: string
  workspaceMode: CollabWorkspaceMode
  writeAllowed: boolean
  writeLocked?: boolean
  allowedPathsText: string
  brief: string
}

export interface CollaborationConsoleViewProps {
  cwd: string | null
  currentSessionId?: string | null
  swarms: readonly SwarmSession[]
  legacyFlows: readonly CollabFlow[]
  loading: boolean
  selectedSwarmId: string | null
  selectedLegacyFlowId: string | null
  selectedWorkerName: string | null
  activeTab: SwarmConsoleTab
  showNewSwarmForm: boolean
  newSwarmDraft: NewSwarmDraft
  creatingSwarm: boolean
  showAddWorkerForm: boolean
  addWorkerDraft: AddWorkerDraft
  addingWorker: boolean
  providerOptions: Array<{ value: string; label: string }>
  boardDraft: BoardPostDraft
  postingBoard: boolean
  workerMessageDraft: string
  workerChallengeMode: boolean
  sendingWorkerMessage: boolean
  verifyCommand: string
  verifyWorkerName: string
  runningVerify: boolean
  busyActions: ReadonlySet<string>
  onRefresh: () => void
  onClose?: () => void
  onSelectSwarm: (swarmId: string) => void
  onSelectLegacyFlow: (flowId: string) => void
  onDeleteSwarm: (swarmId: string) => void
  onSelectWorker: (workerName: string) => void
  onTabChange: (tab: SwarmConsoleTab) => void
  onJumpToTarget: (target: SwarmTriageTarget) => void
  onToggleNewSwarmForm: (open: boolean) => void
  onNewSwarmDraftChange: (patch: Partial<NewSwarmDraft>) => void
  onCreateSwarm: () => void
  onToggleAddWorkerForm: (open: boolean) => void
  onAddWorkerDraftChange: (patch: Partial<AddWorkerDraft>) => void
  onAddWorker: () => void
  onBoardDraftChange: (patch: Partial<BoardPostDraft>) => void
  onPostBoard: () => void
  onWorkerMessageDraftChange: (text: string) => void
  onWorkerChallengeModeChange: (challenge: boolean) => void
  onSendWorkerMessage: () => void
  onCancelWorker: (swarmId: string, workerName: string) => void
  onCloseWorker: (swarmId: string, workerName: string) => void
  onSetWorkerConfig: (
    swarmId: string,
    workerName: string,
    configId: string,
    value: string
  ) => void
  onResolvePermission: (
    swarmId: string,
    requestId: string,
    optionId: string | null,
    cancelled: boolean
  ) => void
  onOpenProviderLogin: (provider: string) => void
  onVerifyCommandChange: (cmd: string) => void
  onVerifyWorkerNameChange: (workerName: string) => void
  onRunVerification: () => void
  headerTitle?: React.ReactNode
  closeButton?: React.ReactNode
}

const KNOWN_SEMANTIC_TAGS = [
  "DECISION",
  "STATUS",
  "RESULT",
  "DONE",
  "CHALLENGE",
  "QUESTION"
] as const

const KNOWN_SEMANTIC_TAG_SET = new Set<string>(KNOWN_SEMANTIC_TAGS)

const BUILTIN_PROVIDER_LABELS: Record<string, string> = {
  antigravity: "Antigravity",
  codex: "Codex",
  claude: "Claude",
  opencode: "OpenCode"
}

const PERMISSION_POLICY_LABELS: Record<string, string> = {
  follow_session: "跟随会话权限",
  ask_user: "操作前问你",
  accept_edits: "自动编辑",
  auto_allow: "项目内自动允许",
  read_only: "禁止修改"
}

const PERMISSION_OPTION_LABELS: Record<string, string> = {
  allow_once: "允许一次",
  allow_always: "始终允许",
  reject_once: "拒绝一次",
  reject_always: "始终拒绝"
}

type BadgeVariant =
  | "default"
  | "secondary"
  | "destructive"
  | "outline"
  | "primary"
  | "success"
  | "warn"

const WORKER_STATUS_META: Record<
  string,
  { label: string; badgeVariant: BadgeVariant; dotClass: string }
> = {
  starting: {
    label: "运行中",
    badgeVariant: "primary",
    dotClass: "bg-primary animate-pulse"
  },
  working: {
    label: "运行中",
    badgeVariant: "primary",
    dotClass: "bg-primary animate-pulse"
  },
  waiting_permission: {
    label: "等你批准",
    badgeVariant: "warn",
    dotClass: "bg-warn animate-pulse"
  },
  auth_required: {
    label: "需要登录",
    badgeVariant: "warn",
    dotClass: "bg-warn animate-pulse"
  },
  idle: {
    label: "空闲",
    badgeVariant: "outline",
    dotClass: "bg-muted-foreground/60"
  },
  completed: {
    label: "已完成",
    badgeVariant: "success",
    dotClass: "bg-connected"
  },
  cancelled: {
    label: "已取消",
    badgeVariant: "outline",
    dotClass: "bg-muted-foreground/40"
  },
  closed: {
    label: "已退出",
    badgeVariant: "outline",
    dotClass: "bg-muted-foreground/40"
  },
  failed: {
    label: "已停止",
    badgeVariant: "outline",
    dotClass: "bg-muted-foreground/50"
  }
}

const LEGACY_STATUS_LABELS: Record<
  string,
  { label: string; variant: BadgeVariant }
> = {
  draft: { label: "草稿", variant: "outline" },
  running: { label: "运行中", variant: "primary" },
  completed: { label: "已完成", variant: "success" },
  failed: { label: "已停止", variant: "outline" },
  approved: { label: "已审批", variant: "success" },
  rejected: { label: "已拒绝", variant: "warn" },
  verified: { label: "已验证", variant: "success" },
  cancelled: { label: "已取消", variant: "outline" }
}

const SWARM_STATUS_LABELS: Record<
  string,
  { label: string; variant: BadgeVariant }
> = {
  active: { label: "进行中", variant: "primary" },
  running: { label: "进行中", variant: "primary" },
  idle: { label: "空闲", variant: "outline" },
  completed: { label: "已完成", variant: "success" },
  closed: { label: "已关闭", variant: "outline" },
  cancelled: { label: "已取消", variant: "outline" }
}

/**
 * Normalize paths for Windows/POSIX equality checks.
 */
export function sameWorkspacePath(
  a: string | null | undefined,
  b: string | null | undefined
): boolean {
  if (!a || !b) return false
  const normalize = (p: string) =>
    p.trim().replace(/\\/g, "/").replace(/\/+$/, "").toLowerCase()
  return normalize(a) === normalize(b)
}

function compareIsoTimeAsc(a: string, b: string): number {
  const ta = Date.parse(a)
  const tb = Date.parse(b)
  if (!Number.isNaN(ta) && !Number.isNaN(tb) && ta !== tb) {
    return ta - tb
  }
  return a.localeCompare(b)
}

/**
 * STRICT Zero-Shift invariant: always order workers by `(createdAt, id)` ascending
 * so live status / entry updates NEVER jump worker tabs or cards.
 */
export function sortWorkersZeroShift(
  workers: readonly SwarmWorker[]
): SwarmWorker[] {
  return [...workers].sort((a, b) => {
    const byTime = compareIsoTimeAsc(a.createdAt, b.createdAt)
    if (byTime !== 0) return byTime
    return a.id.localeCompare(b.id)
  })
}

/**
 * Stable swarm list ordering by creation time descending, then ID ascending.
 * Never depends on `updatedAt`, so live updates never reorder the left rail.
 */
export function sortSwarmsStable(
  swarms: readonly SwarmSession[]
): SwarmSession[] {
  return [...swarms].sort((a, b) => {
    const byTime = compareIsoTimeAsc(b.createdAt, a.createdAt)
    if (byTime !== 0) return byTime
    return a.id.localeCompare(b.id)
  })
}

function normalizeSwarmOrder(swarm: SwarmSession): SwarmSession {
  const workers = sortWorkersZeroShift(swarm.workers)
  const board = [...swarm.board].sort((a, b) => a.seq - b.seq)
  return { ...swarm, workers, board }
}

/**
 * Pure event-driven state reducer for real-time `CollabEvent` stream.
 * Preserves Zero-Shift ordering for both swarms and workers.
 */
export function applyCollabEvent(
  swarms: readonly SwarmSession[],
  event: CollabEvent,
  projectCwd?: string | null
): SwarmSession[] {
  switch (event.type) {
    case "swarmUpdated": {
      if (projectCwd && !sameWorkspacePath(event.swarm.cwd, projectCwd)) {
        return [...swarms]
      }
      const nextSwarm = normalizeSwarmOrder(event.swarm)
      const idx = swarms.findIndex((s) => s.id === nextSwarm.id)
      if (idx >= 0) {
        const copy = [...swarms]
        copy[idx] = nextSwarm
        return copy
      }
      return sortSwarmsStable([nextSwarm, ...swarms])
    }

    case "boardMessage": {
      const idx = swarms.findIndex((s) => s.id === event.swarmId)
      if (idx < 0) return [...swarms]
      const target = swarms[idx]
      const existingIdx = target.board.findIndex(
        (m) => m.seq === event.message.seq
      )
      const nextBoard =
        existingIdx >= 0
          ? target.board.map((m, i) => (i === existingIdx ? event.message : m))
          : [...target.board, event.message].sort((a, b) => a.seq - b.seq)
      const copy = [...swarms]
      copy[idx] = {
        ...target,
        board: nextBoard,
        lastSeq: Math.max(target.lastSeq, event.message.seq),
        updatedAt: event.message.createdAt || target.updatedAt
      }
      return copy
    }

    case "workerUpdated": {
      const idx = swarms.findIndex((s) => s.id === event.swarmId)
      if (idx < 0) return [...swarms]
      const target = swarms[idx]
      const workerIdx = target.workers.findIndex(
        (w) => w.id === event.worker.id || w.name === event.worker.name
      )
      const nextWorkers =
        workerIdx >= 0
          ? target.workers.map((w, i) => (i === workerIdx ? event.worker : w))
          : [...target.workers, event.worker]
      const copy = [...swarms]
      copy[idx] = {
        ...target,
        workers: sortWorkersZeroShift(nextWorkers),
        updatedAt: event.worker.updatedAt || target.updatedAt
      }
      return copy
    }

    case "workerEntry": {
      const idx = swarms.findIndex((s) => s.id === event.swarmId)
      if (idx < 0) return [...swarms]
      const target = swarms[idx]
      const workerIdx = target.workers.findIndex(
        (w) => w.name === event.workerName
      )
      if (workerIdx < 0) return [...swarms]
      const worker = target.workers[workerIdx]
      const nextEntries = mergeWorkerEntry(
        worker.entries,
        event.entry,
        Boolean(event.append)
      )
      const copy = [...swarms]
      const nextWorkers = [...target.workers]
      nextWorkers[workerIdx] = {
        ...worker,
        entries: nextEntries,
        updatedAt: event.entry.createdAt || worker.updatedAt
      }
      copy[idx] = {
        ...target,
        workers: nextWorkers
      }
      return copy
    }

    case "permissionRequested": {
      const idx = swarms.findIndex((s) => s.id === event.swarmId)
      if (idx < 0) return [...swarms]
      const target = swarms[idx]
      const existingIdx = target.pendingPermissions.findIndex(
        (p) => p.id === event.request.id
      )
      const nextPending =
        existingIdx >= 0
          ? target.pendingPermissions.map((p, i) =>
              i === existingIdx ? event.request : p
            )
          : [...target.pendingPermissions, event.request]
      const copy = [...swarms]
      copy[idx] = {
        ...target,
        pendingPermissions: nextPending
      }
      return copy
    }

    case "permissionResolved": {
      const idx = swarms.findIndex((s) => s.id === event.swarmId)
      if (idx < 0) return [...swarms]
      const target = swarms[idx]
      const nextPending = target.pendingPermissions.filter(
        (p) => p.id !== event.requestId
      )
      if (nextPending.length === target.pendingPermissions.length) {
        return [...swarms]
      }
      const copy = [...swarms]
      copy[idx] = {
        ...target,
        pendingPermissions: nextPending
      }
      return copy
    }

    case "swarmDeleted": {
      return swarms.filter((s) => s.id !== event.swarmId)
    }
  }
}

function mergeWorkerEntry(
  entries: readonly NormalizedEntry[],
  incoming: NormalizedEntry,
  append: boolean
): NormalizedEntry[] {
  if (append) {
    let targetIdx = -1
    for (let i = entries.length - 1; i >= 0; i -= 1) {
      if (entries[i].id === incoming.id) {
        targetIdx = i
        break
      }
    }
    if (
      targetIdx < 0 &&
      entries.length > 0 &&
      (incoming.kind === "message" || incoming.kind === "thought")
    ) {
      const last = entries[entries.length - 1]
      if (
        last.kind === incoming.kind &&
        (last.toolCallId ?? null) === (incoming.toolCallId ?? null)
      ) {
        targetIdx = entries.length - 1
      }
    }
    if (targetIdx >= 0) {
      const prev = entries[targetIdx]
      const merged: NormalizedEntry = {
        ...prev,
        seq: Math.max(prev.seq, incoming.seq),
        title: incoming.title ?? prev.title,
        text: `${prev.text ?? ""}${incoming.text ?? ""}`,
        toolCallId: incoming.toolCallId ?? prev.toolCallId,
        toolKind: incoming.toolKind ?? prev.toolKind,
        toolStatus: incoming.toolStatus ?? prev.toolStatus,
        diffPath: incoming.diffPath ?? prev.diffPath,
        oldText: incoming.oldText ?? prev.oldText,
        newText: incoming.newText ?? prev.newText
      }
      return entries.map((e, i) => (i === targetIdx ? merged : e))
    }
  } else {
    let targetIdx = entries.findIndex((e) => e.id === incoming.id)
    if (
      targetIdx < 0 &&
      incoming.kind === "tool_call" &&
      incoming.toolCallId
    ) {
      targetIdx = entries.findIndex(
        (e) => e.kind === "tool_call" && e.toolCallId === incoming.toolCallId
      )
    }
    if (targetIdx >= 0) {
      const prev = entries[targetIdx]
      const replaced: NormalizedEntry = {
        ...prev,
        ...incoming,
        title: incoming.title ?? prev.title,
        text: incoming.text ?? prev.text,
        toolKind: incoming.toolKind ?? prev.toolKind,
        toolStatus: incoming.toolStatus ?? prev.toolStatus,
        diffPath: incoming.diffPath ?? prev.diffPath,
        oldText: incoming.oldText ?? prev.oldText,
        newText: incoming.newText ?? prev.newText
      }
      return entries.map((e, i) => (i === targetIdx ? replaced : e))
    }
  }

  return [...entries, incoming].sort((a, b) => a.seq - b.seq)
}

/**
 * Compute top-bar triage counters across project swarms.
 * `firstNeedsYouTarget` prefers `preferredSwarmId` if it has a pending item.
 */
export function computeSwarmTriage(
  swarms: readonly SwarmSession[],
  preferredSwarmId?: string | null
): SwarmTriageCounts {
  let needsYou = 0
  let working = 0
  let idle = 0
  let done = 0
  let firstNeedsYouTarget: SwarmTriageTarget | null = null
  let firstWorkingTarget: SwarmTriageTarget | null = null

  const ordered = preferredSwarmId
    ? [
        ...swarms.filter((s) => s.id === preferredSwarmId),
        ...swarms.filter((s) => s.id !== preferredSwarmId)
      ]
    : [...swarms]

  for (const swarm of ordered) {
    needsYou += swarm.pendingPermissions.length
    if (!firstNeedsYouTarget && swarm.pendingPermissions.length > 0) {
      firstNeedsYouTarget = {
        swarmId: swarm.id,
        workerName: swarm.pendingPermissions[0].workerName
      }
    }

    const sortedWorkers = sortWorkersZeroShift(swarm.workers)
    for (const worker of sortedWorkers) {
      if (worker.status === "auth_required") {
        needsYou += 1
        if (!firstNeedsYouTarget) {
          firstNeedsYouTarget = { swarmId: swarm.id, workerName: worker.name }
        }
      } else if (
        worker.status === "working" ||
        worker.status === "starting"
      ) {
        working += 1
        if (!firstWorkingTarget) {
          firstWorkingTarget = { swarmId: swarm.id, workerName: worker.name }
        }
      } else if (worker.status === "idle") {
        idle += 1
      } else if (
        worker.status === "completed" ||
        worker.status === "closed"
      ) {
        done += 1
      }
    }
  }

  return {
    needsYou,
    working,
    idle,
    done,
    firstNeedsYouTarget,
    firstWorkingTarget
  }
}

function stripMarkdownCodeSpans(text: string): string {
  return text.replace(/```[\s\S]*?```/g, " ").replace(/`[^`\n]*`/g, " ")
}

const LEADING_BOARD_MENTION_RE =
  /^@([a-zA-Z0-9][a-zA-Z0-9_-]{0,31})(?:([,，、:：;；])|(?=$|\s|\[))/

interface LeadingBoardHeader {
  tags: string[]
  leadingMentionTokens: string[]
  rest: string
}

/**
 * Scan the leading header prefix of a board message (whitespace, leading `@mention`
 * tokens, and consecutive known `[TAG]` markers), stopping immediately once regular
 * body prose starts. Mirrors Rust `parse_board_tags` in `src-tauri/src/collab/types.rs`.
 */
function scanLeadingBoardHeader(text: string): LeadingBoardHeader {
  const tags: string[] = []
  const seenTags = new Set<string>()
  const leadingMentionTokens: string[] = []
  let rest = text

  while (true) {
    rest = rest.trimStart()
    if (!rest) break

    if (rest.startsWith("@")) {
      const match = LEADING_BOARD_MENTION_RE.exec(rest)
      if (!match) break
      leadingMentionTokens.push(match[0])
      rest = rest.slice(match[0].length)
      continue
    }

    if (rest.startsWith("[")) {
      const closeIdx = rest.indexOf("]")
      if (closeIdx === -1) break
      const inner = rest.slice(1, closeIdx).trim()
      if (inner.includes("\n")) break
      const upper = inner.toUpperCase()
      if (!KNOWN_SEMANTIC_TAG_SET.has(upper)) break
      if (!seenTags.has(upper)) {
        seenTags.add(upper)
        tags.push(upper)
      }
      rest = rest.slice(closeIdx + 1)
      continue
    }

    break
  }

  return { tags, leadingMentionTokens, rest }
}

/**
 * Extract canonical uppercase semantic board tags (`[DECISION]`, `[STATUS]`,
 * `[RESULT]`, `[DONE]`, `[CHALLENGE]`, `[QUESTION]`) strictly from the leading
 * header prefix, merged with backend tags.
 */
export function parseBoardSemanticTags(
  text: string,
  existingTags: readonly string[] = []
): string[] {
  const out: string[] = []
  const seen = new Set<string>()
  const add = (raw: string) => {
    const upper = raw.trim().toUpperCase()
    if (KNOWN_SEMANTIC_TAG_SET.has(upper) && !seen.has(upper)) {
      seen.add(upper)
      out.push(upper)
    }
  }
  for (const tag of existingTags) add(tag)
  for (const tag of scanLeadingBoardHeader(text).tags) add(tag)
  return out
}

/**
 * Extract deduplicated lowercase `@mentions` outside code spans/emails/npm scopes,
 * merged with backend mentions.
 */
export function parseBoardMentions(
  text: string,
  existingMentions: readonly string[] = []
): string[] {
  const out: string[] = []
  const seen = new Set<string>()
  const add = (raw: string) => {
    const normalized = raw.trim().replace(/^@/, "").toLowerCase()
    if (normalized && !seen.has(normalized)) {
      seen.add(normalized)
      out.push(normalized)
    }
  }
  for (const mention of existingMentions) add(mention)
  const cleaned = stripMarkdownCodeSpans(text)
  const regex =
    /(^|[^a-zA-Z0-9_.\-+/\\@])@([a-zA-Z0-9][a-zA-Z0-9_-]{0,31})(?![a-zA-Z0-9_\-/])/g
  let match: RegExpExecArray | null
  while ((match = regex.exec(cleaned)) !== null) {
    add(match[2])
  }
  return out
}

export function buildAvailableWorkerProviders(
  cfg: CollabSettings
): Array<{ value: string; label: string }> {
  const enabled = enabledProviderList(cfg)
  const customMap = new Map(
    cfg.customAcpProviders.map((item) => [item.id.trim(), item])
  )
  const ids = enabled.length > 0 ? enabled : [...BUILTIN_COLLAB_PROVIDERS]
  return ids.map((id) => {
    const custom = customMap.get(id)
    if (custom) {
      const base = custom.label.trim() || id
      return {
        value: id,
        label: /acp/i.test(base) ? base : `${base} (ACP)`
      }
    }
    return {
      value: id,
      label: BUILTIN_PROVIDER_LABELS[id] ?? id
    }
  })
}

/**
 * Suppress internal backend/ACP error and duplicate auth entries from DOM rendering
 * to strictly satisfy global UI rules (technical errors stay in console.error only).
 */
export function isVisibleWorkerEntry(entry: NormalizedEntry): boolean {
  return entry.kind !== "error" && entry.kind !== "auth_required"
}

/**
 * Fetch current swarms and optional read-only V1 flows for a project cwd.
 * Strictly obeys global UI rule: IPC errors are logged via `console.error` only
 * and never surfaced as UI error banners or error strings.
 */
export async function loadProjectCollabSnapshot(cwd: string): Promise<{
  swarms: SwarmSession[]
  legacyFlows: CollabFlow[]
}> {
  const [swarmsRes, flowsRes] = await Promise.allSettled([
    collabListSwarms(cwd),
    collabListFlows(cwd)
  ])

  let swarms: SwarmSession[] = []
  if (swarmsRes.status === "fulfilled") {
    swarms = sortSwarmsStable(swarmsRes.value.map(normalizeSwarmOrder))
    for (const swarm of swarms) {
      for (const worker of swarm.workers) {
        for (const entry of worker.entries) {
          if (entry.kind === "error") {
            console.error(
              "[collab] worker error entry:",
              swarm.id,
              worker.name,
              entry.title ?? "",
              entry.text ?? ""
            )
          }
        }
      }
    }
  } else {
    console.error("[collab] failed to list swarms:", swarmsRes.reason)
  }

  let legacyFlows: CollabFlow[] = []
  if (flowsRes.status === "fulfilled") {
    legacyFlows = flowsRes.value
  } else {
    console.error("[collab] failed to list legacy V1 flows:", flowsRes.reason)
  }

  return { swarms, legacyFlows }
}

function providerDisplayName(
  provider: string,
  customLabels?: ReadonlyMap<string, string>
): string {
  return (
    BUILTIN_PROVIDER_LABELS[provider] ??
    customLabels?.get(provider) ??
    provider
  )
}

function permissionPolicyDisplayName(policy: string): string {
  return PERMISSION_POLICY_LABELS[policy] ?? policy
}

function permissionOptionDisplayName(option: PermissionOption): string {
  const trimmed = option.name.trim()
  if (trimmed && trimmed !== option.kind && trimmed !== option.optionId) {
    return trimmed
  }
  return (
    PERMISSION_OPTION_LABELS[option.kind] ??
    PERMISSION_OPTION_LABELS[option.optionId] ??
    trimmed ??
    option.optionId
  )
}

function permissionOptionButtonVariant(
  kind: string
): "default" | "outline" | "secondary" {
  if (kind === "allow_once") return "default"
  if (kind === "allow_always") return "secondary"
  return "outline"
}

/** 内部协议标签 → 用户能看懂的消息类型；一条消息只展示优先级最高的一个。 */
const MESSAGE_KIND_META: Record<string, { label: string; variant: BadgeVariant }> = {
  CHALLENGE: { label: "质疑", variant: "warn" },
  QUESTION: { label: "提问", variant: "warn" },
  DECISION: { label: "决定", variant: "primary" },
  RESULT: { label: "结论", variant: "success" },
  DONE: { label: "已完成", variant: "success" },
  STATUS: { label: "进展", variant: "secondary" }
}

const MESSAGE_KIND_PRIORITY = [
  "CHALLENGE",
  "QUESTION",
  "DECISION",
  "RESULT",
  "DONE",
  "STATUS"
] as const

export function primaryMessageKind(
  tags: readonly string[]
): { label: string; variant: BadgeVariant } | null {
  for (const tag of MESSAGE_KIND_PRIORITY) {
    if (tags.includes(tag)) return MESSAGE_KIND_META[tag]
  }
  return null
}

/**
 * 把正文里的 `[RESULT]` 等协议标签换成人话：开头的标签（含紧跟在开头 `@点名` 之后的）
 * 直接去掉（已由类型徽章表达），句中的替换为「结论」等中文词，避免断句；代码块内保持原样。
 */
export function stripSemanticTags(
  text: string,
  options?: { stripMentions?: boolean }
): string {
  const tagGroup = `(${KNOWN_SEMANTIC_TAGS.join("|")})`
  const inline = new RegExp(`\\[${tagGroup}\\]`, "gi")
  const header = scanLeadingBoardHeader(text)
  const strippedLeading = options?.stripMentions
    ? header.rest
    : header.tags.length > 0
      ? [...header.leadingMentionTokens, header.rest].filter(Boolean).join(" ")
      : text.trim()

  return strippedLeading
    .split(/(```[\s\S]*?```|`[^`\n]*`)/)
    .map((part, idx) =>
      idx % 2 === 1
        ? part
        : part.replace(
            inline,
            (_, tag: string) =>
              `「${MESSAGE_KIND_META[tag.toUpperCase()]?.label ?? tag}」`
          )
    )
    .join("")
    .trim()
}

function boardAuthorName(author: string): string {
  const lower = author.toLowerCase()
  if (lower === "coordinator") return "协调者"
  if (lower === "user") return "你"
  if (lower === "all") return "所有人"
  return author
}

function previewText(text: string, max: number): string {
  const flat = stripSemanticTags(text).replace(/\s+/g, " ").trim()
  return flat.length > max ? `${flat.slice(0, max)}…` : flat
}

function basename(path: string): string {
  const parts = path.split(/[\\/]+/).filter(Boolean)
  return parts[parts.length - 1] ?? path
}

const BACKGROUND_HINT = "关闭窗口不会打断助手，它们会在后台继续工作。"
const LONG_MESSAGE_CHARS = 240

function workerEffectiveStatus(
  worker: SwarmWorker,
  pendingCount: number
): { label: string; badgeVariant: BadgeVariant; dotClass: string } {
  if (pendingCount > 0) {
    return WORKER_STATUS_META.waiting_permission
  }
  return (
    WORKER_STATUS_META[worker.status] ?? {
      label: worker.status,
      badgeVariant: "outline",
      dotClass: "bg-muted-foreground/50"
    }
  )
}

function formatTime(value: string | null | undefined): string {
  if (!value) return "—"
  const date = new Date(value)
  if (Number.isNaN(date.getTime())) return value
  return date.toLocaleString()
}

function formatClockTime(value: string | null | undefined): string {
  if (!value) return ""
  const date = new Date(value)
  if (Number.isNaN(date.getTime())) return value
  return date.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" })
}

function formatCompactTokens(tokens: number): string {
  if (tokens >= 1_000_000) return `${(tokens / 1_000_000).toFixed(1)}M`
  if (tokens >= 1_000) return `${(tokens / 1_000).toFixed(1)}k`
  return String(tokens)
}

function shortId(id: string): string {
  return id.length > 8 ? id.slice(0, 8) : id
}

function reportCollabError(message: string, error: unknown) {
  console.error("[collab]", message, error)
  toast.error(message)
}

function copyText(text: string, label: string) {
  if (typeof navigator === "undefined" || !navigator.clipboard) return
  navigator.clipboard
    .writeText(text)
    .then(() => toast.success(`${label}已复制`))
    .catch((e) => {
      reportCollabError("复制失败", e)
    })
}

function buildOverridesFromSettings(
  cfg: CollabSettings
): CollabProviderPathOverride[] {
  return Object.entries(providerPathEnv(cfg)).map(([provider, path]) => ({
    provider,
    path
  }))
}

export function defaultAddWorkerDraft(
  cfg: CollabSettings,
  currentPermissionMode?: SessionPermissionMode | null
): AddWorkerDraft {
  const options = buildAvailableWorkerProviders(cfg)
  const provider =
    options.find((o) => o.value === cfg.defaultProvider)?.value ??
    options[0]?.value ??
    "antigravity"
  const effective = resolveEffectiveCollabPolicy(cfg, currentPermissionMode)
  return {
    name: "",
    provider,
    role: "架构与代码评审",
    workspaceMode: cfg.defaultWorkspaceMode,
    writeAllowed: effective.writeAllowed,
    allowedPathsText: cfg.defaultAllowedPaths.join(", "),
    brief: ""
  }
}

export function buildAddWorkerRequest(
  swarmId: string,
  draft: AddWorkerDraft,
  cfg: Pick<CollabSettings, "defaultPermissionPolicy">
): {
  swarmId: string
  name: string
  role: string
  provider: string
  brief: string
  workspaceMode: CollabWorkspaceMode
  writeAllowed: boolean
  allowedPaths: string[]
  permissionPolicy: CollabSettings["defaultPermissionPolicy"]
} {
  const allowedPaths = draft.writeAllowed
    ? draft.allowedPathsText
        .split(/[\r\n,]+/)
        .map((p) => p.trim())
        .filter(Boolean)
    : []
  return {
    swarmId,
    name: draft.name.trim(),
    role: draft.role.trim() || "协作分析",
    provider: draft.provider,
    brief: draft.brief.trim(),
    workspaceMode: draft.workspaceMode,
    writeAllowed: draft.writeAllowed,
    allowedPaths,
    permissionPolicy: draft.writeAllowed
      ? cfg.defaultPermissionPolicy
      : "read_only"
  }
}

export function CollaborationFlow({
  open,
  onOpenChange,
  cwd,
  currentSessionId,
  currentPermissionMode
}: CollaborationFlowProps) {
  const [swarms, setSwarms] = useState<SwarmSession[]>([])
  const [legacyFlows, setLegacyFlows] = useState<CollabFlow[]>([])
  const [loading, setLoading] = useState(false)
  const [selectedSwarmId, setSelectedSwarmId] = useState<string | null>(null)
  const [selectedLegacyFlowId, setSelectedLegacyFlowId] = useState<
    string | null
  >(null)
  const [selectedWorkerName, setSelectedWorkerName] = useState<string | null>(
    null
  )
  const [activeTab, setActiveTab] = useState<SwarmConsoleTab>("board")

  const [showNewSwarmForm, setShowNewSwarmForm] = useState(false)
  const [newSwarmDraft, setNewSwarmDraft] = useState<NewSwarmDraft>({
    title: "",
    goal: ""
  })
  const [creatingSwarm, setCreatingSwarm] = useState(false)
  const [deleteTarget, setDeleteTarget] = useState<SwarmSession | null>(null)
  const [discardWorktrees, setDiscardWorktrees] = useState(false)

  const [showAddWorkerForm, setShowAddWorkerForm] = useState(false)
  const [workerForm, setAddWorkerDraft] = useState<AddWorkerDraft>(() =>
    defaultAddWorkerDraft(loadCollabSettings())
  )
  const [addingWorker, setAddingWorker] = useState(false)

  const [boardDraft, setBoardDraft] = useState<BoardPostDraft>({
    text: "",
    replyToSeq: null,
    wakeMentions: true
  })
  const [postingBoard, setPostingBoard] = useState(false)

  const [workerMessageDraft, setWorkerMessageDraft] = useState("")
  const [workerChallengeMode, setWorkerChallengeMode] = useState(false)
  const [sendingWorkerMessage, setSendingWorkerMessage] = useState(false)

  const [verifyCommand, setVerifyCommand] = useState("")
  const [verifyWorkerName, setVerifyWorkerName] = useState("")
  const [runningVerify, setRunningVerify] = useState(false)
  const [busyActions, setBusyActions] = useState<Set<string>>(() => new Set())

  const reloadInFlightRef = useRef(false)

  const cfg = useMemo(() => loadCollabSettings(), [open])
  const providerOptions = useMemo(() => buildAvailableWorkerProviders(cfg), [cfg])
  const runtimeSettings = useMemo(
    () => toCollabRuntimeSettings(cfg, currentPermissionMode),
    [cfg, currentPermissionMode]
  )
  const canWrite = resolveEffectiveCollabPolicy(cfg, currentPermissionMode).writeAllowed
  const addWorkerDraft = {
    ...workerForm,
    writeAllowed: canWrite && workerForm.writeAllowed,
    writeLocked: !canWrite
  }

  const markBusy = useCallback((key: string, busy: boolean) => {
    setBusyActions((prev) => {
      const next = new Set(prev)
      if (busy) next.add(key)
      else next.delete(key)
      return next
    })
  }, [])

  const reload = useCallback(async () => {
    if (!open || !cwd) {
      if (!cwd) {
        setSwarms([])
        setLegacyFlows([])
        setSelectedSwarmId(null)
        setSelectedLegacyFlowId(null)
      }
      return
    }
    if (reloadInFlightRef.current) return
    reloadInFlightRef.current = true
    setLoading(true)
    try {
      const snapshot = await loadProjectCollabSnapshot(cwd)
      setSwarms(snapshot.swarms)
      setLegacyFlows(snapshot.legacyFlows)
      setSelectedSwarmId((cur) => {
        if (cur && snapshot.swarms.some((s) => s.id === cur)) return cur
        return snapshot.swarms[0]?.id ?? null
      })
      setSelectedLegacyFlowId((cur) => {
        if (cur && snapshot.legacyFlows.some((f) => f.id === cur)) return cur
        return null
      })
    } finally {
      reloadInFlightRef.current = false
      setLoading(false)
    }
  }, [cwd, open])

  useEffect(() => {
    if (!open) return
    void reload()
  }, [open, reload])

  useEffect(() => {
    if (!open || showAddWorkerForm) return
    setAddWorkerDraft(defaultAddWorkerDraft(cfg))
  }, [cfg, open, showAddWorkerForm])

  // Real-time event-driven subscription (replaces V1 2s polling!)
  useEffect(() => {
    if (!open || !cwd) return
    let disposed = false
    let unlisten: (() => void) | null = null

    onCollabEvent((event) => {
      if (disposed) return
      if (event.type === "workerEntry" && event.entry.kind === "error") {
        console.error(
          "[collab] worker error entry:",
          event.swarmId,
          event.workerName,
          event.entry.title ?? "",
          event.entry.text ?? ""
        )
      }
      setSwarms((prev) => {
        const next = applyCollabEvent(prev, event, cwd)
        return next
      })
      if (event.type === "swarmUpdated" && sameWorkspacePath(event.swarm.cwd, cwd)) {
        setSelectedSwarmId((cur) => cur ?? event.swarm.id)
      }
    })
      .then((fn) => {
        if (disposed) fn()
        else unlisten = fn
      })
      .catch((e) => {
        console.error("[collab] failed to subscribe to collab:event:", e)
      })

    return () => {
      disposed = true
      unlisten?.()
    }
  }, [cwd, open])

  // Keep selectedSwarmId & selectedWorkerName synchronized with loaded swarms
  const selectedSwarm = useMemo(
    () => swarms.find((s) => s.id === selectedSwarmId) ?? null,
    [swarms, selectedSwarmId]
  )

  useEffect(() => {
    if (!selectedSwarm) {
      if (swarms.length > 0 && !selectedLegacyFlowId) {
        setSelectedSwarmId(swarms[0].id)
      }
      setSelectedWorkerName(null)
      return
    }
    const sorted = sortWorkersZeroShift(selectedSwarm.workers)
    setSelectedWorkerName((cur) => {
      if (cur && sorted.some((w) => w.name === cur)) return cur
      return sorted[0]?.name ?? null
    })
  }, [selectedSwarm, swarms, selectedLegacyFlowId])

  const upsertSwarmState = useCallback(
    (next: SwarmSession) => {
      setSwarms((prev) =>
        applyCollabEvent(
          prev,
          { type: "swarmUpdated", swarmId: next.id, swarm: next },
          cwd
        )
      )
    },
    [cwd]
  )

  const handleCreateSwarm = useCallback(async () => {
    if (!cwd) return
    const title = newSwarmDraft.title.trim()
    const goal = newSwarmDraft.goal.trim()
    if (!title || !goal) return
    setCreatingSwarm(true)
    try {
      const created = await collabCreateSwarm({
        cwd,
        title,
        goal,
        claudeSessionId: currentSessionId ?? null,
        maxWorkers: cfg.maxWorkers,
        maxChallengeRounds: cfg.maxChallengeRounds,
        settings: runtimeSettings
      })
      upsertSwarmState(created)
      setSelectedLegacyFlowId(null)
      setSelectedSwarmId(created.id)
      setActiveTab("board")
      setNewSwarmDraft({ title: "", goal: "" })
      setShowNewSwarmForm(false)
      toast.success("任务已创建")
    } catch (e) {
      reportCollabError("创建任务失败", e)
    } finally {
      setCreatingSwarm(false)
    }
  }, [
    cfg,
    runtimeSettings,
    cwd,
    currentSessionId,
    newSwarmDraft,
    upsertSwarmState
  ])

  const handleDeleteSwarm = useCallback(
    async (swarmId: string, discard: boolean) => {
      const key = `delete:${swarmId}`
      markBusy(key, true)
      try {
        const retained = await collabDeleteSwarm(swarmId, discard)
        setSwarms((prev) => prev.filter((s) => s.id !== swarmId))
        setSelectedSwarmId((cur) => (cur === swarmId ? null : cur))
        toast.success("任务已删除", retained?.length ? {
          description: `已保留独立副本：${retained.join("、")}`,
        } : undefined)
      } catch (e) {
        reportCollabError("删除任务失败", e)
      } finally {
        markBusy(key, false)
      }
    },
    [markBusy]
  )

  const handleAddWorker = useCallback(async () => {
    if (!selectedSwarm) return
    const name = addWorkerDraft.name.trim()
    const brief = addWorkerDraft.brief.trim()
    if (!name || !brief) return
    setAddingWorker(true)
    try {
      const updated = await collabAddWorker(
        buildAddWorkerRequest(selectedSwarm.id, addWorkerDraft, cfg),
        runtimeSettings
      )
      upsertSwarmState(updated)
      const addedWorker =
        updated.workers.find(
          (w) => w.name.toLowerCase() === name.toLowerCase()
        ) ?? updated.workers[updated.workers.length - 1]
      if (addedWorker) {
        setSelectedWorkerName(addedWorker.name)
      }
      setActiveTab("workers")
      setAddWorkerDraft(defaultAddWorkerDraft(cfg))
      setShowAddWorkerForm(false)
      toast.success("助手已加入")
    } catch (e) {
      reportCollabError("添加助手失败", e)
    } finally {
      setAddingWorker(false)
    }
  }, [addWorkerDraft, cfg, runtimeSettings, selectedSwarm, upsertSwarmState])

  const handlePostBoard = useCallback(async () => {
    if (!selectedSwarm) return
    const text = boardDraft.text.trim()
    if (!text) return
    setPostingBoard(true)
    try {
      const posted = await collabPostBoard({
        swarmId: selectedSwarm.id,
        author: "user",
        text,
        replyToSeq: boardDraft.replyToSeq,
        wakeMentions: boardDraft.wakeMentions
      }, runtimeSettings)
      setSwarms((prev) =>
        applyCollabEvent(
          prev,
          { type: "boardMessage", swarmId: selectedSwarm.id, message: posted },
          cwd
        )
      )
      setBoardDraft((prev) => ({
        ...prev,
        text: "",
        replyToSeq: null
      }))
    } catch (e) {
      reportCollabError("发布留言失败", e)
    } finally {
      setPostingBoard(false)
    }
  }, [boardDraft, cwd, runtimeSettings, selectedSwarm])

  const handleSendWorkerMessage = useCallback(async () => {
    if (!selectedSwarm || !selectedWorkerName) return
    const message = workerMessageDraft.trim()
    if (!message) return
    setSendingWorkerMessage(true)
    try {
      const updated = await collabSendWorker({
        swarmId: selectedSwarm.id,
        workerName: selectedWorkerName,
        message,
        challenge: workerChallengeMode
      }, runtimeSettings)
      upsertSwarmState(updated)
      setWorkerMessageDraft("")
      setWorkerChallengeMode(false)
    } catch (e) {
      reportCollabError("发送消息失败", e)
    } finally {
      setSendingWorkerMessage(false)
    }
  }, [
    selectedSwarm,
    selectedWorkerName,
    upsertSwarmState,
    workerChallengeMode,
    workerMessageDraft,
    runtimeSettings
  ])

  const handleCancelWorker = useCallback(
    async (swarmId: string, workerName: string) => {
      const key = `cancel:${swarmId}:${workerName}`
      markBusy(key, true)
      try {
        const updated = await collabCancelWorker(swarmId, workerName)
        upsertSwarmState(updated)
      } catch (e) {
        reportCollabError("取消执行失败", e)
      } finally {
        markBusy(key, false)
      }
    },
    [markBusy, upsertSwarmState]
  )

  const handleCloseWorker = useCallback(
    async (swarmId: string, workerName: string) => {
      const key = `close:${swarmId}:${workerName}`
      markBusy(key, true)
      try {
        const updated = await collabCloseWorker(swarmId, workerName, false)
        upsertSwarmState(updated)
      } catch (e) {
        reportCollabError("关闭助手失败", e)
      } finally {
        markBusy(key, false)
      }
    },
    [markBusy, upsertSwarmState]
  )

  const handleSetWorkerConfig = useCallback(
    async (
      swarmId: string,
      workerName: string,
      configId: string,
      value: string
    ) => {
      const key = `config:${swarmId}:${workerName}:${configId}`
      markBusy(key, true)
      try {
        const updated = await collabSetWorkerConfig(
          swarmId,
          workerName,
          configId,
          value,
          runtimeSettings
        )
        upsertSwarmState(updated)
      } catch (e) {
        reportCollabError("更新助手设置失败", e)
      } finally {
        markBusy(key, false)
      }
    },
    [markBusy, runtimeSettings, upsertSwarmState]
  )

  const handleResolvePermission = useCallback(
    async (
      swarmId: string,
      requestId: string,
      optionId: string | null,
      cancelled: boolean
    ) => {
      const key = `perm:${requestId}`
      markBusy(key, true)
      try {
        const updated = await collabResolvePermission(
          swarmId,
          requestId,
          optionId,
          cancelled
        )
        upsertSwarmState(updated)
      } catch (e) {
        reportCollabError("提交审批失败", e)
      } finally {
        markBusy(key, false)
      }
    },
    [markBusy, upsertSwarmState]
  )

  const handleOpenProviderLogin = useCallback(
    async (provider: string) => {
      const key = `login:${provider}`
      markBusy(key, true)
      try {
        const overrides = buildOverridesFromSettings(loadCollabSettings())
        await collabOpenProviderLogin(provider, overrides)
        toast.success("已打开登录窗口，请在终端里完成登录")
      } catch (e) {
        reportCollabError("打开登录窗口失败", e)
      } finally {
        markBusy(key, false)
      }
    },
    [markBusy]
  )

  const handleRunVerification = useCallback(async () => {
    if (!selectedSwarm) return
    const command = verifyCommand.trim()
    if (!command) return
    setRunningVerify(true)
    try {
      const targetWorker = verifyWorkerName
        ? selectedSwarm.workers.find((w) => w.name === verifyWorkerName)
        : null
      const updated = await collabVerifySwarm({
        swarmId: selectedSwarm.id,
        command,
        cwd: targetWorker?.cwd ?? selectedSwarm.cwd,
        workerName: targetWorker?.name ?? null
      })
      upsertSwarmState(updated)
      setVerifyCommand("")
      const result = updated.verifications.at(-1)
      if (result?.exitCode === 0) toast.success("检查通过")
      else toast.error("检查未通过")
    } catch (e) {
      reportCollabError("运行检查失败", e)
    } finally {
      setRunningVerify(false)
    }
  }, [selectedSwarm, upsertSwarmState, verifyCommand, verifyWorkerName])

  const handleJumpToTarget = useCallback((target: SwarmTriageTarget) => {
    setSelectedLegacyFlowId(null)
    setSelectedSwarmId(target.swarmId)
    setSelectedWorkerName(target.workerName)
    setActiveTab("workers")
  }, [])

  return (
    <DialogPrimitive.Root open={open} onOpenChange={onOpenChange}>
      <DialogPrimitive.Portal>
        <DialogPrimitive.Overlay className="fixed inset-x-0 bottom-0 top-9 z-40 bg-background/35 backdrop-blur-[2px] duration-200 data-[state=closed]:animate-out data-[state=closed]:fade-out-0 data-[state=open]:animate-in data-[state=open]:fade-in-0" />
        <DialogPrimitive.Content
          aria-describedby={undefined}
          className="fixed bottom-1.5 right-1.5 top-10 z-50 flex w-[min(1160px,calc(100vw-0.75rem))] flex-col overflow-hidden rounded-xl border bg-background shadow-2xl outline-none duration-200 data-[state=closed]:animate-out data-[state=closed]:fade-out-0 data-[state=closed]:slide-out-to-right-8 data-[state=open]:animate-in data-[state=open]:fade-in-0 data-[state=open]:slide-in-from-right-8"
        >
          <CollaborationConsoleView
            cwd={cwd}
            currentSessionId={currentSessionId}
            swarms={swarms}
            legacyFlows={legacyFlows}
            loading={loading}
            selectedSwarmId={selectedSwarmId}
            selectedLegacyFlowId={selectedLegacyFlowId}
            selectedWorkerName={selectedWorkerName}
            activeTab={activeTab}
            showNewSwarmForm={showNewSwarmForm}
            newSwarmDraft={newSwarmDraft}
            creatingSwarm={creatingSwarm}
            showAddWorkerForm={showAddWorkerForm}
            addWorkerDraft={addWorkerDraft}
            addingWorker={addingWorker}
            providerOptions={providerOptions}
            boardDraft={boardDraft}
            postingBoard={postingBoard}
            workerMessageDraft={workerMessageDraft}
            workerChallengeMode={workerChallengeMode}
            sendingWorkerMessage={sendingWorkerMessage}
            verifyCommand={verifyCommand}
            verifyWorkerName={verifyWorkerName}
            runningVerify={runningVerify}
            busyActions={busyActions}
            onRefresh={() => void reload()}
            onSelectSwarm={(id) => {
              setSelectedLegacyFlowId(null)
              setSelectedSwarmId(id)
            }}
            onSelectLegacyFlow={(id) => {
              setSelectedLegacyFlowId(id)
            }}
            onDeleteSwarm={(id) => {
              setDiscardWorktrees(false)
              setDeleteTarget(swarms.find((swarm) => swarm.id === id) ?? null)
            }}
            onSelectWorker={(name) => setSelectedWorkerName(name)}
            onTabChange={setActiveTab}
            onJumpToTarget={handleJumpToTarget}
            onToggleNewSwarmForm={setShowNewSwarmForm}
            onNewSwarmDraftChange={(patch) =>
              setNewSwarmDraft((cur) => ({ ...cur, ...patch }))
            }
            onCreateSwarm={() => void handleCreateSwarm()}
            onToggleAddWorkerForm={setShowAddWorkerForm}
            onAddWorkerDraftChange={(patch) =>
              setAddWorkerDraft((cur) => ({ ...cur, ...patch }))
            }
            onAddWorker={() => void handleAddWorker()}
            onBoardDraftChange={(patch) =>
              setBoardDraft((cur) => ({ ...cur, ...patch }))
            }
            onPostBoard={() => void handlePostBoard()}
            onWorkerMessageDraftChange={setWorkerMessageDraft}
            onWorkerChallengeModeChange={setWorkerChallengeMode}
            onSendWorkerMessage={() => void handleSendWorkerMessage()}
            onCancelWorker={(swarmId, workerName) =>
              void handleCancelWorker(swarmId, workerName)
            }
            onCloseWorker={(swarmId, workerName) =>
              void handleCloseWorker(swarmId, workerName)
            }
            onSetWorkerConfig={(swarmId, workerName, configId, value) =>
              void handleSetWorkerConfig(swarmId, workerName, configId, value)
            }
            onResolvePermission={(swarmId, requestId, optionId, cancelled) =>
              void handleResolvePermission(
                swarmId,
                requestId,
                optionId,
                cancelled
              )
            }
            onOpenProviderLogin={(provider) =>
              void handleOpenProviderLogin(provider)
            }
            onVerifyCommandChange={setVerifyCommand}
            onVerifyWorkerNameChange={setVerifyWorkerName}
            onRunVerification={() => void handleRunVerification()}
            headerTitle={
              <DialogPrimitive.Title className="text-sm font-medium">
                蜂群协同
              </DialogPrimitive.Title>
            }
            closeButton={
              <DialogPrimitive.Close asChild>
                <Button
                  variant="ghost"
                  size="icon"
                  className="size-7"
                  aria-label="关闭"
                >
                  <X className="size-4" />
                </Button>
              </DialogPrimitive.Close>
            }
          />
          <ConfirmDialog
            open={deleteTarget !== null}
            onOpenChange={(next) => { if (!next) setDeleteTarget(null) }}
            title={`删除任务「${deleteTarget?.title ?? ""}」？`}
            description={<>
              <p>参与的助手会退出，讨论记录也会删除。</p>
              {deleteTarget?.workers.some((worker) => worker.worktreeBranch) && (
                <label className="mt-3 flex items-start gap-2">
                  <input type="checkbox" className="mt-1" checked={discardWorktrees}
                    onChange={(e) => setDiscardWorktrees(e.target.checked)} />
                  同时丢弃独立副本里未提交的文件和未合并的分支
                </label>
              )}
            </>}
            confirmText={discardWorktrees ? "删除并丢弃改动" : "删除任务"}
            destructive
            onConfirm={() => { if (deleteTarget) return handleDeleteSwarm(deleteTarget.id, discardWorktrees) }}
          />
        </DialogPrimitive.Content>
      </DialogPrimitive.Portal>
    </DialogPrimitive.Root>
  )
}

export function CollaborationConsoleView({
  cwd,
  currentSessionId,
  swarms,
  legacyFlows,
  loading,
  selectedSwarmId,
  selectedLegacyFlowId,
  selectedWorkerName,
  activeTab,
  showNewSwarmForm,
  newSwarmDraft,
  creatingSwarm,
  showAddWorkerForm,
  addWorkerDraft,
  addingWorker,
  providerOptions,
  boardDraft,
  postingBoard,
  workerMessageDraft,
  workerChallengeMode,
  sendingWorkerMessage,
  verifyCommand,
  verifyWorkerName,
  runningVerify,
  busyActions,
  onRefresh,
  onClose,
  onSelectSwarm,
  onSelectLegacyFlow,
  onDeleteSwarm,
  onSelectWorker,
  onTabChange,
  onJumpToTarget,
  onToggleNewSwarmForm,
  onNewSwarmDraftChange,
  onCreateSwarm,
  onToggleAddWorkerForm,
  onAddWorkerDraftChange,
  onAddWorker,
  onBoardDraftChange,
  onPostBoard,
  onWorkerMessageDraftChange,
  onWorkerChallengeModeChange,
  onSendWorkerMessage,
  onCancelWorker,
  onCloseWorker,
  onSetWorkerConfig,
  onResolvePermission,
  onOpenProviderLogin,
  onVerifyCommandChange,
  onVerifyWorkerNameChange,
  onRunVerification,
  headerTitle,
  closeButton
}: CollaborationConsoleViewProps) {
  const customLabels = useMemo(() => {
    const map = new Map<string, string>()
    for (const opt of providerOptions) {
      map.set(opt.value, opt.label)
    }
    return map
  }, [providerOptions])

  const selectedSwarm = useMemo(
    () =>
      selectedLegacyFlowId
        ? null
        : (swarms.find((s) => s.id === selectedSwarmId) ?? swarms[0] ?? null),
    [selectedLegacyFlowId, selectedSwarmId, swarms]
  )

  const selectedLegacyFlow = useMemo(
    () =>
      selectedLegacyFlowId
        ? (legacyFlows.find((f) => f.id === selectedLegacyFlowId) ?? null)
        : null,
    [legacyFlows, selectedLegacyFlowId]
  )

  const triage = useMemo(
    () => computeSwarmTriage(swarms, selectedSwarm?.id ?? null),
    [swarms, selectedSwarm?.id]
  )

  const projectName = cwd ? basename(cwd) : null

  return (
    <div className="flex h-full min-h-0 flex-col bg-background">
      {/* Header */}
      <div className="flex items-center justify-between gap-3 border-b px-4 py-2.5">
        <div className="flex min-w-0 items-center gap-2">
          <Bot className="size-4 shrink-0 text-muted-foreground" />
          {headerTitle ?? <h2 className="text-sm font-medium">蜂群协同</h2>}
          {projectName && (
            <span
              className="truncate text-xs text-muted-foreground"
              title={cwd ?? undefined}
            >
              · {projectName}
            </span>
          )}
        </div>
        <div className="flex shrink-0 items-center gap-1">
          <Button
            variant="ghost"
            size="icon"
            className="size-7"
            onClick={onRefresh}
            disabled={loading}
            aria-label="刷新"
            title="刷新"
          >
            <RefreshCw className={cn("size-4", loading && "animate-spin")} />
          </Button>
          {closeButton ?? (
            <Button
              variant="ghost"
              size="icon"
              className="size-7"
              onClick={onClose}
              aria-label="关闭"
            >
              <X className="size-4" />
            </Button>
          )}
        </div>
      </div>

      {/* 只在真的需要用户介入时出现 */}
      {cwd && triage.firstNeedsYouTarget && (
        <div className="flex items-center gap-2 border-b border-warn/30 bg-warn/10 px-4 py-2 text-xs">
          <ShieldAlert className="size-4 shrink-0 text-warn" />
          <span className="font-medium text-foreground">
            有 {triage.needsYou} 项需要你处理
          </span>
          <span className="text-muted-foreground">
            助手在等你批准操作或完成登录
          </span>
          <Button
            type="button"
            size="sm"
            variant="outline"
            className="ml-auto h-7 px-2.5 text-xs"
            onClick={() =>
              triage.firstNeedsYouTarget &&
              onJumpToTarget(triage.firstNeedsYouTarget)
            }
          >
            去处理
          </Button>
        </div>
      )}

      {/* Body */}
      {!cwd ? (
        <div className="grid flex-1 place-items-center px-6 text-center text-sm text-muted-foreground">
          先打开一个项目，再使用蜂群协同。
        </div>
      ) : swarms.length === 0 && legacyFlows.length === 0 ? (
        <div className="flex flex-1 flex-col items-center justify-center gap-4 px-6 text-center">
          {loading ? (
            <div className="flex items-center gap-2 text-sm text-muted-foreground">
              <Loader2 className="size-4 animate-spin" />
              <span>正在加载…</span>
            </div>
          ) : (
            <>
              <div className="grid size-11 place-items-center rounded-full bg-muted">
                <Users className="size-5 text-muted-foreground" />
              </div>
              <div className="max-w-sm space-y-1.5">
                <div className="text-sm font-medium">还没有协作任务</div>
                <p className="text-xs leading-relaxed text-muted-foreground">
                  开启协同后，Claude 会在需要时邀请其他 AI 助手一起分工、互相检查。你也可以自己新建一个任务。
                </p>
              </div>
              {showNewSwarmForm ? (
                <div className="w-full max-w-md text-left">
                  <NewSwarmFormCard
                    draft={newSwarmDraft}
                    creating={creatingSwarm}
                    onChange={onNewSwarmDraftChange}
                    onSubmit={onCreateSwarm}
                    onCancel={() => onToggleNewSwarmForm(false)}
                  />
                </div>
              ) : (
                <Button size="sm" onClick={() => onToggleNewSwarmForm(true)}>
                  <Plus />
                  新建任务
                </Button>
              )}
              <p className="text-[11px] text-muted-foreground">
                {BACKGROUND_HINT}
              </p>
            </>
          )}
        </div>
      ) : (
        <div className="grid min-h-0 flex-1 grid-cols-[248px_1fr]">
          {/* Left Rail */}
          <div className="flex min-h-0 flex-col border-r bg-muted/10">
            <div className="flex items-center justify-between px-3 pb-1 pt-2.5">
              <span className="text-xs font-medium text-muted-foreground">
                协作任务
              </span>
              <Button
                variant={showNewSwarmForm ? "secondary" : "ghost"}
                size="sm"
                className="h-7 px-2 text-xs"
                onClick={() => onToggleNewSwarmForm(!showNewSwarmForm)}
              >
                <Plus className="size-3.5" />
                新建
              </Button>
            </div>

            {showNewSwarmForm && (
              <div className="px-2 pb-2">
                <NewSwarmFormCard
                  draft={newSwarmDraft}
                  creating={creatingSwarm}
                  onChange={onNewSwarmDraftChange}
                  onSubmit={onCreateSwarm}
                  onCancel={() => onToggleNewSwarmForm(false)}
                />
              </div>
            )}

            <ScrollArea className="min-h-0 flex-1">
              <div className="flex flex-col gap-0.5 p-2 pt-1">
                {swarms.map((swarm) => (
                  <SwarmListItem
                    key={swarm.id}
                    swarm={swarm}
                    active={!selectedLegacyFlow && selectedSwarm?.id === swarm.id}
                    currentSession={currentSessionId ?? null}
                    deleting={busyActions.has(`delete:${swarm.id}`)}
                    onSelect={() => onSelectSwarm(swarm.id)}
                    onDelete={() => onDeleteSwarm(swarm.id)}
                  />
                ))}

                {legacyFlows.length > 0 && (
                  <details className="group/legacy mt-3">
                    <summary className="flex cursor-pointer select-none items-center gap-1.5 rounded-md px-2 py-1.5 text-xs text-muted-foreground hover:bg-accent/50 hover:text-foreground">
                      <ChevronRight className="size-3.5 shrink-0 transition-transform group-open/legacy:rotate-90" />
                      <span>旧版协同记录</span>
                      <span className="ml-auto tabular-nums">
                        {legacyFlows.length}
                      </span>
                    </summary>
                    <div className="flex flex-col gap-0.5 pt-1">
                      {legacyFlows.map((flow) => (
                        <button
                          key={flow.id}
                          type="button"
                          onClick={() => onSelectLegacyFlow(flow.id)}
                          className={cn(
                            "rounded-md px-2 py-1.5 text-left text-xs transition-colors",
                            selectedLegacyFlow?.id === flow.id
                              ? "bg-accent text-accent-foreground"
                              : "text-muted-foreground hover:bg-accent/60"
                          )}
                          title={flow.userPrompt}
                        >
                          <div className="line-clamp-1">
                            {flow.userPrompt || "（无描述）"}
                          </div>
                          <div className="mt-0.5 text-[11px] text-muted-foreground">
                            {flow.steps.length} 步
                          </div>
                        </button>
                      ))}
                    </div>
                  </details>
                )}
              </div>
            </ScrollArea>

            <p className="border-t px-3 py-2 text-[11px] leading-relaxed text-muted-foreground">
              {BACKGROUND_HINT}
            </p>
          </div>

          {/* Main Workspace */}
          <div className="flex min-h-0 flex-col overflow-hidden">
            {selectedLegacyFlow ? (
              <ScrollArea className="min-h-0 flex-1">
                <LegacyV1FlowReadOnlyView flow={selectedLegacyFlow} />
              </ScrollArea>
            ) : selectedSwarm ? (
              <SwarmWorkspace
                swarm={selectedSwarm}
                selectedWorkerName={selectedWorkerName}
                activeTab={activeTab}
                showAddWorkerForm={showAddWorkerForm}
                addWorkerDraft={addWorkerDraft}
                addingWorker={addingWorker}
                providerOptions={providerOptions}
                customLabels={customLabels}
                boardDraft={boardDraft}
                postingBoard={postingBoard}
                workerMessageDraft={workerMessageDraft}
                workerChallengeMode={workerChallengeMode}
                sendingWorkerMessage={sendingWorkerMessage}
                verifyCommand={verifyCommand}
                verifyWorkerName={verifyWorkerName}
                runningVerify={runningVerify}
                busyActions={busyActions}
                onSelectWorker={onSelectWorker}
                onTabChange={onTabChange}
                onToggleAddWorkerForm={onToggleAddWorkerForm}
                onAddWorkerDraftChange={onAddWorkerDraftChange}
                onAddWorker={onAddWorker}
                onBoardDraftChange={onBoardDraftChange}
                onPostBoard={onPostBoard}
                onWorkerMessageDraftChange={onWorkerMessageDraftChange}
                onWorkerChallengeModeChange={onWorkerChallengeModeChange}
                onSendWorkerMessage={onSendWorkerMessage}
                onCancelWorker={onCancelWorker}
                onCloseWorker={onCloseWorker}
                onSetWorkerConfig={onSetWorkerConfig}
                onResolvePermission={onResolvePermission}
                onOpenProviderLogin={onOpenProviderLogin}
                onVerifyCommandChange={onVerifyCommandChange}
                onVerifyWorkerNameChange={onVerifyWorkerNameChange}
                onRunVerification={onRunVerification}
              />
            ) : (
              <div className="grid flex-1 place-items-center text-sm text-muted-foreground">
                在左侧选择一个任务
              </div>
            )}
          </div>
        </div>
      )}
    </div>
  )
}

function NewSwarmFormCard({
  draft,
  creating,
  onChange,
  onSubmit,
  onCancel
}: {
  draft: NewSwarmDraft
  creating: boolean
  onChange: (patch: Partial<NewSwarmDraft>) => void
  onSubmit: () => void
  onCancel: () => void
}) {
  const canSubmit = Boolean(draft.title.trim() && draft.goal.trim()) && !creating
  return (
    <div className="space-y-2.5 rounded-lg border bg-card p-3">
      <div className="space-y-1">
        <Label htmlFor="swarm-new-title" className="text-[11px] text-muted-foreground">
          任务名称
        </Label>
        <Input
          id="swarm-new-title"
          value={draft.title}
          onChange={(e) => onChange({ title: e.target.value })}
          placeholder="例如：重构设置页"
          className="h-8 text-xs"
        />
      </div>
      <div className="space-y-1">
        <Label htmlFor="swarm-new-goal" className="text-[11px] text-muted-foreground">
          要完成什么
        </Label>
        <Textarea
          id="swarm-new-goal"
          value={draft.goal}
          onChange={(e) => onChange({ goal: e.target.value })}
          placeholder="写清楚目标、范围和怎样算完成"
          className="min-h-16 text-xs"
        />
      </div>
      <div className="flex items-center justify-end gap-1.5">
        <Button
          type="button"
          variant="ghost"
          size="sm"
          className="h-7 px-2 text-xs"
          onClick={onCancel}
          disabled={creating}
        >
          取消
        </Button>
        <Button
          type="button"
          size="sm"
          className="h-7 px-2.5 text-xs"
          disabled={!canSubmit}
          onClick={onSubmit}
        >
          {creating ? <Loader2 className="size-3.5 animate-spin" /> : <Plus className="size-3.5" />}
          创建
        </Button>
      </div>
    </div>
  )
}

function swarmProgressText(
  swarm: SwarmSession,
  triage: SwarmTriageCounts
): { text: string; tone: "warn" | "active" | "muted" } {
  if (triage.needsYou > 0) {
    return { text: `等你处理 ${triage.needsYou} 项`, tone: "warn" }
  }
  if (triage.working > 0) {
    return { text: `${triage.working} 位助手工作中`, tone: "active" }
  }
  const meta = SWARM_STATUS_LABELS[swarm.status]
  return { text: meta?.label ?? "空闲", tone: "muted" }
}

function SwarmListItem({
  swarm,
  active,
  currentSession,
  deleting,
  onSelect,
  onDelete
}: {
  swarm: SwarmSession
  active: boolean
  currentSession: string | null
  deleting: boolean
  onSelect: () => void
  onDelete: () => void
}) {
  const isCurrent =
    Boolean(currentSession && swarm.claudeSessionId && swarm.claudeSessionId === currentSession)
  const swarmTriage = computeSwarmTriage([swarm])
  const progress = swarmProgressText(swarm, swarmTriage)

  return (
    <div
      className={cn(
        "group relative rounded-md transition-colors",
        active ? "bg-accent text-accent-foreground" : "hover:bg-accent/50"
      )}
    >
      <button
        type="button"
        onClick={onSelect}
        className="w-full rounded-md px-2.5 py-2 text-left text-xs focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring/50"
        title={swarm.goal}
      >
        <div className="flex items-center gap-2 pr-6">
          <span
            className={cn(
              "size-2 shrink-0 rounded-full",
              progress.tone === "warn"
                ? "bg-warn animate-pulse"
                : progress.tone === "active"
                  ? "bg-primary animate-pulse"
                  : "bg-muted-foreground/40"
            )}
          />
          <span className="truncate font-medium text-foreground">
            {swarm.title || "未命名任务"}
          </span>
        </div>
        <div className="mt-1 flex items-center gap-1.5 pl-4 text-[11px] text-muted-foreground">
          <span className={cn(progress.tone === "warn" && "font-medium text-warn")}>
            {progress.text}
          </span>
          <span>·</span>
          <span className="tabular-nums">{swarm.workers.length} 位助手</span>
          {isCurrent && <span className="ml-auto text-primary">当前会话</span>}
        </div>
      </button>
      <Button
        type="button"
        variant="ghost"
        size="icon"
        disabled={deleting}
        onClick={(e) => {
          e.stopPropagation()
          onDelete()
        }}
        aria-label={`删除任务 ${swarm.title}`}
        title="删除任务"
        className="absolute right-1 top-1.5 size-6 opacity-0 transition-opacity group-hover:opacity-100 focus:opacity-100"
      >
        {deleting ? (
          <Loader2 className="size-3 animate-spin" />
        ) : (
          <Trash2 className="size-3 text-muted-foreground hover:text-destructive" />
        )}
      </Button>
    </div>
  )
}

function SwarmWorkspace({
  swarm,
  selectedWorkerName,
  activeTab,
  showAddWorkerForm,
  addWorkerDraft,
  addingWorker,
  providerOptions,
  customLabels,
  boardDraft,
  postingBoard,
  workerMessageDraft,
  workerChallengeMode,
  sendingWorkerMessage,
  verifyCommand,
  verifyWorkerName,
  runningVerify,
  busyActions,
  onSelectWorker,
  onTabChange,
  onToggleAddWorkerForm,
  onAddWorkerDraftChange,
  onAddWorker,
  onBoardDraftChange,
  onPostBoard,
  onWorkerMessageDraftChange,
  onWorkerChallengeModeChange,
  onSendWorkerMessage,
  onCancelWorker,
  onCloseWorker,
  onSetWorkerConfig,
  onResolvePermission,
  onOpenProviderLogin,
  onVerifyCommandChange,
  onVerifyWorkerNameChange,
  onRunVerification
}: {
  swarm: SwarmSession
  selectedWorkerName: string | null
  activeTab: SwarmConsoleTab
  showAddWorkerForm: boolean
  addWorkerDraft: AddWorkerDraft
  addingWorker: boolean
  providerOptions: Array<{ value: string; label: string }>
  customLabels: ReadonlyMap<string, string>
  boardDraft: BoardPostDraft
  postingBoard: boolean
  workerMessageDraft: string
  workerChallengeMode: boolean
  sendingWorkerMessage: boolean
  verifyCommand: string
  verifyWorkerName: string
  runningVerify: boolean
  busyActions: ReadonlySet<string>
  onSelectWorker: (workerName: string) => void
  onTabChange: (tab: SwarmConsoleTab) => void
  onToggleAddWorkerForm: (open: boolean) => void
  onAddWorkerDraftChange: (patch: Partial<AddWorkerDraft>) => void
  onAddWorker: () => void
  onBoardDraftChange: (patch: Partial<BoardPostDraft>) => void
  onPostBoard: () => void
  onWorkerMessageDraftChange: (text: string) => void
  onWorkerChallengeModeChange: (challenge: boolean) => void
  onSendWorkerMessage: () => void
  onCancelWorker: (swarmId: string, workerName: string) => void
  onCloseWorker: (swarmId: string, workerName: string) => void
  onSetWorkerConfig: (
    swarmId: string,
    workerName: string,
    configId: string,
    value: string
  ) => void
  onResolvePermission: (
    swarmId: string,
    requestId: string,
    optionId: string | null,
    cancelled: boolean
  ) => void
  onOpenProviderLogin: (provider: string) => void
  onVerifyCommandChange: (cmd: string) => void
  onVerifyWorkerNameChange: (workerName: string) => void
  onRunVerification: () => void
}) {
  const sortedWorkers = useMemo(
    () => sortWorkersZeroShift(swarm.workers),
    [swarm.workers]
  )
  const sortedBoard = useMemo(
    () => [...swarm.board].sort((a, b) => a.seq - b.seq),
    [swarm.board]
  )
  const swarmTriage = useMemo(() => computeSwarmTriage([swarm]), [swarm])
  const changeGroups = useMemo(() => groupWorkspaceChanges(sortedWorkers), [sortedWorkers])
  const totalChangedFiles = changeGroups.reduce((count, group) => count + group.files.length, 0)
  const swarmStatusMeta = SWARM_STATUS_LABELS[swarm.status] ?? {
    label: swarm.status,
    variant: "outline" as BadgeVariant
  }
  const activeWorkerName =
    sortedWorkers.find((w) => w.name === selectedWorkerName)?.name ??
    sortedWorkers[0]?.name ??
    null

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      {/* 任务头：标题、目标、参与助手 */}
      <div className="border-b px-5 pb-3 pt-4">
        <div className="flex items-start gap-3">
          <div className="min-w-0 flex-1">
            <div className="flex flex-wrap items-center gap-2">
              <h3 className="truncate text-base font-semibold">{swarm.title}</h3>
              <Badge variant={swarmStatusMeta.variant} className="font-sans">
                {swarmStatusMeta.label}
              </Badge>
            </div>
            {swarm.goal && <ExpandableText text={swarm.goal} className="mt-1" />}
          </div>
          <Button
            type="button"
            variant={showAddWorkerForm ? "secondary" : "outline"}
            size="sm"
            className="h-7 shrink-0 px-2.5 text-xs"
            onClick={() => onToggleAddWorkerForm(!showAddWorkerForm)}
          >
            <Plus className="size-3.5" />
            添加助手
          </Button>
        </div>

        <div
          className="mt-3 flex flex-wrap items-center gap-1.5"
          role="tablist"
          aria-label="参与的助手"
        >
          {sortedWorkers.length === 0 ? (
            <span className="text-xs text-muted-foreground">
              还没有助手加入。
            </span>
          ) : (
            sortedWorkers.map((worker) => {
              const pendingCount = swarm.pendingPermissions.filter(
                (p) => p.workerName === worker.name
              ).length
              const statusMeta = workerEffectiveStatus(worker, pendingCount)
              const selected =
                activeTab === "workers" && worker.name === activeWorkerName
              return (
                <button
                  key={worker.id}
                  type="button"
                  role="tab"
                  aria-selected={selected}
                  onClick={() => {
                    onSelectWorker(worker.name)
                    onTabChange("workers")
                  }}
                  title={`${worker.role || "助手"} · ${statusMeta.label}`}
                  className={cn(
                    "inline-flex items-center gap-1.5 rounded-full border py-0.5 pl-1 pr-2.5 text-xs transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring/50",
                    selected
                      ? "border-primary/40 bg-primary/10 text-foreground"
                      : "border-border bg-background text-foreground hover:bg-accent/60"
                  )}
                >
                  <WorkerAvatar name={worker.name} size="sm" />
                  <span className="font-medium">{worker.name}</span>
                  <span className="text-muted-foreground">
                    {providerDisplayName(worker.provider, customLabels)}
                  </span>
                  <span
                    className={cn("size-1.5 shrink-0 rounded-full", statusMeta.dotClass)}
                    aria-label={statusMeta.label}
                  />
                </button>
              )
            })
          )}
        </div>

        {showAddWorkerForm && (
          <div className="mt-3">
            <AddWorkerFormCard
              draft={addWorkerDraft}
              providerOptions={providerOptions}
              adding={addingWorker}
              onChange={onAddWorkerDraftChange}
              onSubmit={onAddWorker}
              onCancel={() => onToggleAddWorkerForm(false)}
            />
          </div>
        )}
      </div>

      <Tabs
        value={activeTab}
        onValueChange={(v) => onTabChange(v as SwarmConsoleTab)}
        className="flex min-h-0 flex-1 flex-col gap-0"
      >
        <div className="border-b px-5 py-1.5">
          <TabsList>
            <TabsTrigger value="board" className="text-xs">
              <MessageSquare className="size-3.5" />
              <span>讨论</span>
              <TabCount value={sortedBoard.length} />
            </TabsTrigger>
            <TabsTrigger value="workers" className="text-xs">
              <Users className="size-3.5" />
              <span>助手详情</span>
              {swarmTriage.needsYou > 0 && (
                <span className="size-1.5 rounded-full bg-warn" />
              )}
            </TabsTrigger>
            <TabsTrigger value="changes" className="text-xs">
              <FileDiff className="size-3.5" />
              <span>改动与检查</span>
              <TabCount value={totalChangedFiles} />
            </TabsTrigger>
          </TabsList>
        </div>

        <TabsContent
          value="board"
          className="flex min-h-0 flex-1 flex-col overflow-hidden"
        >
          <BoardTabView
            swarm={swarm}
            board={sortedBoard}
            workers={sortedWorkers}
            customLabels={customLabels}
            draft={boardDraft}
            posting={postingBoard}
            onDraftChange={onBoardDraftChange}
            onPost={onPostBoard}
            onJumpToWorker={(name) => {
              onSelectWorker(name)
              onTabChange("workers")
            }}
          />
        </TabsContent>

        <TabsContent
          value="workers"
          className="flex min-h-0 flex-1 flex-col overflow-hidden"
        >
          <WorkerWorkbenchTabView
            swarm={swarm}
            workers={sortedWorkers}
            selectedWorkerName={selectedWorkerName}
            customLabels={customLabels}
            messageDraft={workerMessageDraft}
            challengeMode={workerChallengeMode}
            sendingMessage={sendingWorkerMessage}
            busyActions={busyActions}
            onOpenAddWorker={() => onToggleAddWorkerForm(true)}
            onMessageDraftChange={onWorkerMessageDraftChange}
            onChallengeModeChange={onWorkerChallengeModeChange}
            onSendMessage={onSendWorkerMessage}
            onCancelWorker={onCancelWorker}
            onCloseWorker={onCloseWorker}
            onSetWorkerConfig={onSetWorkerConfig}
            onResolvePermission={onResolvePermission}
            onOpenProviderLogin={onOpenProviderLogin}
          />
        </TabsContent>

        <TabsContent
          value="changes"
          className="flex min-h-0 flex-1 flex-col overflow-hidden"
        >
          <ChangesAndVerificationTabView
            swarm={swarm}
            workers={sortedWorkers}
            groups={changeGroups}
            verifyCommand={verifyCommand}
            verifyWorkerName={verifyWorkerName}
            runningVerify={runningVerify}
            onVerifyCommandChange={onVerifyCommandChange}
            onVerifyWorkerNameChange={onVerifyWorkerNameChange}
            onRunVerification={onRunVerification}
          />
        </TabsContent>
      </Tabs>
    </div>
  )
}

function TabCount({ value }: { value: number }) {
  if (value <= 0) return null
  return (
    <span className="text-[11px] tabular-nums text-muted-foreground">
      {value}
    </span>
  )
}

/** 名字首字母头像；颜色只区分「协调者 / 你 / 助手」三类，不做彩虹色。 */
function WorkerAvatar({
  name,
  kind = "worker",
  size = "md"
}: {
  name: string
  kind?: "coordinator" | "user" | "worker"
  size?: "sm" | "md"
}) {
  const initial =
    kind === "coordinator" ? "协" : kind === "user" ? "你" : (name.trim()[0] ?? "?").toUpperCase()
  return (
    <span
      aria-hidden
      className={cn(
        "grid shrink-0 place-items-center rounded-full font-medium",
        size === "sm" ? "size-5 text-[10px]" : "size-7 text-xs",
        kind === "coordinator"
          ? "bg-primary/15 text-primary"
          : kind === "user"
            ? "bg-secondary text-secondary-foreground ring-1 ring-border"
            : "bg-muted text-foreground"
      )}
    >
      {initial}
    </span>
  )
}

/** 长文本默认收起，避免协调者的长指令把整屏撑满。 */
function ExpandableText({
  text,
  className,
  limit = 120
}: {
  text: string
  className?: string
  limit?: number
}) {
  const [expanded, setExpanded] = useState(false)
  const long = text.length > limit
  return (
    <div className={cn("text-xs leading-relaxed text-muted-foreground", className)}>
      <p className={cn("whitespace-pre-wrap", long && !expanded && "line-clamp-2")}>
        {text}
      </p>
      {long && (
        <button
          type="button"
          onClick={() => setExpanded((v) => !v)}
          className="mt-0.5 text-[11px] text-foreground/70 underline-offset-2 hover:text-foreground hover:underline"
        >
          {expanded ? "收起" : "展开"}
        </button>
      )}
    </div>
  )
}

function AddWorkerFormCard({
  draft,
  providerOptions,
  adding,
  onChange,
  onSubmit,
  onCancel
}: {
  draft: AddWorkerDraft
  providerOptions: Array<{ value: string; label: string }>
  adding: boolean
  onChange: (patch: Partial<AddWorkerDraft>) => void
  onSubmit: () => void
  onCancel: () => void
}) {
  const canSubmit = Boolean(draft.name.trim() && draft.brief.trim()) && !adding

  return (
    <div className="space-y-3 rounded-lg border bg-muted/20 p-3">
      <div className="grid gap-2.5 sm:grid-cols-3">
        <div className="space-y-1">
          <Label htmlFor="worker-add-name" className="text-[11px] text-muted-foreground">
            称呼
          </Label>
          <Input
            id="worker-add-name"
            value={draft.name}
            onChange={(e) => onChange({ name: e.target.value })}
            placeholder="例如 reviewer"
            className="h-8 text-xs"
          />
        </div>
        <div className="space-y-1">
          <Label htmlFor="worker-add-provider" className="text-[11px] text-muted-foreground">
            使用哪个助手
          </Label>
          <Select
            id="worker-add-provider"
            value={draft.provider}
            onChange={(e) => onChange({ provider: e.target.value })}
            options={providerOptions}
            className="h-8 text-xs"
          />
        </div>
        <div className="space-y-1">
          <Label htmlFor="worker-add-role" className="text-[11px] text-muted-foreground">
            负责什么
          </Label>
          <Input
            id="worker-add-role"
            value={draft.role}
            onChange={(e) => onChange({ role: e.target.value })}
            placeholder="例如 代码评审"
            className="h-8 text-xs"
          />
        </div>
      </div>

      <div className="space-y-1">
        <Label htmlFor="worker-add-brief" className="text-[11px] text-muted-foreground">
          要它做的事
        </Label>
        <Textarea
          id="worker-add-brief"
          value={draft.brief}
          onChange={(e) => onChange({ brief: e.target.value })}
          placeholder="说明具体任务、限制和怎样算完成"
          className="min-h-16 text-xs"
        />
      </div>

      <details className="group/more">
        <summary className="inline-flex cursor-pointer select-none items-center gap-1 text-[11px] text-muted-foreground hover:text-foreground">
          <ChevronRight className="size-3 transition-transform group-open/more:rotate-90" />
          更多选项
          <span className="text-muted-foreground/80">
            （{draft.writeAllowed ? "可以改文件" : "只读"} ·{" "}
            {draft.workspaceMode === "worktree" ? "独立副本" : "共享目录"}）
          </span>
        </summary>
        <div className="mt-2 grid gap-2.5 sm:grid-cols-2">
          <div className="space-y-1">
            <Label htmlFor="worker-add-workspace" className="text-[11px] text-muted-foreground">
              工作目录
            </Label>
            <Select
              id="worker-add-workspace"
              value={draft.workspaceMode}
              onChange={(e) =>
                onChange({
                  workspaceMode: e.target.value as CollabWorkspaceMode
                })
              }
              options={[
                { value: "inherit", label: "共享项目目录" },
                { value: "worktree", label: "独立副本（Git Worktree）" }
              ]}
              className="h-8 text-xs"
            />
          </div>

          <div className="flex items-center justify-between rounded-md border bg-background px-3 py-1.5">
            <Label htmlFor="worker-add-write" className="text-xs">
              允许修改文件
            </Label>
            <Switch
              id="worker-add-write"
              disabled={draft.writeLocked}
              checked={draft.writeAllowed}
              onCheckedChange={(writeAllowed) => onChange({ writeAllowed })}
            />
          </div>

          {draft.writeAllowed && (
            <div className="space-y-1 sm:col-span-2">
              <Label htmlFor="worker-add-paths" className="text-[11px] text-muted-foreground">
                只允许修改这些目录（逗号分隔，留空不限制）
              </Label>
              <Input
                id="worker-add-paths"
                value={draft.allowedPathsText}
                onChange={(e) => onChange({ allowedPathsText: e.target.value })}
                placeholder="例如 src/components, src/lib"
                className="h-8 font-mono text-xs"
              />
            </div>
          )}
        </div>
      </details>

      <div className="flex items-center justify-end gap-2">
        <Button
          type="button"
          variant="ghost"
          size="sm"
          className="h-7 px-2.5 text-xs"
          disabled={adding}
          onClick={onCancel}
        >
          取消
        </Button>
        <Button
          type="button"
          size="sm"
          className="h-7 px-3 text-xs"
          disabled={!canSubmit}
          onClick={onSubmit}
        >
          {adding ? (
            <Loader2 className="size-3.5 animate-spin" />
          ) : (
            <Plus className="size-3.5" />
          )}
          添加并开始
        </Button>
      </div>
    </div>
  )
}

function BoardTabView({
  swarm,
  board,
  workers,
  customLabels,
  draft,
  posting,
  onDraftChange,
  onPost,
  onJumpToWorker
}: {
  swarm: SwarmSession
  board: readonly BoardMessage[]
  workers: readonly SwarmWorker[]
  customLabels: ReadonlyMap<string, string>
  draft: BoardPostDraft
  posting: boolean
  onDraftChange: (patch: Partial<BoardPostDraft>) => void
  onPost: () => void
  onJumpToWorker: (workerName: string) => void
}) {
  const workersByName = useMemo(
    () => new Map(workers.map((w) => [w.name.toLowerCase(), w])),
    [workers]
  )
  const boardBySeq = useMemo(
    () => new Map(board.map((m) => [m.seq, m])),
    [board]
  )
  const replyTarget =
    draft.replyToSeq !== null ? (boardBySeq.get(draft.replyToSeq) ?? null) : null

  const insertMention = (name: string) => {
    const cur = draft.text
    const spacer = cur.length > 0 && !/\s$/.test(cur) ? " " : ""
    onDraftChange({ text: `${cur}${spacer}@${name} ` })
  }

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <ScrollArea className="min-h-0 flex-1">
        <div className="mx-auto max-w-3xl px-5 py-2">
          {board.length === 0 ? (
            <div className="py-12 text-center text-xs text-muted-foreground">
              还没有讨论。助手们的进展和结论会出现在这里，你也可以在下方留言。
            </div>
          ) : (
            board.map((msg) => (
              <BoardMessageCard
                key={`${msg.seq}-${msg.id}`}
                message={msg}
                cwd={swarm.cwd}
                customLabels={customLabels}
                workersByName={workersByName}
                replyTo={
                  msg.replyToSeq != null
                    ? (boardBySeq.get(msg.replyToSeq) ?? null)
                    : null
                }
                onReply={() => onDraftChange({ replyToSeq: msg.seq })}
                onJumpToWorker={onJumpToWorker}
              />
            ))
          )}
        </div>
      </ScrollArea>

      <div className="border-t px-5 py-3">
        <div className="mx-auto max-w-3xl space-y-2">
          {replyTarget && (
            <div className="flex items-center gap-1.5 text-[11px] text-muted-foreground">
              <Reply className="size-3" />
              <span>
                回复 {boardAuthorName(replyTarget.author)}：
                <span className="text-foreground/80">
                  {previewText(replyTarget.text, 40)}
                </span>
              </span>
              <button
                type="button"
                onClick={() => onDraftChange({ replyToSeq: null })}
                aria-label="取消回复"
                className="ml-0.5 rounded p-0.5 hover:bg-accent hover:text-foreground"
              >
                <X className="size-3" />
              </button>
            </div>
          )}

          <Textarea
            value={draft.text}
            onChange={(e) => onDraftChange({ text: e.target.value })}
            onKeyDown={(e) => {
              if (
                e.key === "Enter" &&
                (e.ctrlKey || e.metaKey) &&
                !e.nativeEvent.isComposing
              ) {
                e.preventDefault()
                if (draft.text.trim() && !posting) onPost()
              }
            }}
            placeholder="给助手们留言，用 @称呼 点名某一位（Ctrl+Enter 发送）"
            className="min-h-14 bg-background text-[13px]"
          />

          <div className="flex flex-wrap items-center justify-between gap-2">
            <div className="flex flex-wrap items-center gap-1">
              <span className="mr-0.5 text-[11px] text-muted-foreground">点名</span>
              <MentionChip label="所有人" onClick={() => insertMention("all")} />
              {workers.map((w) => (
                <MentionChip
                  key={w.id}
                  label={w.name}
                  onClick={() => insertMention(w.name)}
                />
              ))}
            </div>
            <div className="flex items-center gap-3">
              <div className="flex items-center gap-1.5">
                <Switch
                  id="board-wake-mentions"
                  checked={draft.wakeMentions}
                  onCheckedChange={(wakeMentions) =>
                    onDraftChange({ wakeMentions })
                  }
                />
                <Label
                  htmlFor="board-wake-mentions"
                  className="cursor-pointer text-[11px] text-muted-foreground"
                >
                  立即通知被点名的助手
                </Label>
              </div>
              <Button
                type="button"
                size="sm"
                className="h-7 px-3 text-xs"
                disabled={!draft.text.trim() || posting}
                onClick={onPost}
              >
                {posting ? (
                  <Loader2 className="size-3.5 animate-spin" />
                ) : (
                  <Send className="size-3.5" />
                )}
                发送
              </Button>
            </div>
          </div>
        </div>
      </div>
    </div>
  )
}

function MentionChip({ label, onClick }: { label: string; onClick: () => void }) {
  return (
    <button
      type="button"
      onClick={onClick}
      className="rounded-full border bg-background px-2 py-0.5 text-[11px] text-muted-foreground transition-colors hover:border-primary/40 hover:text-primary focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring/50"
    >
      @{label}
    </button>
  )
}

function BoardMessageCard({
  message,
  cwd,
  customLabels,
  workersByName,
  replyTo,
  onReply,
  onJumpToWorker
}: {
  message: BoardMessage
  cwd: string
  customLabels: ReadonlyMap<string, string>
  workersByName: ReadonlyMap<string, SwarmWorker>
  replyTo: BoardMessage | null
  onReply: () => void
  onJumpToWorker: (workerName: string) => void
}) {
  const [expanded, setExpanded] = useState(false)
  const kind = useMemo(
    () => primaryMessageKind(parseBoardSemanticTags(message.text, message.tags)),
    [message.text, message.tags]
  )
  const recipients = useMemo(() => {
    const rawMentions =
      message.mentions.length > 0
        ? parseBoardMentions("", message.mentions)
        : parseBoardMentions(message.text)
    return rawMentions.filter((m) => m !== message.author.toLowerCase())
  }, [message.text, message.mentions, message.author])
  const body = useMemo(() => {
    if (recipients.length > 0) {
      const stripped = stripSemanticTags(message.text, { stripMentions: true })
      if (stripped) return stripped
    }
    return stripSemanticTags(message.text)
  }, [message.text, recipients.length])
  const isLong = body.length > LONG_MESSAGE_CHARS || body.split("\n").length > 8

  const authorKind =
    message.author === "coordinator"
      ? "coordinator"
      : message.author === "user"
        ? "user"
        : "worker"
  const worker = workersByName.get(message.author.toLowerCase())
  const providerId = message.authorProvider ?? worker?.provider ?? null
  const subtitle =
    authorKind === "coordinator"
      ? "Claude"
      : authorKind === "user"
        ? null
        : [providerId ? providerDisplayName(providerId, customLabels) : null, worker?.role]
            .filter(Boolean)
            .join(" · ")

  return (
    <article className="group flex gap-3 border-b py-3.5 last:border-b-0">
      <WorkerAvatar name={message.author} kind={authorKind} />
      <div className="min-w-0 flex-1">
        <header className="flex flex-wrap items-center gap-x-2 gap-y-0.5">
          {authorKind === "worker" && worker ? (
            <button
              type="button"
              onClick={() => onJumpToWorker(worker.name)}
              className="text-[13px] font-medium hover:underline"
            >
              {message.author}
            </button>
          ) : (
            <span className="text-[13px] font-medium">
              {boardAuthorName(message.author)}
            </span>
          )}
          {subtitle && (
            <span className="text-[11px] text-muted-foreground">{subtitle}</span>
          )}
          {kind && (
            <Badge variant={kind.variant} className="font-sans text-[11px]">
              {kind.label}
            </Badge>
          )}
          <div className="ml-auto flex items-center gap-0.5 text-[11px] text-muted-foreground">
            <div className="flex items-center opacity-0 transition-opacity group-hover:opacity-100 group-focus-within:opacity-100">
              <Button
                type="button"
                variant="ghost"
                size="icon"
                className="size-6"
                onClick={onReply}
                aria-label="回复这条消息"
                title="回复"
              >
                <Reply className="size-3" />
              </Button>
              <Button
                type="button"
                variant="ghost"
                size="icon"
                className="size-6"
                onClick={() => copyText(message.text, "消息")}
                aria-label="复制这条消息"
                title="复制"
              >
                <Copy className="size-3" />
              </Button>
            </div>
            <time
              className="tabular-nums"
              dateTime={message.createdAt}
              title={formatTime(message.createdAt)}
            >
              {formatClockTime(message.createdAt)}
            </time>
          </div>
        </header>

        {(replyTo || recipients.length > 0) && (
          <div className="mt-0.5 flex flex-wrap items-center gap-x-2 text-[11px] text-muted-foreground">
            {replyTo && (
              <span className="inline-flex items-center gap-1">
                <Reply className="size-3" />
                回复 {boardAuthorName(replyTo.author)}
              </span>
            )}
            {recipients.length > 0 && (
              <span>
                发给{" "}
                {recipients.map((name, idx) => {
                  const target = workersByName.get(name)
                  return (
                    <span key={name}>
                      {idx > 0 && "、"}
                      {target ? (
                        <button
                          type="button"
                          onClick={() => onJumpToWorker(target.name)}
                          className="text-foreground/80 hover:text-primary hover:underline"
                        >
                          {target.name}
                        </button>
                      ) : (
                        <span className="text-foreground/80">
                          {boardAuthorName(name)}
                        </span>
                      )}
                    </span>
                  )
                })}
              </span>
            )}
          </div>
        )}

        <div
          className={cn(
            "relative mt-1.5 text-[13px] leading-relaxed",
            isLong && !expanded && "max-h-40 overflow-hidden"
          )}
        >
          <AssistantMarkdown text={body} cwd={cwd} variant="activity" />
          {isLong && !expanded && (
            <div className="pointer-events-none absolute inset-x-0 bottom-0 h-10 bg-gradient-to-t from-background to-transparent" />
          )}
        </div>
        {isLong && (
          <button
            type="button"
            onClick={() => setExpanded((v) => !v)}
            className="mt-1 text-[11px] text-muted-foreground underline-offset-2 hover:text-foreground hover:underline"
          >
            {expanded ? "收起" : "展开全文"}
          </button>
        )}
      </div>
    </article>
  )
}

function WorkerWorkbenchTabView({
  swarm,
  workers,
  selectedWorkerName,
  customLabels,
  messageDraft,
  challengeMode,
  sendingMessage,
  busyActions,
  onOpenAddWorker,
  onMessageDraftChange,
  onChallengeModeChange,
  onSendMessage,
  onCancelWorker,
  onCloseWorker,
  onSetWorkerConfig,
  onResolvePermission,
  onOpenProviderLogin
}: {
  swarm: SwarmSession
  workers: readonly SwarmWorker[]
  selectedWorkerName: string | null
  customLabels: ReadonlyMap<string, string>
  messageDraft: string
  challengeMode: boolean
  sendingMessage: boolean
  busyActions: ReadonlySet<string>
  onOpenAddWorker: () => void
  onMessageDraftChange: (text: string) => void
  onChallengeModeChange: (challenge: boolean) => void
  onSendMessage: () => void
  onCancelWorker: (swarmId: string, workerName: string) => void
  onCloseWorker: (swarmId: string, workerName: string) => void
  onSetWorkerConfig: (
    swarmId: string,
    workerName: string,
    configId: string,
    value: string
  ) => void
  onResolvePermission: (
    swarmId: string,
    requestId: string,
    optionId: string | null,
    cancelled: boolean
  ) => void
  onOpenProviderLogin: (provider: string) => void
}) {
  if (workers.length === 0) {
    return (
      <div className="flex flex-1 flex-col items-center justify-center gap-3 p-6 text-center">
        <p className="text-xs text-muted-foreground">
          还没有助手加入。Claude 会按需邀请，你也可以手动添加。
        </p>
        <Button type="button" size="sm" variant="outline" onClick={onOpenAddWorker}>
          <Plus className="size-3.5" />
          添加助手
        </Button>
      </div>
    )
  }

  const activeWorker =
    workers.find((w) => w.name === selectedWorkerName) ?? workers[0]
  const workerPermissions = swarm.pendingPermissions.filter(
    (p) => p.workerName === activeWorker.name
  )
  const statusMeta = workerEffectiveStatus(activeWorker, workerPermissions.length)

  const canCancel =
    activeWorker.status === "working" ||
    activeWorker.status === "starting" ||
    activeWorker.status === "waiting_permission"
  const canClose = activeWorker.status !== "closed"
  const canceling = busyActions.has(`cancel:${swarm.id}:${activeWorker.name}`)
  const closing = busyActions.has(`close:${swarm.id}:${activeWorker.name}`)
  const openingLogin = busyActions.has(`login:${activeWorker.provider}`)
  const providerName = providerDisplayName(activeWorker.provider, customLabels)

  const facts: string[] = [
    activeWorker.workspaceMode === "worktree"
      ? `独立副本 · ${activeWorker.worktreeBranch ?? "未建分支"}`
      : "共享项目目录",
    activeWorker.writeAllowed ? "可以修改文件" : "只读",
    permissionPolicyDisplayName(activeWorker.permissionPolicy)
  ]
  if (activeWorker.challengeRound > 0) {
    facts.push(`质疑第 ${activeWorker.challengeRound}/${swarm.maxChallengeRounds} 轮`)
  }
  if (activeWorker.usage) {
    facts.push(
      activeWorker.usage.contextSize
        ? `上下文 ${formatCompactTokens(activeWorker.usage.usedTokens)} / ${formatCompactTokens(activeWorker.usage.contextSize)}`
        : `上下文 ${formatCompactTokens(activeWorker.usage.usedTokens)}`
    )
  }
  if (activeWorker.contextMode === "minimal") {
    facts.push("独立核验")
  } else if (activeWorker.contextMode === "fork" && activeWorker.forked != null) {
    const source = activeWorker.forkedFrom?.trim() || "主会话"
    facts.push(activeWorker.forked ? `延续自 ${source}` : `交接自 ${source}`)
  }

  const contextNote = activeWorker.contextNote
    ? stripSemanticTags(activeWorker.contextNote)
    : ""
  const evidenceRefs = Array.from(
    new Set(
      [
        ...(activeWorker.evidenceRefs ?? []).map((ref) => ref.trim()).filter(Boolean),
        ...(activeWorker.contextSeqs ?? []).map((seq) => `#${seq}`)
      ]
    )
  )
  const hasHandoffContext = contextNote.length > 0 || evidenceRefs.length > 0

  const visibleEntries = activeWorker.entries.filter(isVisibleWorkerEntry)

  return (
    <div className="flex min-h-0 flex-1 flex-col overflow-hidden">
      {/* 这位助手是谁、在用什么、能做什么 */}
      <div className="flex flex-wrap items-start gap-3 border-b px-5 py-3">
        <WorkerAvatar name={activeWorker.name} />
        <div className="min-w-0 flex-1">
          <div className="flex flex-wrap items-center gap-2">
            <span className="text-sm font-medium">{activeWorker.name}</span>
            <Badge variant={statusMeta.badgeVariant} className="font-sans text-[11px]">
              {workerPermissions.length > 0
                ? `等你批准 ${workerPermissions.length}`
                : statusMeta.label}
            </Badge>
          </div>
          <p className="mt-0.5 text-xs text-muted-foreground">
            {providerName}
            {activeWorker.role && ` · ${activeWorker.role}`}
          </p>
          <p className="mt-1 text-[11px] text-muted-foreground" title={activeWorker.cwd}>
            {facts.join(" · ")}
          </p>
        </div>

        <div className="flex flex-wrap items-center gap-1.5">
          {activeWorker.configOptions.map((opt) => {
            const configBusy = busyActions.has(
              `config:${swarm.id}:${activeWorker.name}:${opt.id}`
            )
            return (
              <Select
                key={opt.id}
                value={opt.currentValue}
                disabled={configBusy || activeWorker.status === "closed" ||
                  ((opt.id === "mode" || opt.category === "mode") && canCancel)}
                aria-label={`${activeWorker.name} ${opt.name}`}
                title={opt.name}
                onChange={(e) =>
                  onSetWorkerConfig(
                    swarm.id,
                    activeWorker.name,
                    opt.id,
                    e.target.value
                  )
                }
                options={opt.options.map((choice) => ({
                  value: choice.value,
                  label: choice.name
                }))}
                triggerClassName="w-auto min-w-[120px]"
                className="h-7 text-xs"
              />
            )
          })}
          {canCancel && (
            <Button
              type="button"
              variant="outline"
              size="sm"
              className="h-7 px-2.5 text-xs"
              disabled={canceling}
              onClick={() => onCancelWorker(swarm.id, activeWorker.name)}
            >
              {canceling ? (
                <Loader2 className="size-3.5 animate-spin" />
              ) : (
                <Ban className="size-3.5" />
              )}
              停止当前工作
            </Button>
          )}
          <Button
            type="button"
            variant="ghost"
            size="sm"
            className="h-7 px-2.5 text-xs text-muted-foreground"
            disabled={!canClose || closing}
            onClick={() => onCloseWorker(swarm.id, activeWorker.name)}
          >
            {closing ? (
              <Loader2 className="size-3.5 animate-spin" />
            ) : (
              <Power className="size-3.5" />
            )}
            让它退出
          </Button>
        </div>
      </div>

      <ScrollArea className="min-h-0 flex-1">
        <div className="mx-auto max-w-3xl space-y-3 px-5 py-4">
          {workerPermissions.map((perm) => (
            <PermissionRequestCard
              key={perm.id}
              request={perm}
              busy={busyActions.has(`perm:${perm.id}`)}
              onResolve={(optionId, cancelled) =>
                onResolvePermission(swarm.id, perm.id, optionId, cancelled)
              }
            />
          ))}

          {activeWorker.status === "auth_required" && (
            <div className="flex flex-wrap items-center justify-between gap-3 rounded-lg border border-warn/50 bg-warn/10 p-3 text-xs">
              <div className="flex items-start gap-2">
                <KeyRound className="mt-0.5 size-4 shrink-0 text-warn" />
                <div className="space-y-0.5">
                  <div className="font-medium text-foreground">需要登录</div>
                  <div className="text-muted-foreground">
                    {providerName} 还没有登录，请在终端完成登录后它会继续工作。
                  </div>
                </div>
              </div>
              <Button
                type="button"
                size="sm"
                className="h-7 text-xs"
                disabled={openingLogin}
                onClick={() => onOpenProviderLogin(activeWorker.provider)}
              >
                {openingLogin ? (
                  <Loader2 className="size-3.5 animate-spin" />
                ) : (
                  <Terminal className="size-3.5" />
                )}
                打开终端登录
              </Button>
            </div>
          )}

          {activeWorker.permissionCaveat && (
            <div className="flex items-start gap-2 text-[11px] text-muted-foreground">
              <ShieldAlert className="mt-0.5 size-3.5 shrink-0" />
              <span>{activeWorker.permissionCaveat}</span>
            </div>
          )}

          {hasHandoffContext && (
            <WorkerHandoffContextCard
              key={activeWorker.id}
              contextNote={contextNote}
              evidenceRefs={evidenceRefs}
            />
          )}

          {visibleEntries.length === 0 ? (
            <div className="py-10 text-center text-xs text-muted-foreground">
              {activeWorker.status === "working" ||
              activeWorker.status === "starting"
                ? "正在工作，过程会实时显示在这里…"
                : "暂无实时输出记录。"}
            </div>
          ) : (
            <div className="space-y-2">
              {visibleEntries.map((entry) => (
                <NormalizedEntryCard
                  key={`${entry.seq}-${entry.id}`}
                  entry={entry}
                  cwd={activeWorker.cwd}
                />
              ))}
            </div>
          )}
        </div>
      </ScrollArea>

      <div className="border-t px-5 py-3">
        <div className="mx-auto flex max-w-3xl items-center gap-2">
          <Input
            value={messageDraft}
            disabled={activeWorker.status === "closed" || sendingMessage}
            onChange={(e) => onMessageDraftChange(e.target.value)}
            onKeyDown={(e) => {
              if (
                e.key === "Enter" &&
                !e.shiftKey &&
                !e.nativeEvent.isComposing
              ) {
                e.preventDefault()
                if (
                  messageDraft.trim() &&
                  !sendingMessage &&
                  activeWorker.status !== "closed"
                ) {
                  onSendMessage()
                }
              }
            }}
            placeholder={
              activeWorker.status === "closed"
                ? `${activeWorker.name} 已退出`
                : `给 ${activeWorker.name} 补充说明或调整方向…`
            }
            className="h-8 flex-1 bg-background text-xs"
          />
          <button
            type="button"
            disabled={activeWorker.status === "closed"}
            onClick={() => onChallengeModeChange(!challengeMode)}
            aria-pressed={challengeMode}
            className={cn(
              "inline-flex h-8 shrink-0 items-center gap-1 rounded-md border px-2 text-xs transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring/50 disabled:opacity-50",
              challengeMode
                ? "border-warn/50 bg-warn/15 text-warn"
                : "border-input bg-background text-muted-foreground hover:text-foreground"
            )}
            title="开启后，这条消息会要求它从反面重新审视自己的结论"
          >
            要求复核
          </button>
          <Button
            type="button"
            size="sm"
            className="h-8 px-3 text-xs"
            disabled={
              activeWorker.status === "closed" ||
              !messageDraft.trim() ||
              sendingMessage
            }
            onClick={onSendMessage}
          >
            {sendingMessage ? (
              <Loader2 className="size-3.5 animate-spin" />
            ) : (
              <Send className="size-3.5" />
            )}
            发送
          </Button>
        </div>
      </div>
    </div>
  )
}

function WorkerHandoffContextCard({
  contextNote,
  evidenceRefs
}: {
  contextNote: string
  evidenceRefs: readonly string[]
}) {
  return (
    <details
      className="group/handoff rounded-md border bg-muted/15 px-3 py-2 text-xs"
    >
      <summary className="flex cursor-pointer select-none list-none items-center gap-1.5 text-[11px] font-medium text-muted-foreground hover:text-foreground">
        <ChevronRight className="size-3 shrink-0 transition-transform group-open/handoff:rotate-90" />
        <span>交接背景</span>
        {evidenceRefs.length > 0 && (
          <span className="ml-auto tabular-nums text-muted-foreground/80">
            {evidenceRefs.length} 处参考
          </span>
        )}
      </summary>
      <div className="mt-1.5 space-y-1.5 pl-4">
        {contextNote && (
          <ExpandableText
            text={contextNote}
            limit={140}
            className="text-foreground/85"
          />
        )}
        {evidenceRefs.length > 0 && (
          <div className="flex flex-wrap items-center gap-1">
            {evidenceRefs.map((ref) => (
              <code
                key={ref}
                className="max-w-full truncate rounded border bg-background/80 px-1.5 py-0.5 font-mono text-[11px] text-muted-foreground"
                title={ref}
              >
                {ref}
              </code>
            ))}
          </div>
        )}
      </div>
    </details>
  )
}

function PermissionRequestCard({
  request,
  busy,
  onResolve
}: {
  request: PendingPermissionRequest
  busy: boolean
  onResolve: (optionId: string | null, cancelled: boolean) => void
}) {
  const formattedInput = useMemo(() => {
    if (request.rawInput === null || request.rawInput === undefined) return null
    try {
      return typeof request.rawInput === "string"
        ? request.rawInput
        : JSON.stringify(request.rawInput, null, 2)
    } catch {
      return String(request.rawInput)
    }
  }, [request.rawInput])

  return (
    <section className="space-y-2.5 rounded-lg border border-warn/50 bg-warn/10 p-3 text-xs">
      <div className="flex items-start gap-2">
        <ShieldAlert className="mt-0.5 size-4 shrink-0 text-warn" />
        <div className="min-w-0 flex-1">
          <div className="text-[11px] text-muted-foreground">等你批准</div>
          <div className="font-medium text-foreground">{request.title}</div>
        </div>
        <span className="text-[11px] tabular-nums text-muted-foreground">
          {formatClockTime(request.createdAt)}
        </span>
      </div>

      {formattedInput && (
        <details className="pl-6">
          <summary className="cursor-pointer select-none text-[11px] text-muted-foreground hover:text-foreground">
            查看具体内容
          </summary>
          <pre className="mt-1.5 max-h-36 overflow-auto rounded-md border bg-background p-2 font-mono text-[11px] whitespace-pre-wrap break-words">
            {formattedInput}
          </pre>
        </details>
      )}

      <div className="flex flex-wrap items-center gap-1.5 pl-6">
        {request.options.map((option) => (
          <Button
            key={option.optionId}
            type="button"
            size="sm"
            variant={permissionOptionButtonVariant(option.kind)}
            className="h-7 px-2.5 text-xs"
            disabled={busy}
            onClick={() => onResolve(option.optionId, false)}
          >
            {busy && <Loader2 className="size-3 animate-spin" />}
            {permissionOptionDisplayName(option)}
          </Button>
        ))}
        <Button
          type="button"
          size="sm"
          variant="ghost"
          className="h-7 px-2.5 text-xs"
          disabled={busy}
          onClick={() => onResolve(null, true)}
        >
          暂不处理
        </Button>
      </div>
    </section>
  )
}

const TOOL_STATUS_LABELS: Record<string, { label: string; className: string }> = {
  completed: { label: "完成", className: "text-connected" },
  running: { label: "进行中", className: "text-primary" },
  in_progress: { label: "进行中", className: "text-primary" },
  pending: { label: "等待中", className: "text-muted-foreground" },
  failed: { label: "未成功", className: "text-warn" }
}

function NormalizedEntryCard({
  entry,
  cwd
}: {
  entry: NormalizedEntry
  cwd: string
}) {
  if (!isVisibleWorkerEntry(entry)) return null

  switch (entry.kind) {
    case "thought":
      return (
        <details className="group/thought text-xs">
          <summary className="flex cursor-pointer select-none items-center gap-1.5 py-0.5 text-muted-foreground hover:text-foreground">
            <ChevronRight className="size-3 shrink-0 transition-transform group-open/thought:rotate-90" />
            <span className="truncate">{entry.title || "思考过程"}</span>
          </summary>
          <div className="ml-4 mt-1 border-l pl-3 text-xs leading-relaxed text-muted-foreground whitespace-pre-wrap">
            {entry.text || "—"}
          </div>
        </details>
      )

    case "message":
      return (
        <div className="rounded-lg border bg-card px-3.5 py-3 text-[13px] leading-relaxed">
          <AssistantMarkdown
            text={entry.text ?? ""}
            cwd={cwd}
            variant="activity"
          />
        </div>
      )

    case "tool_call": {
      const status = entry.toolStatus
        ? (TOOL_STATUS_LABELS[entry.toolStatus] ?? null)
        : null
      const title = entry.title || "执行操作"
      return (
        <details className="group/tool text-xs">
          <summary
            className={cn(
              "flex select-none items-center gap-1.5 py-0.5 text-muted-foreground",
              entry.text ? "cursor-pointer hover:text-foreground" : "cursor-default list-none"
            )}
          >
            <Wrench className="size-3 shrink-0" />
            <span className="truncate text-foreground/80">{title}</span>
            {status && (
              <span className={cn("ml-auto shrink-0 text-[11px]", status.className)}>
                {status.label}
              </span>
            )}
          </summary>
          {entry.text && (
            <pre className="ml-4 mt-1 max-h-48 overflow-auto rounded-md border bg-muted/20 p-2 font-mono text-[11px] whitespace-pre-wrap break-words">
              {entry.text}
            </pre>
          )}
        </details>
      )
    }

    case "diff":
      return (
        <div className="space-y-1.5 rounded-md border bg-card p-2.5 text-xs">
          <div className="flex items-center gap-1.5">
            <FileDiff className="size-3.5 shrink-0 text-primary" />
            <span className="truncate font-mono text-[12px] font-medium">
              {entry.diffPath || entry.title || "文件改动"}
            </span>
          </div>
          <div className="grid gap-1.5 font-mono text-[11px]">
            {entry.oldText !== null &&
              entry.oldText !== undefined &&
              entry.oldText.length > 0 && (
                <pre className="max-h-40 overflow-auto rounded border border-destructive/25 bg-destructive/5 p-2 text-destructive whitespace-pre-wrap break-words">
                  {entry.oldText}
                </pre>
              )}
            {entry.newText !== null &&
              entry.newText !== undefined &&
              entry.newText.length > 0 && (
                <pre className="max-h-40 overflow-auto rounded border border-connected/25 bg-connected/5 p-2 text-connected whitespace-pre-wrap break-words">
                  {entry.newText}
                </pre>
              )}
          </div>
        </div>
      )

    case "plan": {
      const items = parsePlanChecklist(entry.text)
      return (
        <div className="space-y-1.5 rounded-md border bg-muted/15 p-2.5 text-xs">
          <div className="flex items-center gap-1.5 font-medium">
            <ListChecks className="size-3.5 text-primary" />
            <span>{entry.title || "计划"}</span>
          </div>
          {items.length > 0 ? (
            <ul className="space-y-1">
              {items.map((item, idx) => (
                <li key={idx} className="flex items-start gap-2">
                  {item.state === "completed" ? (
                    <CheckCircle2 className="mt-0.5 size-3.5 shrink-0 text-connected" />
                  ) : item.state === "in_progress" ? (
                    <Loader2 className="mt-0.5 size-3.5 shrink-0 animate-spin text-primary" />
                  ) : (
                    <Clock className="mt-0.5 size-3.5 shrink-0 text-muted-foreground" />
                  )}
                  <span
                    className={cn(
                      item.state === "completed" &&
                        "text-muted-foreground line-through",
                      item.state === "in_progress" && "font-medium text-foreground"
                    )}
                  >
                    {item.text}
                  </span>
                </li>
              ))}
            </ul>
          ) : (
            <div className="text-muted-foreground whitespace-pre-wrap">
              {entry.text || "—"}
            </div>
          )}
        </div>
      )
    }

    case "status":
      return (
        <div className="flex items-center gap-2 py-0.5 text-[11px] text-muted-foreground">
          <span className="size-1.5 shrink-0 rounded-full bg-muted-foreground/50" />
          <span>{entry.title || entry.text || "状态更新"}</span>
          {entry.title && entry.text && <span>· {entry.text}</span>}
          <span className="ml-auto tabular-nums">
            {formatClockTime(entry.createdAt)}
          </span>
        </div>
      )

    default:
      return (
        <div className="rounded-md border bg-muted/15 p-2.5 text-xs">
          {entry.title && <div className="font-medium">{entry.title}</div>}
          {entry.text && (
            <div className="mt-1 whitespace-pre-wrap text-muted-foreground">
              {entry.text}
            </div>
          )}
        </div>
      )
  }
}


export interface PlanChecklistItem {
  text: string
  state: "completed" | "in_progress" | "pending"
  done: boolean
}

export function parsePlanChecklist(
  raw: string | null | undefined
): PlanChecklistItem[] {
  if (!raw || !raw.trim()) return []
  const trimmed = raw.trim()
  if (trimmed.startsWith("[")) {
    try {
      const parsed: unknown = JSON.parse(trimmed)
      if (Array.isArray(parsed)) {
        return parsed
          .map((item): PlanChecklistItem | null => {
            if (typeof item === "string") {
              return { text: item, state: "pending", done: false }
            }
            if (item && typeof item === "object") {
              const rec = item as Record<string, unknown>
              const text = String(
                rec.content ?? rec.title ?? rec.text ?? ""
              ).trim()
              if (!text) return null
              const status = String(rec.status ?? "").toLowerCase()
              const state: PlanChecklistItem["state"] =
                rec.done === true ||
                status === "completed" ||
                status === "done"
                  ? "completed"
                  : status === "in_progress" || status === "running"
                    ? "in_progress"
                    : "pending"
              return { text, state, done: state === "completed" }
            }
            return null
          })
          .filter((x): x is PlanChecklistItem => x !== null)
      }
    } catch {
      // Fall back to line parsing.
    }
  }
  return trimmed
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter(Boolean)
    .map((line): PlanChecklistItem => {
      const completed = /^(?:[-*]\s*)?\[(completed|done|x)\]\s*(.+)$/i.exec(
        line
      )
      if (completed) {
        return { text: completed[2].trim(), state: "completed", done: true }
      }
      const inProgress =
        /^(?:[-*]\s*)?\[(in_progress|running|active)\]\s*(.+)$/i.exec(line)
      if (inProgress) {
        return {
          text: inProgress[2].trim(),
          state: "in_progress",
          done: false
        }
      }
      const pending = /^(?:[-*]\s*)?\[(pending|todo|\s)\]\s*(.+)$/i.exec(line)
      if (pending) {
        return { text: pending[2].trim(), state: "pending", done: false }
      }
      return {
        text: line.replace(/^[-*]\s+/, ""),
        state: "pending",
        done: false
      }
    })
}

interface WorkspaceChangeGroup {
  name: string
  branch?: string | null
  shared: boolean
  files: CollabFileChange[]
  notices: string[]
}

function groupWorkspaceChanges(workers: readonly SwarmWorker[]): WorkspaceChangeGroup[] {
  const groups: WorkspaceChangeGroup[] = []
  const sharedFiles = new Map<string, CollabFileChange>()
  const sharedNotices = new Set<string>()
  for (const worker of [...workers].sort((a, b) => compareIsoTimeAsc(a.updatedAt, b.updatedAt))) {
    if (worker.workspaceMode === "worktree" || worker.worktreeBranch) {
      if (worker.changedFiles.length || worker.changeNotice) {
        groups.push({ name: worker.name, branch: worker.worktreeBranch, shared: false,
          files: worker.changedFiles, notices: worker.changeNotice ? [worker.changeNotice] : [] })
      }
    } else {
      for (const file of worker.changedFiles) sharedFiles.set(file.path, file)
      if (worker.changeNotice) sharedNotices.add(worker.changeNotice)
    }
  }
  if (sharedFiles.size || sharedNotices.size) {
    groups.unshift({ name: "项目目录", shared: true, files: [...sharedFiles.values()], notices: [...sharedNotices] })
  }
  return groups
}

function ChangesAndVerificationTabView({
  swarm,
  workers,
  groups,
  verifyCommand,
  verifyWorkerName,
  runningVerify,
  onVerifyCommandChange,
  onVerifyWorkerNameChange,
  onRunVerification
}: {
  swarm: SwarmSession
  workers: readonly SwarmWorker[]
  groups: WorkspaceChangeGroup[]
  verifyCommand: string
  verifyWorkerName: string
  runningVerify: boolean
  onVerifyCommandChange: (cmd: string) => void
  onVerifyWorkerNameChange: (workerName: string) => void
  onRunVerification: () => void
}) {
  const targetOptions = useMemo(() => {
    const opts = [{ value: "", label: "在项目目录运行" }]
    for (const w of workers) {
      if (w.workspaceMode === "worktree" || w.worktreeBranch) {
        opts.push({
          value: w.name,
          label: `在 ${w.name} 的副本运行`
        })
      }
    }
    return opts
  }, [workers])
  const totalFiles = groups.reduce((acc, group) => acc + group.files.length, 0)

  return (
    <ScrollArea className="min-h-0 flex-1">
      <div className="mx-auto max-w-3xl space-y-6 px-5 py-4">
        <section className="space-y-2.5">
          <SectionHeading
            title="改动的文件"
            meta={totalFiles > 0 ? `${totalFiles} 个` : undefined}
          />

          {groups.length === 0 ? (
            <p className="py-4 text-center text-xs text-muted-foreground">
              助手还没有改动任何文件。
            </p>
          ) : (
            <div className="space-y-3">
              {groups.map((group) => (
                <div key={group.name} className="space-y-1.5">
                  {(groups.length > 1 || !group.shared) && (
                    <div className="flex flex-wrap items-center gap-2 text-[11px] text-muted-foreground">
                      <span className="font-medium text-foreground/80">
                        {group.shared ? group.name : `${group.name} 的副本`}
                      </span>
                      {group.branch && (
                        <span className="inline-flex items-center gap-1 font-mono">
                          <GitBranch className="size-3" />
                          {group.branch}
                        </span>
                      )}
                    </div>
                  )}
                  {group.notices.map((notice) => (
                    <p key={notice} className="text-xs text-muted-foreground">{notice}</p>
                  ))}
                  <div className="overflow-hidden rounded-lg border bg-card">
                    {group.files.map((change) => (
                      <FileChangeRow key={change.path} change={change} shared={group.shared} />
                    ))}
                  </div>
                </div>
              ))}
            </div>
          )}
        </section>

        <section className="space-y-2.5">
          <SectionHeading
            title="运行检查"
            meta="用测试或构建命令确认改动没问题"
          />
          <div className="flex flex-wrap items-center gap-2">
            <Input
              value={verifyCommand}
              onChange={(e) => onVerifyCommandChange(e.target.value)}
              onKeyDown={(e) => {
                if (
                  e.key === "Enter" &&
                  !e.nativeEvent.isComposing &&
                  verifyCommand.trim() &&
                  !runningVerify
                ) {
                  e.preventDefault()
                  onRunVerification()
                }
              }}
              placeholder="例如 pnpm test"
              className="h-8 min-w-[220px] flex-1 font-mono text-xs"
              aria-label="检查命令"
            />
            {targetOptions.length > 1 && (
              <Select
                value={verifyWorkerName}
                onChange={(e) => onVerifyWorkerNameChange(e.target.value)}
                options={targetOptions}
                triggerClassName="w-auto min-w-[160px]"
                className="h-8 text-xs"
                aria-label="在哪里运行"
              />
            )}
            <Button
              type="button"
              size="sm"
              className="h-8 px-3 text-xs"
              disabled={!verifyCommand.trim() || runningVerify}
              onClick={onRunVerification}
            >
              {runningVerify ? (
                <Loader2 className="size-3.5 animate-spin" />
              ) : (
                <Play className="size-3.5" />
              )}
              运行
            </Button>
          </div>

          {swarm.verifications.length > 0 && (
            <div className="overflow-hidden rounded-lg border bg-card">
              {swarm.verifications.map((record) => {
                const passed = record.exitCode === 0
                return (
                  <details key={record.id} className="group/verify border-b last:border-b-0">
                    <summary className="flex cursor-pointer select-none items-center gap-2 px-3 py-2 text-xs hover:bg-accent/40">
                      {passed ? (
                        <CheckCircle2 className="size-3.5 shrink-0 text-connected" />
                      ) : (
                        <XCircle className="size-3.5 shrink-0 text-destructive" />
                      )}
                      <code className="min-w-0 truncate font-mono text-[12px]" title={record.command}>
                        {record.command}
                      </code>
                      <span
                        className={cn(
                          "shrink-0 text-[11px]",
                          passed ? "text-connected" : "text-destructive"
                        )}
                      >
                        {passed ? "通过" : `未通过（exit ${record.exitCode}）`}
                      </span>
                      <span
                        className="ml-auto shrink-0 text-[11px] tabular-nums text-muted-foreground"
                        title={`${formatTime(record.startedAt)} · ${record.cwd}`}
                      >
                        {formatClockTime(record.endedAt)}
                      </span>
                      <ChevronRight className="size-3 shrink-0 text-muted-foreground transition-transform group-open/verify:rotate-90" />
                    </summary>
                    <div className="space-y-2 border-t bg-muted/10 px-3 py-2.5">
                      {record.stdoutPreview && (
                        <pre className="max-h-48 overflow-auto rounded border bg-background p-2 font-mono text-[11px] whitespace-pre-wrap break-words">
                          {record.stdoutPreview}
                        </pre>
                      )}
                      {record.stderrPreview && (
                        <pre className="max-h-48 overflow-auto rounded border border-destructive/30 bg-destructive/5 p-2 font-mono text-[11px] text-destructive whitespace-pre-wrap break-words">
                          {record.stderrPreview}
                        </pre>
                      )}
                      {!record.stdoutPreview && !record.stderrPreview && (
                        <p className="text-[11px] text-muted-foreground">没有输出。</p>
                      )}
                      <div className="flex flex-wrap gap-1">
                        <FilePathButton path={record.stdoutPath} label="完整输出" />
                        <FilePathButton path={record.stderrPath} label="错误日志" />
                      </div>
                    </div>
                  </details>
                )
              })}
            </div>
          )}
        </section>
      </div>
    </ScrollArea>
  )
}

function SectionHeading({ title, meta }: { title: string; meta?: string }) {
  return (
    <div className="flex items-baseline justify-between gap-3">
      <h4 className="text-xs font-semibold">{title}</h4>
      {meta && <span className="text-[11px] text-muted-foreground">{meta}</span>}
    </div>
  )
}

function FileChangeRow({ change, shared = false }: { change: CollabFileChange; shared?: boolean }) {
  const outOfScope = !shared && change.allowed === false
  const headerRow = (
    <div
      className={cn(
        "flex items-center gap-2 px-3 py-1.5 text-xs",
        outOfScope && "bg-destructive/5"
      )}
    >
      <ChangeIcon change={change} />
      <span className="min-w-0 break-all font-mono text-[12px]">{change.path}</span>
      {outOfScope && (
        <Badge variant="destructive" className="ml-auto shrink-0 font-sans text-[11px]">
          超出允许范围
        </Badge>
      )}
    </div>
  )

  if (!change.diffPreview) {
    return <div className="border-b last:border-b-0">{headerRow}</div>
  }

  return (
    <details className="border-b last:border-b-0">
      <summary className="cursor-pointer list-none hover:bg-accent/40">{headerRow}</summary>
      <pre className="max-h-64 overflow-auto border-t bg-muted/10 p-2 font-mono text-[11px] leading-relaxed">
        {change.diffPreview.split(/\r?\n/).map((line, i) => (
          <div
            key={i}
            className={cn(
              "whitespace-pre-wrap break-words",
              line.startsWith("+") && !line.startsWith("+++")
                ? "text-connected"
                : line.startsWith("-") && !line.startsWith("---")
                  ? "text-destructive"
                  : line.startsWith("@@")
                    ? "text-primary"
                    : "text-foreground/80"
            )}
          >
            {line}
          </div>
        ))}
      </pre>
    </details>
  )
}

function ChangeIcon({ change }: { change: CollabFileChange }) {
  const cls = "size-3.5 shrink-0"
  switch (change.changeType) {
    case "added":
      return <FilePlus className={cn(cls, "text-connected")} aria-label="新增" />
    case "deleted":
      return <FileX className={cn(cls, "text-destructive")} aria-label="删除" />
    default:
      return <FileEdit className={cn(cls, "text-muted-foreground")} aria-label="修改" />
  }
}

function FilePathButton({ path, label }: { path: string; label: string }) {
  return (
    <Button
      type="button"
      variant="ghost"
      size="sm"
      className="h-6 px-2 text-[11px]"
      onClick={() =>
        openPath(path).catch((e) => {
          console.error("[collab] openPath failed:", e)
        })
      }
      title={path}
    >
      <ExternalLink className="size-3" />
      {label}
    </Button>
  )
}


function LegacyV1FlowReadOnlyView({ flow }: { flow: CollabFlow }) {
  const statusMeta = LEGACY_STATUS_LABELS[flow.status] ?? {
    label: flow.status,
    variant: "outline" as BadgeVariant
  }

  return (
    <div className="space-y-4 p-4">
      <section className="space-y-2 rounded-lg border bg-card p-4">
        <div className="flex flex-wrap items-center gap-2">
          <Badge variant="secondary" className="font-sans text-[11px]">
            历史 V1 只读
          </Badge>
          <code className="font-mono text-xs text-muted-foreground">
            {flow.id}
          </code>
          <Button
            type="button"
            variant="ghost"
            size="icon"
            className="size-6"
            onClick={() => copyText(flow.id, "流程 ID")}
            aria-label="复制流程 ID"
          >
            <Copy className="size-3.5" />
          </Button>
          <Badge variant={statusMeta.variant} className="font-sans">
            {statusMeta.label}
          </Badge>
        </div>
        <div className="grid gap-2 text-xs text-muted-foreground md:grid-cols-2">
          <div className="flex items-center gap-1.5">
            <Folder className="size-3.5 shrink-0" />
            <span className="break-all font-mono">{flow.cwd}</span>
          </div>
          {flow.claudeSessionId && (
            <div className="flex items-center gap-1.5">
              <Terminal className="size-3.5 shrink-0" />
              <span className="font-mono">
                Claude {shortId(flow.claudeSessionId)}
              </span>
            </div>
          )}
          <div>创建：{formatTime(flow.createdAt)}</div>
          <div>更新：{formatTime(flow.updatedAt)}</div>
        </div>
        {flow.userPrompt && (
          <div className="rounded-md border bg-muted/20 p-3 text-xs whitespace-pre-wrap">
            {flow.userPrompt}
          </div>
        )}
      </section>

      {flow.steps.length === 0 ? (
        <div className="rounded-lg border bg-muted/20 p-6 text-center text-xs text-muted-foreground">
          此历史流程无步骤记录。
        </div>
      ) : (
        <div className="space-y-3">
          {flow.steps.map((step) => (
            <LegacyV1StepReadOnlyCard key={step.id} step={step} />
          ))}
        </div>
      )}
    </div>
  )
}

function LegacyV1StepReadOnlyCard({ step }: { step: CollabStep }) {
  const statusMeta = LEGACY_STATUS_LABELS[step.status] ?? {
    label: step.status,
    variant: "outline" as BadgeVariant
  }

  return (
    <section className="space-y-2.5 rounded-lg border bg-card p-3.5 text-xs">
      <div className="flex flex-wrap items-center gap-2">
        <Badge variant="outline" className="font-sans">
          步骤 {step.index}
        </Badge>
        <Badge variant="secondary" className="font-mono">
          {step.provider}
        </Badge>
        <Badge variant={statusMeta.variant} className="font-sans">
          {statusMeta.label}
        </Badge>
        <Badge variant={step.writeAllowed ? "warn" : "outline"} className="font-sans">
          {step.writeAllowed ? "允许写入" : "只读"}
        </Badge>
        <span className="ml-auto font-mono text-[11px] text-muted-foreground">
          {shortId(step.id)}
        </span>
      </div>

      {step.responsibilityScope && (
        <div className="rounded-md border bg-muted/20 p-2 text-muted-foreground whitespace-pre-wrap">
          {step.responsibilityScope}
        </div>
      )}

      {step.changedFiles.length > 0 && (
        <div className="space-y-1">
          <div className="text-[11px] text-muted-foreground">
            文件变更（{step.changedFiles.length}）
          </div>
          {step.changedFiles.map((change) => (
            <FileChangeRow
              key={`${change.changeType}-${change.path}`}
              change={change}
            />
          ))}
        </div>
      )}

      {step.validationResults.length > 0 && (
        <div className="space-y-1">
          <div className="text-[11px] text-muted-foreground">
            验证记录（{step.validationResults.length}）
          </div>
          {step.validationResults.map((record) => (
            <div
              key={record.id}
              className="flex flex-wrap items-center gap-2 rounded border bg-muted/15 px-2 py-1.5"
            >
              <Check className="size-3.5 text-muted-foreground" />
              <code className="break-all font-mono text-[11px]">
                {record.command}
              </code>
              <Badge
                variant={record.exitCode === 0 ? "success" : "destructive"}
                className="ml-auto font-mono text-[11px]"
              >
                exit {record.exitCode}
              </Badge>
            </div>
          ))}
        </div>
      )}
    </section>
  )
}

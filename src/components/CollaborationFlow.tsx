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
  FileCheck,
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
  Sparkles,
  Terminal,
  Trash2,
  Users,
  Wrench,
  X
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
  toCollabRuntimeSettings,
  type CollabSettings,
  type CollabWorkspaceMode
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
  antigravity: "Antigravity ACP",
  codex: "Codex",
  claude: "Claude",
  opencode: "OpenCode"
}

const PROTOCOL_LABELS: Record<string, string> = {
  acp: "ACP",
  native_codex: "Codex CLI",
  native_claude: "Claude CLI",
  native_opencode: "OpenCode CLI"
}

const PERMISSION_POLICY_LABELS: Record<string, string> = {
  ask_user: "人工审批",
  auto_allow: "工作区自动放行",
  read_only: "只读拦截"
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
    label: "待审批",
    badgeVariant: "warn",
    dotClass: "bg-warn animate-pulse"
  },
  auth_required: {
    label: "需登录",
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
    label: "已关闭",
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

/**
 * Extract canonical uppercase semantic board tags (`[DECISION]`, `[STATUS]`,
 * `[RESULT]`, `[DONE]`, `[CHALLENGE]`, `[QUESTION]`), merged with backend tags.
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
  const cleaned = stripMarkdownCodeSpans(text)
  const regex = /\[([a-zA-Z]+)\]/g
  let match: RegExpExecArray | null
  while ((match = regex.exec(cleaned)) !== null) {
    add(match[1])
  }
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

function protocolDisplayName(protocol: string): string {
  return PROTOCOL_LABELS[protocol] ?? protocol.toUpperCase()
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

function semanticTagVariant(tag: string): BadgeVariant {
  switch (tag) {
    case "DECISION":
      return "primary"
    case "RESULT":
    case "DONE":
      return "success"
    case "CHALLENGE":
    case "QUESTION":
      return "warn"
    default:
      return "secondary"
  }
}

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

function formatShortTime(value: string | null | undefined): string {
  if (!value) return "—"
  const date = new Date(value)
  if (Number.isNaN(date.getTime())) return value
  return date.toLocaleTimeString([], {
    hour: "2-digit",
    minute: "2-digit",
    second: "2-digit"
  })
}

function formatCompactTokens(tokens: number): string {
  if (tokens >= 1_000_000) return `${(tokens / 1_000_000).toFixed(1)}M`
  if (tokens >= 1_000) return `${(tokens / 1_000).toFixed(1)}k`
  return String(tokens)
}

function shortId(id: string): string {
  return id.length > 8 ? id.slice(0, 8) : id
}

function copyText(text: string, label: string) {
  if (typeof navigator === "undefined" || !navigator.clipboard) return
  navigator.clipboard
    .writeText(text)
    .then(() => toast.success(`${label}已复制`))
    .catch((e) => {
      console.error("[collab] clipboard copy failed:", e)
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

function defaultAddWorkerDraft(cfg: CollabSettings): AddWorkerDraft {
  const options = buildAvailableWorkerProviders(cfg)
  const provider =
    options.find((o) => o.value === cfg.defaultProvider)?.value ??
    options[0]?.value ??
    "antigravity"
  return {
    name: "",
    provider,
    role: "架构与代码评审",
    workspaceMode: cfg.defaultWorkspaceMode,
    writeAllowed: cfg.allowWrites,
    allowedPathsText: cfg.defaultAllowedPaths.join(", "),
    brief: ""
  }
}

export function CollaborationFlow({
  open,
  onOpenChange,
  cwd,
  currentSessionId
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
  const [addWorkerDraft, setAddWorkerDraft] = useState<AddWorkerDraft>(() =>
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

  const providerOptions = useMemo(() => {
    void open
    return buildAvailableWorkerProviders(loadCollabSettings())
  }, [open])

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
    setAddWorkerDraft(defaultAddWorkerDraft(loadCollabSettings()))
    void reload()
  }, [open, reload])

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
      const cfg = loadCollabSettings()
      const created = await collabCreateSwarm({
        cwd,
        title,
        goal,
        claudeSessionId: currentSessionId ?? null,
        maxWorkers: cfg.maxWorkers,
        maxChallengeRounds: cfg.maxChallengeRounds,
        settings: toCollabRuntimeSettings(cfg)
      })
      upsertSwarmState(created)
      setSelectedLegacyFlowId(null)
      setSelectedSwarmId(created.id)
      setActiveTab("board")
      setNewSwarmDraft({ title: "", goal: "" })
      setShowNewSwarmForm(false)
      toast.success("蜂群已创建")
    } catch (e) {
      console.error("[collab] collabCreateSwarm failed:", e)
    } finally {
      setCreatingSwarm(false)
    }
  }, [cwd, currentSessionId, newSwarmDraft, upsertSwarmState])

  const handleDeleteSwarm = useCallback(
    async (swarmId: string, discard: boolean) => {
      const key = `delete:${swarmId}`
      markBusy(key, true)
      try {
        const retained = await collabDeleteSwarm(swarmId, discard)
        setSwarms((prev) => prev.filter((s) => s.id !== swarmId))
        setSelectedSwarmId((cur) => (cur === swarmId ? null : cur))
        toast.success("蜂群已删除", retained?.length ? {
          description: `已保留工作树：${retained.join("、")}`,
        } : undefined)
      } catch (e) {
        console.error("[collab] collabDeleteSwarm failed:", e)
        toast.error("删除蜂群失败，请检查工作树后重试")
      } finally {
        markBusy(key, false)
      }
    },
    [markBusy]
  )

  const handleAddWorker = useCallback(async () => {
    if (!selectedSwarm) return
    const name = addWorkerDraft.name.trim()
    const role = addWorkerDraft.role.trim()
    const brief = addWorkerDraft.brief.trim()
    if (!name || !brief) return
    setAddingWorker(true)
    try {
      const cfg = loadCollabSettings()
      const allowedPaths = addWorkerDraft.writeAllowed
        ? addWorkerDraft.allowedPathsText
            .split(/[\r\n,]+/)
            .map((p) => p.trim())
            .filter(Boolean)
        : []
      const updated = await collabAddWorker({
        swarmId: selectedSwarm.id,
        name,
        role: role || "协作分析",
        provider: addWorkerDraft.provider,
        brief,
        workspaceMode: addWorkerDraft.workspaceMode,
        writeAllowed: addWorkerDraft.writeAllowed,
        allowedPaths,
        permissionPolicy: cfg.defaultPermissionPolicy
      }, toCollabRuntimeSettings(cfg))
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
      toast.success("Agent 已加入蜂群")
    } catch (e) {
      console.error("[collab] collabAddWorker failed:", e)
    } finally {
      setAddingWorker(false)
    }
  }, [addWorkerDraft, selectedSwarm, upsertSwarmState])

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
      })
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
      console.error("[collab] collabPostBoard failed:", e)
    } finally {
      setPostingBoard(false)
    }
  }, [boardDraft, cwd, selectedSwarm])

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
      })
      upsertSwarmState(updated)
      setWorkerMessageDraft("")
      setWorkerChallengeMode(false)
    } catch (e) {
      console.error("[collab] collabSendWorker failed:", e)
    } finally {
      setSendingWorkerMessage(false)
    }
  }, [
    selectedSwarm,
    selectedWorkerName,
    upsertSwarmState,
    workerChallengeMode,
    workerMessageDraft
  ])

  const handleCancelWorker = useCallback(
    async (swarmId: string, workerName: string) => {
      const key = `cancel:${swarmId}:${workerName}`
      markBusy(key, true)
      try {
        const updated = await collabCancelWorker(swarmId, workerName)
        upsertSwarmState(updated)
      } catch (e) {
        console.error("[collab] collabCancelWorker failed:", e)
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
        console.error("[collab] collabCloseWorker failed:", e)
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
          value
        )
        upsertSwarmState(updated)
      } catch (e) {
        console.error("[collab] collabSetWorkerConfig failed:", e)
      } finally {
        markBusy(key, false)
      }
    },
    [markBusy, upsertSwarmState]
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
        console.error("[collab] collabResolvePermission failed:", e)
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
        toast.success("已打开终端登录窗口")
      } catch (e) {
        console.error("[collab] collabOpenProviderLogin failed:", e)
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
      toast.success("验证命令执行完成")
    } catch (e) {
      console.error("[collab] collabVerifySwarm failed:", e)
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
            title={`删除蜂群「${deleteTarget?.title ?? ""}」？`}
            description={<>
              <p>将关闭此蜂群的 Agent 并删除讨论记录。</p>
              {deleteTarget?.workers.some((worker) => worker.worktreeBranch) && (
                <label className="mt-3 flex items-start gap-2">
                  <input type="checkbox" className="mt-1" checked={discardWorktrees}
                    onChange={(e) => setDiscardWorktrees(e.target.checked)} />
                  同时丢弃工作树内未提交的文件和未合并的分支
                </label>
              )}
            </>}
            confirmText={discardWorktrees ? "删除蜂群并丢弃改动" : "删除蜂群"}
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

  return (
    <div className="flex h-full min-h-0 flex-col bg-background">
      {/* Header */}
      <div className="flex items-center justify-between gap-3 border-b px-4 py-2.5">
        <div className="flex min-w-0 items-center gap-2">
          <Bot className="size-4 shrink-0 text-muted-foreground" />
          {headerTitle ?? <h2 className="text-sm font-medium">蜂群协同</h2>}
          <Badge variant="outline" className="font-sans text-[12px]">
            {loading ? "加载中" : `${swarms.length} 个蜂群`}
          </Badge>
          {cwd && (
            <span
              className="hidden truncate font-mono text-xs text-muted-foreground sm:inline"
              title={cwd}
            >
              {cwd}
            </span>
          )}
        </div>
        <div className="flex shrink-0 items-center gap-2">
          <span className="hidden text-[12px] text-muted-foreground md:inline">
            后台持久运行，关闭面板不会中断 Agent
          </span>
          <Button
            variant="ghost"
            size="icon"
            className="size-7"
            onClick={onRefresh}
            disabled={loading}
            aria-label="刷新"
            title="刷新蜂群状态"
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

      {/* Top Triage Bar (Zero-Shift fixed row) */}
      {cwd && (
        <div className="flex flex-wrap items-center gap-2 border-b bg-muted/20 px-4 py-2 text-xs">
          <button
            type="button"
            disabled={!triage.firstNeedsYouTarget}
            onClick={() =>
              triage.firstNeedsYouTarget &&
              onJumpToTarget(triage.firstNeedsYouTarget)
            }
            className={cn(
              "inline-flex items-center gap-1.5 rounded-full border px-2.5 py-0.5 transition-colors tabular-nums",
              triage.needsYou > 0
                ? "border-warn/60 bg-warn/15 font-medium text-warn ring-1 ring-warn/40 hover:bg-warn/20 cursor-pointer"
                : "border-border bg-background text-muted-foreground cursor-default"
            )}
          >
            <ShieldAlert className="size-3.5" />
            <span>待处理 (Needs You)</span>
            <span className="font-mono">{triage.needsYou}</span>
          </button>

          <button
            type="button"
            disabled={!triage.firstWorkingTarget}
            onClick={() =>
              triage.firstWorkingTarget &&
              onJumpToTarget(triage.firstWorkingTarget)
            }
            className={cn(
              "inline-flex items-center gap-1.5 rounded-full border border-border bg-background px-2.5 py-0.5 text-muted-foreground tabular-nums transition-colors",
              triage.firstWorkingTarget &&
                "hover:text-foreground cursor-pointer"
            )}
          >
            <span
              className={cn(
                "size-1.5 rounded-full",
                triage.working > 0
                  ? "bg-primary animate-pulse"
                  : "bg-muted-foreground/40"
              )}
            />
            <span>运行中</span>
            <span className="font-mono">{triage.working}</span>
          </button>

          <span className="inline-flex items-center gap-1.5 rounded-full border border-border bg-background px-2.5 py-0.5 text-muted-foreground tabular-nums">
            <span className="size-1.5 rounded-full bg-muted-foreground/50" />
            <span>空闲</span>
            <span className="font-mono">{triage.idle}</span>
          </span>

          <span className="inline-flex items-center gap-1.5 rounded-full border border-border bg-background px-2.5 py-0.5 text-muted-foreground tabular-nums">
            <span className="size-1.5 rounded-full bg-connected" />
            <span>已完成</span>
            <span className="font-mono">{triage.done}</span>
          </span>

          <span className="ml-auto text-[11px] text-muted-foreground md:hidden">
            后台持久运行，关闭面板不会中断 Agent
          </span>
        </div>
      )}

      {/* Body */}
      {!cwd ? (
        <div className="grid flex-1 place-items-center px-6 text-center text-sm text-muted-foreground">
          请先选择项目，再查看蜂群协同。
        </div>
      ) : swarms.length === 0 && legacyFlows.length === 0 ? (
        <div className="flex flex-1 flex-col items-center justify-center gap-4 px-6 text-center">
          {loading ? (
            <div className="flex items-center gap-2 text-sm text-muted-foreground">
              <Loader2 className="size-4 animate-spin" />
              <span>正在加载蜂群协同…</span>
            </div>
          ) : (
            <>
              <div className="max-w-md space-y-1.5">
                <div className="text-sm font-medium">当前项目还没有蜂群会话</div>
                <p className="text-xs text-muted-foreground">
                  开启协同模式后可由 Claude 协调多 Agent 协作，也可直接新建蜂群手动拉起 Antigravity ACP、Codex 等 Agent 进行讨论与开发。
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
                <Button
                  size="sm"
                  onClick={() => onToggleNewSwarmForm(true)}
                >
                  <Plus />
                  新建蜂群
                </Button>
              )}
            </>
          )}
        </div>
      ) : (
        <div className="grid min-h-0 flex-1 grid-cols-[272px_1fr]">
          {/* Left Rail */}
          <div className="flex min-h-0 flex-col border-r bg-muted/10">
            <div className="flex items-center justify-between border-b px-2.5 py-2">
              <span className="text-xs font-medium text-muted-foreground">
                蜂群列表
              </span>
              <Button
                variant={showNewSwarmForm ? "secondary" : "outline"}
                size="sm"
                className="h-7 px-2 text-xs"
                onClick={() => onToggleNewSwarmForm(!showNewSwarmForm)}
              >
                <Plus className="size-3.5" />
                新建蜂群
              </Button>
            </div>

            {showNewSwarmForm && (
              <div className="border-b p-2">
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
              <div className="flex flex-col gap-1 p-2">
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
                  <details className="mt-3 rounded-md border bg-background/60">
                    <summary className="flex cursor-pointer select-none items-center gap-1.5 px-2.5 py-1.5 text-xs text-muted-foreground hover:text-foreground">
                      <ChevronRight className="size-3.5 shrink-0" />
                      <span>历史 V1 流程</span>
                      <Badge
                        variant="outline"
                        className="ml-auto font-mono text-[11px]"
                      >
                        {legacyFlows.length}
                      </Badge>
                    </summary>
                    <div className="flex flex-col gap-0.5 border-t p-1.5">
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
                          <div className="flex items-center gap-1.5">
                            <span className="truncate font-mono text-[11px]">
                              {shortId(flow.id)}
                            </span>
                            <span className="ml-auto text-[11px]">
                              {flow.steps.length} 步
                            </span>
                          </div>
                          <div className="mt-0.5 line-clamp-1">
                            {flow.userPrompt || "（无描述）"}
                          </div>
                        </button>
                      ))}
                    </div>
                  </details>
                )}
              </div>
            </ScrollArea>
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
                请在左侧选择一个蜂群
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
      <div className="text-xs font-medium">新建蜂群</div>
      <div className="space-y-1">
        <Label htmlFor="swarm-new-title" className="text-[11px] text-muted-foreground">
          标题
        </Label>
        <Input
          id="swarm-new-title"
          value={draft.title}
          onChange={(e) => onChange({ title: e.target.value })}
          placeholder="例如：架构评审与重构"
          className="h-8 text-xs"
        />
      </div>
      <div className="space-y-1">
        <Label htmlFor="swarm-new-goal" className="text-[11px] text-muted-foreground">
          目标
        </Label>
        <Textarea
          id="swarm-new-goal"
          value={draft.goal}
          onChange={(e) => onChange({ goal: e.target.value })}
          placeholder="说明多 Agent 需要协同完成的目标与边界"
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

  return (
    <div
      className={cn(
        "group relative rounded-md border transition-colors",
        active
          ? "border-border bg-accent text-accent-foreground"
          : "border-transparent hover:bg-accent/50"
      )}
    >
      <button
        type="button"
        onClick={onSelect}
        className="w-full px-2.5 py-2 text-left text-xs"
        title={swarm.goal}
      >
        <div className="flex items-center gap-1.5 pr-6">
          <span
            className={cn(
              "size-2 shrink-0 rounded-full",
              swarmTriage.needsYou > 0
                ? "bg-warn animate-pulse"
                : swarmTriage.working > 0
                  ? "bg-primary animate-pulse"
                  : "bg-muted-foreground/40"
            )}
          />
          <span className="truncate font-medium text-foreground">
            {swarm.title || shortId(swarm.id)}
          </span>
          {isCurrent && (
            <Badge variant="primary" className="ml-auto font-sans text-[11px]">
              当前
            </Badge>
          )}
        </div>
        <div className="mt-1 line-clamp-2 text-[11px] text-muted-foreground">
          {swarm.goal || "（无目标描述）"}
        </div>
        <div className="mt-1.5 flex flex-wrap items-center gap-1.5 text-[11px] text-muted-foreground tabular-nums">
          <span>{swarm.workers.length} Agent</span>
          <span>·</span>
          <span>{swarm.board.length} 消息</span>
          {swarmTriage.needsYou > 0 && (
            <Badge
              variant="warn"
              className="ml-auto font-sans text-[11px] ring-1 ring-warn/40"
            >
              待处理 {swarmTriage.needsYou}
            </Badge>
          )}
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
        aria-label={`删除蜂群 ${swarm.title}`}
        title="删除蜂群"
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

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      {/* Compact Swarm Header */}
      <div className="border-b px-4 py-3">
        <div className="flex flex-wrap items-start justify-between gap-2">
          <div className="min-w-0 flex-1 space-y-1">
            <div className="flex flex-wrap items-center gap-2">
              <h3 className="truncate text-sm font-semibold">{swarm.title}</h3>
              <Badge variant={swarmStatusMeta.variant} className="font-sans">
                {swarmStatusMeta.label}
              </Badge>
              <code className="font-mono text-[11px] text-muted-foreground">
                {shortId(swarm.id)}
              </code>
              <Button
                type="button"
                variant="ghost"
                size="icon"
                className="size-5"
                onClick={() => copyText(swarm.id, "蜂群 ID")}
                aria-label="复制蜂群 ID"
                title="复制蜂群 ID"
              >
                <Copy className="size-3" />
              </Button>
            </div>
            {swarm.goal && (
              <p className="line-clamp-2 text-xs text-muted-foreground">
                {swarm.goal}
              </p>
            )}
          </div>

          <div className="flex shrink-0 items-center gap-2">
            <span className="hidden text-[11px] text-muted-foreground tabular-nums lg:inline">
              并发上限 {swarm.maxWorkers} · 最多 {swarm.maxChallengeRounds} 轮质询
            </span>
            <Button
              type="button"
              variant={showAddWorkerForm ? "secondary" : "outline"}
              size="sm"
              className="h-7 px-2.5 text-xs"
              onClick={() => onToggleAddWorkerForm(!showAddWorkerForm)}
            >
              <Plus className="size-3.5" />
              添加 Agent
            </Button>
          </div>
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

      {/* 3 Main Tabs */}
      <Tabs
        value={activeTab}
        onValueChange={(v) => onTabChange(v as SwarmConsoleTab)}
        className="flex min-h-0 flex-1 flex-col gap-0"
      >
        <div className="flex items-center justify-between border-b px-4 py-1.5">
          <TabsList>
            <TabsTrigger value="board" className="text-xs">
              <MessageSquare className="size-3.5" />
              <span>讨论板</span>
              <span className="font-mono text-[11px] text-muted-foreground">
                {sortedBoard.length}
              </span>
            </TabsTrigger>
            <TabsTrigger value="workers" className="text-xs">
              <Users className="size-3.5" />
              <span>Agent 工作台</span>
              <span className="font-mono text-[11px] text-muted-foreground">
                {sortedWorkers.length}
              </span>
              {swarmTriage.needsYou > 0 && (
                <span className="size-1.5 rounded-full bg-warn" />
              )}
            </TabsTrigger>
            <TabsTrigger value="changes" className="text-xs">
              <FileDiff className="size-3.5" />
              <span>变更与验证</span>
              <span className="font-mono text-[11px] text-muted-foreground">
                {totalChangedFiles + swarm.verifications.length}
              </span>
            </TabsTrigger>
          </TabsList>
        </div>

        {/* Tab 1: Shared Board Timeline */}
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

        {/* Tab 2: Zero-Shift Worker Workbench */}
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
            onSelectWorker={onSelectWorker}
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

        {/* Tab 3: Changes, Diffs & Verification */}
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
            名称（用于 @提及）
          </Label>
          <Input
            id="worker-add-name"
            value={draft.name}
            onChange={(e) => onChange({ name: e.target.value })}
            placeholder="例如 architect / coder"
            className="h-8 font-mono text-xs"
          />
        </div>
        <div className="space-y-1">
          <Label htmlFor="worker-add-provider" className="text-[11px] text-muted-foreground">
            Provider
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
            角色
          </Label>
          <Input
            id="worker-add-role"
            value={draft.role}
            onChange={(e) => onChange({ role: e.target.value })}
            placeholder="例如 架构评审 / 代码实现"
            className="h-8 text-xs"
          />
        </div>
      </div>

      <div className="grid gap-2.5 sm:grid-cols-2">
        <div className="space-y-1">
          <Label htmlFor="worker-add-workspace" className="text-[11px] text-muted-foreground">
            工作区模式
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
              { value: "inherit", label: "共享工作区 (inherit)" },
              { value: "worktree", label: "独立 Git Worktree (worktree)" }
            ]}
            className="h-8 text-xs"
          />
        </div>

        <div className="flex items-center justify-between rounded-md border bg-background px-3 py-1.5">
          <div>
            <div className="text-xs font-medium">允许写入</div>
            <div className="text-[11px] text-muted-foreground">
              关闭则限制为只读分析与评审
            </div>
          </div>
          <Switch
            checked={draft.writeAllowed}
            onCheckedChange={(writeAllowed) => onChange({ writeAllowed })}
            aria-label="允许写入"
          />
        </div>
      </div>

      {draft.writeAllowed && (
        <div className="space-y-1">
          <Label htmlFor="worker-add-paths" className="text-[11px] text-muted-foreground">
            允许路径（逗号或换行分隔，留空则不限具体子目录）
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

      <div className="space-y-1">
        <Label htmlFor="worker-add-brief" className="text-[11px] text-muted-foreground">
          初始任务指令（Brief）
        </Label>
        <Textarea
          id="worker-add-brief"
          value={draft.brief}
          onChange={(e) => onChange({ brief: e.target.value })}
          placeholder="明确该 Agent 负责的范围、约束条件与完成标准…"
          className="min-h-16 text-xs"
        />
      </div>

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
            <Sparkles className="size-3.5" />
          )}
          添加并启动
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
  const workerNameSet = useMemo(
    () => new Set(workers.map((w) => w.name.toLowerCase())),
    [workers]
  )

  const insertToken = (token: string) => {
    const cur = draft.text
    const spacer = cur.length > 0 && !/\s$/.test(cur) ? " " : ""
    onDraftChange({ text: `${cur}${spacer}${token} ` })
  }

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <ScrollArea className="min-h-0 flex-1">
        <div className="space-y-3 p-4">
          {board.length === 0 ? (
            <div className="rounded-lg border bg-muted/20 p-6 text-center text-xs text-muted-foreground">
              讨论板暂无消息；可在下方直接向蜂群发消息，或等待协调者与 Agent 同步进展。
            </div>
          ) : (
            board.map((msg) => (
              <BoardMessageCard
                key={`${msg.seq}-${msg.id}`}
                message={msg}
                cwd={swarm.cwd}
                customLabels={customLabels}
                workerNameSet={workerNameSet}
                onReply={() => onDraftChange({ replyToSeq: msg.seq })}
                onJumpToWorker={onJumpToWorker}
              />
            ))
          )}
        </div>
      </ScrollArea>

      {/* Bottom Direct User Message Box */}
      <div className="space-y-2 border-t bg-muted/10 p-3">
        <div className="flex flex-wrap items-center gap-1.5">
          {draft.replyToSeq !== null && (
            <Badge variant="primary" className="gap-1 font-sans text-[11px]">
              <Reply className="size-3" />
              回复 #{draft.replyToSeq}
              <button
                type="button"
                onClick={() => onDraftChange({ replyToSeq: null })}
                aria-label="取消回复"
                className="ml-0.5 hover:opacity-75"
              >
                <X className="size-3" />
              </button>
            </Badge>
          )}

          <button
            type="button"
            onClick={() => insertToken("@all")}
            className="rounded-md border bg-background px-2 py-0.5 font-mono text-[11px] text-muted-foreground transition-colors hover:border-primary/40 hover:text-primary"
          >
            @all
          </button>
          {workers.map((w) => (
            <button
              key={w.id}
              type="button"
              onClick={() => insertToken(`@${w.name}`)}
              className="rounded-md border bg-background px-2 py-0.5 font-mono text-[11px] text-muted-foreground transition-colors hover:border-primary/40 hover:text-primary"
            >
              @{w.name}
            </button>
          ))}
          <span className="mx-0.5 text-border">|</span>
          {(["[DECISION]", "[CHALLENGE]", "[QUESTION]"] as const).map((tag) => (
            <button
              key={tag}
              type="button"
              onClick={() => insertToken(tag)}
              className="rounded-md border bg-background px-1.5 py-0.5 font-mono text-[11px] text-muted-foreground transition-colors hover:border-foreground/30 hover:text-foreground"
            >
              {tag}
            </button>
          ))}
        </div>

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
          placeholder="向讨论板发送消息，可使用 @name 提及指定 Agent（Ctrl+Enter 发送）…"
          className="min-h-16 bg-background text-xs"
        />

        <div className="flex flex-wrap items-center justify-between gap-2">
          <div className="flex items-center gap-2">
            <Switch
              id="board-wake-mentions"
              checked={draft.wakeMentions}
              onCheckedChange={(wakeMentions) =>
                onDraftChange({ wakeMentions })
              }
            />
            <Label
              htmlFor="board-wake-mentions"
              className="cursor-pointer text-xs text-muted-foreground"
            >
              唤醒被 @ 的 Agent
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
            发送到讨论板
          </Button>
        </div>
      </div>
    </div>
  )
}

function BoardMessageCard({
  message,
  cwd,
  customLabels,
  workerNameSet,
  onReply,
  onJumpToWorker
}: {
  message: BoardMessage
  cwd: string
  customLabels: ReadonlyMap<string, string>
  workerNameSet: ReadonlySet<string>
  onReply: () => void
  onJumpToWorker: (workerName: string) => void
}) {
  const tags = useMemo(
    () => parseBoardSemanticTags(message.text, message.tags),
    [message.text, message.tags]
  )
  const mentions = useMemo(
    () => parseBoardMentions(message.text, message.mentions),
    [message.text, message.mentions]
  )

  const authorLabel =
    message.author === "coordinator"
      ? "协调者"
      : message.author === "user"
        ? "用户"
        : message.author
  const authorVariant: BadgeVariant =
    message.author === "coordinator"
      ? "primary"
      : message.author === "user"
        ? "secondary"
        : "outline"

  return (
    <article className="space-y-2 rounded-lg border bg-card p-3">
      <header className="flex flex-wrap items-center gap-1.5 text-xs">
        <Badge variant="outline" className="font-mono text-[11px]">
          #{message.seq}
        </Badge>
        <Badge variant={authorVariant} className="font-sans text-[11px]">
          {authorLabel}
        </Badge>
        {message.authorProvider && (
          <Badge variant="secondary" className="font-sans text-[11px]">
            {providerDisplayName(message.authorProvider, customLabels)}
          </Badge>
        )}
        {tags.map((tag) => (
          <Badge
            key={tag}
            variant={semanticTagVariant(tag)}
            className="font-mono text-[11px]"
          >
            [{tag}]
          </Badge>
        ))}
        {message.replyToSeq !== null && message.replyToSeq !== undefined && (
          <span className="inline-flex items-center gap-1 text-[11px] text-muted-foreground">
            <Reply className="size-3" />
            回复 #{message.replyToSeq}
          </span>
        )}

        <div className="ml-auto flex items-center gap-1 text-[11px] text-muted-foreground">
          <span title={formatTime(message.createdAt)}>
            {formatShortTime(message.createdAt)}
          </span>
          <Button
            type="button"
            variant="ghost"
            size="icon"
            className="size-6"
            onClick={onReply}
            aria-label={`回复 #${message.seq}`}
            title={`回复 #${message.seq}`}
          >
            <Reply className="size-3" />
          </Button>
          <Button
            type="button"
            variant="ghost"
            size="icon"
            className="size-6"
            onClick={() => copyText(message.text, `消息 #${message.seq}`)}
            aria-label={`复制消息 #${message.seq}`}
            title="复制消息内容"
          >
            <Copy className="size-3" />
          </Button>
        </div>
      </header>

      {mentions.length > 0 && (
        <div className="flex flex-wrap items-center gap-1">
          {mentions.map((mention) => {
            const clickable = workerNameSet.has(mention)
            return clickable ? (
              <button
                key={mention}
                type="button"
                onClick={() => onJumpToWorker(mention)}
                className="rounded border border-primary/30 bg-primary/10 px-1.5 py-0.5 font-mono text-[11px] text-primary transition-colors hover:bg-primary/20"
              >
                @{mention}
              </button>
            ) : (
              <span
                key={mention}
                className="rounded border border-primary/30 bg-primary/10 px-1.5 py-0.5 font-mono text-[11px] text-primary"
              >
                @{mention}
              </span>
            )
          })}
        </div>
      )}

      <div className="text-xs leading-relaxed">
        <AssistantMarkdown text={message.text} cwd={cwd} variant="activity" />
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
  onSelectWorker,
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
  onSelectWorker: (workerName: string) => void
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
          此蜂群还没有 Agent；等待协调者添加，或手动添加一个 Agent 开始协作。
        </p>
        <Button type="button" size="sm" variant="outline" onClick={onOpenAddWorker}>
          <Plus className="size-3.5" />
          添加 Agent
        </Button>
      </div>
    )
  }

  const activeWorker =
    workers.find((w) => w.name === selectedWorkerName) ?? workers[0]
  const workerPermissions = swarm.pendingPermissions.filter(
    (p) => p.workerName === activeWorker.name
  )

  const canCancel =
    activeWorker.status === "working" ||
    activeWorker.status === "starting" ||
    activeWorker.status === "waiting_permission"
  const canClose = activeWorker.status !== "closed"
  const canceling = busyActions.has(`cancel:${swarm.id}:${activeWorker.name}`)
  const closing = busyActions.has(`close:${swarm.id}:${activeWorker.name}`)
  const openingLogin = busyActions.has(`login:${activeWorker.provider}`)

  return (
    <div className="flex min-h-0 flex-1 flex-col overflow-hidden">
      {/* Zero-Shift Horizontal Worker Tab Bar (strictly sorted by createdAt, id) */}
      <div
        className="flex items-center gap-1.5 overflow-x-auto border-b bg-muted/15 px-4 py-2"
        role="tablist"
        aria-label="蜂群 Agent 列表"
      >
        {workers.map((worker) => {
          const pendingCount = swarm.pendingPermissions.filter(
            (p) => p.workerName === worker.name
          ).length
          const statusMeta = workerEffectiveStatus(worker, pendingCount)
          const selected = worker.name === activeWorker.name
          return (
            <button
              key={worker.id}
              type="button"
              role="tab"
              aria-selected={selected}
              onClick={() => onSelectWorker(worker.name)}
              className={cn(
                "inline-flex shrink-0 items-center gap-1.5 rounded-md border px-2.5 py-1.5 text-xs transition-colors",
                selected
                  ? "border-primary/40 bg-background text-foreground shadow-xs"
                  : "border-transparent bg-transparent text-muted-foreground hover:bg-accent/60 hover:text-foreground"
              )}
            >
              <span
                className={cn("size-2 shrink-0 rounded-full", statusMeta.dotClass)}
              />
              <span className="font-mono font-medium">{worker.name}</span>
              <Badge variant="secondary" className="font-sans text-[11px]">
                {providerDisplayName(worker.provider, customLabels)}
              </Badge>
              <Badge
                variant={statusMeta.badgeVariant}
                className="font-sans text-[11px]"
              >
                {pendingCount > 0 ? `待审批 ${pendingCount}` : statusMeta.label}
              </Badge>
            </button>
          )
        })}
      </div>

      {/* Fixed-Slot Metadata Bar (Zero-Shift Grid) */}
      <div className="grid grid-cols-2 gap-x-4 gap-y-2 border-b bg-muted/10 px-4 py-2.5 text-xs sm:grid-cols-3 lg:grid-cols-6">
        <MetadataSlot
          label="Provider / 协议"
          value={`${providerDisplayName(activeWorker.provider, customLabels)} · ${protocolDisplayName(activeWorker.protocol)}`}
        />
        <MetadataSlot
          label="工作区"
          value={
            activeWorker.workspaceMode === "worktree"
              ? `Worktree: ${activeWorker.worktreeBranch ?? "detached"}`
              : "共享目录"
          }
          mono={activeWorker.workspaceMode === "worktree"}
        />
        <MetadataSlot
          label="质询轮次"
          value={`第 ${activeWorker.challengeRound} / ${swarm.maxChallengeRounds} 轮`}
          mono
        />
        <MetadataSlot
          label="Token 用量"
          value={
            activeWorker.usage
              ? activeWorker.usage.contextSize
                ? `${formatCompactTokens(activeWorker.usage.usedTokens)} / ${formatCompactTokens(activeWorker.usage.contextSize)}`
                : formatCompactTokens(activeWorker.usage.usedTokens)
              : "—"
          }
          mono
        />
        <MetadataSlot
          label="权限策略"
          value={`${permissionPolicyDisplayName(activeWorker.permissionPolicy)} · ${activeWorker.writeAllowed ? "可写" : "只读"}`}
        />
        <MetadataSlot label="角色" value={activeWorker.role || "—"} />
      </div>

      {/* Action & ACP Config Controls Bar */}
      <div className="flex flex-wrap items-center justify-between gap-2 border-b px-4 py-2">
        <div className="flex flex-wrap items-center gap-2">
          {activeWorker.configOptions.map((opt) => {
            const configBusy = busyActions.has(
              `config:${swarm.id}:${activeWorker.name}:${opt.id}`
            )
            return (
              <div key={opt.id} className="flex items-center gap-1.5">
                <Label className="text-[11px] text-muted-foreground">
                  {opt.name}
                </Label>
                <Select
                  value={opt.currentValue}
                  disabled={configBusy || activeWorker.status === "closed"}
                  aria-label={`${activeWorker.name} ${opt.name}`}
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
              </div>
            )
          })}
          {activeWorker.configOptions.length === 0 && (
            <span className="font-mono text-[11px] text-muted-foreground" title={activeWorker.cwd}>
              cwd: {activeWorker.cwd}
            </span>
          )}
        </div>

        <div className="flex items-center gap-1.5">
          <Button
            type="button"
            variant="outline"
            size="sm"
            className="h-7 px-2.5 text-xs"
            disabled={!canCancel || canceling}
            onClick={() => onCancelWorker(swarm.id, activeWorker.name)}
          >
            {canceling ? (
              <Loader2 className="size-3.5 animate-spin" />
            ) : (
              <Ban className="size-3.5" />
            )}
            取消本轮
          </Button>
          <Button
            type="button"
            variant="ghost"
            size="sm"
            className="h-7 px-2.5 text-xs"
            disabled={!canClose || closing}
            onClick={() => onCloseWorker(swarm.id, activeWorker.name)}
          >
            {closing ? (
              <Loader2 className="size-3.5 animate-spin" />
            ) : (
              <Power className="size-3.5" />
            )}
            关闭会话
          </Button>
        </div>
      </div>

      {/* Scrollable Needs You Cards + NormalizedEntry Live Stream */}
      <ScrollArea className="min-h-0 flex-1">
        <div className="space-y-3 p-4">
          {/* Inline Pending Permission Cards */}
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

          {/* Inline Auth Required Card */}
          {activeWorker.status === "auth_required" && (
            <div className="flex flex-wrap items-center justify-between gap-3 rounded-lg border border-warn/50 bg-warn/10 p-3 text-xs">
              <div className="flex items-start gap-2">
                <KeyRound className="mt-0.5 size-4 shrink-0 text-warn" />
                <div className="space-y-0.5">
                  <div className="font-medium text-warn">
                    需要登录授权（Needs You）
                  </div>
                  <div className="text-muted-foreground">
                    {providerDisplayName(activeWorker.provider, customLabels)} 尚未完成账号认证，请在终端完成登录后继续。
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

          {/* Subtle Muted Permission Caveat */}
          {activeWorker.permissionCaveat && (
            <div className="flex items-start gap-2 rounded-md border bg-muted/20 px-3 py-2 text-xs text-muted-foreground">
              <ShieldAlert className="mt-0.5 size-3.5 shrink-0" />
              <span>{activeWorker.permissionCaveat}</span>
            </div>
          )}

          {/* Live NormalizedEntry Stream */}
          {(() => {
            const visibleEntries = activeWorker.entries.filter(
              isVisibleWorkerEntry
            )
            return visibleEntries.length === 0 ? (
              <div className="rounded-lg border bg-muted/15 p-6 text-center text-xs text-muted-foreground">
                {activeWorker.status === "working" ||
                activeWorker.status === "starting"
                  ? "Agent 正在运行中，实时事件将在此显示…"
                  : "暂无实时输出记录。"}
              </div>
            ) : (
              <div className="space-y-2.5">
                {visibleEntries.map((entry) => (
                  <NormalizedEntryCard
                    key={`${entry.seq}-${entry.id}`}
                    entry={entry}
                    cwd={activeWorker.cwd}
                  />
                ))}
              </div>
            )
          })()}
        </div>
      </ScrollArea>

      {/* Bottom Follow-Up / Steer Input Box */}
      <div className="space-y-2 border-t bg-muted/10 p-3">
        <div className="flex items-center gap-2">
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
                ? "此 Agent 会话已关闭"
                : activeWorker.status === "working"
                  ? `向 ${activeWorker.name} 发送实时纠偏或补充指令…`
                  : `向 ${activeWorker.name} 发送后续指令…`
            }
            className="h-8 flex-1 bg-background text-xs"
          />
          <button
            type="button"
            disabled={activeWorker.status === "closed"}
            onClick={() => onChallengeModeChange(!challengeMode)}
            className={cn(
              "inline-flex h-8 shrink-0 items-center gap-1 rounded-md border px-2 text-xs transition-colors disabled:opacity-50",
              challengeMode
                ? "border-warn/50 bg-warn/15 text-warn"
                : "border-input bg-background text-muted-foreground hover:text-foreground"
            )}
            title="标记为对抗质询轮次"
          >
            <span>质询</span>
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

function MetadataSlot({
  label,
  value,
  mono = false
}: {
  label: string
  value: string
  mono?: boolean
}) {
  return (
    <div className="min-w-0">
      <div className="text-[11px] text-muted-foreground">{label}</div>
      <div
        className={cn("truncate text-xs font-medium", mono && "font-mono")}
        title={value}
      >
        {value || "—"}
      </div>
    </div>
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
      <div className="flex flex-wrap items-center gap-2">
        <Badge variant="warn" className="font-sans text-[11px]">
          待审批 (Needs You)
        </Badge>
        <span className="font-medium text-foreground">{request.title}</span>
        {request.kind && (
          <Badge variant="outline" className="font-mono text-[11px]">
            {request.kind}
          </Badge>
        )}
        <span className="ml-auto text-[11px] text-muted-foreground">
          {formatShortTime(request.createdAt)}
        </span>
      </div>

      {formattedInput && (
        <pre className="max-h-36 overflow-auto rounded-md border bg-background p-2 font-mono text-[11px] whitespace-pre-wrap break-words">
          {formattedInput}
        </pre>
      )}

      <div className="flex flex-wrap items-center gap-1.5">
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
          取消
        </Button>
      </div>
    </section>
  )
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
        <details className="rounded-md border bg-muted/20 text-xs">
          <summary className="cursor-pointer select-none px-3 py-1.5 text-muted-foreground hover:text-foreground">
            {entry.title || "思考过程"}
          </summary>
          <div className="border-t bg-background/60 px-3 py-2 text-xs text-muted-foreground whitespace-pre-wrap">
            {entry.text || "—"}
          </div>
        </details>
      )

    case "message":
      return (
        <div className="rounded-lg border bg-card p-3 text-xs">
          <AssistantMarkdown
            text={entry.text ?? ""}
            cwd={cwd}
            variant="activity"
          />
        </div>
      )

    case "tool_call": {
      const statusVariant: BadgeVariant =
        entry.toolStatus === "completed"
          ? "success"
          : entry.toolStatus === "running" || entry.toolStatus === "in_progress"
            ? "primary"
            : entry.toolStatus === "failed"
              ? "warn"
              : "outline"
      return (
        <div className="space-y-1.5 rounded-md border bg-muted/15 p-2.5 text-xs">
          <div className="flex flex-wrap items-center gap-1.5">
            <Wrench className="size-3.5 shrink-0 text-muted-foreground" />
            <span className="font-medium">
              {entry.title || entry.toolCallId || "工具调用"}
            </span>
            {entry.toolKind && (
              <Badge variant="outline" className="font-mono text-[11px]">
                {entry.toolKind}
              </Badge>
            )}
            {entry.toolStatus && (
              <Badge
                variant={statusVariant}
                className="ml-auto font-mono text-[11px]"
              >
                {entry.toolStatus}
              </Badge>
            )}
          </div>
          {entry.text && (
            <details className="rounded border bg-background">
              <summary className="cursor-pointer px-2 py-1 text-[11px] text-muted-foreground">
                查看工具输出
              </summary>
              <pre className="max-h-48 overflow-auto border-t p-2 font-mono text-[11px] whitespace-pre-wrap break-words">
                {entry.text}
              </pre>
            </details>
          )}
        </div>
      )
    }

    case "diff":
      return (
        <div className="space-y-1.5 rounded-md border bg-card p-2.5 text-xs">
          <div className="flex items-center gap-1.5">
            <FileDiff className="size-3.5 shrink-0 text-primary" />
            <span className="truncate font-mono text-[12px] font-medium">
              {entry.diffPath || entry.title || "文件变更"}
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
            <span>{entry.title || "执行计划"}</span>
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
        <div className="flex items-center gap-2 px-1 text-[11px] text-muted-foreground">
          <span className="size-1.5 shrink-0 rounded-full bg-muted-foreground/50" />
          <span>{entry.title || entry.text || "状态更新"}</span>
          {entry.title && entry.text && <span>· {entry.text}</span>}
          <span className="ml-auto tabular-nums">
            {formatShortTime(entry.createdAt)}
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
    groups.unshift({ name: "共享工作区", shared: true, files: [...sharedFiles.values()], notices: [...sharedNotices] })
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
    const opts = [{ value: "", label: "项目根目录" }]
    for (const w of workers) {
      if (w.workspaceMode === "worktree" || w.worktreeBranch) {
        opts.push({
          value: w.name,
          label: `${w.name} (${w.worktreeBranch ?? "worktree"})`
        })
      }
    }
    return opts
  }, [workers])

  return (
    <ScrollArea className="min-h-0 flex-1">
      <div className="space-y-4 p-4">
        <section className="space-y-2.5">
          <div className="flex items-center justify-between">
            <h4 className="text-xs font-semibold">最近一轮文件变更</h4>
            <span className="text-[11px] text-muted-foreground tabular-nums">
              {groups.reduce(
                (acc, group) => acc + group.files.length,
                0
              )}{" "}
              个文件
            </span>
          </div>

          {groups.length === 0 ? (
            <div className="rounded-lg border bg-muted/15 p-4 text-center text-xs text-muted-foreground">
              暂未检测到文件变更。
            </div>
          ) : (
            <div className="space-y-3">
              {groups.map((group) => (
                <div key={group.name} className="space-y-2 rounded-lg border bg-card p-3">
                  <div className="flex flex-wrap items-center gap-2 text-xs">
                    <span className="font-medium">{group.name}</span>
                    {group.branch && <Badge variant="outline" className="font-mono text-[11px]">
                      <GitBranch className="size-3" />{group.branch}
                    </Badge>}
                    <span className="ml-auto text-muted-foreground">{group.files.length} 项变更</span>
                  </div>
                  {group.notices.map((notice) => <p key={notice} className="text-xs text-muted-foreground">{notice}</p>)}
                  <div className="space-y-1.5">
                    {group.files.map((change) => <FileChangeRow key={change.path} change={change} shared={group.shared} />)}
                  </div>
                </div>
              ))}
            </div>
          )}
        </section>

        {/* Verification Command Runner */}
        <section className="space-y-2.5 rounded-lg border bg-card p-3">
          <div className="flex items-center justify-between">
            <h4 className="text-xs font-semibold">独立验证命令</h4>
            <span className="text-[11px] text-muted-foreground">
              真实记录 exit code、stdout 与 stderr
            </span>
          </div>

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
              placeholder="例如 pnpm test 或 cargo test --manifest-path src-tauri/Cargo.toml"
              className="h-8 min-w-[240px] flex-1 font-mono text-xs"
            />
            {targetOptions.length > 1 && (
              <Select
                value={verifyWorkerName}
                onChange={(e) => onVerifyWorkerNameChange(e.target.value)}
                options={targetOptions}
                triggerClassName="w-auto min-w-[160px]"
                className="h-8 text-xs"
                aria-label="验证执行目录"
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
              运行验证
            </Button>
          </div>
        </section>

        {/* Verification History */}
        <section className="space-y-2.5">
          <div className="flex items-center justify-between">
            <h4 className="text-xs font-semibold">验证记录</h4>
            <span className="text-[11px] text-muted-foreground tabular-nums">
              {swarm.verifications.length} 条
            </span>
          </div>

          {swarm.verifications.length === 0 ? (
            <div className="rounded-lg border bg-muted/15 p-4 text-center text-xs text-muted-foreground">
              暂无验证记录。
            </div>
          ) : (
            <div className="space-y-2">
              {swarm.verifications.map((record) => (
                <div
                  key={record.id}
                  className="space-y-1.5 rounded-lg border bg-card p-3 text-xs"
                >
                  <div className="flex flex-wrap items-center gap-2">
                    <FileCheck
                      className={cn(
                        "size-3.5 shrink-0",
                        record.exitCode === 0
                          ? "text-connected"
                          : "text-destructive"
                      )}
                    />
                    <code className="break-all font-mono text-[12px]">
                      {record.command}
                    </code>
                    <Badge
                      variant={
                        record.exitCode === 0 ? "success" : "destructive"
                      }
                      className="ml-auto font-mono text-[11px]"
                    >
                      exit {record.exitCode}
                    </Badge>
                  </div>

                  <div className="flex flex-wrap items-center gap-2 text-[11px] text-muted-foreground">
                    <span>
                      {formatTime(record.startedAt)} → {formatTime(record.endedAt)}
                    </span>
                    <span className="truncate font-mono" title={record.cwd}>
                      {record.cwd}
                    </span>
                  </div>

                  {record.stdoutPreview && (
                    <details className="rounded border bg-background">
                      <summary className="cursor-pointer px-2 py-1 text-[11px] text-muted-foreground">
                        stdout 预览
                      </summary>
                      <pre className="max-h-48 overflow-auto border-t p-2 font-mono text-[11px] whitespace-pre-wrap break-words">
                        {record.stdoutPreview}
                      </pre>
                    </details>
                  )}

                  {record.stderrPreview && (
                    <details className="rounded border border-destructive/30 bg-destructive/5">
                      <summary className="cursor-pointer px-2 py-1 text-[11px] text-destructive">
                        stderr 预览
                      </summary>
                      <pre className="max-h-48 overflow-auto border-t p-2 font-mono text-[11px] text-destructive whitespace-pre-wrap break-words">
                        {record.stderrPreview}
                      </pre>
                    </details>
                  )}

                  <div className="flex flex-wrap gap-1 pt-0.5">
                    <FilePathButton path={record.stdoutPath} label="stdout" />
                    <FilePathButton path={record.stderrPath} label="stderr" />
                  </div>
                </div>
              ))}
            </div>
          )}
        </section>
      </div>
    </ScrollArea>
  )
}

function FileChangeRow({ change, shared = false }: { change: CollabFileChange; shared?: boolean }) {
  const changeLabel =
    change.changeType === "added"
      ? "新增"
      : change.changeType === "deleted"
        ? "删除"
        : "修改"

  const headerRow = (
    <div
      className={cn(
        "flex items-center gap-2 rounded px-2 py-1 text-xs",
        !shared && change.allowed === false && "bg-destructive/10 text-destructive"
      )}
    >
      <ChangeIcon change={change} />
      <span className="break-all font-mono">{change.path}</span>
      <Badge variant="outline" className="ml-auto font-sans text-[11px]">
        {changeLabel}
      </Badge>
      {!shared && change.allowed != null && <Badge
        variant={change.allowed ? "success" : "destructive"}
        className="font-sans text-[11px]"
      >
        {change.allowed ? "允许" : "越界"}
      </Badge>}
    </div>
  )

  if (!change.diffPreview) {
    return <div className="rounded-md border bg-muted/15">{headerRow}</div>
  }

  return (
    <details className="rounded-md border bg-muted/15">
      <summary className="cursor-pointer list-none">{headerRow}</summary>
      <pre className="max-h-64 overflow-auto border-t bg-background p-2 font-mono text-[11px] leading-relaxed">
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
      return <FilePlus className={cn(cls, "text-connected")} />
    case "deleted":
      return <FileX className={cn(cls, "text-destructive")} />
    default:
      return <FileEdit className={cn(cls, "text-muted-foreground")} />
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
